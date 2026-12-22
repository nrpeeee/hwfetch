use super::*;

/// Firmware placeholder strings (compared case-insensitively) that carry no information.
const PLACEHOLDER_STRINGS: [&str; 14] = [
    "to be filled by o.e.m.",
    "system product name",
    "system manufacturer",
    "system version",
    "default string",
    "none",
    "not applicable",
    "not specified",
    "unknown",
    "undefined",
    "n/a",
    "sku",
    "oem",
    "0",
];

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

pub(crate) fn clean_str(s: Option<String>) -> Option<String> {
    let stripped = s?
        .replace(['®', '™'], "")
        .replace("(R)", "")
        .replace("(r)", "")
        .replace("(TM)", "")
        .replace("(tm)", "");
    let v = collapse_whitespace(&stripped);
    if v.is_empty()
        || PLACEHOLDER_STRINGS
            .iter()
            .any(|p| v.eq_ignore_ascii_case(p))
    {
        None
    } else {
        Some(v)
    }
}

pub(crate) fn fmt_kb(kb: u32) -> String {
    if kb >= 1024 {
        format!("{:.1} MB", kb as f64 / 1024.0)
    } else {
        format!("{kb} KB")
    }
}

pub(crate) fn fmt_mem_speed(mtype: &str, mts: u32) -> String {
    if mtype.contains("DDR") {
        format!("{mts} MT/s ({} MHz)", mts / 2)
    } else {
        format!("{mts} MT/s")
    }
}

pub(crate) fn row_text(r: &InfoRow) -> String {
    if r.label.is_empty() {
        format!("    {}", r.val)
    } else {
        format!("{}: {}", r.label, r.val)
    }
}

pub(crate) fn join_clean(a: Option<String>, b: Option<String>) -> Option<String> {
    match (clean_str(a), clean_str(b)) {
        (Some(a), Some(b)) => {
            if b.to_lowercase().starts_with(&a.to_lowercase()) {
                Some(b)
            } else {
                Some(format!("{a} {b}"))
            }
        }
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub(crate) fn fmt_capacity(gb: f64) -> String {
    if !gb.is_finite() || gb <= 0.0 {
        return "0GB".to_string();
    }
    // 999.5 and up would round to "1000GB" in the GB branch, so it switches to TB there.
    if gb >= 999.5 {
        let tb = gb / 1000.0;
        if (tb - tb.round()).abs() < 0.08 {
            format!("{:.0}TB", tb.round())
        } else {
            format!("{tb:.1}TB")
        }
    } else {
        format!("{gb:.0}GB")
    }
}

/// Temperatures follow the Windows region: °F for the US measurement system, else °C.
pub(crate) fn fmt_temp(celsius: f64) -> String {
    let (value, unit) = display_temp(celsius, use_fahrenheit());
    format!("{value} {unit}")
}

pub(crate) fn fmt_sensor(kind: SensorKind, v: f64) -> String {
    match kind {
        SensorKind::Temp => fmt_temp(v),
        SensorKind::Fan => format!("{:.0} RPM", non_negative(v)),
        SensorKind::Power => format!("{:.1} W", non_negative(v)),
        SensorKind::Load => format!("{:.0} %", non_negative(v)),
        SensorKind::Clock => format!("{:.0} MHz", non_negative(v)),
    }
}

/// Counter wraparound or a malformed value must never render as NaN or a negative rate.
fn non_negative(v: f64) -> f64 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

pub(crate) fn fmt_rate(bps: f64) -> (String, &'static str) {
    let bps = non_negative(bps);
    if bps >= 1_048_576.0 {
        (format!("{:.1}", bps / 1_048_576.0), "MB/s")
    } else {
        (format!("{:.1}", bps / 1024.0), "KB/s")
    }
}

pub(crate) fn fmt_total(bytes: f64) -> (String, &'static str) {
    let mb = non_negative(bytes) / 1_048_576.0;
    if mb >= 10_240.0 {
        (format!("{:.2}", mb / 1024.0), "GB")
    } else {
        (format!("{mb:.1}"), "MB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_strings_are_cleaned() {
        let clean = |s: &str| clean_str(Some(s.into()));
        assert_eq!(
            clean("  Intel(R)  Core(TM)   i7 "),
            Some("Intel Core i7".into())
        );
        assert_eq!(clean("To Be Filled By O.E.M."), None);
        assert_eq!(clean("   "), None);
        assert_eq!(clean_str(None), None);
    }

    #[test]
    fn a_maker_already_in_the_name_is_not_repeated() {
        let join = |a: &str, b: &str| join_clean(Some(a.into()), Some(b.into()));
        assert_eq!(join("ASUS", "Prime X670"), Some("ASUS Prime X670".into()));
        assert_eq!(join("ASUS", "asus Prime"), Some("asus Prime".into()));
        assert_eq!(join("Default string", "X670"), Some("X670".into()));
        assert_eq!(join_clean(None, None), None);
    }

    #[test]
    fn capacities_switch_units_before_rounding_up() {
        assert_eq!(fmt_capacity(512.1), "512GB");
        assert_eq!(fmt_capacity(999.4), "999GB");
        assert_eq!(fmt_capacity(999.6), "1TB");
        assert_eq!(fmt_capacity(1_500.0), "1.5TB");
        assert_eq!(fmt_capacity(2_000.4), "2TB");
        assert_eq!(fmt_capacity(f64::NAN), "0GB");
    }

    #[test]
    fn rates_and_totals_pick_their_unit() {
        assert_eq!(fmt_rate(1_536.0), ("1.5".into(), "KB/s"));
        assert_eq!(fmt_rate(1_048_576.0), ("1.0".into(), "MB/s"));
        assert_eq!(fmt_rate(-5.0), ("0.0".into(), "KB/s"));
        assert_eq!(fmt_total(5.0 * 1_048_576.0), ("5.0".into(), "MB"));
        assert_eq!(fmt_total(20.0 * 1_073_741_824.0), ("20.00".into(), "GB"));
    }

    #[test]
    fn sensor_values_never_show_nonsense() {
        assert_eq!(fmt_sensor(SensorKind::Fan, 1_234.4), "1234 RPM");
        assert_eq!(fmt_sensor(SensorKind::Power, -3.0), "0.0 W");
        assert_eq!(fmt_sensor(SensorKind::Load, f64::NAN), "0 %");
    }

    #[test]
    fn small_formats() {
        assert_eq!(fmt_kb(512), "512 KB");
        assert_eq!(fmt_kb(1_536), "1.5 MB");
        assert_eq!(fmt_mem_speed("DDR5", 6_000), "6000 MT/s (3000 MHz)");
        assert_eq!(fmt_mem_speed("HBM", 6_000), "6000 MT/s");
        assert_eq!(row_text(&InfoRow::new("", "part")), "    part");
        assert_eq!(row_text(&InfoRow::new("Board", "X")), "Board: X");
    }
}
