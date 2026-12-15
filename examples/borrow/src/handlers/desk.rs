//! Staff desk: look up a pickup, check out, return with condition, resolve conflicts.
//! Scoped to the staff member's assigned location; another desk's IDs return 404.

use std::collections::HashMap;

use cadre::{FlashPayload, Result, forms::FlashForm, prelude::*};
use garde::Validate;
use serde::{Deserialize, Serialize};
use topcoat::{
    router::error::{SeeOther, forbidden, not_found},
    view::{BoxView, ViewExt, ViewHandle, attributes, view},
};

use super::{assigned_desk, confirmed, models_by_id, viewer};
use crate::{
    auth::{BorrowAuth, OperateDesk, ViewDesk},
    button::{ButtonSize, ButtonVariant, button},
    calendar,
    domain::{self, CheckoutOutcome, Reassignment, ReturnOutcome},
    jobs::SendNotice,
    models::{
        Condition, Loan, LoanId, Location, LocationId, Reservation, ReservationId,
        ReservationStatus, Unit, UnitId, User, UserId,
    },
    routes::AppRoutes,
    ui::{self, ACTION, CARD, INPUT, LABEL, Nav},
};

#[derive(Debug, Clone, Default, Deserialize, Serialize, Validate)]
pub struct DeskQuery {
    #[serde(default, rename = "ref", skip_serializing_if = "String::is_empty")]
    #[garde(length(max = 20))]
    pub pickup: String,
}

#[derive(Deserialize, Validate)]
pub struct CheckoutForm {
    #[garde(skip)]
    pub unit: UnitId,
    #[garde(range(min = 1))]
    pub version: i64,
    #[serde(default)]
    #[garde(length(min = 1, max = 20))]
    pub member_ref: String,
    #[serde(default)]
    #[garde(length(max = 3))]
    pub confirm: String,
}

flash_fields!(CheckoutForm { member_ref => MEMBER_REF } skip { unit, version, confirm });

#[derive(Deserialize, Validate)]
pub struct ReturnForm {
    #[serde(default)]
    #[garde(pattern("^(good|damaged)$"))]
    pub condition: String,
    #[serde(default)]
    #[garde(length(max = 500))]
    pub note: String,
    #[serde(default)]
    #[garde(length(max = 3))]
    pub confirm: String,
}

flash_fields!(ReturnForm { condition => CONDITION, note => NOTE } skip { confirm });

#[derive(Deserialize, Validate)]
pub struct ResolveForm {
    #[serde(default)]
    #[garde(pattern("^(retry|cancel)$"))]
    pub action: String,
    #[serde(default)]
    #[garde(length(max = 300))]
    pub note: String,
    #[serde(default)]
    #[garde(length(max = 3))]
    pub confirm: String,
}

flash_fields!(ResolveForm { note => NOTE } skip { action, confirm });

fn refuse(message: impl Into<String>) -> FlashPayload {
    FlashPayload::default().with_field_error(ACTION, message)
}

async fn desk_location(db: &mut Db, location_id: LocationId) -> Result<Location> {
    Location::filter(Location::fields().id().eq(location_id))
        .first()
        .exec(db)
        .await?
        .ok_or_else(|| not_found().into())
}

fn lookup_url(routes: &AppRoutes, pickup: &str) -> Result<cadre::RouteUrl<Get>> {
    routes.desk.url_static().with_query(&DeskQuery {
        pickup: pickup.to_owned(),
    })
}

pub async fn checkout(
    cx: &Cx,
    (location_id, reservation_id): (LocationId, ReservationId),
    routes: AppRoutes,
    (mut db, auth, notice): (Db, Auth<BorrowAuth>, Job<SendNotice>),
    form: FlashForm<CheckoutForm>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let location = Location::filter(Location::fields().id().eq(location_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let pickup = Reservation::filter(Reservation::fields().id().eq(reservation_id))
        .filter(Reservation::fields().location_id().eq(location.id))
        .select(Reservation::fields().pickup_ref())
        .first()
        .exec(&mut tx)
        .await?;
    // Check desk authority before revealing whether the pickup exists.
    let proof = auth.write(cx, &mut tx, OperateDesk.on(location)).await?;
    let pickup = pickup.ok_or_else(not_found)?;
    let target = lookup_url(&routes, &pickup)?;
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            tx.rollback().await?;
            return Flash::redirect_invalid(cx, target, invalid).await;
        }
    };
    if !confirmed(Some(input.confirm.as_str())) {
        tx.rollback().await?;
        return Flash::put_redirect(
            cx,
            target,
            refuse("Tick the box to confirm the handover.").with_old(&input),
        )
        .await;
    }
    let outcome = domain::checkout(
        proof,
        &notice,
        domain::Handover {
            reservation: reservation_id,
            version: input.version,
            unit: input.unit,
            member_ref: input.member_ref.clone(),
        },
    )
    .await?
    .ok_or_else(not_found)?;
    let (payload, keep) = match outcome {
        CheckoutOutcome::Collected { serial, .. } => (
            FlashPayload::message(format!("Checked out serial {serial} for {pickup}.")), true),
        CheckoutOutcome::Reconfirm => (
            refuse("Assignment changed. No loan recorded. Check the serial again before handing over."), true),
        CheckoutOutcome::AlreadyCollected => (refuse(format!("{pickup} is already checked out.")), false),
        CheckoutOutcome::NotOpen(status) => (refuse(format!("{pickup} is {}; nothing to hand over.", status.label().to_lowercase())), false),
        CheckoutOutcome::Expired => (refuse(format!("{pickup} was not collected by 18:00 on its pickup day and has expired.")), true),
        CheckoutOutcome::TooEarly(opens) => (refuse(format!("Pickup for {pickup} opens {}.", calendar::fmt_instant(opens))), false),
        CheckoutOutcome::WrongMember => (refuse("That member reference does not match the borrower. Ask for the reference on their member card.").with_old(&input), false),
        CheckoutOutcome::Attention => (refuse(format!("No ready unit for {pickup}: it now needs attention. Resolve it below.")), true),
    };
    if keep {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    Flash::put_redirect(cx, target, payload).await
}

pub async fn return_loan(
    cx: &Cx,
    (location_id, loan_id): (LocationId, LoanId),
    routes: AppRoutes,
    (mut db, auth, notice): (Db, Auth<BorrowAuth>, Job<SendNotice>),
    form: FlashForm<ReturnForm>,
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let location = desk_location(&mut db, location_id).await?;
    let target = routes.desk.url_static();
    let mut tx = db.begin().await?;
    let proof = identity
        .authorize_in(&mut tx, OperateDesk, &location)
        .await?;
    let staff = proof.user().id;
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            tx.rollback().await?;
            return Flash::redirect_invalid(cx, target, invalid).await;
        }
    };
    if !confirmed(Some(input.confirm.as_str())) {
        tx.rollback().await?;
        return Flash::put_redirect(
            cx,
            target,
            refuse("Tick the box to confirm you inspected the item."),
        )
        .await;
    }
    let condition = if input.condition == "damaged" {
        Condition::Damaged
    } else {
        Condition::Good
    };
    if condition == Condition::Damaged && input.note.trim().is_empty() {
        tx.rollback().await?;
        return Flash::put_redirect(
            cx,
            target,
            refuse("Describe the damage so the repair can be tracked."),
        )
        .await;
    }
    let outcome = domain::return_loan(
        &mut tx,
        &notice,
        proof.resource(),
        loan_id,
        condition,
        &input.note,
        staff,
    )
    .await?
    .ok_or_else(not_found)?;
    let payload = match outcome {
        ReturnOutcome::Returned {
            serial,
            late,
            damaged,
            displaced,
        } => {
            let mut message = format!("Returned serial {serial}.");
            if late {
                message.push_str(" Logged as late.");
            }
            if damaged {
                message.push_str(" Repair opened; the unit is out of service until staff closes it in Inventory.");
            }
            let moved = displaced
                .iter()
                .filter(|(_, r)| matches!(r, Reassignment::Moved { .. }))
                .count();
            let flagged = displaced
                .iter()
                .filter(|(_, r)| *r == Reassignment::Attention)
                .count();
            if moved > 0 {
                message.push_str(&format!(" {moved} later booking(s) moved to another unit."));
            }
            if flagged > 0 {
                message.push_str(&format!(" {flagged} booking(s) need attention."));
            }
            FlashPayload::message(message)
        }
        ReturnOutcome::AlreadyReturned(at) => refuse(format!(
            "Already returned at {}. Nothing changed.",
            calendar::fmt_instant(at)
        )),
    };
    tx.commit().await?;
    Flash::put_redirect(cx, target, payload).await
}

pub async fn resolve(
    cx: &Cx,
    (location_id, reservation_id): (LocationId, ReservationId),
    routes: AppRoutes,
    (mut db, auth, notice): (Db, Auth<BorrowAuth>, Job<SendNotice>),
    form: FlashForm<ResolveForm>,
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let location = desk_location(&mut db, location_id).await?;
    let target = routes.desk.url_static();
    let mut tx = db.begin().await?;
    let proof = identity
        .authorize_in(&mut tx, OperateDesk, &location)
        .await?;
    let staff = proof.user().id;
    let reservation = Reservation::filter(Reservation::fields().id().eq(reservation_id))
        .filter(Reservation::fields().location_id().eq(location.id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            tx.rollback().await?;
            return Flash::redirect_invalid(cx, target, invalid).await;
        }
    };
    if !confirmed(Some(input.confirm.as_str())) {
        tx.rollback().await?;
        return Flash::put_redirect(cx, target, refuse("Tick the box to confirm.")).await;
    }
    if !reservation.status.is_open() {
        tx.rollback().await?;
        return Flash::put_redirect(
            cx,
            target,
            refuse(format!(
                "{} is {}; nothing to resolve.",
                reservation.pickup_ref,
                reservation.status.label().to_lowercase()
            )),
        )
        .await;
    }
    let payload = if input.action == "cancel" {
        let note = if input.note.trim().is_empty() {
            "no unit available".to_owned()
        } else {
            input.note.trim().to_owned()
        };
        if domain::staff_cancel(&mut tx, &notice, &reservation, &note, staff).await? {
            FlashPayload::message(format!(
                "Cancelled {}. The member was notified.",
                reservation.pickup_ref
            ))
        } else {
            refuse("This reservation changed meanwhile; reload and try again.")
        }
    } else {
        match domain::reassign_or_flag(
            &mut tx,
            &notice,
            &reservation,
            "staff retried the assignment",
            Some(staff),
        )
        .await?
        {
            Reassignment::Moved { to, .. } => {
                FlashPayload::message(format!("{} now holds serial {to}.", reservation.pickup_ref))
            }
            Reassignment::Unchanged => FlashPayload::message(format!(
                "{} already has a ready unit.",
                reservation.pickup_ref
            )),
            Reassignment::Attention => refuse(format!(
                "Still no unit free for {}. Close a repair, or cancel with a note.",
                reservation.pickup_ref
            )),
        }
    };
    tx.commit().await?;
    Flash::put_redirect(cx, target, payload).await
}

struct LoanRow {
    loan: Loan,
    reservation: Option<Reservation>,
    member: String,
    model: String,
    serial: String,
    overdue: bool,
}

pub fn desk(cx: &Cx, routes: AppRoutes, deps: (Db, Auth<BorrowAuth>)) -> BoxView<'_> {
    view! {
        let page = desk_page(cx, routes, deps).await?;
        (page)
    }
    .boxed()
}

async fn desk_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
) -> Result<ViewHandle> {
    let viewer = viewer(cx, &auth)?;
    let identity = auth.identity(cx)?;
    let location = assigned_desk(&mut db, identity.user()).await?;
    identity
        .can(ViewDesk, &location)?
        .then_some(())
        .ok_or_else(forbidden)?;
    let query: Validated<DeskQuery> = Validated::from_query(cx)?;
    let query = query.into_inner();
    let now = super::now(cx)?;
    let today = calendar::today(now);
    let csrf = identity.csrf_token()?.to_owned();
    let models = models_by_id(&mut db).await?;
    let mut names: HashMap<UserId, (String, String)> = HashMap::new();
    let mut serials: HashMap<crate::models::UnitId, String> = HashMap::new();
    let all = Reservation::filter(Reservation::fields().location_id().eq(location.id))
        .order_by(Reservation::fields().start_date().asc())
        .exec(&mut db)
        .await?;
    for r in &all {
        if let std::collections::hash_map::Entry::Vacant(e) = names.entry(r.member_id)
            && let Some(u) = User::filter(User::fields().id().eq(r.member_id))
                .first()
                .exec(&mut db)
                .await?
        {
            e.insert((u.name, u.member_ref));
        }
        if let Some(unit) = r.unit_id
            && let std::collections::hash_map::Entry::Vacant(e) = serials.entry(unit)
            && let Some(u) = Unit::filter(Unit::fields().id().eq(unit))
                .first()
                .exec(&mut db)
                .await?
        {
            e.insert(u.serial);
        }
    }
    let describe = |r: &Reservation| -> (String, String, String) {
        (
            names
                .get(&r.member_id)
                .map(|n| n.0.clone())
                .unwrap_or_default(),
            models
                .get(&r.model_id)
                .map(|m| m.name.clone())
                .unwrap_or_default(),
            r.unit_id
                .and_then(|u| serials.get(&u).cloned())
                .unwrap_or_else(|| "unassigned".to_owned()),
        )
    };
    let wanted = query.pickup.trim().to_uppercase();
    let found = if wanted.is_empty() {
        None
    } else {
        all.iter().find(|r| r.pickup_ref == wanted).cloned()
    };
    let lookup_card = match found.as_ref() {
        Some(r) => {
            let (member, model, serial) = describe(r);
            let lapsed = domain::is_lapsed(r, now);
            let status = if lapsed {
                ReservationStatus::Expired
            } else {
                r.status
            };
            let opens =
                calendar::pickup_opens(calendar::parse_date(&r.start_date).unwrap_or(today))
                    .unwrap_or(now);
            let can_checkout = r.status.is_open() && !lapsed && now >= opens;
            let note = if lapsed {
                "Not collected by 18:00 on the pickup day. The hold has expired.".to_owned()
            } else if r.status.is_open() && now < opens {
                format!("Pickup opens {}.", calendar::fmt_instant(opens))
            } else if r.status == ReservationStatus::Collected {
                "Already checked out. Use the return form in Active loans.".to_owned()
            } else if !r.status.is_open() {
                format!("This reservation is {}.", r.status.label().to_lowercase())
            } else {
                String::new()
            };
            let tag = ui::status_tag(cx, status).await?;
            let confirm = ui::confirm_box(
                cx,
                format!("I checked the kit list and verified serial {serial}."),
                Vec::new(),
            )
            .await?;
            let action = routes.checkout.url((location.id, r.id))?;
            let csrf = csrf.clone();
            Some(view! {
                <section aria-labelledby="lookup-result" class=(format!("{CARD} border-2 border-foreground"))>
                    <div class="flex flex-wrap items-center justify-between gap-2">
                        <h2 id="lookup-result" class="font-mono text-2xl font-bold">(r.pickup_ref.as_str())</h2>
                        (tag)
                    </div>
                    <dl class="mt-3 grid gap-x-6 gap-y-1 text-sm sm:grid-cols-2">
                        <div><dt class="text-muted-foreground">"Borrower"</dt><dd class="font-medium">(member)</dd></div>
                        <div><dt class="text-muted-foreground">"Model"</dt><dd class="font-medium">(model)</dd></div>
                        <div><dt class="text-muted-foreground">"Assigned serial"</dt><dd class="font-mono font-medium">(serial)</dd></div>
                        <div><dt class="text-muted-foreground">"Dates"</dt><dd class="font-medium">(calendar::fmt_date_str(&r.start_date)) " → " (calendar::fmt_date_str(&r.end_date))</dd></div>
                        <div><dt class="text-muted-foreground">"Return due"</dt><dd class="font-medium">(calendar::fmt_instant(r.due_at))</dd></div>
                    </dl>
                    if !note.is_empty() {
                        <p class="mt-3 rounded-md bg-warn/15 p-2 text-sm">(note)</p>
                    }
                    if let Some(unit) = r.unit_id.filter(|_| can_checkout) {
                        <form (action.form_attrs()) class="mt-4 space-y-3">
                            <input type="hidden" name="unit" value=(unit.to_string())>
                            <input type="hidden" name="version" value=(r.version)>
                            <input type="hidden" name="_csrf" value=(csrf.as_str())>
                            <div>
                                <label for="member_ref" class=(LABEL)>"Member reference from their card"</label>
                                <input id="member_ref" name="member_ref" required=(true) autocomplete="off" inputmode="text" placeholder="M-000000" class=(INPUT)>
                            </div>
                            (confirm)
                            button(size: ButtonSize::Lg, attrs: attributes! { type="submit" class="min-h-12 w-full text-base sm:w-auto" }, "Check out")
                        </form>
                    }
                </section>
            }.first().await?)
        }
        None => None,
    };
    let not_found_msg = (!wanted.is_empty() && found.is_none())
        .then(|| format!("No pickup {wanted} at {}. Check the reference, or the member may have booked the other desk.", location.name));
    let pickups: Vec<Reservation> = all
        .iter()
        .filter(|r| {
            r.status == ReservationStatus::Booked
                && !domain::is_lapsed(r, now)
                && r.start_date <= today.to_string()
        })
        .cloned()
        .collect();
    let upcoming: Vec<Reservation> = all
        .iter()
        .filter(|r| r.status == ReservationStatus::Booked && r.start_date > today.to_string())
        .take(8)
        .cloned()
        .collect();
    let attention: Vec<Reservation> = all
        .iter()
        .filter(|r| r.status == ReservationStatus::Attention && !domain::is_lapsed(r, now))
        .cloned()
        .collect();
    let risky = domain::at_risk(&mut db, location.id, now).await?;
    let loans = Loan::filter(Loan::fields().location_id().eq(location.id))
        .order_by(Loan::fields().due_at().asc())
        .exec(&mut db)
        .await?;
    let mut active = Vec::new();
    let mut returned = Vec::new();
    for loan in loans {
        let reservation = all.iter().find(|r| r.id == loan.reservation_id).cloned();
        let (member, model, _) = reservation.as_ref().map(&describe).unwrap_or_default();
        let serial = serials.get(&loan.unit_id).cloned().unwrap_or_default();
        let overdue = loan.returned_at.is_none() && now >= loan.due_at;
        let row = LoanRow {
            loan,
            reservation,
            member,
            model,
            serial,
            overdue,
        };
        if row.loan.returned_at.is_none() {
            active.push(row)
        } else {
            returned.push(row)
        }
    }
    returned.sort_by_key(|r| std::cmp::Reverse(r.loan.returned_at));
    returned.truncate(8);
    let mut active_cards = Vec::new();
    for row in active {
        let confirm = ui::confirm_box(
            cx,
            format!("I inspected serial {} against the kit list.", row.serial),
            Vec::new(),
        )
        .await?;
        let action = routes.return_loan.url((location.id, row.loan.id))?;
        active_cards.push((row, confirm, action));
    }
    let mut attention_cards = Vec::new();
    for r in attention {
        let (member, model, _) = describe(&r);
        let confirm =
            ui::confirm_box(cx, "I confirm this decision.".to_owned(), Vec::new()).await?;
        let action = routes.resolve.url((location.id, r.id))?;
        attention_cards.push((r, member, model, confirm, action));
    }
    let pickup_rows: Vec<(Reservation, (String, String, String), String)> = pickups
        .into_iter()
        .chain(upcoming)
        .map(|r| {
            let d = describe(&r);
            let href = lookup_url(&routes, &r.pickup_ref)
                .map(|u| u.to_string())
                .unwrap_or_default();
            (r, d, href)
        })
        .collect();
    let risky_rows: Vec<(Reservation, (String, String, String))> = risky
        .into_iter()
        .map(|r| {
            let d = describe(&r);
            (r, d)
        })
        .collect();
    let lookup_action = routes.desk.url_static().to_string();
    let title = location.name.clone();
    let shell_title = title.clone();
    let body = view! {
        (ui::heading(cx, "Staff desk", &title, &format!("{} · {}. Today is {} (Europe/Paris).", location.address, location.hours, calendar::fmt_date(today))).await?)
        <div class="grid gap-6 lg:grid-cols-[22rem_1fr]">
            <div class="space-y-6">
                <form method="get" action=(lookup_action) class=(CARD) role="search" aria-label="Look up a pickup">
                    <label for="ref" class=(LABEL)>"Pickup reference"</label>
                    <div class="mt-1 flex gap-2">
                        <input id="ref" name="ref" value=(query.pickup.as_str()) placeholder="BR-XXX-XXX" autocomplete="off" class=(INPUT) style="margin-top:0">
                        button(size: ButtonSize::Lg, attrs: attributes! { type="submit" class="min-h-11 text-base" }, "Find")
                    </div>
                </form>
                if let Some(msg) = not_found_msg {
                    <p role="alert" class="rounded-lg border-l-4 border-warn bg-warn/15 px-4 py-3 text-sm">(msg)</p>
                }
                (lookup_card)
                <section aria-labelledby="pickups" class=(CARD)>
                    <h2 id="pickups" class="font-serif text-xl font-bold">"Pickups"</h2>
                    if pickup_rows.is_empty() {
                        <p class="mt-2 text-sm text-muted-foreground">"No pickups booked at this desk."</p>
                    }
                    <ul class="mt-2 divide-y divide-border">
                        for (r, (member, model, serial), href) in pickup_rows {
                            <li class="py-2 text-sm">
                                <a href=(href) class="flex min-h-11 flex-col justify-center rounded-md px-1 hover:bg-foreground/5">
                                    <span class="font-mono font-semibold">(r.pickup_ref.as_str())</span>
                                    <span>(model) " · " <span class="font-mono">(serial)</span></span>
                                    <span class="text-muted-foreground">(member) " · " (calendar::fmt_date_str(&r.start_date))</span>
                                </a>
                            </li>
                        }
                    </ul>
                </section>
            </div>
            <div class="min-w-0 space-y-6">
                <section aria-labelledby="attention" class="space-y-3">
                    <h2 id="attention" class="font-serif text-2xl font-bold">"Needs attention"</h2>
                    if attention_cards.is_empty() && risky_rows.is_empty() {
                        <p class="text-sm text-muted-foreground">"Nothing displaced. Bookings lose their unit after damage, a late return or new maintenance, and land here if no replacement is free."</p>
                    }
                    for (r, member, model, confirm, action) in attention_cards {
                        <article class=(format!("{CARD} border-warn")) data-attention=(r.pickup_ref.as_str())>
                            <p class="font-semibold">(model) " for " (member) " · " <span class="font-mono">(r.pickup_ref.as_str())</span></p>
                            <p class="text-sm">(calendar::fmt_date_str(&r.start_date)) " → " (calendar::fmt_date_str(&r.end_date)) " · " (r.note.as_str())</p>
                            <form (action.form_attrs()) class="mt-3 space-y-3">
                                <input type="hidden" name="_csrf" value=(csrf.as_str())>
                                <fieldset class="flex flex-wrap gap-3">
                                    <legend class="sr-only">"Resolution"</legend>
                                    <label class="flex min-h-11 items-center gap-2 rounded-md border border-border px-3"><input type="radio" name="action" value="retry" checked=(true) class="size-5">"Try to assign a unit"</label>
                                    <label class="flex min-h-11 items-center gap-2 rounded-md border border-border px-3"><input type="radio" name="action" value="cancel" class="size-5">"Cancel and notify"</label>
                                </fieldset>
                                <label class="block text-sm">"Note to member (for cancellations)" <input name="note" maxlength="300" class=(INPUT)></label>
                                (confirm)
                                button(variant: ButtonVariant::Outline, size: ButtonSize::Lg, attrs: attributes! { type="submit" class="min-h-12 text-base" }, "Resolve")
                            </form>
                        </article>
                    }
                    for (r, (member, model, serial)) in risky_rows {
                        <p class="rounded-lg border-l-4 border-warn bg-warn/15 px-4 py-3 text-sm">"At risk: " (model) " for " (member) " (" <span class="font-mono">(r.pickup_ref.as_str())</span> ", " (calendar::fmt_date_str(&r.start_date)) ") is on serial " <span class="font-mono">(serial)</span> ", which is out on an overdue loan. It will be moved or flagged at pickup time."</p>
                    }
                </section>
                <section aria-labelledby="active" class="space-y-3">
                    <h2 id="active" class="font-serif text-2xl font-bold">"Active loans"</h2>
                    if active_cards.is_empty() {
                        <p class="text-sm text-muted-foreground">"Nothing is out right now."</p>
                    }
                    for (row, confirm, action) in active_cards {
                        <article class=(if row.overdue { format!("{CARD} border-destructive") } else { CARD.to_owned() }) data-loan=(row.serial.as_str())>
                            <div class="flex flex-wrap items-center justify-between gap-2">
                                <p class="font-semibold">(row.model.as_str()) " · " <span class="font-mono">(row.serial.as_str())</span></p>
                                if row.overdue {
                                    <span class="rounded-full bg-destructive px-2 py-0.5 text-xs font-bold text-destructive-foreground">"Overdue"</span>
                                }
                            </div>
                            <p class="text-sm">(row.member.as_str()) if let Some(r) = row.reservation.as_ref() { " · " <span class="font-mono">(r.pickup_ref.as_str())</span> } " · due " (calendar::fmt_instant(row.loan.due_at))</p>
                            <form (action.form_attrs()) class="mt-3 space-y-3">
                                <input type="hidden" name="_csrf" value=(csrf.as_str())>
                                <fieldset class="flex flex-wrap gap-3">
                                    <legend class="mb-1 text-sm font-semibold">"Condition on return"</legend>
                                    <label class="flex min-h-11 items-center gap-2 rounded-md border border-border px-3"><input type="radio" name="condition" value="good" checked=(true) class="size-5">"Good"</label>
                                    <label class="flex min-h-11 items-center gap-2 rounded-md border border-border px-3"><input type="radio" name="condition" value="damaged" class="size-5">"Damaged"</label>
                                </fieldset>
                                <label class="block text-sm">"Notes (required for damage)" <input name="note" maxlength="500" class=(INPUT)></label>
                                (confirm)
                                <div class="flex flex-wrap gap-2">
                                    button(size: ButtonSize::Lg, attrs: attributes! { type="submit" class="min-h-12 text-base" }, "Record return")
                                </div>
                            </form>
                        </article>
                    }
                </section>
                <section aria-labelledby="returned">
                    <h2 id="returned" class="font-serif text-xl font-bold">"Recently returned"</h2>
                    if returned.is_empty() {
                        <p class="mt-2 text-sm text-muted-foreground">"No returns yet."</p>
                    }
                    <ul class="mt-2 divide-y divide-border rounded-xl border border-border bg-card">
                        for row in returned {
                            <li class="flex flex-wrap justify-between gap-2 px-4 py-2 text-sm">
                                <span>(row.model.as_str()) " · " <span class="font-mono">(row.serial.as_str())</span> " · " (row.member.as_str())</span>
                                <span class=(if row.loan.return_condition == Some(Condition::Damaged) { "font-semibold text-destructive" } else { "text-muted-foreground" })>
                                    (row.loan.return_condition.map_or("", Condition::label)) " · " (row.loan.returned_at.map(calendar::fmt_instant).unwrap_or_default())
                                </span>
                            </li>
                        }
                    </ul>
                </section>
            </div>
        </div>
    }
    .first()
    .await?;
    ui::shell(cx, &routes, viewer.as_ref(), Nav::Desk, &shell_title, body).await
}
