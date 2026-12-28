use crate::error::CoreError;
use crate::kinds::Repeat;
use jiff::Span;
use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::PrimitiveDateTime;

const ANCHOR_FORMAT: &str = "[year]-[month]-[day]T[hour]:[minute]:[second]";
const LONGEST_DAY_SECONDS: i64 = 25 * 3600;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown time zone {0:?}")]
pub struct UnknownZone(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeZone(jiff::tz::TimeZone);

impl Default for TimeZone {
    fn default() -> Self {
        Self(jiff::tz::TimeZone::UTC)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Anchor(PrimitiveDateTime);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("anchor must look like 2027-01-31T09:00:00: {0}")]
pub struct AnchorError(String);

impl TryFrom<String> for Anchor {
    type Error = AnchorError;

    fn try_from(text: String) -> Result<Self, AnchorError> {
        let format = time::format_description::parse_borrowed::<2>(ANCHOR_FORMAT)
            .map_err(|error| AnchorError(error.to_string()))?;
        PrimitiveDateTime::parse(&text, &format)
            .map(Self)
            .map_err(|error| AnchorError(error.to_string()))
    }
}

impl From<Anchor> for String {
    fn from(anchor: Anchor) -> Self {
        let text = time::format_description::parse_borrowed::<2>(ANCHOR_FORMAT)
            .ok()
            .and_then(|format| anchor.0.format(&format).ok());
        text.unwrap_or_default()
    }
}

fn invalid(error: impl std::fmt::Display) -> CoreError {
    CoreError::InvalidArgument(format!("cannot work out the next reminder date: {error}"))
}

impl TimeZone {
    pub fn get(name: &str) -> Result<Self, UnknownZone> {
        jiff::tz::TimeZone::get(name)
            .map(Self)
            .map_err(|_| UnknownZone(name.to_string()))
    }

    pub fn anchor_of(&self, at: OffsetDateTime) -> Result<Anchor, CoreError> {
        let local = self.civil(at)?;
        let date = time::Date::from_calendar_date(
            i32::from(local.year()),
            time::Month::try_from(u8::try_from(local.month()).map_err(invalid)?)
                .map_err(invalid)?,
            u8::try_from(local.day()).map_err(invalid)?,
        )
        .map_err(invalid)?;
        let clock = time::Time::from_hms(
            u8::try_from(local.hour()).map_err(invalid)?,
            u8::try_from(local.minute()).map_err(invalid)?,
            u8::try_from(local.second()).map_err(invalid)?,
        )
        .map_err(invalid)?;
        Ok(Anchor(PrimitiveDateTime::new(date, clock)))
    }

    pub fn format_local(&self, at: OffsetDateTime) -> Result<String, CoreError> {
        let local = self.civil(at)?;
        Ok(format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            local.year(),
            local.month(),
            local.day(),
            local.hour(),
            local.minute()
        ))
    }

    pub fn next_of(
        &self,
        times: &[time::Time],
        after: OffsetDateTime,
    ) -> Result<OffsetDateTime, CoreError> {
        let today = self.civil(after)?.date();
        let mut closest = None;
        for days in -1..=2 {
            let date = by_days(today, days)?;
            for time in times {
                let hour = i8::try_from(time.hour()).map_err(invalid)?;
                let minute = i8::try_from(time.minute()).map_err(invalid)?;
                let second = i8::try_from(time.second()).map_err(invalid)?;
                let stamp = self.instant(date.at(hour, minute, second, 0))?;
                if stamp > after.unix_timestamp() {
                    closest = Some(closest.map_or(stamp, |found: i64| found.min(stamp)));
                }
            }
        }
        let closest = closest
            .ok_or_else(|| CoreError::InvalidArgument("no time of day was given".to_string()))?;
        OffsetDateTime::from_unix_timestamp(closest).map_err(invalid)
    }

    fn civil(&self, at: OffsetDateTime) -> Result<DateTime, CoreError> {
        let stamp = Timestamp::from_second(at.unix_timestamp()).map_err(invalid)?;
        Ok(self.0.to_datetime(stamp))
    }

    fn instant(&self, local: DateTime) -> Result<i64, CoreError> {
        Ok(self.0.to_timestamp(local).map_err(invalid)?.as_second())
    }
}

fn civil_of(anchor: Anchor) -> Result<DateTime, CoreError> {
    let anchor = anchor.0;
    DateTime::new(
        i16::try_from(anchor.year()).map_err(invalid)?,
        i8::try_from(u8::from(anchor.month())).map_err(invalid)?,
        i8::try_from(anchor.day()).map_err(invalid)?,
        i8::try_from(anchor.hour()).map_err(invalid)?,
        i8::try_from(anchor.minute()).map_err(invalid)?,
        i8::try_from(anchor.second()).map_err(invalid)?,
        0,
    )
    .map_err(invalid)
}

fn shifted(start: DateTime, repeat: Repeat, step: i64) -> Result<DateTime, CoreError> {
    let date = start.date();
    let moved = match repeat {
        Repeat::Daily => by_days(date, step)?,
        Repeat::Weekly => by_days(
            date,
            step.checked_mul(7).ok_or_else(|| invalid("overflow"))?,
        )?,
        Repeat::Monthly => {
            let months = i64::from(date.year()) * 12 + i64::from(date.month()) - 1 + step;
            clamped(
                months.div_euclid(12),
                months.rem_euclid(12) + 1,
                start.day(),
            )?
        }
        Repeat::Yearly => clamped(
            i64::from(date.year()) + step,
            i64::from(date.month()),
            start.day(),
        )?,
    };
    let time = start.time();
    Ok(moved.at(
        time.hour(),
        time.minute(),
        time.second(),
        time.subsec_nanosecond(),
    ))
}

fn by_days(date: Date, days: i64) -> Result<Date, CoreError> {
    let span = Span::new().try_days(days).map_err(invalid)?;
    date.checked_add(span).map_err(invalid)
}

fn clamped(year: i64, month: i64, day: i8) -> Result<Date, CoreError> {
    let year = i16::try_from(year).map_err(invalid)?;
    let month = i8::try_from(month).map_err(invalid)?;
    let first = Date::new(year, month, 1).map_err(invalid)?;
    Date::new(year, month, day.min(first.days_in_month())).map_err(invalid)
}

fn first_step(repeat: Repeat, elapsed_seconds: i64) -> i64 {
    let longest_period = match repeat {
        Repeat::Daily => LONGEST_DAY_SECONDS,
        Repeat::Weekly => 7 * LONGEST_DAY_SECONDS,
        Repeat::Monthly => 31 * LONGEST_DAY_SECONDS,
        Repeat::Yearly => 366 * LONGEST_DAY_SECONDS,
    };
    (elapsed_seconds / longest_period - 1).max(0)
}

pub fn next(
    anchor: Anchor,
    repeat: Repeat,
    zone: &TimeZone,
    after: OffsetDateTime,
) -> Result<OffsetDateTime, CoreError> {
    let start = civil_of(anchor)?;
    let origin = zone.instant(start)?;
    let after = after.unix_timestamp();
    let mut step = first_step(repeat, after.saturating_sub(origin));
    loop {
        let stamp = zone.instant(shifted(start, repeat, step)?)?;
        if stamp > after {
            return OffsetDateTime::from_unix_timestamp(stamp).map_err(invalid);
        }
        step += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{datetime, time};

    fn zone(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    fn anchor(text: &str) -> Anchor {
        Anchor::try_from(text.to_string()).unwrap()
    }

    fn next_after(
        anchor: Anchor,
        repeat: Repeat,
        zone: &TimeZone,
        after: OffsetDateTime,
    ) -> OffsetDateTime {
        next(anchor, repeat, zone, after).unwrap()
    }

    #[test]
    fn monthly_on_31st_clamps_then_returns() {
        let zone = zone("America/Sao_Paulo");
        let january = datetime!(2027-01-31 12:00 UTC);
        let anchor = zone.anchor_of(january).unwrap();

        let february = next_after(anchor, Repeat::Monthly, &zone, january);
        let march = next_after(anchor, Repeat::Monthly, &zone, february);

        assert_eq!(february, datetime!(2027-02-28 12:00 UTC));
        assert_eq!(march, datetime!(2027-03-31 12:00 UTC));
    }

    #[test]
    fn daily_keeps_local_time_across_dst() {
        let zone = zone("Europe/Lisbon");
        let before = datetime!(2027-03-27 09:00 UTC);

        let after_change = next_after(
            zone.anchor_of(before).unwrap(),
            Repeat::Daily,
            &zone,
            before,
        );

        assert_eq!(after_change, datetime!(2027-03-28 08:00 UTC));
    }

    #[test]
    fn weekly_keeps_local_time_across_dst() {
        let zone = zone("Europe/Lisbon");
        let before = datetime!(2027-03-25 09:00 UTC);

        let after_change = next_after(
            zone.anchor_of(before).unwrap(),
            Repeat::Weekly,
            &zone,
            before,
        );

        assert_eq!(after_change, datetime!(2027-04-01 08:00 UTC));
    }

    #[test]
    fn daily_returns_to_local_time_after_dst_gap() {
        let zone = zone("Europe/Lisbon");
        let anchor = anchor("2027-03-27T01:30:00");

        let in_gap = next_after(
            anchor,
            Repeat::Daily,
            &zone,
            datetime!(2027-03-27 01:30 UTC),
        );
        let recovered = next_after(anchor, Repeat::Daily, &zone, in_gap);

        assert_eq!(in_gap, datetime!(2027-03-28 01:30 UTC));
        assert_eq!(recovered, datetime!(2027-03-29 00:30 UTC));
    }

    #[test]
    fn daily_in_dst_fold_takes_the_earlier_instant() {
        let zone = zone("Europe/Lisbon");
        let anchor = anchor("2027-10-30T01:30:00");

        let in_fold = next_after(
            anchor,
            Repeat::Daily,
            &zone,
            datetime!(2027-10-30 00:30 UTC),
        );

        assert_eq!(in_fold, datetime!(2027-10-31 00:30 UTC));
    }

    #[test]
    fn yearly_on_feb_29_falls_on_feb_28() {
        let zone = TimeZone::default();
        let leap_day = datetime!(2028-02-29 08:30 UTC);
        let anchor = zone.anchor_of(leap_day).unwrap();

        let following = next_after(anchor, Repeat::Yearly, &zone, leap_day);
        let leap_again = next_after(
            anchor,
            Repeat::Yearly,
            &zone,
            datetime!(2031-06-01 00:00 UTC),
        );

        assert_eq!(following, datetime!(2029-02-28 08:30 UTC));
        assert_eq!(leap_again, datetime!(2032-02-29 08:30 UTC));
    }

    #[test]
    fn yearly_snoozed_keeps_anchor_date() {
        let zone = TimeZone::default();
        let anchor = anchor("2028-02-29T09:00:00");

        let following = next_after(
            anchor,
            Repeat::Yearly,
            &zone,
            datetime!(2028-03-03 09:00 UTC),
        );

        assert_eq!(following, datetime!(2029-02-28 09:00 UTC));
    }

    #[test]
    fn next_skips_past_occurrences_when_late() {
        let zone = TimeZone::default();
        let at = datetime!(2026-12-10 09:00 UTC);
        let now = datetime!(2026-12-15 10:00 UTC);
        let anchor = zone.anchor_of(at).unwrap();

        let daily = next_after(anchor, Repeat::Daily, &zone, now);
        let weekly = next_after(anchor, Repeat::Weekly, &zone, now);
        let monthly = next_after(anchor, Repeat::Monthly, &zone, now);

        assert_eq!(daily, datetime!(2026-12-16 09:00 UTC));
        assert_eq!(weekly, datetime!(2026-12-17 09:00 UTC));
        assert_eq!(monthly, datetime!(2027-01-10 09:00 UTC));
    }

    #[test]
    fn far_past_anchor_is_reached_without_walking_every_day() {
        let zone = TimeZone::default();
        let anchor = anchor("1900-01-01T09:00:00");

        let following = next_after(
            anchor,
            Repeat::Daily,
            &zone,
            datetime!(2026-12-15 10:00 UTC),
        );

        assert_eq!(following, datetime!(2026-12-16 09:00 UTC));
    }

    #[test]
    fn out_of_range_is_an_error() {
        let zone = TimeZone::default();
        let anchor = anchor("9999-12-31T09:00:00");

        let result = next(
            anchor,
            Repeat::Yearly,
            &zone,
            datetime!(2026-12-15 10:00 UTC),
        );

        assert!(result.is_err());
    }

    #[test]
    fn next_of_picks_the_closest_time() {
        let zone = zone("America/Sao_Paulo");
        let times = [time!(03:00), time!(15:00)];

        let following = zone
            .next_of(&times, datetime!(2026-12-28 15:00 -3))
            .unwrap();

        assert_eq!(following, datetime!(2026-12-29 03:00 -3));
    }

    #[test]
    fn next_of_survives_a_skipped_hour() {
        let zone = zone("Europe/Berlin");
        let times = [time!(02:30)];

        let skipped = zone
            .next_of(&times, datetime!(2027-03-27 12:00 UTC))
            .unwrap();
        let following = zone.next_of(&times, skipped).unwrap();

        assert_eq!(skipped, datetime!(2027-03-28 01:30 UTC));
        assert_eq!(following, datetime!(2027-03-29 00:30 UTC));
    }

    #[test]
    fn anchor_round_trips_as_text() {
        let zone = zone("America/Sao_Paulo");

        let anchor = zone.anchor_of(datetime!(2027-02-01 01:00 UTC)).unwrap();

        assert_eq!(String::from(anchor), "2027-01-31T22:00:00");
    }

    #[test]
    fn unknown_zone_is_named() {
        let error = TimeZone::get("Mars/Olympus").unwrap_err();

        assert_eq!(error.to_string(), "unknown time zone \"Mars/Olympus\"");
    }
}
