use crate::schedule::{self, LocalResult};
use jiff::civil::{date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

fn as_utc(local: DateTime) -> Timestamp {
    TimeZone::UTC
        .to_timestamp(local)
        .expect("UTC has no ambiguous local times")
}

fn utc(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> Timestamp {
    as_utc(date(year, month, day).at(hour, minute, 0, 0))
}

pub(crate) struct SetupClock;

impl schedule::Clock for SetupClock {
    fn now(&self) -> Timestamp {
        utc(2026, 3, 2, 8, 0)
    }

    fn to_local(&self, instant: Timestamp) -> ZonedDateTime {
        instant.to_zoned_datetime(TimeZone::UTC)
    }

    fn resolve_local(&self, local: DateTime) -> LocalResult<Timestamp> {
        LocalResult::Single(as_utc(local))
    }
}
