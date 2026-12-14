//! Domain error types mapped to Cadre Problem Details.

use std::fmt;

use cadre::prelude::*;
use http::StatusCode;

/// Gazette domain errors rendered cleanly for HTML (with field errors) and problem responses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GazetteError {
    EmailTaken,
    InvalidCredentials,
    SlugTaken,
    InvalidSlug,
    EmptySections,
    VersionConflict,
    InvalidTransition(String),
    AmbiguousScheduleTime(String),
    ScheduleInPast,
    InvalidTimeZone(String),
    PreviewUnavailable,
    CollectionSlugTaken,
}

impl fmt::Display for GazetteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmailTaken => f.write_str("email is already registered"),
            Self::InvalidCredentials => f.write_str("invalid email or password"),
            Self::SlugTaken => f.write_str("story slug is already in use"),
            Self::InvalidSlug => {
                f.write_str("slug must be 2-80 lowercase letters, numbers, or hyphens")
            }
            Self::EmptySections => {
                f.write_str("story must contain at least one section with body text")
            }
            Self::VersionConflict => {
                f.write_str("conflicting editorial update detected; reload the latest revision")
            }
            Self::InvalidTransition(msg) => f.write_str(msg),
            Self::AmbiguousScheduleTime(msg) => f.write_str(msg),
            Self::ScheduleInPast => f.write_str("scheduled publication time must be in the future"),
            Self::InvalidTimeZone(tz) => write!(f, "unsupported time zone: {tz}"),
            Self::PreviewUnavailable => f.write_str("preview link is expired or has been revoked"),
            Self::CollectionSlugTaken => f.write_str("collection slug is already in use"),
        }
    }
}

impl std::error::Error for GazetteError {}

impl IntoProblem for GazetteError {
    fn into_problem(&self) -> Problem {
        match self {
            Self::EmailTaken => Problem::unprocessable("email_taken", "Validation failed")
                .with_field_error("email", "This email is already registered."),
            Self::InvalidCredentials => {
                Problem::unprocessable("invalid_credentials", "Email or password is wrong")
                    .with_detail("Check your email address and password and try again.")
            }
            Self::SlugTaken => Problem::unprocessable("slug_taken", "Validation failed")
                .with_field_error("slug", "A story with this slug already exists."),
            Self::InvalidSlug => Problem::unprocessable("invalid_slug", "Validation failed")
                .with_field_error(
                    "slug",
                    "Use 2 to 80 lowercase letters, digits, or single hyphens.",
                ),
            Self::EmptySections => Problem::unprocessable("empty_sections", "Validation failed")
                .with_field_error(
                    "sections_text",
                    "Write at least one plain-text section with body copy.",
                ),
            Self::VersionConflict => Problem::conflict(
                "editorial_conflict",
                "Conflicting editorial update detected",
            )
            .with_detail(
                "Another writer or editor changed this story while you were working. Reload the page to inspect the newest revision before trying again.",
            ),
            Self::InvalidTransition(detail) => {
                Problem::conflict("invalid_transition", "Editorial action not allowed in current state")
                    .with_detail(detail.clone())
            }
            Self::AmbiguousScheduleTime(detail) => {
                Problem::unprocessable("ambiguous_schedule_time", "Invalid schedule time")
                    .with_field_error("scheduled_local", detail.clone())
            }
            Self::ScheduleInPast => {
                Problem::unprocessable("schedule_in_past", "Invalid schedule time")
                    .with_field_error("scheduled_local", "Scheduled time must be in the future.")
            }
            Self::InvalidTimeZone(tz) => {
                Problem::unprocessable("invalid_timezone", "Invalid time zone")
                    .with_field_error("timezone", format!("Unsupported time zone `{tz}`."))
            }
            Self::PreviewUnavailable => Problem::new(
                StatusCode::GONE,
                "preview_unavailable",
                "Preview link unavailable",
            )
            .with_detail("This private preview link has expired or been revoked by the editorial desk."),
            Self::CollectionSlugTaken => {
                Problem::unprocessable("collection_slug_taken", "Validation failed")
                    .with_field_error("slug", "A collection with this slug already exists.")
            }
        }
    }
}
