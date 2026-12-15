//! Member notices, overdue reminders and the lending sweep.
//!
//! Delivery is local: each notice becomes a row in `notifications`, readable on `/loans`.
//! A unique `dedupe_key` per event or per overdue local date makes duplicate job delivery a
//! no-op. Jobs re-read current state, so a reminder that wakes after the return is dropped.

use cadre::{JobError, Result, Tx, data::ToastyErrorExt, prelude::*};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};

use crate::{
    calendar,
    domain::{self, SweepReport},
    models::{
        ItemModel, Location, Notification, Reservation, ReservationEvent, ReservationEventId,
        ReservationId, ReservationStatus,
    },
};

/// Writes a mailbox row unless the same key was already delivered.
pub async fn deliver(
    tx: &mut Tx<'_>,
    reservation: &Reservation,
    dedupe_key: String,
    subject: String,
    body: String,
) -> Result<bool> {
    let existing = Notification::filter(Notification::fields().dedupe_key().eq(dedupe_key.clone()))
        .first()
        .exec(tx)
        .await?;
    if existing.is_some() {
        return Ok(false);
    }
    let now = tx.now_utc();
    match Notification::create()
        .user_id(reservation.member_id)
        .reservation_id(Some(reservation.id))
        .dedupe_key(dedupe_key)
        .subject(subject)
        .body(body)
        .created_at(now)
        .exec(tx)
        .await
    {
        Ok(_) => Ok(true),
        Err(err) if err.is_unique_violation() => Ok(false),
        Err(err) => Err(err.into()),
    }
}

async fn context(
    tx: &mut Tx<'_>,
    reservation: ReservationId,
) -> Result<Option<(Reservation, ItemModel, Location)>> {
    let Some(reservation) = Reservation::filter(Reservation::fields().id().eq(reservation))
        .first()
        .exec(tx)
        .await?
    else {
        return Ok(None);
    };
    let model = ItemModel::filter(ItemModel::fields().id().eq(reservation.model_id))
        .first()
        .exec(tx)
        .await?;
    let location = Location::filter(Location::fields().id().eq(reservation.location_id))
        .first()
        .exec(tx)
        .await?;
    Ok(model.zip(location).map(|(m, l)| (reservation, m, l)))
}

/// A notice about one reservation event: booking, change, attention, pickup, return, expiry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SendNotice {
    pub event_id: ReservationEventId,
}

impl define::Job for SendNotice {
    type Inputs = ();
    const NAME: &'static str = "borrow.send_notice";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(72));

    async fn run(self, cx: &JobCx, _delivery: Delivery, (): ()) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let Some(event) =
            ReservationEvent::filter(ReservationEvent::fields().id().eq(self.event_id))
                .first()
                .exec(&mut tx)
                .await?
        else {
            return Err(JobError::dead_letter("event_not_found").into());
        };
        let Some((reservation, model, location)) = context(&mut tx, event.reservation_id).await?
        else {
            return Err(JobError::dead_letter("reservation_not_found").into());
        };
        // A confirmation for a booking that has since moved on would mislead the member.
        if event.kind == "booked"
            && (reservation.status != ReservationStatus::Booked
                || domain::is_lapsed(&reservation, tx.now_utc()))
        {
            tx.commit().await?;
            return Ok(());
        }
        let subject = match event.kind.as_str() {
            "booked" => format!("Reserved: {} at {}", model.name, location.name),
            "reassigned" => format!("Changed unit: {}", model.name),
            "attention" => format!("Action needed: {}", model.name),
            "collected" => format!("Collected: {}", model.name),
            "returned" => format!("Returned: {}", model.name),
            "expired" => format!("Hold expired: {}", model.name),
            "cancelled" => format!("Cancelled: {}", model.name),
            _ => format!("Update: {}", model.name),
        };
        let mut body = format!(
            "{} Pickup reference {}.",
            event.detail, reservation.pickup_ref
        );
        if event.kind == "booked" {
            body = format!(
                "{} Collect at {} from {} until {}, return before {}. Pickup reference {}.",
                event.detail,
                location.name,
                calendar::fmt_date_str(&reservation.start_date),
                calendar::fmt_instant(reservation.pickup_deadline),
                calendar::fmt_instant(reservation.due_at),
                reservation.pickup_ref,
            );
        }
        deliver(
            &mut tx,
            &reservation,
            format!("event:{}", event.id),
            subject,
            body,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// One reminder per overdue loan per Europe/Paris date.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OverdueReminder {
    pub reservation_id: ReservationId,
    pub local_date: String,
}

impl define::Job for OverdueReminder {
    type Inputs = ();
    const NAME: &'static str = "borrow.overdue_reminder";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(24));

    async fn run(self, cx: &JobCx, _delivery: Delivery, (): ()) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let Some((reservation, model, location)) = context(&mut tx, self.reservation_id).await?
        else {
            return Err(JobError::dead_letter("reservation_not_found").into());
        };
        // Re-read: the item may have come back after this reminder was queued.
        if !domain::is_overdue(&reservation, tx.now_utc()) {
            tx.commit().await?;
            return Ok(());
        }
        deliver(
            &mut tx,
            &reservation,
            format!("overdue:{}:{}", reservation.id, self.local_date),
            format!("Overdue: {}", model.name),
            format!(
                "{} was due back at {} before {}. Please return it so the next borrower can collect. New reservations are paused until then.",
                model.name,
                location.name,
                calendar::fmt_instant(reservation.due_at)
            ),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// Expires lapsed holds, queues overdue reminders and moves displaced bookings.
pub struct LendingSweep {
    notice: Job<SendNotice>,
    reminder: Job<OverdueReminder>,
}

impl LendingSweep {
    /// Runs one sweep in its own transaction. Also used by tests and the operator command.
    pub async fn run_once(
        db: &mut Db,
        notice: &Job<SendNotice>,
        reminder: &Job<OverdueReminder>,
    ) -> Result<SweepReport> {
        let mut tx = db.begin().await?;
        let report = domain::sweep(&mut tx, notice, reminder).await?;
        tx.commit().await?;
        Ok(report)
    }
}

impl define::Routine for LendingSweep {
    type Inputs = (Job<SendNotice>, Job<OverdueReminder>);
    const NAME: &'static str = "borrow.lending_sweep";
    const LEASE: cadre::Lease = cadre::Lease::Exclusive;

    fn boot((notice, reminder): (Job<SendNotice>, Job<OverdueReminder>)) -> Result<Self> {
        Ok(Self { notice, reminder })
    }

    async fn tick(&self, cx: &cadre::RoutineCx, _tick: &mut cadre::Tick<'_>) -> Result<()> {
        let mut db = cx.db();
        Self::run_once(&mut db, &self.notice, &self.reminder).await?;
        Ok(())
    }
}
