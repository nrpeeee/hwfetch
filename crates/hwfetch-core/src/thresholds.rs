//! Every temperature / power / fan threshold and bar scale in one place.
//! All temperatures are degrees Celsius; conversion to °F happens only when text is formatted.

/// At or above this a temperature is drawn "hot".
pub const HOT_TEMP_C: f64 = 80.0;
/// A reading outside (0, this) is a sensor glitch, not a temperature.
pub const MAX_PLAUSIBLE_TEMP_C: f64 = 125.0;
/// Temperature bars run from `TEMP_BAR_MIN_C` (empty) to `TEMP_BAR_MAX_C` (full).
pub const TEMP_BAR_MIN_C: f32 = 30.0;
pub const TEMP_BAR_MAX_C: f32 = 100.0;
/// Package / board power bars are full at this many watts.
pub const POWER_BAR_MAX_W: f32 = 250.0;
/// Sensors-tab fan bars and hero tiles are full at this many RPM. High enough for laptop
/// blower fans (Acer WMI, Dell SMM), which spin far faster than desktop fans.
pub const FAN_BAR_MAX_RPM: f32 = 6000.0;
/// The dashboard's CPU / GPU cards show the fan against a desktop-sized scale instead, so a
/// typical 1,500 RPM fan does not look idle. Different on purpose from `FAN_BAR_MAX_RPM`.
pub const DASHBOARD_CPU_FAN_BAR_MAX_RPM: f64 = 3000.0;
pub const DASHBOARD_GPU_FAN_BAR_MAX_RPM: f64 = 3500.0;
/// GPU core clock bars are full at this many MHz.
pub const GPU_CLOCK_BAR_MAX_MHZ: f64 = 3000.0;

/// Drives run cooler than CPUs and GPUs and throttle earlier, so they get their own limits.
pub const DRIVE_HOT_C: f64 = 70.0;
pub const DRIVE_TEMP_BAR_MIN_C: f64 = 20.0;
pub const DRIVE_TEMP_BAR_MAX_C: f64 = 100.0;

// Bar scales are used as divisors and ordering matters: a bad edit fails the build, not a test.
const _: () = {
    assert!(TEMP_BAR_MIN_C < TEMP_BAR_MAX_C);
    assert!((TEMP_BAR_MIN_C as f64) < HOT_TEMP_C);
    assert!(HOT_TEMP_C <= TEMP_BAR_MAX_C as f64);
    assert!((TEMP_BAR_MAX_C as f64) < MAX_PLAUSIBLE_TEMP_C);
    assert!(DRIVE_TEMP_BAR_MIN_C < DRIVE_TEMP_BAR_MAX_C);
    assert!(DRIVE_TEMP_BAR_MIN_C < DRIVE_HOT_C);
    assert!(DRIVE_HOT_C <= DRIVE_TEMP_BAR_MAX_C);
    assert!(POWER_BAR_MAX_W > 0.0);
    assert!(FAN_BAR_MAX_RPM > 0.0);
    assert!(DASHBOARD_CPU_FAN_BAR_MAX_RPM > 0.0);
    assert!(DASHBOARD_GPU_FAN_BAR_MAX_RPM > 0.0);
    assert!(GPU_CLOCK_BAR_MAX_MHZ > 0.0);
};
