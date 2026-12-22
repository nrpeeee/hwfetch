use crate::net::NetUsage;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(crate) struct InfoRow {
    pub(crate) label: String,
    pub(crate) val: String,
}

#[derive(Clone, Debug)]
pub(crate) struct InfoSection {
    pub(crate) name: String,
    pub(crate) rows: Vec<InfoRow>,
}

#[derive(Clone, Debug)]
pub(crate) struct CoreReading {
    pub(crate) label: String,
    pub(crate) is_p_core: bool,
    pub(crate) ghz: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct HeroSensor {
    pub(crate) title: String,
    pub(crate) display_val: String,
    pub(crate) ratio: f32,
    pub(crate) is_hot: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct TelemetrySnapshot {
    pub(crate) sections: Vec<Arc<InfoSection>>,
    pub(crate) hero_sensors: Vec<HeroSensor>,
    pub(crate) cores: Vec<CoreReading>,
    pub(crate) avg_ghz: f32,
    pub(crate) max_ghz: f32,
    pub(crate) peak_ceiling: f32,
    pub(crate) has_hybrid: bool,
    pub(crate) ram_used_gb: f64,
    pub(crate) ram_total_gb: f64,
    pub(crate) ram_load_pct: u32,
    pub(crate) disk_read_mbs: f64,
    pub(crate) disk_write_mbs: f64,
    pub(crate) disk_used_gb: f64,
    pub(crate) disk_total_gb: f64,
    pub(crate) disk_used_pct: u8,
    pub(crate) hostname: String,
    pub(crate) subtitle: String,
    pub(crate) cpu_load: Option<f64>,
    pub(crate) processes: Option<u32>,
    pub(crate) net: NetUsage,
    pub(crate) local_ip: String,
    pub(crate) live: LiveSensors,
    pub(crate) cpu_sensor: CpuSensorState,
    pub(crate) disks: Vec<(String, f64)>,
    /// Windows edition / version / build (static).
    pub(crate) os: OsInfo,
    /// Static hardware facts for the dashboard cards.
    pub(crate) spec: Arc<SpecSummary>,
    /// The card the GPU readings belong to.
    pub(crate) gpu_name: Option<String>,
    pub(crate) uptime_secs: u64,
    /// `None` on machines without a system battery.
    pub(crate) battery: Option<BatteryInfo>,
    pub(crate) displays: Vec<DisplayInfo>,
    /// Every fan the Sensors tab lists, as numbers (for the dashboard's Fans card).
    pub(crate) fans: Vec<FanReading>,
    /// Lines that belong in Copy all / Save but not on screen (e.g. why a probe was skipped).
    pub(crate) export_notes: Vec<InfoRow>,
}

/// The one-time hardware facts the dashboard cards show, as values (the Details tab shows the
/// same facts as formatted rows; nothing reads those rows back).
#[derive(Clone, Debug, Default)]
pub(crate) struct SpecSummary {
    pub(crate) cpu_name: String,
    /// First discrete GPU, else the first integrated one.
    pub(crate) gpu_name: Option<String>,
    pub(crate) board: Option<String>,
    /// "DDR5", "LPDDR4", ...
    pub(crate) mem_type: Option<String>,
    /// Configured speed, else the rated one (MT/s).
    pub(crate) mem_rate_mts: Option<u32>,
    pub(crate) mem_modules: Option<usize>,
    pub(crate) bios_version: Option<String>,
    pub(crate) bios_date: Option<String>,
    /// "UEFI" or "Legacy / CSM".
    pub(crate) boot_mode: Option<&'static str>,
    pub(crate) secure_boot: Option<bool>,
}

/// Windows edition and version, e.g. "Windows 11 Pro", "24H2", "26100.2314".
#[derive(Clone, Debug, Default)]
pub(crate) struct OsInfo {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) build: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct BatteryInfo {
    pub(crate) percent: Option<u8>,
    pub(crate) on_ac: Option<bool>,
    pub(crate) charging: bool,
    /// Windows' estimate while on battery.
    pub(crate) secs_left: Option<u32>,
    /// Watts into (+) or out of (-) the battery, when the firmware reports it.
    pub(crate) rate_w: Option<f64>,
    /// Full-charge capacity as % of design capacity, when the firmware reports both.
    pub(crate) health_pct: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplayInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) hz: u32,
    pub(crate) primary: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FanReading {
    pub(crate) label: String,
    pub(crate) rpm: f64,
}

impl Default for TelemetrySnapshot {
    fn default() -> Self {
        Self {
            sections: vec![Arc::new(InfoSection {
                name: SectionId::System.display().into(),
                rows: vec![InfoRow {
                    label: "Status".into(),
                    val: "Collecting hardware telemetry...".into(),
                }],
            })],
            hero_sensors: Vec::new(),
            cores: Vec::new(),
            avg_ghz: 0.0,
            max_ghz: 0.0,
            peak_ceiling: 5.0,
            has_hybrid: false,
            ram_used_gb: 0.0,
            ram_total_gb: 1.0,
            ram_load_pct: 0,
            disk_read_mbs: 0.0,
            disk_write_mbs: 0.0,
            disk_used_gb: 0.0,
            disk_total_gb: 1.0,
            disk_used_pct: 0,
            hostname: std::env::var("COMPUTERNAME").unwrap_or_default(),
            subtitle: String::new(),
            cpu_load: None,
            processes: None,
            net: NetUsage::default(),
            gpu_name: None,
            local_ip: String::new(),
            live: LiveSensors::default(),
            cpu_sensor: CpuSensorState::default(),
            disks: Vec::new(),
            os: OsInfo::default(),
            spec: Arc::default(),
            uptime_secs: 0,
            battery: None,
            displays: Vec::new(),
            fans: Vec::new(),
            export_notes: Vec::new(),
        }
    }
}

/// What a sensor reading measures (drives its unit and formatting).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SensorKind {
    Temp,
    Fan,
    Power,
    Load,
    Clock,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DriveLive {
    pub(crate) name: String,
    pub(crate) temp_c: Option<f64>,
    pub(crate) used_pct: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LiveSensors {
    pub(crate) cpu_temp: Option<f64>,
    pub(crate) cpu_power: Option<f64>,
    pub(crate) cpu_volt: Option<f64>,
    pub(crate) cpu_fan: Option<f64>,
    pub(crate) gpu_load: Option<f64>,
    pub(crate) gpu_temp: Option<f64>,
    pub(crate) gpu_clock: Option<f64>,
    pub(crate) gpu_power: Option<f64>,
    pub(crate) gpu_fan: Option<f64>,
    pub(crate) gpu_vram_mb: Option<f64>,
    pub(crate) gpu_vram_total_mb: Option<f64>,
    pub(crate) board_temp: Option<f64>,
    pub(crate) drives: Vec<DriveLive>,
}

// ---------- direct CPU sensors through the PawnIO driver (no LibreHardwareMonitor) ----------
// PawnIO (https://pawnio.eu) is a signed driver. Its signed modules IntelMSR.bin / AMDFamily17.bin
// (PawnIO.Modules, LGPL-2.1, used unmodified) expose read-only access to a whitelist of MSRs / SMN.
// The older AMD (K8/K10), Zhaoxin and Dell SMM modules follow the same pattern.
#[derive(Clone, Debug, Default)]
pub(crate) struct CpuSensorState {
    pub(crate) text: String,
    pub(crate) action: SensorAction,
}

/// What clicking the CPU-sensor status chip does. The discriminants are what the Slint
/// `BrandS.action` int carries (`> 0` makes the chip clickable).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SensorAction {
    #[default]
    None = 0,
    RelaunchAdmin = 1,
    InstallDriver = 2,
    DownloadModules = 3,
}

/// The sections of the Details tab. Declaration order is display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SectionId {
    System,
    Processor,
    Mainboard,
    Graphics,
    Memory,
    Storage,
    Firmware,
    Sensors,
}

impl SectionId {
    /// Heading shown in the UI (also the `InfoSection::name`).
    pub(crate) fn display(self) -> &'static str {
        match self {
            SectionId::System => "SYSTEM",
            SectionId::Processor => "PROCESSOR",
            SectionId::Mainboard => "MAINBOARD",
            SectionId::Graphics => "GRAPHICS",
            SectionId::Memory => "MEMORY",
            SectionId::Storage => "STORAGE",
            SectionId::Firmware => "FIRMWARE / WMI",
            SectionId::Sensors => "SENSORS",
        }
    }

    /// Every section, in display order.
    pub(crate) const ALL: [SectionId; 8] = [
        SectionId::System,
        SectionId::Processor,
        SectionId::Mainboard,
        SectionId::Graphics,
        SectionId::Memory,
        SectionId::Storage,
        SectionId::Firmware,
        SectionId::Sensors,
    ];

    pub(crate) fn from_display(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.display() == name)
    }

    /// Details-tab page (index into `TAB_NAMES`) this section appears on.
    pub(crate) fn tab(self) -> usize {
        match self {
            SectionId::Processor => 1,
            SectionId::Graphics | SectionId::Memory => 2,
            SectionId::Sensors => 3,
            _ => 0,
        }
    }
}
