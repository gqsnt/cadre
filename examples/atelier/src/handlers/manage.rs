//! Studio administration: instructors, workshops and scheduled classes.

use cadre::{FlashPayload, FlashView, data::ToastyErrorExt, forms::FlashForm, prelude::*};
use garde::Validate;
use serde::Deserialize;
use topcoat::{
    router::error::{SeeOther, not_found},
    view::{BoxView, ViewExt, view},
};

use crate::{
    auth::{AtelierAuth, ManageStudio, Studio, ViewStudio},
    booking,
    button::{ButtonSize, ButtonVariant, button_variants},
    catalog::{self, ListingFilter},
    error::{AtelierError, domain_error},
    jobs::SendNotice,
    models::{
        Booking, ClassSession, Discipline, Instructor, InstructorId, Level, Role, SessionId,
        SessionStatus, User, Workshop, WorkshopId,
    },
    routes::AppRoutes,
    time::{local, local_range, parse_local},
    views::{Field, availability, input_field, layout},
};

type ManageDeps = (Db, Auth<AtelierAuth>);

fn slug_rule(value: &str, _: &()) -> garde::Result {
    let ok = (2..=60).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !value.starts_with('-')
        && !value.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "Use 2–60 lowercase letters, digits and hyphens, like wheel-basics.",
        ))
    }
}

fn optional_email(value: &str, _: &()) -> garde::Result {
    if value.trim().is_empty() || (value.contains('@') && value.len() <= 200) {
        Ok(())
    } else {
        Err(garde::Error::new(
            "Enter the member's account email, or leave it empty.",
        ))
    }
}

fn discipline_rule(value: &str, _: &()) -> garde::Result {
    Discipline::from_key(value)
        .map(|_| ())
        .ok_or_else(|| garde::Error::new("Choose a craft."))
}

fn level_rule(value: &str, _: &()) -> garde::Result {
    Level::from_key(value)
        .map(|_| ())
        .ok_or_else(|| garde::Error::new("Choose a level."))
}

#[derive(Deserialize, Validate)]
pub struct InstructorForm {
    #[serde(default)]
    #[garde(length(min = 1, max = 80))]
    pub instructor_name: String,
    #[serde(default)]
    #[garde(custom(slug_rule))]
    pub instructor_slug: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 80))]
    pub craft: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 1000))]
    pub bio: String,
    #[serde(default)]
    #[garde(custom(optional_email))]
    pub account_email: String,
}

flash_fields!(InstructorForm {
    instructor_name => NAME,
    instructor_slug => SLUG,
    craft => CRAFT,
    bio => BIO,
    account_email => ACCOUNT_EMAIL,
});

#[derive(Deserialize, Validate)]
pub struct WorkshopForm {
    #[serde(default)]
    #[garde(length(min = 1, max = 100))]
    pub title: String,
    #[serde(default)]
    #[garde(custom(slug_rule))]
    pub workshop_slug: String,
    #[serde(default)]
    #[garde(custom(discipline_rule))]
    pub discipline: String,
    #[serde(default)]
    #[garde(custom(level_rule))]
    pub level: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 600))]
    pub summary: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 300))]
    pub materials: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 300))]
    pub access: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 160))]
    pub location: String,
    #[serde(default)]
    #[garde(range(min = 30, max = 480))]
    pub duration_minutes: i64,
}

flash_fields!(WorkshopForm {
    title => TITLE,
    workshop_slug => SLUG,
    discipline => DISCIPLINE,
    level => LEVEL,
    summary => SUMMARY,
    materials => MATERIALS,
    access => ACCESS,
    location => LOCATION,
    duration_minutes => DURATION = Some(duration_minutes.to_string()),
});

#[derive(Deserialize, Validate)]
pub struct ClassForm {
    #[serde(default)]
    #[garde(skip)]
    pub workshop_id: Option<WorkshopId>,
    #[serde(default)]
    #[garde(skip)]
    pub instructor_id: Option<InstructorId>,
    #[serde(default)]
    #[garde(length(min = 1, max = 10))]
    pub date: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 8))]
    pub start_time: String,
    #[serde(default)]
    #[garde(range(min = 1, max = 40))]
    pub capacity: i64,
}

flash_fields!(ClassForm {
    workshop_id => WORKSHOP = workshop_id.map(|id| id.to_string()),
    instructor_id => INSTRUCTOR = instructor_id.map(|id| id.to_string()),
    date => DATE,
    start_time => START_TIME,
    capacity => CAPACITY = Some(capacity.to_string()),
});

// ---------------------------------------------------------------- pages

pub fn manage(cx: &Cx, routes: AppRoutes, (mut db, auth): ManageDeps) -> BoxView<'_> {
    let r = routes.clone();
    let a = auth;
    let body = view! {
        let identity = a.identity(cx)?;
        let _proof = identity.authorize_read(ViewStudio, &Studio)?;
        let csrf = identity.csrf_token()?.to_owned();
        let flash = cx.flash();
        let now = now_utc(cx)?;
        let classes = catalog::listings(&mut db, now, &ListingFilter { include_cancelled: true, ..ListingFilter::default() }).await?;
        let instructors = Instructor::all().order_by(Instructor::fields().name().asc()).exec(&mut db).await?;
        let workshops = Workshop::all().order_by(Workshop::fields().title().asc()).exec(&mut db).await?;
        let class_form = class_form(cx, &flash, &csrf, r.create_class.url_static().form_attrs(), &workshops, &instructors);
        let instructor_form = instructor_form(cx, &flash, &csrf, r.create_instructor.url_static().form_attrs(), None, None, "Add instructor");
        let workshop_form = workshop_form(cx, &flash, &csrf, r.create_workshop.url_static().form_attrs(), None, "Add workshop");
        <div class="flex flex-col gap-10">
            <header>
                <h1 class="text-3xl font-semibold">"Studio admin"</h1>
                <p class="text-muted-foreground">"Schedule dates, assign instructors and change capacity. Capacity can never drop below confirmed seats; increases promote the waiting list first."</p>
            </header>
            <section aria-labelledby="schedule" class="grid gap-6 lg:grid-cols-[1.4fr_1fr]">
                <div>
                    <h2 id="schedule" class="mb-3 text-2xl font-semibold">"Upcoming classes"</h2>
                    <ul class="flex flex-col gap-2">
                        for l in classes {
                            let (label, badge) = availability(l.session.status, l.session.starts_at, now, l.seats);
                            let edit = r.edit_class.url(l.session.id)?;
                            let roster = r.roster.url(l.session.id)?;
                            <li class="panel flex flex-col gap-2 p-3 sm:flex-row sm:items-center sm:justify-between">
                                <div>
                                    <p class="font-semibold">(l.workshop.title.clone())</p>
                                    <p class="text-sm">(local_range(l.session.starts_at, l.session.ends_at)) " · " (l.instructor.name.clone())</p>
                                    <p class="text-sm"><span class=(badge)>(label)</span> " " (l.seats.confirmed) "/" (l.seats.capacity) " confirmed · " (l.seats.waiting) " waiting"</p>
                                </div>
                                <div class="flex gap-2">
                                    <a href=(roster) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Roster"</a>
                                    <a href=(edit) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>"Edit"</a>
                                </div>
                            </li>
                        }
                    </ul>
                </div>
                <div class="panel h-fit">
                    <h2 class="mb-3 text-xl font-semibold">"Schedule a date"</h2>
                    (class_form)
                </div>
            </section>
            <section aria-labelledby="workshops" class="grid gap-6 lg:grid-cols-[1.4fr_1fr]">
                <div>
                    <h2 id="workshops" class="mb-3 text-2xl font-semibold">"Workshops"</h2>
                    <ul class="flex flex-col gap-2">
                        for w in workshops {
                            let edit = r.edit_workshop.url(w.id)?;
                            let public = r.workshop.url(w.slug.clone())?;
                            <li class="panel flex items-center justify-between gap-2 p-3">
                                <div><p class="font-semibold">(w.title)</p><p class="text-sm text-muted-foreground">(w.discipline.label()) " · " (w.level.label())</p></div>
                                <div class="flex gap-2"><a href=(public) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"View"</a><a href=(edit) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>"Edit"</a></div>
                            </li>
                        }
                    </ul>
                </div>
                <div class="panel h-fit">
                    <h2 class="mb-3 text-xl font-semibold">"New workshop"</h2>
                    (workshop_form)
                </div>
            </section>
            <section aria-labelledby="instructors" class="grid gap-6 lg:grid-cols-[1.4fr_1fr]">
                <div>
                    <h2 id="instructors" class="mb-3 text-2xl font-semibold">"Instructors"</h2>
                    <ul class="flex flex-col gap-2">
                        for i in instructors {
                            let edit = r.edit_instructor.url(i.id)?;
                            let linked = if i.user_id.is_some() { "Has a teaching account" } else { "No account linked" };
                            <li class="panel flex items-center justify-between gap-2 p-3">
                                <div><p class="font-semibold">(i.name)</p><p class="text-sm text-muted-foreground">(i.craft) " · " (linked)</p></div>
                                <a href=(edit) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>"Edit"</a>
                            </li>
                        }
                    </ul>
                </div>
                <div class="panel h-fit">
                    <h2 class="mb-3 text-xl font-semibold">"New instructor"</h2>
                    (instructor_form)
                </div>
            </section>
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Studio admin", body)
}

fn select_field<'a>(
    cx: &'a Cx,
    label: &str,
    name: &str,
    options: Vec<(String, String)>,
    selected: String,
    errors: Vec<String>,
) -> BoxView<'a> {
    let id = format!("f-{name}");
    let label = label.to_owned();
    let name = name.to_owned();
    let errors = crate::views::field_errors(cx, errors, &id);
    view! {
        <div class="field">
            <label for=(id.clone())>(label)</label>
            <select id=(id.clone()) name=(name) class="input" required=(true) aria-describedby=(format!("{id}-error"))>
                <option value="">"Choose…"</option>
                for (value, text) in options {
                    <option selected=(value == selected) value=(value)>(text)</option>
                }
            </select>
            (errors)
        </div>
    }
    .boxed()
}

fn errors(flash: &FlashView<'_>, name: &str) -> Vec<String> {
    flash.errors(name).into_iter().map(str::to_owned).collect()
}

fn old(flash: &FlashView<'_>, name: &str, fallback: String) -> String {
    flash.old(name).map_or(fallback, str::to_owned)
}

fn class_form<'a>(
    cx: &'a Cx,
    flash: &FlashView<'_>,
    csrf: &str,
    attrs: cadre::route::FormAttrs,
    workshops: &[Workshop],
    instructors: &[Instructor],
) -> BoxView<'a> {
    let w_opts = workshops
        .iter()
        .map(|w| {
            (
                w.id.to_string(),
                format!("{} ({})", w.title, w.discipline.label()),
            )
        })
        .collect();
    let i_opts = instructors
        .iter()
        .map(|i| (i.id.to_string(), i.name.clone()))
        .collect();
    let workshop = select_field(
        cx,
        "Workshop",
        ClassForm::WORKSHOP,
        w_opts,
        old(flash, ClassForm::WORKSHOP, String::new()),
        errors(flash, ClassForm::WORKSHOP),
    );
    let instructor = select_field(
        cx,
        "Instructor",
        ClassForm::INSTRUCTOR,
        i_opts,
        old(flash, ClassForm::INSTRUCTOR, String::new()),
        errors(flash, ClassForm::INSTRUCTOR),
    );
    let date = input_field(
        cx,
        Field::new("Date (Paris)", ClassForm::DATE)
            .kind("date")
            .from_flash(flash, ""),
    );
    let time = input_field(
        cx,
        Field::new("Start time (Paris, 24 h)", ClassForm::START_TIME)
            .kind("time")
            .from_flash(flash, "10:00")
            .hint("End time follows from the workshop's duration."),
    );
    let capacity = input_field(
        cx,
        Field::new("Seats", ClassForm::CAPACITY)
            .kind("number")
            .range("1", "40")
            .from_flash(flash, "6"),
    );
    let csrf = csrf.to_owned();
    view! {
        <form (attrs) class="flex flex-col gap-3">
            <input type="hidden" name="_csrf" value=(csrf)>
            (workshop) (instructor) (date) (time) (capacity)
            <button type="submit" class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))>"Schedule"</button>
        </form>
    }
    .boxed()
}

fn instructor_form<'a>(
    cx: &'a Cx,
    flash: &FlashView<'_>,
    csrf: &str,
    attrs: cadre::route::FormAttrs,
    current: Option<&Instructor>,
    account: Option<String>,
    submit: &str,
) -> BoxView<'a> {
    let name = input_field(
        cx,
        Field::new("Name", InstructorForm::NAME)
            .from_flash(flash, current.map(|i| i.name.clone()).unwrap_or_default()),
    );
    let slug = input_field(
        cx,
        Field::new("URL name", InstructorForm::SLUG)
            .from_flash(flash, current.map(|i| i.slug.clone()).unwrap_or_default())
            .hint("Used in /instructors/…"),
    );
    let craft = input_field(
        cx,
        Field::new("Craft", InstructorForm::CRAFT)
            .from_flash(flash, current.map(|i| i.craft.clone()).unwrap_or_default()),
    );
    let bio = input_field(
        cx,
        Field::new("Short bio", InstructorForm::BIO)
            .kind("textarea")
            .from_flash(flash, current.map(|i| i.bio.clone()).unwrap_or_default()),
    );
    let email = input_field(
        cx,
        Field::new("Teaching account email", InstructorForm::ACCOUNT_EMAIL)
            .kind("email")
            .optional()
            .from_flash(flash, account.unwrap_or_default())
            .hint("Optional. Links an existing account so this person can open their rosters."),
    );
    let csrf = csrf.to_owned();
    let submit = submit.to_owned();
    view! {
        <form (attrs) class="flex flex-col gap-3">
            <input type="hidden" name="_csrf" value=(csrf)>
            (name) (slug) (craft) (bio) (email)
            <button type="submit" class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))>(submit)</button>
        </form>
    }
    .boxed()
}

fn workshop_form<'a>(
    cx: &'a Cx,
    flash: &FlashView<'_>,
    csrf: &str,
    attrs: cadre::route::FormAttrs,
    current: Option<&Workshop>,
    submit: &str,
) -> BoxView<'a> {
    let get = |f: fn(&Workshop) -> String| current.map(f).unwrap_or_default();
    let title = input_field(
        cx,
        Field::new("Title", WorkshopForm::TITLE).from_flash(flash, get(|w| w.title.clone())),
    );
    let slug = input_field(
        cx,
        Field::new("URL name", WorkshopForm::SLUG)
            .from_flash(flash, get(|w| w.slug.clone()))
            .hint("Used in /workshops/…"),
    );
    let discipline = select_field(
        cx,
        "Craft",
        WorkshopForm::DISCIPLINE,
        Discipline::ALL
            .iter()
            .map(|d| (d.key().to_owned(), d.label().to_owned()))
            .collect(),
        old(
            flash,
            WorkshopForm::DISCIPLINE,
            get(|w| w.discipline.key().to_owned()),
        ),
        errors(flash, WorkshopForm::DISCIPLINE),
    );
    let level = select_field(
        cx,
        "Level",
        WorkshopForm::LEVEL,
        Level::ALL
            .iter()
            .map(|l| (l.key().to_owned(), l.label().to_owned()))
            .collect(),
        old(
            flash,
            WorkshopForm::LEVEL,
            get(|w| w.level.key().to_owned()),
        ),
        errors(flash, WorkshopForm::LEVEL),
    );
    let summary = input_field(
        cx,
        Field::new("Summary", WorkshopForm::SUMMARY)
            .kind("textarea")
            .from_flash(flash, get(|w| w.summary.clone())),
    );
    let materials = input_field(
        cx,
        Field::new("Materials", WorkshopForm::MATERIALS)
            .from_flash(flash, get(|w| w.materials.clone())),
    );
    let access = input_field(
        cx,
        Field::new("Access", WorkshopForm::ACCESS)
            .from_flash(flash, get(|w| w.access.clone()))
            .hint("Step-free access, seating, allergens…"),
    );
    let location = input_field(
        cx,
        Field::new("Location", WorkshopForm::LOCATION)
            .from_flash(flash, get(|w| w.location.clone())),
    );
    let duration = input_field(
        cx,
        Field::new("Duration (minutes)", WorkshopForm::DURATION)
            .kind("number")
            .range("30", "480")
            .from_flash(
                flash,
                current.map_or_else(|| "120".to_owned(), |w| w.duration_minutes.to_string()),
            ),
    );
    let csrf = csrf.to_owned();
    let submit = submit.to_owned();
    view! {
        <form (attrs) class="flex flex-col gap-3">
            <input type="hidden" name="_csrf" value=(csrf)>
            (title) (slug) (discipline) (level) (summary) (materials) (access) (location) (duration)
            <button type="submit" class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))>(submit)</button>
        </form>
    }
    .boxed()
}

pub fn edit_instructor(
    cx: &Cx,
    id: InstructorId,
    routes: AppRoutes,
    (mut db, auth): ManageDeps,
) -> BoxView<'_> {
    let r = routes.clone();
    let a = auth;
    let body = view! {
        let identity = a.identity(cx)?;
        let _proof = identity.authorize_read(ViewStudio, &Studio)?;
        let csrf = identity.csrf_token()?.to_owned();
        let flash = cx.flash();
        let current = Instructor::filter(Instructor::fields().id().eq(id)).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let account = match current.user_id {
            Some(uid) => User::filter(User::fields().id().eq(uid)).first().exec(&mut db).await?.map(|u| u.email),
            None => None,
        };
        let form = instructor_form(cx, &flash, &csrf, r.update_instructor.url(id)?.form_attrs(), Some(&current), account, "Save instructor");
        let public = r.instructor.url(current.slug.clone())?;
        <div class="mx-auto flex max-w-xl flex-col gap-6">
            <p><a href=(r.manage.url_static()) class="text-sm font-medium underline">"← Back to studio admin"</a></p>
            <h1 class="text-3xl font-semibold">"Edit " (current.name.clone())</h1>
            <p><a href=(public) class="text-sm underline">"View public profile"</a></p>
            <div class="panel">(form)</div>
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Edit instructor", body)
}

pub fn edit_workshop(
    cx: &Cx,
    id: WorkshopId,
    routes: AppRoutes,
    (mut db, auth): ManageDeps,
) -> BoxView<'_> {
    let r = routes.clone();
    let a = auth;
    let body = view! {
        let identity = a.identity(cx)?;
        let _proof = identity.authorize_read(ViewStudio, &Studio)?;
        let csrf = identity.csrf_token()?.to_owned();
        let flash = cx.flash();
        let current = Workshop::filter(Workshop::fields().id().eq(id)).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let form = workshop_form(cx, &flash, &csrf, r.update_workshop.url(id)?.form_attrs(), Some(&current), "Save workshop");
        let public = r.workshop.url(current.slug.clone())?;
        <div class="mx-auto flex max-w-xl flex-col gap-6">
            <p><a href=(r.manage.url_static()) class="text-sm font-medium underline">"← Back to studio admin"</a></p>
            <h1 class="text-3xl font-semibold">"Edit " (current.title.clone())</h1>
            <p><a href=(public) class="text-sm underline">"View public page"</a></p>
            <div class="panel">(form)</div>
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Edit workshop", body)
}

pub fn edit_class(
    cx: &Cx,
    id: SessionId,
    routes: AppRoutes,
    (mut db, auth): ManageDeps,
) -> BoxView<'_> {
    let r = routes.clone();
    let a = auth;
    let body = view! {
        let identity = a.identity(cx)?;
        let _proof = identity.authorize_read(ViewStudio, &Studio)?;
        let csrf = identity.csrf_token()?.to_owned();
        let flash = cx.flash();
        let now = now_utc(cx)?;
        let session = ClassSession::filter(ClassSession::fields().id().eq(id)).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let workshop = Workshop::filter(Workshop::fields().id().eq(session.workshop_id)).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let instructors = Instructor::all().order_by(Instructor::fields().name().asc()).exec(&mut db).await?;
        let seats = catalog::seats_for(&mut db, &session).await?;
        let (label, badge) = availability(session.status, session.starts_at, now, seats);
        let starts = local(session.starts_at);
        let i_opts = instructors.iter().map(|i| (i.id.to_string(), i.name.clone())).collect();
        let instructor = select_field(cx, "Instructor", ClassForm::INSTRUCTOR, i_opts, old(&flash, ClassForm::INSTRUCTOR, session.instructor_id.to_string()), errors(&flash, ClassForm::INSTRUCTOR));
        let date = input_field(cx, Field::new("Date (Paris)", ClassForm::DATE).kind("date").from_flash(&flash, starts.date().to_string()).hint("Time can only change while nobody is booked or waiting."));
        let time = input_field(cx, Field::new("Start time (Paris, 24 h)", ClassForm::START_TIME).kind("time").from_flash(&flash, starts.strftime("%H:%M").to_string()));
        let capacity = input_field(cx, Field::new("Seats", ClassForm::CAPACITY).kind("number").range("1", "40").from_flash(&flash, session.capacity.to_string()).hint("Never below confirmed seats. Extra seats go to the waiting list first."));
        let attrs = r.update_class.url(id)?.form_attrs();
        let roster = r.roster.url(id)?;
        let open = session.status == SessionStatus::Scheduled && now < session.starts_at;
        <div class="mx-auto flex max-w-xl flex-col gap-6">
            <p><a href=(r.manage.url_static()) class="text-sm font-medium underline">"← Back to studio admin"</a></p>
            <h1 class="text-3xl font-semibold">(workshop.title.clone())</h1>
            <p>(local_range(session.starts_at, session.ends_at))</p>
            <p class="flex flex-wrap gap-2"><span class=(badge)>(label)</span><span class="badge bg-foreground/5">(seats.confirmed) " confirmed · " (seats.waiting) " waiting"</span></p>
            <p><a href=(roster) class="underline">"Open roster (attendance and cancellation)"</a></p>
            if open {
                <form (attrs) class="panel flex flex-col gap-3">
                    <input type="hidden" name="_csrf" value=(csrf)>
                    <input type="hidden" name="workshop_id" value=(session.workshop_id.to_string())>
                    (instructor) (date) (time) (capacity)
                    <button type="submit" class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))>"Save class"</button>
                </form>
            } else {
                <p class="notice">"This class has started or was cancelled, so it can no longer be edited."</p>
            }
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Edit class", body)
}

// ---------------------------------------------------------------- writes

/// Runs `f` after checking live manager authority inside the write transaction.
async fn authorize_manager(cx: &Cx, auth: &Auth<AtelierAuth>, tx: &mut Tx<'_>) -> Result<()> {
    auth.identity(cx)?
        .authorize_in(tx, ManageStudio, &Studio)
        .await
        .map(|_| ())
}

/// Finds the account to link to an instructor profile and promotes it to the instructor role.
async fn link_account(tx: &mut Tx<'_>, email: &str) -> Result<Result<Option<User>, &'static str>> {
    let email = email.trim().to_lowercase();
    if email.is_empty() {
        return Ok(Ok(None));
    }
    let Some(user) = User::filter(User::fields().email().eq(email))
        .first()
        .exec(&mut *tx)
        .await?
    else {
        return Ok(Err(
            "No account uses this email. Ask the instructor to join first.",
        ));
    };
    if user.role == Role::Member {
        User::filter(User::fields().id().eq(user.id))
            .update()
            .role(Role::Instructor)
            .exec(&mut *tx)
            .await?;
    }
    Ok(Ok(Some(user)))
}

pub async fn create_instructor(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): ManageDeps,
    form: FlashForm<InstructorForm>,
) -> Result<SeeOther> {
    save_instructor(cx, &routes, &mut db, &auth, form, None).await
}

pub async fn update_instructor(
    cx: &Cx,
    id: InstructorId,
    routes: AppRoutes,
    (mut db, auth): ManageDeps,
    form: FlashForm<InstructorForm>,
) -> Result<SeeOther> {
    save_instructor(cx, &routes, &mut db, &auth, form, Some(id)).await
}

async fn save_instructor(
    cx: &Cx,
    routes: &AppRoutes,
    db: &mut Db,
    auth: &Auth<AtelierAuth>,
    form: FlashForm<InstructorForm>,
    id: Option<InstructorId>,
) -> Result<SeeOther> {
    let back = match id {
        Some(id) => routes.edit_instructor.url(id)?,
        None => routes.manage.url_static(),
    };
    let form = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => return Flash::redirect_invalid(cx, back, invalid).await,
    };
    let mut tx = db.begin().await?;
    authorize_manager(cx, auth, &mut tx).await?;
    let account = match link_account(&mut tx, &form.account_email).await? {
        Ok(account) => account,
        Err(message) => {
            drop(tx);
            return Flash::redirect_field_error(
                cx,
                back,
                &form,
                InstructorForm::ACCOUNT_EMAIL,
                message,
            )
            .await;
        }
    };
    let user_id = account.map(|u| u.id);
    let saved = match id {
        None => Instructor::create()
            .name(form.instructor_name.trim())
            .slug(form.instructor_slug.clone())
            .craft(form.craft.trim())
            .bio(form.bio.trim())
            .user_id(user_id)
            .exec(&mut tx)
            .await
            .map(|_| ()),
        Some(id) => {
            let current = Instructor::filter(Instructor::fields().id().eq(id))
                .first()
                .exec(&mut tx)
                .await?
                .ok_or_else(not_found)?;
            Instructor::filter(Instructor::fields().id().eq(current.id))
                .update()
                .name(form.instructor_name.trim())
                .slug(form.instructor_slug.clone())
                .craft(form.craft.trim())
                .bio(form.bio.trim())
                .user_id(user_id)
                .exec(&mut tx)
                .await
        }
    };
    if let Err(err) = saved {
        drop(tx);
        if !err.is_unique_violation() {
            return Err(err.into());
        }
        // Either the slug or the account is taken; report both candidates precisely.
        let slug_taken =
            Instructor::filter(Instructor::fields().slug().eq(form.instructor_slug.clone()))
                .first()
                .exec(&mut *db)
                .await?
                .is_some_and(|i| Some(i.id) != id);
        let (field, message) = if slug_taken {
            (InstructorForm::SLUG, AtelierError::SlugTaken.message())
        } else {
            (
                InstructorForm::ACCOUNT_EMAIL,
                AtelierError::AccountAlreadyTeaches.message(),
            )
        };
        return Flash::redirect_field_error(cx, back, &form, field, message).await;
    }
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.manage.url_static(),
        FlashPayload::message(format!("Instructor {} saved.", form.instructor_name.trim())),
    )
    .await
}

pub async fn create_workshop(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): ManageDeps,
    form: FlashForm<WorkshopForm>,
) -> Result<SeeOther> {
    save_workshop(cx, &routes, &mut db, &auth, form, None).await
}

pub async fn update_workshop(
    cx: &Cx,
    id: WorkshopId,
    routes: AppRoutes,
    (mut db, auth): ManageDeps,
    form: FlashForm<WorkshopForm>,
) -> Result<SeeOther> {
    save_workshop(cx, &routes, &mut db, &auth, form, Some(id)).await
}

async fn save_workshop(
    cx: &Cx,
    routes: &AppRoutes,
    db: &mut Db,
    auth: &Auth<AtelierAuth>,
    form: FlashForm<WorkshopForm>,
    id: Option<WorkshopId>,
) -> Result<SeeOther> {
    let back = match id {
        Some(id) => routes.edit_workshop.url(id)?,
        None => routes.manage.url_static(),
    };
    let form = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => return Flash::redirect_invalid(cx, back, invalid).await,
    };
    let (Some(discipline), Some(level)) = (
        Discipline::from_key(&form.discipline),
        Level::from_key(&form.level),
    ) else {
        return Flash::redirect_field_error(
            cx,
            back,
            &form,
            WorkshopForm::DISCIPLINE,
            "Choose a craft and a level.",
        )
        .await;
    };
    let mut tx = db.begin().await?;
    authorize_manager(cx, auth, &mut tx).await?;
    let saved = match id {
        None => Workshop::create()
            .title(form.title.trim())
            .slug(form.workshop_slug.clone())
            .discipline(discipline)
            .level(level)
            .summary(form.summary.trim())
            .materials(form.materials.trim())
            .access(form.access.trim())
            .location(form.location.trim())
            .duration_minutes(form.duration_minutes)
            .exec(&mut tx)
            .await
            .map(|_| ()),
        Some(id) => {
            let current = Workshop::filter(Workshop::fields().id().eq(id))
                .first()
                .exec(&mut tx)
                .await?
                .ok_or_else(not_found)?;
            Workshop::filter(Workshop::fields().id().eq(current.id))
                .update()
                .title(form.title.trim())
                .slug(form.workshop_slug.clone())
                .discipline(discipline)
                .level(level)
                .summary(form.summary.trim())
                .materials(form.materials.trim())
                .access(form.access.trim())
                .location(form.location.trim())
                .duration_minutes(form.duration_minutes)
                .exec(&mut tx)
                .await
        }
    };
    match saved {
        Ok(()) => {
            tx.commit().await?;
            Flash::put_redirect(cx, routes.manage.url_static(), FlashPayload::message(format!("Workshop {} saved. Existing dates keep their times; new dates use the new duration.", form.title.trim()))).await
        }
        Err(err) if err.is_unique_violation() => {
            drop(tx);
            Flash::redirect_field_error(
                cx,
                back,
                &form,
                WorkshopForm::SLUG,
                AtelierError::SlugTaken.message(),
            )
            .await
        }
        Err(err) => Err(err.into()),
    }
}

/// Validates the calendar input: a real Paris local time, in the future.
fn class_start(
    form: &ClassForm,
    now: jiff::Timestamp,
) -> std::result::Result<jiff::Timestamp, (&'static str, String)> {
    let start = parse_local(&form.date, &form.start_time).map_err(|e| {
        let field = if matches!(e, crate::time::LocalTimeError::BadDate) {
            ClassForm::DATE
        } else {
            ClassForm::START_TIME
        };
        (field, e.message())
    })?;
    if start <= now {
        return Err((
            ClassForm::DATE,
            "Pick a date and time in the future.".to_owned(),
        ));
    }
    Ok(start)
}

pub async fn create_class(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): ManageDeps,
    form: FlashForm<ClassForm>,
) -> Result<SeeOther> {
    let back = routes.manage.url_static();
    let form = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => return Flash::redirect_invalid(cx, back, invalid).await,
    };
    let mut tx = db.begin().await?;
    authorize_manager(cx, &auth, &mut tx).await?;
    let now = tx.now_utc();
    let workshop = match form.workshop_id {
        Some(id) => {
            Workshop::filter(Workshop::fields().id().eq(id))
                .first()
                .exec(&mut tx)
                .await?
        }
        None => None,
    };
    let Some(workshop) = workshop else {
        drop(tx);
        return Flash::redirect_field_error(
            cx,
            back,
            &form,
            ClassForm::WORKSHOP,
            "Choose a workshop.",
        )
        .await;
    };
    let instructor = match form.instructor_id {
        Some(id) => {
            Instructor::filter(Instructor::fields().id().eq(id))
                .first()
                .exec(&mut tx)
                .await?
        }
        None => None,
    };
    let Some(instructor) = instructor else {
        drop(tx);
        return Flash::redirect_field_error(
            cx,
            back,
            &form,
            ClassForm::INSTRUCTOR,
            "Choose an instructor.",
        )
        .await;
    };
    let start = match class_start(&form, now) {
        Ok(start) => start,
        Err((field, message)) => {
            drop(tx);
            return Flash::redirect_field_error(cx, back, &form, field, message).await;
        }
    };
    let end = start.checked_add(jiff::SignedDuration::from_mins(workshop.duration_minutes))?;
    ClassSession::create()
        .workshop_id(workshop.id)
        .instructor_id(instructor.id)
        .starts_at(start)
        .ends_at(end)
        .capacity(form.capacity)
        .status(SessionStatus::Scheduled)
        .cancel_reason(None)
        .version(1)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        back,
        FlashPayload::message(format!(
            "{} scheduled for {} with {}.",
            workshop.title,
            local_range(start, end),
            instructor.name
        )),
    )
    .await
}

pub async fn update_class(
    cx: &Cx,
    id: SessionId,
    routes: AppRoutes,
    (mut db, auth, notices): (Db, Auth<AtelierAuth>, Job<SendNotice>),
    form: FlashForm<ClassForm>,
) -> Result<SeeOther> {
    let back = routes.edit_class.url(id)?;
    let form = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => return Flash::redirect_invalid(cx, back, invalid).await,
    };
    let mut tx = db.begin().await?;
    authorize_manager(cx, &auth, &mut tx).await?;
    let now = tx.now_utc();
    let session = booking::load_session(&mut tx, id).await?;
    let workshop = Workshop::filter(Workshop::fields().id().eq(session.workshop_id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let instructor = match form.instructor_id {
        Some(iid) => {
            Instructor::filter(Instructor::fields().id().eq(iid))
                .first()
                .exec(&mut tx)
                .await?
        }
        None => None,
    };
    let Some(instructor) = instructor else {
        drop(tx);
        return Flash::redirect_field_error(
            cx,
            back,
            &form,
            ClassForm::INSTRUCTOR,
            "Choose an instructor.",
        )
        .await;
    };
    let start = match class_start(&form, now) {
        Ok(start) => start,
        Err((field, message)) => {
            drop(tx);
            return Flash::redirect_field_error(cx, back, &form, field, message).await;
        }
    };
    if start != session.starts_at {
        let active = Booking::filter(Booking::fields().session_id().eq(session.id))
            .exec(&mut tx)
            .await?
            .into_iter()
            .any(|b| b.status.is_active());
        if active {
            drop(tx);
            return Flash::redirect_field_error(cx, back, &form, ClassForm::DATE, "People are booked or waiting, so the time cannot move. Cancel this class with a reason and schedule a new date instead.").await;
        }
    }
    // Capacity first (it re-checks confirmed seats and promotes the queue), then the rest.
    let promoted = match booking::change_capacity(&mut tx, &notices, &session, form.capacity).await
    {
        Ok(promoted) => promoted,
        Err(err) => {
            drop(tx);
            let Some(refusal) = domain_error(&err) else {
                return Err(err);
            };
            return Flash::redirect_field_error(
                cx,
                back,
                &form,
                ClassForm::CAPACITY,
                refusal.message(),
            )
            .await;
        }
    };
    let end = start.checked_add(jiff::SignedDuration::from_mins(workshop.duration_minutes))?;
    ClassSession::filter(ClassSession::fields().id().eq(session.id))
        .update()
        .instructor_id(instructor.id)
        .starts_at(start)
        .ends_at(end)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;
    let note = if promoted.is_empty() {
        String::new()
    } else {
        format!(
            " {} person(s) promoted from the waiting list.",
            promoted.len()
        )
    };
    Flash::put_redirect(
        cx,
        back,
        FlashPayload::message(format!("Class saved.{note}")),
    )
    .await
}
