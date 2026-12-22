//! One-time hardware inventory (WMI + registry), gathered when the app starts.

use super::*;
use serde::de::DeserializeOwned;
use wmi_worker::WMI_ROOT_NAMESPACE;

// ---- short names for the section ids used throughout this file ----
const SYS: SectionId = SectionId::System;
const CPU: SectionId = SectionId::Processor;
const BOARD: SectionId = SectionId::Mainboard;
const GFX: SectionId = SectionId::Graphics;
const MEM: SectionId = SectionId::Memory;
const DISK: SectionId = SectionId::Storage;
const FW: SectionId = SectionId::Firmware;

const BYTES_PER_GIB: f64 = 1_073_741_824.0;
const BYTES_PER_GB: f64 = 1_000_000_000.0;
const DEFAULT_RATED_GHZ: f32 = 4.0;
const MIN_RATED_GHZ: f32 = 1.0;
/// Used only if `%SystemDrive%` is not set.
const DEFAULT_SYSTEM_DRIVE: &str = "C:";
const DEFAULT_SUBTITLE: &str = "Windows PC";
const TPM_NAMESPACE: &str = r"ROOT\CIMV2\Security\MicrosoftTpm";
const SECURE_BOOT_KEY: &str = r"SYSTEM\CurrentControlSet\Control\SecureBoot\State";
/// Label of the firmware serial number row. It is shown on screen but kept out of every copy and
/// saved report (see `ui_glue::is_private_row`), since those get pasted into public bug threads.
pub(crate) const SERIAL_NUMBER_LABEL: &str = "Serial Number";
/// Virtual / fallback adapters that are not real GPUs.
const IGNORED_ADAPTERS: [&str; 2] = ["Microsoft Basic", "Microsoft Remote"];

pub(crate) fn is_ignored_adapter(name: &str) -> bool {
    IGNORED_ADAPTERS.iter().any(|w| name.contains(w))
}

/// The Windows drive letter (`%SystemDrive%`), not a hardcoded `C:`.
pub(crate) fn system_drive() -> String {
    // Tolerate a trailing backslash ("C:\\"); matching against WMI is case-insensitive. An empty
    // or backslash-only value falls back to the default.
    std::env::var("SystemDrive")
        .ok()
        .map(|v| v.trim().trim_end_matches('\\').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_SYSTEM_DRIVE.to_string())
}

pub struct StaticInfo {
    pub sections: Vec<Arc<InfoSection>>,
    /// Manufacturer strings (system + board), used to enable vendor-specific readers.
    pub vendor_hint: String,
    pub rated_ghz: f32,
    pub hostname: String,
    pub subtitle: String,
    pub disks: Vec<(String, f64)>,
    pub disk_indices: Vec<u32>,
    /// Laptop / tablet (SMBIOS chassis type or PCSystemType). Gates the Super I/O probe.
    pub is_portable: bool,
    pub os: OsInfo,
    pub spec: Arc<SpecSummary>,
}

/// Section name -> rows, in insertion order per section.
#[derive(Default)]
struct Report(BTreeMap<SectionId, Vec<InfoRow>>);

impl Report {
    /// Adds a row; `None` values are skipped (the field was not reported).
    fn push(&mut self, section: SectionId, label: &str, val: Option<String>) {
        if let Some(v) = val {
            self.0.entry(section).or_default().push(InfoRow {
                label: label.to_string(),
                val: v,
            });
        }
    }

    /// Non-empty sections in `SectionId` order.
    fn into_sections(self) -> Vec<Arc<InfoSection>> {
        self.0
            .into_iter()
            .filter(|(_, rows)| !rows.is_empty())
            .map(|(id, rows)| {
                Arc::new(InfoSection {
                    name: id.display().to_string(),
                    rows,
                })
            })
            .collect()
    }
}

/// Values discovered along the way that later steps or the caller need.
struct Facts {
    hostname: String,
    machine: Option<String>,
    board: Option<String>,
    /// Manufacturer names, used to pick vendor-specific WMI classes.
    vendor_hint: String,
    hypervisor: Option<bool>,
    virt_firmware: Option<bool>,
    rated_ghz: f32,
    disks: Vec<(String, f64)>,
    disk_indices: Vec<u32>,
    is_portable: bool,
    os: OsInfo,
    spec: SpecSummary,
}

impl Facts {
    fn new() -> Self {
        Self {
            hostname: std::env::var("COMPUTERNAME").unwrap_or_default(),
            machine: None,
            board: None,
            vendor_hint: String::new(),
            hypervisor: None,
            virt_firmware: None,
            rated_ghz: DEFAULT_RATED_GHZ,
            disks: Vec::new(),
            disk_indices: Vec::new(),
            is_portable: false,
            os: OsInfo::default(),
            spec: SpecSummary::default(),
        }
    }
}

/// The CPU name without a WMI round trip.
pub(crate) fn registry_cpu_name() -> String {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")
        .and_then(|k| k.get_value("ProcessorNameString"))
        .unwrap_or_default()
}

impl StaticInfo {
    /// What is known before (or without) the WMI inventory.
    pub(crate) fn placeholder() -> Self {
        let facts = Facts::new();
        StaticInfo {
            sections: TelemetrySnapshot::default().sections,
            subtitle: String::new(),
            spec: Arc::new(SpecSummary {
                cpu_name: clean_str(Some(registry_cpu_name())).unwrap_or_default(),
                ..Default::default()
            }),
            ..finish(Report::default(), facts)
        }
    }
}

pub fn collect_static_sections() -> StaticInfo {
    let mut report = Report::default();
    let mut facts = Facts::new();
    if let Ok(cim) = WMIConnection::new() {
        read_computer_system(&cim, &mut report, &mut facts);
        read_enclosure(&cim, &mut facts);
        read_baseboard(&cim, &mut report, &mut facts);
        read_bios(&cim, &mut report, &mut facts);
        read_processor(&cim, &mut report, &mut facts);
        read_graphics(&cim, &mut report, &mut facts);
        read_memory(&cim, &mut report, &mut facts);
        read_physical_disks(&cim, &mut report, &mut facts);
    }
    read_system_drive(&mut report);
    read_windows(&mut report, &mut facts);
    read_firmware(&mut report, &mut facts);
    read_wmi_root(&mut report, &facts.vendor_hint);
    finish(report, facts)
}

fn finish(report: Report, facts: Facts) -> StaticInfo {
    StaticInfo {
        sections: report.into_sections(),
        vendor_hint: facts.vendor_hint,
        rated_ghz: facts.rated_ghz,
        hostname: facts.hostname,
        subtitle: facts
            .machine
            .or(facts.board)
            .unwrap_or_else(|| DEFAULT_SUBTITLE.into()),
        disks: facts.disks,
        disk_indices: facts.disk_indices,
        is_portable: facts.is_portable,
        os: facts.os,
        spec: Arc::new(facts.spec),
    }
}

const WINDOWS_VERSION_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

/// Edition, version and build from the registry (no WMI round trip needed).
fn read_windows(report: &mut Report, facts: &mut Facts) {
    let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(WINDOWS_VERSION_KEY) else {
        return;
    };
    let text = |name: &str| {
        key.get_value::<String, _>(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let build_number = text("CurrentBuildNumber").unwrap_or_default();
    let build = match key.get_value::<u32, _>("UBR") {
        Ok(ubr) if !build_number.is_empty() => format!("{build_number}.{ubr}"),
        _ => build_number.clone(),
    };
    let name = windows_product_name(
        &text("ProductName").unwrap_or_default(),
        build_number.parse().unwrap_or(0),
    );
    // DisplayVersion ("24H2") replaced ReleaseId ("2009") in 20H2.
    let version = text("DisplayVersion")
        .or_else(|| text("ReleaseId"))
        .unwrap_or_default();
    let version_row = match (version.is_empty(), build.is_empty()) {
        (false, false) => Some(format!("{version} (build {build})")),
        (false, true) => Some(version.clone()),
        (true, false) => Some(format!("build {build}")),
        (true, true) => None,
    };
    report.push(SYS, "Windows", (!name.is_empty()).then(|| name.clone()));
    report.push(SYS, "Version", version_row);
    facts.os = OsInfo {
        name,
        version,
        build,
    };
}

/// Marks the machine portable when any enclosure reports a laptop-type chassis.
fn read_enclosure(cim: &WMIConnection, facts: &mut Facts) {
    let Ok(enclosures) = cim.query::<Win32SystemEnclosure>() else {
        return;
    };
    let portable = enclosures
        .iter()
        .any(|e| is_portable_chassis(e.chassis_types.as_deref().unwrap_or(&[])));
    facts.is_portable |= portable;
}

/// First row of a WMI class, if the query worked and returned anything.
fn first<T: DeserializeOwned>(cim: &WMIConnection) -> Option<T> {
    cim.query::<T>().ok()?.into_iter().next()
}

fn read_computer_system(cim: &WMIConnection, report: &mut Report, facts: &mut Facts) {
    let Some(cs) = first::<Win32ComputerSystem>(cim) else {
        return;
    };
    if let Some(n) = clean_str(cs.name.clone()) {
        facts.hostname = n;
    }
    facts
        .vendor_hint
        .push_str(cs.manufacturer.as_deref().unwrap_or(""));
    facts.hypervisor = cs.hypervisor_present;
    facts.is_portable |= cs.pc_system_type == Some(PC_SYSTEM_TYPE_MOBILE);
    facts.machine = join_clean(cs.manufacturer.clone(), cs.model.clone());
    report.push(SYS, "Hostname", clean_str(cs.name));
    report.push(SYS, "Manufacturer", clean_str(cs.manufacturer));
    report.push(SYS, "Model", clean_str(cs.model));
}

fn read_baseboard(cim: &WMIConnection, report: &mut Report, facts: &mut Facts) {
    let Some(bb) = first::<Win32BaseBoard>(cim) else {
        return;
    };
    facts.vendor_hint.push(' ');
    facts
        .vendor_hint
        .push_str(bb.manufacturer.as_deref().unwrap_or(""));
    facts.board = join_clean(bb.manufacturer.clone(), bb.product.clone());
    facts.spec.board = facts.board.clone();
    report.push(BOARD, "Board", facts.board.clone());
    report.push(BOARD, "Board Version", clean_str(bb.version));
}

fn read_bios(cim: &WMIConnection, report: &mut Report, facts: &mut Facts) {
    let Some(b) = first::<Win32Bios>(cim) else {
        return;
    };
    // The calendar date only (no time zone shift), written the way the user's Windows region does.
    let date = b.release_date.as_ref().and_then(|d| {
        let ymd = d.0.format("%Y %m %d").to_string();
        let mut parts = ymd.split(' ').filter_map(|p| p.parse::<u16>().ok());
        let (y, m, day) = (parts.next()?, parts.next()?, parts.next()?);
        Some(local_short_date(y, m, day).unwrap_or_else(|| format!("{y:04}-{m:02}-{day:02}")))
    });
    let version = clean_str(b.smbios_bios_version);
    facts.spec.bios_version = version.clone();
    facts.spec.bios_date = date.clone();
    report.push(BOARD, "BIOS Vendor", clean_str(b.manufacturer));
    report.push(BOARD, "BIOS Version", version);
    report.push(BOARD, "BIOS Date", date);
    report.push(SYS, SERIAL_NUMBER_LABEL, clean_str(b.serial_number));
}

fn read_processor(cim: &WMIConnection, report: &mut Report, facts: &mut Facts) {
    let Some(cpu) = first::<Win32Processor>(cim) else {
        return;
    };
    facts.virt_firmware = cpu.virtualization_firmware_enabled;
    let name = clean_str(cpu.name);
    facts.spec.cpu_name = name.clone().unwrap_or_default();
    report.push(CPU, "Name", name);
    if let Some(mhz) = cpu.max_clock_speed.filter(|&m| m > 0) {
        facts.rated_ghz = (mhz as f32 / 1000.0).max(MIN_RATED_GHZ);
        report.push(
            CPU,
            "Rated Clock",
            Some(format!("{:.2} GHz", facts.rated_ghz)),
        );
    }
    if let (Some(cores), Some(threads)) = (cpu.number_of_cores, cpu.number_of_logical_processors) {
        report.push(
            CPU,
            "Cores / Threads",
            Some(format!("{cores} cores / {threads} threads")),
        );
    }
    report.push(CPU, "Socket", clean_str(cpu.socket_designation));
    report.push(
        CPU,
        "L2 Cache",
        cpu.l2_cache_size.filter(|&k| k > 0).map(fmt_kb),
    );
    report.push(
        CPU,
        "L3 Cache",
        cpu.l3_cache_size.filter(|&k| k > 0).map(fmt_kb),
    );
}

fn read_graphics(cim: &WMIConnection, report: &mut Report, facts: &mut Facts) {
    let Ok(gpus) = cim.query::<Win32VideoController>() else {
        return;
    };
    let mut first_integrated = None;
    for gpu in gpus {
        let Some(name) = clean_str(gpu.name) else {
            continue;
        };
        if is_ignored_adapter(&name) {
            continue;
        }
        let integrated = is_integrated_gpu(&name);
        if integrated {
            first_integrated.get_or_insert_with(|| name.clone());
        } else if facts.spec.gpu_name.is_none() {
            facts.spec.gpu_name = Some(name.clone());
        }
        report.push(GFX, if integrated { "iGPU" } else { "GPU" }, Some(name));
    }
    facts.spec.gpu_name = facts.spec.gpu_name.take().or(first_integrated);
}

/// SMBIOS memory-type code -> marketing name.
fn memory_type_name(code: u32) -> String {
    let name = match code {
        20 => "DDR",
        21 => "DDR2",
        22 => "DDR2 FB-DIMM",
        24 => "DDR3",
        26 => "DDR4",
        27 => "LPDDR",
        28 => "LPDDR2",
        29 => "LPDDR3",
        30 => "LPDDR4",
        32 => "HBM",
        33 => "HBM2",
        34 => "DDR5",
        35 => "LPDDR5",
        36 => "HBM3",
        other => return format!("{UNKNOWN_MEMORY_TYPE} ({other})"),
    };
    name.to_string()
}

const UNKNOWN_MEMORY_TYPE: &str = "Unknown";

/// Whether `memory_type_name` recognized the code (the dashboard shows only known types).
fn raw_type_known(name: &str) -> bool {
    !name.starts_with(UNKNOWN_MEMORY_TYPE)
}

fn gib(bytes: u64) -> f64 {
    (bytes as f64 / BYTES_PER_GIB).round()
}

fn read_memory(cim: &WMIConnection, report: &mut Report, facts: &mut Facts) {
    let Ok(mods) = cim.query::<Win32PhysicalMemory>() else {
        return;
    };
    if mods.is_empty() {
        return;
    }
    // Slot 0 may be empty on laptops: take the first populated module that reports a type.
    let raw_type = mods
        .iter()
        .filter_map(|m| m.smbios_memory_type)
        .find(|&t| t != 0)
        .unwrap_or(0);
    let mtype = memory_type_name(raw_type);
    push_memory_summary(report, &mods, &mtype, &mut facts.spec);
    for (i, m) in mods.iter().enumerate() {
        push_memory_module(report, i + 1, m);
    }
}

/// Type, total size, module count, speeds, profile and voltage.
fn push_memory_summary(
    report: &mut Report,
    mods: &[Win32PhysicalMemory],
    mtype: &str,
    spec: &mut SpecSummary,
) {
    let total: u64 = mods.iter().filter_map(|m| m.capacity).sum();
    let positive_max = |f: fn(&Win32PhysicalMemory) -> Option<u32>| {
        mods.iter().filter_map(f).filter(|&v| v > 0).max()
    };
    let configured = positive_max(|m| m.configured_clock_speed);
    let rated = positive_max(|m| m.speed);
    spec.mem_type = (raw_type_known(mtype)).then(|| mtype.to_string());
    spec.mem_rate_mts = configured.or(rated);
    spec.mem_modules = Some(mods.len());
    report.push(MEM, "Type", Some(mtype.to_string()));
    report.push(MEM, "Size", Some(format!("{:.0} GB", gib(total))));
    report.push(MEM, "Modules", Some(mods.len().to_string()));
    report.push(
        MEM,
        "Speed (configured)",
        configured.map(|v| fmt_mem_speed(mtype, v)),
    );
    report.push(MEM, "Speed (rated)", rated.map(|v| fmt_mem_speed(mtype, v)));
    if let (Some(c), Some(r)) = (configured, rated) {
        report.push(MEM, "Profile", Some(speed_profile(c, r).to_string()));
    }
    let voltage = positive_max(|m| m.configured_voltage);
    report.push(
        MEM,
        "Voltage",
        voltage.map(|mv| format!("{:.2} V", mv as f64 / 1000.0)),
    );
}

fn speed_profile(configured: u32, rated: u32) -> &'static str {
    match configured.cmp(&rated) {
        std::cmp::Ordering::Greater => "Above rated speed (XMP/EXPO or overclock likely active)",
        std::cmp::Ordering::Less => "Below rated speed",
        std::cmp::Ordering::Equal => "At rated speed",
    }
}

/// "Module N" row (size + slot) followed by an unlabeled maker/part-number row.
fn push_memory_module(report: &mut Report, number: usize, m: &Win32PhysicalMemory) {
    let gb = gib(m.capacity.unwrap_or(0));
    let head = match clean_str(m.device_locator.clone()) {
        Some(slot) => format!("{gb:.0} GB, {slot}"),
        None => format!("{gb:.0} GB"),
    };
    report.push(MEM, &format!("Module {number}"), Some(head));
    report.push(
        MEM,
        "",
        join_clean(m.manufacturer.clone(), m.part_number.clone()),
    );
}

fn read_physical_disks(cim: &WMIConnection, report: &mut Report, facts: &mut Facts) {
    let Ok(mut drives) = cim.query::<Win32DiskDrive>() else {
        return;
    };
    drives.sort_by_key(|d| d.index.unwrap_or(u32::MAX));
    for d in drives {
        let Some(model) = clean_str(d.model) else {
            continue;
        };
        let size_bytes = d.size.unwrap_or(0);
        let gb = size_bytes as f64 / BYTES_PER_GB;
        let index = d.index.unwrap_or(facts.disks.len() as u32);
        // An empty card reader reports no size: show the model alone, not "0GB".
        let text = if size_bytes > 0 {
            format!("{model}, {}", fmt_capacity(gb))
        } else {
            model.clone()
        };
        report.push(DISK, &format!("Disk {index}"), Some(text));
        facts.disk_indices.push(index);
        facts.disks.push((model, gb));
    }
}

/// Usage of the Windows drive only. `Win32_LogicalDisk` would query every drive letter, and an
/// unreachable network drive can hold that up for a long time.
fn read_system_drive(report: &mut Report) {
    let drive = system_drive();
    let Some((used_gb, total_gb, _)) =
        disk_space(&format!("{drive}\\")).and_then(|(size, free)| drive_usage(size, free))
    else {
        return;
    };
    report.push(
        DISK,
        &system_drive_row_label(&drive),
        Some(drive_usage_text(used_gb, total_gb)),
    );
}

/// (used GiB, total GiB, used %) of a drive of `size` bytes with `free` bytes free.
pub(crate) fn drive_usage(size: u64, free: u64) -> Option<(f64, f64, u8)> {
    if size == 0 {
        return None;
    }
    let used = size.saturating_sub(free);
    let pct = ((used as f64 / size as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;
    Some((
        used as f64 / BYTES_PER_GIB,
        size as f64 / BYTES_PER_GIB,
        pct,
    ))
}

/// Value of the Storage section's system drive row.
pub(crate) fn drive_usage_text(used_gb: f64, total_gb: f64) -> String {
    format!("{used_gb:.1} GB used / {total_gb:.1} GB")
}

/// Label of the Storage section's system drive row, e.g. "C: Drive".
pub(crate) fn system_drive_row_label(drive: &str) -> String {
    format!("{drive} Drive")
}

// ---------- firmware: registry + TPM ----------

fn read_firmware(report: &mut Report, facts: &mut Facts) {
    read_boot_mode(report, &mut facts.spec);
    report.push(
        FW,
        "Virtualization",
        virtualization_text(facts).map(String::from),
    );
    report.push(FW, "TPM", read_tpm());
}

fn read_boot_mode(report: &mut Report, spec: &mut SpecSummary) {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let Ok(key) = hklm.open_subkey(SECURE_BOOT_KEY) else {
        spec.boot_mode = Some("Legacy / CSM");
        report.push(FW, "Boot mode", spec.boot_mode.map(String::from));
        return;
    };
    spec.boot_mode = Some("UEFI");
    report.push(FW, "Boot mode", spec.boot_mode.map(String::from));
    if let Ok(v) = key.get_value::<u32, _>("UEFISecureBootEnabled") {
        spec.secure_boot = Some(v == 1);
        let state = if v == 1 { "Enabled" } else { "Disabled" };
        report.push(FW, "Secure Boot", Some(state.into()));
    }
}

/// A running hypervisor wins; otherwise report the firmware switch if known.
fn virtualization_text(facts: &Facts) -> Option<&'static str> {
    if facts.hypervisor == Some(true) {
        return Some("Enabled (a hypervisor is running)");
    }
    facts.virt_firmware.map(|enabled| {
        if enabled {
            "Enabled in firmware"
        } else {
            "Disabled in firmware"
        }
    })
}

fn read_tpm() -> Option<String> {
    let con = WMIConnection::with_namespace_path(TPM_NAMESPACE).ok()?;
    let tpm = first::<Win32Tpm>(&con)?;
    let versions = tpm.spec_version.unwrap_or_default();
    let spec = versions.split(',').next().unwrap_or("").trim().to_string();
    Some(if spec.is_empty() {
        "Present".to_string()
    } else {
        format!("Present, spec {spec}")
    })
}

// ---------- root\WMI: thermal zones + vendor classes ----------

/// Adds the "Vendor Classes" row. The ACPI thermal zones are live values, read by the collector.
fn read_wmi_root(report: &mut Report, vendor_hint: &str) {
    let Ok(root) = WMIConnection::with_namespace_path(WMI_ROOT_NAMESPACE) else {
        return;
    };
    report.push(FW, "Vendor Classes", vendor_classes(&root, vendor_hint));
}

/// WMI classes the board vendor exposes (e.g. Acer/ASUS fan or gaming interfaces).
fn vendor_classes(root: &WMIConnection, vendor_hint: &str) -> Option<String> {
    let cond = vendor_class_patterns(vendor_hint)
        .iter()
        .map(|p| format!("__CLASS LIKE '%{p}%'"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let objects = root
        .exec_query(format!("SELECT * FROM meta_class WHERE {cond}"))
        .ok()?;
    let mut found: Vec<String> = objects
        .filter_map(|o| o.ok())
        .filter_map(|o| o.class().ok())
        .collect();
    found.sort();
    found.dedup();
    (!found.is_empty()).then(|| found.join(", "))
}
