//! Network throughput from the byte counters of the physical network cards. VPN, Hyper-V and
//! filter interfaces are left out: their traffic passes through a physical card as well and would
//! be counted twice.

use std::collections::HashMap;
use std::time::Instant;
use windows::Win32::Foundation::NO_ERROR;
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};

/// Bits of `MIB_IF_ROW2::InterfaceAndOperStatusFlags`.
const HARDWARE_INTERFACE: u8 = 1 << 0;
const FILTER_INTERFACE: u8 = 1 << 1;

/// Bytes a network card has moved since it came up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NetCounter {
    /// The interface LUID; unlike the index it is never reused.
    id: u64,
    rx: u64,
    tx: u64,
}

fn is_physical(flags: u8) -> bool {
    flags & HARDWARE_INTERFACE != 0 && flags & FILTER_INTERFACE == 0
}

/// `None` if Windows cannot list the interfaces right now.
pub(crate) fn read_counters() -> Option<Vec<NetCounter>> {
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    if unsafe { GetIfTable2(&mut table) } != NO_ERROR || table.is_null() {
        return None;
    }
    // SAFETY: on success the table holds `NumEntries` rows; it is copied before it is freed.
    unsafe {
        let first = std::ptr::addr_of!((*table).Table).cast();
        let rows: &[windows::Win32::NetworkManagement::IpHelper::MIB_IF_ROW2] =
            std::slice::from_raw_parts(first, (*table).NumEntries as usize);
        let counters = rows
            .iter()
            .filter(|r| is_physical(r.InterfaceAndOperStatusFlags._bitfield))
            .map(|r| NetCounter {
                id: r.InterfaceLuid.Value,
                rx: r.InOctets,
                tx: r.OutOctets,
            })
            .collect();
        FreeMibTable(table.cast());
        Some(counters)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct NetUsage {
    pub(crate) rx_bps: f64,
    pub(crate) tx_bps: f64,
    /// Bytes since the app started.
    pub(crate) rx_total: u64,
    pub(crate) tx_total: u64,
}

/// Turns counter readings into rates and exact session totals.
#[derive(Default)]
pub(crate) struct NetMeter {
    last: HashMap<u64, NetCounter>,
    last_at: Option<Instant>,
    usage: NetUsage,
}

impl NetMeter {
    pub(crate) fn usage(&self) -> NetUsage {
        self.usage
    }

    /// A card seen for the first time, or whose counters went backwards (it was reset), only sets
    /// a new starting point.
    pub(crate) fn update(&mut self, now: Instant, counters: &[NetCounter]) {
        let (mut rx, mut tx) = (0, 0);
        for c in counters {
            if let Some(before) = self.last.get(&c.id)
                && c.rx >= before.rx
                && c.tx >= before.tx
            {
                rx += c.rx - before.rx;
                tx += c.tx - before.tx;
            }
        }
        let secs = self
            .last_at
            .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f64());
        let rate = |bytes: u64| {
            if secs > 0.0 { bytes as f64 / secs } else { 0.0 }
        };
        self.usage = NetUsage {
            rx_bps: rate(rx),
            tx_bps: rate(tx),
            rx_total: self.usage.rx_total + rx,
            tx_total: self.usage.tx_total + tx,
        };
        self.last = counters.iter().map(|c| (c.id, *c)).collect();
        self.last_at = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn counter(id: u64, rx: u64, tx: u64) -> NetCounter {
        NetCounter { id, rx, tx }
    }

    #[test]
    fn rates_and_totals_come_from_counter_differences() {
        let start = Instant::now();
        let mut meter = NetMeter::default();
        meter.update(start, &[counter(1, 5_000, 700)]);
        assert_eq!(meter.usage(), NetUsage::default());

        let later = start + Duration::from_secs(2);
        meter.update(later, &[counter(1, 9_000, 900)]);
        let usage = meter.usage();
        assert_eq!((usage.rx_bps, usage.tx_bps), (2_000.0, 100.0));
        assert_eq!((usage.rx_total, usage.tx_total), (4_000, 200));

        // A long gap (slow sampling, sleep) loses nothing.
        meter.update(
            later + Duration::from_secs(100),
            &[counter(1, 1_009_000, 900)],
        );
        assert_eq!(meter.usage().rx_total, 1_004_000);
        assert_eq!(meter.usage().rx_bps, 10_000.0);
    }

    #[test]
    fn new_and_reset_cards_do_not_add_their_past_traffic() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut meter = NetMeter::default();
        meter.update(at(0), &[counter(1, 1_000, 1_000)]);
        meter.update(at(1), &[counter(1, 1_100, 1_000), counter(2, 9_999, 9_999)]);
        assert_eq!(meter.usage().rx_total, 100);
        // Card 1 was reset, card 2 goes on counting.
        meter.update(at(2), &[counter(1, 50, 0), counter(2, 10_000, 9_999)]);
        assert_eq!(meter.usage().rx_total, 101);
        meter.update(at(3), &[counter(1, 60, 0)]);
        assert_eq!(meter.usage().rx_total, 111);
    }

    #[test]
    fn only_physical_interfaces_count() {
        assert!(is_physical(0b0000_0101));
        assert!(!is_physical(0b0000_0100)); // VPN, vSwitch
        assert!(!is_physical(0b0000_0011)); // filter on top of a card
    }

    #[test]
    fn windows_lists_the_interfaces() {
        assert!(read_counters().is_some());
    }
}
