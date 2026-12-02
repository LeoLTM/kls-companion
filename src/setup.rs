//! Setup helpers: stored user settings, conversion of raw parameter values to real units,
//! vehicle speed and the throttle/brake deadzone suggestions of the calibration wizard.

use serde::{Deserialize, Serialize};

use crate::protocol::calibration::CalImage;
use crate::protocol::kls::KlsTelemetry;
use crate::protocol::oem_params::ParamDef;

/// Key under which [`Settings`] are stored by eframe.
pub const STORAGE_KEY: &str = "kls_companion";

const MM_PER_INCH: f64 = 25.4;
const KM_PER_MILE: f64 = 1.609_344;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SpeedUnit {
    #[default]
    Kmh,
    Mph,
}

impl SpeedUnit {
    pub fn label(self) -> &'static str {
        match self {
            SpeedUnit::Kmh => "km/h",
            SpeedUnit::Mph => "mph",
        }
    }
}

/// Settings kept between sessions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Show every parameter instead of only the everyday ones.
    pub advanced: bool,
    /// Drive wheel diameter including the tyre; 0 = not set.
    pub wheel_diameter_mm: f64,
    /// Motor revolutions per wheel revolution (1 for hub motors).
    pub gear_ratio: f64,
    pub speed_unit: SpeedUnit,
    /// Controller that was written to but not yet confirmed as power-cycled.
    /// Kept across restarts so the reminder cannot get lost.
    pub pending_power_cycle: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            advanced: false,
            wheel_diameter_mm: 0.0,
            gear_ratio: 1.0,
            speed_unit: SpeedUnit::Kmh,
            pending_power_cycle: None,
        }
    }
}

impl Settings {
    pub fn speed_configured(&self) -> bool {
        self.wheel_diameter_mm > 0.0 && self.gear_ratio > 0.0
    }

    pub fn wheel_diameter_in(&self) -> f64 {
        self.wheel_diameter_mm / MM_PER_INCH
    }

    pub fn set_wheel_diameter_in(&mut self, inches: f64) {
        self.wheel_diameter_mm = inches * MM_PER_INCH;
    }

    /// Distance per motor revolution in the selected unit's distance (km or miles).
    fn distance_per_motor_rev(&self) -> Option<f64> {
        if !self.speed_configured() {
            return None;
        }
        let km = std::f64::consts::PI * self.wheel_diameter_mm / 1e6 / self.gear_ratio;
        Some(match self.speed_unit {
            SpeedUnit::Kmh => km,
            SpeedUnit::Mph => km / KM_PER_MILE,
        })
    }

    /// Vehicle speed at the given motor RPM, in the selected unit.
    pub fn speed_at(&self, rpm: f64) -> Option<f64> {
        Some(rpm * 60.0 * self.distance_per_motor_rev()?)
    }

    /// Motor RPM needed for the given vehicle speed in the selected unit.
    pub fn rpm_for(&self, speed: f64) -> Option<f64> {
        Some(speed / 60.0 / self.distance_per_motor_rev()?)
    }

    pub fn format_speed(&self, rpm: f64) -> Option<String> {
        let speed = self.speed_at(rpm)?;
        Some(format!("{speed:.1} {}", self.speed_unit.label()))
    }
}

/// Pedal position in percent of 5 V, as used by the deadzone parameters.
pub fn pct_to_volts(pct: f64) -> f64 {
    pct * 5.0 / 100.0
}

/// Raw pedal AD value (0..255 = 0..5 V) as a percentage.
pub fn ad_to_pct(ad: u8) -> f64 {
    ad as f64 * 100.0 / 255.0
}

/// Parameters given in percent of the 0..5 V pedal signal.
const PEDAL_PCT_KEYS: &[&str] = &[
    "tps_low_err",
    "tps_high_err",
    "tps_dead_low",
    "tps_dead_high",
    "brake_dead_low",
    "brake_dead_high",
];

/// Speed limits in percent of `max_speed`.
const SPEED_PCT_KEYS: &[&str] = &[
    "max_fwd_speed_pct",
    "max_rev_speed_pct",
    "midspeed_forw",
    "midspeed_rev",
    "lowspeed_forw",
    "lowspeed_rev",
];

/// Parameters in motor RPM.
const RPM_KEYS: &[&str] = &["max_speed", "brk_speed_limit", "ivt_brk_max", "ivt_brk_min"];

/// `value` of `def` in a unit people think in, e.g. "2.5 s" for an `x0.1s` field.
/// `image` supplies related values (Max Speed, Motor Poles).
pub fn real_value(
    def: &ParamDef,
    value: u32,
    image: &CalImage,
    settings: &Settings,
) -> Option<String> {
    let key = def.key;
    if def.unit == "x0.1s" {
        return Some(format!("{:.1} s", value as f64 / 10.0));
    }
    if PEDAL_PCT_KEYS.contains(&key) {
        return Some(format!("{:.2} V", pct_to_volts(value as f64)));
    }
    if RPM_KEYS.contains(&key) {
        return settings.format_speed(value as f64);
    }
    if SPEED_PCT_KEYS.contains(&key) {
        let rpm = image.value("max_speed")? as f64 * value as f64 / 100.0;
        return Some(match settings.format_speed(rpm) {
            Some(speed) => format!("{rpm:.0} RPM, {speed}"),
            None => format!("{rpm:.0} RPM"),
        });
    }
    if key == "max_output_fre" {
        let rpm = max_rpm_for_frequency(value, image.value("motor_poles")?)?;
        return Some(format!("max. {rpm:.0} RPM"));
    }
    if key == "motor_poles" && value.is_multiple_of(2) {
        return Some(format!("{} pole pairs", value / 2));
    }
    None
}

/// Highest mechanical RPM the electrical frequency limit allows with `poles` motor poles.
pub fn max_rpm_for_frequency(hz: u32, poles: u32) -> Option<f64> {
    let pole_pairs = poles / 2;
    (pole_pairs > 0).then(|| hz as f64 * 60.0 / pole_pairs as f64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pedal {
    Throttle,
    Brake,
}

impl Pedal {
    pub fn label(self) -> &'static str {
        match self {
            Pedal::Throttle => "Throttle",
            Pedal::Brake => "Brake",
        }
    }

    /// Dead Low / Dead High parameter keys.
    pub fn keys(self) -> (&'static str, &'static str) {
        match self {
            Pedal::Throttle => ("tps_dead_low", "tps_dead_high"),
            Pedal::Brake => ("brake_dead_low", "brake_dead_high"),
        }
    }

    pub fn read(self, t: &KlsTelemetry) -> u8 {
        match self {
            Pedal::Throttle => t.throttle,
            Pedal::Brake => t.brake_pedal,
        }
    }
}

/// Distance kept from the measured positions so noise and wear do not reach them.
pub const DEADZONE_MARGIN_PCT: f64 = 5.0;
/// Pedal travel below this is treated as a wiring problem.
const MIN_TRAVEL_PCT: f64 = 20.0;
/// Minimum usable range between Dead Low and Dead High.
const MIN_SPAN_PCT: u32 = 10;

/// Suggested Dead Low and Dead High (in %) for a pedal that reads `released_ad` at rest and
/// `pressed_ad` when fully pressed, within the controller's allowed bounds.
pub fn suggest_deadzones(
    released_ad: u8,
    pressed_ad: u8,
    low_bounds: (u32, u32),
    high_bounds: (u32, u32),
) -> Result<(u32, u32), String> {
    let released = ad_to_pct(released_ad);
    let pressed = ad_to_pct(pressed_ad);
    let volts = |pct: f64| format!("{:.2} V", pct_to_volts(pct));

    if pressed < released + MIN_TRAVEL_PCT {
        return Err(format!(
            "The signal only changes from {} to {} between released and pressed. Expected at least {} \
             more when pressed. Check the wiring and the pedal type, and repeat the measurement.",
            volts(released),
            volts(pressed),
            volts(MIN_TRAVEL_PCT)
        ));
    }

    let low = ((released + DEADZONE_MARGIN_PCT).ceil() as u32).max(low_bounds.0);
    if low > low_bounds.1 {
        return Err(format!(
            "The released pedal reads {}, but Dead Low can be at most {}% ({}). Check the pedal \
             and its supply.",
            volts(released),
            low_bounds.1,
            volts(low_bounds.1 as f64)
        ));
    }
    let high = ((pressed - DEADZONE_MARGIN_PCT).floor().max(0.0) as u32).min(high_bounds.1);
    if high < high_bounds.0 {
        return Err(format!(
            "The fully pressed pedal only reaches {}, but Dead High must be at least {}% ({}).",
            volts(pressed),
            high_bounds.0,
            volts(high_bounds.0 as f64)
        ));
    }
    if high < low + MIN_SPAN_PCT {
        return Err(format!(
            "Too little usable pedal travel ({low}% to {high}%). Check the pedal and repeat the \
             measurement."
        ));
    }
    Ok((low, high))
}

/// Warnings if the measured throttle positions would trigger the controller's pedal error.
pub fn throttle_error_warnings(released_ad: u8, pressed_ad: u8, image: &CalImage) -> Vec<String> {
    let mut warnings = Vec::new();
    let released = ad_to_pct(released_ad);
    let pressed = ad_to_pct(pressed_ad);
    if let Some(low_err) = image.value("tps_low_err")
        && released < low_err as f64
    {
        warnings.push(format!(
            "The released throttle ({:.2} V) is below TPS Low Err ({low_err}%, {:.2} V): the \
             controller will report a pedal error.",
            pct_to_volts(released),
            pct_to_volts(low_err as f64)
        ));
    }
    if let Some(high_err) = image.value("tps_high_err")
        && pressed > high_err as f64
    {
        warnings.push(format!(
            "The fully pressed throttle ({:.2} V) is above TPS High Err ({high_err}%, {:.2} V): \
             the controller will report a pedal error.",
            pct_to_volts(pressed),
            pct_to_volts(high_err as f64)
        ));
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::calibration::test_image;
    use crate::protocol::oem_params::find_param;

    fn configured() -> Settings {
        Settings {
            wheel_diameter_mm: 660.0,
            ..Settings::default()
        }
    }

    #[test]
    fn speed_conversion() {
        let mut s = Settings::default();
        assert_eq!(s.speed_at(1000.0), None, "no wheel set");

        s = configured();
        // 660 mm wheel: 2.0735 m per revolution, 1000 RPM = 124.4 km/h.
        let kmh = s.speed_at(1000.0).unwrap();
        assert!((kmh - 124.407).abs() < 0.01, "{kmh}");
        assert!((s.rpm_for(kmh).unwrap() - 1000.0).abs() < 1e-9);

        s.gear_ratio = 4.0;
        assert!((s.speed_at(1000.0).unwrap() - kmh / 4.0).abs() < 1e-9);

        s.speed_unit = SpeedUnit::Mph;
        assert!((s.speed_at(1000.0).unwrap() - kmh / 4.0 / KM_PER_MILE).abs() < 1e-9);

        s.set_wheel_diameter_in(26.0);
        assert!((s.wheel_diameter_mm - 660.4).abs() < 1e-9);
    }

    #[test]
    fn real_values() {
        let image = test_image("KLS7230S", 0x0109);
        let s = Settings::default();
        let real =
            |key: &str, v: u32, s: &Settings| real_value(find_param(key).unwrap(), v, &image, s);

        assert_eq!(real("accel_time", 25, &s).as_deref(), Some("2.5 s"));
        assert_eq!(real("tps_dead_low", 20, &s).as_deref(), Some("1.00 V"));
        assert_eq!(real("brake_dead_high", 80, &s).as_deref(), Some("4.00 V"));
        assert_eq!(real("max_speed", 4000, &s), None, "needs a wheel size");
        assert_eq!(
            real("max_fwd_speed_pct", 50, &s).as_deref(),
            Some("2000 RPM")
        );
        assert_eq!(real("motor_poles", 8, &s).as_deref(), Some("4 pole pairs"));
        assert_eq!(real("motor_current_pct", 80, &s), None);

        let s = configured();
        assert_eq!(real("max_speed", 1000, &s).as_deref(), Some("124.4 km/h"));
        assert_eq!(
            real("max_fwd_speed_pct", 25, &s).as_deref(),
            Some("1000 RPM, 124.4 km/h")
        );
    }

    #[test]
    fn frequency_limit() {
        assert_eq!(max_rpm_for_frequency(400, 8), Some(6000.0));
        assert_eq!(max_rpm_for_frequency(400, 0), None);
        assert_eq!(max_rpm_for_frequency(400, 1), None);
    }

    #[test]
    fn deadzone_suggestions() {
        let pct = |p: f64| (p * 255.0 / 100.0).round() as u8;
        // Typical Hall throttle: 0.8 V released, 4.2 V pressed.
        assert_eq!(
            suggest_deadzones(pct(16.0), pct(84.0), (0, 60), (40, 100)),
            Ok((22, 78))
        );
        // Bounds win over the margin.
        assert_eq!(suggest_deadzones(0, 255, (5, 40), (60, 95)), Ok((5, 95)));
        // Barely moving signal, inverted pedal, released too high, pressed too low.
        assert!(suggest_deadzones(pct(20.0), pct(30.0), (0, 60), (40, 100)).is_err());
        assert!(suggest_deadzones(pct(80.0), pct(20.0), (0, 60), (40, 100)).is_err());
        assert!(suggest_deadzones(pct(40.0), pct(100.0), (5, 40), (60, 95)).is_err());
        assert!(suggest_deadzones(pct(10.0), pct(50.0), (5, 40), (60, 95)).is_err());
    }

    #[test]
    fn throttle_error_thresholds() {
        let mut image = test_image("KLS7230S", 0x0109);
        let set = |image: &mut CalImage, key, v| {
            let d = find_param(key).unwrap();
            image.set(d.offset, d.encoding, v);
        };
        set(&mut image, "tps_low_err", 10);
        set(&mut image, "tps_high_err", 90);
        assert!(throttle_error_warnings(40, 210, &image).is_empty());
        assert_eq!(throttle_error_warnings(10, 250, &image).len(), 2);
    }

    #[test]
    fn settings_survive_missing_fields() {
        let s: Settings = serde_json::from_str(r#"{"advanced":true}"#).unwrap();
        assert!(s.advanced);
        assert_eq!(s.gear_ratio, 1.0);
    }
}
