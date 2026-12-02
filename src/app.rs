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
    OemCategory, ParamDef, ParamProfile, changed_params, find_param, get_all_param_defs,
    validate_changes,
};
use crate::setup::{self, Pedal, Settings, SpeedUnit};
use crate::worker::serial::{WorkerCommand, WorkerEvent, spawn_serial_worker};

const MAX_LOG_LINES: usize = 500;
const MAX_HISTORY_SEC: f64 = 60.0;
/// How long a pedal position is sampled by the calibration wizard.
const CAPTURE_DURATION: Duration = Duration::from_millis(1500);
/// Fewer telemetry samples than this means the controller is not reporting.
const MIN_CAPTURE_SAMPLES: u32 = 5;

#[derive(Debug, PartialEq)]
enum AppTab {
    Dashboard,
    LiveChart,
    Parameters,
    Setup,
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

#[derive(Debug, Clone, Copy, PartialEq)]
enum PedalPosition {
    Released,
    Pressed,
}

/// A pedal position being sampled by the calibration wizard.
struct Capture {
    pedal: Pedal,
    position: PedalPosition,
    started: Instant,
    min: u8,
    max: u8,
    samples: u32,
}

/// Measured raw positions (0..255) of one pedal.
#[derive(Default)]
struct PedalMeasurement {
    released: Option<u8>,
    pressed: Option<u8>,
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

    /// Stored between sessions.
    settings: Settings,
    show_power_cycle_modal: bool,

    throttle: PedalMeasurement,
    brake: PedalMeasurement,
    capture: Option<Capture>,
    /// The user confirmed the drive wheel can turn freely while the throttle is pressed.
    wheel_lifted: bool,
    /// Top speed entered in the speed helper, in the selected unit.
    target_speed: f64,
}

impl KlsApp {
    pub fn with_storage(storage: Option<&dyn eframe::Storage>) -> Self {
        let mut app = Self::new();
        if let Some(settings) = storage.and_then(|s| eframe::get_value(s, setup::STORAGE_KEY)) {
            app.settings = settings;
        }
        app
    }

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
            settings: Settings::default(),
            show_power_cycle_modal: false,
            throttle: PedalMeasurement::default(),
            brake: PedalMeasurement::default(),
            capture: None,
            wheel_lifted: false,
            target_speed: 0.0,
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
                self.reset_pedal_wizard();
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
                self.capture = None;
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
                if let Some(c) = &mut self.capture {
                    let ad = c.pedal.read(&t);
                    c.min = c.min.min(ad);
                    c.max = c.max.max(ad);
                    c.samples += 1;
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
                        self.settings.pending_power_cycle = Some(format!(
                            "{} (serial {})",
                            image.module_name(),
                            image.text(12, crate::protocol::calibration::Encoding::Hex(4))
                        ));
                        self.set_calibration(*image);
                        self.notify(true, "Written and verified.".into());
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

    /// Stage all `values` if every one is valid for the connected controller, otherwise none.
    fn stage(&mut self, values: &[(&str, u32)]) -> Result<(), String> {
        let cal = self
            .calibration
            .as_mut()
            .ok_or("Read the controller first")?;
        let mut defs = Vec::new();
        for &(key, value) in values {
            let def = find_param(key).ok_or_else(|| format!("unknown parameter {key}"))?;
            def.validate(&cal.base, value)?;
            defs.push((def, value));
        }
        for (def, value) in defs {
            cal.edited.set(def.offset, def.encoding, value);
        }
        Ok(())
    }

    fn stage_and_report(&mut self, values: &[(&str, u32)]) {
        match self.stage(values) {
            Ok(()) => {
                let list: Vec<String> = values
                    .iter()
                    .map(|(key, v)| {
                        let def = find_param(key).expect("validated by stage");
                        format!("{} = {v} {}", def.label, def.unit)
                    })
                    .collect();
                self.notify(
                    true,
                    format!(
                        "Staged {}. Review and write in the Parameters tab.",
                        list.join(", ")
                    ),
                );
            }
            Err(e) => self.notify(false, format!("Not staged: {e}")),
        }
    }

    fn reset_pedal_wizard(&mut self) {
        self.capture = None;
        self.throttle = PedalMeasurement::default();
        self.brake = PedalMeasurement::default();
        self.wheel_lifted = false;
    }

    fn measurement_mut(&mut self, pedal: Pedal) -> &mut PedalMeasurement {
        match pedal {
            Pedal::Throttle => &mut self.throttle,
            Pedal::Brake => &mut self.brake,
        }
    }

    /// Finish a pedal capture once it has run long enough.
    fn tick_capture(&mut self) {
        let Some(c) = &self.capture else {
            return;
        };
        if c.started.elapsed() < CAPTURE_DURATION {
            return;
        }
        let Some(c) = self.capture.take() else {
            return;
        };
        if c.samples < MIN_CAPTURE_SAMPLES {
            self.notify(
                false,
                format!(
                    "{} measurement failed: no live data from the controller.",
                    c.pedal.label()
                ),
            );
            return;
        }
        // Use the worst case of the noise: highest reading at rest, lowest when pressed.
        let m = self.measurement_mut(c.pedal);
        match c.position {
            PedalPosition::Released => m.released = Some(c.max),
            PedalPosition::Pressed => m.pressed = Some(c.min),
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

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, setup::STORAGE_KEY, &self.settings);
    }

    /// Save often, so a pending power-cycle reminder survives a crash.
    fn auto_save_interval(&self) -> Duration {
        Duration::from_secs(5)
    }
}

impl KlsApp {
    fn show(&mut self, ctx: &egui::Context) {
        self.poll_events();
        self.tick_capture();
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
                ui.selectable_value(&mut self.current_tab, AppTab::Setup, "🧰 Setup Helpers");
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

        if let Some(controller) = self.settings.pending_power_cycle.clone() {
            egui::TopBottomPanel::top("power_cycle_banner")
                .frame(
                    egui::Frame::side_top_panel(&ctx.style())
                        .fill(egui::Color32::from_rgb(110, 70, 0)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "⚡ Settings written to {controller} are not active yet: \
                                 power-cycle the controller to apply them."
                            ))
                            .color(egui::Color32::WHITE)
                            .strong(),
                        );
                        if ui.button("I have power-cycled it…").clicked() {
                            self.show_power_cycle_modal = true;
                        }
                    });
                });
        }

        egui::CentralPanel::default().show(ctx, |ui| match self.current_tab {
            AppTab::Dashboard => self.show_dashboard(ui),
            AppTab::LiveChart => self.show_live_chart(ui),
            AppTab::Parameters => self.show_parameters(ui),
            AppTab::Setup => self.show_setup(ui),
            AppTab::RawLogs => self.show_raw_logs(ui),
        });

        self.show_confirm(ctx);
        self.show_power_cycle(ctx);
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
        let mut tiles: Vec<(&str, String)> = vec![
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
        if let Some(speed) = self.settings.format_speed(t.rpm as f64) {
            tiles.insert(3, ("Speed", speed));
        }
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

            ui.separator();
            ui.selectable_value(&mut self.settings.advanced, false, "Simple")
                .on_hover_text("Only the everyday settings: limits, pedals, speeds, ramps, regen.");
            ui.selectable_value(&mut self.settings.advanced, true, "🔧 Advanced")
                .on_hover_text(
                    "All parameters, including motor and sensor setup and control loop tuning. \
                     Wrong values can damage hardware or cause motor runaway.",
                );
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
        let settings = &self.settings;
        let advanced = settings.advanced;

        if !advanced {
            let hidden = changed_params(&cal.base, &cal.edited)
                .iter()
                .filter(|(d, _, _)| !d.is_basic())
                .count();
            if hidden > 0 {
                ui.colored_label(
                    egui::Color32::YELLOW,
                    format!(
                        "{hidden} staged change(s) to advanced parameters are hidden in simple \
                         mode. They are listed in the write dialog."
                    ),
                );
                ui.add_space(5.0);
            }
        }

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
                                .show(ui, |ui| param_rows(ui, subtab, cal, settings, idle));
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
                                if advanced {
                                    vis::draw_pi_step_response(ui, image);
                                    ui.add_space(8.0);
                                    vis::draw_rpm_transition(ui, image);
                                    ui.add_space(8.0);
                                }
                                vis::draw_ramp_dynamics(ui, image);
                            }
                            OemCategory::Motor => {
                                vis::draw_thermal_foldback(ui, image);
                                if advanced {
                                    ui.add_space(8.0);
                                    vis::draw_hall_diagram(ui, image);
                                }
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
                            let real = |v, image| setup::real_value(def, v, image, &self.settings);
                            match (real(*old, &cal.base), real(*new, &cal.edited)) {
                                (Some(old), Some(new)) => ui.weak(format!("({old} → {new})")),
                                _ => ui.label(""),
                            };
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

    fn show_power_cycle(&mut self, ctx: &egui::Context) {
        if !self.show_power_cycle_modal {
            return;
        }
        let Some(controller) = self.settings.pending_power_cycle.clone() else {
            self.show_power_cycle_modal = false;
            return;
        };
        let (mut confirmed, mut later) = (false, false);
        let response = egui::Modal::new(egui::Id::new("confirm_power_cycle")).show(ctx, |ui| {
            ui.set_max_width(480.0);
            ui.heading("Power-cycle the controller");
            ui.label(format!(
                "The new settings of {controller} are stored in flash, but the controller only \
                 uses them after a restart."
            ));
            ui.add_space(6.0);
            ui.label("1. Switch the controller off (key switch or main power).");
            ui.label("2. Wait until it is completely off.");
            ui.label("3. Switch it on again.");
            ui.add_space(6.0);
            ui.label("Have you done this?");
            ui.horizontal(|ui| {
                confirmed = ui.button("✔ Yes, I power-cycled it").clicked();
                later = ui.button("Not yet").clicked();
            });
        });
        if confirmed {
            self.settings.pending_power_cycle = None;
            self.log("Power cycle confirmed by the user.".into());
        }
        if confirmed || later || response.should_close() {
            self.show_power_cycle_modal = false;
        }
    }

    fn show_setup(&mut self, ui: &mut egui::Ui) {
        ui.heading("Setup Helpers");
        ui.add_space(6.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.set_max_width(720.0);
            self.show_speed_setup(ui);
            ui.add_space(10.0);
            self.show_pedal_wizard(ui, Pedal::Throttle);
            ui.add_space(10.0);
            self.show_pedal_wizard(ui, Pedal::Brake);
        });
    }

    fn show_speed_setup(&mut self, ui: &mut egui::Ui) {
        let idle = self.busy.is_none() && !self.show_confirm_modal;
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.heading("🚲 Vehicle Speed");
            ui.weak(
                "Converts motor RPM to road speed on the dashboard and next to the speed \
                 parameters. Stored on this computer, not in the controller.",
            );
            ui.add_space(4.0);

            let s = &mut self.settings;
            egui::Grid::new("speed_grid")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Wheel diameter (with tyre)");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::DragValue::new(&mut s.wheel_diameter_mm)
                                .range(0.0..=3000.0)
                                .speed(1.0)
                                .max_decimals(0)
                                .suffix(" mm"),
                        );
                        ui.label("=");
                        let mut inches = s.wheel_diameter_in();
                        if ui
                            .add(
                                egui::DragValue::new(&mut inches)
                                    .range(0.0..=120.0)
                                    .speed(0.1)
                                    .fixed_decimals(1)
                                    .suffix(" in"),
                            )
                            .changed()
                        {
                            s.set_wheel_diameter_in(inches);
                        }
                    });
                    ui.end_row();

                    ui.label("Gear ratio");
                    ui.add(
                        egui::DragValue::new(&mut s.gear_ratio)
                            .range(0.01..=100.0)
                            .speed(0.01)
                            .fixed_decimals(2),
                    )
                    .on_hover_text(
                        "Motor revolutions per wheel revolution. 1.00 for hub motors; for a \
                         chain or belt drive: wheel sprocket teeth ÷ motor sprocket teeth.",
                    );
                    ui.end_row();

                    ui.label("Speed unit");
                    ui.horizontal(|ui| {
                        for unit in [SpeedUnit::Kmh, SpeedUnit::Mph] {
                            ui.selectable_value(&mut s.speed_unit, unit, unit.label());
                        }
                    });
                    ui.end_row();
                });

            if !self.settings.speed_configured() {
                ui.label("Enter the wheel diameter to show speeds.");
                return;
            }
            let unit = self.settings.speed_unit.label();
            if let Some(speed) = self.settings.format_speed(self.telemetry.rpm as f64) {
                ui.label(format!("Now: {speed} at {} RPM", self.telemetry.rpm));
            }

            ui.separator();
            ui.strong("Top speed");
            let Some(cal) = &self.calibration else {
                ui.label("Read the controller in the Parameters tab to set its top speed here.");
                return;
            };
            let image = &cal.edited;
            let value = |key| image.value(key);
            if let Some(max_speed) = value("max_speed") {
                let speed = self
                    .settings
                    .format_speed(max_speed as f64)
                    .unwrap_or_default();
                ui.label(format!("Max Speed is {max_speed} RPM ({speed})."));
            }
            if let (Some(max_speed), Some(fwd)) = (value("max_speed"), value("max_fwd_speed_pct"))
                && fwd < 100
            {
                let rpm = max_speed as f64 * fwd as f64 / 100.0;
                let speed = self.settings.format_speed(rpm).unwrap_or_default();
                ui.label(format!(
                    "Max Fwd Speed % ({fwd}%) limits forward driving to {rpm:.0} RPM ({speed})."
                ));
            }

            let target_rpm = self
                .settings
                .rpm_for(self.target_speed)
                .map_or(0, |r| r.round() as u32);
            let freq_limit = value("max_output_fre")
                .zip(value("motor_poles"))
                .and_then(|(hz, poles)| Some((hz, setup::max_rpm_for_frequency(hz, poles)?)));
            let mut stage = false;
            ui.horizontal(|ui| {
                ui.label("Target top speed");
                ui.add(
                    egui::DragValue::new(&mut self.target_speed)
                        .range(0.0..=400.0)
                        .speed(0.5)
                        .fixed_decimals(1)
                        .suffix(format!(" {unit}")),
                );
                ui.label(format!("→ {target_rpm} RPM"));
                stage = ui
                    .add_enabled(
                        idle && target_rpm > 0,
                        egui::Button::new("Stage as Max Speed"),
                    )
                    .clicked();
            });
            if let Some((hz, limit)) = freq_limit
                && target_rpm as f64 > limit
            {
                let speed = self.settings.format_speed(limit).unwrap_or_default();
                ui.colored_label(
                    egui::Color32::YELLOW,
                    format!(
                        "Max Output Fre ({hz} Hz) limits the motor to about {limit:.0} RPM \
                         ({speed}), so this speed cannot be reached unless it is raised \
                         (Advanced mode)."
                    ),
                );
            }
            if stage {
                self.stage_and_report(&[("max_speed", target_rpm)]);
            }
        });
    }

    fn show_pedal_wizard(&mut self, ui: &mut egui::Ui, pedal: Pedal) {
        let idle = self.busy.is_none() && !self.show_confirm_modal;
        let (low_key, high_key) = pedal.keys();
        let low_def = find_param(low_key).expect("pedal keys are in the catalog");
        let high_def = find_param(high_key).expect("pedal keys are in the catalog");

        ui.group(|ui| {
            ui.set_width(ui.available_width());
            ui.heading(match pedal {
                Pedal::Throttle => "🦶 Throttle Calibration",
                Pedal::Brake => "🛑 Brake Pedal Calibration",
            });
            ui.weak(format!(
                "Measures the pedal released and fully pressed, then suggests {} and {} with a \
                 {:.0}% safety margin.",
                low_def.label,
                high_def.label,
                setup::DEADZONE_MARGIN_PCT
            ));
            ui.add_space(4.0);

            if let Some(cal) = &self.calibration {
                if !low_def.available(&cal.base) {
                    ui.label("This controller's firmware has no analog brake settings.");
                    return;
                }
                if pedal == Pedal::Brake && cal.edited.value("brake_type") == Some(0) {
                    ui.colored_label(
                        egui::Color32::YELLOW,
                        "Brake Type is set to None, so the brake pedal has no effect. Set it in \
                         Parameters › Vehicle.",
                    );
                }
            }

            let ad = pedal.read(&self.telemetry);
            if self.link_ok {
                ui.add(egui::ProgressBar::new(ad as f32 / 255.0).text(format!(
                    "Now: {:.2} V ({:.0}%)",
                    setup::pct_to_volts(setup::ad_to_pct(ad)),
                    setup::ad_to_pct(ad)
                )));
            } else {
                ui.colored_label(egui::Color32::YELLOW, "No live data from a controller.");
            }

            if pedal == Pedal::Throttle {
                ui.colored_label(
                    egui::Color32::LIGHT_RED,
                    "⚠ Pressing the throttle drives the motor. Lift the drive wheel off the \
                     ground before measuring the pressed position.",
                );
                ui.checkbox(
                    &mut self.wheel_lifted,
                    "The drive wheel is off the ground and free to turn",
                );
            }

            let capturing = self.capture.as_ref().map(|c| (c.pedal, c.position));
            let measurement = match pedal {
                Pedal::Throttle => &self.throttle,
                Pedal::Brake => &self.brake,
            };
            let (released, pressed) = (measurement.released, measurement.pressed);
            let mut start = None;
            egui::Grid::new(("pedal_steps", low_key))
                .num_columns(3)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    for (position, step, button, result) in [
                        (
                            PedalPosition::Released,
                            "1. Release the pedal completely.",
                            "Measure released",
                            released,
                        ),
                        (
                            PedalPosition::Pressed,
                            "2. Press the pedal fully and hold it.",
                            "Measure pressed",
                            pressed,
                        ),
                    ] {
                        ui.label(step);
                        let allowed = self.link_ok
                            && capturing.is_none()
                            && (pedal == Pedal::Brake
                                || position == PedalPosition::Released
                                || self.wheel_lifted);
                        if capturing == Some((pedal, position)) {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Hold still…");
                            });
                        } else if ui.add_enabled(allowed, egui::Button::new(button)).clicked() {
                            start = Some(position);
                        }
                        ui.label(result.map_or_else(
                            || "–".to_string(),
                            |ad| format!("{:.2} V", setup::pct_to_volts(setup::ad_to_pct(ad))),
                        ));
                        ui.end_row();
                    }
                });
            if let Some(position) = start {
                self.capture = Some(Capture {
                    pedal,
                    position,
                    started: Instant::now(),
                    min: u8::MAX,
                    max: u8::MIN,
                    samples: 0,
                });
            }

            let (Some(released), Some(pressed)) = (released, pressed) else {
                return;
            };
            ui.separator();
            let mut stage = None;
            match &self.calibration {
                None => {
                    ui.label("Read the controller in the Parameters tab to get suggestions.");
                }
                Some(cal) => match setup::suggest_deadzones(
                    released,
                    pressed,
                    low_def.bounds(&cal.base),
                    high_def.bounds(&cal.base),
                ) {
                    Ok((low, high)) => {
                        egui::Grid::new(("pedal_result", low_key))
                            .num_columns(3)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                for (def, suggested) in [(low_def, low), (high_def, high)] {
                                    let current = cal
                                        .edited
                                        .value(def.key)
                                        .map_or("?".into(), |v| v.to_string());
                                    ui.label(def.label);
                                    ui.label(format!("{current}% → {suggested}%"));
                                    ui.weak(format!(
                                        "{:.2} V",
                                        setup::pct_to_volts(suggested as f64)
                                    ));
                                    ui.end_row();
                                }
                            });
                        if pedal == Pedal::Throttle {
                            for warning in
                                setup::throttle_error_warnings(released, pressed, &cal.edited)
                            {
                                ui.colored_label(egui::Color32::YELLOW, warning);
                            }
                        }
                        if ui
                            .add_enabled(idle, egui::Button::new("Stage suggested values"))
                            .clicked()
                        {
                            stage = Some((low, high));
                        }
                    }
                    Err(e) => {
                        ui.colored_label(egui::Color32::LIGHT_RED, e);
                    }
                },
            }
            if ui.button("Start over").clicked() {
                *self.measurement_mut(pedal) = PedalMeasurement::default();
            }
            if let Some((low, high)) = stage {
                self.stage_and_report(&[(low_key, low), (high_key, high)]);
            }
        });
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

fn param_rows(
    ui: &mut egui::Ui,
    category: OemCategory,
    cal: &mut Calibration,
    settings: &Settings,
    enabled: bool,
) {
    for title in ["Offset", "Parameter Name", "Value", "Unit", ""] {
        ui.label(egui::RichText::new(title).strong());
    }
    ui.end_row();

    let Calibration { base, edited } = cal;
    for def in get_all_param_defs()
        .iter()
        .filter(|d| d.category == category && d.available(base))
        .filter(|d| settings.advanced || d.is_basic())
    {
        let offset = match def.encoding {
            crate::protocol::calibration::Encoding::Bit(b) => format!("{}.{b}", def.offset),
            _ => def.offset.to_string(),
        };
        ui.label(offset).on_hover_text(def.description);
        ui.label(def.label).on_hover_text(def.description);
        ui.add_enabled_ui(enabled, |ui| edit_field(ui, def, base, edited));
        let real = edited
            .get(def.offset, def.encoding)
            .and_then(|v| setup::real_value(def, v, edited, settings));
        ui.horizontal(|ui| {
            ui.label(def.unit);
            if let Some(real) = real {
                ui.weak(format!("= {real}"));
            }
        });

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
        // With and without a wheel size, which adds speed hints everywhere.
        for wheel in [0.0, 660.0] {
            app.settings.wheel_diameter_mm = wheel;
            app.target_speed = 500.0;
            for tab in [
                AppTab::Dashboard,
                AppTab::LiveChart,
                AppTab::Setup,
                AppTab::RawLogs,
            ] {
                app.current_tab = tab;
                let _ = ctx.run(input(), |ctx| app.show(ctx));
            }
            app.current_tab = AppTab::Parameters;
            for advanced in [false, true] {
                app.settings.advanced = advanced;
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
        }
    }

    fn telemetry_with_pedals(throttle: u8, brake: u8) -> WorkerEvent {
        WorkerEvent::Telemetry(KlsTelemetry {
            throttle,
            brake_pedal: brake,
            ..KlsTelemetry::default()
        })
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

    #[test]
    fn power_cycle_reminder_stays_until_confirmed() {
        let image = test_image("KLS7230S", 0x0109);
        let mut app = app_with(image.clone());
        assert!(app.settings.pending_power_cycle.is_none());

        app.handle_event(WorkerEvent::WriteDone(Ok(Box::new(image.clone()))));
        let pending = app.settings.pending_power_cycle.clone().unwrap();
        assert!(pending.contains("KLS7230S") && pending.contains("12345678"));

        // Neither reconnecting nor a later read clears it.
        app.handle_event(WorkerEvent::Disconnected);
        app = KlsApp {
            settings: app.settings.clone(),
            ..app_with(image)
        };
        assert!(app.settings.pending_power_cycle.is_some());

        // Opening and dismissing the dialog does not either.
        app.show_power_cycle_modal = true;
        render_all(&mut app);
        assert!(app.settings.pending_power_cycle.is_some());
        assert!(
            app.show_power_cycle_modal,
            "only the user closes the dialog"
        );

        // The stored state round-trips (the app is closed before the power cycle).
        let json = serde_json::to_string(&app.settings).unwrap();
        let restored: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(
            restored.pending_power_cycle,
            app.settings.pending_power_cycle
        );
    }

    #[test]
    fn staging_is_all_or_nothing() {
        let mut app = app_with(test_image("KLS7230S", 0x0109));
        assert!(
            app.stage(&[("tps_dead_low", 25), ("tps_dead_high", 200)])
                .is_err()
        );
        let cal = app.calibration.as_ref().unwrap();
        assert_eq!(cal.edited, cal.base);

        app.stage(&[("tps_dead_low", 25), ("tps_dead_high", 75)])
            .unwrap();
        let cal = app.calibration.as_ref().unwrap();
        assert_eq!(cal.edited.value("tps_dead_low"), Some(25));
        assert_eq!(cal.edited.value("tps_dead_high"), Some(75));
        assert_eq!(cal.base.value("tps_dead_low"), Some(20), "only staged");
    }

    #[test]
    fn pedal_capture_keeps_worst_case() {
        let mut app = app_with(test_image("KLS7230S", 0x0109));
        let start = |app: &mut KlsApp, position| {
            app.capture = Some(Capture {
                pedal: Pedal::Throttle,
                position,
                started: Instant::now() - CAPTURE_DURATION,
                min: u8::MAX,
                max: u8::MIN,
                samples: 0,
            });
        };

        start(&mut app, PedalPosition::Released);
        for ad in [40, 44, 41, 42, 40] {
            app.handle_event(telemetry_with_pedals(ad, 0));
        }
        app.tick_capture();
        start(&mut app, PedalPosition::Pressed);
        for ad in [215, 212, 214, 216, 215] {
            app.handle_event(telemetry_with_pedals(ad, 0));
        }
        app.tick_capture();
        assert_eq!(app.throttle.released, Some(44));
        assert_eq!(app.throttle.pressed, Some(212));
        assert_eq!(app.brake.released, None);

        // Too few samples: nothing is recorded.
        start(&mut app, PedalPosition::Released);
        app.handle_event(telemetry_with_pedals(90, 0));
        app.tick_capture();
        assert_eq!(app.throttle.released, Some(44));
        assert!(app.capture.is_none());

        // A new controller starts over.
        app.handle_event(WorkerEvent::Connected {
            port_name: "test".into(),
            responding: true,
        });
        assert_eq!(app.throttle.pressed, None);
    }

    #[test]
    fn simple_mode_hides_advanced_parameters() {
        assert!(find_param("max_speed").unwrap().is_basic());
        assert!(!find_param("iq_kp").unwrap().is_basic());
        assert!(!find_param("hall_0deg").unwrap().is_basic());
        assert!(!Settings::default().advanced, "simple mode by default");
    }
}
