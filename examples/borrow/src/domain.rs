//! Lending rules shared by handlers, jobs and the sweep routine.
//!
//! Every effectful function takes the caller's primary write transaction, so assignment,
//! history, conditional writes and job enqueues commit or roll back together.

use cadre::{Error, Result, Tx, data::ToastyErrorExt, prelude::Job};
use jiff::{Timestamp, civil::Date};
use toasty::Executor;

use crate::{
    calendar::{self, Window, add_days, overlaps, parse_date},
    jobs::{OverdueReminder, SendNotice},
    models::{
        Condition, ConditionRecord, ItemModelId, Loan, LoanId, LocationId, Maintenance,
        MaintenanceKind, MaintenanceStatus, OverdueMark, Reservation, ReservationEvent,
        ReservationId, ReservationStatus, Unit, UnitId, User, UserId,
    },
};

/// Why a unit is blocked on some dates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Reserved,
    OnLoan,
    Overdue,
    Maintenance,
}

#[derive(Debug, Clone, Copy)]
pub struct Block {
    pub start: Date,
    /// Exclusive. `None` means open-ended (an unfinished repair).
    pub end: Option<Date>,
    pub kind: BlockKind,
    pub reservation_id: Option<ReservationId>,
}

/// A booking whose pickup window closed without a collection.
#[must_use]
pub fn is_lapsed(reservation: &Reservation, now: Timestamp) -> bool {
    reservation.status.is_open() && now >= reservation.pickup_deadline
}

#[must_use]
pub fn is_overdue(reservation: &Reservation, now: Timestamp) -> bool {
    reservation.status == ReservationStatus::Collected && now >= reservation.due_at
}

fn date_of(value: &str) -> Result<Date> {
    parse_date(value).ok_or_else(|| Error::msg(format!("stored date {value:?} is invalid")))
}

fn next_version(version: i64) -> Result<i64> {
    version
        .checked_add(1)
        .ok_or_else(|| Error::msg("version overflow"))
}

/// All date ranges on which `unit` cannot start a new booking.
pub async fn unit_blocks(
    exec: &mut dyn Executor,
    unit: UnitId,
    now: Timestamp,
    exclude: Option<ReservationId>,
) -> Result<Vec<Block>> {
    let today = calendar::today(now);
    let mut blocks = Vec::new();
    let reservations = Reservation::filter(Reservation::fields().unit_id().eq(Some(unit)))
        .exec(exec)
        .await?;
    for r in reservations {
        if Some(r.id) == exclude {
            continue;
        }
        let start = date_of(&r.start_date)?;
        let end = date_of(&r.end_date)?;
        match r.status {
            ReservationStatus::Booked if !is_lapsed(&r, now) => blocks.push(Block {
                start,
                end: Some(end),
                kind: BlockKind::Reserved,
                reservation_id: Some(r.id),
            }),
            ReservationStatus::Collected => {
                // An unreturned loan holds the unit at least through today.
                let overdue = is_overdue(&r, now);
                let end = if overdue {
                    end.max(add_days(today, 1))
                } else {
                    end
                };
                blocks.push(Block {
                    start,
                    end: Some(end),
                    kind: if overdue {
                        BlockKind::Overdue
                    } else {
                        BlockKind::OnLoan
                    },
                    reservation_id: Some(r.id),
                });
            }
            _ => {}
        }
    }
    let windows = Maintenance::filter(Maintenance::fields().unit_id().eq(unit))
        .filter(Maintenance::fields().status().eq(MaintenanceStatus::Open))
        .exec(exec)
        .await?;
    for m in windows {
        blocks.push(Block {
            start: date_of(&m.start_date)?,
            end: m.end_date.as_deref().map(date_of).transpose()?,
            kind: BlockKind::Maintenance,
            reservation_id: None,
        });
    }
    Ok(blocks)
}

/// Whether `unit` can serve `[start, end)` given its condition and blocks.
pub async fn unit_fits(
    exec: &mut dyn Executor,
    unit: &Unit,
    start: Date,
    end: Date,
    now: Timestamp,
    exclude: Option<ReservationId>,
) -> Result<bool> {
    if unit.condition != Condition::Good {
        return Ok(false);
    }
    let blocks = unit_blocks(exec, unit.id, now, exclude).await?;
    Ok(!blocks.iter().any(|b| overlaps(start, end, b.start, b.end)))
}

/// Units of a model at one desk, in stable assignment order.
pub async fn desk_units(
    exec: &mut dyn Executor,
    model: ItemModelId,
    location: LocationId,
) -> Result<Vec<Unit>> {
    Ok(Unit::filter(Unit::fields().model_id().eq(model))
        .filter(Unit::fields().location_id().eq(location))
        .order_by(Unit::fields().id().asc())
        .exec(exec)
        .await?)
}

/// First eligible unit in stable (ID) order.
pub async fn pick_unit(
    exec: &mut dyn Executor,
    model: ItemModelId,
    location: LocationId,
    start: Date,
    end: Date,
    now: Timestamp,
    exclude: Option<ReservationId>,
) -> Result<Option<Unit>> {
    for unit in desk_units(exec, model, location).await? {
        if unit_fits(exec, &unit, start, end, now, exclude).await? {
            return Ok(Some(unit));
        }
    }
    Ok(None)
}

/// Daily availability of one model at one desk for the strip on the item page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayCell {
    pub date: Date,
    pub free: usize,
    pub total: usize,
    pub in_maintenance: usize,
    pub closed: bool,
}

pub async fn availability_strip(
    exec: &mut dyn Executor,
    model: ItemModelId,
    location: LocationId,
    from: Date,
    days: i64,
    now: Timestamp,
) -> Result<Vec<DayCell>> {
    let units = desk_units(exec, model, location).await?;
    let mut per_unit = Vec::with_capacity(units.len());
    for unit in &units {
        let blocks = if unit.condition == Condition::Good {
            unit_blocks(exec, unit.id, now, None).await?
        } else {
            Vec::new()
        };
        per_unit.push((unit.condition, blocks));
    }
    let today = calendar::today(now);
    let closed_today = calendar::pickup_deadline(today).is_ok_and(|deadline| now >= deadline);
    let mut cells = Vec::new();
    for offset in 0..days {
        let date = add_days(from, offset);
        let next = add_days(date, 1);
        let mut free = 0;
        let mut in_maintenance = 0;
        for (condition, blocks) in &per_unit {
            if *condition != Condition::Good {
                in_maintenance += 1;
                continue;
            }
            let hit = blocks.iter().find(|b| overlaps(date, next, b.start, b.end));
            match hit {
                None => free += 1,
                Some(b) if b.kind == BlockKind::Maintenance => in_maintenance += 1,
                Some(_) => {}
            }
        }
        cells.push(DayCell {
            date,
            free,
            total: units.len(),
            in_maintenance,
            closed: date < today || (date == today && closed_today),
        });
    }
    Ok(cells)
}

/// Appends a history event and, when `notice` is given, queues a member notice in the same
/// transaction.
pub async fn record_event(
    tx: &mut Tx<'_>,
    notice: Option<&Job<SendNotice>>,
    reservation: ReservationId,
    actor: Option<UserId>,
    kind: &str,
    detail: String,
) -> Result<ReservationEvent> {
    let now = tx.now_utc();
    let event = ReservationEvent::create()
        .reservation_id(reservation)
        .actor_id(actor)
        .kind(kind)
        .detail(detail)
        .created_at(now)
        .exec(tx)
        .await?;
    if let Some(job) = notice {
        job.enqueue(tx, SendNotice { event_id: event.id }).await?;
    }
    Ok(event)
}

async fn bump_unit(tx: &mut Tx<'_>, unit: &Unit) -> Result<bool> {
    let update = Unit::filter(Unit::fields().id().eq(unit.id))
        .filter(Unit::fields().version().eq(unit.version))
        .update()
        .version(next_version(unit.version)?);
    cadre::update_one(tx, update).await
}

async fn set_reservation(
    tx: &mut Tx<'_>,
    current: &Reservation,
    status: ReservationStatus,
    unit: Option<UnitId>,
    note: &str,
) -> Result<bool> {
    let now = tx.now_utc();
    let update = Reservation::filter(Reservation::fields().id().eq(current.id))
        .filter(Reservation::fields().version().eq(current.version))
        .filter(Reservation::fields().status().eq(current.status))
        .update()
        .status(status)
        .unit_id(unit)
        .note(note)
        .version(next_version(current.version)?)
        .updated_at(now);
    cadre::update_one(tx, update).await
}

fn pickup_ref() -> Result<String> {
    const ALPHABET: &[u8] = b"ACDEFGHJKMNPQRTUVWXY34679";
    let mut bytes = [0_u8; 6];
    getrandom::fill(&mut bytes).map_err(|e| Error::msg(format!("random source: {e}")))?;
    let code: String = bytes
        .iter()
        .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
        .collect();
    Ok(format!("BR-{}-{}", &code[..3], &code[3..]))
}

/// A random member reference such as `M-48213`.
pub fn member_ref() -> Result<String> {
    let mut bytes = [0_u8; 4];
    getrandom::fill(&mut bytes).map_err(|e| Error::msg(format!("random source: {e}")))?;
    Ok(format!("M-{:06}", u32::from_le_bytes(bytes) % 1_000_000))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReserveRefusal {
    /// The member must return an overdue item first.
    Overdue { model: String },
    /// Every unit at the desk is taken, broken or in maintenance for those dates.
    NoUnit,
    /// Another booking took the unit between the check and the write.
    Contended,
}

/// Assigns the first eligible unit and books it.
pub async fn reserve(
    tx: &mut Tx<'_>,
    notice: &Job<SendNotice>,
    member: &User,
    model: ItemModelId,
    location: LocationId,
    window: Window,
) -> Result<std::result::Result<Reservation, ReserveRefusal>> {
    let now = tx.now_utc();
    let loans = Reservation::filter(Reservation::fields().member_id().eq(member.id))
        .filter(
            Reservation::fields()
                .status()
                .eq(ReservationStatus::Collected),
        )
        .exec(tx)
        .await?;
    if let Some(overdue) = loans.iter().find(|r| is_overdue(r, now)) {
        let model = crate::models::ItemModel::filter(
            crate::models::ItemModel::fields().id().eq(overdue.model_id),
        )
        .first()
        .exec(tx)
        .await?
        .map_or_else(|| "an item".to_owned(), |m| m.name);
        return Ok(Err(ReserveRefusal::Overdue { model }));
    }
    let Some(unit) = pick_unit(tx, model, location, window.start, window.end, now, None).await?
    else {
        return Ok(Err(ReserveRefusal::NoUnit));
    };
    if !bump_unit(tx, &unit).await? {
        return Ok(Err(ReserveRefusal::Contended));
    }
    let reservation = match Reservation::create()
        .member_id(member.id)
        .model_id(model)
        .location_id(location)
        .unit_id(Some(unit.id))
        .start_date(window.start.to_string())
        .end_date(window.end.to_string())
        .pickup_deadline(window.pickup_deadline)
        .due_at(window.due_at)
        .pickup_ref(pickup_ref()?)
        .status(ReservationStatus::Booked)
        .note("")
        .version(1)
        .created_at(now)
        .updated_at(now)
        .exec(tx)
        .await
    {
        Ok(reservation) => reservation,
        Err(err) if err.is_unique_violation() => return Ok(Err(ReserveRefusal::Contended)),
        Err(err) => return Err(err.into()),
    };
    record_event(
        tx,
        Some(notice),
        reservation.id,
        Some(member.id),
        "booked",
        format!("Reserved serial {} for pickup.", unit.serial),
    )
    .await?;
    Ok(Ok(reservation))
}

/// Outcome of moving a reservation off a unit that can no longer serve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reassignment {
    Unchanged,
    Moved { from: Option<String>, to: String },
    Attention,
}

async fn serial_of(exec: &mut dyn Executor, unit: Option<UnitId>) -> Result<Option<String>> {
    let Some(unit) = unit else { return Ok(None) };
    Ok(Unit::filter(Unit::fields().id().eq(unit))
        .first()
        .exec(exec)
        .await?
        .map(|u| u.serial))
}

/// Keeps the reservation on its unit if it still fits, otherwise moves it to another
/// eligible unit at the same desk, otherwise flags it for staff. Never deletes history.
async fn reassign_or_flag(
    tx: &mut Tx<'_>,
    notice: &Job<SendNotice>,
    reservation: &Reservation,
    reason: &str,
    actor: Option<UserId>,
) -> Result<Reassignment> {
    let now = tx.now_utc();
    let start = date_of(&reservation.start_date)?;
    let end = date_of(&reservation.end_date)?;
    if let Some(unit_id) = reservation.unit_id {
        let unit = Unit::filter(Unit::fields().id().eq(unit_id))
            .first()
            .exec(tx)
            .await?;
        if let Some(unit) = unit
            && reservation.status == ReservationStatus::Booked
            && unit_fits(tx, &unit, start, end, now, Some(reservation.id)).await?
        {
            return Ok(Reassignment::Unchanged);
        }
    }
    let from = serial_of(tx, reservation.unit_id).await?;
    let candidate = pick_unit(
        tx,
        reservation.model_id,
        reservation.location_id,
        start,
        end,
        now,
        Some(reservation.id),
    )
    .await?;
    match candidate {
        Some(unit) => {
            if !bump_unit(tx, &unit).await?
                || !set_reservation(
                    tx,
                    reservation,
                    ReservationStatus::Booked,
                    Some(unit.id),
                    "",
                )
                .await?
            {
                return Err(Error::msg("reservation changed during reassignment"));
            }
            let detail = match &from {
                Some(from) => format!("Moved from serial {from} to {}: {reason}", unit.serial),
                None => format!("Assigned serial {}: {reason}", unit.serial),
            };
            record_event(
                tx,
                Some(notice),
                reservation.id,
                actor,
                "reassigned",
                detail,
            )
            .await?;
            Ok(Reassignment::Moved {
                from,
                to: unit.serial,
            })
        }
        None => {
            if reservation.status == ReservationStatus::Attention {
                return Ok(Reassignment::Attention);
            }
            if !set_reservation(tx, reservation, ReservationStatus::Attention, None, reason).await?
            {
                return Err(Error::msg("reservation changed during reassignment"));
            }
            let detail = match &from {
                Some(from) => {
                    format!("Serial {from} unavailable and no replacement free: {reason}")
                }
                None => format!("No unit free: {reason}"),
            };
            record_event(tx, Some(notice), reservation.id, actor, "attention", detail).await?;
            Ok(Reassignment::Attention)
        }
    }
}

/// Rechecks every booking on `unit` after its calendar or condition changed.
pub async fn revalidate_unit(
    tx: &mut Tx<'_>,
    notice: &Job<SendNotice>,
    unit: UnitId,
    reason: &str,
    actor: Option<UserId>,
) -> Result<Vec<(ReservationId, Reassignment)>> {
    let now = tx.now_utc();
    let booked = Reservation::filter(Reservation::fields().unit_id().eq(Some(unit)))
        .filter(Reservation::fields().status().eq(ReservationStatus::Booked))
        .order_by(Reservation::fields().id().asc())
        .exec(tx)
        .await?;
    let mut outcomes = Vec::new();
    for reservation in booked {
        if is_lapsed(&reservation, now) {
            continue;
        }
        let outcome = reassign_or_flag(tx, notice, &reservation, reason, actor).await?;
        if outcome != Reassignment::Unchanged {
            outcomes.push((reservation.id, outcome));
        }
    }
    Ok(outcomes)
}

/// Tries to place reservations that are waiting for staff on a unit again.
pub async fn retry_attention(
    tx: &mut Tx<'_>,
    notice: &Job<SendNotice>,
    model: ItemModelId,
    location: LocationId,
    actor: Option<UserId>,
) -> Result<usize> {
    let now = tx.now_utc();
    let waiting = Reservation::filter(Reservation::fields().model_id().eq(model))
        .filter(Reservation::fields().location_id().eq(location))
        .filter(
            Reservation::fields()
                .status()
                .eq(ReservationStatus::Attention),
        )
        .order_by(Reservation::fields().id().asc())
        .exec(tx)
        .await?;
    let mut placed = 0;
    for reservation in waiting {
        if is_lapsed(&reservation, now) {
            continue;
        }
        if let Reassignment::Moved { .. } =
            reassign_or_flag(tx, notice, &reservation, "a unit became available", actor).await?
        {
            placed += 1;
        }
    }
    Ok(placed)
}

/// Marks one lapsed booking expired. Returns false if it was already handled.
pub async fn expire(
    tx: &mut Tx<'_>,
    notice: &Job<SendNotice>,
    reservation: &Reservation,
) -> Result<bool> {
    if !is_lapsed(reservation, tx.now_utc()) {
        return Ok(false);
    }
    if !set_reservation(
        tx,
        reservation,
        ReservationStatus::Expired,
        reservation.unit_id,
        "not collected by 18:00",
    )
    .await?
    {
        return Ok(false);
    }
    record_event(
        tx,
        Some(notice),
        reservation.id,
        None,
        "expired",
        format!(
            "Not collected by {}. The hold was released.",
            calendar::fmt_instant(reservation.pickup_deadline)
        ),
    )
    .await?;
    Ok(true)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub expired: usize,
    pub reminders: usize,
    pub displaced: usize,
}

/// Expires lapsed holds, queues one overdue reminder per loan per local date and moves
/// bookings off units held by overdue loans.
pub async fn sweep(
    tx: &mut Tx<'_>,
    notice: &Job<SendNotice>,
    reminder: &Job<OverdueReminder>,
) -> Result<SweepReport> {
    let now = tx.now_utc();
    let today = calendar::today(now);
    let mut report = SweepReport::default();
    for status in [ReservationStatus::Booked, ReservationStatus::Attention] {
        let open = Reservation::filter(Reservation::fields().status().eq(status))
            .order_by(Reservation::fields().id().asc())
            .exec(tx)
            .await?;
        for reservation in open {
            if is_lapsed(&reservation, now) && expire(tx, notice, &reservation).await? {
                report.expired += 1;
            }
        }
    }
    let collected = Reservation::filter(
        Reservation::fields()
            .status()
            .eq(ReservationStatus::Collected),
    )
    .order_by(Reservation::fields().id().asc())
    .exec(tx)
    .await?;
    for loan in collected.into_iter().filter(|r| is_overdue(r, now)) {
        let mark = format!("overdue:{}:{today}", loan.id);
        let exists = OverdueMark::filter(OverdueMark::fields().mark().eq(mark.clone()))
            .first()
            .exec(tx)
            .await?
            .is_some();
        if !exists {
            OverdueMark::create()
                .mark(mark)
                .reservation_id(loan.id)
                .created_at(now)
                .exec(tx)
                .await?;
            reminder
                .enqueue(
                    tx,
                    OverdueReminder {
                        reservation_id: loan.id,
                        local_date: today.to_string(),
                    },
                )
                .await?;
            report.reminders += 1;
        }
        if let Some(unit) = loan.unit_id {
            report.displaced +=
                revalidate_unit(tx, notice, unit, "the previous loan is overdue", None)
                    .await?
                    .len();
        }
    }
    Ok(report)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutOutcome {
    Collected { loan: LoanId, serial: String },
    Reconfirm,
    AlreadyCollected,
    NotOpen(ReservationStatus),
    Expired,
    TooEarly(Timestamp),
    WrongMember,
    Attention,
}

/// The assignment the desk actually displayed, before a fresh database read.
pub struct Handover {
    pub reservation: ReservationId,
    pub version: i64,
    pub unit: UnitId,
    pub member_ref: String,
}

pub async fn checkout(
    proof: cadre::Proof<'_, '_, crate::auth::OperateDesk>,
    notice: &Job<SendNotice>,
    seen: Handover,
) -> Result<Option<CheckoutOutcome>> {
    let (tx, location, actor) = proof.into_parts();
    let staff = actor.id;
    let reservation_id = seen.reservation;
    let member_ref = seen.member_ref;
    let now = tx.now_utc();
    let Some(reservation) = Reservation::filter(Reservation::fields().id().eq(reservation_id))
        .filter(Reservation::fields().location_id().eq(location.id))
        .first()
        .exec(tx)
        .await?
    else {
        return Ok(None);
    };
    match reservation.status {
        ReservationStatus::Collected => return Ok(Some(CheckoutOutcome::AlreadyCollected)),
        ReservationStatus::Booked | ReservationStatus::Attention => {}
        other => return Ok(Some(CheckoutOutcome::NotOpen(other))),
    }
    if is_lapsed(&reservation, now) {
        expire(tx, notice, &reservation).await?;
        return Ok(Some(CheckoutOutcome::Expired));
    }
    let opens = calendar::pickup_opens(date_of(&reservation.start_date)?).map_err(Error::msg)?;
    if now < opens {
        return Ok(Some(CheckoutOutcome::TooEarly(opens)));
    }
    let member = User::filter(User::fields().id().eq(reservation.member_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| Error::msg("borrower account missing"))?;
    if !member.member_ref.eq_ignore_ascii_case(member_ref.trim()) {
        return Ok(Some(CheckoutOutcome::WrongMember));
    }
    if reservation.version != seen.version || reservation.unit_id != Some(seen.unit) {
        return Ok(Some(CheckoutOutcome::Reconfirm));
    }
    // A replacement is a valid assignment, but needs a new handover.
    match reassign_or_flag(
        tx,
        notice,
        &reservation,
        "assigned unit not ready at pickup",
        Some(staff),
    )
    .await?
    {
        Reassignment::Unchanged => {}
        Reassignment::Moved { .. } => return Ok(Some(CheckoutOutcome::Reconfirm)),
        Reassignment::Attention => return Ok(Some(CheckoutOutcome::Attention)),
    }
    let unit_id = seen.unit;
    let unit = Unit::filter(Unit::fields().id().eq(unit_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| Error::msg("unit missing"))?;
    let still_out = Loan::filter(Loan::fields().unit_id().eq(unit.id))
        .exec(tx)
        .await?
        .into_iter()
        .any(|loan| loan.returned_at.is_none());
    if still_out || unit.condition != Condition::Good {
        return Err(Error::msg(
            "refusing to check out a unit that is still on loan",
        ));
    }
    if !set_reservation(
        tx,
        &reservation,
        ReservationStatus::Collected,
        Some(unit.id),
        "",
    )
    .await?
        || !bump_unit(tx, &unit).await?
    {
        return Ok(Some(CheckoutOutcome::AlreadyCollected));
    }
    let loan = match Loan::create()
        .reservation_id(reservation.id)
        .unit_id(unit.id)
        .member_id(reservation.member_id)
        .location_id(location.id)
        .due_at(reservation.due_at)
        .checked_out_at(now)
        .checked_out_by(staff)
        .returned_at(None)
        .returned_by(None)
        .return_condition(None)
        .exec(tx)
        .await
    {
        Ok(loan) => loan,
        Err(err) if err.is_unique_violation() => {
            return Ok(Some(CheckoutOutcome::AlreadyCollected));
        }
        Err(err) => return Err(err.into()),
    };
    ConditionRecord::create()
        .unit_id(unit.id)
        .loan_id(Some(loan.id))
        .event("checked out")
        .condition(Condition::Good)
        .note(format!("Pickup {}", reservation.pickup_ref))
        .staff_id(staff)
        .created_at(now)
        .exec(tx)
        .await?;
    record_event(
        tx,
        Some(notice),
        reservation.id,
        Some(staff),
        "collected",
        format!(
            "Collected serial {} at {}. Due back before {}.",
            unit.serial,
            location.name,
            calendar::fmt_instant(reservation.due_at)
        ),
    )
    .await?;
    Ok(Some(CheckoutOutcome::Collected {
        loan: loan.id,
        serial: unit.serial,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReturnOutcome {
    Returned {
        serial: String,
        late: bool,
        damaged: bool,
        displaced: Vec<(ReservationId, Reassignment)>,
    },
    AlreadyReturned(Timestamp),
}

/// Records a return with its condition. A duplicate submission changes nothing.
pub async fn return_loan(
    proof: cadre::Proof<'_, '_, crate::auth::OperateDesk>,
    notice: &Job<SendNotice>,
    loan_id: LoanId,
    condition: Condition,
    note: &str,
) -> Result<Option<ReturnOutcome>> {
    let (tx, location, actor) = proof.into_parts();
    let staff = actor.id;
    let now = tx.now_utc();
    let Some(loan) = Loan::filter(Loan::fields().id().eq(loan_id))
        .filter(Loan::fields().location_id().eq(location.id))
        .first()
        .exec(tx)
        .await?
    else {
        return Ok(None);
    };
    if let Some(at) = loan.returned_at {
        return Ok(Some(ReturnOutcome::AlreadyReturned(at)));
    }
    let reservation = Reservation::filter(Reservation::fields().id().eq(loan.reservation_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| Error::msg("loan without reservation"))?;
    if reservation.status != ReservationStatus::Collected
        || !set_reservation(
            tx,
            &reservation,
            ReservationStatus::Returned,
            reservation.unit_id,
            "",
        )
        .await?
    {
        return Ok(Some(ReturnOutcome::AlreadyReturned(now)));
    }
    Loan::filter(Loan::fields().id().eq(loan.id))
        .update()
        .returned_at(Some(now))
        .returned_by(Some(staff))
        .return_condition(Some(condition))
        .exec(tx)
        .await?;
    let unit = Unit::filter(Unit::fields().id().eq(loan.unit_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| Error::msg("unit missing"))?;
    let late = now > loan.due_at;
    let damaged = condition == Condition::Damaged;
    let note = note.trim();
    ConditionRecord::create()
        .unit_id(unit.id)
        .loan_id(Some(loan.id))
        .event(if damaged {
            "returned damaged"
        } else {
            "returned"
        })
        .condition(condition)
        .note(note)
        .staff_id(staff)
        .created_at(now)
        .exec(tx)
        .await?;
    let mut displaced = Vec::new();
    if damaged {
        let update = Unit::filter(Unit::fields().id().eq(unit.id))
            .filter(Unit::fields().version().eq(unit.version))
            .update()
            .condition(Condition::Damaged)
            .version(next_version(unit.version)?);
        if !cadre::update_one(tx, update).await? {
            return Err(Error::msg("unit changed during return"));
        }
        Maintenance::create()
            .unit_id(unit.id)
            .location_id(location.id)
            .kind(MaintenanceKind::Repair)
            .status(MaintenanceStatus::Open)
            .start_date(calendar::today(now).to_string())
            .end_date(None)
            .reason(if note.is_empty() {
                "Damage reported on return".to_owned()
            } else {
                note.to_owned()
            })
            .opened_by(staff)
            .closed_by(None)
            .closed_at(None)
            .created_at(now)
            .exec(tx)
            .await?;
        displaced = revalidate_unit(
            tx,
            notice,
            unit.id,
            &format!("serial {} was returned damaged", unit.serial),
            Some(staff),
        )
        .await?;
    } else {
        retry_attention(tx, notice, unit.model_id, location.id, Some(staff)).await?;
    }
    let mut detail = format!("Returned serial {} at {}", unit.serial, location.name);
    if late {
        detail.push_str(" after the due time");
    }
    if damaged {
        detail.push_str(", damage reported");
    }
    detail.push('.');
    record_event(
        tx,
        Some(notice),
        reservation.id,
        Some(staff),
        "returned",
        detail,
    )
    .await?;
    Ok(Some(ReturnOutcome::Returned {
        serial: unit.serial,
        late,
        damaged,
        displaced,
    }))
}

/// Cancels an open reservation under a live `CancelReservation` proof.
pub async fn cancel(
    hold: cadre::Proof<'_, '_, crate::auth::CancelReservation>,
    notice: &Job<SendNotice>,
) -> Result<bool> {
    let (tx, reservation, member) = hold.into_parts();
    if !set_reservation(
        tx,
        &reservation,
        ReservationStatus::Cancelled,
        reservation.unit_id,
        "cancelled by member",
    )
    .await?
    {
        return Ok(false);
    }
    record_event(
        tx,
        Some(notice),
        reservation.id,
        Some(member.id),
        "cancelled",
        "Cancelled by the member before pickup.".to_owned(),
    )
    .await?;
    if let Some(unit) = reservation.unit_id {
        let unit = Unit::filter(Unit::fields().id().eq(unit))
            .first()
            .exec(tx)
            .await?;
        if let Some(unit) = unit {
            retry_attention(tx, notice, unit.model_id, unit.location_id, None).await?;
        }
    }
    Ok(true)
}

pub async fn retry_assignment(
    proof: cadre::Proof<'_, '_, crate::auth::OperateDesk>,
    notice: &Job<SendNotice>,
    reservation: &Reservation,
) -> Result<Reassignment> {
    let (tx, location, actor) = proof.into_parts();
    if reservation.location_id != location.id {
        return Err(topcoat::router::error::not_found().into());
    }
    reassign_or_flag(
        tx,
        notice,
        reservation,
        "staff retried the assignment",
        Some(actor.id),
    )
    .await
}

/// Staff cancels a reservation that could not be placed. History stays.
pub async fn staff_cancel(
    proof: cadre::Proof<'_, '_, crate::auth::OperateDesk>,
    notice: &Job<SendNotice>,
    reservation: &Reservation,
    note: &str,
) -> Result<bool> {
    let (tx, location, actor) = proof.into_parts();
    let staff = actor.id;
    if reservation.location_id != location.id {
        return Err(topcoat::router::error::not_found().into());
    }
    if !reservation.status.is_open()
        || !set_reservation(
            tx,
            reservation,
            ReservationStatus::Cancelled,
            reservation.unit_id,
            note,
        )
        .await?
    {
        return Ok(false);
    }
    record_event(
        tx,
        Some(notice),
        reservation.id,
        Some(staff),
        "cancelled",
        format!("Cancelled by desk staff: {note}"),
    )
    .await?;
    Ok(true)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaintenanceRefusal {
    OnLoanUntil(Timestamp),
    UnitNotGood,
}

/// Blocks `[start, end)` on a unit and moves or flags the bookings it displaces.
pub async fn schedule_maintenance(
    tx: &mut Tx<'_>,
    notice: &Job<SendNotice>,
    unit: &Unit,
    start: Date,
    end: Date,
    reason: &str,
    staff: UserId,
) -> Result<std::result::Result<Vec<(ReservationId, Reassignment)>, MaintenanceRefusal>> {
    let now = tx.now_utc();
    if unit.condition != Condition::Good {
        return Ok(Err(MaintenanceRefusal::UnitNotGood));
    }
    let blocks = unit_blocks(tx, unit.id, now, None).await?;
    for block in &blocks {
        if matches!(block.kind, BlockKind::OnLoan | BlockKind::Overdue)
            && overlaps(start, end, block.start, block.end)
        {
            let due = match block.reservation_id {
                Some(id) => Reservation::filter(Reservation::fields().id().eq(id))
                    .first()
                    .exec(tx)
                    .await?
                    .map_or(now, |r| r.due_at),
                None => now,
            };
            return Ok(Err(MaintenanceRefusal::OnLoanUntil(due)));
        }
    }
    if !bump_unit(tx, unit).await? {
        return Err(Error::msg("unit changed while scheduling maintenance"));
    }
    Maintenance::create()
        .unit_id(unit.id)
        .location_id(unit.location_id)
        .kind(MaintenanceKind::Planned)
        .status(MaintenanceStatus::Open)
        .start_date(start.to_string())
        .end_date(Some(end.to_string()))
        .reason(reason)
        .opened_by(staff)
        .closed_by(None)
        .closed_at(None)
        .created_at(now)
        .exec(tx)
        .await?;
    ConditionRecord::create()
        .unit_id(unit.id)
        .loan_id(None)
        .event("maintenance scheduled")
        .condition(unit.condition)
        .note(format!("{start} to {end}: {reason}"))
        .staff_id(staff)
        .created_at(now)
        .exec(tx)
        .await?;
    let moved = revalidate_unit(
        tx,
        notice,
        unit.id,
        &format!("serial {} has maintenance {start} to {end}", unit.serial),
        Some(staff),
    )
    .await?;
    Ok(Ok(moved))
}

/// Closes a maintenance window or repair. A closed repair makes the unit bookable again.
pub async fn complete_maintenance(
    tx: &mut Tx<'_>,
    notice: &Job<SendNotice>,
    window: &Maintenance,
    note: &str,
    staff: UserId,
) -> Result<Option<(String, usize)>> {
    let now = tx.now_utc();
    if window.status != MaintenanceStatus::Open {
        return Ok(None);
    }
    let unit = Unit::filter(Unit::fields().id().eq(window.unit_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| Error::msg("unit missing"))?;
    let today = calendar::today(now).to_string();
    let end = match &window.end_date {
        Some(end) if *end <= today => end.clone(),
        _ => today,
    };
    let update = Maintenance::filter(Maintenance::fields().id().eq(window.id))
        .filter(Maintenance::fields().status().eq(MaintenanceStatus::Open))
        .update()
        .status(MaintenanceStatus::Closed)
        .end_date(Some(end))
        .closed_by(Some(staff))
        .closed_at(Some(now));
    if !cadre::update_one(tx, update).await? {
        return Ok(None);
    }
    let mut condition = unit.condition;
    if window.kind == MaintenanceKind::Repair && unit.condition == Condition::Damaged {
        let update = Unit::filter(Unit::fields().id().eq(unit.id))
            .filter(Unit::fields().version().eq(unit.version))
            .update()
            .condition(Condition::Good)
            .version(next_version(unit.version)?);
        if !cadre::update_one(tx, update).await? {
            return Err(Error::msg("unit changed while closing repair"));
        }
        condition = Condition::Good;
    }
    let note = note.trim();
    ConditionRecord::create()
        .unit_id(unit.id)
        .loan_id(None)
        .event(match window.kind {
            MaintenanceKind::Repair => "repair completed",
            MaintenanceKind::Planned => "maintenance completed",
        })
        .condition(condition)
        .note(if note.is_empty() {
            window.reason.clone()
        } else {
            note.to_owned()
        })
        .staff_id(staff)
        .created_at(now)
        .exec(tx)
        .await?;
    let placed = retry_attention(tx, notice, unit.model_id, unit.location_id, Some(staff)).await?;
    Ok(Some((unit.serial, placed)))
}

/// Per-day strip for one physical unit (staff view).
pub async fn unit_strip(
    exec: &mut dyn Executor,
    unit: &Unit,
    from: Date,
    days: i64,
    now: Timestamp,
) -> Result<Vec<DayCell>> {
    let blocks = unit_blocks(exec, unit.id, now, None).await?;
    let today = calendar::today(now);
    Ok((0..days)
        .map(|offset| {
            let date = add_days(from, offset);
            let next = add_days(date, 1);
            let hit = blocks.iter().find(|b| overlaps(date, next, b.start, b.end));
            let maintenance = unit.condition != Condition::Good
                || hit.is_some_and(|b| b.kind == BlockKind::Maintenance);
            DayCell {
                date,
                free: usize::from(hit.is_none() && !maintenance),
                total: 1,
                in_maintenance: usize::from(maintenance),
                closed: date < today,
            }
        })
        .collect())
}

/// Bookings on a unit that will be displaced if its overdue loan is not back in time.
pub async fn at_risk(
    exec: &mut dyn Executor,
    location: LocationId,
    now: Timestamp,
) -> Result<Vec<Reservation>> {
    let held: Vec<UnitId> = Reservation::filter(Reservation::fields().location_id().eq(location))
        .filter(
            Reservation::fields()
                .status()
                .eq(ReservationStatus::Collected),
        )
        .exec(exec)
        .await?
        .into_iter()
        .filter(|r| is_overdue(r, now))
        .filter_map(|r| r.unit_id)
        .collect();
    let mut risky = Vec::new();
    for unit in held {
        let booked = Reservation::filter(Reservation::fields().unit_id().eq(Some(unit)))
            .filter(Reservation::fields().status().eq(ReservationStatus::Booked))
            .exec(exec)
            .await?;
        risky.extend(booked.into_iter().filter(|r| !is_lapsed(r, now)));
    }
    Ok(risky)
}
