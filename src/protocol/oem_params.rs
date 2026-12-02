//! Kelly KLS calibration parameter catalog.
//!
//! Byte offsets, widths and value ranges of the fields in the calibration image.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::calibration::{CalImage, Encoding};
use Encoding::{Ascii, Bit, Hex, U8, U16};
use OemCategory::{Control, Features, Motor, Vehicle};

/// Oldest supported KLS firmware.
pub const MIN_SUPPORTED_FW: u16 = 0x104;
/// Firmware from which the current (wider) value ranges apply.
const FW_CURRENT_RANGES: u16 = 0x109;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OemCategory {
    Vehicle,
    Motor,
    Control,
    Features,
}

#[derive(Debug, Clone, Copy)]
pub struct ParamDef {
    /// Byte offset in the 512-byte calibration image.
    pub offset: u16,
    pub encoding: Encoding,
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub category: OemCategory,
    pub unit: &'static str,
    pub is_critical: bool,
    /// Named values; empty for plain numbers.
    pub options: &'static [(u32, &'static str)],
    range: (u32, u32),
    /// Range for firmware older than 0x0109.
    legacy_range: Option<(u32, u32)>,
    since: u16,
    /// First firmware on which the field may be edited; `None` = read-only.
    writable_since: Option<u16>,
}

impl ParamDef {
    const fn new(
        offset: u16,
        encoding: Encoding,
        key: &'static str,
        label: &'static str,
        category: OemCategory,
    ) -> Self {
        Self {
            offset,
            encoding,
            key,
            label,
            description: "",
            category,
            unit: "",
            is_critical: false,
            options: &[],
            range: (0, 1),
            legacy_range: None,
            since: MIN_SUPPORTED_FW,
            writable_since: Some(MIN_SUPPORTED_FW),
        }
    }

    const fn range(mut self, min: u32, max: u32) -> Self {
        self.range = (min, max);
        self
    }

    const fn legacy_range(mut self, min: u32, max: u32) -> Self {
        self.legacy_range = Some((min, max));
        self
    }

    const fn unit(mut self, unit: &'static str) -> Self {
        self.unit = unit;
        self
    }

    const fn options(mut self, options: &'static [(u32, &'static str)]) -> Self {
        self.options = options;
        self
    }

    const fn since(mut self, fw: u16) -> Self {
        self.since = fw;
        self.writable_since = Some(fw);
        self
    }

    const fn read_only(mut self) -> Self {
        self.writable_since = None;
        self
    }

    const fn writable_since(mut self, fw: u16) -> Self {
        self.writable_since = Some(fw);
        self
    }

    const fn critical(mut self) -> Self {
        self.is_critical = true;
        self
    }

    const fn describe(mut self, description: &'static str) -> Self {
        self.description = description;
        self
    }

    pub fn is_bool(&self) -> bool {
        matches!(self.encoding, Bit(_))
    }

    /// Shown in simple mode: the everyday settings, not motor setup or loop tuning.
    pub fn is_basic(&self) -> bool {
        BASIC_KEYS.contains(&self.key)
    }

    /// Does the connected firmware know this field?
    pub fn available(&self, image: &CalImage) -> bool {
        image.fw_version() >= self.since
    }

    pub fn writable(&self, image: &CalImage) -> bool {
        image.check_supported().is_ok()
            && self
                .writable_since
                .is_some_and(|fw| image.fw_version() >= fw)
    }

    /// Allowed value range for the given controller.
    pub fn bounds(&self, image: &CalImage) -> (u32, u32) {
        if matches!(self.key, "low_volt" | "over_volt") {
            return image.voltage_limits().unwrap_or(self.range);
        }
        match self.legacy_range {
            Some(legacy) if image.fw_version() < FW_CURRENT_RANGES => legacy,
            _ => self.range,
        }
    }

    /// Check a new value for this field against the controller it is meant for.
    pub fn validate(&self, image: &CalImage, value: u32) -> Result<(), String> {
        if !self.available(image) || !self.writable(image) {
            return Err(format!("{} is read-only on this controller", self.label));
        }
        let (min, max) = self.bounds(image);
        if value < min || value > max {
            return Err(format!("{}: {value} is outside {min}..{max}", self.label));
        }
        if !self.options.is_empty() && !self.options.iter().any(|(v, _)| *v == value) {
            return Err(format!("{}: {value} is not a valid choice", self.label));
        }
        Ok(())
    }
}

/// Parameters shown in simple mode. Everything else (motor and sensor setup, Hall tables,
/// control loop gains, RC input, ...) is only shown in advanced mode.
const BASIC_KEYS: &[&str] = &[
    // Identity
    "module_name",
    "serial_number",
    "sw_version",
    "ctrl_volt",
    // Battery and current limits
    "low_volt",
    "over_volt",
    "motor_current_pct",
    "battery_current_pct",
    // Throttle and brake pedals
    "tps_dead_low",
    "tps_dead_high",
    "tps_fwd_map",
    "tps_rev_map",
    "brake_type",
    "brake_dead_low",
    "brake_dead_high",
    // Speed limits
    "max_speed",
    "max_fwd_speed_pct",
    "max_rev_speed_pct",
    "three_speed",
    "midspeed_forw",
    "midspeed_rev",
    "lowspeed_forw",
    "lowspeed_rev",
    // Temperature protection
    "high_temp_cut",
    "high_temp_resume",
    "high_temp_start",
    "high_temp_weak_pct",
    // Ramps and regen
    "accel_time",
    "accel_rls_time",
    "brake_time",
    "brake_rls_time",
    "brk_ad_brk_pct",
    "rls_tps_brk_pct",
    "ntl_brk_pct",
    "brk_sw_brk_pct",
    "change_dir_brk_pct",
    // Features
    "brake_h_pedal",
    "ntl_h_pedal",
    "three_gears_switch",
    "boost",
    "cruise",
    "anti_slip",
];

pub fn get_all_param_defs() -> &'static [ParamDef] {
    &PARAM_DEFS
}

pub fn find_param(key: &str) -> Option<&'static ParamDef> {
    PARAM_DEFS.iter().find(|d| d.key == key)
}

/// Fields whose value differs between `base` and `new`, with both values.
pub fn changed_params(base: &CalImage, new: &CalImage) -> Vec<(&'static ParamDef, u32, u32)> {
    PARAM_DEFS
        .iter()
        .filter_map(|def| {
            let old = base.get(def.offset, def.encoding)?;
            let value = new.get(def.offset, def.encoding)?;
            (old != value).then_some((def, old, value))
        })
        .collect()
}

/// Validate all pending edits, including fields that only make sense in relation to each other.
pub fn validate_changes(base: &CalImage, new: &CalImage) -> Result<(), Vec<String>> {
    const ORDERED: [(&str, &str); 6] = [
        ("low_volt", "over_volt"),
        ("tps_dead_low", "tps_dead_high"),
        ("brake_dead_low", "brake_dead_high"),
        ("high_temp_start", "high_temp_cut"),
        ("high_temp_resume", "high_temp_cut"),
        ("line_hall_low_err", "line_hall_high_err"),
    ];

    let changes = changed_params(base, new);
    let mut errors: Vec<String> = changes
        .iter()
        .filter_map(|(def, _, value)| def.validate(base, *value).err())
        .collect();

    for (low, high) in ORDERED {
        if !changes
            .iter()
            .any(|(d, _, _)| d.key == low || d.key == high)
        {
            continue;
        }
        if let (Some(l), Some(h)) = (new.value(low), new.value(high))
            && l >= h
        {
            let label = |key| find_param(key).map_or(key, |d| d.label);
            errors.push(format!(
                "{} ({l}) must be below {} ({h})",
                label(low),
                label(high)
            ));
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Profile file. Version 1 files (without `format`) stored values under wrong addresses and
/// must never be written to a controller, so they are rejected on import.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParamProfile {
    pub format: u32,
    pub module_name: String,
    pub serial_number: String,
    pub sw_version: String,
    /// Decoded values by parameter key.
    pub values: BTreeMap<String, u32>,
    /// Full 512-byte image as hex, kept as a reference backup.
    pub raw_image: String,
}

const PROFILE_FORMAT: u32 = 2;

impl ParamProfile {
    pub fn from_image(image: &CalImage) -> Self {
        Self {
            format: PROFILE_FORMAT,
            module_name: image.module_name(),
            serial_number: image.text(12, Hex(4)),
            sw_version: image.text(16, Hex(4)),
            values: PARAM_DEFS
                .iter()
                .filter(|d| d.available(image))
                .filter_map(|d| Some((d.key.to_string(), image.get(d.offset, d.encoding)?)))
                .collect(),
            raw_image: image.to_hex(),
        }
    }

    /// Stage the profile's values on `image`. Returns a message for each value not applied.
    pub fn apply_to(&self, image: &mut CalImage) -> Vec<String> {
        let mut skipped = Vec::new();
        for (key, &value) in &self.values {
            let Some(def) = find_param(key) else {
                skipped.push(format!("{key}: unknown parameter"));
                continue;
            };
            if image.get(def.offset, def.encoding) == Some(value) {
                continue;
            }
            match def.validate(image, value) {
                Ok(()) => image.set(def.offset, def.encoding, value),
                Err(e) => skipped.push(e),
            }
        }
        skipped
    }

    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn from_json(json: &str) -> Result<Self, String> {
        let profile: Self = serde_json::from_str(json).map_err(|e| {
            format!("Not a valid profile (profiles from older app versions used wrong addresses and cannot be imported): {e}")
        })?;
        if profile.format != PROFILE_FORMAT {
            return Err(format!("Unsupported profile format {}", profile.format));
        }
        Ok(profile)
    }
}

// rustfmt would explode this table to one argument per line.
#[rustfmt::skip]
pub static PARAM_DEFS: [ParamDef; 105] = [
    ParamDef::new(0, Ascii(8), "module_name", "Module Name", Vehicle)
        .read_only()
        .describe("Controller hardware model designation (e.g. KLS7230S). Read-only factory identifier."),
    ParamDef::new(8, Ascii(4), "user_name", "User Name", Vehicle)
        .read_only()
        .describe("Custom factory customer variant code / firmware identifier."),
    ParamDef::new(12, Hex(4), "serial_number", "Serial Number", Vehicle)
        .read_only()
        .describe("Unique factory hardware serial number."),
    ParamDef::new(16, Hex(4), "sw_version", "Software Version", Vehicle)
        .read_only()
        .describe("Controller firmware version number."),
    ParamDef::new(23, U16, "ctrl_volt", "Controller Volt", Vehicle)
        .range(0, 144)
        .unit("V")
        .read_only()
        .describe("Nominal battery pack voltage rating (e.g. 72V). Read-only hardware specification."),
    ParamDef::new(29, U16, "hall_galv", "Hall Galvanometer Rate", Vehicle)
        .range(0, 1000)
        .unit("A")
        .since(0x109)
        .read_only()
        .describe("Internal Hall galvanometer current sensor scale rating in Amperes."),
    ParamDef::new(31, U16, "phase_curr_max_ad", "PhaseCurr Max AD", Vehicle)
        .range(409, 2048)
        .unit("AD")
        .since(0x109)
        .read_only()
        .describe("Maximum ADC raw sampling value corresponding to peak phase current."),
    ParamDef::new(82, U8, "brake_sw_level", "Brake_SW_Level", Vehicle)
        .range(0, 255)
        .since(0x109)
        .read_only()
        .describe("Active hardware level configuration for brake switch inputs."),
    ParamDef::new(498, U8, "j_can_address", "J CAN Address", Vehicle)
        .range(0, 253)
        .since(0x109)
        .describe("Preferred J1939 CAN node address (0-253)."),
    ParamDef::new(25, U16, "low_volt", "Low Volt", Vehicle)
        .range(18, 180)
        .unit("V")
        .critical()
        .describe("Minimum battery voltage cut-off (V). If battery voltage drops below this threshold for 5s, power cutback occurs to protect cells from over-discharge."),
    ParamDef::new(27, U16, "over_volt", "Over Volt", Vehicle)
        .range(18, 180)
        .unit("V")
        .critical()
        .describe("Maximum battery voltage limit (V). Controller shuts down motor drive and disables regen if battery voltage exceeds this threshold to prevent over-charging or MOSFET failure."),
    ParamDef::new(37, U8, "motor_current_pct", "Motor_Current%", Vehicle)
        .range(20, 100)
        .unit("%")
        .critical()
        .describe("Maximum motor phase current limit as a percentage (20-100%) of controller peak current. Directly scales peak acceleration torque."),
    ParamDef::new(38, U8, "battery_current_pct", "Battery_Current%", Vehicle)
        .range(20, 100)
        .unit("%")
        .critical()
        .describe("Maximum battery current limit as a percentage (20-100%) of maximum battery current. Protects battery BMS and limits total DC power draw from battery."),
    ParamDef::new(56, U8, "identify_angle", "Identify Angle", Vehicle)
        .range(85, 170)
        .options(&[(85, "Normal (85)"), (170, "Identify on restart (170)")])
        .critical()
        .describe("Set to 170 to calibrate the angle sensor at the next power-up (THE MOTOR SPINS). Returns to 85 by itself once calibration succeeds."),
    ParamDef::new(92, U8, "tps_low_err", "TPS Low Err", Vehicle)
        .range(0, 20)
        .unit("%")
        .describe("Throttle lower error threshold (0-20%). Triggers TPS error code if throttle voltage falls below this percentage (20% = 1.0V)."),
    ParamDef::new(93, U8, "tps_high_err", "TPS High Err", Vehicle)
        .range(80, 100)
        .unit("%")
        .describe("Throttle upper error threshold (80-100%). Triggers TPS error code if throttle voltage exceeds this percentage (95% = 4.75V) to detect shorted signals."),
    ParamDef::new(95, U8, "tps_type", "TPS Type", Vehicle)
        .range(1, 2)
        .options(&[(1, "0-5V (1)"), (2, "Hall active pedal (2)")])
        .critical()
        .describe("Type of throttle sensor: plain 0-5V signal, or an active Hall pedal."),
    ParamDef::new(96, U8, "tps_dead_low", "TPS Dead Low", Vehicle)
        .range(0, 60)
        .unit("%")
        .legacy_range(5, 40)
        .critical()
        .describe("Throttle start deadzone lower limit (0-60%). Throttle output stays at 0% until pedal is pressed past this percentage (20% = 1.0V)."),
    ParamDef::new(97, U8, "tps_dead_high", "TPS Dead High", Vehicle)
        .range(40, 100)
        .unit("%")
        .legacy_range(60, 95)
        .critical()
        .describe("Throttle full-power deadzone upper limit. Throttle reaches 100% output when the pedal reaches this percentage (80% = 4.0V)."),
    ParamDef::new(98, U8, "tps_fwd_map", "TPS Fwd MAP", Vehicle)
        .range(0, 100)
        .unit("%")
        .describe("Forward throttle response curve midpoint (0-100%). Adjusts throttle sensitivity curve shape at 50% pedal position (higher value = punchier initial response)."),
    ParamDef::new(99, U8, "tps_rev_map", "TPS Rev MAP", Vehicle)
        .range(0, 100)
        .unit("%")
        .describe("Reverse throttle response curve midpoint (0-100%). Adjusts reverse throttle curve shape at 50% pedal position."),
    ParamDef::new(100, U8, "brake_type", "Brake Type", Vehicle)
        .range(0, 2)
        .options(&[(0, "None (0)"), (1, "0-5V (1)"), (2, "Hall active pedal (2)")])
        .since(0x106)
        .describe("Type of analog brake sensor: not fitted, plain 0-5V signal, or an active Hall pedal."),
    ParamDef::new(101, U8, "brake_dead_low", "Brake Dead Low", Vehicle)
        .range(5, 40)
        .unit("%")
        .since(0x106)
        .describe("Analog brake pedal lower deadzone limit (5-40%). Regen braking starts when pedal exceeds this percentage (20% = 1.0V)."),
    ParamDef::new(102, U8, "brake_dead_high", "Brake Dead High", Vehicle)
        .range(60, 95)
        .unit("%")
        .since(0x106)
        .describe("Analog brake pedal upper deadzone limit (60-95%). Maximum regen torque is reached when pedal reaches this percentage (80% = 4.0V)."),
    ParamDef::new(105, U16, "max_output_fre", "Max Output Fre", Vehicle)
        .range(50, 1200)
        .unit("Hz")
        .legacy_range(50, 1000)
        .describe("Maximum electrical fundamental output frequency (50-1200 Hz). Limits maximum achievable motor electrical frequency."),
    ParamDef::new(107, U16, "max_speed", "Max Speed", Vehicle)
        .range(0, 16000)
        .unit("RPM")
        .legacy_range(0, 8000)
        .describe("Motor maximum mechanical speed limit in RPM (0-16000 RPM). Limits top vehicle speed."),
    ParamDef::new(109, U8, "max_fwd_speed_pct", "Max Fwd Speed %", Vehicle)
        .range(0, 100)
        .unit("%")
        .legacy_range(20, 100)
        .describe("Maximum forward speed limit as a percentage (0-100%) of Motor Max Speed."),
    ParamDef::new(110, U8, "max_rev_speed_pct", "Max Rev Speed %", Vehicle)
        .range(0, 100)
        .unit("%")
        .legacy_range(20, 100)
        .describe("Maximum reverse speed limit as a percentage (0-100%) of Motor Max Speed."),
    ParamDef::new(111, U8, "midspeed_forw", "MidSpeed Forw Speed %", Vehicle)
        .range(0, 100)
        .unit("%")
        .since(0x109)
        .describe("Maximum forward speed in middle speed gear (0-100%) when 3-speed switch is enabled."),
    ParamDef::new(112, U8, "midspeed_rev", "MidSpeed Rev Speed %", Vehicle)
        .range(0, 100)
        .unit("%")
        .since(0x109)
        .describe("Maximum reverse speed in middle speed gear (0-100%) when 3-speed switch is enabled."),
    ParamDef::new(113, U8, "lowspeed_forw", "LowSpeed Forw Speed %", Vehicle)
        .range(0, 100)
        .unit("%")
        .since(0x109)
        .describe("Maximum forward speed in low speed gear (0-100%) when 3-speed switch is enabled."),
    ParamDef::new(114, U8, "lowspeed_rev", "LowSpeed Rev Speed %", Vehicle)
        .range(0, 100)
        .unit("%")
        .since(0x109)
        .describe("Maximum reverse speed in low speed gear (0-100%) when 3-speed switch is enabled."),
    ParamDef::new(126, U8, "three_speed", "Three Speed", Vehicle)
        .range(0, 2)
        .options(&[(0, "Normal (0)"), (1, "Two speed (1)"), (2, "Three speed (2)")])
        .since(0x109)
        .describe("Number of selectable speed gears."),
    ParamDef::new(127, U8, "pwm_frequency", "PWM Frequency", Vehicle)
        .range(5, 20)
        .unit("kHz")
        .legacy_range(10, 20)
        .since(0x105)
        .critical()
        .describe("PWM modulation frequency in kHz (e.g. 6, 10 or 20)."),
    ParamDef::new(180, U8, "aircraft_remote", "Aircraft Remote", Vehicle)
        .range(0, 1)
        .options(&[(0, "Disabled (0)"), (1, "Enabled (1)")])
        .since(0x109)
        .critical()
        .describe("Takes the throttle from an RC (aircraft) remote receiver."),
    ParamDef::new(181, U8, "aircraft_cnt_err", "Aircraft Cnt Err", Vehicle)
        .range(0, 255)
        .since(0x109)
        .describe("How far the RC remote count may lie outside Aircraft Min/Max Cnt and still be accepted."),
    ParamDef::new(182, U16, "aircraft_min_cnt", "Aircraft Min Cnt", Vehicle)
        .range(0, 20000)
        .since(0x109)
        .describe("RC remote count corresponding to minimum throttle."),
    ParamDef::new(184, U16, "aircraft_max_cnt", "Aircraft Max Cnt", Vehicle)
        .range(0, 20000)
        .since(0x109)
        .describe("RC remote count corresponding to maximum throttle."),
    ParamDef::new(128, U16, "iq_kp", "IQ Kp", Control)
        .range(0, 32767)
        .legacy_range(0, 15000)
        .since(0x105)
        .describe("Proportional gain (Kp) for Q-axis (torque) current loop at low speed (<400 RPM). Higher values speed up torque response but may cause startup vibration."),
    ParamDef::new(130, U16, "iq_ki", "IQ Ki", Control)
        .range(0, 32767)
        .legacy_range(0, 15000)
        .since(0x105)
        .describe("Integral gain (Ki) for Q-axis (torque) current loop at low speed (<400 RPM). Improves steady-state current accuracy."),
    ParamDef::new(134, U16, "id_kp", "ID Kp", Control)
        .range(0, 32767)
        .legacy_range(0, 15000)
        .since(0x105)
        .describe("Proportional gain (Kp) for D-axis (flux) current loop at low speed (<400 RPM). Controls field weakening and d-axis current response."),
    ParamDef::new(136, U16, "id_ki", "ID Ki", Control)
        .range(0, 32767)
        .legacy_range(0, 15000)
        .since(0x105)
        .describe("Integral gain (Ki) for D-axis (flux) current loop at low speed (<400 RPM). Enhances flux control stability."),
    ParamDef::new(138, U16, "id_err", "ID Err", Control)
        .range(15000, 32767)
        .since(0x109)
        .critical()
        .describe("D-axis current loop output limit."),
    ParamDef::new(200, U16, "hs_acqr_kp", "HS_ACQR_Kp", Control)
        .range(0, 32767)
        .since(0x109)
        .describe("Proportional gain of the Q-axis current loop while accelerating with field weakening at high speed."),
    ParamDef::new(202, U16, "hs_acqr_ki", "HS_ACQR_Ki", Control)
        .range(0, 32767)
        .since(0x109)
        .describe("Integral gain of the Q-axis current loop while accelerating with field weakening at high speed."),
    ParamDef::new(204, U16, "hs_acdr_kp", "HS_ACDR_Kp", Control)
        .range(0, 32767)
        .since(0x109)
        .describe("Proportional gain of the D-axis current loop while accelerating with field weakening at high speed."),
    ParamDef::new(206, U16, "hs_acdr_ki", "HS_ACDR_Ki", Control)
        .range(0, 32767)
        .since(0x109)
        .describe("Integral gain of the D-axis current loop while accelerating with field weakening at high speed."),
    ParamDef::new(226, U8, "brk_ad_brk_pct", "BRK_AD Brk %", Control)
        .range(0, 50)
        .unit("%")
        .since(0x106)
        .describe("Analog brake pedal regen strength (0-50%). Sets maximum braking torque percentage when using analog brake pedal regen."),
    ParamDef::new(227, U8, "anti_theft_pct", "Anti-theft Current", Control)
        .range(0, 30)
        .unit("%")
        .since(0x109)
        .describe("Anti-theft locking torque strength (0-30%). Percentage of maximum current used to lock motor rotor when alarm is triggered."),
    ParamDef::new(228, U16, "brk_speed_limit", "Brk_Speed Limit", Control)
        .range(0, 500)
        .unit("RPM")
        .since(0x109)
        .describe("Minimum motor speed threshold (0-500 RPM) to activate regen braking. Regen automatically disengages below this RPM."),
    ParamDef::new(230, U8, "rls_tps_brk_pct", "RLS_TPS Brk %", Control)
        .range(0, 50)
        .unit("%")
        .describe("Throttle release (off-throttle / overrun) regen braking strength (0-50%). Provides engine-braking effect when releasing throttle."),
    ParamDef::new(231, U8, "ntl_brk_pct", "NTL Brk %", Control)
        .range(0, 50)
        .unit("%")
        .describe("Neutral gear regen braking strength (0-50%). Sets braking torque percentage when vehicle is rolling in neutral."),
    ParamDef::new(239, U8, "accel_time", "Accel Time", Control)
        .range(1, 250)
        .unit("x0.1s")
        .describe("Drive torque ramp-up time (1-250 = 0.1s to 25.0s). Time taken for torque to rise from 0 to maximum. Lower value = faster throttle acceleration."),
    ParamDef::new(240, U8, "accel_rls_time", "Accel Rls Time", Control)
        .range(1, 250)
        .unit("x0.1s")
        .describe("Drive torque release delay time (1-250 = 0.1s to 25.0s). Time taken for drive torque to ramp down from maximum to 0 upon releasing throttle."),
    ParamDef::new(241, U8, "brake_time", "Brake Time", Control)
        .range(1, 250)
        .unit("x0.1s")
        .describe("Braking torque ramp-up time (1-250 = 0.1s to 25.0s). Time taken for regen braking torque to ramp up from 0 to maximum. Provides smooth braking onset."),
    ParamDef::new(242, U8, "brake_rls_time", "Brake Rls Time", Control)
        .range(1, 250)
        .unit("x0.1s")
        .describe("Braking torque release delay time (1-250 = 0.1s to 25.0s). Time taken for regen braking torque to decay from maximum to 0."),
    ParamDef::new(243, U8, "brk_sw_brk_pct", "BRK_SW Brk %", Control)
        .range(0, 50)
        .unit("%")
        .describe("Digital brake switch regen braking strength (0-50%). Braking torque percentage when brake switch input is activated."),
    ParamDef::new(244, U8, "change_dir_brk_pct", "Change Dir Brk %", Control)
        .range(0, 50)
        .unit("%")
        .since(0x105)
        .describe("Direction change (plugging) regen braking strength (0-50%). Braking torque applied when switching FWD/REV while moving."),
    ParamDef::new(245, U8, "compensation", "Compensation %", Control)
        .range(0, 100)
        .unit("%")
        .since(0x109)
        .describe("Hill-hold / anti-slip compensation torque percentage (0-100%). Provides hold torque to prevent rolling backward on inclines."),
    ParamDef::new(246, U16, "ivt_brk_max", "IVT BRK Max", Control)
        .range(0, 10000)
        .unit("RPM")
        .since(0x109)
        .describe("Maximum motor RPM limit (0-10000 RPM) allowing direction change plugging regen braking."),
    ParamDef::new(248, U16, "ivt_brk_min", "IVT BRK Min", Control)
        .range(0, 5000)
        .unit("RPM")
        .since(0x109)
        .describe("Minimum motor RPM limit (0-5000 RPM) required to engage direction change plugging regen braking."),
    ParamDef::new(250, U16, "torque_speed_kp", "Torque Speed Kp", Control)
        .range(0, 10000)
        .describe("Proportional gain (Kp) for Q-axis loop in Torque Mode at low speed (<400 RPM). Tunes startup responsiveness."),
    ParamDef::new(252, U16, "torque_speed_ki", "Torque Speed Ki", Control)
        .range(0, 500)
        .describe("Integral gain (Ki) for Q-axis loop in Torque Mode at low speed (<400 RPM). Tunes steady-state torque accuracy."),
    ParamDef::new(254, U16, "speed_err_limit", "Speed Err Limit", Control)
        .range(50, 4000)
        .describe("Speed loop error signal limit (50-4000) for torque mode control loops."),
    ParamDef::new(258, U16, "motor_nom_curr", "Motor Nominal Curr", Motor)
        .range(0, 1000)
        .unit("A")
        .since(0x109)
        .critical()
        .describe("Motor nominal current setting during auto-identification (0-1000 A). Set to match motor rated current for proper parameter identification."),
    ParamDef::new(268, U8, "motor_poles", "Motor Poles", Motor)
        .range(2, 128)
        .critical()
        .describe("Number of motor magnetic poles (2-128 = 2x pole pairs). Crucial for accurate RPM calculation and electrical commutation."),
    ParamDef::new(269, U8, "speed_sensor_type", "Speed Sensor Type", Motor)
        .range(2, 4)
        .options(&[(2, "Hall (2)"), (3, "Resolver (3)"), (4, "Line Hall (4)")])
        .critical()
        .describe("Type of rotor position sensor. Line Hall means a linear sin/cos Hall sensor."),
    ParamDef::new(270, U16, "encoder_pulses", "Encoder Pulses", Motor)
        .range(0, 65535)
        .since(0x109)
        .critical()
        .describe("Encoder pulses per revolution (ABZ encoder)."),
    ParamDef::new(272, U8, "resolver_poles", "Resolver Poles", Motor)
        .range(2, 32)
        .critical()
        .describe("Resolver pole count (pole pairs x 2)."),
    ParamDef::new(310, U16, "min_excitation", "Min Excitation Current", Motor)
        .range(0, 100)
        .unit("A")
        .legacy_range(0, 250)
        .describe("Minimum excitation current coefficient (0-100 A) for field weakening. If 0, field weakening speed boost is inactive."),
    ParamDef::new(318, U8, "motor_temp_sensor", "Motor Temp Sensor", Motor)
        .range(0, 2)
        .legacy_range(0, 1)
        .options(&[(0, "None (0)"), (1, "KTY84-130/150 (1)"), (2, "KTY83-122 (2)")])
        .describe("Thermistor fitted in the motor. Select None to run without motor temperature sensing."),
    ParamDef::new(319, U8, "high_temp_cut", "High Temp Cut", Motor)
        .range(60, 170)
        .unit("°C")
        .critical()
        .describe("Motor over-temperature shutdown threshold (60-170 °C). Controller stops driving if motor temperature exceeds this value."),
    ParamDef::new(320, U8, "high_temp_resume", "High Temp Resume", Motor)
        .range(60, 170)
        .unit("°C")
        .describe("Motor over-temperature recovery threshold (60-170 °C). Controller resumes operation once motor cools down to this temp."),
    ParamDef::new(321, U8, "high_temp_start", "High Temp Str", Motor)
        .range(0, 170)
        .unit("°C")
        .since(0x106)
        .describe("Motor high-temperature current foldback start threshold (0-170 °C). Drive current begins ramping down above this temp."),
    ParamDef::new(322, U8, "high_temp_weak_pct", "High Temp Weak %", Motor)
        .range(0, 100)
        .unit("%")
        .since(0x106)
        .describe("Motor high-temperature foldback strength percentage (0-100%). Defines current reduction percentage between start and cutoff temp."),
    ParamDef::new(332, U16, "line_hall_zero", "Line Hall Zero", Motor)
        .range(1, 1023)
        .since(0x105)
        .describe("Sine/Cosine sensor zero-point voltage calibration value (1-1023). Formula: Zero V = Value / 1024 * 5V."),
    ParamDef::new(334, U16, "line_hall_amp", "Line Hall Amplitude", Motor)
        .range(1, 1023)
        .since(0x105)
        .describe("Expected sine/cosine sensor amplitude (1024 counts = 5V). Signals deviating by more than 25% raise a fault."),
    ParamDef::new(336, U16, "line_hall_high_err", "Line Hall High Err", Motor)
        .range(1, 1023)
        .since(0x105)
        .describe("Sine/Cosine sensor high-amplitude error threshold limit (1-1023). Triggers angle sensor fault if amplitude exceeds this."),
    ParamDef::new(338, U16, "line_hall_low_err", "Line Hall Low Err", Motor)
        .range(1, 1023)
        .since(0x105)
        .describe("Sine/Cosine sensor low-amplitude error threshold limit (1-1023). Triggers angle sensor fault if amplitude drops below this."),
    ParamDef::new(340, U8, "swap_motor_phase", "Swap Motor Phase", Motor)
        .range(0, 255)
        .writable_since(0x109)
        .critical()
        .describe("Motor phase swapping status flag for sine/cosine sensor alignment. 0: Disabled; 1: Enabled; 255: Identification error."),
    ParamDef::new(341, U16, "resolver_init_angle", "Resolver Init Angle", Motor)
        .range(0, 65535)
        .writable_since(0x109)
        .critical()
        .describe("Synchro initial angle reference point (0-65535) for sine/cosine or magnetic encoder position alignment."),
    ParamDef::new(343, U8, "hall_0deg", "0° Hall value", Motor)
        .range(0, 7)
        .writable_since(0x109)
        .critical()
        .describe("Hall sensor sequence value at 0° electrical angle. Auto-generated during self-identification."),
    ParamDef::new(344, U8, "hall_60deg", "60° Hall value", Motor)
        .range(0, 7)
        .writable_since(0x109)
        .critical()
        .describe("Hall sensor sequence value at 60° electrical angle. Auto-generated during self-identification."),
    ParamDef::new(345, U8, "hall_120deg", "120° Hall value", Motor)
        .range(0, 7)
        .writable_since(0x109)
        .critical()
        .describe("Hall sensor sequence value at 120° electrical angle. Auto-generated during self-identification."),
    ParamDef::new(346, U8, "hall_180deg", "180° Hall value", Motor)
        .range(0, 7)
        .writable_since(0x109)
        .critical()
        .describe("Hall sensor sequence value at 180° electrical angle. Auto-generated during self-identification."),
    ParamDef::new(347, U8, "hall_240deg", "240° Hall value", Motor)
        .range(0, 7)
        .writable_since(0x109)
        .critical()
        .describe("Hall sensor sequence value at 240° electrical angle. Auto-generated during self-identification."),
    ParamDef::new(348, U8, "hall_300deg", "300° Hall value", Motor)
        .range(0, 7)
        .writable_since(0x109)
        .critical()
        .describe("Hall sensor sequence value at 300° electrical angle. Auto-generated during self-identification."),
    ParamDef::new(349, U8, "fwd_ha_rising", "Forward HA Rising edge", Motor)
        .range(0, 7)
        .writable_since(0x109)
        .critical()
        .describe("Forward direction Hall-A rising edge sequence value. Auto-generated during self-identification."),
    ParamDef::new(350, U8, "fwd_ha_falling", "Forward HA Falling edge", Motor)
        .range(0, 7)
        .writable_since(0x109)
        .critical()
        .describe("Forward direction Hall-A falling edge sequence value. Auto-generated during self-identification."),
    ParamDef::new(351, U8, "rev_ha_rising", "Reverse HA Rising edge", Motor)
        .range(0, 7)
        .writable_since(0x109)
        .critical()
        .describe("Reverse direction Hall-A rising edge sequence value. Auto-generated during self-identification."),
    ParamDef::new(352, U8, "rev_ha_falling", "Reverse HA Falling edge", Motor)
        .range(0, 7)
        .writable_since(0x109)
        .critical()
        .describe("Reverse direction Hall-A falling edge sequence value. Auto-generated during self-identification."),
    ParamDef::new(20, Bit(0), "startup_h_pedal", "Startup H-Pedal", Features)
        .critical()
        .describe("High-Pedal Protection on Startup (HPD). When enabled, prevents accidental runaway if throttle is pressed when powering on controller."),
    ParamDef::new(20, Bit(1), "brake_h_pedal", "Brake H-Pedal", Features)
        .describe("Brake High-Pedal Protection. When enabled, letting go of the brake with the throttle pressed raises a fault and stops the motor output."),
    ParamDef::new(20, Bit(2), "ntl_h_pedal", "NTL H-Pedal", Features)
        .describe("Neutral High-Pedal Protection. When enabled, prevents accidental starting if throttle is pressed while shifting gears out of neutral."),
    ParamDef::new(20, Bit(4), "joystick", "Joystick", Features)
        .since(0x105)
        .critical()
        .describe("Joystick Throttle Mode. Enables bi-directional 0-5V joystick (0-2.5V = Reverse, 2.5V = Neutral, 2.5V-5V = Forward)."),
    ParamDef::new(20, Bit(5), "exchange_ab", "Exchange AB", Features)
        .since(0x109)
        .critical()
        .describe("Swaps encoder A/B channels (ABZ encoder)."),
    ParamDef::new(20, Bit(6), "three_gears_switch", "Three Gears Switch", Features)
        .describe("Three-Gear Operating Switch. Enabled: FWD / Neutral / REV 3-position gear selection; Disabled: Forward only."),
    ParamDef::new(20, Bit(7), "boost", "Boost", Features)
        .describe("Boost Switch Mode. Enabled: Connecting Pin 2 (Brake_AN) to 12V triggers full boost power regardless of throttle position; Disabled: Pin 2 operates variable regen."),
    ParamDef::new(21, Bit(0), "foot_switch", "Foot Switch", Features)
        .critical()
        .describe("Throttle Enable Microswitch (Foot_SW). Enabled: Pin 15 must be connected to 12V for throttle output to be active."),
    ParamDef::new(21, Bit(1), "sw_level", "SW Level", Features)
        .read_only()
        .describe("Digital Switch Input Voltage Level Logic. Enabled (Checked): High active (12V = ON); Disabled (Unchecked): Low active (0V / GND = ON)."),
    ParamDef::new(21, Bit(3), "controller_type_kim", "Controller Type KIM", Features)
        .read_only()
        .describe("Controller internal variant selection bit. Checked: KIM model family logic; Unchecked: HIM model family logic."),
    ParamDef::new(21, Bit(4), "cruise", "Cruise", Features)
        .since(0x105)
        .describe("Cruise Control Function. Enabled: Holding steady throttle for >3s enters cruise mode. Automatically disengages if eRPM drops below 4000 or brake is hit."),
    ParamDef::new(21, Bit(5), "anti_theft_en", "Anti-theft", Features)
        .since(0x109)
        .describe("Alarm function that occupies the Foot_SW input; leave Foot Switch disabled while it is on."),
    ParamDef::new(21, Bit(6), "anti_slip", "Anti-Slip", Features)
        .since(0x109)
        .describe("Bidirectional Anti-Slip Hill Hold. Enabled: Controller detects backward rollback from standstill and applies braking/hold torque to prevent vehicle from slipping."),
    ParamDef::new(21, Bit(7), "change_direction", "Change Direction", Features)
        .critical()
        .describe("Motor Rotation Direction Swap. Enabled: Reverses motor direction after auto-identification without swapping physical motor phase wires."),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::calibration::test_image;

    #[test]
    fn fields_are_unique_and_do_not_overlap() {
        let mut used = vec![0u8; 512];
        let mut keys = std::collections::BTreeSet::new();
        for def in get_all_param_defs() {
            assert!(keys.insert(def.key), "duplicate key {}", def.key);
            for (byte, mask) in def.encoding.touched(def.offset) {
                assert_eq!(used[byte] & mask, 0, "{} overlaps", def.key);
                used[byte] |= mask;
            }
        }
    }

    #[test]
    fn basic_keys_exist() {
        for key in BASIC_KEYS {
            assert!(find_param(key).is_some(), "unknown basic key {key}");
        }
    }

    #[test]
    fn bounds_follow_controller() {
        let image = test_image("KLS7230S", 0x0109);
        assert_eq!(find_param("over_volt").unwrap().bounds(&image), (18, 90));
        assert_eq!(find_param("tps_dead_low").unwrap().bounds(&image), (0, 60));
        let old = test_image("KLS7230S", 0x0106);
        assert_eq!(find_param("tps_dead_low").unwrap().bounds(&old), (5, 40));
        assert!(!find_param("hall_0deg").unwrap().writable(&old));
        assert!(!find_param("three_speed").unwrap().available(&old));
        assert!(!find_param("module_name").unwrap().writable(&image));
    }

    #[test]
    fn rejects_bad_edits() {
        let base = test_image("KLS7230S", 0x0109);
        let set = |key: &str, v: u32| {
            let mut img = base.clone();
            let d = find_param(key).unwrap();
            img.set(d.offset, d.encoding, v);
            validate_changes(&base, &img)
        };
        assert!(set("over_volt", 88).is_ok());
        assert!(set("over_volt", 91).is_err());
        assert!(set("low_volt", 86).is_err(), "above over_volt");
        assert!(set("identify_angle", 100).is_err());
        assert!(set("ctrl_volt", 48).is_err(), "read-only");
    }

    #[test]
    fn profile_roundtrip_and_legacy_rejection() {
        let mut image = test_image("KLS7230S", 0x0109);
        let profile = ParamProfile::from_image(&image);
        let back = ParamProfile::from_json(&profile.to_json().unwrap()).unwrap();
        let before = image.clone();
        assert!(back.apply_to(&mut image).is_empty());
        assert_eq!(image, before);

        let mut edited = back.clone();
        edited.values.insert("max_speed".into(), 5000);
        edited.values.insert("over_volt".into(), 500);
        assert_eq!(edited.apply_to(&mut image).len(), 1);
        assert_eq!(image.value("max_speed"), Some(5000));

        assert!(
            ParamProfile::from_json(r#"{"vehicle_name":"x","values":{"25":18},"text_values":{}}"#)
                .is_err()
        );
    }
}
