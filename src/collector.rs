//! Background telemetry collector.

use super::*;
use std::sync::mpsc;

// ---- timing / cadence (previously bare literals scattered through the loop) ----
pub(crate) const LOOP_INTERVAL: Duration = Duration::from_millis(500);
const DIRECT_RETRY_INTERVAL: Duration = Duration::from_secs(10);
/// Offset unit for deferring non-critical probes after startup (first tick stays light).
const STAGGER_STEP: Duration = Duration::from_millis(250);
/// Re-read the local IP this often.
const IP_REFRESH_PERIOD: Duration = Duration::from_secs(10);
/// Re-read drive temperatures this often.
const DRIVE_REFRESH_PERIOD: Duration = Duration::from_millis(2500);
/// Re-query the Acer WMI sensors this often. Each WMI round trip is slow (tens of ms),
/// so the cheap sources (PDH, NVML, PawnIO) keep their steady 500 ms rhythm in between.
const ACER_REFRESH_PERIOD: Duration = Duration::from_secs(2);
/// Dell SMM calls stall the CPU briefly (they run inside an SMI), so they share the Acer cadence.
const DELL_REFRESH_PERIOD: Duration = Duration::from_secs(2);
/// Re-read the motherboard Super I/O chip this often (a few dozen port reads per poll).
const SUPERIO_REFRESH_PERIOD: Duration = Duration::from_secs(2);
/// Keep showing the last Super I/O reading this long while the ISA bus stays busy, so a
/// momentary lock collision with another monitoring tool does not blank the values.
const SUPERIO_STALE_AFTER: Duration = Duration::from_secs(10);
/// Same grace window for Dell SMM when the ISA bus lock is momentarily contended.
const DELL_STALE_AFTER: Duration = Duration::from_secs(10);
/// Battery charge / status / rate. Cheap API call plus one small WMI query.
const BATTERY_REFRESH_PERIOD: Duration = Duration::from_secs(3);
/// Battery capacity (health) barely changes; read it rarely.
const BATTERY_CAPACITY_REFRESH_PERIOD: Duration = Duration::from_secs(300);
/// Display modes change only when the user changes them.
const DISPLAY_REFRESH_PERIOD: Duration = Duration::from_secs(10);
/// Re-query the ACPI thermal zones this often; only used when nothing better exists.
const ACPI_REFRESH_PERIOD: Duration = Duration::from_secs(3);
/// Re-read the system drive's free space this often.
const DISK_USAGE_REFRESH_PERIOD: Duration = Duration::from_secs(30);
/// Manufacturer substrings (lowercase) that enable the Dell SMM reader.
const DELL_VENDOR_MARKERS: [&str; 2] = ["dell", "alienware"];

/// A deadline-based schedule: `due()` is true the first time and then once per `period`.
/// Unlike counting ticks, a slow sample cannot stretch or shift the cadence.
struct Every {
    period: Duration,
    next: Instant,
}

impl Every {
    fn new(period: Duration) -> Self {
        Self {
            period,
            next: Instant::now(),
        }
    }

    /// Like `new`, but the first run is deferred so slow probes do not all fire on tick 0.
    fn after(period: Duration, delay: Duration) -> Self {
        Self {
            period,
            next: Instant::now() + delay,
        }
    }

    fn due(&mut self) -> bool {
        let now = Instant::now();
        if now < self.next {
            return false;
        }
        self.next = now + self.period;
        true
    }
}

// ---- CPU clock ceiling used to scale the per-core bars ----
const MIN_PEAK_CEILING_GHZ: f32 = 5.0;
const RATED_CLOCK_HEADROOM: f32 = 1.25;
const CEILING_BUMP_GHZ: f32 = 0.3;

const DIRECT_OK_TEXT: &str = "CPU sensors: direct (PawnIO)";
const DIRECT_LOST_TEXT: &str = "CPU sensors: no readings, reconnecting…";
/// Empty CPU reads in a row (one per 500 ms tick) before the PawnIO handle is reopened.
const DIRECT_MAX_EMPTY_READS: u32 = 20;
/// Failed Dell SMM polls in a row (one per `DELL_REFRESH_PERIOD`) before the module is reopened.
const DELL_MAX_FAILED_POLLS: u32 = 10;
/// Empty Super I/O polls in a row (one per `SUPERIO_REFRESH_PERIOD`) before the chip is reopened.
const SUPERIO_MAX_FAILED_POLLS: u32 = 5;

const WMI_ROOT_NAMESPACE: &str = r"root\WMI";

/// How long closing the app waits for the collector to finish its tick and release the hardware.
/// Bounded, so a hung WMI or driver call cannot keep the process alive.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// Stops the collector thread when dropped and waits until its readers are closed. Without this
/// the process would end mid-poll and the Super I/O chip could stay in configuration mode or on
/// another register bank (see `SuperIo`'s `Drop`).
pub struct CollectorHandle {
    /// Never sent on: dropping it is the stop signal, which also ends the sleep between ticks.
    stop: Option<mpsc::Sender<()>>,
    /// Disconnects once the thread has dropped its `Collector`.
    done: mpsc::Receiver<()>,
}

impl Drop for CollectorHandle {
    fn drop(&mut self) {
        self.stop = None;
        let _ = self.done.recv_timeout(SHUTDOWN_TIMEOUT);
    }
}

/// Spawns the collector thread. Every snapshot is handed to `deliver`; the thread stops when
/// `deliver` returns `false` (the window is gone) or the returned handle is dropped.
pub fn spawn_collector(
    mut deliver: impl FnMut(TelemetrySnapshot) -> bool + Send + 'static,
) -> CollectorHandle {
    let (stop, stopped) = mpsc::channel::<()>();
    let (done_tx, done) = mpsc::channel::<()>();
    thread::spawn(move || {
        // Declared before the collector, so it is dropped after it, also when a tick panics.
        let _done = done_tx;
        // Built inside the thread: several members (COM/WMI, PDH handles) are not Send.
        let mut collector = Collector::new();
        let mut wait = Duration::ZERO;
        while stopped.recv_timeout(wait) == Err(mpsc::RecvTimeoutError::Timeout) {
            let started = Instant::now();
            if !deliver(collector.tick()) {
                break; // UI closed
            }
            // Wait only for what is left of the period, so slow ticks don't add to it.
            wait = LOOP_INTERVAL.saturating_sub(started.elapsed());
        }
    });
    CollectorHandle {
        stop: Some(stop),
        done,
    }
}

/// Everything the collector needs between ticks.
struct Collector {
    topo: Vec<CoreTopo>,
    has_hybrid: bool,
    info: StaticInfo,
    cpu_name: String,
    direct: DirectLink,
    peak_ceiling: f32,
    pdh: Option<PdhPoller>,
    acer: Option<Result<AcerGaming, String>>,
    /// Last Acer WMI result, reused on the ticks between refreshes.
    acer_cache: Option<Result<Vec<VendorReading>, String>>,
    ip_refresh: Every,
    drive_refresh: Every,
    acer_refresh: Every,
    dell_refresh: Every,
    superio_refresh: Every,
    acpi_refresh: Every,
    local_ip: String,
    nvml: Option<nvml_wrapper::Nvml>,
    drive_cache: Vec<DriveLive>,
    /// One open device handle per physical disk (same order as `info.disk_indices`).
    drive_probes: Vec<DriveTempProbe>,
    dell: DellLink,
    /// Last Dell SMM reading, reused on the ticks between refreshes.
    dell_cache: Option<Vec<VendorReading>>,
    /// When `dell_cache` was last refreshed with real data.
    dell_fresh_at: Option<Instant>,
    superio: SuperIoLink,
    /// Last Super I/O reading, reused on the ticks between refreshes.
    superio_cache: Option<SuperIoReading>,
    /// When `superio_cache` was last refreshed with real data.
    superio_fresh_at: Option<Instant>,
    acpi: Option<AcpiZones>,
    /// ACPI thermal zones from the last query: (name, deg C).
    acpi_cache: Vec<(String, f64)>,
    /// System drive usage: (used GiB, total GiB, used %), refreshed while the app runs.
    disk_usage: (f64, f64, u8),
    disk_usage_refresh: Every,
    battery: BatteryLink,
    displays: Vec<DisplayInfo>,
    display_refresh: Every,
}

/// Laptop battery: `GetSystemPowerStatus` for charge / status, root\WMI for the charge rate and
/// the capacities behind the health figure. The WMI connection is opened only if a battery
/// exists, and any WMI part that fails (some need admin) is simply left out.
struct BatteryLink {
    wmi: Option<WMIConnection>,
    refresh: Every,
    capacity_refresh: Every,
    health_pct: Option<f64>,
    last: Option<BatteryInfo>,
}

impl BatteryLink {
    fn new() -> Self {
        let wmi = power_status()
            .and_then(|_| WMIConnection::with_namespace_path(WMI_ROOT_NAMESPACE).ok());
        Self {
            wmi,
            refresh: Every::new(BATTERY_REFRESH_PERIOD),
            capacity_refresh: Every::new(BATTERY_CAPACITY_REFRESH_PERIOD),
            health_pct: None,
            last: None,
        }
    }

    fn read(&mut self) -> Option<BatteryInfo> {
        if !self.refresh.due() {
            return self.last.clone();
        }
        let Some(status) = power_status() else {
            self.last = None;
            return None;
        };
        if self.capacity_refresh.due() {
            self.health_pct = self
                .wmi
                .as_ref()
                .and_then(read_battery_health)
                .or(self.health_pct);
        }
        let info = BatteryInfo {
            percent: status.percent,
            on_ac: status.on_ac,
            charging: status.charging,
            // Windows' estimate only means something while running on the battery.
            secs_left: status.secs_left.filter(|_| status.on_ac == Some(false)),
            rate_w: self.wmi.as_ref().and_then(read_battery_rate),
            health_pct: self.health_pct,
        };
        self.last = Some(info.clone());
        Some(info)
    }
}

/// Net watts into (+) or out of (-) all batteries; `None` when the firmware reports no rate.
fn read_battery_rate(con: &WMIConnection) -> Option<f64> {
    let batteries = con.query::<BatteryStatusWmi>().ok()?;
    let mut total_mw: Option<i64> = None;
    for b in batteries {
        let mw = match (b.charging, b.discharging) {
            (Some(true), _) => b.charge_rate.map(i64::from),
            (_, Some(true)) => b.discharge_rate.map(|r| -i64::from(r)),
            _ => Some(0),
        };
        if let Some(mw) = mw {
            *total_mw.get_or_insert(0) += mw;
        }
    }
    // Some firmware reports 0 even while charging; treat "all zero while (dis)charging" as unknown.
    total_mw.filter(|mw| *mw != 0).map(|mw| mw as f64 / 1000.0)
}

/// Full-charge vs design capacity summed over all batteries.
fn read_battery_health(con: &WMIConnection) -> Option<f64> {
    let full: u32 = con
        .query::<BatteryFullChargedCapacityWmi>()
        .ok()?
        .iter()
        .filter_map(|b| b.full_charged_capacity)
        .sum();
    let design: u32 = con
        .query::<BatteryStaticDataWmi>()
        .ok()?
        .iter()
        .filter_map(|b| b.designed_capacity)
        .sum();
    battery_health_pct(full, design)
}

/// Spinning fans for the dashboard's Fans card, from the same caches (and in the same order) as
/// the Sensors tab rows: Super I/O, then Dell SMM, then Acer WMI. The first source to name a fan
/// wins; vendor labels carry no "Dell SMM" / "(Acer WMI)" decoration here.
fn fan_readings(
    superio: Option<&SuperIoReading>,
    dell: Option<&[VendorReading]>,
    acer: Option<&[VendorReading]>,
) -> Vec<FanReading> {
    let board = superio
        .into_iter()
        .flat_map(|r| r.fans.iter().map(|f| (f.label.clone(), f.rpm)));
    let vendor = dell
        .into_iter()
        .chain(acer)
        .flatten()
        .filter(|r| r.sensor.kind() == SensorKind::Fan)
        .map(|r| (r.sensor.label().to_string(), r.value));
    let mut fans: Vec<FanReading> = Vec::new();
    for (label, rpm) in board.chain(vendor) {
        if rpm > 0.0 && !fans.iter().any(|f| f.label == label) {
            fans.push(FanReading { label, rpm });
        }
    }
    fans
}

/// Universal laptop / OEM fallback: the ACPI thermal zones exposed through WMI.
struct AcpiZones {
    con: WMIConnection,
}

impl AcpiZones {
    fn new() -> Option<Self> {
        WMIConnection::with_namespace_path(WMI_ROOT_NAMESPACE)
            .ok()
            .map(|con| Self { con })
    }

    /// Every plausible zone as (name, deg C); empty when the query fails (it often needs admin).
    fn read(&self) -> Vec<(String, f64)> {
        let Ok(zones) = self.con.query::<AcpiThermalZone>() else {
            return Vec::new();
        };
        zones
            .into_iter()
            .filter_map(|z| {
                let celsius = acpi_zone_celsius(z.current_temperature?)?;
                Some((
                    z.instance_name
                        .unwrap_or_else(|| ACPI_ZONE_FALLBACK_NAME.into()),
                    celsius,
                ))
            })
            .collect()
    }
}

/// Row label for a thermal zone that reports no instance name.
const ACPI_ZONE_FALLBACK_NAME: &str = "ACPI Thermal Zone";

/// The Dell SMM connection, opened only on Dell / Alienware machines (rate-limited retry).
struct DellLink {
    enabled: bool,
    reader: Option<DellSmm>,
    state: String,
    last_attempt: Option<Instant>,
    /// Set after an error that retrying cannot fix (see `PawnErr::is_retryable`).
    gave_up: bool,
    /// Consecutive polls that returned no readings.
    failed_polls: u32,
}

impl DellLink {
    fn new(vendor_hint: &str) -> Self {
        let hint = vendor_hint.to_lowercase();
        Self {
            enabled: DELL_VENDOR_MARKERS.iter().any(|m| hint.contains(m)),
            reader: None,
            state: String::new(),
            last_attempt: None,
            gave_up: false,
            failed_polls: 0,
        }
    }

    /// Opens the module if needed (rate limited), then reads it.
    fn poll(&mut self) -> Option<Vec<VendorReading>> {
        if !self.enabled {
            return None;
        }
        if self.reader.is_none() && !self.gave_up && retry_due(self.last_attempt) {
            self.last_attempt = Some(Instant::now());
            match DellSmm::open() {
                Ok(d) => self.reader = Some(d),
                Err(e) => {
                    self.gave_up = !e.is_retryable();
                    self.state = e.state().text.replace("CPU sensors", "Dell SMM");
                }
            }
        }
        // A failed read (e.g. a busy ISA bus) is `None`, so the caller can keep the last values.
        let readings = match self.reader.as_ref()?.read_sensors() {
            Ok(readings) => Some(readings),
            Err(e) => {
                self.state = format!("Dell SMM: {e}");
                None
            }
        };
        self.failed_polls = if readings.is_some() {
            0
        } else {
            self.failed_polls + 1
        };
        if self.failed_polls >= DELL_MAX_FAILED_POLLS {
            // Driver gone or module no longer answering: reopen through the rate-limited path.
            self.reader = None;
            self.failed_polls = 0;
            self.last_attempt = Some(Instant::now());
            self.state = "Dell SMM: no readings, reconnecting…".into();
        }
        readings
    }
}

/// The motherboard Super I/O connection: opened once, retried at a limited rate until it is
/// known whether a supported chip exists.
struct SuperIoLink {
    /// Why the probe is not run at all, if it is not.
    skipped: Option<SuperIoSkip>,
    reader: Option<SuperIo>,
    /// True once detection finished (a chip was found, or none is supported on this board).
    settled: bool,
    /// A chip has delivered readings since the app started.
    had_data: bool,
    /// Consecutive polls without any reading (busy-bus polls not counted).
    failed_polls: u32,
    last_attempt: Option<Instant>,
    chips: Vec<&'static str>,
    notes: Vec<String>,
}

impl SuperIoLink {
    /// `laptop_like`: portable chassis, or a laptop vendor reader (Dell SMM / Acer WMI) in use.
    /// Those machines may have their embedded controller on the Super I/O ports, so the probe
    /// waits for an explicit HWFETCH_FORCE_SUPERIO=1 there.
    fn new(laptop_like: bool) -> Self {
        let skipped = if SuperIo::disabled_by_user() {
            Some(SuperIoSkip::ByUser)
        } else if laptop_like && !SuperIo::forced_by_user() {
            Some(SuperIoSkip::Laptop)
        } else {
            None
        };
        Self {
            skipped,
            reader: None,
            settled: false,
            had_data: false,
            failed_polls: 0,
            last_attempt: None,
            chips: Vec::new(),
            notes: Vec::new(),
        }
    }

    fn poll(&mut self) -> Option<SuperIoReading> {
        if self.skipped.is_some() {
            return None;
        }
        if !self.settled && retry_due(self.last_attempt) {
            self.last_attempt = Some(Instant::now());
            self.try_open();
        }
        match self.reader.as_mut()?.read() {
            Ok(reading) => {
                self.had_data = true;
                self.failed_polls = 0;
                Some(reading)
            }
            // Another tool holds the bus right now; that says nothing about the chip.
            Err(PawnErr::BusLock(BusLockError::Busy)) => None,
            Err(_) => {
                self.failed_polls += 1;
                if self.had_data && self.failed_polls >= SUPERIO_MAX_FAILED_POLLS {
                    // The driver was restarted, or the firmware locked the chip's I/O space again
                    // during sleep. Opening afresh repeats detection and the unlock.
                    self.reader = None;
                    self.settled = false;
                    self.failed_polls = 0;
                    self.last_attempt = None;
                }
                None
            }
        }
    }

    fn try_open(&mut self) {
        // Driver missing / ISA bus busy are retried later; not elevated / unsupported are not
        // (nothing changes until a restart). The CPU row already explains driver problems, so
        // only a refused bus lock is shown here.
        let sio = match SuperIo::open() {
            Ok(sio) => sio,
            Err(e) => {
                self.settled = !e.is_retryable();
                self.notes = match e {
                    PawnErr::BusLock(BusLockError::Denied) => vec![e.reason()],
                    _ => Vec::new(),
                };
                return;
            }
        };
        // A chip that worked before is still there: keep looking until it answers again.
        self.settled = sio.has_devices() || !self.had_data;
        self.notes = sio.unsupported_notes().to_vec();
        // Keep the driver handle only when there is something to read.
        if sio.has_devices() {
            self.chips = sio.chip_names();
            self.reader = Some(sio);
        }
    }
}

/// Why the Super I/O probe was not run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SuperIoSkip {
    /// HWFETCH_NO_SUPERIO (or the legacy PCINFO_NO_SUPERIO) is set.
    ByUser,
    /// Portable chassis or a laptop vendor reader in use (HWFETCH_FORCE_SUPERIO=1 overrides).
    Laptop,
}

impl SuperIoSkip {
    fn text(self) -> &'static str {
        match self {
            SuperIoSkip::ByUser => "skipped (HWFETCH_NO_SUPERIO is set)",
            SuperIoSkip::Laptop => "not probed on laptops (HWFETCH_FORCE_SUPERIO=1 probes anyway)",
        }
    }
}

/// The PawnIO connection plus its retry bookkeeping.
struct DirectLink {
    reader: Option<CpuDirect>,
    state: CpuSensorState,
    /// `None` until the first attempt (no subtraction from `Instant::now()`, which can underflow
    /// shortly after boot).
    last_attempt: Option<Instant>,
    /// Set after an error that retrying cannot fix (unsupported CPU, not elevated).
    gave_up: bool,
    /// Consecutive reads that returned nothing at all.
    empty_reads: u32,
}

impl DirectLink {
    fn new() -> Self {
        Self {
            reader: None,
            state: CpuSensorState::default(),
            last_attempt: None,
            gave_up: false,
            empty_reads: 0,
        }
    }

    /// Opens the driver if it is not open yet (rate limited), then reads it.
    fn poll(&mut self, topo: &[CoreTopo], cpu_name: &str) -> Option<CpuDirectReading> {
        if self.reader.is_none() && !self.gave_up && retry_due(self.last_attempt) {
            self.last_attempt = Some(Instant::now());
            match CpuDirect::open(topo, cpu_name) {
                Ok(d) => {
                    self.reader = Some(d);
                    self.state = CpuSensorState {
                        text: DIRECT_OK_TEXT.into(),
                        action: SensorAction::None,
                    };
                }
                Err(e) => {
                    self.gave_up = !e.is_retryable();
                    self.state = e.state();
                }
            }
        }
        let reader = self.reader.as_mut()?;
        let reading = reader.read();
        self.state.text = match reader.lock_error() {
            Some(e @ BusLockError::Denied) => format!("CPU sensors: {e}"),
            _ => DIRECT_OK_TEXT.into(),
        };
        let empty = reading.pkg_temp.is_none()
            && reading.core_max.is_none()
            && reading.core_avg.is_none()
            && reading.power_w.is_none()
            && reading.vid.is_none();
        self.empty_reads = if empty { self.empty_reads + 1 } else { 0 };
        if self.empty_reads >= DIRECT_MAX_EMPTY_READS {
            // The driver went away (uninstalled / updated) or stopped answering: drop the handle
            // so the normal open-and-retry path takes over, and say so in the status chip.
            self.reader = None;
            self.empty_reads = 0;
            self.last_attempt = Some(Instant::now());
            self.state = CpuSensorState {
                text: DIRECT_LOST_TEXT.into(),
                action: SensorAction::None,
            };
            return None;
        }
        Some(reading)
    }

    /// The status text describes a problem, not "connected" or "not tried yet".
    fn has_problem(&self) -> bool {
        !self.state.text.is_empty() && self.state.text != DIRECT_OK_TEXT
    }
}

/// True on the first attempt and then once per `DIRECT_RETRY_INTERVAL`.
fn retry_due(last_attempt: Option<Instant>) -> bool {
    last_attempt.is_none_or(|t| t.elapsed() >= DIRECT_RETRY_INTERVAL)
}

/// Average / peak clock across all cores.
fn clock_stats(cores: &[CoreReading]) -> (f32, f32) {
    if cores.is_empty() {
        return (0.0, 0.0);
    }
    let sum: f32 = cores.iter().map(|c| c.ghz).sum();
    let peak = cores.iter().map(|c| c.ghz).fold(0.0_f32, f32::max);
    (sum / cores.len() as f32, peak)
}

fn read_cpu_name() -> String {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")
        .and_then(|k| k.get_value("ProcessorNameString"))
        .unwrap_or_default()
}

fn row(label: impl Into<String>, val: String) -> InfoRow {
    InfoRow {
        label: label.into(),
        val,
    }
}

impl Collector {
    fn new() -> Self {
        let topo = get_core_topology();
        let has_hybrid = topo.iter().any(|c| c.is_p_core) && topo.iter().any(|c| !c.is_p_core);
        let info = collect_static_sections();
        let vendor_hint = info.vendor_hint.clone();
        let dell = DellLink::new(&vendor_hint);
        let acer = AcerGaming::new().transpose();
        let laptop_like = info.is_portable || dell.enabled || matches!(acer, Some(Ok(_)));
        let peak_ceiling = (info.rated_ghz * RATED_CLOCK_HEADROOM).max(MIN_PEAK_CEILING_GHZ);
        Self {
            topo,
            has_hybrid,
            cpu_name: read_cpu_name(),
            direct: DirectLink::new(),
            peak_ceiling,
            pdh: PdhPoller::new(),
            acer,
            acer_cache: None,
            ip_refresh: Every::new(IP_REFRESH_PERIOD),
            drive_refresh: Every::after(DRIVE_REFRESH_PERIOD, STAGGER_STEP * 1),
            acer_refresh: Every::after(ACER_REFRESH_PERIOD, STAGGER_STEP * 2),
            dell_refresh: Every::after(DELL_REFRESH_PERIOD, STAGGER_STEP * 3),
            superio_refresh: Every::after(SUPERIO_REFRESH_PERIOD, STAGGER_STEP * 4),
            acpi_refresh: Every::after(ACPI_REFRESH_PERIOD, STAGGER_STEP * 1),
            local_ip: local_ipv4(),
            nvml: open_nvml(),
            drive_cache: Vec::new(),
            drive_probes: info
                .disk_indices
                .iter()
                .map(|&i| DriveTempProbe::new(i))
                .collect(),
            dell,
            dell_cache: None,
            dell_fresh_at: None,
            superio: SuperIoLink::new(laptop_like),
            superio_cache: None,
            superio_fresh_at: None,
            battery: BatteryLink::new(),
            displays: displays(),
            display_refresh: Every::new(DISPLAY_REFRESH_PERIOD),
            acpi: AcpiZones::new(),
            acpi_cache: Vec::new(),
            disk_usage: (info.disk_used_gb, info.disk_total_gb, info.disk_used_pct),
            // Startup already measured it; the first refresh comes one period later.
            disk_usage_refresh: Every::after(DISK_USAGE_REFRESH_PERIOD, DISK_USAGE_REFRESH_PERIOD),
            info,
        }
    }

    /// One full sampling pass. Order matters: later steps only fill gaps left by earlier ones.
    fn tick(&mut self) -> TelemetrySnapshot {
        let gpu = self.nvml.as_ref().and_then(read_nvml);
        // PDH GPU counters are the vendor-neutral fallback for whenever NVML reports no load.
        let mut ps = self.sample_pdh(gpu.as_ref().and_then(|g| g.load).is_none());
        let cores = std::mem::take(&mut ps.cores);
        self.refresh_local_ip();
        let (avg_ghz, max_ghz) = clock_stats(&cores);
        self.raise_peak_ceiling(max_ghz);

        let direct = self.direct.poll(&self.topo, &self.cpu_name);
        let live = self.merge_live(&ps, direct.as_ref(), gpu.as_ref());
        let native = self.native_rows(&live, direct.as_ref(), gpu.as_ref());
        self.build_snapshot(ps, cores, (avg_ghz, max_ghz), native, live)
    }

    fn sample_pdh(&mut self, want_gpu: bool) -> PdhSample {
        let (topo, hybrid) = (&self.topo, self.has_hybrid);
        self.pdh
            .as_mut()
            .map(|p| p.sample(topo, hybrid, want_gpu))
            .unwrap_or_default()
    }

    fn refresh_local_ip(&mut self) {
        if self.ip_refresh.due() {
            self.local_ip = local_ipv4();
        }
    }

    fn raise_peak_ceiling(&mut self, max_ghz: f32) {
        if max_ghz > self.peak_ceiling {
            self.peak_ceiling = max_ghz + CEILING_BUMP_GHZ;
        }
    }

    /// Acer readings, polled once per `ACER_REFRESH_PERIOD` (the first call polls at once) and
    /// cloned from the cache otherwise.
    fn read_acer(&mut self) -> Option<Result<Vec<VendorReading>, String>> {
        if self.acer_refresh.due() {
            self.acer_cache = match &self.acer {
                None => None,
                Some(Ok(a)) => Some(a.read_sensors()),
                Some(Err(e)) => Some(Err(e.clone())),
            };
        }
        self.acer_cache.clone()
    }

    /// Super I/O readings, polled once per `SUPERIO_REFRESH_PERIOD` and cached in between.
    /// A poll that finds the ISA bus busy keeps the previous values (up to
    /// `SUPERIO_STALE_AFTER`) instead of blanking them until the next poll.
    fn read_superio(&mut self) -> Option<SuperIoReading> {
        if self.superio_refresh.due() {
            match self.superio.poll() {
                Some(reading) => {
                    self.superio_cache = Some(reading);
                    self.superio_fresh_at = Some(Instant::now());
                }
                None if self
                    .superio_fresh_at
                    .is_none_or(|t| t.elapsed() >= SUPERIO_STALE_AFTER) =>
                {
                    self.superio_cache = None;
                }
                None => {}
            }
        }
        self.superio_cache.clone()
    }

    /// Dell SMM readings, polled once per `DELL_REFRESH_PERIOD` and cached in between.
    fn read_dell(&mut self) -> Option<Vec<VendorReading>> {
        if self.dell_refresh.due() {
            match self.dell.poll() {
                Some(readings) => {
                    self.dell_cache = Some(readings);
                    self.dell_fresh_at = Some(Instant::now());
                }
                None if self
                    .dell_fresh_at
                    .is_none_or(|t| t.elapsed() >= DELL_STALE_AFTER) =>
                {
                    self.dell_cache = None;
                }
                None => {}
            }
        }
        self.dell_cache.clone()
    }

    /// ACPI thermal zones, re-queried once per `ACPI_REFRESH_PERIOD` (they feed the Sensors tab
    /// rows as well as the CPU temperature fallback).
    fn refresh_acpi(&mut self) {
        if self.acpi_refresh.due() {
            self.acpi_cache = self.acpi.as_ref().map(AcpiZones::read).unwrap_or_default();
        }
    }

    /// The system drive's used / total space, re-read once per `DISK_USAGE_REFRESH_PERIOD`. The
    /// Storage section's drive row is updated to match, so both views show the same numbers.
    fn refresh_disk_usage(&mut self) {
        if !self.disk_usage_refresh.due() {
            return;
        }
        let drive = system_drive();
        let Some(usage) =
            disk_space(&format!("{drive}\\")).and_then(|(size, free)| drive_usage(size, free))
        else {
            return;
        };
        self.disk_usage = usage;
        let label = system_drive_row_label(&drive);
        let storage = SectionId::Storage.display();
        if let Some(section) = self.info.sections.iter_mut().find(|s| s.name == storage) {
            // Snapshots already sent keep their copy; only this section is cloned.
            let section = Arc::make_mut(section);
            if let Some(row) = section.rows.iter_mut().find(|r| r.label == label) {
                row.val = drive_usage_text(usage.0, usage.1);
            }
        }
    }

    /// Builds the live readings. Priority per value: PawnIO / NVML > Super I/O >
    /// PDH GPU counters / Dell SMM / Acer WMI / ACPI thermal-zone fallbacks.
    fn merge_live(
        &mut self,
        ps: &PdhSample,
        direct: Option<&CpuDirectReading>,
        gpu: Option<&GpuNative>,
    ) -> LiveSensors {
        let mut live = LiveSensors::default();
        apply_gpu(&mut live, gpu);
        apply_pdh_gpu(&mut live, ps);
        apply_direct_cpu(&mut live, direct);
        let superio = self.read_superio();
        apply_superio(&mut live, superio.as_ref());
        live.cpu_power = live.cpu_power.or(ps.cpu_power_w);
        self.refresh_drive_cache();
        live.drives = self.drive_cache.clone();
        let dell = self.read_dell();
        apply_vendor_fallbacks(&mut live, dell.as_deref().unwrap_or(&[]));
        if let Some(Ok(acer)) = self.read_acer() {
            apply_vendor_fallbacks(&mut live, &acer);
        }
        self.apply_acpi_fallback(&mut live);
        live
    }

    /// Last resort for laptops / OEM boards: only when no CPU or board temperature exists yet.
    fn apply_acpi_fallback(&mut self, live: &mut LiveSensors) {
        self.refresh_acpi();
        if live.cpu_temp.is_some() || live.board_temp.is_some() {
            return;
        }
        live.cpu_temp = max_f64(self.acpi_cache.iter().map(|(_, c)| *c));
    }

    /// Sensors-tab rows for the ACPI thermal zones (live, from the last query).
    fn acpi_rows(&self) -> Vec<InfoRow> {
        self.acpi_cache
            .iter()
            .map(|(name, c)| row(name.clone(), fmt_temp(*c)))
            .collect()
    }

    fn refresh_drive_cache(&mut self) {
        if !self.drive_refresh.due() && !self.drive_cache.is_empty() {
            return;
        }
        self.drive_cache = self
            .drive_probes
            .iter_mut()
            .zip(self.info.disks.iter())
            .map(|(probe, (model, _))| DriveLive {
                name: model.clone(),
                temp_c: probe.read(),
                used_pct: None,
            })
            .collect();
    }

    /// Rows for the built-in sensors shown in the Sensors tab.
    fn native_rows(
        &self,
        live: &LiveSensors,
        direct: Option<&CpuDirectReading>,
        gpu: Option<&GpuNative>,
    ) -> Vec<InfoRow> {
        let mut rows = Vec::new();
        match direct {
            None if !self.direct.state.text.is_empty() => {
                rows.push(row("CPU Temperature", self.direct.state.text.clone()));
            }
            Some(r) => {
                rows.extend(direct_cpu_rows(r));
                // e.g. the bus lock is refused, so power is read but the temperature is not.
                if r.pkg_temp.is_none() && r.core_max.is_none() && self.direct.has_problem() {
                    rows.push(row("CPU Temperature", self.direct.state.text.clone()));
                }
            }
            None => {}
        }
        if let Some(w) = live.cpu_power {
            rows.push(row("CPU Package power", fmt_sensor(SensorKind::Power, w)));
        }
        if let Some(g) = gpu {
            rows.extend(gpu_rows(g));
        }
        rows.extend(self.superio_rows());
        rows.extend(self.dell_rows());
        rows.extend(self.acer_rows());
        rows.extend(self.drive_cache.iter().filter_map(|d| {
            d.temp_c
                .map(|t| row(format!("{} temp", d.name), fmt_temp(t)))
        }));
        rows
    }

    /// Motherboard Super I/O rows (chip, temperatures, fans) plus any chip ID we could not decode.
    fn superio_rows(&self) -> Vec<InfoRow> {
        let mut rows = Vec::new();
        // A switch the user set is worth confirming on screen; the automatic laptop skip is not
        // actionable, so it only goes into the exported report (see `export_notes`).
        if self.superio.skipped == Some(SuperIoSkip::ByUser) {
            rows.push(row("Super I/O", SuperIoSkip::ByUser.text().to_string()));
        }
        if !self.superio.chips.is_empty() {
            rows.push(row("Super I/O chip", self.superio.chips.join(", ")));
        }
        rows.extend(
            self.superio
                .notes
                .iter()
                .map(|n| row("Super I/O", n.clone())),
        );
        if let Some(r) = &self.superio_cache {
            rows.extend(
                r.temps
                    .iter()
                    .map(|t| row(t.label.clone(), fmt_temp(t.celsius))),
            );
            rows.extend(
                r.fans
                    .iter()
                    .map(|f| row(f.label.clone(), fmt_sensor(SensorKind::Fan, f.rpm))),
            );
        }
        rows
    }

    /// Dell SMM rows, or a one-line status on a Dell machine where the reader is not running.
    fn dell_rows(&self) -> Vec<InfoRow> {
        match &self.dell_cache {
            Some(d) => dell_reading_rows(d),
            None if self.dell.enabled && !self.dell.state.is_empty() => {
                vec![row("Dell SMM", self.dell.state.clone())]
            }
            None => Vec::new(),
        }
    }

    /// Acer WMI rows, or a one-line error on an Acer machine where the query failed.
    fn acer_rows(&self) -> Vec<InfoRow> {
        match &self.acer_cache {
            Some(Ok(list)) => list
                .iter()
                .map(|r| {
                    row(
                        format!("{} (Acer WMI)", r.sensor.label()),
                        fmt_sensor(r.sensor.kind(), r.value),
                    )
                })
                .collect(),
            Some(Err(e)) => vec![row("Acer WMI", friendly_wmi_err(e))],
            None => Vec::new(),
        }
    }

    fn build_snapshot(
        &mut self,
        ps: PdhSample,
        cores: Vec<CoreReading>,
        (avg_ghz, max_ghz): (f32, f32),
        native: Vec<InfoRow>,
        live: LiveSensors,
    ) -> TelemetrySnapshot {
        let (ram_used_gb, ram_total_gb, ram_load_pct) = get_live_ram();
        let (sensors, hero_sensors) = build_sensor_section(&live, &self.acpi_rows(), &native);
        self.refresh_disk_usage();
        let (disk_used_gb, disk_total_gb, disk_used_pct) = self.disk_usage;
        let acer_ok = match &self.acer_cache {
            Some(Ok(list)) => Some(list.as_slice()),
            _ => None,
        };
        let fans = fan_readings(
            self.superio_cache.as_ref(),
            self.dell_cache.as_deref(),
            acer_ok,
        );
        if self.display_refresh.due() {
            self.displays = displays();
        }
        let battery = self.battery.read();
        TelemetrySnapshot {
            sections: self.sections_with(sensors),
            hero_sensors,
            cores,
            avg_ghz,
            max_ghz,
            peak_ceiling: self.peak_ceiling,
            has_hybrid: self.has_hybrid,
            ram_used_gb,
            ram_total_gb,
            ram_load_pct,
            disk_read_mbs: ps.read_mbs,
            disk_write_mbs: ps.write_mbs,
            disk_used_gb,
            disk_total_gb,
            disk_used_pct,
            hostname: self.info.hostname.clone(),
            subtitle: self.info.subtitle.clone(),
            cpu_load: ps.cpu_load,
            processes: ps.processes,
            net_rx_bps: ps.net_rx_bps,
            net_tx_bps: ps.net_tx_bps,
            local_ip: self.local_ip.clone(),
            cpu_sensor: self.direct.state.clone(),
            live,
            disks: self.info.disks.clone(),
            os: self.info.os.clone(),
            spec: self.info.spec.clone(),
            uptime_secs: uptime_secs(),
            battery,
            displays: self.displays.clone(),
            fans,
            export_notes: self.export_notes(),
        }
    }

    /// Report-only lines: facts worth having in a bug report that are not worth screen space.
    fn export_notes(&self) -> Vec<InfoRow> {
        match self.superio.skipped {
            Some(SuperIoSkip::Laptop) => {
                vec![row("Super I/O", SuperIoSkip::Laptop.text().to_string())]
            }
            _ => Vec::new(),
        }
    }

    /// Static sections plus the live sensor section, inserted just before the firmware section.
    fn sections_with(&self, sensors: InfoSection) -> Vec<Arc<InfoSection>> {
        // Static sections are shared (cheap Arc clones), only the live section is new each tick.
        let mut sections = self.info.sections.clone();
        let at = sections
            .iter()
            .position(|s| s.name == SectionId::Firmware.display())
            .unwrap_or(sections.len());
        sections.insert(at, Arc::new(sensors));
        sections
    }
}

// ---------- stateless merge helpers ----------

fn apply_gpu(live: &mut LiveSensors, gpu: Option<&GpuNative>) {
    let Some(g) = gpu else { return };
    live.gpu_load = g.load.map(|l| l.clamp(0.0, 100.0));
    live.gpu_temp = g.temp;
    live.gpu_clock = g.clock;
    live.gpu_power = g.power;
    live.gpu_vram_mb = g.vram_mb.map(|(used, _)| used);
    live.gpu_vram_total_mb = g.vram_mb.map(|(_, total)| total);
}

/// Vendor-neutral GPU load / VRAM from the PDH counters; NVML wins.
fn apply_pdh_gpu(live: &mut LiveSensors, ps: &PdhSample) {
    live.gpu_load = live.gpu_load.or(ps.gpu_load);
    live.gpu_vram_mb = live.gpu_vram_mb.or(ps.gpu_vram_mb);
}

/// Super I/O fills gaps only: board temperature from the system input, CPU temperature from
/// PECI (preferred) or the socket sensor, and the CPU fan from the tachometer that the chip
/// family wires to the CPU_FAN header.
fn apply_superio(live: &mut LiveSensors, reading: Option<&SuperIoReading>) {
    let Some(r) = reading else { return };
    let temp_for = |role: SioTempRole| {
        r.temps
            .iter()
            .find(|t| t.role == Some(role))
            .map(|t| t.celsius)
    };
    live.board_temp = live.board_temp.or(temp_for(SioTempRole::System));
    live.cpu_temp = live
        .cpu_temp
        .or(temp_for(SioTempRole::CpuPackage))
        .or(temp_for(SioTempRole::CpuSocket));
    let cpu_fan = r.fans.iter().find(|f| f.is_cpu).map(|f| f.rpm);
    live.cpu_fan = live.cpu_fan.or(cpu_fan);
}

/// Dell SMM fills only the gaps left by PawnIO / NVML / Super I/O.
/// An OEM source (Dell SMM, Acer WMI) fills only the gaps left by the sources before it.
fn apply_vendor_fallbacks(live: &mut LiveSensors, readings: &[VendorReading]) {
    let get = |sensor| vendor_value(readings, sensor);
    live.cpu_temp = live.cpu_temp.or_else(|| get(VendorSensor::CpuTemp));
    live.gpu_temp = live.gpu_temp.or_else(|| get(VendorSensor::GpuTemp));
    live.cpu_fan = live.cpu_fan.or_else(|| get(VendorSensor::CpuFan));
    live.gpu_fan = live.gpu_fan.or_else(|| get(VendorSensor::GpuFan));
    live.board_temp = live.board_temp.or_else(|| get(VendorSensor::SystemTemp));
}

fn dell_reading_rows(readings: &[VendorReading]) -> Vec<InfoRow> {
    readings
        .iter()
        .map(|r| {
            row(
                format!("Dell SMM {}", r.sensor.label()),
                fmt_sensor(r.sensor.kind(), r.value),
            )
        })
        .collect()
}

fn apply_direct_cpu(live: &mut LiveSensors, direct: Option<&CpuDirectReading>) {
    let Some(r) = direct else { return };
    live.cpu_temp = r.pkg_temp.or(r.core_max).or(live.cpu_temp);
    live.cpu_power = r.power_w.or(live.cpu_power);
    live.cpu_volt = r.vid.or(live.cpu_volt);
}

fn direct_cpu_rows(r: &CpuDirectReading) -> Vec<InfoRow> {
    let mut rows = Vec::new();
    // The only temperature AMD and Zhaoxin CPUs report.
    if let Some(t) = r.pkg_temp {
        rows.push(row("CPU Package temp", fmt_temp(t)));
    }
    if let Some(t) = r.core_max {
        rows.push(row("CPU Core max temp", fmt_temp(t)));
    }
    if let Some(t) = r.core_avg {
        rows.push(row("CPU Core average temp", fmt_temp(t)));
    }
    if let Some(v) = r.vid {
        rows.push(row("CPU Core VID", format!("{v:.3} V")));
    }
    rows
}

fn gpu_rows(g: &GpuNative) -> Vec<InfoRow> {
    let sensor = |label: &str, kind, v: Option<f64>| v.map(|v| row(label, fmt_sensor(kind, v)));
    [
        sensor("GPU Core temp", SensorKind::Temp, g.temp),
        sensor("GPU Package power", SensorKind::Power, g.power),
        sensor("GPU Core clock", SensorKind::Clock, g.clock),
        sensor("GPU Load", SensorKind::Load, g.load),
        g.vram_mb
            .map(|(used, total)| row("GPU VRAM", format!("{used:.0} / {total:.0} MB"))),
    ]
    .into_iter()
    .flatten()
    .collect()
}
