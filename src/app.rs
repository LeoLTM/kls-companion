//! Main window: dashboard, live chart, parameter editor and serial log.

use eframe::egui;
use egui_plot::{Line, Plot, PlotPoints};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use crate::protocol::calibration::CalImage;
use crate::protocol::client::{ParamEdit, WriteError};
use crate::protocol::kls::KlsTelemetry;
use crate::protocol::oem_params::{
    OemCategory, ParamDef, ParamProfile, changed_params, get_all_param_defs, validate_changes,
};
use crate::worker::serial::{WorkerCommand, WorkerEvent, spawn_serial_worker};

const MAX_LOG_LINES: usize = 500;
const MAX_HISTORY_SEC: f64 = 60.0;

#[derive(Debug, PartialEq)]
enum AppTab {
    Dashboard,
    LiveChart,
    Parameters,
    RawLogs,
}

/// What the worker is busy with; parameters are locked meanwhile.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Busy {
    Reading,
    Writing,
}

/// Calibration as last read from the controller, plus staged edits.
struct Calibration {
    base: CalImage,
    edited: CalImage,
}

pub struct KlsApp {
    tx_cmd: Sender<WorkerCommand>,
    rx_evt: Receiver<WorkerEvent>,

    available_ports: Vec<String>,
    selected_port: String,
    baud_rate: u32,
    is_connected: bool,
    link_ok: bool,
    status_msg: String,

    telemetry: KlsTelemetry,

    start_time: Instant,
    voltage_history: VecDeque<[f64; 2]>,
    current_history: VecDeque<[f64; 2]>,
    rpm_history: VecDeque<[f64; 2]>,

    oem_subtab: OemCategory,
    calibration: Option<Calibration>,
    busy: Option<Busy>,
    show_confirm_modal: bool,
    /// Outcome of the last read/write/import, shown until dismissed.
    notice: Option<(bool, String)>,

    raw_logs: VecDeque<String>,
    current_tab: AppTab,
}

impl KlsApp {
    pub fn new() -> Self {
        let (tx_cmd, rx_worker_cmd) = channel();
        let (tx_worker_evt, rx_evt) = channel();

        spawn_serial_worker(rx_worker_cmd, tx_worker_evt);
        let _ = tx_cmd.send(WorkerCommand::ScanPorts);

        Self {
            tx_cmd,
            rx_evt,
            available_ports: Vec::new(),
            selected_port: String::new(),
            baud_rate: 19200,
            is_connected: false,
            link_ok: false,
            status_msg: "Disconnected".to_string(),
            telemetry: KlsTelemetry::default(),
            start_time: Instant::now(),
            voltage_history: VecDeque::new(),
            current_history: VecDeque::new(),
            rpm_history: VecDeque::new(),
            oem_subtab: OemCategory::Vehicle,
            calibration: None,
            busy: None,
            show_confirm_modal: false,
            notice: None,
            raw_logs: VecDeque::with_capacity(MAX_LOG_LINES),
            current_tab: AppTab::Dashboard,
        }
    }

    fn log(&mut self, line: String) {
        self.raw_logs.push_back(line);
        while self.raw_logs.len() > MAX_LOG_LINES {
            self.raw_logs.pop_front();
        }
    }

    fn notify(&mut self, ok: bool, message: String) {
        self.log(format!("{} {message}", if ok { "✅" } else { "❌" }));
        self.notice = Some((ok, message));
    }

    fn send(&mut self, command: WorkerCommand) {
        let _ = self.tx_cmd.send(command);
    }

    fn set_calibration(&mut self, image: CalImage) {
        self.calibration = Some(Calibration {
            edited: image.clone(),
            base: image,
        });
    }

    fn handle_event(&mut self, evt: WorkerEvent) {
        match evt {
            WorkerEvent::PortsDiscovered(ports) => {
                self.available_ports = ports;
                if !self.available_ports.contains(&self.selected_port) {
                    self.selected_port = self.available_ports.first().cloned().unwrap_or_default();
                }
            }
            WorkerEvent::Connected {
                port_name,
                responding,
            } => {
                self.is_connected = true;
                self.link_ok = responding;
                // Never mix values of a previously connected controller with this one.
                self.calibration = None;
                self.telemetry = KlsTelemetry::default();
                self.status_msg = if responding {
                    format!("Connected ({port_name})")
                } else {
                    format!("{port_name} open, controller not responding")
                };
            }
            WorkerEvent::Disconnected => {
                self.is_connected = false;
                self.link_ok = false;
                self.busy = None;
                self.show_confirm_modal = false;
                self.status_msg = "Disconnected".to_string();
            }
            WorkerEvent::Link(ok) => {
                self.link_ok = ok;
                self.status_msg = if ok {
                    "Connected".to_string()
                } else {
                    "Controller not responding".to_string()
                };
            }
            WorkerEvent::Telemetry(t) => {
                self.link_ok = true;
                let elapsed = self.start_time.elapsed().as_secs_f64();
                for (history, value) in [
                    (&mut self.voltage_history, t.battery_voltage_v as f64),
                    (&mut self.current_history, t.phase_current_a as f64),
                    (&mut self.rpm_history, t.rpm as f64),
                ] {
                    history.push_back([elapsed, value]);
                    while history
                        .front()
                        .is_some_and(|p| elapsed - p[0] > MAX_HISTORY_SEC)
                    {
                        history.pop_front();
                    }
                }
                self.telemetry = t;
            }
            WorkerEvent::ImageRead(result) => {
                self.busy = None;
                match result {
                    Ok(image) => {
                        match image.check_supported() {
                            Ok(()) => self.notify(
                                true,
                                format!(
                                    "Read {} (firmware {:04X})",
                                    image.module_name(),
                                    image.fw_version()
                                ),
                            ),
                            Err(e) => self.notify(false, format!("{e}. Writing is disabled.")),
                        }
                        self.set_calibration(*image);
                    }
                    Err(e) => self.notify(false, format!("Read failed: {e}")),
                }
            }
            WorkerEvent::WriteDone(result) => {
                self.busy = None;
                match result {
                    Ok(image) => {
                        self.set_calibration(*image);
                        self.notify(
                            true,
                            "Written and verified. Power-cycle the controller to apply.".into(),
                        );
                    }
                    Err(e) => {
                        // After the burn command the old base no longer reflects the controller.
                        if !matches!(e, WriteError::Aborted(_)) {
                            self.calibration = None;
                        }
                        self.notify(false, e.to_string());
                    }
                }
            }
            WorkerEvent::RawFrame { is_tx, data } => {
                let hex: Vec<String> = data.iter().map(|b| format!("{b:02X}")).collect();
                let prefix = if is_tx { "TX ->" } else { "RX <-" };
                self.log(format!("{prefix} {}", hex.join(" ")));
            }
            WorkerEvent::Error(err) => self.notify(false, err),
        }
    }

    fn poll_events(&mut self) {
        while let Ok(evt) = self.rx_evt.try_recv() {
            self.handle_event(evt);
        }
    }

    fn export_profile(&mut self) {
        let Some(cal) = &self.calibration else {
            return;
        };
        let profile = ParamProfile::from_image(&cal.edited);
        let name = format!("{}_{}.json", profile.module_name, profile.serial_number);
        let Some(path) = rfd::FileDialog::new().set_file_name(name).save_file() else {
            return;
        };
        let result = profile
            .to_json()
            .and_then(|json| std::fs::write(&path, json).map_err(|e| e.to_string()));
        match result {
            Ok(()) => self.notify(true, format!("Exported to {}", path.display())),
            Err(e) => self.notify(false, format!("Export failed: {e}")),
        }
    }

    fn import_profile(&mut self) {
        let Some(path) = rfd::FileDialog::new().pick_file() else {
            return;
        };
        let profile = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|json| ParamProfile::from_json(&json));
        let Some(cal) = &mut self.calibration else {
            return;
        };
        match profile {
            Ok(profile) => {
                let skipped = profile.apply_to(&mut cal.edited);
                let count = changed_params(&cal.base, &cal.edited).len();
                let mut msg = format!("Imported, {count} change(s) staged.");
                if !skipped.is_empty() {
                    msg += &format!("\nSkipped:\n{}", skipped.join("\n"));
                }
                self.notify(skipped.is_empty(), msg);
            }
            Err(e) => self.notify(false, format!("Import failed: {e}")),
        }
    }

    fn start_write(&mut self) {
        let Some(cal) = &self.calibration else {
            return;
        };
        let edits = changed_params(&cal.base, &cal.edited)
            .into_iter()
            .map(|(def, _, value)| ParamEdit {
                offset: def.offset,
                encoding: def.encoding,
                value,
            })
            .collect();
        let expected = Box::new(cal.base.clone());
        self.busy = Some(Busy::Writing);
        self.send(WorkerCommand::WriteParams { expected, edits });
    }
}

impl eframe::App for KlsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.show(ctx);
    }
}

impl KlsApp {
    fn show(&mut self, ctx: &egui::Context) {
        self.poll_events();
        // Worker events do not wake the UI by themselves.
        ctx.request_repaint_after(Duration::from_millis(50));

        egui::TopBottomPanel::top("top_panel").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("⚡ Kelly KLS Companion");
                ui.separator();

                ui.label("Port:");
                egui::ComboBox::from_id_salt("port_select")
                    .selected_text(if self.selected_port.is_empty() {
                        "Select Port"
                    } else {
                        &self.selected_port
                    })
                    .show_ui(ui, |ui| {
                        for p in &self.available_ports {
                            ui.selectable_value(&mut self.selected_port, p.clone(), p);
                        }
                    });

                if ui.button("🔄 Scan").clicked() {
                    self.send(WorkerCommand::ScanPorts);
                }

                ui.add_enabled_ui(self.busy.is_none(), |ui| {
                    if self.is_connected {
                        if ui.button("🔴 Disconnect").clicked() {
                            self.send(WorkerCommand::Disconnect);
                        }
                    } else if ui.button("🟢 Connect").clicked() && !self.selected_port.is_empty()
                    {
                        self.send(WorkerCommand::Connect {
                            port_name: self.selected_port.clone(),
                            baud_rate: self.baud_rate,
                        });
                    }
                });

                ui.separator();
                match self.busy {
                    Some(busy) => {
                        ui.spinner();
                        ui.label(match busy {
                            Busy::Reading => "Reading controller…",
                            Busy::Writing => "Writing, do not disconnect or power off…",
                        });
                    }
                    None => {
                        ui.label(format!("Status: {}", self.status_msg));
                    }
                }
            });
        });

        egui::TopBottomPanel::top("tab_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.current_tab, AppTab::Dashboard, "📊 Dashboard");
                ui.selectable_value(&mut self.current_tab, AppTab::LiveChart, "📈 Live Chart");
                ui.selectable_value(
                    &mut self.current_tab,
                    AppTab::Parameters,
                    "⚙ Parameters (OEM)",
                );
                ui.selectable_value(&mut self.current_tab, AppTab::RawLogs, "📜 Serial Logs");
            });
        });

        if let Some((ok, message)) = self.notice.clone() {
            egui::TopBottomPanel::top("notice").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("✖").clicked() {
                        self.notice = None;
                    }
                    let color = if ok {
                        egui::Color32::GREEN
                    } else {
                        egui::Color32::LIGHT_RED
                    };
                    ui.colored_label(color, message);
                });
            });
        }

        egui::CentralPanel::default().show(ctx, |ui| match self.current_tab {
            AppTab::Dashboard => self.show_dashboard(ui),
            AppTab::LiveChart => self.show_live_chart(ui),
            AppTab::Parameters => self.show_parameters(ui),
            AppTab::RawLogs => self.show_raw_logs(ui),
        });

        self.show_confirm(ctx);
    }
}

/// Editor for one field. Values are only modified by user interaction, never clamped on display.
fn edit_field(ui: &mut egui::Ui, def: &ParamDef, base: &CalImage, edited: &mut CalImage) {
    let Some(mut value) = edited.get(def.offset, def.encoding) else {
        ui.label(edited.text(def.offset, def.encoding));
        return;
    };
    let option_label = |v: u32| {
        def.options
            .iter()
            .find(|(o, _)| *o == v)
            .map_or_else(|| v.to_string(), |(_, name)| (*name).to_string())
    };

    if !def.writable(base) {
        let text = if def.is_bool() {
            if value != 0 { "Enabled" } else { "Disabled" }.to_string()
        } else {
            option_label(value)
        };
        ui.label(text).on_hover_text(def.description);
        return;
    }

    let old = value;
    if def.is_bool() {
        let mut checked = value != 0;
        let label = if checked { "Enabled" } else { "Disabled" };
        ui.checkbox(&mut checked, label)
            .on_hover_text(def.description);
        value = checked as u32;
    } else if !def.options.is_empty() {
        egui::ComboBox::from_id_salt(def.key)
            .selected_text(option_label(value))
            .show_ui(ui, |ui| {
                for (v, name) in def.options {
                    ui.selectable_value(&mut value, *v, *name);
                }
            });
    } else {
        let (min, max) = def.bounds(base);
        ui.add(
            egui::DragValue::new(&mut value)
                .range(min..=max)
                .clamp_existing_to_range(false),
        )
        .on_hover_text(format!("{}\nRange: {min}..{max}", def.description));
    }
    if value != old {
        edited.set(def.offset, def.encoding, value);
    }
}

impl KlsApp {
    fn show_dashboard(&mut self, ui: &mut egui::Ui) {
        ui.heading("Telemetry Overview");
        if !self.link_ok {
            ui.colored_label(egui::Color32::YELLOW, "No live data from a controller.");
        }
        ui.add_space(10.0);

        let t = &self.telemetry;
        let faults = t.fault_names();
        if !faults.is_empty() {
            ui.colored_label(
                egui::Color32::RED,
                format!("⚠ Faults: {}", faults.join(", ")),
            );
            ui.add_space(6.0);
        }

        let dir = |reverse: bool| if reverse { "Reverse" } else { "Forward" };
        let on = |b: bool| if b { "ON" } else { "off" };
        let tiles: [(&str, String); 8] = [
            ("Voltage", format!("{} V", t.battery_voltage_v)),
            ("Phase Current", format!("{} A", t.phase_current_a)),
            ("Motor RPM", format!("{} RPM", t.rpm)),
            ("Ctrl Temp", format!("{} °C", t.controller_temp_c)),
            ("Motor Temp", format!("{} °C", t.motor_temp_c)),
            (
                "Throttle",
                format!("{:.2} V", t.throttle as f32 * 5.0 / 255.0),
            ),
            (
                "Brake",
                format!("{:.2} V", t.brake_pedal as f32 * 5.0 / 255.0),
            ),
            (
                "Direction (set / actual)",
                format!("{} / {}", dir(t.setting_reverse), dir(t.actual_reverse)),
            ),
        ];
        ui.horizontal_wrapped(|ui| {
            for (name, value) in &tiles {
                ui.group(|ui| {
                    ui.vertical(|ui| {
                        ui.label(*name);
                        ui.heading(value);
                    });
                });
            }
        });
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            for (name, state) in [
                ("Foot switch", t.foot_switch),
                ("Forward", t.forward_switch),
                ("Reverse", t.reverse),
                ("Brake SW", t.brake_switch),
                ("Brake SW 2", t.brake_switch_2),
                ("Low speed", t.low_speed),
                ("Hall A", t.hall_a),
                ("Hall B", t.hall_b),
                ("Hall C", t.hall_c),
            ] {
                ui.label(format!("{name}: {}", on(state)));
                ui.separator();
            }
        });
    }

    fn show_live_chart(&mut self, ui: &mut egui::Ui) {
        ui.heading("Real-time Telemetry Plot");
        let v_points: PlotPoints = self.voltage_history.iter().copied().collect();
        let i_points: PlotPoints = self.current_history.iter().copied().collect();
        let rpm_points: PlotPoints = self.rpm_history.iter().copied().collect();

        Plot::new("telemetry_plot")
            .legend(egui_plot::Legend::default())
            .show(ui, |plot_ui| {
                plot_ui.line(
                    Line::new(v_points)
                        .name("Voltage (V)")
                        .color(egui::Color32::LIGHT_BLUE),
                );
                plot_ui.line(
                    Line::new(i_points)
                        .name("Current (A)")
                        .color(egui::Color32::GOLD),
                );
                plot_ui.line(
                    Line::new(rpm_points)
                        .name("RPM")
                        .color(egui::Color32::GREEN),
                );
            });
    }

    fn show_parameters(&mut self, ui: &mut egui::Ui) {
        let motor_spinning = self.telemetry.rpm > 0;
        let idle = self.busy.is_none() && !self.show_confirm_modal;
        let changes = self
            .calibration
            .as_ref()
            .map_or(0, |c| changed_params(&c.base, &c.edited).len());

        ui.horizontal(|ui| {
            ui.heading("Kelly KLS Controller Parameters");
            ui.separator();

            if ui
                .add_enabled(
                    idle && self.is_connected,
                    egui::Button::new("📥 Read Controller"),
                )
                .on_hover_text("Reads all parameters. Discards staged changes.")
                .clicked()
            {
                self.busy = Some(Busy::Reading);
                self.send(WorkerCommand::ReadImage);
            }

            let can_write = idle && self.is_connected && !motor_spinning && changes > 0;
            if ui
                .add_enabled(
                    can_write,
                    egui::Button::new(format!("📤 Write {changes} change(s)…")),
                )
                .clicked()
            {
                self.show_confirm_modal = true;
            }

            if ui
                .add_enabled(idle && changes > 0, egui::Button::new("↩ Revert"))
                .clicked()
                && let Some(cal) = &mut self.calibration
            {
                cal.edited = cal.base.clone();
            }

            ui.separator();
            let loaded = idle && self.calibration.is_some();
            if ui
                .add_enabled(loaded, egui::Button::new("💾 Export JSON"))
                .clicked()
            {
                self.export_profile();
            }
            if ui
                .add_enabled(loaded, egui::Button::new("📂 Import JSON"))
                .clicked()
            {
                self.import_profile();
            }
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.oem_subtab, OemCategory::Vehicle, "🚗 Vehicle");
            ui.selectable_value(&mut self.oem_subtab, OemCategory::Motor, "⚡ Motor");
            ui.selectable_value(&mut self.oem_subtab, OemCategory::Control, "🎛 Control");
            ui.selectable_value(&mut self.oem_subtab, OemCategory::Features, "☑ Features");
        });
        ui.separator();
        ui.add_space(8.0);

        if motor_spinning {
            ui.colored_label(
                egui::Color32::RED,
                "⚠ Motor active (RPM > 0). Parameter writes locked for safety.",
            );
            ui.add_space(5.0);
        }

        let Some(cal) = &mut self.calibration else {
            ui.label("Connect to a controller and press “Read Controller” to load its parameters.");
            return;
        };
        let subtab = self.oem_subtab;

        ui.horizontal_top(|ui| {
            // Left Column: OEM Parameter Table
            let left_width = (ui.available_width() * 0.50).max(420.0);
            ui.allocate_ui_with_layout(
                egui::vec2(left_width, ui.available_height()),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("param_table_scroll")
                        .show(ui, |ui| {
                            egui::Grid::new("param_grid")
                                .striped(true)
                                .num_columns(5)
                                .spacing([12.0, 8.0])
                                .show(ui, |ui| param_rows(ui, subtab, cal, idle));
                        });
                },
            );

            ui.separator();

            // Right Column: Interactive Diagram Visualizer Panel
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), ui.available_height()),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    use crate::visualizer as vis;
                    let image = &cal.edited;
                    egui::ScrollArea::vertical()
                        .id_salt("visualizer_scroll")
                        .show(ui, |ui| match subtab {
                            OemCategory::Vehicle | OemCategory::Features => {
                                vis::draw_map_curves(ui, image);
                            }
                            OemCategory::Control => {
                                vis::draw_pi_step_response(ui, image);
                                ui.add_space(8.0);
                                vis::draw_rpm_transition(ui, image);
                                ui.add_space(8.0);
                                vis::draw_ramp_dynamics(ui, image);
                            }
                            OemCategory::Motor => {
                                vis::draw_thermal_foldback(ui, image);
                                ui.add_space(8.0);
                                vis::draw_hall_diagram(ui, image);
                            }
                        });
                },
            );
        });
    }

    fn show_confirm(&mut self, ctx: &egui::Context) {
        if !self.show_confirm_modal {
            return;
        }
        let Some(cal) = &self.calibration else {
            self.show_confirm_modal = false;
            return;
        };
        let changes = changed_params(&cal.base, &cal.edited);
        let errors = validate_changes(&cal.base, &cal.edited)
            .err()
            .unwrap_or_default();
        let ready = errors.is_empty()
            && !changes.is_empty()
            && self.is_connected
            && self.busy.is_none()
            && self.telemetry.rpm == 0;
        let (mut confirm, mut cancel) = (false, false);

        egui::Modal::new(egui::Id::new("confirm_write")).show(ctx, |ui| {
            ui.heading(format!(
                "Write {} change(s) to {}",
                changes.len(),
                cal.base.module_name()
            ));
            egui::ScrollArea::vertical()
                .max_height(300.0)
                .show(ui, |ui| {
                    egui::Grid::new("confirm_grid").striped(true).show(ui, |ui| {
                        for (def, old, new) in &changes {
                            ui.label(if def.is_critical { "⚠" } else { "" });
                            ui.label(def.label);
                            ui.label(format!("{old} → {new} {}", def.unit));
                            ui.end_row();
                        }
                    });
                });
            for e in &errors {
                ui.colored_label(egui::Color32::RED, e);
            }
            if changes.iter().any(|(d, _, _)| d.is_critical) {
                ui.colored_label(
                    egui::Color32::RED,
                    "⚠ Critical parameters: wrong values may cause motor runaway or hardware damage!",
                );
            }
            ui.label("Keep the vehicle's drive wheel off the ground and the power on.");
            ui.horizontal(|ui| {
                confirm = ui
                    .add_enabled(ready, egui::Button::new("✔ Write to flash"))
                    .clicked();
                cancel = ui.button("❌ Cancel").clicked();
            });
        });

        if confirm {
            self.start_write();
        }
        if confirm || cancel {
            self.show_confirm_modal = false;
        }
    }

    fn show_raw_logs(&mut self, ui: &mut egui::Ui) {
        ui.heading("Serial Communication Logs");
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for log in &self.raw_logs {
                    ui.monospace(log);
                }
            });
    }
}

fn param_rows(ui: &mut egui::Ui, category: OemCategory, cal: &mut Calibration, enabled: bool) {
    for title in ["Offset", "Parameter Name", "Value", "Unit", ""] {
        ui.label(egui::RichText::new(title).strong());
    }
    ui.end_row();

    let Calibration { base, edited } = cal;
    for def in get_all_param_defs()
        .iter()
        .filter(|d| d.category == category && d.available(base))
    {
        let offset = match def.encoding {
            crate::protocol::calibration::Encoding::Bit(b) => format!("{}.{b}", def.offset),
            _ => def.offset.to_string(),
        };
        ui.label(offset).on_hover_text(def.description);
        ui.label(def.label).on_hover_text(def.description);
        ui.add_enabled_ui(enabled, |ui| edit_field(ui, def, base, edited));
        ui.label(def.unit);

        let old = base.get(def.offset, def.encoding);
        if !def.writable(base) {
            ui.label("🔒");
        } else if old != edited.get(def.offset, def.encoding) {
            let old = old.unwrap_or_default();
            if ui
                .add_enabled(enabled, egui::Button::new(format!("↩ {old}")))
                .on_hover_text("Changed. Click to restore the controller's value.")
                .clicked()
            {
                edited.set(def.offset, def.encoding, old);
            }
        } else {
            ui.label("");
        }
        ui.end_row();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::calibration::test_image;
    use crate::protocol::oem_params::find_param;

    fn app_with(image: CalImage) -> KlsApp {
        let mut app = KlsApp::new();
        app.handle_event(WorkerEvent::Connected {
            port_name: "test".into(),
            responding: true,
        });
        app.handle_event(WorkerEvent::ImageRead(Ok(Box::new(image))));
        app
    }

    fn render_all(app: &mut KlsApp) {
        let ctx = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 6000.0),
            )),
            ..Default::default()
        };
        for tab in [AppTab::Dashboard, AppTab::LiveChart, AppTab::RawLogs] {
            app.current_tab = tab;
            let _ = ctx.run(input(), |ctx| app.show(ctx));
        }
        app.current_tab = AppTab::Parameters;
        for subtab in [
            OemCategory::Vehicle,
            OemCategory::Motor,
            OemCategory::Control,
            OemCategory::Features,
        ] {
            app.oem_subtab = subtab;
            for _ in 0..2 {
                let _ = ctx.run(input(), |ctx| app.show(ctx));
            }
        }
    }

    #[test]
    fn displaying_never_modifies_values() {
        // 0xFF everywhere: nearly every field is far outside its allowed range.
        let mut image = test_image("KLS7230S", 0x0109);
        image.0[20..].fill(0xFF);
        for fw in [0x0104, 0x0109] {
            let mut image = image.clone();
            image.0[16..18].copy_from_slice(&u16::to_be_bytes(fw));
            let mut app = app_with(image.clone());
            render_all(&mut app);
            assert_eq!(app.calibration.as_ref().unwrap().edited, image);
        }
        // All-zero fields must not break the plots either.
        let mut zero = test_image("KLS7230S", 0x0109);
        zero.0[20..].fill(0);
        render_all(&mut app_with(zero));
    }

    #[test]
    fn staged_edits_are_dropped_when_state_is_unknown() {
        let image = test_image("KLS7230S", 0x0109);
        let mut app = app_with(image);
        let def = find_param("max_speed").unwrap();
        let cal = app.calibration.as_mut().unwrap();
        cal.edited.set(def.offset, def.encoding, 5000);
        app.show_confirm_modal = true;
        render_all(&mut app);

        app.handle_event(WorkerEvent::WriteDone(Err(WriteError::Aborted(
            crate::protocol::client::ClientError::Other("x".into()),
        ))));
        assert!(app.calibration.is_some(), "flash untouched, keep edits");
        app.handle_event(WorkerEvent::WriteDone(Err(WriteError::Mismatch(vec![1]))));
        assert!(app.calibration.is_none());
    }
}
