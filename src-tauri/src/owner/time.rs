use crate::schedule::Clock;
use jiff::Timestamp;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub(crate) struct TimeSample {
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
