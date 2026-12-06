//! Temperature display unit (Celsius/Fahrenheit) chosen in settings.
//! A process-wide atomic: sensor code keeps delivering Celsius, every UI
//! display converts through this module once per draw/refresh tick.
use std::sync::atomic::{AtomicBool, Ordering};

static TEMP_FAHRENHEIT: AtomicBool = AtomicBool::new(false);

pub fn set_fahrenheit(on: bool) {
    TEMP_FAHRENHEIT.store(on, Ordering::Relaxed);
}

pub fn fahrenheit() -> bool {
    TEMP_FAHRENHEIT.load(Ordering::Relaxed)
}

/// Celsius reading -> display value in the chosen unit
pub fn temp(c: f64) -> f64 {
    if fahrenheit() {
        c * 9.0 / 5.0 + 32.0
    } else {
        c
    }
}

pub fn temp_unit() -> &'static str {
    if fahrenheit() {
        "°F"
    } else {
        "°C"
    }
}

/// Display value in the chosen unit -> Celsius (what the sensor and the
/// stored config use). Fan thresholds are configured in Celsius, so a
/// slider showing Fahrenheit must convert its value back on the way in.
pub fn to_celsius(v: f64) -> f64 {
    if fahrenheit() {
        (v - 32.0) * 5.0 / 9.0
    } else {
        v
    }
}

/// True for the "f" config value; anything else (including empty or a
/// broken file) stays on the Celsius default.
pub fn fahrenheit_from_cfg(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("f")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn celsius_is_the_default_and_conversion_round_trips() {
        set_fahrenheit(false);
        assert_eq!(temp(70.0), 70.0);
        assert_eq!(temp_unit(), "\u{b0}C");
        set_fahrenheit(true);
        assert!((temp(0.0) - 32.0).abs() < 1e-9);
        assert!((temp(100.0) - 212.0).abs() < 1e-9);
        assert_eq!(temp_unit(), "\u{b0}F");
        // a slider value in the display unit lands back on the Celsius
        // threshold the sensors and the config use
        assert!((to_celsius(temp(70.0)) - 70.0).abs() < 1e-9);
        set_fahrenheit(false);
    }

    #[test]
    fn only_f_selects_fahrenheit() {
        assert!(fahrenheit_from_cfg("f"));
        assert!(fahrenheit_from_cfg("F "));
        assert!(!fahrenheit_from_cfg("c"));
        assert!(!fahrenheit_from_cfg(""));
    }
}
