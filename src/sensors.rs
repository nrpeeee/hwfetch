//! Builds the "SENSORS" section and its hero tiles from native sensors.

use super::*;

const HERO_MIN_RATIO: f32 = 0.05;
const MAX_HERO_TILES: usize = 4;

/// Entry point: rows for the Sensors tab plus up to four hero tiles.
pub fn build_sensor_section(
    live: &LiveSensors,
    acpi: &[InfoRow],
    native: &[InfoRow],
) -> (InfoSection, Vec<HeroSensor>) {
    let mut rows = native.to_vec();
    rows.extend(acpi.iter().cloned());
    let heroes = build_heroes(live);
    (
        InfoSection {
            name: SectionId::Sensors.display().into(),
            rows,
        },
        heroes,
    )
}

/// Top-of-tab hero tiles built from live native sensors (up to `MAX_HERO_TILES`).
fn build_heroes(live: &LiveSensors) -> Vec<HeroSensor> {
    let (t_lo, t_hi) = (TEMP_BAR_MIN_C, TEMP_BAR_MAX_C);
    let (p_lo, p_hi) = (0.0, POWER_BAR_MAX_W);
    let (f_lo, f_hi) = (0.0, FAN_BAR_MAX_RPM);
    let candidates = [
        ("CPU TEMP", live.cpu_temp, SensorKind::Temp, t_lo, t_hi),
        ("CPU POWER", live.cpu_power, SensorKind::Power, p_lo, p_hi),
        ("GPU TEMP", live.gpu_temp, SensorKind::Temp, t_lo, t_hi),
        ("GPU POWER", live.gpu_power, SensorKind::Power, p_lo, p_hi),
        (
            "CPU FAN",
            live.cpu_fan.filter(|&v| v > 0.0),
            SensorKind::Fan,
            f_lo,
            f_hi,
        ),
        (
            "GPU FAN",
            live.gpu_fan.filter(|&v| v > 0.0),
            SensorKind::Fan,
            f_lo,
            f_hi,
        ),
    ];
    candidates
        .into_iter()
        .filter_map(|(title, value, kind, lo, hi)| {
            let v = value?;
            Some(HeroSensor {
                title: title.into(),
                display_val: fmt_sensor(kind, v),
                ratio: ((v as f32 - lo) / (hi - lo)).clamp(HERO_MIN_RATIO, 1.0),
                is_hot: kind == SensorKind::Temp && v >= HOT_TEMP_C,
            })
        })
        .take(MAX_HERO_TILES)
        .collect()
}
