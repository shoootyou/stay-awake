use crate::schedule::Clock;
use jiff::Timestamp;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub(super) struct TimeSample {
    pub(crate) wall: Timestamp,
    pub(crate) monotonic: Instant,
    pub(crate) offset_seconds: i32,
}

pub(crate) struct TimeChangeInput<'a> {
    pub(crate) previous: &'a TimeSample,
    pub(crate) current: &'a TimeSample,
}

/// Samples immediately before and after each receive wait for resume detection.
pub(crate) trait TimeSource: Send {
    fn sample(&mut self, clock: &dyn Clock) -> TimeSample;
}

/// The loop's monotonic deadline source is injectable without changing wall-clock sampling.
pub(crate) trait MonotonicClock: Send {
    fn now(&mut self) -> Instant;
}

pub(super) struct SystemTimeSource;

pub(super) struct SystemMonotonicClock;

impl TimeSource for SystemTimeSource {
    fn sample(&mut self, clock: &dyn Clock) -> TimeSample {
        let wall = clock.now();
        TimeSample {
            offset_seconds: clock.to_local(wall).offset().seconds(),
            wall,
            monotonic: Instant::now(),
        }
    }
}

impl MonotonicClock for SystemMonotonicClock {
    fn now(&mut self) -> Instant {
        Instant::now()
    }
}

/// Treat substantial sleeping, wall-clock jumps, and offset changes as a resume hint.
pub(crate) fn detect_time_change(input: TimeChangeInput<'_>) -> bool {
    let monotonic = input
        .current
        .monotonic
        .saturating_duration_since(input.previous.monotonic);
    let wall = input
        .current
        .wall
        .duration_since(input.previous.wall)
        .unsigned_abs();
    monotonic >= Duration::from_secs(2)
        || monotonic.abs_diff(wall) >= Duration::from_secs(2)
        || input.previous.offset_seconds != input.current.offset_seconds
}

/// Chooses whether the loop must reconcile before accepting another queued command.
pub(crate) fn deadline_due(now: Instant, next_tick: Instant) -> bool {
    now >= next_tick
}

#[cfg(test)]
mod tests {
    use super::super::handle::persist_config_with;
    use super::super::tests::utc;
    use super::*;
    use crate::config::AppConfig;
    use jiff::SignedDuration;

    #[test]
    fn detects_a_backward_wall_clock_jump_without_a_long_monotonic_wait() {
        let monotonic = Instant::now();
        let previous = TimeSample {
            wall: utc(2026, 3, 2, 8, 0),
            monotonic,
            offset_seconds: 0,
        };
        let current = TimeSample {
            wall: previous.wall - SignedDuration::from_secs(5),
            monotonic: monotonic + Duration::from_millis(250),
            offset_seconds: 0,
        };

        assert!(detect_time_change(TimeChangeInput {
            previous: &previous,
            current: &current,
        }));
    }

    #[test]
    fn detects_forward_offset_and_long_wait_discontinuities_but_not_a_short_steady_wait() {
        let monotonic = Instant::now();
        let previous = TimeSample {
            wall: utc(2026, 3, 2, 8, 0),
            monotonic,
            offset_seconds: 0,
        };
        let sample = |wall, elapsed, offset_seconds| TimeSample {
            wall,
            monotonic: monotonic + elapsed,
            offset_seconds,
        };

        let forward = sample(
            previous.wall + SignedDuration::from_secs(5),
            Duration::from_millis(250),
            0,
        );
        assert!(detect_time_change(TimeChangeInput {
            previous: &previous,
            current: &forward,
        }));
        let offset = sample(
            previous.wall + SignedDuration::from_millis(250),
            Duration::from_millis(250),
            3600,
        );
        assert!(detect_time_change(TimeChangeInput {
            previous: &previous,
            current: &offset,
        }));
        let long_wait = sample(
            previous.wall + SignedDuration::from_secs(2),
            Duration::from_secs(2),
            0,
        );
        assert!(detect_time_change(TimeChangeInput {
            previous: &previous,
            current: &long_wait,
        }));
        let steady = sample(
            previous.wall + SignedDuration::from_millis(250),
            Duration::from_millis(250),
            0,
        );
        assert!(!detect_time_change(TimeChangeInput {
            previous: &previous,
            current: &steady,
        }));
    }

    #[test]
    fn deadline_due_is_inclusive_and_persistence_failure_is_returned() {
        let now = Instant::now();
        assert!(!deadline_due(now, now + Duration::from_millis(1)));
        assert!(deadline_due(now, now));
        assert!(deadline_due(now + Duration::from_millis(1), now));

        assert_eq!(
            persist_config_with(&AppConfig::default(), |_| Err("save failed".to_owned())),
            Err("save failed".to_owned())
        );
    }
}
