//! Domain refusals that are rendered as Problem Details when they escape a handler.
//! Most HTML handlers turn them into a flash message on the page the member came from.

use std::fmt;

use cadre::prelude::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtelierError {
    EmailTaken,
    InvalidCredentials,
    /// Every seat is taken (or a queue exists); join the waiting list instead.
    ClassFull,
    /// Seats are free and nobody is queued; reserve directly instead of queueing.
    SeatsAvailable,
    /// The member already holds a seat or a queue entry for this class.
    AlreadyBooked,
    /// Booking changes close when the class starts.
    ChangesClosed,
    /// The studio cancelled the class.
    ClassCancelled,
    /// The booking is no longer in a state this action applies to.
    BookingNotActive,
    /// Attendance opens once the class has started.
    AttendanceNotOpen,
    /// A capacity below the number of confirmed seats.
    CapacityBelowConfirmed {
        confirmed: i64,
    },
    /// Another change to the same class committed first.
    Busy,
    /// A local Europe/Paris time that is skipped or repeated by a DST change.
    AmbiguousLocalTime,
    /// The URL slug is already used.
    SlugTaken,
    /// The account is already linked to another instructor profile.
    AccountAlreadyTeaches,
}

impl AtelierError {
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::EmailTaken => "This email is already registered. Sign in instead.".into(),
            Self::InvalidCredentials => "Email or password is wrong.".into(),
            Self::ClassFull => "This class is full. Join the waiting list and we will book you automatically when a seat opens.".into(),
            Self::SeatsAvailable => "Seats are still available, so there is no queue. Reserve a seat directly.".into(),
            Self::AlreadyBooked => "You already have a place or a queue entry for this class. See My bookings.".into(),
            Self::ChangesClosed => "This class has started. Bookings and changes are closed.".into(),
            Self::ClassCancelled => "The studio cancelled this class. Choose another date.".into(),
            Self::BookingNotActive => "This booking was already closed. Nothing changed.".into(),
            Self::AttendanceNotOpen => "Attendance can be recorded once the class has started.".into(),
            Self::CapacityBelowConfirmed { confirmed } => format!(
                "Capacity cannot go below the {confirmed} confirmed seat(s). Cancel the class or keep a larger capacity."
            ),
            Self::Busy => "Someone else changed this class at the same moment. Please try again.".into(),
            Self::AmbiguousLocalTime => "That Paris local time is skipped or repeated by a daylight-saving change. Pick another time.".into(),
            Self::SlugTaken => "This URL name is already used. Choose another.".into(),
            Self::AccountAlreadyTeaches => "That account already has an instructor profile.".into(),
        }
    }

    fn code(&self) -> &'static str {
        match self {
            Self::EmailTaken => "email_taken",
            Self::InvalidCredentials => "invalid_credentials",
            Self::ClassFull => "class_full",
            Self::SeatsAvailable => "seats_available",
            Self::AlreadyBooked => "already_booked",
            Self::ChangesClosed => "changes_closed",
            Self::ClassCancelled => "class_cancelled",
            Self::BookingNotActive => "booking_not_active",
            Self::AttendanceNotOpen => "attendance_not_open",
            Self::CapacityBelowConfirmed { .. } => "capacity_below_confirmed",
            Self::Busy => "busy",
            Self::AmbiguousLocalTime => "ambiguous_local_time",
            Self::SlugTaken => "slug_taken",
            Self::AccountAlreadyTeaches => "account_already_teaches",
        }
    }
}

impl fmt::Display for AtelierError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for AtelierError {}

impl IntoProblem for AtelierError {
    fn into_problem(&self) -> Problem {
        match self {
            Self::EmailTaken => Problem::unprocessable(self.code(), "Validation failed")
                .with_field_error("email", self.message()),
            Self::InvalidCredentials | Self::AmbiguousLocalTime | Self::SlugTaken => {
                Problem::unprocessable(self.code(), self.message())
            }
            _ => Problem::conflict(self.code(), self.message()),
        }
    }
}

/// Extracts an [`AtelierError`] from a framework error, if that is what it carries.
#[must_use]
pub fn domain_error(err: &topcoat::Error) -> Option<AtelierError> {
    err.downcast_ref::<AtelierError>().cloned()
}
