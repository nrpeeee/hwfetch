//! Background telemetry collector.

use super::*;
use gpu::{GpuAdapter, GpuSelection};
use net::NetMeter;
use polled::{Every, PolledSource};
use sources::{
    CPU_POLICY, CpuSource, DELL_POLICY, DellSource, SUPERIO_POLICY, SuperIoSkip, SuperIoSource,
    cpu_problem, cpu_sensor_state, dell_problem, is_dell, superio_notes,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use wmi_worker::{WmiFeed, WmiLive};

/// Time between samples while the window is visible.
pub(crate) const LOOP_INTERVAL: Duration = Duration::from_millis(500);
/// Time between samples while it is minimized: enough for the history and the session totals,
/// without waking parked cores and the GPU twice a second for nobody.
pub(crate) const BACKGROUND_INTERVAL: Duration = Duration::from_secs(3);
/// Offset unit for deferring non-critical probes after startup (first tick stays light).
const STAGGER_STEP: Duration = Duration::from_millis(250);
/// Re-read the local IP this often.
const IP_REFRESH_PERIOD: Duration = Duration::from_secs(10);
/// Re-read drive temperatures this often.
const DRIVE_REFRESH_PERIOD: Duration = Duration::from_millis(2500);
/// Display modes change only when the user changes them.
const DISPLAY_REFRESH_PERIOD: Duration = Duration::from_secs(10);
/// Re-read the system drive's free space this often.
const DISK_USAGE_REFRESH_PERIOD: Duration = Duration::from_secs(30);

// ---- CPU clock ceiling used to scale the per-core bars ----
const MIN_PEAK_CEILING_GHZ: f32 = 5.0;
const RATED_CLOCK_HEADROOM: f32 = 1.25;
const CEILING_BUMP_GHZ: f32 = 0.3;

/// How long closing the app waits for the collector to finish its tick and release the hardware.
/// Bounded, so a hung driver call cannot keep the process alive.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// The sampling pace, shared by the window, the sampling thread and the WMI thread.
#[derive(Clone, Default)]
pub(crate) struct Pace(Arc<AtomicBool>);

impl Pace {
    pub(crate) fn interval(&self) -> Duration {
        if self.0.load(Ordering::Relaxed) {
            BACKGROUND_INTERVAL
        } else {
            LOOP_INTERVAL
        }
    }
}

enum Command {
    /// Sample now instead of at the end of the current wait.
    Wake,
    Stop,
}

/// Stops the collector thread when dropped and waits until its readers are closed. Without this
/// the process would end mid-poll and the Super I/O chip could stay in configuration mode or on
/// another register bank (see `SuperIo`'s `Drop`).
pub struct CollectorHandle {
    commands: mpsc::Sender<Command>,
    pace: Pace,
    /// Disconnects once the thread has dropped its `Collector`.
    done: mpsc::Receiver<()>,
}

impl CollectorHandle {
    /// Slows sampling down while the window is minimized; leaving the background samples at once.
    pub(crate) fn set_background(&self, background: bool) {
        self.pace.0.store(background, Ordering::Relaxed);
        if !background {
            let _ = self.commands.send(Command::Wake);
        }
    }
}

impl Drop for CollectorHandle {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        let _ = self.done.recv_timeout(SHUTDOWN_TIMEOUT);
    }
}

/// Spawns the collector thread. Every snapshot is handed to `deliver`; the thread stops when
/// `deliver` returns `false` (the window is gone) or the returned handle is dropped.
pub fn spawn_collector(
    mut deliver: impl FnMut(TelemetrySnapshot) -> bool + Send + 'static,
) -> CollectorHandle {
    let (commands, inbox) = mpsc::channel::<Command>();
    let (done_tx, done) = mpsc::channel::<()>();
    let pace = Pace::default();
    let thread_pace = pace.clone();
    thread::spawn(move || {
        // Declared before the collector, so it is dropped after it, also when a tick panics.
        let _done = done_tx;
        // Built inside the thread: several members (PDH handles, NVML) are not Send.
        let mut collector = Collector::new(thread_pace.clone());
        let mut wait = Duration::ZERO;
        // Ends on `Stop` and when the handle is gone.
        while let Ok(Command::Wake) | Err(mpsc::RecvTimeoutError::Timeout) =
            inbox.recv_timeout(wait)
        {
            let started = Instant::now();
            if !deliver(collector.tick(started)) {
                break; // UI closed
            }
            // Wait only for what is left of the period, so slow ticks don't add to it.
            wait = thread_pace.interval().saturating_sub(started.elapsed());
        }
    });
    CollectorHandle {
        commands,
        pace,
        done,
    }
}

/// Everything the collector needs between ticks.
struct Collector {
    topo: Rc<Vec<CoreTopo>>,
    has_hybrid: bool,
    /// A placeholder until the WMI thread delivers the inventory.
    info: StaticInfo,
    wmi: WmiFeed,
    cpu: PolledSource<CpuSource>,
    peak_ceiling: f32,
    pdh: Option<PdhPoller>,
    ip_refresh: Every,
    local_ip: String,
    gpu: GpuSelection,
    net: NetMeter,
    drive_refresh: Every,
    drive_cache: Vec<DriveLive>,
    /// One open device handle per physical disk (same order as `info.disk_indices`).
    drive_probes: Vec<DriveTempProbe>,
    /// Only on Dell / Alienware machines.
    dell: Option<PolledSource<DellSource>>,
    /// `None` until both the inventory and the Acer detection say whether probing is safe.
    superio: Option<Result<PolledSource<SuperIoSource>, SuperIoSkip>>,
    /// Portable chassis or Dell machine, from the inventory.
    laptop_like: Option<bool>,
    /// The Acer gaming interface exists.
    has_acer: Option<bool>,
    /// System drive usage: (used GiB, total GiB, used %), refreshed while the app runs.
    disk_usage: (f64, f64, u8),
    disk_usage_refresh: Every,
    displays: Vec<DisplayInfo>,
    display_refresh: Every,
}

/// Battery state for the snapshot: Windows' power status plus the WMI thread's extras.
fn battery_info(wmi: &WmiLive) -> Option<BatteryInfo> {
    let status = power_status()?;
    Some(BatteryInfo {
        percent: status.percent,
        on_ac: status.on_ac,
        charging: status.charging,
        // Windows' estimate only means something while running on the battery.
        secs_left: status.secs_left.filter(|_| status.on_ac == Some(false)),
        rate_w: wmi.battery_rate_w,
        health_pct: wmi.battery_health_pct,
    })
}

/// Spinning fans for the dashboard's Fans card, from the same caches (and in the same order) as
/// the Sensors tab rows: Super I/O, then Dell SMM, then Acer WMI. The first source to name a fan
/// wins; vendor labels carry no "Dell SMM" / "(Acer WMI)" decoration here.
fn fan_readings(
    superio: Option<&SuperIoReading>,
    dell: &[VendorReading],
    acer: &[VendorReading],
) -> Vec<FanReading> {
    let board = superio
        .into_iter()
        .flat_map(|r| r.fans.iter().map(|f| (f.label.clone(), f.rpm)));
    let vendor = dell
        .iter()
        .chain(acer)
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

/// Average / peak clock across all cores.
fn clock_stats(cores: &[CoreReading]) -> (f32, f32) {
    if cores.is_empty() {
        return (0.0, 0.0);
    }
    let sum: f32 = cores.iter().map(|c| c.ghz).sum();
    let peak = cores.iter().map(|c| c.ghz).fold(0.0_f32, f32::max);
    (sum / cores.len() as f32, peak)
}

impl Collector {
    fn new(pace: Pace) -> Self {
        // First, so the inventory is collected while the rest starts up.
        let wmi = WmiFeed::spawn(pace);
        let topo = Rc::new(get_core_topology());
        let has_hybrid = topo.iter().any(|c| c.is_p_core) && topo.iter().any(|c| !c.is_p_core);
        let now = Instant::now();
        let cpu = CpuSource::new(topo.clone(), static_info::registry_cpu_name());
        Self {
            topo,
            has_hybrid,
            info: StaticInfo::placeholder(),
            wmi,
            cpu: PolledSource::new(cpu, CPU_POLICY, now),
            peak_ceiling: MIN_PEAK_CEILING_GHZ,
            pdh: PdhPoller::new(),
            ip_refresh: Every::new(IP_REFRESH_PERIOD, now),
            local_ip: String::new(),
            gpu: GpuSelection::new(),
            net: NetMeter::default(),
            drive_refresh: Every::new(DRIVE_REFRESH_PERIOD, now),
            drive_cache: Vec::new(),
            drive_probes: Vec::new(),
            dell: None,
            superio: None,
            laptop_like: None,
            has_acer: None,
            disk_usage: (0.0, 1.0, 0),
            disk_usage_refresh: Every::new(DISK_USAGE_REFRESH_PERIOD, now),
            displays: Vec::new(),
            display_refresh: Every::new(DISPLAY_REFRESH_PERIOD, now),
        }
    }

    /// One full sampling pass. Order matters: later steps only fill gaps left by earlier ones.
    fn tick(&mut self, now: Instant) -> TelemetrySnapshot {
        self.take_wmi_news(now);
        self.gpu.refresh();
        let gpu = self.gpu.read_nvml();
        // PDH GPU counters are the vendor-neutral fallback for whenever NVML reports no load.
        let mut ps = self.sample_pdh(gpu.as_ref().and_then(|g| g.load).is_none());
        let cores = std::mem::take(&mut ps.cores);
        if let Some(counters) = net::read_counters() {
            self.net.update(Instant::now(), &counters);
        }
        let (avg_ghz, max_ghz) = clock_stats(&cores);
        self.raise_peak_ceiling(max_ghz);

        self.cpu.poll(now);
        if let Some(Ok(superio)) = &mut self.superio {
            superio.poll(now);
        }
        if let Some(dell) = &mut self.dell {
            dell.poll(now);
        }
        self.refresh_slow_facts(now);

        let live = self.merge_live(&ps, gpu.as_ref());
        let native = self.native_rows(&live, gpu.as_ref(), now);
        self.build_snapshot(ps, cores, (avg_ghz, max_ghz), native, live)
    }

    /// Takes in the inventory and the vendor detection when they arrive, and starts the readers
    /// that depend on them.
    fn take_wmi_news(&mut self, now: Instant) {
        let news = self.wmi.drain(now);
        if let Some(info) = news.inventory {
            let dell = is_dell(&info.vendor_hint);
            self.dell =
                dell.then(|| PolledSource::new(DellSource, DELL_POLICY, now + STAGGER_STEP * 3));
            self.laptop_like = Some(info.is_portable || dell);
            self.peak_ceiling = self.peak_ceiling.max(info.rated_ghz * RATED_CLOCK_HEADROOM);
            self.drive_probes = info
                .disk_indices
                .iter()
                .map(|&i| DriveTempProbe::new(i))
                .collect();
            self.drive_refresh = Every::new(DRIVE_REFRESH_PERIOD, now);
            self.info = *info;
        }
        if news.acer_detected.is_some() {
            self.has_acer = news.acer_detected;
        }
        if self.superio.is_none()
            && let (Some(laptop_like), Some(has_acer)) = (self.laptop_like, self.has_acer)
        {
            self.superio = Some(match SuperIoSkip::decide(laptop_like || has_acer) {
                Some(skip) => Err(skip),
                None => Ok(PolledSource::new(
                    SuperIoSource::default(),
                    SUPERIO_POLICY,
                    now + STAGGER_STEP * 4,
                )),
            });
        }
    }

    /// Values that change rarely, each on its own schedule.
    fn refresh_slow_facts(&mut self, now: Instant) {
        if self.ip_refresh.due(now) {
            self.local_ip = local_ipv4();
        }
        if self.drive_refresh.due(now) {
            self.refresh_drive_cache();
        }
        if self.disk_usage_refresh.due(now) {
            self.refresh_disk_usage();
        }
        if self.display_refresh.due(now) {
            self.displays = displays();
        }
    }

    fn sample_pdh(&mut self, want_gpu: bool) -> PdhSample {
        let (topo, hybrid) = (&self.topo, self.has_hybrid);
        let luid = self.gpu.adapter().map(|a| a.luid.as_str());
        self.pdh
            .as_mut()
            .map(|p| p.sample(topo, hybrid, want_gpu, luid))
            .unwrap_or_default()
    }

    fn raise_peak_ceiling(&mut self, max_ghz: f32) {
        if max_ghz > self.peak_ceiling {
            self.peak_ceiling = max_ghz + CEILING_BUMP_GHZ;
        }
    }

    fn superio_reading(&self) -> Option<&SuperIoReading> {
        self.superio.as_ref()?.as_ref().ok()?.value()
    }

    fn dell_readings(&self) -> &[VendorReading] {
        self.dell
            .as_ref()
            .and_then(|d| d.value())
            .map_or(&[], Vec::as_slice)
    }

    fn acer_readings(&self) -> &[VendorReading] {
        match &self.wmi.live().acer {
            Some(Ok(readings)) => readings,
            _ => &[],
        }
    }

    /// The system drive's used / total space. The
    /// Storage section's drive row is updated to match, so both views show the same numbers.
    fn refresh_disk_usage(&mut self) {
        let drive = system_drive();
        let Some(usage) =
            disk_space(&format!("{drive}\\")).and_then(|(size, free)| drive_usage(size, free))
        else {
            return;
        };
        self.disk_usage = usage;
        for section in &mut self.info.sections {
            if let Some(i) = section
                .rows
                .iter()
                .position(|r| r.tag == RowTag::SystemDrive)
            {
                // Snapshots already sent keep their copy; only this section is cloned.
                Arc::make_mut(section).rows[i].val = drive_usage_text(usage.0, usage.1);
            }
        }
    }

    /// Builds the live readings. Priority per value: PawnIO / NVML > Super I/O >
    /// PDH GPU counters / Dell SMM / Acer WMI / ACPI thermal-zone fallbacks.
    fn merge_live(&self, ps: &PdhSample, gpu: Option<&GpuNative>) -> LiveSensors {
        let mut live = LiveSensors::default();
        apply_gpu(&mut live, gpu);
        apply_pdh_gpu(&mut live, ps, self.gpu.adapter());
        apply_direct_cpu(&mut live, self.cpu.value());
        apply_superio(&mut live, self.superio_reading());
        live.cpu_power = live.cpu_power.or(ps.cpu_power_w);
        live.drives = self.drive_cache.clone();
        apply_vendor_fallbacks(&mut live, self.dell_readings());
        apply_vendor_fallbacks(&mut live, self.acer_readings());
        apply_acpi_fallback(&mut live, &self.wmi.live().acpi);
        live
    }

    /// Sensors-tab rows for the ACPI thermal zones (live, from the last query).
    fn acpi_rows(&self) -> Vec<InfoRow> {
        self.wmi
            .live()
            .acpi
            .iter()
            .map(|(name, c)| InfoRow::sensor(SensorCategory::Other, name.clone(), fmt_temp(*c)))
            .collect()
    }

    fn refresh_drive_cache(&mut self) {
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
        gpu: Option<&GpuNative>,
        now: Instant,
    ) -> Vec<InfoRow> {
        let mut rows = self.cpu.value().map(direct_cpu_rows).unwrap_or_default();
        if let Some(problem) = cpu_problem(&self.cpu) {
            rows.push(InfoRow::sensor(
                SensorCategory::Cpu,
                "CPU Temperature",
                problem,
            ));
        }
        if let Some(w) = live.cpu_power {
            rows.push(InfoRow::sensor(
                SensorCategory::Cpu,
                "CPU Package power",
                fmt_sensor(SensorKind::Power, w),
            ));
        }
        if let Some(g) = gpu {
            rows.extend(gpu_rows(g));
        }
        rows.extend(self.superio_rows());
        rows.extend(self.dell_rows());
        rows.extend(self.acer_rows());
        rows.extend(self.drive_cache.iter().filter_map(|d| {
            d.temp_c.map(|t| {
                InfoRow::sensor(
                    SensorCategory::Other,
                    format!("{} temp", d.name),
                    fmt_temp(t),
                )
            })
        }));
        if self.wmi.is_stalled(now) {
            rows.push(InfoRow::sensor(
                SensorCategory::Other,
                "Windows (WMI) sensors",
                "not responding",
            ));
        }
        rows
    }

    /// Motherboard Super I/O rows (chip, temperatures, fans) plus any chip ID we could not decode.
    fn superio_rows(&self) -> Vec<InfoRow> {
        let superio = match &self.superio {
            Some(Ok(superio)) => superio,
            // A switch the user set is worth confirming on screen; the automatic laptop skip is
            // not actionable, so it only goes into the exported report (see `export_notes`).
            Some(Err(skip @ SuperIoSkip::ByUser)) => {
                return vec![InfoRow::sensor(
                    SensorCategory::Other,
                    "Super I/O",
                    skip.text(),
                )];
            }
            Some(Err(SuperIoSkip::Laptop)) | None => return Vec::new(),
        };
        let mut rows = Vec::new();
        let chips = &superio.source().chips;
        if !chips.is_empty() {
            rows.push(InfoRow::sensor(
                SensorCategory::Other,
                "Super I/O chip",
                chips.join(", "),
            ));
        }
        rows.extend(
            superio_notes(superio)
                .into_iter()
                .map(|n| InfoRow::sensor(SensorCategory::Other, "Super I/O", n)),
        );
        if let Some(r) = superio.value() {
            rows.extend(r.temps.iter().map(|t| {
                InfoRow::sensor(temp_category(t.role), t.label.clone(), fmt_temp(t.celsius))
            }));
            rows.extend(r.fans.iter().map(|f| {
                InfoRow::sensor(
                    SensorCategory::Fans,
                    f.label.clone(),
                    fmt_sensor(SensorKind::Fan, f.rpm),
                )
            }));
        }
        rows
    }

    /// Dell SMM rows, or a one-line status on a Dell machine where the reader is not running.
    fn dell_rows(&self) -> Vec<InfoRow> {
        let Some(dell) = &self.dell else {
            return Vec::new();
        };
        match dell.value() {
            Some(readings) => dell_reading_rows(readings),
            None => dell_problem(dell)
                .map(|p| InfoRow::sensor(SensorCategory::Other, "Dell SMM", p))
                .into_iter()
                .collect(),
        }
    }

    /// Acer WMI rows, or a one-line error on an Acer machine where the query failed.
    fn acer_rows(&self) -> Vec<InfoRow> {
        match &self.wmi.live().acer {
            Some(Ok(list)) => list
                .iter()
                .map(|r| {
                    InfoRow::sensor(
                        r.sensor.category(),
                        format!("{} (Acer WMI)", r.sensor.label()),
                        fmt_sensor(r.sensor.kind(), r.value),
                    )
                })
                .collect(),
            Some(Err(e)) => vec![InfoRow::sensor(
                SensorCategory::Other,
                "Acer WMI",
                e.clone(),
            )],
            None => Vec::new(),
        }
    }

    fn build_snapshot(
        &self,
        ps: PdhSample,
        cores: Vec<CoreReading>,
        (avg_ghz, max_ghz): (f32, f32),
        native: Vec<InfoRow>,
        live: LiveSensors,
    ) -> TelemetrySnapshot {
        let (ram_used_gb, ram_total_gb, ram_load_pct) = get_live_ram();
        let (sensors, hero_sensors) = build_sensor_section(&live, &self.acpi_rows(), &native);
        let (disk_used_gb, disk_total_gb, disk_used_pct) = self.disk_usage;
        let fans = fan_readings(
            self.superio_reading(),
            self.dell_readings(),
            self.acer_readings(),
        );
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
            net: self.net.usage(),
            local_ip: self.local_ip.clone(),
            cpu_sensor: cpu_sensor_state(&self.cpu),
            live,
            disks: self.info.disks.clone(),
            os: self.info.os.clone(),
            spec: self.info.spec.clone(),
            gpu_name: self
                .gpu
                .adapter()
                .map(|a| a.name.clone())
                .or_else(|| self.info.spec.gpu_name.clone()),
            uptime_secs: uptime_secs(),
            battery: battery_info(self.wmi.live()),
            displays: self.displays.clone(),
            fans,
            export_notes: self.export_notes(),
        }
    }

    /// Report-only lines: facts worth having in a bug report that are not worth screen space.
    fn export_notes(&self) -> Vec<InfoRow> {
        match self.superio {
            Some(Err(skip @ SuperIoSkip::Laptop)) => {
                vec![InfoRow::new("Super I/O", skip.text())]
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
            .position(|s| s.id == SectionId::Firmware)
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
fn apply_pdh_gpu(live: &mut LiveSensors, ps: &PdhSample, adapter: Option<&GpuAdapter>) {
    live.gpu_load = live.gpu_load.or(ps.gpu_load);
    live.gpu_vram_mb = live.gpu_vram_mb.or(ps.gpu_vram_mb);
    if live.gpu_vram_mb.is_some() && live.gpu_vram_total_mb.is_none() {
        live.gpu_vram_total_mb = adapter.map(|a| a.vram_mb).filter(|mb| *mb > 0.0);
    }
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

/// An OEM source (Dell SMM, Acer WMI) fills only the gaps left by the sources before it.
fn apply_vendor_fallbacks(live: &mut LiveSensors, readings: &[VendorReading]) {
    let get = |sensor| vendor_value(readings, sensor);
    live.cpu_temp = live.cpu_temp.or_else(|| get(VendorSensor::CpuTemp));
    live.gpu_temp = live.gpu_temp.or_else(|| get(VendorSensor::GpuTemp));
    live.cpu_fan = live.cpu_fan.or_else(|| get(VendorSensor::CpuFan));
    live.gpu_fan = live.gpu_fan.or_else(|| get(VendorSensor::GpuFan));
    live.board_temp = live.board_temp.or_else(|| get(VendorSensor::SystemTemp));
}

/// Last resort for laptops / OEM boards: only when no CPU or board temperature exists yet.
fn apply_acpi_fallback(live: &mut LiveSensors, zones: &[(String, f64)]) {
    if live.cpu_temp.is_none() && live.board_temp.is_none() {
        live.cpu_temp = max_f64(zones.iter().map(|(_, c)| *c));
    }
}

fn temp_category(role: Option<SioTempRole>) -> SensorCategory {
    match role {
        Some(SioTempRole::CpuPackage | SioTempRole::CpuSocket) => SensorCategory::Cpu,
        Some(SioTempRole::System | SioTempRole::Aux(_)) | None => SensorCategory::Other,
    }
}

fn dell_reading_rows(readings: &[VendorReading]) -> Vec<InfoRow> {
    readings
        .iter()
        .map(|r| {
            InfoRow::sensor(
                r.sensor.category(),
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
        rows.push(InfoRow::sensor(
            SensorCategory::Cpu,
            "CPU Package temp",
            fmt_temp(t),
        ));
    }
    if let Some(t) = r.core_max {
        rows.push(InfoRow::sensor(
            SensorCategory::Cpu,
            "CPU Core max temp",
            fmt_temp(t),
        ));
    }
    if let Some(t) = r.core_avg {
        rows.push(InfoRow::sensor(
            SensorCategory::Cpu,
            "CPU Core average temp",
            fmt_temp(t),
        ));
    }
    if let Some(v) = r.vid {
        rows.push(InfoRow::sensor(
            SensorCategory::Cpu,
            "CPU Core VID",
            format!("{v:.3} V"),
        ));
    }
    rows
}

fn gpu_rows(g: &GpuNative) -> Vec<InfoRow> {
    let sensor = |label: &str, kind, v: Option<f64>| {
        v.map(|v| InfoRow::sensor(SensorCategory::Gpu, label, fmt_sensor(kind, v)))
    };
    [
        sensor("GPU Core temp", SensorKind::Temp, g.temp),
        sensor("GPU Package power", SensorKind::Power, g.power),
        sensor("GPU Core clock", SensorKind::Clock, g.clock),
        sensor("GPU Load", SensorKind::Load, g.load),
        g.vram_mb.map(|(used, total)| {
            InfoRow::sensor(
                SensorCategory::Gpu,
                "GPU VRAM",
                format!("{used:.0} / {total:.0} MB"),
            )
        }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sio_temp(role: SioTempRole, celsius: f64) -> SioTemp {
        SioTemp {
            label: format!("{role:?}"),
            role: Some(role),
            celsius,
        }
    }

    fn sio_fan(label: &str, is_cpu: bool, rpm: f64) -> SioFan {
        SioFan {
            label: label.into(),
            is_cpu,
            rpm,
        }
    }

    fn vendor(sensor: VendorSensor, value: f64) -> VendorReading {
        VendorReading { sensor, value }
    }

    #[test]
    fn direct_cpu_readings_win_and_missing_ones_are_filled() {
        let mut live = LiveSensors::default();
        let direct = CpuDirectReading {
            core_max: Some(71.0),
            ..Default::default()
        };
        apply_direct_cpu(&mut live, Some(&direct));
        let superio = SuperIoReading {
            temps: vec![
                sio_temp(SioTempRole::System, 38.0),
                sio_temp(SioTempRole::CpuPackage, 65.0),
            ],
            fans: vec![
                sio_fan("Fan 1", false, 700.0),
                sio_fan("Fan 2", true, 900.0),
            ],
        };
        apply_superio(&mut live, Some(&superio));
        assert_eq!(live.cpu_temp, Some(71.0));
        assert_eq!(live.board_temp, Some(38.0));
        assert_eq!(live.cpu_fan, Some(900.0));
    }

    #[test]
    fn superio_prefers_the_package_over_the_socket_sensor() {
        let mut live = LiveSensors::default();
        let mut superio = SuperIoReading {
            temps: vec![
                sio_temp(SioTempRole::CpuSocket, 50.0),
                sio_temp(SioTempRole::CpuPackage, 65.0),
            ],
            fans: Vec::new(),
        };
        apply_superio(&mut live, Some(&superio));
        assert_eq!(live.cpu_temp, Some(65.0));
        superio.temps.pop();
        live = LiveSensors::default();
        apply_superio(&mut live, Some(&superio));
        assert_eq!(live.cpu_temp, Some(50.0));
    }

    #[test]
    fn vendor_and_acpi_readings_only_fill_gaps() {
        let mut live = LiveSensors {
            cpu_temp: Some(60.0),
            ..Default::default()
        };
        let readings = [
            vendor(VendorSensor::CpuTemp, 99.0),
            vendor(VendorSensor::GpuFan, 2_000.0),
        ];
        apply_vendor_fallbacks(&mut live, &readings);
        assert_eq!((live.cpu_temp, live.gpu_fan), (Some(60.0), Some(2_000.0)));

        let zones = [("TZ00".to_string(), 45.0), ("TZ01".to_string(), 52.0)];
        apply_acpi_fallback(&mut live, &zones);
        assert_eq!(live.cpu_temp, Some(60.0));
        live = LiveSensors {
            board_temp: Some(30.0),
            ..Default::default()
        };
        apply_acpi_fallback(&mut live, &zones);
        assert_eq!(live.cpu_temp, None);
        live.board_temp = None;
        apply_acpi_fallback(&mut live, &zones);
        assert_eq!(live.cpu_temp, Some(52.0));
    }

    #[test]
    fn windows_counters_fill_what_nvml_does_not_report() {
        let nvml = GpuNative {
            temp: Some(50.0),
            vram_mb: Some((1_000.0, 8_000.0)),
            ..Default::default()
        };
        let counters = PdhSample {
            gpu_load: Some(33.0),
            gpu_vram_mb: Some(900.0),
            ..Default::default()
        };
        let mut live = LiveSensors::default();
        apply_gpu(&mut live, Some(&nvml));
        apply_pdh_gpu(&mut live, &counters, None);
        assert_eq!((live.gpu_load, live.gpu_power), (Some(33.0), None));
        assert_eq!(live.gpu_vram_mb, Some(1_000.0));
        assert_eq!(live.gpu_vram_total_mb, Some(8_000.0));
        let labels: Vec<_> = gpu_rows(&nvml).into_iter().map(|r| r.label).collect();
        assert_eq!(labels, ["GPU Core temp", "GPU VRAM"]);
    }

    #[test]
    fn fans_are_listed_once_and_only_while_spinning() {
        let board = SuperIoReading {
            temps: Vec::new(),
            fans: vec![
                sio_fan("CPU fan", true, 900.0),
                sio_fan("Fan 3", false, 0.0),
            ],
        };
        let dell = [
            vendor(VendorSensor::CpuFan, 1_500.0),
            vendor(VendorSensor::CpuTemp, 60.0),
        ];
        let acer = [vendor(VendorSensor::GpuFan, 2_100.0)];
        let fans: Vec<_> = fan_readings(Some(&board), &dell, &acer)
            .into_iter()
            .map(|f| (f.label, f.rpm))
            .collect();
        assert_eq!(
            fans,
            [
                ("CPU fan".to_string(), 900.0),
                ("GPU fan".to_string(), 2_100.0)
            ]
        );
    }

    #[test]
    fn clock_stats_average_and_peak() {
        let core = |ghz| CoreReading {
            label: String::new(),
            is_p_core: true,
            ghz,
        };
        assert_eq!(clock_stats(&[core(1.0), core(3.0)]), (2.0, 3.0));
        assert_eq!(clock_stats(&[]), (0.0, 0.0));
    }
}
