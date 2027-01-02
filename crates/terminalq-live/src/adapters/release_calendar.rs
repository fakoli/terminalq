//! Official FOMC and BLS release calendar parser normalizing all upcoming
//! release timestamps to RFC3339 UTC (PRD-12 R006).
//!
//! Pure-Rust US Eastern (`EST` / `EDT` / `ET`) conversion without extra tzdb
//! crates, using exact statutory US DST transitions:
//! - Starts second Sunday in March at `02:00 EST` (`07:00 UTC`).
//! - Ends first Sunday in November at `02:00 EDT` (`06:00 UTC`).

#![forbid(unsafe_code)]

use chrono::{
    DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat, Utc, Weekday,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::optional_provider::SourceLicensingMetadata;
use crate::portfolio_ingest::reject_duplicate_json_keys;

/// Verbatim attribution string for official FOMC/BLS schedule fixtures.
pub const RELEASE_CALENDAR_ATTRIBUTION_TEXT: &str = "Official Federal Reserve (FOMC) and U.S. Bureau of Labor Statistics release calendars (public domain)";

/// Source agency for a scheduled macro release event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseAgency {
    Fomc,
    Bls,
}

/// One scheduled macro release normalized strictly to RFC3339 UTC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseCalendarEvent {
    pub agency: ReleaseAgency,
    pub event_name: String,
    /// RFC3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
    pub release_at_utc: String,
    pub source_timezone: String,
    pub licensing: SourceLicensingMetadata,
}

/// Errors returned by the release calendar parser.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReleaseCalendarError {
    #[error("malformed release calendar fixture: {0}")]
    MalformedFixture(String),
    #[error("invalid date '{0}' (expected YYYY-MM-DD)")]
    InvalidDate(String),
    #[error("invalid time '{0}' (expected HH:MM)")]
    InvalidTime(String),
    #[error("unsupported timezone '{0}' (expected UTC, EST, EDT, or ET)")]
    UnsupportedTimezone(String),
    #[error("ambiguous or nonexistent US Eastern DST local time '{0}'")]
    InvalidDstLocalTime(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCalendarFixture {
    events: Vec<RawCalendarEvent>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCalendarEvent {
    agency: ReleaseAgency,
    event_name: String,
    date: String,
    time: String,
    timezone: String,
}

/// Parses an official FOMC/BLS JSON release calendar fixture and normalizes
/// every timestamp to RFC3339 UTC sorted chronologically.
pub fn parse_release_calendar_json(
    raw_json: &str,
) -> Result<Vec<ReleaseCalendarEvent>, ReleaseCalendarError> {
    reject_duplicate_json_keys(raw_json)
        .map_err(|err| ReleaseCalendarError::MalformedFixture(err.to_string()))?;
    let fixture: RawCalendarFixture = serde_json::from_str(raw_json)
        .map_err(|err| ReleaseCalendarError::MalformedFixture(err.to_string()))?;
    let licensing = SourceLicensingMetadata::open_government(RELEASE_CALENDAR_ATTRIBUTION_TEXT);
    let mut out = Vec::with_capacity(fixture.events.len());
    for ev in fixture.events {
        out.push(build_release_event(
            ev.agency,
            &ev.event_name,
            &ev.date,
            &ev.time,
            &ev.timezone,
            &licensing,
        )?);
    }
    sort_release_events(&mut out);
    Ok(out)
}

/// Parses a line-oriented release schedule fixture where each non-empty,
/// non-comment line has the form:
/// `YYYY-MM-DD HH:MM <TZ> <FOMC|BLS> <Event Name>`
pub fn parse_release_calendar_lines(
    raw: &str,
) -> Result<Vec<ReleaseCalendarEvent>, ReleaseCalendarError> {
    let licensing = SourceLicensingMetadata::open_government(RELEASE_CALENDAR_ATTRIBUTION_TEXT);
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (date, rest) = next_token(trimmed).ok_or_else(|| {
            ReleaseCalendarError::MalformedFixture(format!("incomplete schedule line: '{trimmed}'"))
        })?;
        let (time, rest) = next_token(rest).ok_or_else(|| {
            ReleaseCalendarError::MalformedFixture(format!("incomplete schedule line: '{trimmed}'"))
        })?;
        let (tz, rest) = next_token(rest).ok_or_else(|| {
            ReleaseCalendarError::MalformedFixture(format!("incomplete schedule line: '{trimmed}'"))
        })?;
        let (agency_raw, rest) = next_token(rest).ok_or_else(|| {
            ReleaseCalendarError::MalformedFixture(format!("incomplete schedule line: '{trimmed}'"))
        })?;
        let name = rest.trim();
        let agency = match agency_raw.to_ascii_uppercase().as_str() {
            "FOMC" => ReleaseAgency::Fomc,
            "BLS" => ReleaseAgency::Bls,
            other => {
                return Err(ReleaseCalendarError::MalformedFixture(format!(
                    "unsupported agency '{other}'"
                )));
            }
        };
        out.push(build_release_event(
            agency, name, date, time, tz, &licensing,
        )?);
    }
    sort_release_events(&mut out);
    Ok(out)
}

fn next_token(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(char::is_whitespace) {
        Some(idx) => Some((&trimmed[..idx], &trimmed[idx..])),
        None => Some((trimmed, "")),
    }
}

fn build_release_event(
    agency: ReleaseAgency,
    raw_name: &str,
    date: &str,
    time: &str,
    tz: &str,
    licensing: &SourceLicensingMetadata,
) -> Result<ReleaseCalendarEvent, ReleaseCalendarError> {
    let name = raw_name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 160 {
        return Err(ReleaseCalendarError::MalformedFixture(
            "event_name must be 1..=160 non-blank characters".to_owned(),
        ));
    }
    let utc_dt = normalize_to_utc(date, time, tz)?;
    Ok(ReleaseCalendarEvent {
        agency,
        event_name: name,
        release_at_utc: utc_dt.to_rfc3339_opts(SecondsFormat::Secs, true),
        source_timezone: tz.trim().to_ascii_uppercase(),
        licensing: licensing.clone(),
    })
}

fn sort_release_events(events: &mut [ReleaseCalendarEvent]) {
    events.sort_by(|a, b| {
        (&a.release_at_utc, a.agency, &a.event_name).cmp(&(
            &b.release_at_utc,
            b.agency,
            &b.event_name,
        ))
    });
}

/// Returns only release events occurring at or after `now`, preserving chronological order.
pub fn upcoming_releases(
    events: &[ReleaseCalendarEvent],
    now: DateTime<Utc>,
) -> Vec<ReleaseCalendarEvent> {
    let mut matched: Vec<(DateTime<Utc>, ReleaseCalendarEvent)> = events
        .iter()
        .filter_map(|ev| {
            let utc_dt = DateTime::parse_from_rfc3339(&ev.release_at_utc)
                .ok()?
                .with_timezone(&Utc);
            if utc_dt >= now {
                Some((utc_dt, ev.clone()))
            } else {
                None
            }
        })
        .collect();
    matched.sort_by(|(dt_a, a), (dt_b, b)| {
        (*dt_a, a.agency, &a.event_name).cmp(&(*dt_b, b.agency, &b.event_name))
    });
    matched.into_iter().map(|(_, ev)| ev).collect()
}

/// Normalizes a local schedule `(date, time, tz)` into an exact RFC3339 UTC timestamp.
pub fn normalize_to_utc(
    raw_date: &str,
    raw_time: &str,
    raw_tz: &str,
) -> Result<DateTime<Utc>, ReleaseCalendarError> {
    let date_str = raw_date.trim();
    if date_str.len() != 10 {
        return Err(ReleaseCalendarError::InvalidDate(date_str.to_owned()));
    }
    let date = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        .map_err(|_| ReleaseCalendarError::InvalidDate(date_str.to_owned()))?;

    let time_str = raw_time.trim();
    if time_str.len() != 5 {
        return Err(ReleaseCalendarError::InvalidTime(time_str.to_owned()));
    }
    let time = NaiveTime::parse_from_str(time_str, "%H:%M")
        .map_err(|_| ReleaseCalendarError::InvalidTime(time_str.to_owned()))?;

    let local = NaiveDateTime::new(date, time);
    let tz_upper = raw_tz.trim().to_ascii_uppercase();
    let offset_hours = match tz_upper.as_str() {
        "UTC" | "Z" => 0,
        "EST" => 5,
        "EDT" => 4,
        "ET" | "AMERICA/NEW_YORK" => us_eastern_offset_hours(local)?,
        _ => return Err(ReleaseCalendarError::UnsupportedTimezone(tz_upper)),
    };

    let utc_naive = local + Duration::hours(offset_hours);
    Ok(DateTime::<Utc>::from_naive_utc_and_offset(utc_naive, Utc))
}

/// Returns hours to add to US Eastern local time to obtain UTC (`4` EDT, `5` EST),
/// rejecting spring-forward nonexistent and fall-back ambiguous hours.
fn us_eastern_offset_hours(local: NaiveDateTime) -> Result<i64, ReleaseCalendarError> {
    let year = local.year();
    let dst_start = nth_weekday_of_month(year, 3, Weekday::Sun, 2)
        .and_hms_opt(2, 0, 0)
        .expect("valid dst start");
    let dst_start_end = nth_weekday_of_month(year, 3, Weekday::Sun, 2)
        .and_hms_opt(3, 0, 0)
        .expect("valid dst start end");
    let dst_fall_start = nth_weekday_of_month(year, 11, Weekday::Sun, 1)
        .and_hms_opt(1, 0, 0)
        .expect("valid dst fall start");
    let dst_end = nth_weekday_of_month(year, 11, Weekday::Sun, 1)
        .and_hms_opt(2, 0, 0)
        .expect("valid dst end");

    if (local >= dst_start && local < dst_start_end) || (local >= dst_fall_start && local < dst_end)
    {
        return Err(ReleaseCalendarError::InvalidDstLocalTime(
            local.format("%Y-%m-%d %H:%M").to_string(),
        ));
    }

    if local >= dst_start_end && local < dst_fall_start {
        Ok(4)
    } else {
        Ok(5)
    }
}

fn nth_weekday_of_month(year: i32, month: u32, weekday: Weekday, n: u32) -> NaiveDate {
    let first = NaiveDate::from_ymd_opt(year, month, 1).expect("first of month");
    let delta = (7 + weekday.num_days_from_monday() as i64
        - first.weekday().num_days_from_monday() as i64)
        % 7;
    first + Duration::days(delta + 7 * i64::from(n - 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::optional_provider::LicenseClass;

    #[test]
    fn normalizes_fomc_and_bls_fixtures_across_est_and_edt() {
        let json = r#"{
            "events": [
                {"agency": "fomc", "event_name": "FOMC Rate Decision", "date": "2027-01-27", "time": "14:00", "timezone": "EST"},
                {"agency": "bls", "event_name": "Employment Situation", "date": "2027-07-02", "time": "08:30", "timezone": "ET"},
                {"agency": "bls", "event_name": "Consumer Price Index", "date": "2027-01-13", "time": "08:30", "timezone": "ET"}
            ]
        }"#;
        let events = parse_release_calendar_json(json).expect("calendar");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].release_at_utc, "2027-01-13T13:30:00Z");
        assert_eq!(events[1].release_at_utc, "2027-01-27T19:00:00Z");
        assert_eq!(events[2].release_at_utc, "2027-07-02T12:30:00Z");
        assert_eq!(
            events[0].licensing.license_class,
            LicenseClass::OpenGovernment
        );

        let now = DateTime::parse_from_rfc3339("2027-01-20T00:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        let upcoming = upcoming_releases(&events, now);
        assert_eq!(upcoming.len(), 2);
        assert_eq!(upcoming[0].agency, ReleaseAgency::Fomc);
    }

    #[test]
    fn parses_line_fixture_and_rejects_ambiguous_dst_times() {
        let lines = "\
# Official schedule
2027-03-14   08:30\tET  BLS   Special Release
2027-11-08 14:00 EST FOMC Press Conference
";
        let events = parse_release_calendar_lines(lines).expect("lines");
        assert_eq!(events[0].release_at_utc, "2027-03-14T12:30:00Z");
        assert_eq!(events[1].release_at_utc, "2027-11-08T19:00:00Z");

        let long_name = format!("2027-04-01 08:30 ET BLS {}", "x".repeat(161));
        assert!(matches!(
            parse_release_calendar_lines(&long_name),
            Err(ReleaseCalendarError::MalformedFixture(_))
        ));

        // Chronological sorting handles non-Z offsets and fractional seconds.
        let mut mixed = events.clone();
        mixed[0].release_at_utc = "2027-05-01T10:00:00-04:00".to_owned(); // 14:00Z
        mixed[1].release_at_utc = "2027-05-01T13:30:00.500Z".to_owned(); // 13:30:00.5Z
        let now = DateTime::parse_from_rfc3339("2027-05-01T00:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        let ordered = upcoming_releases(&mixed, now);
        assert_eq!(ordered[0].release_at_utc, "2027-05-01T13:30:00.500Z");
        assert_eq!(ordered[1].release_at_utc, "2027-05-01T10:00:00-04:00");

        // Spring-forward nonexistent hour (2027-03-14 02:30 ET)
        assert!(matches!(
            normalize_to_utc("2027-03-14", "02:30", "ET"),
            Err(ReleaseCalendarError::InvalidDstLocalTime(_))
        ));
        // Fall-back ambiguous hour (2027-11-07 01:30 ET)
        assert!(matches!(
            normalize_to_utc("2027-11-07", "01:30", "ET"),
            Err(ReleaseCalendarError::InvalidDstLocalTime(_))
        ));
    }
}
