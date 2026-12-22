//! One polling loop for every sensor source: when to read, how often to retry, when to reopen the
//! connection and how long the last good value stays valid. The sources only open and read.
//!
//! No method looks at the clock: the caller passes `now`, so the tests can drive time themselves.

use std::time::{Duration, Instant};

/// A deadline-based schedule: `due()` is true the first time and then once per `period`.
/// Unlike counting ticks, a slow sample cannot stretch or shift the cadence.
pub(crate) struct Every {
    period: Duration,
    next: Instant,
}

impl Every {
    pub(crate) fn new(period: Duration, first: Instant) -> Self {
        Self {
            period,
            next: first,
        }
    }

    pub(crate) fn due(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + self.period;
        true
    }
}

/// What a failure means for the polling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    /// The bus is in use this moment. Says nothing about the source, so it is not counted.
    Busy,
    /// Worth trying again, less and less often.
    Retry,
    /// Cannot succeed until the app restarts (not elevated, unsupported hardware).
    Permanent,
}

pub(crate) trait SourceError {
    fn kind(&self) -> ErrorKind;
}

/// Something that is opened once and then read repeatedly.
pub(crate) trait Source {
    type Reader;
    type Value;
    type Error: SourceError;

    fn open(&mut self) -> Result<Self::Reader, Self::Error>;
    fn read(&mut self, reader: &mut Self::Reader) -> Result<Self::Value, Self::Error>;
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PollPolicy {
    /// Time between reads while they succeed.
    pub(crate) interval: Duration,
    /// Failed reads double the interval up to this. At or below `interval` = no backoff.
    pub(crate) max_backoff: Duration,
    /// Failed reads in a row before the connection is closed and opened again.
    pub(crate) reopen_after: u32,
    /// Wait before opening again after a failed open or a lost connection.
    pub(crate) reopen_delay: Duration,
    /// How long the last good value is kept while reads fail.
    pub(crate) hold: Duration,
}

/// State of the connection, for status texts.
#[derive(Debug, PartialEq)]
pub(crate) enum Link<E> {
    NotOpened,
    Connected,
    OpenFailed(E),
    ReadFailed(E),
    /// Closed after `reopen_after` failures; about to be opened again.
    Lost,
    /// Given up after a permanent error.
    Stopped(E),
}

pub(crate) struct PolledSource<T: Source> {
    source: T,
    policy: PollPolicy,
    reader: Option<T::Reader>,
    link: Link<T::Error>,
    next: Instant,
    /// Failed reads since the last good one.
    failures: u32,
    /// The last good value and when it was read.
    value: Option<(T::Value, Instant)>,
    /// The latest attempt brought no value, so the stored one is ageing.
    stale: bool,
}

impl<T: Source> PolledSource<T> {
    /// `first`: when the source is opened and read for the first time.
    pub(crate) fn new(source: T, policy: PollPolicy, first: Instant) -> Self {
        Self {
            source,
            policy,
            reader: None,
            link: Link::NotOpened,
            next: first,
            failures: 0,
            value: None,
            stale: false,
        }
    }

    pub(crate) fn source(&self) -> &T {
        &self.source
    }

    pub(crate) fn link(&self) -> &Link<T::Error> {
        &self.link
    }

    /// The current value: from this poll, or the last good one while it is still valid.
    pub(crate) fn value(&self) -> Option<&T::Value> {
        self.value.as_ref().map(|(v, _)| v)
    }

    /// Opens and reads the source if it is due.
    pub(crate) fn poll(&mut self, now: Instant) {
        if now >= self.next && !matches!(self.link, Link::Stopped(_)) {
            self.attempt(now);
        }
        if self.stale
            && let Some((_, at)) = self.value
            && now.saturating_duration_since(at) >= self.policy.hold
        {
            self.value = None;
        }
    }

    fn attempt(&mut self, now: Instant) {
        self.stale = true;
        if self.reader.is_none() {
            match self.source.open() {
                Ok(reader) => {
                    self.reader = Some(reader);
                    self.link = Link::Connected;
                }
                Err(e) if e.kind() == ErrorKind::Permanent => return self.stop(e),
                Err(e) => {
                    self.link = Link::OpenFailed(e);
                    self.next = now + self.policy.reopen_delay;
                    return;
                }
            }
        }
        let Some(reader) = self.reader.as_mut() else {
            return;
        };
        self.next = now + self.policy.interval;
        match self.source.read(reader) {
            Ok(value) => {
                self.value = Some((value, now));
                self.stale = false;
                self.failures = 0;
                self.link = Link::Connected;
            }
            Err(e) => match e.kind() {
                ErrorKind::Busy => {}
                ErrorKind::Permanent => self.stop(e),
                ErrorKind::Retry => self.read_failed(e, now),
            },
        }
    }

    fn read_failed(&mut self, e: T::Error, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        self.next = now + self.backoff();
        self.link = Link::ReadFailed(e);
        if self.failures.is_multiple_of(self.policy.reopen_after) {
            // Dropped before the next open: two open handles could fight over the hardware.
            self.reader = None;
            self.link = Link::Lost;
            self.next = now + self.policy.reopen_delay.max(self.backoff());
        }
    }

    /// `interval`, doubled per failure after the first, up to `max_backoff`.
    fn backoff(&self) -> Duration {
        let doublings = self.failures.saturating_sub(1).min(16);
        let limit = self.policy.max_backoff.max(self.policy.interval);
        self.policy
            .interval
            .saturating_mul(1 << doublings)
            .min(limit)
    }

    fn stop(&mut self, e: T::Error) {
        self.reader = None;
        self.value = None;
        self.link = Link::Stopped(e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Fail(ErrorKind);

    impl SourceError for Fail {
        fn kind(&self) -> ErrorKind {
            self.0
        }
    }

    const BUSY: Fail = Fail(ErrorKind::Busy);
    const RETRY: Fail = Fail(ErrorKind::Retry);
    const PERMANENT: Fail = Fail(ErrorKind::Permanent);

    /// Plays back scripted results; once a script runs out, opens and reads succeed.
    #[derive(Default)]
    struct Script {
        open: VecDeque<Result<(), Fail>>,
        read: VecDeque<Result<u32, Fail>>,
        opens: u32,
        reads: u32,
    }

    impl Source for Script {
        type Reader = ();
        type Value = u32;
        type Error = Fail;

        fn open(&mut self) -> Result<(), Fail> {
            self.opens += 1;
            self.open.pop_front().unwrap_or(Ok(()))
        }

        fn read(&mut self, _: &mut ()) -> Result<u32, Fail> {
            self.reads += 1;
            self.read.pop_front().unwrap_or(Ok(self.reads))
        }
    }

    /// A clock that only moves when told to.
    struct FakeClock(Instant);

    impl FakeClock {
        fn advance(&mut self, secs: u64) -> Instant {
            self.0 += Duration::from_secs(secs);
            self.0
        }
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    const POLICY: PollPolicy = PollPolicy {
        interval: Duration::from_secs(2),
        max_backoff: Duration::from_secs(10),
        reopen_after: 5,
        reopen_delay: Duration::from_secs(20),
        hold: Duration::from_secs(6),
    };

    fn polled(
        policy: PollPolicy,
        open: &[Result<(), Fail>],
        read: &[Result<u32, Fail>],
    ) -> (PolledSource<Script>, FakeClock) {
        let clock = FakeClock(Instant::now());
        let script = Script {
            open: open.iter().copied().collect(),
            read: read.iter().copied().collect(),
            ..Default::default()
        };
        (PolledSource::new(script, policy, clock.0), clock)
    }

    #[test]
    fn every_fires_once_per_period_without_drifting_on_early_calls() {
        let mut clock = FakeClock(Instant::now());
        let mut every = Every::new(secs(3), clock.0 + secs(1));
        assert!(!every.due(clock.0));
        assert!(every.due(clock.advance(1)));
        assert!(!every.due(clock.advance(2)));
        assert!(every.due(clock.advance(1)));
    }

    #[test]
    fn reads_once_per_interval_and_caches_in_between() {
        let (mut p, mut clock) = polled(POLICY, &[], &[]);
        p.poll(clock.0);
        assert_eq!(p.value(), Some(&1));
        p.poll(clock.advance(1));
        assert_eq!((p.value(), p.source().reads), (Some(&1), 1));
        p.poll(clock.advance(1));
        assert_eq!((p.value(), p.source().opens), (Some(&2), 1));
    }

    #[test]
    fn first_poll_waits_for_the_start_time() {
        let clock = FakeClock(Instant::now());
        let mut p = PolledSource::new(Script::default(), POLICY, clock.0 + secs(1));
        p.poll(clock.0);
        assert_eq!((p.source().opens, p.link()), (0, &Link::NotOpened));
    }

    #[test]
    fn a_value_survives_failures_only_for_the_hold_time() {
        let (mut p, mut clock) = polled(POLICY, &[], &[Ok(7), Err(RETRY), Err(RETRY), Err(RETRY)]);
        p.poll(clock.0);
        p.poll(clock.advance(2));
        assert_eq!((p.value(), p.link()), (Some(&7), &Link::ReadFailed(RETRY)));
        p.poll(clock.advance(3));
        assert_eq!(p.value(), Some(&7));
        // Expires on time, although no read is due at this moment.
        let reads = p.source().reads;
        p.poll(clock.advance(1));
        assert_eq!((p.value(), p.source().reads), (None, reads));
    }

    #[test]
    fn a_healthy_value_does_not_expire_between_slow_polls() {
        let policy = PollPolicy {
            interval: secs(300),
            ..POLICY
        };
        let (mut p, mut clock) = polled(policy, &[], &[]);
        p.poll(clock.0);
        p.poll(clock.advance(299));
        assert_eq!(p.value(), Some(&1));
    }

    #[test]
    fn repeated_failures_back_off_to_the_limit_and_success_resets_them() {
        let mut script = vec![Err(RETRY); 4];
        script.extend([Ok(1), Err(RETRY)]);
        let (mut p, mut clock) = polled(POLICY, &[], &script);
        p.poll(clock.0);
        for (gap, reads) in [(2, 2), (4, 3), (8, 4), (10, 5)] {
            p.poll(clock.advance(gap - 1));
            assert_eq!(p.source().reads, reads - 1, "read before {gap} s");
            p.poll(clock.advance(1));
            assert_eq!(p.source().reads, reads, "no read after {gap} s");
        }
        assert_eq!(p.value(), Some(&1));
        p.poll(clock.advance(2)); // fails: the wait is back to the plain interval
        p.poll(clock.advance(2));
        assert_eq!(p.source().reads, 7);
    }

    #[test]
    fn reopens_after_too_many_failures() {
        let policy = PollPolicy {
            max_backoff: Duration::ZERO,
            reopen_after: 2,
            ..POLICY
        };
        let (mut p, mut clock) = polled(policy, &[], &[Err(RETRY), Err(RETRY), Ok(9)]);
        p.poll(clock.0);
        p.poll(clock.advance(2));
        assert_eq!((p.link(), p.source().opens), (&Link::Lost, 1));
        p.poll(clock.advance(19));
        assert_eq!(p.source().opens, 1);
        p.poll(clock.advance(1));
        assert_eq!((p.value(), p.source().opens), (Some(&9), 2));
        assert_eq!(p.link(), &Link::Connected);
    }

    #[test]
    fn a_failed_open_is_retried_after_the_delay() {
        let (mut p, mut clock) = polled(POLICY, &[Err(RETRY)], &[]);
        p.poll(clock.0);
        assert_eq!(p.link(), &Link::OpenFailed(RETRY));
        p.poll(clock.advance(19));
        assert_eq!(p.source().opens, 1);
        p.poll(clock.advance(1));
        assert_eq!(p.value(), Some(&1));
    }

    #[test]
    fn a_busy_bus_neither_counts_as_failure_nor_backs_off() {
        let policy = PollPolicy {
            reopen_after: 1,
            ..POLICY
        };
        let (mut p, mut clock) = polled(policy, &[], &[Ok(3), Err(BUSY), Err(BUSY), Err(BUSY)]);
        p.poll(clock.0);
        p.poll(clock.advance(2));
        p.poll(clock.advance(2));
        assert_eq!((p.value(), p.source().opens), (Some(&3), 1));
        assert_eq!(p.link(), &Link::Connected);
        // The value still expires: it is just as old.
        p.poll(clock.advance(2));
        assert_eq!(p.value(), None);
    }

    #[test]
    fn a_permanent_error_stops_polling_for_good() {
        let (mut p, mut clock) = polled(POLICY, &[Err(PERMANENT)], &[]);
        p.poll(clock.0);
        p.poll(clock.advance(3600));
        assert_eq!((p.source().opens, p.source().reads), (1, 0));
        assert_eq!(p.link(), &Link::Stopped(PERMANENT));

        let (mut p, mut clock) = polled(POLICY, &[], &[Ok(1), Err(PERMANENT)]);
        p.poll(clock.0);
        p.poll(clock.advance(2));
        assert_eq!(p.value(), None);
        p.poll(clock.advance(3600));
        assert_eq!(p.source().reads, 2);
    }
}
