//! Seat decisions. Every function here runs inside one primary write transaction:
//! it re-reads the class and the bookings, guards the class row with a
//! version compare-and-set, and enqueues notices in the same transaction.

use cadre::{Job, Result, Tx, data::ToastyErrorExt};
use jiff::Timestamp;
use topcoat::router::error::not_found;

use crate::{
    error::AtelierError,
    jobs::{Notice, SendNotice},
    models::{
        Booking, BookingId, BookingStatus, ClassSession, SessionId, SessionStatus, UserId,
        active_slot,
    },
};

/// Seat counts for one class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Seats {
    pub capacity: i64,
    pub confirmed: i64,
    pub waiting: i64,
}

impl Seats {
    #[must_use]
    pub fn free(self) -> i64 {
        (self.capacity - self.confirmed).max(0)
    }

    /// A walk-in may take a seat only when one is free and nobody is queued.
    #[must_use]
    pub fn open_to_walk_ins(self) -> bool {
        self.free() > 0 && self.waiting == 0
    }
}

pub async fn seats(tx: &mut Tx<'_>, session: &ClassSession) -> Result<Seats> {
    let rows = Booking::filter(Booking::fields().session_id().eq(session.id))
        .exec(tx)
        .await?;
    Ok(count_seats(session, &rows))
}

#[must_use]
pub fn count_seats(session: &ClassSession, rows: &[Booking]) -> Seats {
    let mut seats = Seats {
        capacity: session.capacity,
        ..Seats::default()
    };
    for row in rows.iter().filter(|b| b.session_id == session.id) {
        match row.status {
            BookingStatus::Confirmed => seats.confirmed += 1,
            BookingStatus::Waiting => seats.waiting += 1,
            _ => {}
        }
    }
    seats
}

/// Waiting rows in promotion order: join time, then booking ID.
#[must_use]
pub fn queue_order(mut waiting: Vec<Booking>) -> Vec<Booking> {
    waiting.retain(|b| b.status == BookingStatus::Waiting);
    waiting.sort_by_key(|b| (b.joined_at, b.id));
    waiting
}

pub async fn load_session(tx: &mut Tx<'_>, id: SessionId) -> Result<ClassSession> {
    Ok(ClassSession::filter(ClassSession::fields().id().eq(id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?)
}

/// Bumps the class version only if nobody else changed it since `session` was read.
pub async fn claim_session(tx: &mut Tx<'_>, session: &ClassSession) -> Result<()> {
    let fields = ClassSession::fields();
    let update = ClassSession::filter(fields.id().eq(session.id))
        .filter(fields.version().eq(session.version))
        .filter(fields.status().eq(SessionStatus::Scheduled))
        .update()
        .version(session.version + 1);
    if cadre::update_one(tx, update).await? {
        Ok(())
    } else {
        Err(AtelierError::Busy.into())
    }
}

fn ensure_open(session: &ClassSession, now: Timestamp) -> Result<()> {
    if session.status == SessionStatus::Cancelled {
        return Err(AtelierError::ClassCancelled.into());
    }
    if now >= session.starts_at {
        return Err(AtelierError::ChangesClosed.into());
    }
    Ok(())
}

async fn ensure_no_active_booking(
    tx: &mut Tx<'_>,
    session_id: SessionId,
    user_id: UserId,
) -> Result<()> {
    let existing = Booking::filter(
        Booking::fields()
            .active_slot()
            .eq(active_slot(session_id, user_id)),
    )
    .first()
    .exec(tx)
    .await?;
    if existing.is_some() {
        return Err(AtelierError::AlreadyBooked.into());
    }
    Ok(())
}

async fn insert_booking(
    tx: &mut Tx<'_>,
    session: &ClassSession,
    user_id: UserId,
    status: BookingStatus,
    auto_promote: bool,
    now: Timestamp,
) -> Result<Booking> {
    let created = Booking::create()
        .session_id(session.id)
        .user_id(user_id)
        .status(status)
        .active_slot(Some(active_slot(session.id, user_id)))
        .auto_promote(auto_promote)
        .joined_at(now)
        .confirmed_at((status == BookingStatus::Confirmed).then_some(now))
        .closed_at(None)
        .attended(None)
        .reminder_queued_at(None)
        .exec(tx)
        .await;
    match created {
        Ok(booking) => Ok(booking),
        Err(err) if err.is_unique_violation() => Err(AtelierError::AlreadyBooked.into()),
        Err(err) => Err(err.into()),
    }
}

/// Confirms a seat while one is free and nobody is queued ahead.
pub async fn reserve(
    grant: cadre::Proof<'_, '_, crate::auth::BookSeat>,
    notices: &Job<SendNotice>,
) -> Result<Booking> {
    let (tx, taught, member) = grant.into_parts();
    let session = &taught.session;
    let user_id = member.id;
    let now = tx.now_utc();
    ensure_open(session, now)?;
    ensure_no_active_booking(tx, session.id, user_id).await?;
    if !seats(tx, session).await?.open_to_walk_ins() {
        return Err(AtelierError::ClassFull.into());
    }
    claim_session(tx, session).await?;
    let booking =
        insert_booking(tx, session, user_id, BookingStatus::Confirmed, false, now).await?;
    notices
        .enqueue(tx, SendNotice::new(booking.id, Notice::Confirmed))
        .await?;
    Ok(booking)
}

/// Queues a member who consented to automatic promotion. Only offered when full.
pub async fn join_waitlist(
    grant: cadre::Proof<'_, '_, crate::auth::BookSeat>,
    _: (),
) -> Result<(Booking, usize)> {
    let (tx, taught, member) = grant.into_parts();
    let session = &taught.session;
    let user_id = member.id;
    let now = tx.now_utc();
    ensure_open(session, now)?;
    ensure_no_active_booking(tx, session.id, user_id).await?;
    if seats(tx, session).await?.open_to_walk_ins() {
        return Err(AtelierError::SeatsAvailable.into());
    }
    claim_session(tx, session).await?;
    let booking = insert_booking(tx, session, user_id, BookingStatus::Waiting, true, now).await?;
    let position = queue_position(tx, &booking).await?.unwrap_or(1);
    Ok((booking, position))
}

/// 1-based queue position of a waiting booking.
pub async fn queue_position(tx: &mut Tx<'_>, booking: &Booking) -> Result<Option<usize>> {
    let waiting = Booking::filter(Booking::fields().session_id().eq(booking.session_id))
        .filter(Booking::fields().status().eq(BookingStatus::Waiting))
        .exec(tx)
        .await?;
    Ok(queue_order(waiting)
        .iter()
        .position(|b| b.id == booking.id)
        .map(|p| p + 1))
}

/// Moves waiting members into free seats in FIFO order (join time, then ID).
pub async fn promote_waiting(
    tx: &mut Tx<'_>,
    notices: &Job<SendNotice>,
    session_id: SessionId,
) -> Result<Vec<BookingId>> {
    let now = tx.now_utc();
    let session = load_session(tx, session_id).await?;
    if session.status != SessionStatus::Scheduled || now >= session.starts_at {
        return Ok(Vec::new());
    }
    let rows = Booking::filter(Booking::fields().session_id().eq(session.id))
        .exec(tx)
        .await?;
    let free = count_seats(&session, &rows).free();
    let mut promoted = Vec::new();
    for booking in queue_order(rows)
        .into_iter()
        .filter(|b| b.auto_promote)
        .take(usize::try_from(free).unwrap_or(0))
    {
        let fields = Booking::fields();
        let update = Booking::filter(fields.id().eq(booking.id))
            .filter(fields.status().eq(BookingStatus::Waiting))
            .update()
            .status(BookingStatus::Confirmed)
            .confirmed_at(Some(now));
        if cadre::update_one(tx, update).await? {
            notices
                .enqueue(tx, SendNotice::new(booking.id, Notice::Promoted))
                .await?;
            promoted.push(booking.id);
        }
    }
    Ok(promoted)
}

/// Closes an active booking (`Confirmed` -> `Cancelled`, `Waiting` -> `Left`) and
/// promotes the queue. A repeated request finds nothing to close and changes nothing.
pub async fn release(
    grant: cadre::Proof<'_, '_, crate::auth::ChangeOwnBooking>,
    notices: &Job<SendNotice>,
) -> Result<BookingStatus> {
    let (tx, booking, _) = grant.into_parts();
    let now = tx.now_utc();
    let session = load_session(tx, booking.session_id).await?;
    ensure_open(&session, now)?;
    let next = match booking.status {
        BookingStatus::Confirmed => BookingStatus::Cancelled,
        BookingStatus::Waiting => BookingStatus::Left,
        _ => return Err(AtelierError::BookingNotActive.into()),
    };
    claim_session(tx, &session).await?;
    let fields = Booking::fields();
    let update = Booking::filter(fields.id().eq(booking.id))
        .filter(fields.status().eq(booking.status))
        .update()
        .status(next)
        .active_slot(None)
        .closed_at(Some(now));
    if !cadre::update_one(tx, update).await? {
        return Err(AtelierError::BookingNotActive.into());
    }
    if next == BookingStatus::Cancelled {
        promote_waiting(tx, notices, session.id).await?;
    }
    Ok(next)
}

/// Changes capacity (never below confirmed seats) and promotes the queue into new seats.
pub async fn change_capacity(
    tx: &mut Tx<'_>,
    notices: &Job<SendNotice>,
    session: &ClassSession,
    capacity: i64,
) -> Result<Vec<BookingId>> {
    let now = tx.now_utc();
    ensure_open(session, now)?;
    let current = seats(tx, session).await?;
    if capacity < current.confirmed {
        return Err(AtelierError::CapacityBelowConfirmed {
            confirmed: current.confirmed,
        }
        .into());
    }
    let fields = ClassSession::fields();
    let update = ClassSession::filter(fields.id().eq(session.id))
        .filter(fields.version().eq(session.version))
        .filter(fields.status().eq(SessionStatus::Scheduled))
        .update()
        .capacity(capacity)
        .version(session.version + 1);
    if !cadre::update_one(tx, update).await? {
        return Err(AtelierError::Busy.into());
    }
    promote_waiting(tx, notices, session.id).await
}

/// Cancels the class: confirmed and waiting rows close together, nobody is promoted,
/// and everyone affected is informed.
pub async fn cancel_class(
    grant: cadre::Proof<'_, '_, crate::auth::CancelClass>,
    (notices, reason): (&Job<SendNotice>, &str),
) -> Result<usize> {
    let (tx, taught, _) = grant.into_parts();
    let session = &taught.session;
    let now = tx.now_utc();
    ensure_open(session, now)?;
    let fields = ClassSession::fields();
    let update = ClassSession::filter(fields.id().eq(session.id))
        .filter(fields.version().eq(session.version))
        .filter(fields.status().eq(SessionStatus::Scheduled))
        .update()
        .status(SessionStatus::Cancelled)
        .cancel_reason(Some(reason.to_owned()))
        .version(session.version + 1);
    if !cadre::update_one(tx, update).await? {
        return Err(AtelierError::Busy.into());
    }
    let rows = Booking::filter(Booking::fields().session_id().eq(session.id))
        .exec(tx)
        .await?;
    let mut informed = 0;
    for booking in rows.into_iter().filter(|b| b.status.is_active()) {
        let fields = Booking::fields();
        let update = Booking::filter(fields.id().eq(booking.id))
            .filter(fields.status().eq(booking.status))
            .update()
            .status(BookingStatus::ClassCancelled)
            .active_slot(None)
            .closed_at(Some(now));
        if cadre::update_one(tx, update).await? {
            notices
                .enqueue(tx, SendNotice::new(booking.id, Notice::ClassCancelled))
                .await?;
            informed += 1;
        }
    }
    Ok(informed)
}

/// Records attendance for a confirmed seat, only once the class has started.
pub async fn record_attendance(
    grant: cadre::Proof<'_, '_, crate::auth::RecordAttendance>,
    (booking_id, attended): (BookingId, bool),
) -> Result<()> {
    let (tx, taught, _) = grant.into_parts();
    let session = &taught.session;
    let now = tx.now_utc();
    if session.status != SessionStatus::Scheduled {
        return Err(AtelierError::ClassCancelled.into());
    }
    if now < session.starts_at {
        return Err(AtelierError::AttendanceNotOpen.into());
    }
    let fields = Booking::fields();
    let update = Booking::filter(fields.id().eq(booking_id))
        .filter(fields.session_id().eq(session.id))
        .filter(fields.status().eq(BookingStatus::Confirmed))
        .update()
        .attended(Some(attended));
    if cadre::update_one(tx, update).await? {
        Ok(())
    } else {
        Err(not_found().into())
    }
}
