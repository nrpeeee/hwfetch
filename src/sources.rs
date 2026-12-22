//! The PawnIO-backed sensor sources (CPU, Dell SMM, Super I/O) as `Source`s, with their polling
//! policies and status texts.

use super::*;
use polled::{ErrorKind, Link, PollPolicy, PolledSource, Source, SourceError};

/// Wait before trying the driver again (it may be installed while the app runs).
const DRIVER_RETRY: Duration = Duration::from_secs(10);

impl SourceError for PawnErr {
    /// A missing driver or module can be installed while the app runs (the status chip offers
    /// both). The CPU does not change and a process does not become elevated.
    fn kind(&self) -> ErrorKind {
        match self {
            PawnErr::BusLock(BusLockError::Busy) => ErrorKind::Busy,
            PawnErr::Unsupported | PawnErr::NeedAdmin => ErrorKind::Permanent,
            PawnErr::NoDriver
            | PawnErr::NoModule
            | PawnErr::BusLock(BusLockError::Denied)
            | PawnErr::Failed(_) => ErrorKind::Retry,
        }
    }
}

// ---------- CPU ----------

const CPU_OK_TEXT: &str = "CPU sensors: direct (PawnIO)";
const CPU_LOST_TEXT: &str = "CPU sensors: no readings, reconnecting…";

/// Read on every tick; reopened after about 10 s without any reading.
pub(crate) const CPU_POLICY: PollPolicy = PollPolicy {
    interval: Duration::ZERO,
    max_backoff: Duration::ZERO,
    reopen_after: 20,
    reopen_delay: DRIVER_RETRY,
    // `CpuDirect` holds the package temperature itself; everything else falls back at once.
    hold: Duration::ZERO,
};

pub(crate) struct CpuSource {
    topo: Rc<Vec<CoreTopo>>,
    cpu_name: String,
    /// The PCI bus lock is refused: power can be read, the temperature cannot.
    lock_denied: bool,
}

impl CpuSource {
    pub(crate) fn new(topo: Rc<Vec<CoreTopo>>, cpu_name: String) -> Self {
        Self {
            topo,
            cpu_name,
            lock_denied: false,
        }
    }
}

impl Source for CpuSource {
    type Reader = CpuDirect;
    type Value = CpuDirectReading;
    type Error = PawnErr;

    fn open(&mut self) -> Result<CpuDirect, PawnErr> {
        CpuDirect::open(&self.topo, &self.cpu_name)
    }

    fn read(&mut self, reader: &mut CpuDirect) -> Result<CpuDirectReading, PawnErr> {
        let reading = reader.read();
        self.lock_denied = reader.lock_error() == Some(BusLockError::Denied);
        if !reading.is_empty() {
            Ok(reading)
        } else if self.lock_denied {
            Err(BusLockError::Denied.into())
        } else {
            Err(PawnErr::Failed("no readings".into()))
        }
    }
}

/// Status chip text and action for the CPU sensors.
pub(crate) fn cpu_sensor_state(cpu: &PolledSource<CpuSource>) -> CpuSensorState {
    let info = |text: String| CpuSensorState {
        text,
        action: SensorAction::None,
    };
    match cpu.link() {
        Link::NotOpened => CpuSensorState::default(),
        Link::Connected if cpu.source().lock_denied => {
            info(format!("CPU sensors: {}", BusLockError::Denied))
        }
        Link::Connected => info(CPU_OK_TEXT.into()),
        Link::Lost => info(CPU_LOST_TEXT.into()),
        Link::OpenFailed(e) | Link::ReadFailed(e) | Link::Stopped(e) => e.state(),
    }
}

/// Why there is no CPU temperature, if that needs explaining.
pub(crate) fn cpu_problem(cpu: &PolledSource<CpuSource>) -> Option<String> {
    let has_temp = cpu
        .value()
        .is_some_and(|r| r.pkg_temp.is_some() || r.core_max.is_some());
    let text = cpu_sensor_state(cpu).text;
    (!has_temp && !text.is_empty() && text != CPU_OK_TEXT).then_some(text)
}

// ---------- Dell SMM ----------

/// Dell SMM calls stall the CPU briefly (they run inside an SMI), so they are not made every tick.
pub(crate) const DELL_POLICY: PollPolicy = PollPolicy {
    interval: Duration::from_secs(2),
    max_backoff: Duration::ZERO,
    reopen_after: 10,
    reopen_delay: DRIVER_RETRY,
    hold: Duration::from_secs(10),
};

/// Manufacturer substrings (lowercase) that enable the Dell SMM reader.
const DELL_VENDOR_MARKERS: [&str; 2] = ["dell", "alienware"];

pub(crate) fn is_dell(vendor_hint: &str) -> bool {
    let hint = vendor_hint.to_lowercase();
    DELL_VENDOR_MARKERS.iter().any(|m| hint.contains(m))
}

pub(crate) struct DellSource;

impl Source for DellSource {
    type Reader = DellSmm;
    type Value = Vec<VendorReading>;
    type Error = PawnErr;

    fn open(&mut self) -> Result<DellSmm, PawnErr> {
        DellSmm::open()
    }

    fn read(&mut self, reader: &mut DellSmm) -> Result<Vec<VendorReading>, PawnErr> {
        reader.read_sensors()
    }
}

/// Status line for a Dell machine whose reader is not running.
pub(crate) fn dell_problem(dell: &PolledSource<DellSource>) -> Option<String> {
    match dell.link() {
        Link::NotOpened | Link::Connected => None,
        Link::Lost => Some("no readings, reconnecting…".into()),
        Link::OpenFailed(e) | Link::ReadFailed(e) | Link::Stopped(e) => Some(e.reason()),
    }
}

// ---------- Super I/O ----------

/// A few dozen port reads per poll. Reopening repeats chip detection, which also unlocks the I/O
/// space again after the firmware locked it during sleep.
pub(crate) const SUPERIO_POLICY: PollPolicy = PollPolicy {
    interval: Duration::from_secs(2),
    max_backoff: Duration::ZERO,
    reopen_after: 5,
    reopen_delay: DRIVER_RETRY,
    hold: Duration::from_secs(10),
};

/// Why the Super I/O probe was not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SuperIoSkip {
    /// HWFETCH_NO_SUPERIO (or the legacy PCINFO_NO_SUPERIO) is set.
    ByUser,
    /// Portable chassis or a laptop vendor reader in use (HWFETCH_FORCE_SUPERIO=1 overrides).
    Laptop,
}

impl SuperIoSkip {
    /// `laptop_like`: portable chassis, or a laptop vendor reader (Dell SMM / Acer WMI) in use.
    /// Those machines may have their embedded controller on the Super I/O ports, so the probe
    /// waits for an explicit HWFETCH_FORCE_SUPERIO=1 there.
    pub(crate) fn decide(laptop_like: bool) -> Option<Self> {
        if SuperIo::disabled_by_user() {
            Some(SuperIoSkip::ByUser)
        } else if laptop_like && !SuperIo::forced_by_user() {
            Some(SuperIoSkip::Laptop)
        } else {
            None
        }
    }

    pub(crate) fn text(self) -> &'static str {
        match self {
            SuperIoSkip::ByUser => "skipped (HWFETCH_NO_SUPERIO is set)",
            SuperIoSkip::Laptop => "not probed on laptops (HWFETCH_FORCE_SUPERIO=1 probes anyway)",
        }
    }
}

#[derive(Default)]
pub(crate) struct SuperIoSource {
    /// A chip has delivered readings since the app started.
    had_data: bool,
    pub(crate) chips: Vec<&'static str>,
    /// Chip IDs that answered but are not supported.
    pub(crate) notes: Vec<String>,
}

impl Source for SuperIoSource {
    type Reader = SuperIo;
    type Value = SuperIoReading;
    type Error = PawnErr;

    fn open(&mut self) -> Result<SuperIo, PawnErr> {
        let sio = SuperIo::open()?;
        self.notes = sio.unsupported_notes().to_vec();
        if !sio.has_devices() {
            // A chip that worked before is still there: keep looking until it answers again.
            return Err(if self.had_data {
                PawnErr::Failed("chip not answering".into())
            } else {
                PawnErr::Unsupported
            });
        }
        self.chips = sio.chip_names();
        Ok(sio)
    }

    fn read(&mut self, reader: &mut SuperIo) -> Result<SuperIoReading, PawnErr> {
        let reading = reader.read()?;
        if !reading.is_empty() {
            self.had_data = true;
        } else if self.had_data {
            return Err(PawnErr::Failed("no readings".into()));
        }
        // A chip that never reported anything has nothing connected; probing it again and again
        // would not change that.
        Ok(reading)
    }
}

/// Lines about the chip itself. Driver problems are left to the CPU row, except a refused lock.
pub(crate) fn superio_notes(superio: &PolledSource<SuperIoSource>) -> Vec<String> {
    let mut notes = superio.source().notes.clone();
    if let Link::OpenFailed(e @ PawnErr::BusLock(BusLockError::Denied))
    | Link::ReadFailed(e @ PawnErr::BusLock(BusLockError::Denied)) = superio.link()
    {
        notes.push(e.reason());
    }
    notes
}
