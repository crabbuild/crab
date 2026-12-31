//! The times of `on.schedule`: POSIX cron lines in UTC.
use super::{Check, Value, fields};
use time::Date;

const DAY: i64 = 24 * 60;
const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// The minutes that a cron line selects. Each field has a bit for each value.
pub(crate) struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    // A line that limits both kinds of days selects those of either kind.
    either: bool,
}

impl Cron {
    pub(crate) fn parse(line: &str) -> Option<Self> {
        let fields: Vec<_> = line.split_whitespace().collect();
        let &[minutes, hours, days, months, weekdays] = fields.as_slice() else {
            return None;
        };
        let limited = |field: &str| !field.starts_with('*');
        (line.len() <= 100).then_some(())?;
        Some(Self {
            minutes: set(minutes, 0, 59, &[])?,
            hours: set(hours, 0, 23, &[])?,
            days: set(days, 1, 31, &[])?,
            months: set(months, 1, 12, &MONTHS)?,
            weekdays: set(weekdays, 0, 6, &WEEKDAYS)?,
            either: limited(days) && limited(weekdays),
        })
    }

    /// The first selected minute after this time, both in milliseconds.
    pub(crate) fn after(&self, ms: i64) -> Option<i64> {
        let first = ms.div_euclid(60_000) + 1;
        let today = first.div_euclid(DAY);
        // The 29th of February can be eight years away.
        (today..today + 9 * 366).find_map(|day| {
            let from = if day == today { first % DAY } else { 0 };
            let mut minutes = from..if self.selects(day)? { DAY } else { 0 };
            let minute = minutes.find(|m| has(self.hours, m / 60) && has(self.minutes, m % 60))?;
            Some((day * DAY + minute) * 60_000)
        })
    }

    fn selects(&self, day: i64) -> Option<bool> {
        let date = Date::from_ordinal_date(1970, 1).ok()?;
        let date = date.checked_add(time::Duration::days(day))?;
        let days = has(self.days, date.day().into());
        let weekday = date.weekday().number_days_from_sunday();
        let weekdays = has(self.weekdays, weekday.into());
        let month = has(self.months, u8::from(date.month()).into());
        Some(
            month
                && if self.either {
                    days || weekdays
                } else {
                    days && weekdays
                },
        )
    }
}

fn has(set: u64, value: i64) -> bool {
    set >> value & 1 == 1
}

fn set(field: &str, first: u64, last: u64, names: &[&str]) -> Option<u64> {
    let value = |text: &str| {
        let named = names
            .iter()
            .position(|name| text.eq_ignore_ascii_case(name));
        let value = match named {
            Some(index) => first + index as u64,
            None if text.bytes().all(|b| b.is_ascii_digit()) => text.parse().ok()?,
            None => return None,
        };
        (first..=last).contains(&value).then_some(value)
    };
    let mut set = 0;
    for part in field.split(',') {
        let (range, step) = part.split_once('/').unwrap_or((part, "1"));
        let (from, to) = match range.split_once('-') {
            Some((from, to)) => (value(from)?, value(to)?),
            None if range == "*" => (first, last),
            // A step from a single value goes on to the last one.
            None if range != part => (value(range)?, last),
            None => (value(range)?, value(range)?),
        };
        let step = step.parse().ok().filter(|step| *step > 0)?;
        if from > to {
            return None;
        }
        for value in (from..=to).step_by(step) {
            set |= 1 << value;
        }
    }
    Some(set)
}

/// The lines of `on.schedule` as written. Each of them starts its own runs.
pub(super) fn lines(on: &Value) -> Check<Vec<&str>> {
    const INVALID: &str = "invalid workflow schedule";
    let Some(entries) = on.get("schedule") else {
        // Only a list of times can start a workflow.
        let named = super::names(Some(on)).is_ok_and(|names| names.contains(&"schedule"));
        return if named { Err(INVALID) } else { Ok(Vec::new()) };
    };
    let entries = entries.as_array().filter(|entries| !entries.is_empty());
    let line = |entry| {
        let entry = fields(entry, &["cron", "timezone"])?;
        let zone = entry.get("timezone").map_or(Some("UTC"), Value::as_str);
        if zone != Some("UTC") {
            return Err("unsupported schedule time zone");
        }
        let line = entry.get("cron").and_then(Value::as_str);
        line.filter(|line| Cron::parse(line).is_some())
            .ok_or(INVALID)
    };
    entries.ok_or(INVALID)?.iter().map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};

    #[test]
    fn a_line_selects_the_next_time_in_utc() {
        // A Thursday.
        let now = "2026-12-24T17:15:30Z";
        for (line, next) in [
            ("* * * * *", "2026-12-24T17:16:00Z"),
            ("*/5 * * * *", "2026-12-24T17:20:00Z"),
            ("15 17 * * *", "2026-12-25T17:15:00Z"),
            ("20/15 * * * *", "2026-12-24T17:20:00Z"),
            ("10,50-52 17,18 * * *", "2026-12-24T17:50:00Z"),
            ("30 5 * * 1-5", "2026-12-25T05:30:00Z"),
            ("30 5 * * SUN,mon", "2026-12-27T05:30:00Z"),
            ("0 0 1 JAN *", "2027-01-01T00:00:00Z"),
            // Either the 13th or a Friday.
            ("0 0 13 * 5", "2026-12-25T00:00:00Z"),
            ("0 0 13 * *", "2027-01-13T00:00:00Z"),
            // A step does not limit the days of the month.
            ("0 0 */30 * 5", "2027-01-01T00:00:00Z"),
            ("0 0 29 2 *", "2028-02-29T00:00:00Z"),
        ] {
            let now = OffsetDateTime::parse(now, &Rfc3339).unwrap();
            let next = OffsetDateTime::parse(next, &Rfc3339).unwrap();
            let after = Cron::parse(line)
                .unwrap()
                .after(now.unix_timestamp() * 1000);
            assert_eq!(after, Some(next.unix_timestamp() * 1000), "{line}");
        }
        assert_eq!(Cron::parse("0 0 30 2 *").unwrap().after(0), None);
    }

    #[test]
    fn a_schedule_needs_valid_lines_in_utc() {
        let on = json!({"schedule": [{"cron": "30 5 * * 1-5"}, {"cron": "0 0 1 * *", "timezone": "UTC"}]});
        assert_eq!(lines(&on).unwrap(), ["30 5 * * 1-5", "0 0 1 * *"]);
        assert!(lines(&json!(["push"])).unwrap().is_empty());
        for line in [
            "",
            "0 0 * *",
            "0 0 * * * *",
            "60 0 * * *",
            "0 24 * * *",
            "0 0 0 * *",
            "0 0 * 13 *",
            "0 0 * * 7",
            "5-1 * * * *",
            "*/0 * * * *",
            "+5 * * * *",
            "1,,2 * * * *",
            "0 0 mon * *",
            "@daily",
        ] {
            assert!(
                lines(&json!({"schedule": [{"cron": line}]})).is_err(),
                "{line}"
            );
        }
        for (on, reason) in [
            (json!("schedule"), "invalid workflow schedule"),
            (json!({"schedule": null}), "invalid workflow schedule"),
            (json!({"schedule": []}), "invalid workflow schedule"),
            (json!({"schedule": [{}]}), "invalid workflow schedule"),
            (
                json!({"schedule": [{"cron": "0 0 * * *", "timezone": "Europe/Berlin"}]}),
                "unsupported schedule time zone",
            ),
        ] {
            assert_eq!(lines(&on).unwrap_err(), reason, "{on}");
        }
    }
}
