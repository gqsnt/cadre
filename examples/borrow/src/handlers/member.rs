//! Member pages: reserve, my loans with mailbox, cancel before pickup.

use std::collections::HashMap;

use cadre::{FlashPayload, Result, forms::FlashForm, prelude::*};
use garde::Validate;
use serde::Deserialize;
use topcoat::{
    router::error::{SeeOther, not_found},
    view::{BoxView, ViewExt, ViewHandle, view},
};

use super::{locations_by_id, models_by_id, viewer};
use crate::{
    auth::{BorrowAuth, CancelReservation},
    calendar,
    domain::{self, ReserveRefusal},
    jobs::SendNotice,
    models::{
        ItemModel, Location, LocationId, Notification, Reservation, ReservationEvent,
        ReservationId, ReservationStatus, Unit, User,
    },
    routes::AppRoutes,
    ui::{self, ACTION, CARD, LINK, Nav, SECONDARY},
};

#[derive(Deserialize, Validate)]
pub struct ReserveForm {
    #[serde(default)]
    #[garde(length(min = 1, max = 20))]
    pub location: String,
    #[serde(default)]
    #[garde(length(min = 10, max = 10))]
    pub start: String,
    #[serde(default)]
    #[garde(length(min = 10, max = 10))]
    pub end: String,
}

flash_fields!(ReserveForm { location => LOCATION, start => START, end => END });

pub async fn reserve(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth, notice): (Db, Auth<BorrowAuth>, Job<SendNotice>),
    form: FlashForm<ReserveForm>,
) -> Result<SeeOther> {
    let target = routes.item.url(slug.clone())?;
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => return Flash::redirect_invalid(cx, target, invalid).await,
    };
    let identity = auth.identity(cx)?;
    let user_id = identity.user().id;
    let window = match calendar::booking_window(&input.start, &input.end, super::now(cx)?) {
        Ok(window) => window,
        Err(e) => return Flash::redirect_field_error(cx, target, &input, e.field, e.message).await,
    };
    let Ok(location_id) = input.location.parse::<LocationId>() else {
        return Flash::redirect_field_error(
            cx,
            target,
            &input,
            ReserveForm::LOCATION,
            "Choose a desk.",
        )
        .await;
    };
    let mut tx = db.begin().await?;
    let model = ItemModel::filter(ItemModel::fields().slug().eq(slug.clone()))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let Some(location) = Location::filter(Location::fields().id().eq(location_id))
        .first()
        .exec(&mut tx)
        .await?
    else {
        tx.rollback().await?;
        return Flash::redirect_field_error(
            cx,
            target,
            &input,
            ReserveForm::LOCATION,
            "Choose a desk.",
        )
        .await;
    };
    // Live member row: authority and overdue state are rechecked inside the write.
    let member = User::filter(User::fields().id().eq(user_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    match domain::reserve(&mut tx, &notice, &member, model.id, location.id, window).await? {
        Ok(reservation) => {
            tx.commit().await?;
            Flash::put_redirect(
                cx,
                routes.loans.url_static(),
                FlashPayload::message(format!(
                    "Reserved {} at {}. Pickup reference {}. Collect {} between 10:00 and 18:00.",
                    model.name,
                    location.name,
                    reservation.pickup_ref,
                    calendar::fmt_date(window.start)
                )),
            )
            .await
        }
        Err(refusal) => {
            tx.rollback().await?;
            let message = match refusal {
                ReserveRefusal::Overdue { model } => format!(
                    "Return the overdue {model} first. New reservations are paused while a loan is overdue."
                ),
                ReserveRefusal::NoUnit | ReserveRefusal::Contended => {
                    let mut elsewhere = Vec::new();
                    for other in super::locations(&mut db).await? {
                        if other.id == location.id {
                            continue;
                        }
                        let now = super::now(cx)?;
                        if domain::pick_unit(
                            &mut db,
                            model.id,
                            other.id,
                            window.start,
                            window.end,
                            now,
                            None,
                        )
                        .await?
                        .is_some()
                        {
                            elsewhere.push(other.name);
                        }
                    }
                    let mut message = format!(
                        "No {} is free at {} from {} to {}.",
                        model.name,
                        location.name,
                        calendar::fmt_date(window.start),
                        calendar::fmt_date(window.end)
                    );
                    if elsewhere.is_empty() {
                        message.push_str(" Try other dates or an alternative below.");
                    } else {
                        message.push_str(&format!(
                            " {} has one for these dates.",
                            elsewhere.join(" and ")
                        ));
                    }
                    message
                }
            };
            Flash::redirect_field_error(cx, target, &input, ACTION, message).await
        }
    }
}

pub async fn cancel(
    cx: &Cx,
    reservation_id: ReservationId,
    routes: AppRoutes,
    (mut db, auth, notice): (Db, Auth<BorrowAuth>, Job<SendNotice>),
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let mut tx = db.begin().await?;
    let reservation = Reservation::filter(Reservation::fields().id().eq(reservation_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    if domain::is_lapsed(&reservation, tx.now_utc()) && reservation.member_id == identity.user().id
    {
        domain::expire(&mut tx, &notice, &reservation).await?;
        tx.commit().await?;
        return Flash::put_redirect(
            cx,
            routes.loans.url_static(),
            FlashPayload::default().with_field_error(
                ACTION,
                "That hold already expired at 18:00 on its pickup day.",
            ),
        )
        .await;
    }
    let proof = identity
        .authorize_in(&mut tx, CancelReservation, &reservation)
        .await?;
    let done = domain::cancel(&mut tx, &notice, &proof).await?;
    let pickup = reservation.pickup_ref.clone();
    tx.commit().await?;
    let payload = if done {
        FlashPayload::message(format!("Cancelled {pickup}. The unit is free for others."))
    } else {
        FlashPayload::default()
            .with_field_error(ACTION, "This reservation changed; nothing was cancelled.")
    };
    Flash::put_redirect(cx, routes.loans.url_static(), payload).await
}

struct Row {
    reservation: Reservation,
    status: ReservationStatus,
    model: String,
    slug: String,
    desk: String,
    serial: Option<String>,
    events: Vec<ReservationEvent>,
}

pub fn loans(cx: &Cx, routes: AppRoutes, deps: (Db, Auth<BorrowAuth>)) -> BoxView<'_> {
    view! {
        let page = loans_page(cx, routes, deps).await?;
        (page)
    }
    .boxed()
}

async fn loans_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
) -> Result<ViewHandle> {
    let viewer = viewer(cx, &auth)?;
    let identity = auth.identity(cx)?;
    let user = identity.user().clone();
    let now = super::now(cx)?;
    let models = models_by_id(&mut db).await?;
    let desks = locations_by_id(&mut db).await?;
    let reservations = Reservation::filter(Reservation::fields().member_id().eq(user.id))
        .order_by(Reservation::fields().id().desc())
        .exec(&mut db)
        .await?;
    let mut serials: HashMap<_, String> = HashMap::new();
    let mut rows = Vec::new();
    for reservation in reservations {
        let serial = match reservation.unit_id {
            Some(unit) => {
                if let std::collections::hash_map::Entry::Vacant(e) = serials.entry(unit)
                    && let Some(u) = Unit::filter(Unit::fields().id().eq(unit))
                        .first()
                        .exec(&mut db)
                        .await?
                {
                    e.insert(u.serial);
                }
                serials.get(&unit).cloned()
            }
            None => None,
        };
        let events = ReservationEvent::filter(
            ReservationEvent::fields()
                .reservation_id()
                .eq(reservation.id),
        )
        .order_by(ReservationEvent::fields().id().asc())
        .exec(&mut db)
        .await?;
        // Expiry is enforced on access too: a lapsed hold shows as expired before the sweep runs.
        let status = if domain::is_lapsed(&reservation, now) {
            ReservationStatus::Expired
        } else {
            reservation.status
        };
        let model = models.get(&reservation.model_id);
        rows.push(Row {
            status,
            model: model.map(|m| m.name.clone()).unwrap_or_default(),
            slug: model.map(|m| m.slug.clone()).unwrap_or_default(),
            desk: desks
                .get(&reservation.location_id)
                .map(|d| d.name.clone())
                .unwrap_or_default(),
            serial,
            events,
            reservation,
        });
    }
    let (current, history): (Vec<Row>, Vec<Row>) = rows
        .into_iter()
        .partition(|r| r.status.is_open() || r.status == ReservationStatus::Collected);
    let mailbox = Notification::filter(Notification::fields().user_id().eq(user.id))
        .order_by(Notification::fields().id().desc())
        .limit(20)
        .exec(&mut db)
        .await?;
    let overdue = current
        .iter()
        .any(|r| domain::is_overdue(&r.reservation, now));
    let csrf = identity.csrf_token()?.to_owned();
    let mut cards = Vec::new();
    for row in current {
        let tag = ui::status_tag(cx, row.status).await?;
        let deadline = ui::when(cx, row.reservation.pickup_deadline).await?;
        let due = ui::when(cx, row.reservation.due_at).await?;
        let cancel = if row.status.is_open() {
            Some(routes.cancel.url(row.reservation.id)?)
        } else {
            None
        };
        let href = routes.item.url(row.slug.clone())?.to_string();
        let late = domain::is_overdue(&row.reservation, now);
        cards.push((row, tag, deadline, due, cancel, href, late));
    }
    let mut past = Vec::new();
    for row in history {
        let tag = ui::status_tag(cx, row.status).await?;
        let href = routes.item.url(row.slug.clone())?.to_string();
        past.push((row, tag, href));
    }
    let empty = ui::empty(
        cx,
        "No reservations yet.",
        routes.catalog.url_static().to_string(),
        "Find something to borrow",
    )
    .await?;
    let body = view! {
        <div class="mb-8 flex flex-wrap items-end justify-between gap-4">
            <div>
                <p class="text-xs font-semibold uppercase tracking-widest text-accent-ink">"Member"</p>
                <h1 class="font-serif text-3xl font-bold tracking-tight">"My loans"</h1>
            </div>
            <div class="member-card rounded-xl border-2 border-foreground px-4 py-3" aria-label="Member card">
                <p class="text-xs uppercase tracking-widest text-muted-foreground">"Member reference"</p>
                <p class="font-mono text-2xl font-bold tracking-wider" data-member-ref=(user.member_ref.as_str())>(user.member_ref.as_str())</p>
                <p class="text-sm">(user.name.as_str())</p>
            </div>
        </div>
        if overdue {
            <p role="alert" class="mb-6 rounded-lg border-l-4 border-destructive bg-destructive/10 px-4 py-3 text-sm font-medium">"You have an overdue loan. New reservations are paused until it is back at the desk."</p>
        }
        <section aria-labelledby="current" class="space-y-4">
            <h2 id="current" class="font-serif text-2xl font-bold">"Current"</h2>
            if cards.is_empty() {
                (empty)
            }
            for (row, tag, deadline, due, cancel, href, late) in cards {
                <article class=(format!("{CARD} grid gap-4 sm:grid-cols-[1fr_auto]")) data-reservation=(row.reservation.pickup_ref.as_str())>
                    <div class="min-w-0 space-y-1">
                        <div class="flex flex-wrap items-center gap-2">(tag) if late { <span class="rounded-full bg-destructive px-2 py-0.5 text-xs font-bold text-destructive-foreground">"Overdue"</span> }</div>
                        <h3 class="font-serif text-xl font-bold"><a href=(href) class="hover:underline">(row.model.as_str())</a></h3>
                        <p class="text-sm">(row.desk.as_str()) if let Some(serial) = row.serial.as_ref() { " · serial " <span class="font-mono">(serial.as_str())</span> }</p>
                        <p class="text-sm">"Pickup " (calendar::fmt_date_str(&row.reservation.start_date)) " until " (deadline)</p>
                        <p class="text-sm">"Return before " (due)</p>
                        if row.status == ReservationStatus::Attention {
                            <p class="rounded-md bg-warn/15 p-2 text-sm">"Needs attention: " (row.reservation.note.as_str()) ". Desk staff will find a replacement or contact you; you can also cancel."</p>
                        }
                    </div>
                    <div class="flex flex-col items-start gap-3 sm:items-end">
                        <div class="rounded-lg bg-paper px-3 py-2 text-center">
                            <p class="text-xs uppercase tracking-widest text-muted-foreground">"Pickup ref"</p>
                            <p class="font-mono text-lg font-bold">(row.reservation.pickup_ref.as_str())</p>
                        </div>
                        if let Some(cancel) = cancel {
                            <form (cancel.form_attrs())>
                                <input type="hidden" name="_csrf" value=(csrf.as_str())>
                                <button type="submit" class=(SECONDARY)>"Cancel reservation"</button>
                            </form>
                        }
                    </div>
                    <details class="text-sm sm:col-span-2">
                        <summary class="cursor-pointer text-muted-foreground">"History (" (row.events.len()) ")"</summary>
                        <ol class="mt-2 space-y-1 border-l-2 border-border pl-3">
                            for e in row.events.iter() {
                                <li><span class="font-medium">(e.kind.as_str())</span> " · " (calendar::fmt_instant(e.created_at)) " — " (e.detail.as_str())</li>
                            }
                        </ol>
                    </details>
                </article>
            }
        </section>
        <section aria-labelledby="past" class="mt-10">
            <h2 id="past" class="font-serif text-2xl font-bold">"History"</h2>
            if past.is_empty() {
                <p class="mt-2 text-sm text-muted-foreground">"Finished, cancelled and expired reservations appear here."</p>
            }
            <ul class="mt-3 divide-y divide-border rounded-xl border border-border bg-card">
                for (row, tag, href) in past {
                    <li class="flex flex-wrap items-center justify-between gap-2 px-4 py-3 text-sm">
                        <span><a href=(href) class=(LINK)>(row.model.as_str())</a> " · " (row.desk.as_str()) " · " (calendar::fmt_date_str(&row.reservation.start_date)) " → " (calendar::fmt_date_str(&row.reservation.end_date))</span>
                        (tag)
                    </li>
                }
            </ul>
        </section>
        <section aria-labelledby="mailbox" class="mt-10">
            <h2 id="mailbox" class="font-serif text-2xl font-bold">"Mailbox"</h2>
            <p class="text-sm text-muted-foreground">"Local delivery: confirmations, changes and reminders land here instead of being emailed."</p>
            if mailbox.is_empty() {
                <p class="mt-2 text-sm text-muted-foreground">"No messages yet. They arrive once the worker has run."</p>
            }
            <ul class="mt-3 space-y-2">
                for n in mailbox {
                    <li class="rounded-lg border border-border bg-card px-4 py-3" data-notice=(n.dedupe_key.as_str())>
                        <p class="flex flex-wrap justify-between gap-2"><span class="font-semibold">(n.subject)</span><span class="text-xs text-muted-foreground">(calendar::fmt_instant(n.created_at))</span></p>
                        <p class="text-sm">(n.body)</p>
                    </li>
                }
            </ul>
        </section>
    }
    .first()
    .await?;
    ui::shell(cx, &routes, viewer.as_ref(), Nav::Loans, "My loans", body).await
}
