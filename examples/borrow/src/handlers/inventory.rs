//! Staff inventory: units, desk details, maintenance windows and repair completion.
//! Every mutation needs an explicit confirmation and leaves a condition record.

use std::collections::HashMap;

use cadre::{FlashPayload, Result, data::ToastyErrorExt, forms::FlashForm, prelude::*};
use garde::Validate;
use serde::Deserialize;
use topcoat::{
    router::error::{SeeOther, forbidden, not_found},
    view::{BoxView, ViewExt, ViewHandle, view},
};

use super::{assigned_desk, confirmed, models_by_id, viewer};
use crate::{
    auth::{BorrowAuth, OperateDesk, ViewDesk},
    calendar,
    domain::{self, MaintenanceRefusal, Reassignment},
    jobs::SendNotice,
    models::{
        Condition, ConditionRecord, ItemModel, ItemModelId, Loan, Location, LocationId,
        Maintenance, MaintenanceId, MaintenanceKind, MaintenanceStatus, Reservation,
        ReservationStatus, Unit, UnitId, User, UserId,
    },
    routes::AppRoutes,
    ui::{self, ACTION, CARD, INPUT, LABEL, LINK, Nav, PRIMARY, SECONDARY},
};

#[derive(Deserialize, Validate)]
pub struct AddUnitForm {
    #[serde(default)]
    #[garde(length(min = 1, max = 20))]
    pub model: String,
    #[serde(default)]
    #[garde(pattern("^[A-Za-z0-9-]{3,24}$"))]
    pub serial: String,
    #[serde(default)]
    #[garde(length(max = 3))]
    pub confirm: String,
}

flash_fields!(AddUnitForm { model => MODEL, serial => SERIAL } skip { confirm });

#[derive(Deserialize, Validate)]
pub struct MaintenanceForm {
    #[serde(default)]
    #[garde(length(min = 10, max = 10))]
    pub start: String,
    #[serde(default)]
    #[garde(length(min = 10, max = 10))]
    pub end: String,
    #[serde(default)]
    #[garde(length(min = 3, max = 200))]
    pub reason: String,
    #[serde(default)]
    #[garde(length(max = 3))]
    pub confirm: String,
}

flash_fields!(MaintenanceForm { start => START, end => END, reason => REASON } skip { confirm });

#[derive(Deserialize, Validate)]
pub struct CompleteForm {
    #[serde(default)]
    #[garde(length(max = 300))]
    pub note: String,
    #[serde(default)]
    #[garde(length(max = 3))]
    pub confirm: String,
}

flash_fields!(CompleteForm { note => NOTE } skip { confirm });

#[derive(Deserialize, Validate)]
pub struct LocationForm {
    #[serde(default)]
    #[garde(length(min = 3, max = 120))]
    pub address: String,
    #[serde(default)]
    #[garde(length(min = 3, max = 120))]
    pub hours: String,
    #[serde(default)]
    #[garde(length(max = 3))]
    pub confirm: String,
}

flash_fields!(LocationForm { address => ADDRESS, hours => HOURS } skip { confirm });

const MAX_MAINTENANCE_DAYS: i64 = 60;

fn refuse(message: impl Into<String>) -> FlashPayload {
    FlashPayload::default().with_field_error(ACTION, message)
}

async fn load_location(db: &mut Db, id: LocationId) -> Result<Location> {
    Location::filter(Location::fields().id().eq(id))
        .first()
        .exec(db)
        .await?
        .ok_or_else(|| not_found().into())
}

pub async fn add_unit(
    cx: &Cx,
    location_id: LocationId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
    form: FlashForm<AddUnitForm>,
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let location = load_location(&mut db, location_id).await?;
    let target = routes.inventory.url_static();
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
            refuse("Tick the box to confirm the new unit.").with_old(&input),
        )
        .await;
    }
    let model = match input.model.parse::<ItemModelId>() {
        Ok(id) => {
            ItemModel::filter(ItemModel::fields().id().eq(id))
                .first()
                .exec(&mut tx)
                .await?
        }
        Err(_) => None,
    };
    let Some(model) = model else {
        tx.rollback().await?;
        return Flash::redirect_field_error(
            cx,
            target,
            &input,
            AddUnitForm::MODEL,
            "Choose a model.",
        )
        .await;
    };
    let now = tx.now_utc();
    let serial = input.serial.trim().to_uppercase();
    let unit = match Unit::create()
        .model_id(model.id)
        .location_id(location.id)
        .serial(serial.clone())
        .condition(Condition::Good)
        .version(1)
        .created_at(now)
        .exec(&mut tx)
        .await
    {
        Ok(unit) => unit,
        Err(err) if err.is_unique_violation() => {
            tx.rollback().await?;
            return Flash::redirect_field_error(
                cx,
                target,
                &input,
                AddUnitForm::SERIAL,
                "That serial is already registered.",
            )
            .await;
        }
        Err(err) => return Err(err.into()),
    };
    ConditionRecord::create()
        .unit_id(unit.id)
        .loan_id(None)
        .event("added to inventory")
        .condition(Condition::Good)
        .note(format!("Shelved at {}", location.name))
        .staff_id(staff)
        .created_at(now)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        target,
        FlashPayload::message(format!("Added {} serial {serial}.", model.name)),
    )
    .await
}

pub async fn update_location(
    cx: &Cx,
    location_id: LocationId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
    form: FlashForm<LocationForm>,
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let location = load_location(&mut db, location_id).await?;
    let target = routes.inventory.url_static();
    let mut tx = db.begin().await?;
    identity
        .authorize_in(&mut tx, OperateDesk, &location)
        .await?;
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
            refuse("Tick the box to publish the new desk details.").with_old(&input),
        )
        .await;
    }
    Location::filter(Location::fields().id().eq(location.id))
        .update()
        .address(input.address.trim())
        .hours(input.hours.trim())
        .exec(&mut tx)
        .await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        target,
        FlashPayload::message(format!("Updated {} details.", location.name)),
    )
    .await
}

async fn unit_in(
    db: &mut dyn toasty::Executor,
    location: LocationId,
    unit: UnitId,
) -> Result<Unit> {
    Unit::filter(Unit::fields().id().eq(unit))
        .filter(Unit::fields().location_id().eq(location))
        .first()
        .exec(db)
        .await?
        .ok_or_else(|| not_found().into())
}

pub async fn schedule_maintenance(
    cx: &Cx,
    (location_id, unit_id): (LocationId, UnitId),
    routes: AppRoutes,
    (mut db, auth, notice): (Db, Auth<BorrowAuth>, Job<SendNotice>),
    form: FlashForm<MaintenanceForm>,
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let location = load_location(&mut db, location_id).await?;
    let target = routes.unit.url((location_id, unit_id))?;
    let mut tx = db.begin().await?;
    let proof = identity
        .authorize_in(&mut tx, OperateDesk, &location)
        .await?;
    let staff = proof.user().id;
    let unit = unit_in(&mut tx, location.id, unit_id).await?;
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            tx.rollback().await?;
            return Flash::redirect_invalid(cx, target, invalid).await;
        }
    };
    let today = calendar::today(tx.now_utc());
    let start = calendar::parse_date(&input.start).filter(|d| *d >= today);
    let end = calendar::parse_date(&input.end);
    let problem = match (start, end) {
        (None, _) => Some((MaintenanceForm::START, "Start today or later.".to_owned())),
        (_, None) => Some((MaintenanceForm::END, "Pick an end date.".to_owned())),
        (Some(s), Some(e)) if e <= s => Some((
            MaintenanceForm::END,
            "The window ends after it starts (end date is exclusive).".to_owned(),
        )),
        (Some(s), Some(e)) if calendar::days_between(s, e) > MAX_MAINTENANCE_DAYS => Some((
            MaintenanceForm::END,
            format!(
                "Windows are at most {MAX_MAINTENANCE_DAYS} days; open a repair for longer work."
            ),
        )),
        _ => None,
    };
    if let Some((field, message)) = problem {
        tx.rollback().await?;
        return Flash::redirect_field_error(cx, target, &input, field, message).await;
    }
    if !confirmed(Some(input.confirm.as_str())) {
        tx.rollback().await?;
        return Flash::put_redirect(
            cx,
            target,
            refuse("Tick the box: bookings in this window will be moved or flagged.")
                .with_old(&input),
        )
        .await;
    }
    let (Some(start), Some(end)) = (start, end) else {
        unreachable!("validated above")
    };
    match domain::schedule_maintenance(
        &mut tx,
        &notice,
        &unit,
        start,
        end,
        input.reason.trim(),
        staff,
    )
    .await?
    {
        Ok(moved) => {
            tx.commit().await?;
            let shifted = moved
                .iter()
                .filter(|(_, r)| matches!(r, Reassignment::Moved { .. }))
                .count();
            let flagged = moved
                .iter()
                .filter(|(_, r)| *r == Reassignment::Attention)
                .count();
            Flash::put_redirect(
                cx,
                target,
                FlashPayload::message(format!(
                    "Maintenance scheduled for serial {} from {} to {}. {shifted} booking(s) moved, {flagged} need attention.",
                    unit.serial,
                    calendar::fmt_date(start),
                    calendar::fmt_date(end)
                )),
            )
            .await
        }
        Err(refusal) => {
            tx.rollback().await?;
            let message = match refusal {
                MaintenanceRefusal::OnLoanUntil(due) => format!(
                    "Serial {} is on loan in that window (due {}). Start the window after it comes back.",
                    unit.serial,
                    calendar::fmt_instant(due)
                ),
                MaintenanceRefusal::UnitNotGood => format!(
                    "Serial {} is already out of service for repair.",
                    unit.serial
                ),
            };
            Flash::redirect_field_error(cx, target, &input, ACTION, message).await
        }
    }
}

pub async fn complete_maintenance(
    cx: &Cx,
    (location_id, maintenance_id): (LocationId, MaintenanceId),
    routes: AppRoutes,
    (mut db, auth, notice): (Db, Auth<BorrowAuth>, Job<SendNotice>),
    form: FlashForm<CompleteForm>,
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let location = load_location(&mut db, location_id).await?;
    let mut tx = db.begin().await?;
    let proof = identity
        .authorize_in(&mut tx, OperateDesk, &location)
        .await?;
    let staff = proof.user().id;
    let window = Maintenance::filter(Maintenance::fields().id().eq(maintenance_id))
        .filter(Maintenance::fields().location_id().eq(location.id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let target = routes.unit.url((location.id, window.unit_id))?;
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
            refuse("Tick the box to confirm the work is finished.").with_old(&input),
        )
        .await;
    }
    let payload =
        match domain::complete_maintenance(&mut tx, &notice, &window, &input.note, staff).await? {
            Some((serial, placed)) => {
                let mut message = match window.kind {
                    MaintenanceKind::Repair => {
                        format!("Repair closed. Serial {serial} is bookable again.")
                    }
                    MaintenanceKind::Planned => format!("Maintenance on serial {serial} closed."),
                };
                if placed > 0 {
                    message.push_str(&format!(" {placed} waiting booking(s) now have a unit."));
                }
                FlashPayload::message(message)
            }
            None => refuse("That window is already closed. Nothing changed."),
        };
    tx.commit().await?;
    Flash::put_redirect(cx, target, payload).await
}

struct UnitRow {
    unit: Unit,
    model: String,
    state: String,
}

pub fn inventory(cx: &Cx, routes: AppRoutes, deps: (Db, Auth<BorrowAuth>)) -> BoxView<'_> {
    view! {
        let page = inventory_page(cx, routes, deps).await?;
        (page)
    }
    .boxed()
}

async fn inventory_page(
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
    let csrf = identity.csrf_token()?.to_owned();
    let now = super::now(cx)?;
    let models = models_by_id(&mut db).await?;
    let mut model_list: Vec<ItemModel> = models.values().cloned().collect();
    model_list.sort_by_key(|m| m.id);
    let units = Unit::filter(Unit::fields().location_id().eq(location.id))
        .order_by(Unit::fields().id().asc())
        .exec(&mut db)
        .await?;
    let mut rows = Vec::new();
    for unit in units {
        let active = Reservation::filter(Reservation::fields().unit_id().eq(Some(unit.id)))
            .filter(
                Reservation::fields()
                    .status()
                    .eq(ReservationStatus::Collected),
            )
            .first()
            .exec(&mut db)
            .await?;
        let state = match (&unit.condition, active) {
            (Condition::Damaged, _) => "In repair".to_owned(),
            (Condition::Retired, _) => "Retired".to_owned(),
            (_, Some(r)) if domain::is_overdue(&r, now) => {
                format!("Overdue since {}", calendar::fmt_instant(r.due_at))
            }
            (_, Some(r)) => format!("On loan until {}", calendar::fmt_instant(r.due_at)),
            (_, None) => "On the shelf".to_owned(),
        };
        let model = models
            .get(&unit.model_id)
            .map(|m| m.name.clone())
            .unwrap_or_default();
        rows.push(UnitRow { unit, model, state });
    }
    let open = Maintenance::filter(Maintenance::fields().location_id().eq(location.id))
        .filter(Maintenance::fields().status().eq(MaintenanceStatus::Open))
        .order_by(Maintenance::fields().start_date().asc())
        .exec(&mut db)
        .await?;
    let serial_of: HashMap<UnitId, String> = rows
        .iter()
        .map(|r| (r.unit.id, r.unit.serial.clone()))
        .collect();
    let mut unit_rows = Vec::new();
    for row in rows {
        let tag = ui::condition_tag(cx, row.unit.condition).await?;
        let href = routes.unit.url((location.id, row.unit.id))?.to_string();
        unit_rows.push((row, tag, href));
    }
    let mut open_rows = Vec::new();
    for m in open {
        let href = routes.unit.url((location.id, m.unit_id))?.to_string();
        let serial = serial_of.get(&m.unit_id).cloned().unwrap_or_default();
        open_rows.push((m, serial, href));
    }
    let flash = cx.flash();
    let add_action = routes.add_unit.url(location.id)?;
    let details_action = routes.update_location.url(location.id)?;
    let add_confirm = ui::confirm_box(
        cx,
        "Add this unit to the shelf and make it bookable.".to_owned(),
        Vec::new(),
    )
    .await?;
    let details_confirm = ui::confirm_box(
        cx,
        "Publish these details on the public site.".to_owned(),
        Vec::new(),
    )
    .await?;
    let serial_errors = ui::field_errors(cx, "serial", flash.errors(AddUnitForm::SERIAL)).await?;
    let model_errors = ui::field_errors(cx, "model", flash.errors(AddUnitForm::MODEL)).await?;
    let address_errors =
        ui::field_errors(cx, "address", flash.errors(LocationForm::ADDRESS)).await?;
    let hours_errors = ui::field_errors(cx, "hours", flash.errors(LocationForm::HOURS)).await?;
    let serial_value = flash
        .old(AddUnitForm::SERIAL)
        .unwrap_or_default()
        .to_owned();
    let address_value = flash
        .old(LocationForm::ADDRESS)
        .map_or(location.address.clone(), str::to_owned);
    let hours_value = flash
        .old(LocationForm::HOURS)
        .map_or(location.hours.clone(), str::to_owned);
    let title = format!("{} inventory", location.name);
    let shell_title = title.clone();
    let body = view! {
        (ui::heading(cx, "Staff inventory", &title, "Units on this desk's shelves, their condition and any maintenance. Open a unit to schedule a window or close a repair.").await?)
        <div class="grid gap-6 lg:grid-cols-[1fr_22rem]">
            <div class="min-w-0 space-y-6">
                <section aria-labelledby="units">
                    <h2 id="units" class="font-serif text-2xl font-bold">"Units"</h2>
                    <div class="mt-3 overflow-x-auto rounded-xl border border-border bg-card">
                        <table class="w-full text-left text-sm">
                            <caption class="sr-only">"Units at this desk"</caption>
                            <thead class="border-b border-border text-xs uppercase tracking-wider text-muted-foreground">
                                <tr><th scope="col" class="px-4 py-2">"Serial"</th><th scope="col" class="px-4 py-2">"Model"</th><th scope="col" class="px-4 py-2">"Condition"</th><th scope="col" class="px-4 py-2">"Now"</th></tr>
                            </thead>
                            <tbody class="divide-y divide-border">
                                for (row, tag, href) in unit_rows {
                                    <tr>
                                        <td class="px-4 py-3"><a href=(href) class=(format!("{LINK} font-mono"))>(row.unit.serial.as_str())</a></td>
                                        <td class="px-4 py-3">(row.model.as_str())</td>
                                        <td class="px-4 py-3">(tag)</td>
                                        <td class="px-4 py-3">(row.state.as_str())</td>
                                    </tr>
                                }
                            </tbody>
                        </table>
                    </div>
                </section>
                <section aria-labelledby="maintenance">
                    <h2 id="maintenance" class="font-serif text-2xl font-bold">"Open maintenance and repairs"</h2>
                    if open_rows.is_empty() {
                        <p class="mt-2 text-sm text-muted-foreground">"Nothing open."</p>
                    }
                    <ul class="mt-3 space-y-2">
                        for (m, serial, href) in open_rows {
                            <li class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border bg-card px-4 py-3 text-sm">
                                <span>
                                    <span class="font-semibold">(if m.kind == MaintenanceKind::Repair { "Repair" } else { "Planned" })</span>
                                    " · " <span class="font-mono">(serial)</span> " · from " (calendar::fmt_date_str(&m.start_date))
                                    (m.end_date.as_deref().map(|e| format!(" until {}", calendar::fmt_date_str(e))).unwrap_or_else(|| " until closed".to_owned()))
                                    " · " (m.reason.as_str())
                                </span>
                                <a href=(href) class=(LINK)>"Open unit"</a>
                            </li>
                        }
                    </ul>
                </section>
            </div>
            <aside class="space-y-6">
                <form (add_action.form_attrs()) class=(format!("{CARD} space-y-3")) aria-labelledby="add-unit">
                    <h2 id="add-unit" class="font-serif text-xl font-bold">"Add a unit"</h2>
                    <input type="hidden" name="_csrf" value=(csrf.as_str())>
                    <div>
                        <label for="model" class=(LABEL)>"Model"</label>
                        <select id="model" name="model" class=(INPUT)>
                            for m in model_list.iter() {
                                <option value=(m.id.to_string())>(m.name.as_str())</option>
                            }
                        </select>
                        (model_errors)
                    </div>
                    <div>
                        <label for="serial" class=(LABEL)>"Serial"</label>
                        <input id="serial" name="serial" required=(true) pattern="[A-Za-z0-9-]{3,24}" value=(serial_value) class=(INPUT)>
                        (serial_errors)
                    </div>
                    (add_confirm)
                    <button type="submit" class=(PRIMARY)>"Add unit"</button>
                </form>
                <form (details_action.form_attrs()) class=(format!("{CARD} space-y-3")) aria-labelledby="desk-details">
                    <h2 id="desk-details" class="font-serif text-xl font-bold">"Desk details"</h2>
                    <input type="hidden" name="_csrf" value=(csrf.as_str())>
                    <div>
                        <label for="address" class=(LABEL)>"Address"</label>
                        <input id="address" name="address" required=(true) maxlength="120" value=(address_value) class=(INPUT)>
                        (address_errors)
                    </div>
                    <div>
                        <label for="hours" class=(LABEL)>"Opening hours"</label>
                        <input id="hours" name="hours" required=(true) maxlength="120" value=(hours_value) class=(INPUT)>
                        (hours_errors)
                    </div>
                    (details_confirm)
                    <button type="submit" class=(SECONDARY)>"Save details"</button>
                </form>
            </aside>
        </div>
    }
    .first()
    .await?;
    ui::shell(
        cx,
        &routes,
        viewer.as_ref(),
        Nav::Inventory,
        &shell_title,
        body,
    )
    .await
}

pub fn unit(
    cx: &Cx,
    params: (LocationId, UnitId),
    routes: AppRoutes,
    deps: (Db, Auth<BorrowAuth>),
) -> BoxView<'_> {
    view! {
        let page = unit_page(cx, params, routes, deps).await?;
        (page)
    }
    .boxed()
}

async fn unit_page(
    cx: &Cx,
    (location_id, unit_id): (LocationId, UnitId),
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
) -> Result<ViewHandle> {
    let viewer = viewer(cx, &auth)?;
    let identity = auth.identity(cx)?;
    let location = load_location(&mut db, location_id).await?;
    // Another desk's unit IDs are not disclosed to staff; members are refused.
    let refusal: Option<cadre::Error> = (!identity.can(ViewDesk, &location)?).then(|| {
        if identity.user().role == crate::models::Role::Staff {
            not_found().into()
        } else {
            forbidden().into()
        }
    });
    refusal.map_or(Ok(()), Err)?;
    let unit = unit_in(&mut db, location.id, unit_id).await?;
    let now = super::now(cx)?;
    let today = calendar::today(now);
    let csrf = identity.csrf_token()?.to_owned();
    let model = ItemModel::filter(ItemModel::fields().id().eq(unit.model_id))
        .first()
        .exec(&mut db)
        .await?
        .ok_or_else(not_found)?;
    let cells = domain::unit_strip(&mut db, &unit, today, 28, now).await?;
    let strip = ui::strip(cx, &format!("Serial {}", unit.serial), &cells, None).await?;
    let legend = ui::legend(cx).await?;
    let tag = ui::condition_tag(cx, unit.condition).await?;
    let records = ConditionRecord::filter(ConditionRecord::fields().unit_id().eq(unit.id))
        .order_by(ConditionRecord::fields().id().desc())
        .exec(&mut db)
        .await?;
    let windows = Maintenance::filter(Maintenance::fields().unit_id().eq(unit.id))
        .order_by(Maintenance::fields().id().desc())
        .exec(&mut db)
        .await?;
    let loans = Loan::filter(Loan::fields().unit_id().eq(unit.id))
        .order_by(Loan::fields().id().desc())
        .exec(&mut db)
        .await?;
    let mut names: HashMap<UserId, String> = HashMap::new();
    let mut people: Vec<UserId> = records.iter().map(|r| r.staff_id).collect();
    people.extend(loans.iter().map(|l| l.member_id));
    for id in people {
        if let std::collections::hash_map::Entry::Vacant(e) = names.entry(id)
            && let Some(u) = User::filter(User::fields().id().eq(id))
                .first()
                .exec(&mut db)
                .await?
        {
            e.insert(u.name);
        }
    }
    let mut window_rows = Vec::new();
    for m in windows {
        let action = if m.status == MaintenanceStatus::Open {
            let label = if m.kind == MaintenanceKind::Repair {
                "The repair is done and the kit is complete."
            } else {
                "The maintenance work is finished."
            };
            Some((
                routes.complete_maintenance.url((location.id, m.id))?,
                ui::confirm_box(cx, label.to_owned(), Vec::new()).await?,
            ))
        } else {
            None
        };
        window_rows.push((m, action));
    }
    let flash = cx.flash();
    let schedule = routes.schedule_maintenance.url((location.id, unit.id))?;
    let confirm = ui::confirm_box(
        cx,
        "Block these dates. Bookings in the window move to another unit or are flagged for staff."
            .to_owned(),
        Vec::new(),
    )
    .await?;
    let start_errors = ui::field_errors(cx, "start", flash.errors(MaintenanceForm::START)).await?;
    let end_errors = ui::field_errors(cx, "end", flash.errors(MaintenanceForm::END)).await?;
    let reason_errors =
        ui::field_errors(cx, "reason", flash.errors(MaintenanceForm::REASON)).await?;
    let start_value = flash
        .old(MaintenanceForm::START)
        .map_or_else(|| calendar::add_days(today, 1).to_string(), str::to_owned);
    let end_value = flash
        .old(MaintenanceForm::END)
        .map_or_else(|| calendar::add_days(today, 2).to_string(), str::to_owned);
    let reason_value = flash
        .old(MaintenanceForm::REASON)
        .unwrap_or_default()
        .to_owned();
    let back = routes.inventory.url_static().to_string();
    let title = format!("Serial {}", unit.serial);
    let min_date = today.to_string();
    let body = view! {
        <p class="mb-4 text-sm"><a href=(back) class=(LINK)>"← Back to inventory"</a></p>
        <div class="mb-6 flex flex-wrap items-end justify-between gap-4">
            <div>
                <p class="text-xs font-semibold uppercase tracking-widest text-accent-ink">(location.name.as_str())</p>
                <h1 class="font-mono text-3xl font-bold">(unit.serial.as_str())</h1>
                <p class="text-muted-foreground">(model.name.as_str())</p>
            </div>
            (tag)
        </div>
        <section aria-label="Next four weeks" class=(format!("{CARD} space-y-3"))>
            (strip)
            (legend)
        </section>
        <div class="mt-6 grid gap-6 lg:grid-cols-[1fr_22rem]">
            <div class="min-w-0 space-y-6">
                <section aria-labelledby="windows">
                    <h2 id="windows" class="font-serif text-xl font-bold">"Maintenance and repairs"</h2>
                    if window_rows.is_empty() {
                        <p class="mt-2 text-sm text-muted-foreground">"No maintenance recorded."</p>
                    }
                    <ul class="mt-2 space-y-3">
                        for (m, action) in window_rows {
                            <li class=(CARD) data-maintenance=(m.id.to_string())>
                                <p class="text-sm"><span class="font-semibold">(if m.kind == MaintenanceKind::Repair { "Repair" } else { "Planned window" })</span> " · " (if m.status == MaintenanceStatus::Open { "open" } else { "closed" }) " · " (calendar::fmt_date_str(&m.start_date)) (m.end_date.as_deref().map(|e| format!(" → {}", calendar::fmt_date_str(e))).unwrap_or_else(|| " → until closed".to_owned()))</p>
                                <p class="text-sm text-muted-foreground">(m.reason.as_str())</p>
                                if let Some((url, confirm)) = action {
                                    <form (url.form_attrs()) class="mt-3 space-y-3">
                                        <input type="hidden" name="_csrf" value=(csrf.as_str())>
                                        <label class="block text-sm">"Completion note" <input name="note" maxlength="300" class=(INPUT)></label>
                                        (confirm)
                                        <button type="submit" class=(PRIMARY)>(if m.kind == MaintenanceKind::Repair { "Close repair, make bookable" } else { "Close window" })</button>
                                    </form>
                                }
                            </li>
                        }
                    </ul>
                </section>
                <section aria-labelledby="history">
                    <h2 id="history" class="font-serif text-xl font-bold">"Condition history"</h2>
                    <ol class="mt-2 space-y-1 border-l-2 border-border pl-3 text-sm">
                        for r in records {
                            <li><span class="font-medium">(r.event.as_str())</span> " · " (r.condition.label()) " · " (calendar::fmt_instant(r.created_at)) " · " (names.get(&r.staff_id).cloned().unwrap_or_default()) if !r.note.is_empty() { " — " (r.note.as_str()) }</li>
                        }
                    </ol>
                </section>
                <section aria-labelledby="loan-history">
                    <h2 id="loan-history" class="font-serif text-xl font-bold">"Loans"</h2>
                    if loans.is_empty() {
                        <p class="mt-2 text-sm text-muted-foreground">"Never lent yet."</p>
                    }
                    <ul class="mt-2 divide-y divide-border rounded-xl border border-border bg-card text-sm">
                        for l in loans {
                            <li class="px-4 py-2">(names.get(&l.member_id).cloned().unwrap_or_default()) " · out " (calendar::fmt_instant(l.checked_out_at)) " · " (l.returned_at.map_or_else(|| "not returned".to_owned(), |t| format!("back {}", calendar::fmt_instant(t)))) (l.return_condition.map(|c| format!(" · {}", c.label())).unwrap_or_default())</li>
                        }
                    </ul>
                </section>
            </div>
            <aside>
                <form (schedule.form_attrs()) class=(format!("{CARD} space-y-3")) aria-labelledby="schedule">
                    <h2 id="schedule" class="font-serif text-xl font-bold">"Schedule maintenance"</h2>
                    <p class="text-sm text-muted-foreground">"Dates are Europe/Paris. The end date is exclusive, like a loan's return day."</p>
                    <input type="hidden" name="_csrf" value=(csrf.as_str())>
                    <div>
                        <label for="m-start" class=(LABEL)>"First day"</label>
                        <input id="m-start" type="date" name="start" min=(min_date.clone()) required=(true) value=(start_value) class=(INPUT)>
                        (start_errors)
                    </div>
                    <div>
                        <label for="m-end" class=(LABEL)>"Back in service on"</label>
                        <input id="m-end" type="date" name="end" min=(min_date) required=(true) value=(end_value) class=(INPUT)>
                        (end_errors)
                    </div>
                    <div>
                        <label for="m-reason" class=(LABEL)>"Reason"</label>
                        <input id="m-reason" name="reason" required=(true) maxlength="200" value=(reason_value) class=(INPUT)>
                        (reason_errors)
                    </div>
                    (confirm)
                    <button type="submit" class=(PRIMARY)>"Schedule"</button>
                </form>
            </aside>
        </div>
    }
    .first()
    .await?;
    ui::shell(cx, &routes, viewer.as_ref(), Nav::Inventory, &title, body).await
}
