//! Library calendar rules in Europe/Paris.
//!
//! Bookings cover half-open local date intervals `[start, end)`. Pickup opens at 10:00 and
//! closes at 18:00 on the start date. The return is due before 10:00 on the end date, when the
//! next pickup window opens, so back-to-back bookings never overlap.

use jiff::{
    Timestamp, ToSpan, Zoned,
    civil::{Date, Time},
    tz::TimeZone,
};

pub const ZONE: &str = "Europe/Paris";
pub const PICKUP_OPENS_HOUR: i8 = 10;
pub const PICKUP_CLOSES_HOUR: i8 = 18;
pub const RETURN_DUE_HOUR: i8 = 10;
pub const MIN_DAYS: i64 = 1;
pub const MAX_DAYS: i64 = 14;
pub const BOOKING_HORIZON_DAYS: i64 = 120;

#[must_use]
pub fn zone() -> TimeZone {
    TimeZone::get(ZONE).expect("Europe/Paris is in the time zone database")
}

#[must_use]
pub fn today(now: Timestamp) -> Date {
    now.to_zoned(zone()).date()
}

/// Resolves a local wall-clock time. Ambiguous or skipped wall times are rejected; the
/// library's 10:00 and 18:00 never fall in a Paris DST transition, so this is a guard.
pub fn local_instant(date: Date, hour: i8) -> Result<Timestamp, String> {
    let time = Time::new(hour, 0, 0, 0).map_err(|e| e.to_string())?;
    zone()
        .to_ambiguous_zoned(date.to_datetime(time))
        .unambiguous()
        .map(|zoned| zoned.timestamp())
        .map_err(|_| format!("{date} {hour:02}:00 is ambiguous in {ZONE}"))
}

pub fn pickup_opens(start: Date) -> Result<Timestamp, String> {
    local_instant(start, PICKUP_OPENS_HOUR)
}

pub fn pickup_deadline(start: Date) -> Result<Timestamp, String> {
    local_instant(start, PICKUP_CLOSES_HOUR)
}

pub fn due_at(end: Date) -> Result<Timestamp, String> {
    local_instant(end, RETURN_DUE_HOUR)
}

#[must_use]
pub fn parse_date(value: &str) -> Option<Date> {
    value.trim().parse::<Date>().ok()
}

#[must_use]
pub fn add_days(date: Date, days: i64) -> Date {
    date.checked_add(days.days()).unwrap_or(date)
}

#[must_use]
pub fn days_between(start: Date, end: Date) -> i64 {
    start
        .until(end)
        .map(|span| i64::from(span.get_days()))
        .unwrap_or(0)
}

/// Half-open interval overlap: `[a0, a1)` and `[b0, b1)`.
#[must_use]
pub fn overlaps(a0: Date, a1: Date, b0: Date, b1: Option<Date>) -> bool {
    let b_ends_after_a_starts = b1.is_none_or(|b1| a0 < b1);
    b_ends_after_a_starts && b0 < a1
}

/// A validated booking window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub start: Date,
    pub end: Date,
    pub pickup_deadline: Timestamp,
    pub due_at: Timestamp,
}

/// Field-tagged rejection for a booking window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowError {
    pub field: &'static str,
    pub message: String,
}

fn window_error(field: &'static str, message: impl Into<String>) -> WindowError {
    WindowError {
        field,
        message: message.into(),
    }
}

/// Checks a requested window against the library's calendar at `now`.
pub fn booking_window(start: &str, end: &str, now: Timestamp) -> Result<Window, WindowError> {
    let start = parse_date(start)
        .ok_or_else(|| window_error("start", "Pick a pickup date (YYYY-MM-DD)."))?;
    let end =
        parse_date(end).ok_or_else(|| window_error("end", "Pick a return date (YYYY-MM-DD)."))?;
    let today = today(now);
    if start < today {
        return Err(window_error("start", "The pickup date is in the past."));
    }
    if start > add_days(today, BOOKING_HORIZON_DAYS) {
        return Err(window_error(
            "start",
            format!("Bookings open {BOOKING_HORIZON_DAYS} days ahead."),
        ));
    }
    let days = days_between(start, end);
    if !(MIN_DAYS..=MAX_DAYS).contains(&days) {
        return Err(window_error(
            "end",
            format!(
                "A loan lasts {MIN_DAYS} to {MAX_DAYS} days; the return date must follow the pickup date."
            ),
        ));
    }
    let deadline = pickup_deadline(start).map_err(|m| window_error("start", m))?;
    if now >= deadline {
        return Err(window_error(
            "start",
            "Today's pickups closed at 18:00. Choose tomorrow or later.",
        ));
    }
    let due = due_at(end).map_err(|m| window_error("end", m))?;
    Ok(Window {
        start,
        end,
        pickup_deadline: deadline,
        due_at: due,
    })
}

fn local(ts: Timestamp) -> Zoned {
    ts.to_zoned(zone())
}

/// `Sat 19 Dec, 18:00 CET`
#[must_use]
pub fn fmt_instant(ts: Timestamp) -> String {
    local(ts).strftime("%a %-d %b %Y, %H:%M %Z").to_string()
}

/// `Sat 19 Dec 2026`
#[must_use]
pub fn fmt_date(date: Date) -> String {
    date.strftime("%a %-d %b %Y").to_string()
}

#[must_use]
pub fn fmt_date_str(value: &str) -> String {
    parse_date(value).map_or_else(|| value.to_owned(), fmt_date)
}

#[must_use]
pub fn short_day(date: Date) -> (String, String) {
    (
        date.strftime("%a").to_string(),
        date.strftime("%-d").to_string(),
    )
}
