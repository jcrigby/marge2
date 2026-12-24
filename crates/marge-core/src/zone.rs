//! Time zones, from data built into the program, so the core reads no files.

use chrono::{DateTime, Datelike, NaiveDateTime, TimeDelta, Timelike, Utc};
use jiff::Timestamp;
use jiff::civil;
use jiff::tz::{AmbiguousOffset, Offset, TimeZone};

/// A place's time zone, with the changes of its clocks.
#[derive(Clone, Debug)]
pub struct Zone {
    name: String,
    rules: TimeZone,
}

impl Zone {
    pub fn utc() -> Self {
        Zone { name: "UTC".into(), rules: TimeZone::UTC }
    }

    /// The zone of this name, such as `Europe/Berlin`, spelled as it is.
    pub fn named(name: &str) -> Option<Self> {
        let (_, data) = jiff_tzdb::get(name).filter(|(known, _)| *known == name)?;
        Some(Zone { name: name.into(), rules: TimeZone::tzif(name, data).ok()? })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// What clocks there show at `now`.
    pub fn shown(&self, now: DateTime<Utc>) -> NaiveDateTime {
        let offset = Timestamp::from_second(now.timestamp()).map_or(Offset::UTC, |t| self.rules.to_offset(t));
        now.naive_utc() + TimeDelta::seconds(offset.seconds().into())
    }

    /// The times at which clocks there show `shown`, the earlier first: one,
    /// none if they skip it going forward, or two if they repeat it going
    /// back.
    pub fn times(&self, shown: NaiveDateTime) -> [Option<DateTime<Utc>>; 2] {
        let whole = || {
            civil::DateTime::new(
                shown.year().try_into().ok()?,
                shown.month() as i8,
                shown.day() as i8,
                shown.hour() as i8,
                shown.minute() as i8,
                shown.second() as i8,
                0,
            )
            .ok()
        };
        let at = |offset: Offset| Some((shown - TimeDelta::seconds(offset.seconds().into())).and_utc());
        match whole().map(|dt| self.rules.to_ambiguous_timestamp(dt).offset()) {
            Some(AmbiguousOffset::Unambiguous { offset }) => [at(offset), None],
            Some(AmbiguousOffset::Fold { before, after }) => [at(before), at(after)],
            Some(AmbiguousOffset::Gap { .. }) | None => [None, None],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// What a zone's clocks show at a time is shown at that time, and
        /// at every time given for it.
        #[test]
        fn times_are_those_at_which_clocks_show_it(at in 0i64..4_000_000_000, which in any::<proptest::sample::Index>()) {
            let names: Vec<&str> = jiff_tzdb::available().collect();
            let zone = Zone::named(names[which.index(names.len())]).unwrap();
            let at = DateTime::from_timestamp(at, 0).unwrap();
            let times: Vec<_> = zone.times(zone.shown(at)).into_iter().flatten().collect();
            prop_assert!(times.contains(&at));
            prop_assert!(times.iter().all(|t| zone.shown(*t) == zone.shown(at)) && times.is_sorted());
        }
    }

    #[test]
    fn only_a_zone_spelled_right_is_known() {
        assert_eq!(Zone::named("Europe/Berlin").unwrap().name(), "Europe/Berlin");
        for wrong in ["", "Berlin", "europe/berlin", "Europe/Atlantis", "+01:00"] {
            assert!(Zone::named(wrong).is_none(), "{wrong}");
        }
    }
}
