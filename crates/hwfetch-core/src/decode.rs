//! Pure decoding / parsing helpers: no OS calls, no shared state, so they are unit-tested
//! on any platform: `cargo test -p hwfetch-core` (this crate has no Windows dependencies).

use crate::thresholds::MAX_PLAUSIBLE_TEMP_C;
use std::collections::HashMap;

// ---------- temperatures ----------

/// A die temperature outside (1, `MAX_PLAUSIBLE_TEMP_C`) deg C is a bogus register read.
pub fn plausible_die(t: f64) -> Option<f64> {
    (t > 1.0 && t < MAX_PLAUSIBLE_TEMP_C).then_some(t)
}

/// Celsius -> the unit shown in the UI: `(number text, unit text)`.
pub fn display_temp(celsius: f64, fahrenheit: bool) -> (String, &'static str) {
    let (val, unit) = if fahrenheit {
        (celsius * 9.0 / 5.0 + 32.0, "°F")
    } else {
        (celsius, "°C")
    };
    let clean = if val.round() == 0.0 { 0.0 } else { val };
    (format!("{clean:.0}"), unit)
}

/// Largest finite value of an iterator, `None` when it has none.
pub fn max_f64(values: impl IntoIterator<Item = f64>) -> Option<f64> {
    values
        .into_iter()
        .filter(|v| v.is_finite())
        .fold(None, |best, v| Some(best.map_or(v, |b| b.max(v))))
}

// ACPI thermal zones report tenths of a kelvin.
const DECIKELVIN_PER_KELVIN: f64 = 10.0;
const KELVIN_OFFSET: f64 = 273.15;
/// Zones outside this window (deg C) are bogus.
const PLAUSIBLE_ZONE_C: (f64, f64) = (-20.0, 130.0);

/// Converts a raw ACPI thermal-zone reading (tenths of a kelvin) to deg C; `None` if bogus.
pub fn acpi_zone_celsius(decikelvin: u32) -> Option<f64> {
    let (lo, hi) = PLAUSIBLE_ZONE_C;
    let celsius = (f64::from(decikelvin) / DECIKELVIN_PER_KELVIN) - KELVIN_OFFSET;
    (decikelvin > 0 && celsius > lo && celsius < hi).then_some(celsius)
}

// ---------- AMD / Zhaoxin register decoders ----------

/// Bits 17:16 (`CurTmpTjSel`), both set: the reading uses the shifted -49..206 range.
const AMD_TJ_SEL_MASK: u64 = 0x3_0000;
/// Zen only, bit 19 (`CurTmpRangeSel`): the same shifted range, selected another way.
const ZEN_RANGE_SEL_BIT: u64 = 0x8_0000;
const AMD_SHIFTED_RANGE_BIAS_C: f64 = 49.0;

/// `CUR_TMP` of an AMD temperature register: bits 31:21 in 1/8 deg C, less 49 when the register
/// says it uses the shifted range (the same rule as Linux k10temp's `get_raw_temp`).
fn amd_cur_temp(v: u64, range_sel_bit: u64) -> f64 {
    let c = ((v >> 21) & 0x7FF) as f64 * 0.125;
    let shifted = v & range_sel_bit != 0 || v & AMD_TJ_SEL_MASK == AMD_TJ_SEL_MASK;
    if shifted {
        c - AMD_SHIFTED_RANGE_BIAS_C
    } else {
        c
    }
}

/// Zen: SMN `THM_TCON_CUR_TMP`.
pub fn zen_celsius(v: u64, tctl_offset: f64) -> f64 {
    amd_cur_temp(v, ZEN_RANGE_SEL_BIT) - tctl_offset
}

/// K10 / family 15h `REPORTED_TEMPERATURE_CTL`.
pub fn k10_celsius(v: u64) -> Option<f64> {
    plausible_die(amd_cur_temp(v, 0))
}

/// K8 `THERMTRIP` status: bits 23:16 hold the sensor value, 49 above the real temperature.
const K8_THERMTRIP_BIAS_C: f64 = 49.0;
pub fn k8_celsius(v: u64) -> Option<f64> {
    plausible_die(((v >> 16) & 0xFF) as f64 - K8_THERMTRIP_BIAS_C)
}

/// Zhaoxin MSR `0x1423`: temperature in deg C in the low byte (not hardware-verified).
pub fn zhaoxin_celsius(raw: u64) -> Option<f64> {
    plausible_die((raw & 0xFF) as f64)
}

fn contains_model_token(haystack: &str, token: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(token) {
        let idx = start + rel;
        let end = idx + token.len();
        let prev_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        let next_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if prev_ok && next_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// k10temp's per-model Tctl offsets for first/second-gen Ryzen / Threadripper "X" parts.
pub fn amd_tctl_offset(cpu_name: &str) -> f64 {
    let n = cpu_name.to_uppercase();
    let has = |l: &[&str]| l.iter().any(|m| contains_model_token(&n, m));
    if has(&["1600X", "1700X", "1800X"]) {
        20.0
    } else if has(&[
        "1950X", "1920X", "1900X", "2920X", "2950X", "2970WX", "2990WX",
    ]) {
        27.0
    } else if has(&["2700X", "2600X"]) {
        10.0
    } else {
        0.0
    }
}

// ---------- Dell SMM fans ----------

/// Older Dell BIOSes report fan speed in units of this many RPM.
const DELL_FAN_UNIT_RPM: f64 = 30.0;
/// A nominal speed above this can only be plain RPM (dell-smm-hwmon's I8K_FAN_RPM_THRESHOLD).
const DELL_NOMINAL_RPM_THRESHOLD: u64 = 1000;

/// Factor that turns a raw Dell fan speed into RPM, judged from the nominal speeds the BIOS
/// lists for its fan states, as dell-smm-hwmon does. Without any usable nominal speed the
/// reading is taken as RPM, which is what current machines report.
pub fn dell_fan_multiplier(nominal: &[u64]) -> f64 {
    match nominal.iter().max() {
        Some(&max) if max > 0 && max <= DELL_NOMINAL_RPM_THRESHOLD => DELL_FAN_UNIT_RPM,
        _ => 1.0,
    }
}

/// Dell models (exact SMBIOS product names) on which fan calls must not be made at all, from
/// dell-smm-hwmon's `i8k_blacklist_fan_support_dmi_table` and `i8k_blacklist_fan_type_dmi_table`.
const DELL_BROKEN_FAN_MODELS: [&str; 8] = [
    // Any fan call freezes the whole machine for about 500 ms.
    "Inspiron 7720",
    "Vostro 3360",
    "XPS13 9333",
    "Dell System XPS L502X",
    // The fan-type call makes the fan speed go up and down at random. Without it the fans cannot
    // be told apart, so they are not read either.
    "Studio XPS 8000",
    "Studio XPS 8100",
    "Inspiron 580",
    "Inspiron 3505",
];

/// Whether the BIOS of this Dell model handles fan calls safely.
pub fn dell_fan_calls_are_safe(model: &str) -> bool {
    let model = model.trim();
    !DELL_BROKEN_FAN_MODELS.contains(&model)
}

// ---------- CPU performance counters ----------

/// `Processor Information` instance name ("group,number") -> its two numbers. The totals
/// ("0,_Total", "_Total") are not processors and give `None`.
pub fn processor_instance(name: &str) -> Option<(u32, u32)> {
    let (group, number) = name.split_once(',')?;
    Some((group.parse().ok()?, number.parse().ok()?))
}

// ---------- GPU performance counters ----------

const BYTES_PER_MIB: f64 = 1_048_576.0;

/// Adapter id inside a GPU counter instance name, e.g. `luid_0x00000000_0x0000D2E4`.
/// Engine instances look like `pid_123_luid_0x..._phys_0_eng_0_engtype_3D`, adapter-memory
/// instances like `luid_0x..._phys_0`.
pub fn gpu_luid(instance: &str) -> Option<&str> {
    let rest = &instance[instance.find("luid_")?..];
    let luid = &rest[..rest.find("_phys").unwrap_or(rest.len())];
    (luid.len() > "luid_".len()).then_some(luid)
}

pub fn gpu_engine_type(instance: &str) -> &str {
    instance.split_once("_engtype_").map_or("", |(_, t)| t)
}

/// Collapses the per-process / per-engine counters to one `(load %, VRAM MB)` pair.
/// Like Task Manager: load of an adapter = its busiest engine type, summed over processes.
/// `adapter` limits it to the adapter with that LUID (as in the instance names, any case).
/// Without one the busiest adapter wins; VRAM breaks ties.
pub fn aggregate_gpu(
    engines: &HashMap<String, f64>,
    memory: &HashMap<String, f64>,
    adapter: Option<&str>,
) -> Option<(f64, f64)> {
    let wanted =
        |inst| gpu_luid(inst).filter(|l: &&str| adapter.is_none_or(|a| l.eq_ignore_ascii_case(a)));
    let mut per_type: HashMap<(&str, &str), f64> = HashMap::new();
    for (inst, v) in engines {
        if v.is_finite()
            && *v >= 0.0
            && let Some(luid) = wanted(inst)
        {
            *per_type.entry((luid, gpu_engine_type(inst))).or_default() += *v;
        }
    }
    let mut adapters: HashMap<&str, (f64, f64)> = HashMap::new();
    for ((luid, _), v) in per_type {
        let a = adapters.entry(luid).or_default();
        // Clamp per engine type: sampling jitter can push a summed engine above 100%.
        a.0 = a.0.max(v.clamp(0.0, 100.0));
    }
    for (inst, bytes) in memory {
        if bytes.is_finite()
            && *bytes >= 0.0
            && let Some(luid) = wanted(inst)
        {
            adapters.entry(luid).or_default().1 += *bytes / BYTES_PER_MIB;
        }
    }
    adapters
        .into_values()
        .max_by(|a, b| {
            a.0.round()
                .total_cmp(&b.0.round())
                .then(a.1.total_cmp(&b.1))
        })
        .map(|(load, vram)| (load.clamp(0.0, 100.0), vram))
}

// ---------- names ----------

/// Short CPU name for the card title ("AMD Ryzen 7 9800X3D 8-Core Processor" -> "AMD Ryzen 7 9800X3D").
pub fn short_cpu(name: &str) -> String {
    name.split_whitespace()
        .filter(|w| !w.ends_with("-Core") && *w != "Processor" && *w != "CPU")
        .take_while(|w| !w.starts_with('@'))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------- Super I/O (LPC) chip tables and register decoding ----------
// Register layouts follow the Linux nct6775 / it87 hwmon drivers and LibreHardwareMonitor.
// Everything here is pure so it can be unit-tested without hardware.

/// Chip families the Super I/O reader understands (matched by chip ID).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SioFamily {
    /// Nuvoton NCT6779 and newer (hardware monitor in logical device 0x0B).
    Nuvoton,
    /// ITE IT86xx / IT87xx with 16-bit fan counters (hardware monitor in logical device 0x04).
    Ite,
}

#[derive(Clone, Copy, Debug)]
pub struct SioChip {
    pub family: SioFamily,
    pub name: &'static str,
    /// Number of temperature channels (ITE) the chip provides.
    pub temps: usize,
    /// Number of fan tachometers the chip provides (Nuvoton: 5 on NCT6779D, 6 up to NCT6795D,
    /// 7 from NCT6796D on, as in LibreHardwareMonitor).
    pub fans: usize,
    /// ITE IT8665E / IT8625E keep the sixth fan counter in alternate registers.
    pub alt_sixth_fan: bool,
}

impl SioFamily {
    /// Index of the tachometer wired to the CPU_FAN header. Nuvoton's first counter is SYSFANIN
    /// and its second CPUFANIN; on ITE chips the first one is the CPU fan.
    pub fn cpu_fan_index(self) -> usize {
        match self {
            SioFamily::Nuvoton => 1,
            SioFamily::Ite => 0,
        }
    }
}

/// Mask applied to a Nuvoton chip ID before matching (low 3 bits are the revision).
pub const NUVOTON_ID_MASK: u16 = 0xFFF8;

const fn nuvoton(name: &'static str, fans: usize) -> SioChip {
    SioChip {
        family: SioFamily::Nuvoton,
        name,
        temps: 0,
        fans,
        alt_sixth_fan: false,
    }
}

const fn ite(name: &'static str, temps: usize, fans: usize, alt_sixth_fan: bool) -> SioChip {
    SioChip {
        family: SioFamily::Ite,
        name,
        temps,
        fans,
        alt_sixth_fan,
    }
}

/// Nuvoton chip ID (revision bits masked off) -> chip. Only the NCT6779+ register layout is
/// implemented; the older NCT6775/6776 and the NCT610x/611x/612x families are left out on purpose.
pub fn nuvoton_chip(id: u16) -> Option<SioChip> {
    Some(match id & NUVOTON_ID_MASK {
        0xC560 => nuvoton("NCT6779D", 5),
        0xC800 => nuvoton("NCT6791D", 6),
        0xC910 => nuvoton("NCT6792D", 6),
        0xD120 => nuvoton("NCT6793D", 6),
        0xD350 => nuvoton("NCT6795D", 6),
        0xD420 => nuvoton("NCT6796D", 7),
        0xD450 => nuvoton("NCT6797D", 7),
        0xD428 => nuvoton("NCT6798D", 7),
        0xD800 => nuvoton("NCT6799D", 7),
        _ => return None,
    })
}

/// ITE chip ID -> chip (modern chips with 16-bit fan counters only).
pub fn ite_chip(id: u16) -> Option<SioChip> {
    Some(match id {
        0x8613 => ite("IT8613E", 4, 5, false),
        0x8620 => ite("IT8620E", 3, 5, false),
        0x8625 => ite("IT8625E", 3, 6, true),
        0x8628 => ite("IT8628E", 6, 6, false),
        0x8631 => ite("IT8631E", 2, 2, false),
        0x8638 => ite("IT8638E", 2, 2, false),
        0x8655 => ite("IT8655E", 6, 3, false),
        0x8665 => ite("IT8665E", 6, 6, true),
        0x8686 => ite("IT8686E", 7, 6, false),
        0x8688 => ite("IT8688E", 6, 6, false),
        0x8689 => ite("IT8689E", 6, 6, false),
        0x8696 => ite("IT8696E", 6, 6, false),
        0x8695 => ite("IT87952E", 3, 3, false),
        0x8733 => ite("IT8792E", 3, 3, false),
        0x8721 => ite("IT8721F", 3, 5, false),
        0x8728 => ite("IT8728F", 3, 5, false),
        0x8772 => ite("IT8772E", 3, 3, false),
        0x8790 => ite("IT8790E", 3, 3, false),
        _ => return None,
    })
}

/// ITE temperature register: a signed byte in degrees C; 0, negative and 127 mean "no sensor".
pub fn ite_temp_celsius(raw: u8) -> Option<f64> {
    let v = raw as i8;
    (v > 0 && v < i8::MAX).then_some(v as f64)
}

/// ITE 16-bit fan counter (low | high << 8) -> RPM. Counts of 0x3F or less are not a fan;
/// 0xFFFF is a stalled one.
pub fn ite_fan_rpm(count: u16) -> Option<f64> {
    const ITE_FAN_CLOCK: f64 = 1_350_000.0;
    const MIN_VALID_COUNT: u16 = 0x3F;
    match count {
        c if c <= MIN_VALID_COUNT => None,
        0xFFFF => Some(0.0),
        c => Some(ITE_FAN_CLOCK / (c as f64 * 2.0)),
    }
}

/// Nuvoton temperature word: high byte = degrees C, top bit of the low byte = half a degree.
/// Byte-sized registers are passed as `raw << 8`. Returns `None` outside a plausible range.
pub fn nuvoton_temp_celsius(raw: u16) -> Option<f64> {
    let halves = (raw as i16) >> 7;
    let c = halves as f64 / 2.0;
    (c > 0.0 && c < MAX_PLAUSIBLE_TEMP_C).then_some(c)
}

/// Nuvoton fan counter register: the 16-bit value is the RPM; 0 and 0xFFFF mean "no fan".
pub fn nuvoton_fan_rpm(raw: u16) -> Option<f64> {
    (raw != 0 && raw != 0xFFFF).then_some(raw as f64)
}

/// What a Nuvoton temperature source number measures (same indices on NCT6779 and newer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SioTempRole {
    System,
    CpuSocket,
    CpuPackage,
    Aux(u8),
}

pub fn nuvoton_temp_role(source: u8) -> Option<SioTempRole> {
    Some(match source {
        1 => SioTempRole::System,
        2 => SioTempRole::CpuSocket,
        3..=7 => SioTempRole::Aux(source - 3),
        16 => SioTempRole::CpuPackage,
        _ => return None,
    })
}

impl SioTempRole {
    pub fn label(self) -> String {
        match self {
            Self::System => "System temp".into(),
            Self::CpuSocket => "CPU socket temp".into(),
            Self::CpuPackage => "CPU package (PECI)".into(),
            Self::Aux(n) => format!("Aux temp {}", n + 1),
        }
    }
}

// ---------- system facts ----------

/// First build number of Windows 11. The registry's `ProductName` still says "Windows 10" on
/// Windows 11 (Microsoft never updated it), so the build decides.
const FIRST_WINDOWS_11_BUILD: u32 = 22000;

/// `ProductName` corrected for Windows 11, e.g. ("Windows 10 Pro", 26100) -> "Windows 11 Pro".
pub fn windows_product_name(product: &str, build: u32) -> String {
    let product = product.trim();
    if build >= FIRST_WINDOWS_11_BUILD
        && let Some(rest) = product.strip_prefix("Windows 10")
    {
        return format!("Windows 11{rest}");
    }
    product.to_string()
}

/// Uptime as "3d 4h 12m", "4h 12m" or "12m" (minutes are always shown, seconds never).
pub fn fmt_uptime(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs / 3_600 % 24, secs / 60 % 60);
    match (days, hours) {
        (0, 0) => format!("{minutes}m"),
        (0, h) => format!("{h}h {minutes}m"),
        (d, h) => format!("{d}d {h}h {minutes}m"),
    }
}

/// A duration as "2h 14m" or "14m" (battery time left).
pub fn fmt_hours_minutes(secs: u64) -> String {
    let (hours, minutes) = (secs / 3_600, secs / 60 % 60);
    if hours == 0 {
        format!("{minutes}m")
    } else {
        format!("{hours}h {minutes}m")
    }
}

/// Battery health: full-charge capacity as a percentage of the design capacity. `None` when
/// either is unknown. Can exceed 100 on a new battery; capped at 100 for display.
pub fn battery_health_pct(full_mwh: u32, design_mwh: u32) -> Option<f64> {
    (full_mwh > 0 && design_mwh > 0)
        .then(|| (f64::from(full_mwh) / f64::from(design_mwh) * 100.0).min(100.0))
}

// ---------- machine classification ----------

/// SMBIOS chassis types (`Win32_SystemEnclosure.ChassisTypes`) of portable machines: portable,
/// laptop, notebook, hand held, sub notebook, docking station, convertible, detachable, tablet
/// and the like. On these the embedded controller can sit on the Super I/O ports.
const PORTABLE_CHASSIS_TYPES: [u16; 11] = [8, 9, 10, 11, 12, 14, 18, 21, 30, 31, 32];

/// True when any reported chassis type is a portable one.
pub fn is_portable_chassis(types: &[u16]) -> bool {
    types.iter().any(|t| PORTABLE_CHASSIS_TYPES.contains(t))
}

// ---------- PowerShell ----------

/// `-EncodedCommand` argument for `script`: base64 of its UTF-16LE bytes. Passing the script
/// this way avoids every quoting problem between Rust, the command line and PowerShell.
pub fn powershell_encoded_command(script: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 0x3F) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, f64)]) -> HashMap<String, f64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn gpu_instance_names_are_split() {
        let e = "pid_123_luid_0x00000000_0x0000D2E4_phys_0_eng_0_engtype_3D";
        assert_eq!(gpu_luid(e), Some("luid_0x00000000_0x0000D2E4"));
        assert_eq!(gpu_engine_type(e), "3D");
        assert_eq!(gpu_luid("luid_0x0_0x1_phys_0"), Some("luid_0x0_0x1"));
        assert_eq!(gpu_luid("nonsense"), None);
        assert_eq!(gpu_engine_type("nonsense"), "");
    }

    #[test]
    fn gpu_load_is_busiest_engine_type_summed_over_processes() {
        let engines = map(&[
            ("pid_1_luid_0xA_0x1_phys_0_eng_0_engtype_3D", 30.0),
            ("pid_2_luid_0xA_0x1_phys_0_eng_0_engtype_3D", 25.0),
            ("pid_1_luid_0xA_0x1_phys_0_eng_1_engtype_Copy", 10.0),
        ]);
        let memory = map(&[("luid_0xA_0x1_phys_0", 2.0 * BYTES_PER_MIB)]);
        let (load, vram) = aggregate_gpu(&engines, &memory, None).unwrap();
        assert_eq!(load, 55.0);
        assert_eq!(vram, 2.0);
    }

    #[test]
    fn busiest_adapter_wins_and_load_is_clamped() {
        let engines = map(&[
            ("pid_1_luid_0xA_0x1_phys_0_eng_0_engtype_3D", 5.0),
            ("pid_1_luid_0xB_0x2_phys_0_eng_0_engtype_3D", 70.0),
            ("pid_2_luid_0xB_0x2_phys_0_eng_0_engtype_3D", 70.0),
        ]);
        let (load, _) = aggregate_gpu(&engines, &HashMap::new(), None).unwrap();
        assert_eq!(load, 100.0);
        assert!(aggregate_gpu(&HashMap::new(), &HashMap::new(), None).is_none());
    }

    #[test]
    fn a_chosen_adapter_is_not_replaced_by_a_busier_one() {
        let engines = map(&[
            ("pid_1_luid_0xA_0x1_phys_0_eng_0_engtype_3D", 5.0),
            ("pid_1_luid_0xB_0x2_phys_0_eng_0_engtype_3D", 70.0),
        ]);
        let memory = map(&[
            ("luid_0xA_0x1_phys_0", 3.0 * BYTES_PER_MIB),
            ("luid_0xC_0x3_phys_0", BYTES_PER_MIB),
        ]);
        let of = |luid| aggregate_gpu(&engines, &memory, Some(luid));
        assert_eq!(of("luid_0xa_0x1"), Some((5.0, 3.0)));
        // Idle: listed with its memory, but no process uses an engine.
        assert_eq!(of("luid_0xC_0x3"), Some((0.0, 1.0)));
        assert_eq!(of("luid_0xD_0x4"), None);
    }

    #[test]
    fn acpi_zones_convert_from_decikelvin() {
        assert!((acpi_zone_celsius(3332).unwrap() - 60.05).abs() < 0.01); // 333.2 K
        assert_eq!(acpi_zone_celsius(0), None);
        assert_eq!(acpi_zone_celsius(9000), None); // 626 °C
    }

    #[test]
    fn zen_register_decodes_with_range_bit_and_offset() {
        let raw = (400u64) << 21; // 400 * 0.125 = 50 °C
        assert_eq!(zen_celsius(raw, 0.0), 50.0);
        assert_eq!(zen_celsius(raw | 0x80000, 0.0), 1.0); // range bit: -49
        assert_eq!(zen_celsius(raw, 20.0), 30.0);
    }

    #[test]
    fn amd_tj_select_bits_shift_the_range_only_when_both_are_set() {
        let raw = (800u64) << 21; // 100 °C before the shift
        assert_eq!(zen_celsius(raw | 0x3_0000, 0.0), 51.0);
        assert_eq!(zen_celsius(raw | 0x1_0000, 0.0), 100.0);
        assert_eq!(zen_celsius(raw | 0x2_0000, 0.0), 100.0);
        assert_eq!(zen_celsius(raw | 0xB_0000, 0.0), 51.0); // both selectors: shifted once
        assert_eq!(k10_celsius(raw | 0x3_0000), Some(51.0));
        // Bit 19 means nothing on K10.
        assert_eq!(k10_celsius(raw | 0x8_0000), Some(100.0));
    }

    #[test]
    fn dell_models_with_broken_fan_calls_are_recognized() {
        assert!(!dell_fan_calls_are_safe("Inspiron 7720"));
        assert!(!dell_fan_calls_are_safe("Inspiron 580 ")); // the BIOS string has a trailing space
        assert!(!dell_fan_calls_are_safe("Dell System XPS L502X"));
        assert!(dell_fan_calls_are_safe("Inspiron 5805"));
        assert!(dell_fan_calls_are_safe("XPS 13 9310"));
        assert!(dell_fan_calls_are_safe(""));
    }

    #[test]
    fn k10_k8_and_zhaoxin_decoders_reject_garbage() {
        assert_eq!(k10_celsius(480u64 << 21), Some(60.0));
        assert_eq!(k10_celsius(0), None);
        assert_eq!(k8_celsius((110u64) << 16), Some(61.0)); // 110 - 49
        assert_eq!(k8_celsius(0), None); // -49
        assert_eq!(zhaoxin_celsius(55), Some(55.0));
        assert_eq!(zhaoxin_celsius(0), None);
        assert_eq!(zhaoxin_celsius(0xFF), None); // 255 °C
    }

    #[test]
    fn tctl_offsets_match_the_known_models() {
        assert_eq!(
            amd_tctl_offset("AMD Ryzen 7 1700X Eight-Core Processor"),
            20.0
        );
        assert_eq!(amd_tctl_offset("AMD Ryzen 7 2700X"), 10.0);
        for model in ["2920X", "2950X", "2970WX", "2990WX"] {
            assert_eq!(
                amd_tctl_offset(&format!("AMD Ryzen Threadripper {model} Processor")),
                27.0
            );
        }
        assert_eq!(amd_tctl_offset("AMD Ryzen Threadripper 1950X"), 27.0);
        assert_eq!(amd_tctl_offset("AMD Ryzen 7 9800X3D 8-Core Processor"), 0.0);
    }

    #[test]
    fn display_temp_and_max_helper() {
        assert_eq!(display_temp(100.0, true), ("212".into(), "°F"));
        assert_eq!(display_temp(60.4, false), ("60".into(), "°C"));
        assert_eq!(max_f64([1.0, 5.0, 3.0]), Some(5.0));
        assert_eq!(max_f64(Vec::<f64>::new()), None);
    }

    #[test]
    fn edge_cases_in_numeric_and_model_parsing() {
        assert_eq!(display_temp(-0.1, false), ("0".into(), "°C"));
        assert_eq!(max_f64([f64::NAN]), None);
        assert_eq!(max_f64([f64::NAN, 42.0, f64::INFINITY]), Some(42.0));
        assert_eq!(amd_tctl_offset("Intel Core i7-11700X"), 0.0);
        assert_eq!(amd_tctl_offset("AMD Ryzen 7 1700X3D"), 0.0);
        assert_eq!(gpu_luid("luid_"), None);

        let engines = map(&[("pid_1_luid_0xA_0x1_phys_0_eng_0_engtype_3D", f64::INFINITY)]);
        let memory = map(&[("luid_0xA_0x1_phys_0", f64::INFINITY)]);
        assert_eq!(aggregate_gpu(&engines, &memory, None), None);
    }

    #[test]
    fn cpu_names_are_shortened() {
        assert_eq!(
            short_cpu("AMD Ryzen 7 9800X3D 8-Core Processor"),
            "AMD Ryzen 7 9800X3D"
        );
        assert_eq!(
            short_cpu("Intel(R) Core(TM) i7-9700K CPU @ 3.60GHz"),
            "Intel(R) Core(TM) i7-9700K"
        );
    }
    #[test]
    fn super_io_chip_tables_match_known_ids() {
        assert_eq!(nuvoton_chip(0xD352).unwrap().name, "NCT6795D");
        assert_eq!(nuvoton_chip(0xD42B).unwrap().name, "NCT6798D");
        assert_eq!(nuvoton_chip(0xD423).unwrap().name, "NCT6796D");
        assert!(nuvoton_chip(0x1234).is_none());
        assert_eq!(ite_chip(0x8688).unwrap().fans, 6);
        assert!(ite_chip(0x8705).is_none());
    }

    #[test]
    fn ite_registers_decode() {
        assert_eq!(ite_temp_celsius(45), Some(45.0));
        assert_eq!(ite_temp_celsius(0), None);
        assert_eq!(ite_temp_celsius(0x80), None);
        assert_eq!(ite_temp_celsius(0x7F), None);
        assert_eq!(ite_fan_rpm(0x3F), None);
        assert_eq!(ite_fan_rpm(0xFFFF), Some(0.0));
        // 1,350,000 / (1125 * 2) = 600 RPM
        assert_eq!(ite_fan_rpm(1125), Some(600.0));
    }

    #[test]
    fn nuvoton_registers_decode() {
        // 0x2A80 = 42 degrees + half
        assert_eq!(nuvoton_temp_celsius(0x2A80), Some(42.5));
        // byte-sized register left-aligned: 0x27 reads 38 -> 38 << 8
        assert_eq!(nuvoton_temp_celsius(38 << 8), Some(38.0));
        assert_eq!(nuvoton_temp_celsius(0), None);
        assert_eq!(nuvoton_temp_celsius(0xFF00), None);
        assert_eq!(nuvoton_fan_rpm(1200), Some(1200.0));
        assert_eq!(nuvoton_fan_rpm(0xFFFF), None);
        assert_eq!(nuvoton_temp_role(1), Some(SioTempRole::System));
        assert_eq!(nuvoton_temp_role(16), Some(SioTempRole::CpuPackage));
        assert_eq!(nuvoton_temp_role(9), None);
    }

    #[test]
    fn nuvoton_fan_counts_follow_the_chip() {
        assert_eq!(nuvoton_chip(0xC560).unwrap().fans, 5);
        assert_eq!(nuvoton_chip(0xD352).unwrap().fans, 6);
        assert_eq!(nuvoton_chip(0xD802).unwrap().fans, 7);
    }

    #[test]
    fn cpu_fan_header_depends_on_the_chip_family() {
        assert_eq!(nuvoton_chip(0xD42B).unwrap().family.cpu_fan_index(), 1);
        assert_eq!(ite_chip(0x8688).unwrap().family.cpu_fan_index(), 0);
    }

    #[test]
    fn processor_instances_parse_and_totals_are_skipped() {
        assert_eq!(processor_instance("0,11"), Some((0, 11)));
        assert_eq!(processor_instance("1,0"), Some((1, 0)));
        assert_eq!(processor_instance("0,_Total"), None);
        assert_eq!(processor_instance("_Total"), None);
        assert_eq!(processor_instance("0,1,2"), None);
    }

    #[test]
    fn dell_fan_multiplier_follows_the_nominal_speeds() {
        assert_eq!(dell_fan_multiplier(&[0, 2500, 4900]), 1.0); // already RPM
        assert_eq!(dell_fan_multiplier(&[0, 83, 163]), 30.0); // units of 30 RPM
        assert_eq!(dell_fan_multiplier(&[0, 1000]), 30.0);
        assert_eq!(dell_fan_multiplier(&[]), 1.0); // BIOS does not say
        assert_eq!(dell_fan_multiplier(&[0, 0]), 1.0);
    }

    #[test]
    fn portable_chassis_types_are_recognized() {
        assert!(is_portable_chassis(&[10]));
        assert!(is_portable_chassis(&[3, 31]));
        assert!(!is_portable_chassis(&[3]));
        assert!(!is_portable_chassis(&[]));
    }

    #[test]
    fn powershell_commands_encode_as_utf16_base64() {
        // Reference values from PowerShell: [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($s))
        assert_eq!(powershell_encoded_command(""), "");
        assert_eq!(powershell_encoded_command("a"), "YQA=");
        assert_eq!(powershell_encoded_command("ab"), "YQBiAA==");
        assert_eq!(powershell_encoded_command("dir"), "ZABpAHIA");
    }

    #[test]
    fn windows_11_is_named_by_build_number() {
        assert_eq!(
            windows_product_name("Windows 10 Pro", 26100),
            "Windows 11 Pro"
        );
        assert_eq!(
            windows_product_name("Windows 10 Home", 19045),
            "Windows 10 Home"
        );
        assert_eq!(
            windows_product_name("Windows Server 2022 Standard", 20348),
            "Windows Server 2022 Standard"
        );
    }

    #[test]
    fn durations_format_compactly() {
        assert_eq!(fmt_uptime(59), "0m");
        assert_eq!(fmt_uptime(12 * 60), "12m");
        assert_eq!(fmt_uptime(4 * 3600 + 12 * 60), "4h 12m");
        assert_eq!(fmt_uptime(3 * 86_400 + 4 * 3600 + 5 * 60), "3d 4h 5m");
        assert_eq!(fmt_hours_minutes(2 * 3600 + 14 * 60), "2h 14m");
        assert_eq!(fmt_hours_minutes(14 * 60), "14m");
    }

    #[test]
    fn battery_health_is_capped() {
        assert_eq!(battery_health_pct(45_000, 50_000), Some(90.0));
        assert_eq!(battery_health_pct(52_000, 50_000), Some(100.0));
        assert_eq!(battery_health_pct(0, 50_000), None);
    }
}
