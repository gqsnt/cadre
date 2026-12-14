//! Studio-local time. Instants are stored in UTC; the studio lives in Europe/Paris.

use jiff::{
    Timestamp, Zoned,
    civil::{Date, DateTime, Time},
    tz::TimeZone,
};

use crate::error::AtelierError;

pub const STUDIO_ZONE: &str = "Europe/Paris";

/// The studio time zone. Falls back to a fixed UTC+1 only if no tz database is installed.
#[must_use]
pub fn studio_tz() -> TimeZone {
    TimeZone::get(STUDIO_ZONE).unwrap_or_else(|_| TimeZone::fixed(jiff::tz::offset(1)))
}

#[must_use]
pub fn local(ts: Timestamp) -> Zoned {
    ts.to_zoned(studio_tz())
}

/// `Sat 19 Dec`
#[must_use]
pub fn local_day(ts: Timestamp) -> String {
    local(ts).strftime("%a %-d %b").to_string()
}

/// `Saturday 19 December`
#[must_use]
pub fn local_day_long(ts: Timestamp) -> String {
    local(ts).strftime("%A %-d %B").to_string()
}

/// `10:00`
#[must_use]
pub fn local_clock(ts: Timestamp) -> String {
    local(ts).strftime("%H:%M").to_string()
}

/// `Sat 19 Dec, 10:00`
#[must_use]
pub fn local_day_time(ts: Timestamp) -> String {
    local(ts).strftime("%a %-d %b, %H:%M").to_string()
}

/// `Sat 19 Dec, 10:00–12:30 Paris time (CET)`
#[must_use]
pub fn local_range(start: Timestamp, end: Timestamp) -> String {
    let start_z = local(start);
    format!(
        "{}–{} Paris time ({})",
        start_z.strftime("%a %-d %b, %H:%M"),
        local_clock(end),
        start_z.strftime("%Z")
    )
}

#[must_use]
pub fn local_date(ts: Timestamp) -> Date {
    local(ts).date()
}

/// Duration as `2 h 30 min`.
#[must_use]
pub fn duration_label(minutes: i64) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// Interprets a calendar date and wall-clock time in Europe/Paris.
///
/// Times skipped or repeated by a daylight-saving change are rejected rather
/// than silently shifted.
pub fn parse_local(date: &str, time: &str) -> Result<Timestamp, LocalTimeError> {
    let date: Date = date.trim().parse().map_err(|_| LocalTimeError::BadDate)?;
    let time: Time = time.trim().parse().map_err(|_| LocalTimeError::BadTime)?;
    let civil = DateTime::from_parts(date, time);
    studio_tz()
        .to_ambiguous_zoned(civil)
        .unambiguous()
        .map(|z| z.timestamp())
        .map_err(|_| LocalTimeError::Ambiguous)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalTimeError {
    BadDate,
    BadTime,
    Ambiguous,
}

impl LocalTimeError {
    #[must_use]
    pub fn message(self) -> String {
        match self {
            Self::BadDate => "Enter a date as YYYY-MM-DD.".into(),
            Self::BadTime => "Enter a time as HH:MM (24-hour, Paris time).".into(),
            Self::Ambiguous => AtelierError::AmbiguousLocalTime.message(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paris_times_round_trip_and_dst_gaps_are_rejected() {
        let ts = parse_local("2026-12-19", "10:00").unwrap();
        assert_eq!(ts.to_string(), "2026-12-19T09:00:00Z");
        assert_eq!(local_clock(ts), "10:00");
        // 2027-03-28 02:30 does not exist in Paris (clocks jump 02:00 -> 03:00).
        assert_eq!(
            parse_local("2027-03-28", "02:30"),
            Err(LocalTimeError::Ambiguous)
        );
        // 2027-10-31 02:30 happens twice.
        assert_eq!(
            parse_local("2027-10-31", "02:30"),
            Err(LocalTimeError::Ambiguous)
        );
        assert_eq!(
            parse_local("19/12/2026", "10:00"),
            Err(LocalTimeError::BadDate)
        );
    }
}
