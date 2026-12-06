use crate::config::AppConfig;
use jiff::civil::{Date, DateTime, Time, Weekday};
use jiff::tz::{AmbiguousOffset, Offset, TimeZone};
use jiff::{SignedDuration, Span, Timestamp, ZonedDateTime};

/// The instants a local wall-clock time maps to: none in a DST gap, two in a fold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalResult<T> {
    Single(T),
    Ambiguous(T, T),
    None,
}

pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
    fn to_local(&self, instant: Timestamp) -> ZonedDateTime;
    fn resolve_local(&self, local: DateTime) -> LocalResult<Timestamp>;
}

#[derive(Debug, Default)]
pub(crate) struct SystemClock;

// jiff caches the system time zone for 5 minutes; the owner loop must see a change sooner.
fn system_time_zone() -> TimeZone {
    jiff::tz::reset_system_time_zone_cache();
    TimeZone::system()
}

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn to_local(&self, instant: Timestamp) -> ZonedDateTime {
        instant.to_zoned_datetime(system_time_zone())
    }

    fn resolve_local(&self, local: DateTime) -> LocalResult<Timestamp> {
        let at = |offset: Offset| offset.to_timestamp(local).ok();
        match system_time_zone().to_ambiguous_timestamp(local).offset() {
            AmbiguousOffset::Unambiguous { offset } => {
                at(offset).map_or(LocalResult::None, LocalResult::Single)
            }
            AmbiguousOffset::Gap { .. } => LocalResult::None,
            AmbiguousOffset::Fold { before, after } => match (at(before), at(after)) {
                (Some(first), Some(second)) => LocalResult::Ambiguous(first, second),
                _ => LocalResult::None,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Schedule {
    pub(crate) enabled: bool,
    pub(crate) start: Time,
    pub(crate) end: Time,
    pub(crate) days: Vec<Weekday>,
}

impl Schedule {
    pub(crate) fn from_config(config: &AppConfig) -> Result<Self, String> {
        let start = time_of_day(config.schedule_start_hour, config.schedule_start_minute)
            .ok_or_else(|| "invalid schedule start time".to_owned())?;
        let end = time_of_day(config.schedule_end_hour, config.schedule_end_minute)
            .ok_or_else(|| "invalid schedule end time".to_owned())?;

        let mut days = Vec::new();
        for (token, weekday) in [
            ("mon", Weekday::Monday),
            ("tue", Weekday::Tuesday),
            ("wed", Weekday::Wednesday),
            ("thu", Weekday::Thursday),
            ("fri", Weekday::Friday),
            ("sat", Weekday::Saturday),
            ("sun", Weekday::Sunday),
        ] {
            if config
                .schedule_days
                .iter()
                .any(|day| day.eq_ignore_ascii_case(token))
            {
                days.push(weekday);
            }
        }
        Ok(Self {
            enabled: config.schedule_enabled,
            start,
            end,
            days,
        })
    }
}

fn time_of_day(hour: u8, minute: u8) -> Option<Time> {
    Time::new(i8::try_from(hour).ok()?, i8::try_from(minute).ok()?, 0, 0).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Occurrence {
    pub(crate) start_day: Date,
    pub(crate) start: Timestamp,
    pub(crate) end: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScheduleEvaluation {
    pub(crate) at: Timestamp,
    pub(crate) current: Option<Occurrence>,
    pub(crate) next: Option<Occurrence>,
}

impl ScheduleEvaluation {
    pub(crate) fn in_window(&self) -> bool {
        self.current.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoundaryEdge {
    Start,
    End,
}

pub(crate) struct BoundaryInput<'a> {
    pub(crate) local: DateTime,
    pub(crate) edge: BoundaryEdge,
    pub(crate) clock: &'a dyn Clock,
}

pub(crate) fn resolve_boundary(input: BoundaryInput<'_>) -> Result<Timestamp, String> {
    let mut local = input.local;
    for _ in 0..=2_880 {
        match input.clock.resolve_local(local) {
            LocalResult::Single(value) => return Ok(value),
            LocalResult::Ambiguous(first, second) => {
                return Ok(match input.edge {
                    BoundaryEdge::Start => first.min(second),
                    BoundaryEdge::End => first.max(second),
                });
            }
            LocalResult::None => {
                local = local
                    .checked_add(SignedDuration::from_mins(1))
                    .map_err(|_| "schedule boundary overflow".to_owned())?;
            }
        }
    }
    Err("could not resolve schedule boundary within 48 hours".to_owned())
}

pub(crate) struct ScheduleInput<'a> {
    pub(crate) schedule: &'a Schedule,
    pub(crate) at: Timestamp,
    pub(crate) clock: &'a dyn Clock,
}

pub(crate) fn evaluate_schedule(input: ScheduleInput<'_>) -> Result<ScheduleEvaluation, String> {
    let mut evaluation = ScheduleEvaluation {
        at: input.at,
        current: None,
        next: None,
    };
    if !input.schedule.enabled
        || input.schedule.days.is_empty()
        || input.schedule.start == input.schedule.end
    {
        return Ok(evaluation);
    }

    let local_date = input.clock.to_local(input.at).date();
    let mut found_candidate = false;
    for offset in -2..=14 {
        let Ok(start_day) = local_date.checked_add(Span::new().days(offset)) else {
            return Err("schedule date overflow".to_owned());
        };
        if !input.schedule.days.contains(&start_day.weekday()) {
            continue;
        }
        found_candidate = true;
        let start_local = start_day.to_datetime(input.schedule.start);
        let end_day = if input.schedule.start > input.schedule.end {
            start_day
                .checked_add(Span::new().days(1))
                .map_err(|_| "schedule date overflow".to_owned())?
        } else {
            start_day
        };
        let end_local = end_day.to_datetime(input.schedule.end);
        let start = resolve_boundary(BoundaryInput {
            local: start_local,
            edge: BoundaryEdge::Start,
            clock: input.clock,
        })?;
        let end = resolve_boundary(BoundaryInput {
            local: end_local,
            edge: BoundaryEdge::End,
            clock: input.clock,
        })?;
        if end <= start {
            continue;
        }
        let occurrence = Occurrence {
            start_day,
            start,
            end,
        };
        if occurrence.start <= input.at && input.at < occurrence.end {
            evaluation.current = Some(occurrence);
        } else if occurrence.start > input.at
            && evaluation
                .next
                .as_ref()
                .is_none_or(|next| occurrence.start < next.start)
        {
            evaluation.next = Some(occurrence);
        }
    }
    if found_candidate && evaluation.next.is_none() && evaluation.current.is_none() {
        return Err("no upcoming schedule occurrence in search horizon".to_owned());
    }
    Ok(evaluation)
}

/// Tests that change the process-wide `TZ`, or read the system zone, hold this guard.
#[cfg(test)]
pub(crate) mod test_tz {
    use std::ffi::OsString;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    static LOCK: Mutex<()> = Mutex::new(());

    pub(crate) struct TzGuard {
        saved: Option<OsString>,
        _lock: MutexGuard<'static, ()>,
    }

    impl TzGuard {
        pub(crate) fn lock() -> Self {
            let lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            Self {
                saved: std::env::var_os("TZ"),
                _lock: lock,
            }
        }

        pub(crate) fn set(&self, value: &str) {
            std::env::set_var("TZ", value);
        }
    }

    impl Drop for TzGuard {
        fn drop(&mut self) {
            match self.saved.take() {
                Some(value) => std::env::set_var("TZ", value),
                None => std::env::remove_var("TZ"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_tz::TzGuard;
    use super::*;
    use crate::config::AppConfig;
    use jiff::civil::date;

    #[derive(Clone, Copy)]
    struct OffsetRange {
        start: Timestamp,
        end: Timestamp,
        offset_seconds: i32,
    }

    struct TestClock {
        ranges: Vec<OffsetRange>,
    }

    struct DelayedResolutionClock {
        first_valid: DateTime,
    }

    impl Clock for DelayedResolutionClock {
        fn now(&self) -> Timestamp {
            as_utc(self.first_valid)
        }

        fn to_local(&self, instant: Timestamp) -> ZonedDateTime {
            instant.to_zoned_datetime(TimeZone::UTC)
        }

        fn resolve_local(&self, local: DateTime) -> LocalResult<Timestamp> {
            if local >= self.first_valid {
                LocalResult::Single(as_utc(local))
            } else {
                LocalResult::None
            }
        }
    }

    impl TestClock {
        fn new(ranges: Vec<OffsetRange>) -> Self {
            Self { ranges }
        }

        fn utc(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> Timestamp {
            as_utc(date(year, month, day).at(hour, minute, 0, 0))
        }

        fn offset(seconds: i32) -> TimeZone {
            TimeZone::fixed(Offset::from_seconds(seconds).expect("valid fixed-offset fixture"))
        }

        fn covering(&self, instant: Timestamp) -> OffsetRange {
            self.ranges
                .iter()
                .copied()
                .find(|range| range.start <= instant && instant < range.end)
                .expect("fixture covers tested instant")
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> Timestamp {
            self.ranges[0].start
        }

        fn to_local(&self, instant: Timestamp) -> ZonedDateTime {
            instant.to_zoned_datetime(Self::offset(self.covering(instant).offset_seconds))
        }

        fn resolve_local(&self, local: DateTime) -> LocalResult<Timestamp> {
            let mut candidates = self
                .ranges
                .iter()
                .filter_map(|range| {
                    let instant = as_utc(local)
                        .checked_sub(SignedDuration::from_secs(i64::from(range.offset_seconds)))
                        .ok()?;
                    (range.start <= instant && instant < range.end).then_some(instant)
                })
                .collect::<Vec<_>>();
            candidates.sort();
            candidates.dedup();
            match candidates.as_slice() {
                [] => LocalResult::None,
                [only] => LocalResult::Single(*only),
                [first, second] => LocalResult::Ambiguous(*second, *first),
                _ => panic!("a fixed-offset fixture has at most two local instants"),
            }
        }
    }

    fn as_utc(local: DateTime) -> Timestamp {
        TimeZone::UTC
            .to_timestamp(local)
            .expect("UTC has no ambiguous local times")
    }

    struct UnresolvableClock;

    impl Clock for UnresolvableClock {
        fn now(&self) -> Timestamp {
            TestClock::utc(2026, 3, 2, 9, 0)
        }

        fn to_local(&self, instant: Timestamp) -> ZonedDateTime {
            instant.to_zoned_datetime(TimeZone::UTC)
        }

        fn resolve_local(&self, _: DateTime) -> LocalResult<Timestamp> {
            LocalResult::None
        }
    }

    fn utc_clock() -> TestClock {
        TestClock::new(vec![OffsetRange {
            start: TestClock::utc(2026, 1, 1, 0, 0),
            end: TestClock::utc(2027, 1, 1, 0, 0),
            offset_seconds: 0,
        }])
    }

    fn schedule(enabled: bool, start: (i8, i8), end: (i8, i8), days: Vec<Weekday>) -> Schedule {
        Schedule {
            enabled,
            start: Time::new(start.0, start.1, 0, 0).expect("valid start fixture"),
            end: Time::new(end.0, end.1, 0, 0).expect("valid end fixture"),
            days,
        }
    }

    fn evaluate<'a>(
        schedule: &'a Schedule,
        at: Timestamp,
        clock: &'a dyn Clock,
    ) -> Result<ScheduleEvaluation, String> {
        evaluate_schedule(ScheduleInput {
            schedule,
            at,
            clock,
        })
    }

    #[test]
    fn evaluates_start_inclusive_end_exclusive_windows_and_ignores_empty_or_equal_schedules() {
        let clock = utc_clock();
        let weekday = schedule(
            true,
            (9, 0),
            (17, 0),
            vec![Weekday::Monday, Weekday::Wednesday],
        );
        assert!(evaluate(&weekday, TestClock::utc(2026, 3, 2, 9, 0), &clock)
            .expect("evaluation succeeds")
            .in_window());
        assert!(
            !evaluate(&weekday, TestClock::utc(2026, 3, 2, 17, 0), &clock)
                .expect("evaluation succeeds")
                .in_window()
        );
        assert!(evaluate(&weekday, TestClock::utc(2026, 3, 4, 9, 0), &clock)
            .expect("evaluation succeeds")
            .in_window());
        let empty = schedule(true, (9, 0), (17, 0), vec![]);
        assert!(evaluate(&empty, TestClock::utc(2026, 3, 2, 10, 0), &clock)
            .expect("empty days are valid")
            .current
            .is_none());
        let equal = schedule(true, (9, 0), (9, 0), vec![Weekday::Monday]);
        assert!(evaluate(&equal, TestClock::utc(2026, 3, 2, 10, 0), &clock)
            .expect("equal bounds are valid")
            .next
            .is_none());
    }

    #[test]
    fn disabled_schedule_has_no_restriction_membership_or_next_occurrence() {
        let clock = utc_clock();
        let disabled = schedule(false, (9, 0), (17, 0), vec![Weekday::Monday]);
        let evaluation = evaluate(&disabled, TestClock::utc(2026, 3, 2, 10, 0), &clock)
            .expect("disabled schedule evaluates");
        assert!(!evaluation.in_window());
        assert_eq!(evaluation.next, None);
    }

    #[test]
    fn parses_weekday_tokens_case_insensitively_and_rejects_invalid_times() {
        let mut config = AppConfig {
            schedule_enabled: true,
            schedule_start_hour: 0,
            schedule_start_minute: 30,
            schedule_end_hour: 23,
            schedule_end_minute: 45,
            schedule_days: vec!["MON".into(), "wed".into(), "Mon".into(), "noday".into()],
            ..AppConfig::default()
        };
        let parsed = Schedule::from_config(&config).expect("valid fields parse");
        assert!(parsed.enabled);
        assert_eq!(parsed.start, Time::new(0, 30, 0, 0).unwrap());
        assert_eq!(parsed.end, Time::new(23, 45, 0, 0).unwrap());
        assert_eq!(parsed.days, vec![Weekday::Monday, Weekday::Wednesday]);
        config.schedule_start_hour = 24;
        assert!(Schedule::from_config(&config).is_err());
        config.schedule_start_hour = 9;
        config.schedule_end_minute = 60;
        assert!(Schedule::from_config(&config).is_err());
    }

    #[test]
    fn overnight_occurrences_are_owned_by_their_selected_start_day_across_week_rollover() {
        let clock = utc_clock();
        let monday = schedule(true, (22, 0), (6, 0), vec![Weekday::Monday]);
        assert!(evaluate(&monday, TestClock::utc(2026, 3, 3, 5, 59), &clock)
            .expect("evaluation succeeds")
            .in_window());
        assert!(
            !evaluate(&monday, TestClock::utc(2026, 3, 2, 5, 59), &clock)
                .expect("evaluation succeeds")
                .in_window()
        );
        let sunday = schedule(true, (22, 0), (6, 0), vec![Weekday::Sunday]);
        assert!(evaluate(&sunday, TestClock::utc(2026, 3, 2, 5, 59), &clock)
            .expect("evaluation succeeds")
            .in_window());
    }

    #[test]
    fn returns_the_next_selected_start_after_current_occurrence_ends_and_none_for_empty_days() {
        let clock = utc_clock();
        let selected = schedule(
            true,
            (9, 0),
            (17, 0),
            vec![Weekday::Monday, Weekday::Wednesday],
        );
        let evaluation = evaluate(&selected, TestClock::utc(2026, 3, 2, 17, 0), &clock)
            .expect("evaluation succeeds");
        assert_eq!(evaluation.current, None);
        assert_eq!(
            evaluation.next.expect("Wednesday is upcoming").start,
            TestClock::utc(2026, 3, 4, 9, 0)
        );
        let inside = evaluate(&selected, TestClock::utc(2026, 3, 2, 10, 0), &clock)
            .expect("evaluation succeeds");
        assert_eq!(
            inside.next.expect("next means later than current").start,
            TestClock::utc(2026, 3, 4, 9, 0)
        );
        let at_start = evaluate(&selected, TestClock::utc(2026, 3, 2, 9, 0), &clock)
            .expect("evaluation succeeds");
        assert_eq!(
            at_start.next.expect("current occurrence is not next").start,
            TestClock::utc(2026, 3, 4, 9, 0)
        );
        let none = schedule(true, (9, 0), (17, 0), vec![]);
        assert_eq!(
            evaluate(&none, TestClock::utc(2026, 3, 2, 17, 0), &clock)
                .expect("empty days are valid")
                .next,
            None
        );
    }

    #[test]
    fn resolves_spring_gap_boundaries_to_the_first_valid_local_minute() {
        let transition = TestClock::utc(2026, 3, 29, 1, 0);
        let clock = TestClock::new(vec![
            OffsetRange {
                start: TestClock::utc(2026, 1, 1, 0, 0),
                end: transition,
                offset_seconds: 3600,
            },
            OffsetRange {
                start: transition,
                end: TestClock::utc(2027, 1, 1, 0, 0),
                offset_seconds: 7200,
            },
        ]);
        let start = date(2026, 3, 29).at(2, 30, 0, 0);
        let end = date(2026, 3, 29).at(3, 30, 0, 0);
        assert_eq!(
            resolve_boundary(BoundaryInput {
                local: start,
                edge: BoundaryEdge::Start,
                clock: &clock
            })
            .expect("gap start resolves"),
            transition
        );
        assert_eq!(
            resolve_boundary(BoundaryInput {
                local: end,
                edge: BoundaryEdge::End,
                clock: &clock
            })
            .expect("post-gap end resolves"),
            TestClock::utc(2026, 3, 29, 1, 30)
        );
    }

    #[test]
    fn resolves_fall_fold_start_earlier_end_later_and_keeps_one_occurrence_identity() {
        let transition = TestClock::utc(2026, 10, 25, 1, 0);
        let clock = TestClock::new(vec![
            OffsetRange {
                start: TestClock::utc(2026, 1, 1, 0, 0),
                end: transition,
                offset_seconds: 7200,
            },
            OffsetRange {
                start: transition,
                end: TestClock::utc(2027, 1, 1, 0, 0),
                offset_seconds: 3600,
            },
        ]);
        let day = date(2026, 10, 25);
        let folded = day.at(2, 30, 0, 0);
        assert_eq!(
            resolve_boundary(BoundaryInput {
                local: folded,
                edge: BoundaryEdge::Start,
                clock: &clock
            })
            .expect("folded start resolves"),
            TestClock::utc(2026, 10, 25, 0, 30)
        );
        assert_eq!(
            resolve_boundary(BoundaryInput {
                local: folded,
                edge: BoundaryEdge::End,
                clock: &clock
            })
            .expect("folded end resolves"),
            TestClock::utc(2026, 10, 25, 1, 30)
        );
        let window = schedule(true, (2, 30), (3, 0), vec![Weekday::Sunday]);
        let first = evaluate(&window, TestClock::utc(2026, 10, 25, 0, 45), &clock)
            .expect("first repeated hour evaluates")
            .current
            .expect("first repeated hour is inside");
        let second = evaluate(&window, TestClock::utc(2026, 10, 25, 1, 15), &clock)
            .expect("second repeated hour evaluates")
            .current
            .expect("second repeated hour is inside");
        assert_eq!(first, second);
        let next_day = schedule(
            true,
            (2, 30),
            (3, 0),
            vec![Weekday::Sunday, Weekday::Monday],
        );
        let monday = evaluate(&next_day, TestClock::utc(2026, 10, 26, 1, 45), &clock)
            .expect("next day evaluates")
            .current
            .expect("next day is inside");
        assert_ne!(first, monday);
        assert_eq!(monday.start_day, date(2026, 10, 26));
    }

    #[test]
    fn rejects_occurrences_collapsed_by_boundary_resolution_and_errors_after_48_hours() {
        let transition = TestClock::utc(2026, 3, 29, 1, 0);
        let gap_clock = TestClock::new(vec![
            OffsetRange {
                start: TestClock::utc(2026, 1, 1, 0, 0),
                end: transition,
                offset_seconds: 3600,
            },
            OffsetRange {
                start: transition,
                end: TestClock::utc(2027, 1, 1, 0, 0),
                offset_seconds: 7200,
            },
        ]);
        let collapsed = schedule(true, (2, 30), (3, 0), vec![Weekday::Sunday]);
        assert!(
            !evaluate(&collapsed, TestClock::utc(2026, 3, 29, 1, 0), &gap_clock)
                .expect("collapsed occurrence is ignored")
                .in_window()
        );
        assert_ne!(
            evaluate(&collapsed, TestClock::utc(2026, 3, 29, 1, 0), &gap_clock)
                .expect("collapsed occurrence is ignored")
                .next
                .expect("the following selected occurrence remains upcoming")
                .start_day,
            date(2026, 3, 29)
        );
        let no_zone = UnresolvableClock;
        let local = date(2026, 3, 2).at(9, 0, 0, 0);
        assert!(resolve_boundary(BoundaryInput {
            local,
            edge: BoundaryEdge::Start,
            clock: &no_zone
        })
        .is_err());
        assert!(evaluate(
            &schedule(true, (9, 0), (17, 0), vec![Weekday::Monday]),
            TestClock::utc(2026, 3, 2, 9, 0),
            &no_zone
        )
        .is_err());
    }

    #[test]
    fn resolves_a_gap_at_the_48_hour_bound_and_rejects_one_minute_beyond_it() {
        let local = date(2026, 3, 2).at(9, 0, 0, 0);
        let exact = DelayedResolutionClock {
            first_valid: local + SignedDuration::from_hours(48),
        };
        assert_eq!(
            resolve_boundary(BoundaryInput {
                local,
                edge: BoundaryEdge::Start,
                clock: &exact,
            })
            .expect("a boundary exactly 48 hours away resolves"),
            as_utc(local + SignedDuration::from_hours(48))
        );

        let beyond = DelayedResolutionClock {
            first_valid: local + SignedDuration::from_hours(48) + SignedDuration::from_mins(1),
        };
        assert!(resolve_boundary(BoundaryInput {
            local,
            edge: BoundaryEdge::Start,
            clock: &beyond,
        })
        .is_err());
    }

    #[test]
    fn reevaluates_membership_when_timezone_offset_changes_and_never_replays_missed_windows() {
        let shift = TestClock::utc(2026, 3, 2, 9, 0);
        let clock = TestClock::new(vec![
            OffsetRange {
                start: TestClock::utc(2026, 1, 1, 0, 0),
                end: shift,
                offset_seconds: 3600,
            },
            OffsetRange {
                start: shift,
                end: TestClock::utc(2027, 1, 1, 0, 0),
                offset_seconds: 7200,
            },
        ]);
        let window = schedule(true, (9, 0), (10, 0), vec![Weekday::Monday]);
        assert!(evaluate(&window, TestClock::utc(2026, 3, 2, 8, 0), &clock)
            .expect("before offset change evaluates")
            .in_window());
        let after_change = evaluate(&window, TestClock::utc(2026, 3, 2, 9, 0), &clock)
            .expect("after offset change evaluates");
        assert!(!after_change.in_window());
        assert_eq!(
            after_change.next.expect("next week is upcoming").start,
            TestClock::utc(2026, 3, 9, 7, 0)
        );
    }

    #[test]
    fn system_clock_sees_a_time_zone_change_at_once_and_maps_gap_and_fold() {
        let tz = TzGuard::lock();
        let at = TestClock::utc(2026, 3, 2, 12, 0);

        tz.set("AAA-3");
        assert_eq!(SystemClock.to_local(at).offset().seconds(), 3 * 3600);
        tz.set("BBB+5");
        assert_eq!(SystemClock.to_local(at).offset().seconds(), -5 * 3600);

        tz.set("CET-1CEST,M3.5.0,M10.5.0/3");
        assert_eq!(
            SystemClock.resolve_local(date(2026, 3, 2).at(9, 0, 0, 0)),
            LocalResult::Single(TestClock::utc(2026, 3, 2, 8, 0))
        );
        assert_eq!(
            SystemClock.resolve_local(date(2026, 3, 29).at(2, 30, 0, 0)),
            LocalResult::None
        );
        assert_eq!(
            SystemClock.resolve_local(date(2026, 10, 25).at(2, 30, 0, 0)),
            LocalResult::Ambiguous(
                TestClock::utc(2026, 10, 25, 0, 30),
                TestClock::utc(2026, 10, 25, 1, 30)
            )
        );
    }

    #[test]
    fn resolve_local_sees_a_time_zone_change_without_a_prior_to_local() {
        let tz = TzGuard::lock();
        let noon = date(2026, 3, 2).at(12, 0, 0, 0);

        tz.set("AAA-3");
        assert_eq!(
            SystemClock.resolve_local(noon),
            LocalResult::Single(TestClock::utc(2026, 3, 2, 9, 0))
        );
        tz.set("BBB+5");
        assert_eq!(
            SystemClock.resolve_local(noon),
            LocalResult::Single(TestClock::utc(2026, 3, 2, 17, 0))
        );
    }
}
