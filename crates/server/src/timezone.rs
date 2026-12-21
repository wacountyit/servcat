//! Helpers for `org_settings.timezone` (an admin-configurable IANA name,
//! e.g. `"America/Chicago"`) -- used only to *render* timestamps in the web
//! UI; every stored timestamp remains UTC regardless of this setting.

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;

/// Every IANA timezone name `chrono-tz` knows about, for the admin settings
/// page's timezone `<select>`. Not sorted by `chrono-tz` itself, so callers
/// that want a stable/alphabetical order should sort this.
pub fn all_names() -> impl Iterator<Item = &'static str> {
    chrono_tz::TZ_VARIANTS.iter().map(|tz| tz.name())
}

pub fn is_valid(name: &str) -> bool {
    name.parse::<Tz>().is_ok()
}

/// Renders `dt` in `tz_name`, falling back to UTC if `tz_name` isn't a
/// recognized IANA name. That shouldn't happen in practice -- `is_valid`
/// gates every write to `org_settings.timezone` -- but display must never
/// panic over a bad stored value.
pub fn format_local(dt: &DateTime<Utc>, tz_name: &str) -> String {
    match tz_name.parse::<Tz>() {
        Ok(tz) => dt
            .with_timezone(&tz)
            .format("%Y-%m-%d %H:%M %Z")
            .to_string(),
        Err(_) => dt.format("%Y-%m-%d %H:%M UTC").to_string(),
    }
}

/// "2 hours ago", for a time in the past.
pub fn ago(dt: &DateTime<Utc>) -> String {
    let minutes = (Utc::now() - *dt).num_minutes().max(0);
    let (count, unit) = match minutes {
        0 => return "just now".into(),
        1..60 => (minutes, "minute"),
        60..1440 => (minutes / 60, "hour"),
        _ => (minutes / 1440, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

/// When `date` begins in `tz_name` (UTC if that isn't a known timezone).
/// Where clocks skip midnight itself, the day begins an hour later.
pub fn start_of_day(date: NaiveDate, tz_name: &str) -> DateTime<Utc> {
    let midnight = date.and_time(NaiveTime::MIN);
    let tz = tz_name.parse::<Tz>().unwrap_or(Tz::UTC);
    tz.from_local_datetime(&midnight)
        .earliest()
        .or_else(|| {
            tz.from_local_datetime(&(midnight + Duration::hours(1)))
                .earliest()
        })
        .map_or_else(|| midnight.and_utc(), |dt| dt.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_read_naturally() {
        for (minutes, expected) in [
            (-5, "just now"),
            (0, "just now"),
            (1, "1 minute ago"),
            (59, "59 minutes ago"),
            (125, "2 hours ago"),
            (1440, "1 day ago"),
            (4000, "2 days ago"),
        ] {
            assert_eq!(ago(&(Utc::now() - Duration::minutes(minutes))), expected);
        }
    }
}
