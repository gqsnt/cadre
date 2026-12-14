//! Public programme: home, filtered class list, workshop and instructor pages.

use cadre::prelude::*;
use garde::Validate;
use jiff::{ToSpan, civil::Date};
use serde::{Deserialize, Serialize};
use topcoat::{
    router::error::not_found,
    view::{BoxView, ViewExt, view},
};

use crate::{
    art,
    auth::AtelierAuth,
    button::{ButtonSize, ButtonVariant, button_variants},
    catalog::{self, Listing, ListingFilter},
    models::{
        Booking, BookingStatus, ClassSession, Discipline, Instructor, SessionId, SessionStatus,
        Workshop,
    },
    routes::AppRoutes,
    time::{duration_label, local_date, local_range},
    views::{availability, empty_state, field_errors, initials, layout, listing_row, programme},
};

pub const PAGE_SIZE: usize = 8;

fn known_discipline(value: &str, _: &()) -> garde::Result {
    if value.is_empty() || Discipline::from_key(value).is_some() {
        Ok(())
    } else {
        Err(garde::Error::new("Choose one of the listed categories."))
    }
}

fn known_date(value: &str, _: &()) -> garde::Result {
    if value.is_empty() || value.parse::<Date>().is_ok() {
        Ok(())
    } else {
        Err(garde::Error::new("Use a date like 2026-12-19."))
    }
}

/// `/workshops` query string. Every field is optional and bounded.
#[derive(Debug, Default, Clone, Serialize, Deserialize, Validate)]
pub struct ProgrammeQuery {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(length(max = 80))]
    pub q: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(custom(known_discipline))]
    pub discipline: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(custom(known_date))]
    pub date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(inner(range(min = 1, max = 500)))]
    pub page: Option<u32>,
}

impl ProgrammeQuery {
    fn filter(&self) -> ListingFilter {
        ListingFilter {
            query: Some(self.q.trim().to_owned()).filter(|q| !q.is_empty()),
            discipline: Discipline::from_key(&self.discipline),
            date: self.date.parse().ok(),
            ..ListingFilter::default()
        }
    }

    fn with(&self, f: impl FnOnce(&mut Self)) -> Self {
        let mut next = self.clone();
        next.page = None;
        f(&mut next);
        next
    }
}

/// `/workshops/{slug}?selected=ID` remembers the date a guest picked before signing in.
#[derive(Debug, Default, Clone, Serialize, Deserialize, Validate)]
pub struct SelectedQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub selected: Option<SessionId>,
}

pub fn home(cx: &Cx, routes: AppRoutes, (mut db, auth): (Db, Auth<AtelierAuth>)) -> BoxView<'_> {
    let r = routes.clone();
    let body = view! {
        let now = now_utc(cx)?;
        let upcoming = catalog::listings(&mut db, now, &ListingFilter::default()).await?;
        let week_end = now.checked_add(jiff::SignedDuration::from_hours(24 * 7))?;
        let this_week: Vec<Listing> = upcoming.iter().filter(|l| l.session.starts_at < week_end).take(10).cloned().collect();
        let instructors = Instructor::all().exec(&mut db).await?;
        let programme_view = programme(cx, &r, &this_week, now);
        <section class="grid items-center gap-8 md:grid-cols-[1.1fr_1fr]">
            <div class="flex flex-col gap-5">
                <p class="text-sm font-semibold uppercase tracking-widest text-primary">"Free classes · Paris 11e"</p>
                <h1 class="text-4xl font-semibold leading-tight md:text-5xl">"Make something with your hands this week."</h1>
                <p class="max-w-prose text-lg text-muted-foreground">"Atelier is a neighbourhood studio. Our makers run small free classes in ceramics, photography, woodworking and cooking. Pick a date, reserve a seat, and if a class is full we can book you automatically when a seat opens."</p>
                <div class="flex flex-wrap gap-3">
                    <a href=(r.workshops.url_static()) class=(button_variants(ButtonVariant::Primary, ButtonSize::Lg))>"Browse the programme"</a>
                    <a href=(r.signup.url_static()) class=(button_variants(ButtonVariant::Outline, ButtonSize::Lg))>"Create a free account"</a>
                </div>
            </div>
            <div class="overflow-hidden rounded-[2rem]">(art::hero())</div>
        </section>
        <section aria-labelledby="crafts" class="mt-14">
            <h2 id="crafts" class="mb-4 text-2xl font-semibold">"Four crafts, one workbench"</h2>
            <ul class="grid grid-cols-2 gap-4 md:grid-cols-4">
                for d in Discipline::ALL {
                    let href = r.workshops.url_static().with_query(&ProgrammeQuery { discipline: d.key().into(), ..ProgrammeQuery::default() })?;
                    <li>
                        <a href=(href) class="group flex flex-col overflow-hidden rounded-2xl border border-border bg-card no-underline shadow-card hover:border-primary">
                            <span class="block aspect-[4/3]">(art::discipline(d))</span>
                            <span class="px-4 py-3 font-serif text-lg font-semibold group-hover:underline">(d.label())</span>
                        </a>
                    </li>
                }
            </ul>
        </section>
        <section aria-labelledby="week" class="mt-14 grid gap-10 lg:grid-cols-[2fr_1fr]">
            <div>
                <h2 id="week" class="mb-4 text-2xl font-semibold">"The next seven days"</h2>
                if this_week.is_empty() {
                    (empty_state(cx, "Nothing scheduled this week", "New dates are added every week. The full programme shows everything ahead.", Some((r.workshops.url_static().to_string(), "See all dates"))))
                } else {
                    (programme_view)
                }
            </div>
            <aside aria-labelledby="makers">
                <h2 id="makers" class="mb-4 text-2xl font-semibold">"Our makers"</h2>
                <ul class="flex flex-col gap-3">
                    for i in instructors {
                        let href = r.instructor.url(i.slug.clone())?;
                        <li class="flex items-center gap-3 rounded-2xl border border-border bg-card p-3">
                            <span aria-hidden="true" class="grid size-12 place-items-center rounded-full bg-clay font-serif text-lg">(initials(&i.name))</span>
                            <span class="flex flex-col"><a href=(href) class="font-semibold">(i.name)</a><span class="text-sm text-muted-foreground">(i.craft)</span></span>
                        </li>
                    }
                </ul>
            </aside>
        </section>
    }
    .boxed();
    layout(cx, &routes, &auth, "Free workshops in Paris", body)
}

pub fn workshops(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<AtelierAuth>),
) -> BoxView<'_> {
    let r = routes.clone();
    let body = view! {
        let query: Validated<ProgrammeQuery> = Validated::from_query(cx)?;
        let query = query.into_inner();
        let now = now_utc(cx)?;
        let all = catalog::listings(&mut db, now, &query.filter()).await?;
        let total = all.len();
        let pages = total.div_ceil(PAGE_SIZE).max(1);
        let page = (query.page.unwrap_or(1) as usize).min(pages);
        let shown: Vec<Listing> = all.into_iter().skip((page - 1) * PAGE_SIZE).take(PAGE_SIZE).collect();
        let today = local_date(now);
        let days: Vec<Date> = (0..14).filter_map(|n| today.checked_add(n.days()).ok()).collect();
        let base = r.workshops.url_static();
        let prev = if page > 1 { Some(base.clone().with_query(&query.with(|q| q.page = Some((page - 1) as u32)))?) } else { None };
        let next = if page < pages { Some(base.clone().with_query(&query.with(|q| q.page = Some((page + 1) as u32)))?) } else { None };
        let clear = base.clone();
        let summary = format!("{total} class(es) found · page {page} of {pages}");
        let filtered = !query.q.is_empty() || !query.discipline.is_empty() || !query.date.is_empty();
        let listing_view = programme(cx, &r, &shown, now);
        <div class="flex flex-col gap-6">
            <header>
                <h1 class="text-3xl font-semibold">"Programme"</h1>
                <p class="text-muted-foreground">"Upcoming classes, by day. Times are Paris time."</p>
            </header>
            <form method="get" action=(base.to_string()) role="search" class="panel grid gap-4 md:grid-cols-[2fr_1fr_1fr_auto] md:items-end">
                <label class="field">"Search"
                    <input class="input" type="search" name="q" value=(query.q.clone()) maxlength="80" placeholder="wheel, portrait, bread…">
                </label>
                <label class="field">"Category"
                    <select class="input" name="discipline">
                        <option value="">"All crafts"</option>
                        for d in Discipline::ALL {
                            <option value=(d.key()) selected=(query.discipline == d.key())>(d.label())</option>
                        }
                    </select>
                </label>
                <label class="field">"Date"
                    <input class="input" type="date" name="date" value=(query.date.clone())>
                </label>
                <button type="submit" class=(button_variants(ButtonVariant::Primary, ButtonSize::Lg))>"Filter"</button>
            </form>
            <nav aria-label="Pick a day" class="-mx-4 overflow-x-auto px-4">
                <ul class="flex gap-2">
                    for d in days {
                        let on = query.date == d.to_string();
                        let href = base.clone().with_query(&query.with(|q| q.date = d.to_string()))?;
                        <li>
                            <a href=(href) aria-current=(if on { "date" } else { "false" }) class=(if on { "chip chip-on no-underline" } else { "chip no-underline" })>
                                (d.strftime("%a %-d").to_string())
                            </a>
                        </li>
                    }
                </ul>
            </nav>
            <div class="flex flex-wrap items-center justify-between gap-2">
                <p role="status" class="text-sm text-muted-foreground">(summary)</p>
                if filtered {
                    <a href=(clear) class="text-sm font-medium underline">"Clear filters"</a>
                }
            </div>
            if shown.is_empty() {
                (empty_state(cx, "No classes match", "Try another day or category, or clear the filters to see the whole programme.", Some((r.workshops.url_static().to_string(), "Clear filters"))))
            } else {
                (listing_view)
            }
            <nav aria-label="Pagination" class="flex justify-between">
                if let Some(prev) = prev {
                    <a rel="prev" href=(prev) class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>"← Earlier"</a>
                } else { <span></span> }
                if let Some(next) = next {
                    <a rel="next" href=(next) class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>"Later →"</a>
                }
            </nav>
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Programme", body)
}

pub fn workshop(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<AtelierAuth>),
) -> BoxView<'_> {
    let r = routes.clone();
    let a = auth;
    let body = view! {
        let selected: Validated<SelectedQuery> = Validated::from_query(cx)?;
        let selected = selected.into_inner().selected;
        let workshop = Workshop::filter(Workshop::fields().slug().eq(slug.clone())).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let now = now_utc(cx)?;
        let filter = ListingFilter { workshop: Some(workshop.id), include_cancelled: true, ..ListingFilter::default() };
        let listings = catalog::listings(&mut db, now, &filter).await?;
        let identity = a.try_identity(cx)?;
        let user_id = identity.as_ref().map(|i| i.user().id);
        let csrf = match &identity { Some(i) => Some(i.csrf_token()?.to_owned()), None => None };
        let mine: Vec<Booking> = match user_id {
            Some(uid) => Booking::filter(Booking::fields().user_id().eq(uid)).exec(&mut db).await?,
            None => Vec::new(),
        };
        let flash = cx.flash();
        let back = r.workshop.url(slug.clone())?;
        let past_count = ClassSession::filter(ClassSession::fields().workshop_id().eq(workshop.id))
            .filter(ClassSession::fields().starts_at().le(now))
            .exec(&mut db).await?.len();
        let rows: Vec<BoxView<'_>> = {
        let mut rows = Vec::new();
        for l in &listings {
            let my_booking = mine.iter().find(|b| b.session_id == l.session.id && b.status.is_active()).cloned();
            let position = match &my_booking {
                Some(b) if b.status == BookingStatus::Waiting => {
                    let (_, queue) = catalog::roster(&mut db, l.session.id).await?;
                    queue.iter().position(|q| q.id == b.id).map(|p| p + 1)
                }
                _ => None,
            };
            rows.push(class_actions(cx, &r, l, now, ClassActionState {
                csrf: csrf.clone(),
                my_booking,
                queue_position: position,
                is_selected: selected == Some(l.session.id),
                consent_errors: if selected == Some(l.session.id) { flash.errors("auto_promote").into_iter().map(|e| e.to_string()).collect() } else { Vec::new() },
                back: back.to_string(),
                slug: slug.clone(),
            })?);
        }
        rows
        };
        let instructor_links: Vec<(String, String)> = {
            let mut seen = Vec::new();
            for l in &listings {
                if !seen.iter().any(|(n, _): &(String, String)| *n == l.instructor.name) {
                    seen.push((l.instructor.name.clone(), r.instructor.url(l.instructor.slug.clone())?.to_string()));
                }
            }
            seen
        };
        <div class="flex flex-col gap-8">
            <p><a href=(r.workshops.url_static()) class="text-sm font-medium underline">"← Back to the programme"</a></p>
            <section class="grid gap-6 md:grid-cols-[1fr_1.2fr] md:items-start">
                <div class="aspect-[4/3] overflow-hidden rounded-[2rem] border border-border">(art::discipline(workshop.discipline))</div>
                <div class="flex flex-col gap-4">
                    <p class="text-sm font-semibold uppercase tracking-widest text-primary">(workshop.discipline.label()) " · " (workshop.level.label())</p>
                    <h1 class="text-4xl font-semibold">(workshop.title.clone())</h1>
                    <p class="text-lg">(workshop.summary.clone())</p>
                    <dl class="grid gap-3 text-sm sm:grid-cols-2">
                        <div class="panel p-3"><dt class="font-semibold">"Duration"</dt><dd>(duration_label(workshop.duration_minutes))</dd></div>
                        <div class="panel p-3"><dt class="font-semibold">"Where"</dt><dd>(workshop.location.clone())</dd></div>
                        <div class="panel p-3"><dt class="font-semibold">"Materials"</dt><dd>(workshop.materials.clone())</dd></div>
                        <div class="panel p-3"><dt class="font-semibold">"Access"</dt><dd>(workshop.access.clone())</dd></div>
                    </dl>
                    if !instructor_links.is_empty() {
                        <p class="text-sm">"Taught by "
                            for (name, href) in instructor_links { <a href=(href) class="font-semibold underline">(name)</a> " " }
                        </p>
                    }
                </div>
            </section>
            <section aria-labelledby="dates">
                <h2 id="dates" class="mb-1 text-2xl font-semibold">"Dates"</h2>
                <p class="mb-4 text-sm text-muted-foreground">"Paris time. Changes close when a class starts. " (past_count) " earlier date(s) already held."</p>
                if rows.is_empty() {
                    (empty_state(cx, "No upcoming dates yet", "This workshop is between sessions. Other crafts have dates this week.", Some((r.workshops.url_static().to_string(), "See the programme"))))
                } else {
                    <ul class="flex flex-col gap-3">
                        for row in rows { (row) }
                    </ul>
                }
            </section>
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Workshop", body)
}

pub struct ClassActionState {
    pub csrf: Option<String>,
    pub my_booking: Option<Booking>,
    pub queue_position: Option<usize>,
    pub is_selected: bool,
    pub consent_errors: Vec<String>,
    pub back: String,
    pub slug: String,
}

/// One date with the action that applies to the visitor: sign in, reserve, queue, or status.
fn class_actions<'a>(
    cx: &'a Cx,
    r: &AppRoutes,
    l: &Listing,
    now: jiff::Timestamp,
    st: ClassActionState,
) -> cadre::Result<BoxView<'a>> {
    let (label, badge) = availability(l.session.status, l.session.starts_at, now, l.seats);
    let when = local_range(l.session.starts_at, l.session.ends_at);
    let instructor = l.instructor.name.clone();
    let instructor_href = r.instructor.url(l.instructor.slug.clone())?.to_string();
    let reserve = r.reserve.url(l.session.id)?.form_attrs();
    let waitlist = r.waitlist.url(l.session.id)?.form_attrs();
    let bookings = r.bookings.url_static().to_string();
    let next = AuthNext {
        workshop: Some(st.slug.clone()),
        selected: Some(l.session.id),
    };
    let login = r.login.url_static().with_query(&next)?.to_string();
    let signup = r.signup.url_static().with_query(&next)?.to_string();
    let open = l.session.status == SessionStatus::Scheduled && now < l.session.starts_at;
    let walk_in = l.seats.open_to_walk_ins();
    let cancelled_reason = (l.session.status == SessionStatus::Cancelled)
        .then(|| l.session.cancel_reason.clone().unwrap_or_default());
    let consent_id = format!("consent-{}", l.session.id);
    let anchor = format!("class-{}", l.session.id);
    let ring = if st.is_selected {
        "ring-2 ring-primary"
    } else {
        ""
    };
    let ClassActionState {
        csrf,
        my_booking,
        queue_position,
        consent_errors,
        ..
    } = st;
    let _ = st.back;
    Ok(view! {
        <li id=(anchor) class=(format!("panel flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between {ring}"))>
            <div class="flex flex-col gap-1">
                <p class="font-semibold">(when)</p>
                <p class="text-sm text-muted-foreground">"with " <a href=(instructor_href) class="underline">(instructor)</a></p>
                <p><span class=(badge)>(label)</span></p>
                if let Some(reason) = cancelled_reason {
                    <p class="text-sm">"Cancelled by the studio: " (reason)</p>
                }
            </div>
            <div class="flex flex-col gap-2 sm:items-end">
                if !open {
                    <p class="text-sm text-muted-foreground">"Bookings closed"</p>
                } else if let Some(b) = my_booking {
                    if b.status == BookingStatus::Confirmed {
                        <p class="text-sm font-semibold text-sage">"You have a seat."</p>
                    } else {
                        <p class="text-sm font-semibold">"You are number " (queue_position.unwrap_or(0)) " on the waiting list."</p>
                    }
                    <a href=(bookings) class="text-sm underline">"Manage in My bookings"</a>
                } else if let Some(token) = csrf {
                    if walk_in {
                        <form (reserve)>
                            <input type="hidden" name="_csrf" value=(token)>
                            <button type="submit" class=(button_variants(ButtonVariant::Primary, ButtonSize::Lg))>"Reserve a seat"</button>
                        </form>
                    } else {
                        <form (waitlist) class="flex max-w-xs flex-col gap-2">
                            <input type="hidden" name="_csrf" value=(token)>
                            <label class="flex items-start gap-2 text-sm">
                                <input id=(consent_id.clone()) type="checkbox" name="auto_promote" value="true" required=(true) class="mt-1 size-4" aria-describedby=(format!("{consent_id}-error"))>
                                <span>"Book me automatically if a seat opens. I'll get an email and can cancel from My bookings."</span>
                            </label>
                            (field_errors(cx, consent_errors, &consent_id))
                            <button type="submit" class=(button_variants(ButtonVariant::Secondary, ButtonSize::Md))>"Join the waiting list"</button>
                        </form>
                    }
                } else {
                    <a href=(signup) class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))>"Join free to book"</a>
                    <a href=(login) class="text-sm underline">"I have an account"</a>
                }
            </div>
        </li>
    }
    .boxed())
}

/// Where to return after signing in: a workshop page and the date that was picked.
#[derive(Debug, Default, Clone, Serialize, Deserialize, Validate)]
pub struct AuthNext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(inner(length(max = 80)))]
    pub workshop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub selected: Option<SessionId>,
}

pub fn instructor(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<AtelierAuth>),
) -> BoxView<'_> {
    let r = routes.clone();
    let body = view! {
        let profile = Instructor::filter(Instructor::fields().slug().eq(slug.clone())).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let now = now_utc(cx)?;
        let listings = catalog::listings(&mut db, now, &ListingFilter { instructor: Some(profile.id), ..ListingFilter::default() }).await?;
        let taught: Vec<(String, String, Discipline)> = {
            let mut taught = Vec::new();
            for l in &listings {
                if !taught.iter().any(|(t, _, _): &(String, String, Discipline)| *t == l.workshop.title) {
                    taught.push((l.workshop.title.clone(), r.workshop.url(l.workshop.slug.clone())?.to_string(), l.workshop.discipline));
                }
            }
            taught
        };
        let rows: Vec<BoxView<'_>> = listings.iter().map(|l| listing_row(cx, &r, l, now)).collect();
        <div class="flex flex-col gap-8">
            <p><a href=(r.workshops.url_static()) class="text-sm font-medium underline">"← Back to the programme"</a></p>
            <section class="flex flex-col gap-4 sm:flex-row sm:items-center">
                <span aria-hidden="true" class="grid size-24 shrink-0 place-items-center rounded-full bg-clay font-serif text-4xl">(initials(&profile.name))</span>
                <div>
                    <h1 class="text-4xl font-semibold">(profile.name.clone())</h1>
                    <p class="text-lg text-primary">(profile.craft.clone())</p>
                    <p class="mt-2 max-w-prose">(profile.bio.clone())</p>
                </div>
            </section>
            if !taught.is_empty() {
                <section aria-labelledby="work">
                    <h2 id="work" class="mb-3 text-2xl font-semibold">"Workshops"</h2>
                    <ul class="grid grid-cols-2 gap-4 md:grid-cols-4">
                        for (title, href, d) in taught {
                            <li><a href=(href) class="flex flex-col overflow-hidden rounded-2xl border border-border bg-card no-underline">
                                <span class="block aspect-[4/3]">(art::discipline(d))</span>
                                <span class="px-3 py-2 font-semibold">(title)</span>
                            </a></li>
                        }
                    </ul>
                </section>
            }
            <section aria-labelledby="next">
                <h2 id="next" class="mb-3 text-2xl font-semibold">"Upcoming classes"</h2>
                if rows.is_empty() {
                    (empty_state(cx, "No upcoming classes", "New dates appear here as soon as the studio schedules them.", None))
                } else {
                    <ul class="flex flex-col gap-3">for row in rows { (row) }</ul>
                }
            </section>
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Instructor", body)
}
