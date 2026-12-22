//! Everything that goes through WMI, on a thread of its own. A WMI call has no usable timeout, so
//! a provider that hangs must never hold up the sampling thread: that one only picks up the
//! results this thread has already delivered.

use super::*;
use polled::{ErrorKind, Link, PollPolicy, PolledSource, Source, SourceError};
use std::sync::mpsc;
use vendor::AcerGaming;
use wmi::WMIError;

pub(crate) const WMI_ROOT_NAMESPACE: &str = r"root\WMI";

/// Results older than this are not shown any more: the worker is stuck in a call.
const STALE_AFTER: Duration = Duration::from_secs(15);
/// Undelivered messages kept while the sampling thread is busy.
const QUEUE_LEN: usize = 8;

// ---------- errors ----------

const WBEM_E_NOT_FOUND: i32 = 0x8004_1002_u32 as i32;
const WBEM_E_ACCESS_DENIED: i32 = 0x8004_1003_u32 as i32;
const WBEM_E_NOT_SUPPORTED: i32 = 0x8004_100C_u32 as i32;
const WBEM_E_INVALID_CLASS: i32 = 0x8004_1010_u32 as i32;
const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;

/// A failed WMI call.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WmiFailure {
    code: Option<i32>,
    text: String,
}

impl WmiFailure {
    pub(crate) fn other(text: impl Into<String>) -> Self {
        Self {
            code: None,
            text: text.into(),
        }
    }

    pub(crate) fn missing_class() -> Self {
        Self {
            code: Some(WBEM_E_INVALID_CLASS),
            text: "WMI class not found".into(),
        }
    }

    /// The class does not exist on this machine.
    pub(crate) fn is_missing_class(&self) -> bool {
        matches!(self.code, Some(WBEM_E_NOT_FOUND | WBEM_E_INVALID_CLASS))
    }

    pub(crate) fn is_access_denied(&self) -> bool {
        matches!(self.code, Some(WBEM_E_ACCESS_DENIED | E_ACCESSDENIED))
    }

    fn message(&self) -> String {
        if self.is_access_denied() {
            "Needs administrator rights (run as admin)".into()
        } else {
            self.text.clone()
        }
    }
}

impl From<WMIError> for WmiFailure {
    fn from(e: WMIError) -> Self {
        let code = match &e {
            WMIError::HResultError { hres } => Some(*hres),
            _ => None,
        };
        Self {
            code,
            text: e.to_string(),
        }
    }
}

impl SourceError for WmiFailure {
    /// Neither rights nor the set of classes change while the app runs.
    fn kind(&self) -> ErrorKind {
        let hopeless = self.is_missing_class()
            || self.is_access_denied()
            || self.code == Some(WBEM_E_NOT_SUPPORTED);
        if hopeless {
            ErrorKind::Permanent
        } else {
            ErrorKind::Retry
        }
    }
}

// ---------- sources ----------

const fn wmi_policy(interval: Duration, hold: Duration) -> PollPolicy {
    PollPolicy {
        interval,
        max_backoff: Duration::from_secs(60),
        reopen_after: 6,
        reopen_delay: Duration::from_secs(30),
        hold,
    }
}

const ACER_POLICY: PollPolicy = wmi_policy(Duration::from_secs(2), Duration::from_secs(10));
const ACPI_POLICY: PollPolicy = wmi_policy(Duration::from_secs(3), Duration::from_secs(10));
const BATTERY_RATE_POLICY: PollPolicy = wmi_policy(Duration::from_secs(3), Duration::from_secs(10));
/// The capacities barely change, so the last health figure stays valid.
const BATTERY_HEALTH_POLICY: PollPolicy = wmi_policy(Duration::from_secs(300), Duration::MAX);

struct AcerSource;

impl Source for AcerSource {
    type Reader = AcerGaming;
    type Value = Vec<VendorReading>;
    type Error = WmiFailure;

    fn open(&mut self) -> Result<AcerGaming, WmiFailure> {
        AcerGaming::new()
    }

    fn read(&mut self, acer: &mut AcerGaming) -> Result<Vec<VendorReading>, WmiFailure> {
        acer.read_all()
    }
}

/// A source that is one query on a root\WMI connection.
struct QuerySource<V>(fn(&WMIConnection) -> Result<V, WmiFailure>);

impl<V> Source for QuerySource<V> {
    type Reader = WMIConnection;
    type Value = V;
    type Error = WmiFailure;

    fn open(&mut self) -> Result<WMIConnection, WmiFailure> {
        Ok(WMIConnection::with_namespace_path(WMI_ROOT_NAMESPACE)?)
    }

    fn read(&mut self, con: &mut WMIConnection) -> Result<V, WmiFailure> {
        (self.0)(con)
    }
}

/// Row label for a thermal zone that reports no instance name.
const ACPI_ZONE_FALLBACK_NAME: &str = "ACPI Thermal Zone";

/// Universal laptop / OEM fallback: every plausible ACPI thermal zone as (name, deg C).
fn read_acpi_zones(con: &WMIConnection) -> Result<Vec<(String, f64)>, WmiFailure> {
    let zones = con.query::<AcpiThermalZone>()?;
    Ok(zones
        .into_iter()
        .filter_map(|z| {
            let celsius = acpi_zone_celsius(z.current_temperature?)?;
            let name = z.instance_name;
            Some((
                name.unwrap_or_else(|| ACPI_ZONE_FALLBACK_NAME.into()),
                celsius,
            ))
        })
        .collect())
}

/// Net watts into (+) or out of (-) all batteries; `None` when the firmware reports no rate.
fn read_battery_rate(con: &WMIConnection) -> Result<Option<f64>, WmiFailure> {
    let batteries = con.query::<BatteryStatusWmi>()?;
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
    Ok(total_mw.filter(|mw| *mw != 0).map(|mw| mw as f64 / 1000.0))
}

/// Full-charge vs design capacity summed over all batteries.
fn read_battery_health(con: &WMIConnection) -> Result<Option<f64>, WmiFailure> {
    let full = con.query::<BatteryFullChargedCapacityWmi>()?;
    let design = con.query::<BatteryStaticDataWmi>()?;
    Ok(battery_health_pct(
        full.iter().filter_map(|b| b.full_charged_capacity).sum(),
        design.iter().filter_map(|b| b.designed_capacity).sum(),
    ))
}

// ---------- the thread ----------

enum Update {
    Inventory(Box<StaticInfo>),
    /// Whether this machine has the Acer gaming interface.
    AcerDetected(bool),
    Live(WmiLive),
}

/// The live WMI values, sent after every round.
#[derive(Clone, Debug, Default)]
pub(crate) struct WmiLive {
    /// `Err` holds the message for an Acer machine whose interface cannot be used.
    pub(crate) acer: Option<Result<Vec<VendorReading>, String>>,
    /// ACPI thermal zones: (name, deg C).
    pub(crate) acpi: Vec<(String, f64)>,
    pub(crate) battery_rate_w: Option<f64>,
    pub(crate) battery_health_pct: Option<f64>,
}

fn acer_status(acer: &PolledSource<AcerSource>) -> Option<Result<Vec<VendorReading>, String>> {
    if let Some(readings) = acer.value() {
        return Some(Ok(readings.clone()));
    }
    match acer.link() {
        Link::NotOpened | Link::Connected => None,
        Link::Lost => Some(Err("no readings, reconnecting…".into())),
        Link::OpenFailed(e) | Link::ReadFailed(e) | Link::Stopped(e) => {
            (!e.is_missing_class()).then(|| Err(e.message()))
        }
    }
}

/// Runs until `stopped` disconnects or nobody listens any more.
fn run(updates: mpsc::SyncSender<Update>, stopped: mpsc::Receiver<()>, pace: Pace) {
    let info = Box::new(collect_static_sections());
    if updates.send(Update::Inventory(info)).is_err() {
        return;
    }

    let start = Instant::now();
    let mut acer = PolledSource::new(AcerSource, ACER_POLICY, start);
    acer.poll(start);
    // Anything but "no such class" means the interface is there, even if it cannot be used.
    let absent = matches!(
        acer.link(),
        Link::Stopped(e) | Link::OpenFailed(e) if e.is_missing_class()
    );
    if updates.send(Update::AcerDetected(!absent)).is_err() {
        return;
    }

    let mut acpi = PolledSource::new(QuerySource(read_acpi_zones), ACPI_POLICY, start);
    // Battery classes are only worth querying on a machine that has a battery.
    let mut battery = power_status().map(|_| {
        (
            PolledSource::new(QuerySource(read_battery_rate), BATTERY_RATE_POLICY, start),
            PolledSource::new(
                QuerySource(read_battery_health),
                BATTERY_HEALTH_POLICY,
                start,
            ),
        )
    });
    loop {
        acer.poll(Instant::now());
        acpi.poll(Instant::now());
        if let Some((rate, health)) = &mut battery {
            rate.poll(Instant::now());
            health.poll(Instant::now());
        }
        let live = WmiLive {
            acer: acer_status(&acer),
            acpi: acpi.value().cloned().unwrap_or_default(),
            battery_rate_w: battery.as_ref().and_then(|(r, _)| *r.value()?),
            battery_health_pct: battery.as_ref().and_then(|(_, h)| *h.value()?),
        };
        if let Err(mpsc::TrySendError::Disconnected(_)) = updates.try_send(Update::Live(live)) {
            return;
        }
        if stopped.recv_timeout(pace.interval()) != Err(mpsc::RecvTimeoutError::Timeout) {
            return;
        }
    }
}

/// News from the worker that the collector has to act on once.
#[derive(Default)]
pub(crate) struct WmiNews {
    pub(crate) inventory: Option<Box<StaticInfo>>,
    pub(crate) acer_detected: Option<bool>,
}

/// The sampling thread's end of the worker. Dropping it tells the worker to stop but does not wait
/// for it: it may be stuck in a call, and it holds no hardware state that needs restoring.
pub(crate) struct WmiFeed {
    updates: mpsc::Receiver<Update>,
    _stop: mpsc::Sender<()>,
    live: WmiLive,
    heard_at: Instant,
}

impl WmiFeed {
    pub(crate) fn spawn(pace: Pace) -> Self {
        let (tx, updates) = mpsc::sync_channel(QUEUE_LEN);
        let (stop, stopped) = mpsc::channel();
        thread::spawn(move || run(tx, stopped, pace));
        Self::new(updates, stop, Instant::now())
    }

    fn new(updates: mpsc::Receiver<Update>, stop: mpsc::Sender<()>, now: Instant) -> Self {
        Self {
            updates,
            _stop: stop,
            live: WmiLive::default(),
            heard_at: now,
        }
    }

    /// Takes in everything the worker has sent. Never blocks.
    pub(crate) fn drain(&mut self, now: Instant) -> WmiNews {
        let mut news = WmiNews::default();
        while let Ok(update) = self.updates.try_recv() {
            self.heard_at = now;
            match update {
                Update::Inventory(info) => news.inventory = Some(info),
                Update::AcerDetected(present) => news.acer_detected = Some(present),
                Update::Live(live) => self.live = live,
            }
        }
        if self.is_stalled(now) {
            // Old readings must not pass for live ones. (The battery health does not go stale.)
            self.live = WmiLive {
                battery_health_pct: self.live.battery_health_pct,
                ..Default::default()
            };
        }
        news
    }

    pub(crate) fn live(&self) -> &WmiLive {
        &self.live
    }

    /// The worker has not reported for too long: it hangs in a WMI call, or it crashed.
    pub(crate) fn is_stalled(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.heard_at) >= STALE_AFTER
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hopeless_wmi_errors_stop_the_polling_and_others_do_not() {
        let kind =
            |hres: u32| WmiFailure::from(WMIError::HResultError { hres: hres as i32 }).kind();
        for hres in [
            0x8004_1003,
            0x8007_0005,
            0x8004_1010,
            0x8004_1002,
            0x8004_100C,
        ] {
            assert_eq!(kind(hres), ErrorKind::Permanent, "{hres:#X}");
        }
        assert_eq!(kind(0x8004_1001), ErrorKind::Retry); // generic failure
        assert_eq!(WmiFailure::other("x").kind(), ErrorKind::Retry);
    }

    #[test]
    fn a_silent_worker_blanks_its_readings_and_recovers() {
        let (tx, updates) = mpsc::sync_channel(QUEUE_LEN);
        let (stop, _stopped) = mpsc::channel();
        let start = Instant::now();
        let mut feed = WmiFeed::new(updates, stop, start);
        let live = WmiLive {
            acpi: vec![("TZ00".into(), 50.0)],
            battery_health_pct: Some(91.0),
            ..Default::default()
        };
        tx.send(Update::Live(live.clone())).unwrap();
        feed.drain(start);
        assert_eq!(feed.live().acpi.len(), 1);

        let late = start + STALE_AFTER;
        feed.drain(late);
        assert!(feed.is_stalled(late));
        assert!(feed.live().acpi.is_empty());
        assert_eq!(feed.live().battery_health_pct, Some(91.0));

        tx.send(Update::Live(live)).unwrap();
        feed.drain(late);
        assert!(!feed.is_stalled(late));
        assert_eq!(feed.live().acpi.len(), 1);
    }

    #[test]
    fn detection_results_are_reported_once() {
        let (tx, updates) = mpsc::sync_channel(QUEUE_LEN);
        let (stop, _stopped) = mpsc::channel();
        let now = Instant::now();
        let mut feed = WmiFeed::new(updates, stop, now);
        tx.send(Update::AcerDetected(true)).unwrap();
        assert_eq!(feed.drain(now).acer_detected, Some(true));
        assert_eq!(feed.drain(now).acer_detected, None);
    }
}
