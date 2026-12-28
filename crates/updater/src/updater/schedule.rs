//! When a tick is allowed to check.
//!
//! The interval predicate and the saturating backoff are the whole of what
//! generalised out of Replay's database-updater scheduling; the rest of that
//! layer was database policy and stayed behind.

use std::time::{Duration, Instant};

use crate::policy::retry_delay_ms;

/// The interval between checks, stretched while attempts keep failing.
#[derive(Debug)]
pub(super) struct Schedule {
    interval: Duration,
    last_attempt: Option<Instant>,
    failures: u32,
}

impl Schedule {
    pub(super) fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_attempt: None,
            failures: 0,
        }
    }

    /// Whether enough time has passed to attempt another check.
    ///
    /// A client that has never checked is due immediately: the first thing a
    /// consumer wants after a cold start is to know where it stands.
    pub(super) fn due(&self, now: Instant) -> bool {
        self.last_attempt
            .is_none_or(|last| now.saturating_duration_since(last) >= self.wait())
    }

    pub(super) fn attempted(&mut self, now: Instant) {
        self.last_attempt = Some(now);
    }

    pub(super) fn succeeded(&mut self) {
        self.failures = 0;
    }

    pub(super) fn failed(&mut self) {
        self.failures = self.failures.saturating_add(1);
    }

    fn wait(&self) -> Duration {
        match self.failures.checked_sub(1) {
            None => self.interval,
            Some(prior) => {
                let backoff =
                    Duration::from_millis(u64::try_from(retry_delay_ms(prior)).unwrap_or(0));
                self.interval.max(backoff)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule(interval_ms: u64) -> Schedule {
        Schedule::new(Duration::from_millis(interval_ms))
    }

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn a_client_that_has_never_checked_is_due_at_once() {
        assert!(schedule(60_000).due(Instant::now()));
    }

    #[test]
    fn nothing_is_due_again_until_the_interval_has_passed() {
        let mut schedule = schedule(60_000);
        let start = Instant::now();
        schedule.attempted(start);

        assert!(!schedule.due(start));
        assert!(!schedule.due(start + ms(59_999)));
        assert!(schedule.due(start + ms(60_000)));
    }

    #[test]
    fn an_earlier_instant_does_not_panic_or_become_due_early() {
        let mut schedule = schedule(60_000);
        let later = Instant::now() + ms(10_000);
        schedule.attempted(later);

        assert!(!schedule.due(Instant::now()));
        assert!(schedule.due(later + ms(60_000)));
    }

    #[test]
    fn repeated_failure_stretches_the_wait_past_the_interval() {
        let mut schedule = schedule(1_000);
        let start = Instant::now();
        schedule.attempted(start);
        for _ in 0..4 {
            schedule.failed();
        }

        // Four failures back off to eight seconds, well past the interval.
        assert!(!schedule.due(start + ms(7_999)));
        assert!(schedule.due(start + ms(8_000)));
    }

    #[test]
    fn a_backoff_shorter_than_the_interval_never_shortens_it() {
        let mut schedule = schedule(60_000);
        let start = Instant::now();
        schedule.attempted(start);
        schedule.failed();

        assert!(!schedule.due(start + ms(59_999)));
        assert!(schedule.due(start + ms(60_000)));
    }

    #[test]
    fn a_runaway_failure_count_saturates_rather_than_overflowing() {
        let mut schedule = schedule(1_000);
        let start = Instant::now();
        schedule.attempted(start);
        for _ in 0..64 {
            schedule.failed();
        }

        let wait = schedule.wait();
        assert!(!wait.is_zero());
        assert!(schedule.due(start + wait));
    }

    #[test]
    fn a_success_returns_the_schedule_to_its_interval() {
        let mut schedule = schedule(1_000);
        let start = Instant::now();
        schedule.attempted(start);
        for _ in 0..4 {
            schedule.failed();
        }
        schedule.succeeded();

        assert!(schedule.due(start + ms(1_000)));
    }
}
