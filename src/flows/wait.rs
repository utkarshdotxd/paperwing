// SPDX-License-Identifier: AGPL-3.0-only

//! When a wait step ends (spec M4 §2.5). Pure time arithmetic, so it can be tested without a clock.

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;

use super::{Unit, Wait};

const MAX_DAYS: u32 = 365;

/// Why a wait is refused, in words for the person who wrote it.
pub fn check(w: &Wait) -> Result<(), String> {
    match w {
        Wait::Duration { amount, unit } => {
            let minutes = u64::from(*amount) * u64::from(minutes_per(*unit));
            if *amount == 0 || minutes > u64::from(MAX_DAYS) * 1440 {
                return Err(format!("wait between 1 minute and {MAX_DAYS} days"));
            }
        }
        Wait::UntilTime { time, weekday } => {
            if NaiveTime::parse_from_str(time, "%H:%M").is_err() {
                return Err("the time must look like 09:30".to_owned());
            }
            if weekday.is_some_and(|d| d > 6) {
                return Err("the weekday is 0 (Monday) to 6 (Sunday)".to_owned());
            }
        }
        Wait::UntilDate { field_key } if field_key.trim().is_empty() => {
            return Err("name the date field to wait for".to_owned());
        }
        Wait::UntilDate { .. } => {}
    }
    Ok(())
}

fn minutes_per(u: Unit) -> u32 {
    match u {
        Unit::Minutes => 1,
        Unit::Hours => 60,
        Unit::Days => 1440,
    }
}

/// The local `date` at `time` in `tz` as an instant. A time that does not exist that day (a spring
/// clock change) moves to the first one that does; an ambiguous one takes the earlier.
fn at(tz: Tz, date: NaiveDate, time: NaiveTime) -> DateTime<Utc> {
    let mut t = date.and_time(time);
    loop {
        if let Some(local) = tz.from_local_datetime(&t).earliest() {
            return local.with_timezone(&Utc);
        }
        t += Duration::minutes(15);
    }
}

/// When the wait that begins `now` ends. `date` is the field's value for `UntilDate`.
pub fn ends_at(w: &Wait, now: DateTime<Utc>, tz: Tz, date: Option<NaiveDate>) -> DateTime<Utc> {
    match w {
        Wait::Duration { amount, unit } => {
            now + Duration::minutes(i64::from(*amount) * i64::from(minutes_per(*unit)))
        }
        Wait::UntilTime { time, weekday } => {
            let time = NaiveTime::parse_from_str(time, "%H:%M").unwrap_or(NaiveTime::MIN);
            let today = now.with_timezone(&tz).date_naive();
            for ahead in 0..=7 {
                let day = today + Duration::days(ahead);
                if weekday.is_some_and(|d| day.weekday().num_days_from_monday() != u32::from(d)) {
                    continue;
                }
                let t = at(tz, day, time);
                if t > now {
                    return t;
                }
            }
            now
        }
        Wait::UntilDate { .. } => date.map_or(now, |d| at(tz, d, NaiveTime::MIN).max(now)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn durations_add_and_bad_waits_are_refused() {
        let now = utc("2027-03-01T10:00:00Z");
        let w = Wait::Duration {
            amount: 2,
            unit: Unit::Days,
        };
        assert_eq!(ends_at(&w, now, Tz::UTC, None), utc("2027-03-03T10:00:00Z"));
        assert!(
            check(&Wait::Duration {
                amount: 0,
                unit: Unit::Hours
            })
            .is_err()
        );
        assert!(
            check(&Wait::Duration {
                amount: 366,
                unit: Unit::Days
            })
            .is_err()
        );
        assert!(
            check(&Wait::UntilTime {
                time: "9am".into(),
                weekday: None
            })
            .is_err()
        );
        assert!(
            check(&Wait::UntilTime {
                time: "09:00".into(),
                weekday: Some(7)
            })
            .is_err()
        );
        assert!(
            check(&Wait::UntilTime {
                time: "09:00".into(),
                weekday: Some(6)
            })
            .is_ok()
        );
    }

    #[test]
    fn until_a_time_is_the_next_one_in_the_contacts_zone_on_the_right_weekday() {
        let ny: Tz = "America/New_York".parse().unwrap();
        // Monday 2027-03-01 15:00 UTC is 10:00 in New York: 09:00 has passed, so tomorrow's.
        let now = utc("2027-03-01T15:00:00Z");
        let w = Wait::UntilTime {
            time: "09:00".into(),
            weekday: None,
        };
        assert_eq!(ends_at(&w, now, ny, None), utc("2027-03-02T14:00:00Z"));
        // Still ahead today.
        let w = Wait::UntilTime {
            time: "11:00".into(),
            weekday: None,
        };
        assert_eq!(ends_at(&w, now, ny, None), utc("2027-03-01T16:00:00Z"));
        // Next Saturday (5) 09:00 in New York.
        let w = Wait::UntilTime {
            time: "09:00".into(),
            weekday: Some(5),
        };
        assert_eq!(ends_at(&w, now, ny, None), utc("2027-03-06T14:00:00Z"));
    }

    #[test]
    fn until_a_date_is_the_start_of_that_day_and_never_in_the_past() {
        let now = utc("2027-03-01T10:00:00Z");
        let w = Wait::UntilDate {
            field_key: "renewal".into(),
        };
        let d = NaiveDate::from_ymd_opt(2027, 3, 10);
        assert_eq!(ends_at(&w, now, Tz::UTC, d), utc("2027-03-10T00:00:00Z"));
        assert_eq!(
            ends_at(&w, now, Tz::UTC, NaiveDate::from_ymd_opt(2027, 2, 1)),
            now
        );
        assert_eq!(ends_at(&w, now, Tz::UTC, None), now);
    }
}
