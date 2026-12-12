use croner::parser::{CronParser, Seconds, Year};
use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};

use super::{JobError, Result};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Cadence {
    Interval { every_seconds: u32 },
    Calendar { cron: CronTiming },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CronTiming {
    pub expression: String,
    #[serde(default = "utc")]
    pub timezone: String,
}

fn utc() -> String {
    "UTC".into()
}

impl Cadence {
    pub(super) fn initial_due(&mut self, due: i64, now: i64) -> Result<i64> {
        match self {
            Self::Interval { every_seconds } if (60..=31_536_000).contains(every_seconds) => {
                Ok(due)
            }
            Self::Interval { .. } => Err(JobError::Invalid("recurrence interval")),
            Self::Calendar { cron } => {
                if cron.expression.len() > 128 {
                    return Err(JobError::Invalid("cron expression"));
                }
                cron.expression = cron
                    .expression
                    .split_ascii_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                cron.next_after(now)?.ok_or(JobError::Invalid(
                    "cron expression has no upcoming occurrence",
                ))
            }
        }
    }

    pub(super) fn advance(&self, due: i64, now: i64) -> Result<Option<i64>> {
        if due > now {
            return Ok(Some(due));
        }
        match self {
            Self::Interval { every_seconds } => {
                let interval = i64::from(*every_seconds) * 1000;
                let elapsed = now.rem_euclid(interval) - due.rem_euclid(interval);
                Ok(now.checked_add(interval - elapsed.rem_euclid(interval)))
            }
            Self::Calendar { cron } => cron.next_after(now),
        }
    }
}

impl CronTiming {
    fn next_after(&self, now: i64) -> Result<Option<i64>> {
        let invalid = || JobError::Invalid("use a five-field cron expression");
        let fields: Vec<_> = self.expression.split_ascii_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields.as_slice() else {
            return Err(invalid());
        };
        let months = [
            "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
        ];
        let weekdays = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
        if !valid_field(minute, &[])
            || !valid_field(hour, &[])
            || !valid_field(day, &[])
            || !valid_field(month, &months)
            || !valid_field(weekday, &weekdays)
        {
            return Err(invalid());
        }
        let expression = CronParser::builder()
            .seconds(Seconds::Disallowed)
            .year(Year::Disallowed)
            .dom_and_dow(day.starts_with('*') || weekday.starts_with('*'))
            .build()
            .parse(&self.expression)
            .map_err(|_| invalid())?;

        if self.timezone.is_empty() || self.timezone.len() > 128 {
            return Err(JobError::Invalid(
                "use an IANA time zone such as UTC or America/New_York",
            ));
        }
        let timezone = TimeZone::get(&self.timezone).map_err(|_| {
            JobError::Invalid("use an IANA time zone such as UTC or America/New_York")
        })?;
        let instant =
            Timestamp::from_millisecond(now).map_err(|_| JobError::Invalid("cron start time"))?;
        let mut civil = instant.to_zoned_datetime(timezone.clone()).datetime();
        loop {
            let Ok(candidate) = expression.find_next_occurrence(&civil, false) else {
                return Ok(None);
            };
            let next = timezone
                .to_ambiguous_timestamp(candidate)
                .compatible()
                .map_err(|_| JobError::Invalid("cron occurrence time"))?
                .as_millisecond();
            if next > now {
                return Ok(Some(next));
            }
            civil = candidate;
        }
    }
}

fn valid_field(field: &str, names: &[&str]) -> bool {
    field.bytes().all(|byte| {
        matches!(byte, b'0'..=b'9' | b'*' | b',' | b'-' | b'/') || byte.is_ascii_alphabetic()
    }) && field
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|name| !name.is_empty())
        .all(|name| {
            names
                .iter()
                .any(|allowed| name.eq_ignore_ascii_case(allowed))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn timestamp(value: &str) -> i64 {
        value.parse::<Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn daylight_saving_shifts_gaps_and_fires_only_on_the_earlier_fold() {
        let cases = [
            ("30 2 * * *", "2026-03-08T06:59:59Z", "2026-03-08T07:30:00Z"),
            ("30 2 * * *", "2026-03-08T07:10:00Z", "2026-03-09T06:30:00Z"),
            ("30 1 * * *", "2026-11-01T04:00:00Z", "2026-11-01T05:30:00Z"),
            ("30 1 * * *", "2026-11-01T05:30:00Z", "2026-11-02T06:30:00Z"),
            ("30 1 * * *", "2026-11-01T06:10:00Z", "2026-11-02T06:30:00Z"),
            ("* * * * *", "2026-11-01T06:10:00Z", "2026-11-01T07:00:00Z"),
        ];
        for (expression, after, next) in cases {
            let rule = CronTiming {
                expression: expression.into(),
                timezone: "America/New_York".into(),
            };
            assert_eq!(
                rule.next_after(timestamp(after)).unwrap(),
                Some(timestamp(next)),
                "{expression} after {after}"
            );
        }
    }

    #[test]
    fn standard_cron_accepts_named_ranges_and_defaults_to_utc() {
        let mut rule: Cadence =
            serde_json::from_value(json!({"cron":{"expression":" 30  9 * JAN MON-FRI "}})).unwrap();
        let now = timestamp("2026-01-02T09:30:00.001Z");
        assert_eq!(
            rule.initial_due(0, now).unwrap(),
            timestamp("2026-01-05T09:30:00Z")
        );
        assert_eq!(
            serde_json::to_value(rule).unwrap(),
            json!({
                "cron":{"expression":"30 9 * JAN MON-FRI","timezone":"UTC"}
            })
        );

        let day_rules = [
            ("0 0 1 * MON", "2026-01-05T00:00:00Z"),
            ("0 0 */2 * MON", "2026-01-05T00:00:00Z"),
            ("0 0 29 FEB *", "2028-02-29T00:00:00Z"),
        ];
        for (expression, next) in day_rules {
            let rule = CronTiming {
                expression: expression.into(),
                timezone: "UTC".into(),
            };
            assert_eq!(
                rule.next_after(timestamp("2026-01-04T00:00:00Z")).unwrap(),
                Some(timestamp(next))
            );
        }
    }

    #[test]
    fn rejects_extended_syntax_invalid_zones_and_impossible_dates() {
        for (expression, timezone) in [
            ("@daily", "UTC"),
            ("0 0 0 * * *", "UTC"),
            ("0 0 * * MON#1", "UTC"),
            ("0 0 * * 5L", "UTC"),
            ("0 0 31 FEB *", "UTC"),
            ("0 0 * * *", "Mars/Olympus"),
        ] {
            let mut cadence = Cadence::Calendar {
                cron: CronTiming {
                    expression: expression.into(),
                    timezone: timezone.into(),
                },
            };
            assert!(
                matches!(cadence.initial_due(0, 0), Err(JobError::Invalid(_))),
                "{expression} in {timezone}"
            );
        }
    }
}
