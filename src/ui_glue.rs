use super::*;

// ====================== Slint UI glue ======================

/// A fresh, empty model of any row type.
fn empty_model<T: Clone + 'static>() -> Rc<VecModel<T>> {
    Rc::new(VecModel::default())
}

/// Every `VecModel` shared with the window. Updates go through `sync_rows` / `sync_cards`.
pub(crate) struct UiModels {
    pub(crate) heroes: Rc<VecModel<HeroS>>,
    pub(crate) left: Rc<VecModel<SectionS>>,
    pub(crate) right: Rc<VecModel<SectionS>>,
    pub(crate) third: Rc<VecModel<SectionS>>,
    pub(crate) mem_stats: Rc<VecModel<StatS>>,
    pub(crate) mem_rows: Rc<VecModel<KvS>>,
    pub(crate) board_rows: Rc<VecModel<KvS>>,
    pub(crate) cpu_stats: Rc<VecModel<StatS>>,
    pub(crate) gpu_stats: Rc<VecModel<StatS>>,
    pub(crate) cores: Rc<VecModel<CoreS>>,
    pub(crate) drives: Rc<VecModel<DriveS>>,
    pub(crate) net_rows: Rc<VecModel<KvS>>,
    pub(crate) extra_system: Rc<VecModel<KvS>>,
    pub(crate) extra_battery: Rc<VecModel<KvS>>,
    pub(crate) extra_fans: Rc<VecModel<KvS>>,
}

impl UiModels {
    pub(crate) fn new() -> Self {
        Self {
            heroes: empty_model(),
            left: empty_model(),
            right: empty_model(),
            third: empty_model(),
            mem_stats: empty_model(),
            mem_rows: empty_model(),
            board_rows: empty_model(),
            cpu_stats: empty_model(),
            gpu_stats: empty_model(),
            cores: empty_model(),
            drives: empty_model(),
            net_rows: empty_model(),
            extra_system: empty_model(),
            extra_battery: empty_model(),
            extra_fans: empty_model(),
        }
    }

    /// Hands every model to the window once; later updates go through sync_rows.
    pub(crate) fn bind(&self, ui: &AppWindow) {
        let details = ui.global::<DetailsState>();
        details.set_heroes(ModelRc::from(self.heroes.clone()));
        details.set_col_a(ModelRc::from(self.left.clone()));
        details.set_col_b(ModelRc::from(self.right.clone()));
        details.set_col_c(ModelRc::from(self.third.clone()));
        let mem = ui.global::<MemoryState>();
        mem.set_stats(ModelRc::from(self.mem_stats.clone()));
        mem.set_rows(ModelRc::from(self.mem_rows.clone()));
        ui.global::<BoardState>()
            .set_rows(ModelRc::from(self.board_rows.clone()));
        let cpu = ui.global::<CpuState>();
        cpu.set_stats(ModelRc::from(self.cpu_stats.clone()));
        cpu.set_cores(ModelRc::from(self.cores.clone()));
        ui.global::<GpuState>()
            .set_stats(ModelRc::from(self.gpu_stats.clone()));
        ui.global::<StorageState>()
            .set_drives(ModelRc::from(self.drives.clone()));
        ui.global::<NetworkState>()
            .set_rows(ModelRc::from(self.net_rows.clone()));
        let extras = ui.global::<ExtrasState>();
        extras.set_system(ModelRc::from(self.extra_system.clone()));
        extras.set_battery(ModelRc::from(self.extra_battery.clone()));
        extras.set_fans(ModelRc::from(self.extra_fans.clone()));
    }
}

pub(crate) struct UiState {
    pub(crate) snap: TelemetrySnapshot,
    pub(crate) tab: DetailTab,
    pub(crate) query: String,
    pub(crate) clock_hist: VecDeque<f32>,
    pub(crate) gpu_hist: VecDeque<f32>,
    pub(crate) up_hist: VecDeque<f32>,
    pub(crate) down_hist: VecDeque<f32>,
    /// When the latest snapshot was taken.
    pub(crate) last_snap: Option<Instant>,
    /// No snapshot has arrived for too long: what is on screen is not live.
    pub(crate) stalled: bool,
    pub(crate) minimized: bool,
    pub(crate) toast_until: Option<Instant>,
    /// The Details cards currently on screen with their clipboard text.
    pub(crate) shown: Vec<(CardId, String)>,
    pub(crate) detail_columns: DetailColumns,
    pub(crate) models: UiModels,
}

pub(crate) fn sync_rows<T: Clone + PartialEq + 'static>(model: &Rc<VecModel<T>>, new: Vec<T>) {
    if model.row_count() == new.len() {
        for (i, v) in new.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&v) {
                model.set_row_data(i, v);
            }
        }
    } else {
        model.set_vec(new);
    }
}

pub(crate) fn polyline(pts: &[(f32, f32)]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    for (i, (x, y)) in pts.iter().enumerate() {
        let _ = write!(s, "{} {:.2} {:.2} ", if i == 0 { "M" } else { "L" }, x, y);
    }
    s
}

/// 270° gauge arc (135° → 405°, clockwise on screen) in a 100x100 viewbox.
pub(crate) fn arc_path(ratio: f32) -> SharedString {
    let sweep = (270.0 * ratio.clamp(0.0, 1.0)).max(0.6);
    let (r, cx, cy) = (42.0_f32, 50.0_f32, 50.0_f32);
    let a0 = 135.0_f32.to_radians();
    let a1 = (135.0 + sweep).to_radians();
    let large = if sweep > 180.0 { 1 } else { 0 };
    format!(
        "M {:.3} {:.3} A {r} {r} 0 {large} 1 {:.3} {:.3}",
        cx + r * a0.cos(),
        cy + r * a0.sin(),
        cx + r * a1.cos(),
        cy + r * a1.sin()
    )
    .into()
}

/// History graph in a 300x60 viewbox: (line, filled area).
pub(crate) fn spark(h: &VecDeque<f32>, floor: f32) -> (SharedString, SharedString) {
    let top = h
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .fold(floor, f32::max)
        .max(1e-6);
    let n = h.len().max(2);
    let pts: Vec<(f32, f32)> = h
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let safe = if v.is_finite() { v } else { 0.0 };
            (
                i as f32 / (n - 1) as f32 * 300.0,
                58.0 - (safe / top).clamp(0.0, 1.0) * 52.0,
            )
        })
        .collect();
    let line = polyline(&pts);
    let area = match pts.last() {
        Some(&(last_x, _)) => format!("{line}L {last_x:.2} 60 L 0 60 Z"),
        None => String::new(),
    };
    (line.into(), area.into())
}

pub(crate) fn push_hist(h: &mut VecDeque<f32>, v: f32) {
    if h.len() >= HISTORY_LEN {
        h.pop_front();
    }
    h.push_back(v);
}

pub(crate) fn temp_parts(c: f64) -> (String, String) {
    let (value, unit) = display_temp(c, use_fahrenheit());
    (value, unit.into())
}

pub(crate) fn kv(label: &str, value: String, unit: &str, ratio: f32) -> KvS {
    KvS {
        label: label.into(),
        value: value.into(),
        unit: unit.into(),
        ratio,
    }
}

pub(crate) fn stat(label: &str, value: Option<String>, unit: &str, ratio: f32, hot: bool) -> StatS {
    StatS {
        label: label.into(),
        value: value.unwrap_or_default().into(),
        unit: unit.into(),
        ratio: ratio.clamp(0.0, 1.0),
        hot,
    }
}

pub(crate) fn temp_stat(label: &str, c: Option<f64>) -> StatS {
    match c {
        Some(c) => {
            let (v, u) = temp_parts(c);
            stat(
                label,
                Some(v),
                &u,
                (c as f32 - TEMP_BAR_MIN_C) / (TEMP_BAR_MAX_C - TEMP_BAR_MIN_C),
                c >= HOT_TEMP_C,
            )
        }
        None => stat(label, None, "", 0.0, false),
    }
}

/// Brand-card wordmark from the CPU name (plain text in Tektur, not a logo).
pub(crate) fn brand_of(cpu: &str, fallback: &str) -> (String, String) {
    let l = cpu.to_lowercase();
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    if l.contains("threadripper") {
        pair("AMD", "THREADRIPPER")
    } else if l.contains("ryzen") {
        pair("AMD", "RYZEN")
    } else if l.contains("epyc") {
        pair("AMD", "EPYC")
    } else if l.contains("athlon") {
        pair("AMD", "ATHLON")
    } else if l.contains("core ultra") || l.contains("core(tm) ultra") {
        pair("intel", "CORE ULTRA")
    } else if l.contains("xeon") {
        pair("intel", "XEON")
    } else if l.contains("intel") {
        pair("intel", "CORE")
    } else if l.contains("snapdragon") {
        pair("Qualcomm", "SNAPDRAGON")
    } else {
        let first = cpu.split_whitespace().next().unwrap_or("");
        pair(first, &fallback.to_uppercase())
    }
}

/// The full text report for Copy all / Save. Leaves out private rows and the local IP address.
pub(crate) fn format_export(snap: &TelemetrySnapshot) -> String {
    let mut out = String::new();
    for sec in &snap.sections {
        if !out.is_empty() {
            out.push_str("\r\n\r\n");
        }
        out.push_str(&section_text(sec.id.title(), &sec.rows));
    }
    out.push_str("\r\n\r\nLIVE");
    if let Some(l) = snap.cpu_load {
        out.push_str(&format!("\r\nCPU load: {l:.0} %"));
    }
    if let Some(l) = snap.live.gpu_load {
        out.push_str(&format!("\r\nGPU load: {l:.0} %"));
    }
    if let Some(p) = snap.processes {
        out.push_str(&format!("\r\nProcesses: {p}"));
    }
    out.push_str(&format!("\r\nUptime: {}", fmt_uptime(snap.uptime_secs)));
    for (i, d) in snap.displays.iter().enumerate() {
        out.push_str(&format!(
            "\r\nDisplay {}: {} x {} @ {} Hz{}",
            i + 1,
            d.width,
            d.height,
            d.hz,
            if d.primary { " (primary)" } else { "" }
        ));
    }
    if let Some(b) = &snap.battery {
        out.push_str(&format!("\r\nBattery: {}", battery_summary(b)));
    }
    if !snap.cores.is_empty() {
        out.push_str(&format!(
            "\r\n\r\nLIVE CPU FREQUENCY\r\nAvg {:.2} GHz    Max {:.2} GHz",
            snap.avg_ghz, snap.max_ghz
        ));
        for c in &snap.cores {
            out.push_str(&format!("\r\n{:3} {:.2} GHz", c.label, c.ghz));
        }
    }
    if !snap.export_notes.is_empty() {
        out.push_str("\r\n\r\nNOTES");
        for r in &snap.export_notes {
            out.push_str(&format!("\r\n{}", row_text(r)));
        }
    }
    out
}

/// One-line battery description for the report, e.g. "87 %, on battery, 2h 14m left, -14.3 W, health 91 %".
fn battery_summary(b: &BatteryInfo) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(p) = b.percent {
        parts.push(format!("{p} %"));
    }
    parts.push(battery_status_text(b).to_lowercase());
    if let Some(s) = b.secs_left {
        parts.push(format!("{} left", fmt_hours_minutes(u64::from(s))));
    }
    if let Some(w) = b.rate_w {
        parts.push(format!("{w:+.1} W"));
    }
    if let Some(h) = b.health_pct {
        parts.push(format!("health {h:.0} %"));
    }
    parts.join(", ")
}

/// "Charging", "On battery", "Plugged in" (on AC, not charging: full or held by a charge limit).
pub(crate) fn battery_status_text(b: &BatteryInfo) -> &'static str {
    match (b.charging, b.on_ac) {
        (true, _) => "Charging",
        (false, Some(false)) => "On battery",
        (false, Some(true)) => "Plugged in",
        (false, None) => "Unknown",
    }
}

pub(crate) fn copy_to_clipboard(text: &str) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_text(text.to_string()))
        .map_err(|e| e.to_string())
}

/// The real Desktop folder (follows OneDrive folder backup / relocated folders).
fn desktop_dir() -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let path = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        path.map(std::path::PathBuf::from).filter(|p| p.is_dir())
    }
}

/// Most numbered copies tried before giving up (`name (2).txt` ... `name (99).txt`).
const MAX_SAVE_COPIES: u32 = 99;

fn sanitize_filename_component(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_end_matches(['.', ' ']);
    // Windows reserves the device name even with an extension ("CON.txt"): test the stem.
    let stem = trimmed.split_once('.').map_or(trimmed, |(s, _)| s);
    let is_reserved = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if trimmed.is_empty() || is_reserved {
        "PC".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn save_report(hostname: &str, text: &str) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write;
    let host = sanitize_filename_component(hostname);
    let stem = format!("{host}_SystemInfo");
    let base = desktop_dir().unwrap_or_else(std::env::temp_dir);
    for copy in 1..=MAX_SAVE_COPIES {
        let name = if copy == 1 {
            format!("{stem}.txt")
        } else {
            format!("{stem} ({copy}).txt")
        };
        let path = base.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                if let Err(e) = file
                    .write_all(text.as_bytes())
                    .and_then(|()| file.sync_all())
                {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(
        "too many saved copies on the Desktop",
    ))
}

/// Clipboard / report text of one section, without private rows.
pub(crate) fn section_text(title: &str, rows: &[InfoRow]) -> String {
    let mut out = title.to_uppercase();
    for r in rows.iter().filter(|r| r.tag != RowTag::Private) {
        out.push_str("\r\n");
        out.push_str(&row_text(r));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_graphs_span_sixty_seconds() {
        assert_eq!(
            collector::LOOP_INTERVAL * HISTORY_LEN as u32,
            Duration::from_secs(60)
        );
        let mut h = VecDeque::from(vec![0.0; HISTORY_LEN]);
        push_hist(&mut h, 1.0);
        assert_eq!((h.len(), h.back()), (HISTORY_LEN, Some(&1.0)));
    }

    #[test]
    fn reports_leave_out_the_serial_number_and_ip_address() {
        let rows = vec![
            InfoRow::new("Model", "Nitro"),
            InfoRow::tagged(RowTag::Private, "Serial Number", "SECRET123"),
        ];
        assert_eq!(section_text("System", &rows), "SYSTEM\r\nModel: Nitro");
        let snap = TelemetrySnapshot {
            sections: vec![Arc::new(InfoSection {
                id: SectionId::System,
                rows,
            })],
            local_ip: "192.0.2.77".into(),
            cpu_load: Some(12.0),
            ..Default::default()
        };
        let report = format_export(&snap);
        assert!(report.contains("Model: Nitro") && report.contains("CPU load: 12 %"));
        assert!(!report.contains("SECRET123") && !report.contains("192.0.2.77"));
    }

    #[test]
    fn unsafe_file_names_are_replaced() {
        assert_eq!(sanitize_filename_component("MY-PC"), "MY-PC");
        assert_eq!(sanitize_filename_component("a/b:c"), "a_b_c");
        assert_eq!(sanitize_filename_component("con.x"), "PC");
        assert_eq!(sanitize_filename_component(" .. "), "PC");
    }

    #[test]
    fn graphs_stay_inside_their_box() {
        let h = VecDeque::from(vec![0.0, f32::NAN, 500.0]);
        let (line, area) = spark(&h, 100.0);
        assert_eq!(line, "M 0.00 58.00 L 150.00 58.00 L 300.00 6.00 ");
        assert!(area.ends_with("L 300.00 60 L 0 60 Z"));
    }
}
