//! Outbox notices delivered to the local mailbox, and the reminder sweep.
//!
//! The "mail provider" is the `mailbox_messages` table: delivery inserts one row
//! keyed by a stable operation ID (`{notice}:{booking}`), so duplicate delivery
//! is a no-op. Every notice re-reads the booking before delivering.

use cadre::{
    Cursor, Delivery, Job, JobCx, JobError, Lease, MissedTickPolicy, Result, RoutineCx, Tick,
    data::ToastyErrorExt, define,
};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use toasty::Executor;

use crate::{
    models::{
        Booking, BookingId, BookingStatus, ClassSession, Instructor, MailboxMessage, SessionStatus,
        User, Workshop,
    },
    time::{local_day_time, local_range},
};

/// Reminders go out for classes starting within this window.
pub const REMINDER_WINDOW: SignedDuration = SignedDuration::from_hours(24);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Notice {
    Confirmed,
    Promoted,
    ClassCancelled,
    Reminder,
}

impl Notice {
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Promoted => "promoted",
            Self::ClassCancelled => "class-cancelled",
            Self::Reminder => "reminder",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendNotice {
    pub booking_id: BookingId,
    pub notice: Notice,
}

impl SendNotice {
    #[must_use]
    pub fn new(booking_id: BookingId, notice: Notice) -> Self {
        Self { booking_id, notice }
    }

    #[must_use]
    pub fn delivery_key(&self) -> String {
        format!("{}:{}", self.notice.key(), self.booking_id)
    }
}

/// What a notice job did. Exposed for tests and operator diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeOutcome {
    Delivered,
    AlreadyDelivered,
    /// The booking or class changed since the notice was queued.
    Stale,
}

impl define::Job for SendNotice {
    type Inputs = ();
    const NAME: &'static str = "atelier.send_notice";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(48));

    async fn run(self, cx: &JobCx, delivery: Delivery, (): Self::Inputs) -> Result<()> {
        delivery.ensure_before_deadline(cx)?;
        let mut db = cx.db();
        deliver_notice(&mut db, &self, cx.now_utc()).await?;
        Ok(())
    }
}

/// Re-reads current state and writes the mailbox message if it still applies.
pub async fn deliver_notice(
    exec: &mut dyn Executor,
    notice: &SendNotice,
    now: Timestamp,
) -> Result<NoticeOutcome> {
    let booking = Booking::filter(Booking::fields().id().eq(notice.booking_id))
        .first()
        .exec(exec)
        .await?
        .ok_or_else(|| JobError::dead_letter("booking_not_found"))?;
    let session = ClassSession::filter(ClassSession::fields().id().eq(booking.session_id))
        .first()
        .exec(exec)
        .await?
        .ok_or_else(|| JobError::dead_letter("session_not_found"))?;
    let still_applies = match notice.notice {
        Notice::Confirmed | Notice::Promoted => {
            booking.status == BookingStatus::Confirmed && session.status == SessionStatus::Scheduled
        }
        Notice::ClassCancelled => booking.status == BookingStatus::ClassCancelled,
        Notice::Reminder => {
            booking.status == BookingStatus::Confirmed
                && session.status == SessionStatus::Scheduled
                && now < session.starts_at
        }
    };
    if !still_applies {
        return Ok(NoticeOutcome::Stale);
    }
    let user = User::filter(User::fields().id().eq(booking.user_id))
        .first()
        .exec(exec)
        .await?
        .ok_or_else(|| JobError::dead_letter("user_not_found"))?;
    let workshop = Workshop::filter(Workshop::fields().id().eq(session.workshop_id))
        .first()
        .exec(exec)
        .await?
        .ok_or_else(|| JobError::dead_letter("workshop_not_found"))?;
    let instructor = Instructor::filter(Instructor::fields().id().eq(session.instructor_id))
        .first()
        .exec(exec)
        .await?
        .map_or_else(|| "the studio".to_owned(), |i| i.name);
    let when = local_range(session.starts_at, session.ends_at);
    let (subject, body) = match notice.notice {
        Notice::Confirmed => (
            format!(
                "Booked: {} on {}",
                workshop.title,
                local_day_time(session.starts_at)
            ),
            format!(
                "Hello {},\n\nYour seat is confirmed for {} with {}.\nWhen: {}\nWhere: {}\nBring: {}\n\nIf plans change, cancel from My bookings so someone on the waiting list gets your seat.",
                user.name, workshop.title, instructor, when, workshop.location, workshop.materials
            ),
        ),
        Notice::Promoted => (
            format!("A seat opened: you are booked for {}", workshop.title),
            format!(
                "Hello {},\n\nA seat opened and, as you asked, we booked it for you automatically.\n{} with {}\nWhen: {}\nWhere: {}\n\nCan't make it any more? Cancel from My bookings so the next person is promoted.",
                user.name, workshop.title, instructor, when, workshop.location
            ),
        ),
        Notice::ClassCancelled => (
            format!(
                "Cancelled: {} on {}",
                workshop.title,
                local_day_time(session.starts_at)
            ),
            format!(
                "Hello {},\n\nWe are sorry: {} ({}) has been cancelled by the studio.\nReason: {}\n\nYour place has been released; nothing else is needed from you. Other dates are on the programme.",
                user.name,
                workshop.title,
                when,
                session.cancel_reason.as_deref().unwrap_or("not given")
            ),
        ),
        Notice::Reminder => (
            format!(
                "Reminder: {} on {}",
                workshop.title,
                local_day_time(session.starts_at)
            ),
            format!(
                "Hello {},\n\nA reminder that {} with {} starts soon.\nWhen: {}\nWhere: {}\nAccess: {}\nBring: {}",
                user.name,
                workshop.title,
                instructor,
                when,
                workshop.location,
                workshop.access,
                workshop.materials
            ),
        ),
    };
    let created = MailboxMessage::create()
        .user_id(user.id)
        .delivery_key(notice.delivery_key())
        .recipient(user.email)
        .subject(subject)
        .body(body)
        .sent_at(now)
        .exec(exec)
        .await;
    match created {
        Ok(_) => Ok(NoticeOutcome::Delivered),
        Err(err) if err.is_unique_violation() => Ok(NoticeOutcome::AlreadyDelivered),
        Err(err) => Err(err.into()),
    }
}

/// Finds confirmed bookings starting within 24 hours that have not had a reminder
/// queued, marks them, and enqueues one reminder each in the same transaction.
pub struct ReminderSweep(Job<SendNotice>);

impl define::Routine for ReminderSweep {
    type Inputs = Job<SendNotice>;
    const NAME: &'static str = "atelier.reminder_sweep";
    const LEASE: Lease = Lease::Exclusive;
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::RunLatest);

    fn boot(jobs: Self::Inputs) -> Result<Self> {
        Ok(Self(jobs))
    }

    async fn tick(&self, _: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        tick.atomic(async |tx| {
            let now = tx.now_utc();
            let horizon = now.checked_add(REMINDER_WINDOW)?;
            let due =
                ClassSession::filter(ClassSession::fields().status().eq(SessionStatus::Scheduled))
                    .filter(ClassSession::fields().starts_at().gt(now))
                    .filter(ClassSession::fields().starts_at().le(horizon))
                    .exec(&mut *tx)
                    .await?;
            for session in due {
                let bookings = Booking::filter(Booking::fields().session_id().eq(session.id))
                    .filter(Booking::fields().status().eq(BookingStatus::Confirmed))
                    .exec(&mut *tx)
                    .await?;
                for booking in bookings
                    .into_iter()
                    .filter(|b| b.reminder_queued_at.is_none())
                {
                    let fields = Booking::fields();
                    let mark = Booking::filter(fields.id().eq(booking.id))
                        .filter(fields.status().eq(BookingStatus::Confirmed))
                        .filter(fields.reminder_queued_at().is_none())
                        .update()
                        .reminder_queued_at(Some(now));
                    if cadre::update_one(&mut *tx, mark).await? {
                        self.0
                            .enqueue(&mut *tx, SendNotice::new(booking.id, Notice::Reminder))
                            .await?;
                    }
                }
            }
            Ok(())
        })
        .await
    }
}
