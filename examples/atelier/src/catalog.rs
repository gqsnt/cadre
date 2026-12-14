//! Read models for the public programme: classes joined with their workshop,
//! instructor and live seat counts.

use std::collections::HashMap;

use cadre::Result;
use jiff::{Timestamp, civil::Date};
use toasty::Executor;

use crate::{
    auth::TaughtSession,
    booking::{Seats, count_seats},
    models::{
        Booking, BookingStatus, ClassSession, Discipline, Instructor, InstructorId, SessionId,
        Workshop, WorkshopId,
    },
    time::local_date,
};

#[derive(Debug, Clone)]
pub struct Listing {
    pub session: ClassSession,
    pub workshop: Workshop,
    pub instructor: Instructor,
    pub seats: Seats,
}

/// Which classes to list.
#[derive(Debug, Clone, Default)]
pub struct ListingFilter {
    pub query: Option<String>,
    pub discipline: Option<Discipline>,
    pub date: Option<Date>,
    pub workshop: Option<WorkshopId>,
    pub instructor: Option<InstructorId>,
    /// Include classes that already started (for rosters and history).
    pub include_past: bool,
    /// Include cancelled classes (shown with a "Cancelled" badge).
    pub include_cancelled: bool,
}

impl ListingFilter {
    fn matches(&self, l: &Listing) -> bool {
        if self.discipline.is_some_and(|d| d != l.workshop.discipline) {
            return false;
        }
        if self
            .date
            .is_some_and(|d| d != local_date(l.session.starts_at))
        {
            return false;
        }
        if self.workshop.is_some_and(|w| w != l.workshop.id) {
            return false;
        }
        if self.instructor.is_some_and(|i| i != l.instructor.id) {
            return false;
        }
        if let Some(q) = self.query.as_deref() {
            let q = q.to_lowercase();
            let hay = format!(
                "{} {} {} {} {}",
                l.workshop.title,
                l.workshop.summary,
                l.instructor.name,
                l.workshop.discipline.label(),
                l.workshop.level.label()
            )
            .to_lowercase();
            if !q.split_whitespace().all(|word| hay.contains(word)) {
                return false;
            }
        }
        true
    }
}

pub async fn instructors_by_id(
    exec: &mut dyn Executor,
) -> Result<HashMap<InstructorId, Instructor>> {
    Ok(Instructor::all()
        .exec(exec)
        .await?
        .into_iter()
        .map(|i| (i.id, i))
        .collect())
}

pub async fn workshops_by_id(exec: &mut dyn Executor) -> Result<HashMap<WorkshopId, Workshop>> {
    Ok(Workshop::all()
        .exec(exec)
        .await?
        .into_iter()
        .map(|w| (w.id, w))
        .collect())
}

/// Classes in start order, joined and filtered.
pub async fn listings(
    exec: &mut dyn Executor,
    now: Timestamp,
    filter: &ListingFilter,
) -> Result<Vec<Listing>> {
    let sessions = if filter.include_past {
        ClassSession::all()
            .order_by(ClassSession::fields().starts_at().asc())
            .exec(exec)
            .await?
    } else {
        ClassSession::filter(ClassSession::fields().starts_at().gt(now))
            .order_by(ClassSession::fields().starts_at().asc())
            .exec(exec)
            .await?
    };
    let workshops = workshops_by_id(exec).await?;
    let instructors = instructors_by_id(exec).await?;
    let mut out = Vec::new();
    for session in sessions {
        if !filter.include_cancelled && session.status == crate::models::SessionStatus::Cancelled {
            continue;
        }
        let (Some(workshop), Some(instructor)) = (
            workshops.get(&session.workshop_id),
            instructors.get(&session.instructor_id),
        ) else {
            continue;
        };
        let listing = Listing {
            seats: Seats::default(),
            workshop: workshop.clone(),
            instructor: instructor.clone(),
            session,
        };
        if filter.matches(&listing) {
            out.push(listing);
        }
    }
    for listing in &mut out {
        listing.seats = seats_for(exec, &listing.session).await?;
    }
    Ok(out)
}

pub async fn seats_for(exec: &mut dyn Executor, session: &ClassSession) -> Result<Seats> {
    let rows = Booking::filter(Booking::fields().session_id().eq(session.id))
        .exec(exec)
        .await?;
    Ok(count_seats(session, &rows))
}

/// Loads a class and the account that teaches it, for authorization.
pub async fn taught_session(
    exec: &mut dyn Executor,
    id: SessionId,
) -> Result<Option<TaughtSession>> {
    let Some(session) = ClassSession::filter(ClassSession::fields().id().eq(id))
        .first()
        .exec(exec)
        .await?
    else {
        return Ok(None);
    };
    let teacher = Instructor::filter(Instructor::fields().id().eq(session.instructor_id))
        .first()
        .exec(exec)
        .await?
        .and_then(|i| i.user_id);
    Ok(Some(TaughtSession { session, teacher }))
}

/// Confirmed and waiting bookings for a class: (confirmed by confirm time, queue in FIFO order).
pub async fn roster(
    exec: &mut dyn Executor,
    session: SessionId,
) -> Result<(Vec<Booking>, Vec<Booking>)> {
    let rows = Booking::filter(Booking::fields().session_id().eq(session))
        .exec(exec)
        .await?;
    let mut confirmed: Vec<Booking> = rows
        .iter()
        .filter(|b| b.status == BookingStatus::Confirmed)
        .cloned()
        .collect();
    confirmed.sort_by_key(|b| (b.confirmed_at, b.id));
    Ok((confirmed, crate::booking::queue_order(rows)))
}
