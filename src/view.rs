//! Pushes a telemetry snapshot into the Slint window.

use super::*;

// ---- brand card ----
const BRAND_TEXT_WIDTH: f32 = 236.0;
/// Average glyph width / font size for the wordmark face.
const BRAND_GLYPH_ASPECT: f32 = 0.78;
const BRAND_FONT_RANGE: (f32, f32) = (22.0, 40.0);

// ---- bar scales / thresholds (sensor limits live in thresholds.rs) ----
const RAM_HOT_PCT: u32 = 90;
const RAM_MIN_TOTAL_GB: f64 = 0.1;
const MEM_SPEED_BAR_MAX_MTS: f32 = 8000.0;
const MIN_PEAK_GHZ: f32 = 0.1;
/// A core at this fraction of the peak ceiling is drawn "hot".
const HOT_CORE_RATIO: f32 = 0.88;

// ---- storage ----
const MAX_DRIVE_ROWS: usize = 5;
/// Decimal GB per binary GiB, used when only the system-drive size is known.
const GB_PER_GIB: f64 = 1.073_741_824;

const NO_VALUE: &str = "—";
/// Ratio sentinel the UI reads as "no bar".
const NO_BAR: f32 = -1.0;

/// Refreshes every card from `st`. Cheap: models are diffed, not rebuilt.
pub fn apply(ui: &AppWindow, st: &mut UiState) {
    let shell = ui.global::<ShellState>();
    shell.set_tab(detail_tab(st.tab));
    // The spec cards are only on screen in Details; skip rebuilding them every live tick on the
    // dashboard. Switching to Details (and tab / filter edits) call `apply` again, which refills them.
    if shell.get_view() == ActiveView::Details {
        apply_details(st);
    }
    apply_brand(ui, st);
    apply_memory(ui, st);
    apply_board(ui, st);
    apply_cpu(ui, st);
    apply_gpu(ui, st);
    apply_storage(ui, st);
    apply_power(ui, &st.snap.live);
    apply_network(ui, st);
    apply_extras(ui, st);
    apply_toast(ui, st);
}

/// Tab index (order of `TAB_NAMES`) -> the Slint `DetailTab` enum.
fn detail_tab(index: usize) -> DetailTab {
    match index {
        1 => DetailTab::Processor,
        2 => DetailTab::GraphicsMemory,
        3 => DetailTab::Sensors,
        _ => DetailTab::Overview,
    }
}

fn opt_text(v: Option<&str>) -> String {
    v.unwrap_or(NO_VALUE).to_string()
}

// ---------- brand card ----------

/// Wordmark font size so long names ("THREADRIPPER") still fit the card.
fn brand_font_size(text: &str) -> f32 {
    let chars = text.chars().count().max(1) as f32;
    let (lo, hi) = BRAND_FONT_RANGE;
    (BRAND_TEXT_WIDTH / (chars * BRAND_GLYPH_ASPECT)).clamp(lo, hi)
}

/// Whether any native sensor is reporting.
fn has_live_sensor(live: &LiveSensors) -> bool {
    live.cpu_temp.is_some()
        || live.gpu_temp.is_some()
        || live.cpu_power.is_some()
        || live.gpu_load.is_some()
}

/// Status line text: a pending CPU-sensor action beats the generic status.
fn sensor_status_text(snap: &TelemetrySnapshot, any_live: bool) -> String {
    if snap.cpu_sensor.action != SensorAction::None {
        return snap.cpu_sensor.text.clone();
    }
    if any_live {
        "sensors live".to_string()
    } else {
        "limited sensors".to_string()
    }
}

fn apply_brand(ui: &AppWindow, st: &UiState) {
    let snap = &st.snap;
    let (top, main) = brand_of(&snap.spec.cpu_name, &snap.hostname);
    let any_live = !st.stalled && has_live_sensor(&snap.live);
    // One struct for the whole brand card + status chip (was 8 separate window properties).
    ui.global::<BrandState>().set_info(BrandS {
        hostname: snap.hostname.as_str().into(),
        subtitle: snap.subtitle.as_str().into(),
        size: brand_font_size(&main),
        top: top.into(),
        main: main.into(),
        status: if st.stalled {
            "sensors stalled".into()
        } else {
            sensor_status_text(snap, any_live).into()
        },
        ok: any_live,
        // No fix to offer when the collector itself does not answer.
        action: if st.stalled {
            0
        } else {
            snap.cpu_sensor.action as i32
        },
    });
}

// ---------- memory ----------

/// ("DDR5-5600", 5600.0); either part may be missing.
fn memory_speed(spec: &SpecSummary) -> (String, f32) {
    let label = match (spec.mem_type.as_deref(), spec.mem_rate_mts) {
        (Some(t), Some(r)) => format!("{t}-{r}"),
        (Some(t), None) => t.to_string(),
        (None, Some(r)) => format!("{r} MT/s"),
        (None, None) => String::new(),
    };
    (label, spec.mem_rate_mts.map_or(0.0, |r| r as f32))
}

fn apply_memory(ui: &AppWindow, st: &UiState) {
    let snap = &st.snap;
    let (speed, rate) = memory_speed(&snap.spec);
    let free = (snap.ram_total_gb - snap.ram_used_gb).max(0.0);
    let load = snap.ram_load_pct;
    let mem = ui.global::<MemoryState>();
    sync_rows(&st.models.mem_rows, memory_rows(snap, &speed, free));
    mem.set_metric(LiveMetricS {
        track: arc_path(1.0),
        arc: arc_path((load as f32 / 100.0).clamp(0.0, 1.0)),
        load: load.to_string().into(),
        sub: format!("{:.1} / {:.1} GB", snap.ram_used_gb, snap.ram_total_gb).into(),
        ..Default::default()
    });
    sync_rows(&st.models.mem_stats, memory_stats(snap, &speed, rate, free));
}

/// Compact list on the dashboard's Memory card.
fn memory_rows(snap: &TelemetrySnapshot, speed: &str, free: f64) -> Vec<KvS> {
    vec![
        kv(
            "Load",
            snap.ram_load_pct.to_string(),
            "%",
            snap.ram_load_pct as f32 / 100.0,
        ),
        kv("Speed", speed.to_string(), "", NO_BAR),
        kv("Usage", format!("{:.1}", snap.ram_used_gb), "GB", NO_BAR),
        kv("Free", format!("{free:.1}"), "GB", NO_BAR),
    ]
}

/// Bars on the Graphics & Memory tab's Memory card.
fn memory_stats(snap: &TelemetrySnapshot, speed: &str, rate: f32, free: f64) -> Vec<StatS> {
    let total = snap.ram_total_gb.max(RAM_MIN_TOTAL_GB);
    let used_text = format!("{:.1}", snap.ram_used_gb);
    let hot = snap.ram_load_pct > RAM_HOT_PCT;
    vec![
        stat(
            "Used",
            Some(used_text),
            "GB",
            (snap.ram_used_gb / total) as f32,
            hot,
        ),
        stat(
            "Free",
            Some(format!("{free:.1}")),
            "GB",
            (free / total) as f32,
            false,
        ),
        stat(
            "Speed",
            (!speed.is_empty()).then(|| speed.to_string()),
            "",
            rate / MEM_SPEED_BAR_MAX_MTS,
            false,
        ),
        stat(
            "Modules",
            snap.spec.mem_modules.map(|n| n.to_string()),
            "",
            0.0,
            false,
        ),
    ]
}

// ---------- mainboard ----------

/// "UEFI · Secure Boot On" (or just the boot mode when Secure Boot is unknown).
fn firmware_summary(spec: &SpecSummary) -> String {
    let boot = spec.boot_mode.unwrap_or("");
    match spec.secure_boot {
        Some(on) => format!("{boot} · Secure Boot {}", if on { "On" } else { "Off" }),
        None => boot.to_string(),
    }
}

fn apply_board(ui: &AppWindow, st: &UiState) {
    let snap = &st.snap;
    let name = snap.spec.board.as_deref().unwrap_or(snap.subtitle.as_str());
    let board = ui.global::<BoardState>();
    board.set_name(name.into());
    sync_rows(&st.models.board_rows, board_rows(snap));
    board.set_temp(temp_stat("Temperature", snap.live.board_temp));
}

fn board_rows(snap: &TelemetrySnapshot) -> Vec<KvS> {
    let firmware = firmware_summary(&snap.spec);
    let processes = snap
        .processes
        .map(|p| p.to_string())
        .unwrap_or_else(|| NO_VALUE.into());
    vec![
        kv(
            "BIOS Ver.",
            opt_text(snap.spec.bios_version.as_deref()),
            "",
            NO_BAR,
        ),
        kv(
            "BIOS Date",
            opt_text(snap.spec.bios_date.as_deref()),
            "",
            NO_BAR,
        ),
        kv(
            "Firmware",
            if firmware.is_empty() {
                NO_VALUE.into()
            } else {
                firmware
            },
            "",
            NO_BAR,
        ),
        kv("Processes", processes, "", NO_BAR),
    ]
}

// ---------- cpu ----------

/// Gauge fill: real load if the counter works, else clock vs. the peak ceiling.
fn cpu_load_ratio(snap: &TelemetrySnapshot, peak: f32) -> f32 {
    snap.cpu_load
        .map(|l| l as f32 / 100.0)
        .unwrap_or((snap.avg_ghz / peak).clamp(0.0, 1.0))
}

/// Third CPU bar: power when there is no fan reading but power exists, otherwise fan.
fn cpu_power_or_fan(live: &LiveSensors) -> StatS {
    match (live.cpu_fan, live.cpu_power) {
        (None, Some(w)) => stat(
            "Power",
            Some(format!("{w:.1}")),
            "W",
            w as f32 / POWER_BAR_MAX_W,
            false,
        ),
        (fan, _) => stat(
            "Fan",
            fan.map(|f| format!("{f:.0}")),
            "RPM",
            fan.map(|f| (f / DASHBOARD_CPU_FAN_BAR_MAX_RPM) as f32)
                .unwrap_or(0.0),
            false,
        ),
    }
}

fn cpu_stats(snap: &TelemetrySnapshot, peak: f32) -> Vec<StatS> {
    let clock = (snap.avg_ghz > 0.0).then(|| format!("{:.0}", snap.avg_ghz * 1000.0));
    vec![
        temp_stat("Temperature", snap.live.cpu_temp),
        stat("Clock", clock, "MHz", snap.avg_ghz / peak, false),
        cpu_power_or_fan(&snap.live),
    ]
}

fn core_models(snap: &TelemetrySnapshot, peak: f32) -> Vec<CoreS> {
    snap.cores
        .iter()
        .map(|c| CoreS {
            label: c.label.as_str().into(),
            text: format!("{:.1}", c.ghz).into(),
            ratio: (c.ghz / peak).clamp(0.0, 1.0),
            e_core: snap.has_hybrid && !c.is_p_core,
            hot: c.ghz / peak > HOT_CORE_RATIO,
        })
        .collect()
}

fn apply_cpu(ui: &AppWindow, st: &UiState) {
    let snap = &st.snap;
    let cpu = ui.global::<CpuState>();
    let peak = snap.peak_ceiling.max(MIN_PEAK_GHZ);
    let name = short_cpu(&snap.spec.cpu_name);
    cpu.set_name(if name.is_empty() {
        NO_VALUE.into()
    } else {
        name.into()
    });
    let load = cpu_load_ratio(snap, peak);
    let (line, area) = spark(&st.clock_hist, 1.0);
    cpu.set_metric(LiveMetricS {
        track: arc_path(1.0),
        arc: arc_path(load),
        load: format!("{:.0}", load * 100.0).into(),
        sub: format!("AVG {:.2}  ·  PEAK {:.2} GHz", snap.avg_ghz, snap.max_ghz).into(),
        line,
        area,
        spark_label: "CLOCK 60s".into(),
    });
    sync_rows(&st.models.cpu_stats, cpu_stats(snap, peak));
    sync_rows(&st.models.cores, core_models(snap, peak));
}

// ---------- gpu ----------

fn gpu_name(snap: &TelemetrySnapshot) -> &str {
    snap.spec.gpu_name.as_deref().unwrap_or(NO_VALUE)
}

fn vram_ratio(live: &LiveSensors) -> f32 {
    match (live.gpu_vram_mb, live.gpu_vram_total_mb) {
        (Some(used), Some(total)) if total > 0.0 => (used / total) as f32,
        _ => 0.0,
    }
}

fn gpu_stats(live: &LiveSensors) -> Vec<StatS> {
    let clock_ratio = live
        .gpu_clock
        .map(|c| (c / GPU_CLOCK_BAR_MAX_MHZ) as f32)
        .unwrap_or(0.0);
    let fan_ratio = live
        .gpu_fan
        .map(|f| (f / DASHBOARD_GPU_FAN_BAR_MAX_RPM) as f32)
        .unwrap_or(0.0);
    vec![
        temp_stat("Temperature", live.gpu_temp),
        stat(
            "Clock",
            live.gpu_clock.map(|c| format!("{c:.0}")),
            "MHz",
            clock_ratio,
            false,
        ),
        stat(
            "VRAM",
            live.gpu_vram_mb.map(|m| format!("{m:.0}")),
            "MB",
            vram_ratio(live),
            false,
        ),
        stat(
            "Fan",
            live.gpu_fan.map(|f| format!("{f:.0}")),
            "RPM",
            fan_ratio,
            false,
        ),
    ]
}

fn apply_gpu(ui: &AppWindow, st: &UiState) {
    let (snap, live) = (&st.snap, &st.snap.live);
    let gpu = ui.global::<GpuState>();
    gpu.set_name(gpu_name(snap).into());
    let load = live.gpu_load.map(|l| (l / 100.0).clamp(0.0, 1.0) as f32);
    let power = live.gpu_power.map(|w| format!("POWER  {w:.0} W"));
    let (line, area) = spark(&st.gpu_hist, 100.0);
    gpu.set_metric(LiveMetricS {
        track: arc_path(1.0),
        arc: arc_path(load.unwrap_or(0.0)),
        load: load
            .map(|g| format!("{:.0}", g * 100.0))
            .unwrap_or_default()
            .into(),
        sub: power.unwrap_or_else(|| format!("POWER  {NO_VALUE}")).into(),
        line,
        area,
        spark_label: "LOAD 60s".into(),
    });
    sync_rows(&st.models.gpu_stats, gpu_stats(live));
}

// ---------- storage ----------

/// Lower-case alphanumerics only, so "Samsung SSD 990" matches "SAMSUNG_SSD990".
fn normalize_model(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn drive_row(name: &str, size: String, live: Option<&DriveLive>) -> DriveS {
    let temp = live.and_then(|d| d.temp_c);
    let (value, unit) = temp.map(temp_parts).unwrap_or_default();
    let ratio = live
        .and_then(|d| d.used_pct.map(|u| u / 100.0))
        .or_else(|| {
            temp.map(|c| (c - DRIVE_TEMP_BAR_MIN_C) / (DRIVE_TEMP_BAR_MAX_C - DRIVE_TEMP_BAR_MIN_C))
        })
        .unwrap_or(0.0)
        .clamp(0.0, 1.0) as f32;
    DriveS {
        name: name.into(),
        size: size.into(),
        value: value.into(),
        unit: unit.into(),
        ratio,
        hot: temp.is_some_and(|c| c >= DRIVE_HOT_C),
    }
}

/// Last resort when no physical disk or sensor is known: just the C: usage.
fn system_drive_row(snap: &TelemetrySnapshot) -> DriveS {
    DriveS {
        name: format!("{} Drive", static_info::system_drive()).into(),
        size: fmt_capacity(snap.disk_total_gb * GB_PER_GIB).into(),
        value: snap.disk_used_pct.to_string().into(),
        unit: "%".into(),
        ratio: snap.disk_used_pct as f32 / 100.0,
        hot: false,
    }
}

fn drive_rows(snap: &TelemetrySnapshot) -> Vec<DriveS> {
    let mut drives: Vec<DriveS> = if !snap.disks.is_empty() {
        let live = &snap.live.drives;
        let mut used = vec![false; live.len()];
        snap.disks
            .iter()
            .enumerate()
            .map(|(i, (model, gb))| {
                let wanted = normalize_model(model);
                let matches_name = |d: &DriveLive| {
                    let n = normalize_model(&d.name);
                    !n.is_empty() && (n == wanted || n.contains(&wanted) || wanted.contains(&n))
                };
                let matched_idx = live
                    .get(i)
                    .filter(|d| !used[i] && matches_name(d))
                    .map(|_| i)
                    .or_else(|| {
                        live.iter()
                            .enumerate()
                            .find_map(|(j, d)| (!used[j] && matches_name(d)).then_some(j))
                    })
                    .or_else(|| (live.len() == snap.disks.len() && !used[i]).then_some(i));
                let live_entry = matched_idx.map(|idx| {
                    used[idx] = true;
                    &live[idx]
                });
                drive_row(model, fmt_capacity(*gb), live_entry)
            })
            .collect()
    } else {
        snap.live
            .drives
            .iter()
            .map(|d| drive_row(&d.name, String::new(), Some(d)))
            .collect()
    };
    if drives.is_empty() {
        drives.push(system_drive_row(snap));
    }
    drives.truncate(MAX_DRIVE_ROWS);
    drives
}

fn apply_storage(ui: &AppWindow, st: &UiState) {
    let snap = &st.snap;
    ui.global::<StorageState>().set_sub(
        format!(
            "{} {:.0}/{:.0} GB   R {:.1}  W {:.1} MB/s",
            static_info::system_drive(),
            snap.disk_used_gb,
            snap.disk_total_gb,
            snap.disk_read_mbs,
            snap.disk_write_mbs
        )
        .into(),
    );
    sync_rows(&st.models.drives, drive_rows(snap));
}

// ---------- power ----------

fn fmt_opt(v: Option<f64>, decimals: usize) -> SharedString {
    v.map(|x| format!("{x:.decimals$}"))
        .unwrap_or_default()
        .into()
}

fn apply_power(ui: &AppWindow, live: &LiveSensors) {
    let power = ui.global::<PowerState>();
    power.set_cpu(PowerS {
        watts: fmt_opt(live.cpu_power, 2),
        volts: fmt_opt(live.cpu_volt, 3),
    });
    // No GPU source reports a core voltage (NVML does not expose it), so that slot stays empty.
    power.set_gpu(PowerS {
        watts: fmt_opt(live.gpu_power, 2),
        volts: SharedString::new(),
    });
}

// ---------- network ----------

fn network_rows(snap: &TelemetrySnapshot, st: &UiState) -> Vec<KvS> {
    let (up_rate, up_unit) = fmt_rate(snap.net_tx_bps);
    let (down_rate, down_unit) = fmt_rate(snap.net_rx_bps);
    let (up_total, up_total_unit) = fmt_total(st.up_total);
    let (down_total, down_total_unit) = fmt_total(st.down_total);
    vec![
        kv("Upload", up_rate, up_unit, NO_BAR),
        kv("Session", up_total, up_total_unit, NO_BAR),
        kv("Download", down_rate, down_unit, NO_BAR),
        kv("Session", down_total, down_total_unit, NO_BAR),
    ]
}

fn apply_network(ui: &AppWindow, st: &UiState) {
    let net = ui.global::<NetworkState>();
    net.set_ip(st.snap.local_ip.as_str().into());
    sync_rows(&st.models.net_rows, network_rows(&st.snap, st));
    let (line, area) = spark(&st.up_hist, 1024.0);
    net.set_up(SparkS { line, area });
    let (line, area) = spark(&st.down_hist, 1024.0);
    net.set_down(SparkS { line, area });
}

// ---------- toast ----------

/// Clears the toast text once its deadline has passed.
fn apply_toast(ui: &AppWindow, st: &UiState) {
    let active = st.toast_until.is_some_and(|t| Instant::now() < t);
    if !active {
        let shell = ui.global::<ShellState>();
        if !shell.get_toast().is_empty() {
            shell.set_toast(SharedString::new());
        }
    }
}

// ---------- optional top-row extras: system / battery / fans ----------
// The cards only appear on wide windows (dashboard.slint decides); the rows are kept current
// regardless, so a card is filled the moment the window is widened.

/// An extra card has room for its title and four rows, like the Memory card.
const EXTRA_CARD_ROWS: usize = 4;
/// Displays listed on the System card (more would push the other rows off).
const MAX_DISPLAY_ROWS: usize = 2;

fn apply_extras(ui: &AppWindow, st: &UiState) {
    let snap = &st.snap;
    sync_rows(&st.models.extra_system, system_rows(snap));
    sync_rows(
        &st.models.extra_battery,
        snap.battery.as_ref().map(battery_rows).unwrap_or_default(),
    );
    sync_rows(&st.models.extra_fans, fan_rows(&snap.fans));
    let more = snap.fans.len() > EXTRA_CARD_ROWS;
    ui.global::<ExtrasState>().set_fans_sub(if more {
        format!("{} total", snap.fans.len()).into()
    } else {
        SharedString::new()
    });
}

/// Windows edition + version, uptime, then the displays; the build fills a spare row.
fn system_rows(snap: &TelemetrySnapshot) -> Vec<KvS> {
    let os = &snap.os;
    let mut rows = Vec::new();
    if !os.name.is_empty() {
        // "Windows 11 Pro" under the label "Windows" reads as "11 Pro", version in the unit slot.
        let edition = os.name.strip_prefix("Windows ").unwrap_or(&os.name);
        rows.push(kv("Windows", edition.to_string(), &os.version, NO_BAR));
    }
    rows.push(kv("Uptime", fmt_uptime(snap.uptime_secs), "", NO_BAR));
    let numbered = snap.displays.len() > 1;
    for (i, d) in snap.displays.iter().take(MAX_DISPLAY_ROWS).enumerate() {
        let label = if numbered {
            format!("Display {}", i + 1)
        } else {
            "Display".to_string()
        };
        // Plain "x": the Tektur face has no multiplication sign.
        rows.push(kv(
            &label,
            format!("{}x{}", d.width, d.height),
            &format!("{} Hz", d.hz),
            NO_BAR,
        ));
    }
    if rows.len() < EXTRA_CARD_ROWS && !os.build.is_empty() {
        rows.insert(rows.len().min(1), kv("Build", os.build.clone(), "", NO_BAR));
    }
    rows.truncate(EXTRA_CARD_ROWS);
    rows
}

/// Charge (with bar), status, then whichever of time left / rate / health are known.
fn battery_rows(b: &BatteryInfo) -> Vec<KvS> {
    let charge = b.percent.map(|p| p.to_string()).unwrap_or_default();
    let ratio = b.percent.map(|p| f32::from(p) / 100.0).unwrap_or(NO_BAR);
    let mut rows = vec![
        kv("Charge", charge, "%", ratio),
        kv("Status", battery_status_text(b).to_string(), "", NO_BAR),
    ];
    if let Some(secs) = b.secs_left {
        rows.push(kv(
            "Time left",
            fmt_hours_minutes(u64::from(secs)),
            "",
            NO_BAR,
        ));
    }
    if let Some(w) = b.rate_w {
        // + charging, - draining
        rows.push(kv("Rate", format!("{w:+.1}"), "W", NO_BAR));
    }
    if let Some(h) = b.health_pct {
        rows.push(kv("Health", format!("{h:.0}"), "%", NO_BAR));
    }
    rows.truncate(EXTRA_CARD_ROWS);
    rows
}

fn fan_rows(fans: &[FanReading]) -> Vec<KvS> {
    fans.iter()
        .take(EXTRA_CARD_ROWS)
        .map(|f| {
            kv(
                &short_fan_label(&f.label),
                format!("{:.0}", f.rpm),
                "RPM",
                NO_BAR,
            )
        })
        .collect()
}

/// Drops a leading chip model ("NCT6798D fan 1" -> "Fan 1") so names fit the narrow card;
/// the Sensors tab keeps the full names.
fn short_fan_label(label: &str) -> String {
    let mut words = label.split_whitespace();
    let first = words.next().unwrap_or("");
    let rest: Vec<&str> = words.collect();
    let looks_like_model =
        first.chars().any(|c| c.is_ascii_digit()) && first.chars().any(|c| c.is_ascii_uppercase());
    let short = if looks_like_model && !rest.is_empty() {
        rest.join(" ")
    } else {
        label.to_string()
    };
    let mut chars = short.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => short,
    }
}
