use crate::native::CoreTopo;
use crate::pawnio::{
    AffinityGuard, BusLockError, NamedMutexGuard, PawnErr, PawnModule, open_pawn_module, pinned,
};
use hwfetch_core::decode::{
    amd_tctl_offset, k8_celsius, k10_celsius, max_f64, plausible_die, zen_celsius, zhaoxin_celsius,
};
use hwfetch_core::thresholds::MAX_PLAUSIBLE_TEMP_C;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum CpuVendor {
    Intel,
    Amd,
    Zhaoxin,
}

/// Which PawnIO module (and read strategy) fits this CPU.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum CpuKind {
    IntelMsr,
    AmdZen,  // family 0x17..=0x1A, SMN thermal register
    AmdK10,  // family 0x10..=0x16, PCI misc control 0xA4
    AmdK8,   // family 0x0F, THERMTRIP status via PCI 0xE4
    Zhaoxin, // MSR 0x1423
}

impl CpuKind {
    pub(crate) fn module_file(self) -> &'static str {
        match self {
            CpuKind::IntelMsr => "IntelMSR.bin",
            CpuKind::AmdZen => "AMDFamily17.bin",
            CpuKind::AmdK10 => "AMDFamily10.bin",
            CpuKind::AmdK8 => "AMDFamily0F.bin",
            CpuKind::Zhaoxin => "ZhaoxinMSR.bin",
        }
    }
    pub(crate) fn detect() -> Option<Self> {
        let (vendor, family) = cpu_vendor_and_family()?;
        match (vendor, family) {
            (CpuVendor::Intel, _) => Some(CpuKind::IntelMsr),
            (CpuVendor::Amd, 0x17..=0x1A) => Some(CpuKind::AmdZen),
            (CpuVendor::Amd, 0x10..=0x16) => Some(CpuKind::AmdK10),
            (CpuVendor::Amd, 0x0F) => Some(CpuKind::AmdK8),
            (CpuVendor::Zhaoxin, _) => Some(CpuKind::Zhaoxin),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CpuDirectReading {
    pub(crate) pkg_temp: Option<f64>,
    pub(crate) core_max: Option<f64>,
    pub(crate) core_avg: Option<f64>,
    pub(crate) power_w: Option<f64>,
    pub(crate) vid: Option<f64>,
}

impl CpuDirectReading {
    pub(crate) fn is_empty(&self) -> bool {
        self.pkg_temp.is_none()
            && self.core_max.is_none()
            && self.core_avg.is_none()
            && self.power_w.is_none()
            && self.vid.is_none()
    }
}

pub(crate) struct CpuDirect {
    module: PawnModule,
    kind: CpuKind,
    topo: Vec<usize>, // first logical processor of each core
    tjmax: f64,
    tctl_offset: f64,
    energy_unit: f64,
    prev_energy: Option<(u64, Instant)>,
    /// Number of `read_intel` calls so far (drives the sweep cadence).
    reads: u32,
    core_sweep: CoreSweep,
    /// Last good package temperature, reused briefly when a read is skipped (PCI bus busy).
    last_pkg_temp: Option<(f64, Instant)>,
    /// Why the last temperature read could not take the PCI bus lock, if it could not.
    lock_error: std::cell::Cell<Option<BusLockError>>,
}

/// How long a package temperature stays valid when the next reads are skipped. The PCI lock
/// wait is short, so a collision with another tool skips one read instead of stalling.
const PKG_TEMP_HOLD: Duration = Duration::from_secs(3);

/// Result of the per-core Intel sweep (deg C / volts).
#[derive(Clone, Copy, Debug, Default)]
struct CoreSweep {
    max: Option<f64>,
    avg: Option<f64>,
    vid: Option<f64>,
}

/// Per-core sweep every Nth read (one read per 500 ms tick, so every ~2 s).
const INTEL_CORE_SWEEP_EVERY_READS: u32 = 4;

#[cfg(target_arch = "x86_64")]
pub(crate) fn cpu_vendor_and_family() -> Option<(CpuVendor, u32)> {
    use std::arch::x86_64::__cpuid;
    let v = __cpuid(0);
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&v.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&v.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&v.ecx.to_le_bytes());
    let eax = __cpuid(1).eax;
    let (base, ext) = ((eax >> 8) & 0xF, (eax >> 20) & 0xFF);
    let family = if base == 0xF { base + ext } else { base };
    match &vendor {
        b"GenuineIntel" => Some((CpuVendor::Intel, family)),
        b"AuthenticAMD" => Some((CpuVendor::Amd, family)),
        b"CentaurHauls" | b"  Shanghai  " => Some((CpuVendor::Zhaoxin, family)),
        _ => None,
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn cpu_vendor_and_family() -> Option<(CpuVendor, u32)> {
    None
}

// AMD K10 REPORTED_TEMPERATURE_CTL: bits 31:21 hold the temperature in 1/8 deg C.
pub(crate) const K10_MISC_CTL_TEMP_OFFSET: u64 = 0xA4;

pub(crate) const K10_SMU_TEMP_REG: u64 = 0xD820_0CA4; // family 0x15 models 0x60/0x70 only

// Zhaoxin: MSR 0x1423 holds the temperature in deg C in its low byte (not hardware-verified).
pub(crate) const ZHAOXIN_TEMP_MSR: u32 = 0x1423;

impl CpuDirect {
    pub(crate) fn open(topo: &[CoreTopo], cpu_name: &str) -> Result<Self, PawnErr> {
        let kind = CpuKind::detect().ok_or(PawnErr::Unsupported)?;
        let module = open_pawn_module(kind.module_file())?;
        let cores: Vec<usize> = topo
            .iter()
            .filter_map(|c| c.threads.first().copied())
            .collect();
        let mut d = Self {
            module,
            kind,
            topo: cores,
            tjmax: 100.0,
            tctl_offset: amd_tctl_offset(cpu_name),
            energy_unit: 0.0,
            prev_energy: None,
            reads: 0,
            core_sweep: CoreSweep::default(),
            last_pkg_temp: None,
            lock_error: std::cell::Cell::new(None),
        };
        d.probe_static_limits();
        Ok(d)
    }
    /// One-time reads: Intel TjMax and the RAPL energy unit (Intel / Zen only).
    fn probe_static_limits(&mut self) {
        let unit = |v: u64| 1.0 / (1u64 << ((v >> 8) & 0x1F)) as f64;
        match self.kind {
            CpuKind::IntelMsr => {
                if let Some(v) = self.module.rdmsr(0x1A2) {
                    let tj = ((v >> 16) & 0xFF) as f64;
                    if tj > 50.0 && tj < MAX_PLAUSIBLE_TEMP_C {
                        self.tjmax = tj;
                    }
                }
                self.energy_unit = self.module.rdmsr(0x606).map(unit).unwrap_or(0.0);
            }
            CpuKind::AmdZen => {
                self.energy_unit = self.module.rdmsr(0xC001_0299).map(unit).unwrap_or(0.0)
            }
            CpuKind::AmdK10 | CpuKind::AmdK8 | CpuKind::Zhaoxin => {}
        }
    }

    const MAX_PLAUSIBLE_PKG_POWER_W: f64 = 2_000.0;
    /// A longer gap (sleep / hibernate, a stalled poll) can span counter resets: skip the sample.
    const MAX_POWER_DT_SECS: f64 = 10.0;

    fn power(&mut self, msr: u32) -> Option<f64> {
        if self.energy_unit <= 0.0 {
            return None;
        }
        let now = Instant::now();
        let raw =
            pinned(self.topo.first().copied(), || self.module.rdmsr(msr)).flatten()? & 0xFFFF_FFFF;
        let prev = self.prev_energy.replace((raw, now));
        let (praw, pt) = prev?;
        let dt = now.duration_since(pt).as_secs_f64();
        if dt < 0.2 {
            self.prev_energy = Some((praw, pt));
            return None;
        }
        if dt > Self::MAX_POWER_DT_SECS {
            return None;
        }
        let delta = raw.wrapping_sub(praw) & 0xFFFF_FFFF;
        let w = delta as f64 * self.energy_unit / dt;
        (0.0..Self::MAX_PLAUSIBLE_PKG_POWER_W)
            .contains(&w)
            .then_some(w)
    }
    pub(crate) fn read(&mut self) -> CpuDirectReading {
        let mut reading = match self.kind {
            CpuKind::IntelMsr => self.read_intel(),
            CpuKind::AmdZen => self.read_zen(),
            CpuKind::AmdK10 => CpuDirectReading {
                pkg_temp: self.read_k10_temp(),
                ..Default::default()
            },
            CpuKind::AmdK8 => CpuDirectReading {
                pkg_temp: self.read_k8_temp(),
                ..Default::default()
            },
            CpuKind::Zhaoxin => CpuDirectReading {
                pkg_temp: self.read_zhaoxin_temp(),
                ..Default::default()
            },
        };
        reading.pkg_temp = self.hold_pkg_temp(reading.pkg_temp);
        reading
    }

    /// A fresh value is remembered; a missing one falls back to the last value for
    /// `PKG_TEMP_HOLD`, so a skipped read does not blank the dashboard for one tick.
    fn hold_pkg_temp(&mut self, fresh: Option<f64>) -> Option<f64> {
        let now = Instant::now();
        match fresh {
            Some(t) => {
                self.last_pkg_temp = Some((t, now));
                Some(t)
            }
            None => self
                .last_pkg_temp
                .filter(|(_, at)| now.duration_since(*at) < PKG_TEMP_HOLD)
                .map(|(t, _)| t),
        }
    }
    /// Package temperature and power every call; the per-core sweep (which hops the thread over
    /// every core and so wakes parked ones) only every `INTEL_CORE_SWEEP_EVERY_READS` calls,
    /// with the last result reused in between.
    fn read_intel(&mut self) -> CpuDirectReading {
        if self.reads.is_multiple_of(INTEL_CORE_SWEEP_EVERY_READS) {
            self.core_sweep = self.sweep_intel_cores();
        }
        self.reads = self.reads.wrapping_add(1);
        let tj = self.tjmax;
        let sweep = self.core_sweep;
        CpuDirectReading {
            core_max: sweep.max,
            core_avg: sweep.avg,
            vid: sweep.vid,
            pkg_temp: self
                .module
                .rdmsr(0x1B1)
                .filter(|v| (v >> 31) & 1 == 1)
                .and_then(|v| plausible_die(tj - ((v >> 16) & 0x7F) as f64)),
            power_w: self.power(0x611),
        }
    }
    /// Reads every core's temperature and VID, pinning the thread to each core in turn.
    fn sweep_intel_cores(&self) -> CoreSweep {
        let tj = self.tjmax;
        let mut max_temp: Option<f64> = None;
        let mut sum_temp = 0.0;
        let mut temp_count = 0u32;
        let mut max_vid: Option<f64> = None;

        // One guard for the whole sweep: the thread hops core to core and goes back once at the end.
        let mut affinity = AffinityGuard::new();
        for &lp in &self.topo {
            if !affinity.pin(lp) {
                continue;
            }

            if let Some(t) = self.module.rdmsr(0x19C)
                && (t >> 31) & 1 == 1
                && let Some(temp) = plausible_die(tj - ((t >> 16) & 0x7F) as f64)
            {
                max_temp = Some(max_temp.map_or(temp, |m| m.max(temp)));
                sum_temp += temp;
                temp_count += 1;
            }
            if let Some(v) = self.module.rdmsr(0x198) {
                let vid = ((v >> 32) & 0xFFFF) as f64 / 8192.0;
                if (0.2..2.0).contains(&vid) {
                    max_vid = Some(max_vid.map_or(vid, |m| m.max(vid)));
                }
            }
        }

        CoreSweep {
            max: max_temp,
            avg: (temp_count > 0).then(|| sum_temp / f64::from(temp_count)),
            vid: max_vid,
        }
    }

    /// Takes the PCI bus lock and remembers why it could not.
    fn pci_lock(&self) -> Option<NamedMutexGuard> {
        let lock = NamedMutexGuard::pci();
        self.lock_error.set(lock.as_ref().err().copied());
        lock.ok()
    }

    pub(crate) fn lock_error(&self) -> Option<BusLockError> {
        self.lock_error.get()
    }

    fn read_zen(&mut self) -> CpuDirectReading {
        let t = self
            .pci_lock()
            .and_then(|_g| self.module.call(c"ioctl_read_smn", &[0x0005_9800], 1))
            .map(|o| o[0]);
        let pkg_temp = t
            .filter(|&v| v != 0 && v != u32::MAX as u64)
            .map(|v| zen_celsius(v, self.tctl_offset))
            .and_then(plausible_die);
        CpuDirectReading {
            pkg_temp,
            power_w: self.power(0xC001_029B),
            ..Default::default()
        }
    }

    fn read_k10_temp(&self) -> Option<f64> {
        let _g = self.pci_lock()?;
        let misc = self
            .module
            .call(c"ioctl_read_miscctl", &[0, K10_MISC_CTL_TEMP_OFFSET], 1);
        misc.and_then(|o| k10_celsius(o[0])).or_else(|| {
            self.module
                .call(c"ioctl_read_smu", &[K10_SMU_TEMP_REG], 1)
                .and_then(|o| k10_celsius(o[0]))
        })
    }

    fn read_k8_temp(&self) -> Option<f64> {
        let _g = self.pci_lock()?;
        let per_core = (0..2u64)
            .filter_map(|core| self.module.call(c"ioctl_get_thermtrip", &[0, core], 1))
            .filter_map(|o| k8_celsius(o[0]));
        max_f64(per_core)
    }

    fn read_zhaoxin_temp(&self) -> Option<f64> {
        let raw = pinned(self.topo.first().copied(), || {
            self.module.rdmsr(ZHAOXIN_TEMP_MSR)
        })
        .flatten()?;
        zhaoxin_celsius(raw)
    }
}
