//! Public pages: home, catalog search and item detail. Visitors see models, specs, kit,
//! desks and day counts only, never borrower details.

use cadre::{Result, prelude::*};
use garde::Validate;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use topcoat::{
    router::error::not_found,
    view::{BoxView, Unescaped, ViewExt, ViewHandle, attributes, view},
};

use super::{locations, viewer};
use crate::{
    art,
    auth::BorrowAuth,
    button::{ButtonSize, button},
    calendar::{self, Window},
    domain,
    handlers::member::ReserveForm,
    models::{Category, ItemModel, Location, Unit},
    routes::AppRoutes,
    ui::{self, CARD, INPUT, LABEL, LINK, Nav, PRIMARY, SECONDARY},
};

pub const PER_PAGE: usize = 4;
const STRIP_DAYS: i64 = 21;

#[derive(Debug, Clone, Default, Deserialize, Serialize, Validate)]
pub struct CatalogQuery {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(length(max = 10))]
    pub start: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(length(max = 10))]
    pub end: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(length(max = 20))]
    pub category: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(length(max = 40))]
    pub location: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(inner(range(min = 1, max = 500)))]
    pub page: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, Validate)]
pub struct ItemQuery {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(length(max = 10))]
    pub start: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(length(max = 10))]
    pub end: String,
}

/// Units of `model` at `location` that are free for the whole window.
async fn free_units(
    db: &mut Db,
    model: &ItemModel,
    location: &Location,
    window: Option<Window>,
    now: jiff::Timestamp,
) -> Result<(usize, usize)> {
    let units = domain::desk_units(db, model.id, location.id).await?;
    let total = units.len();
    let Some(window) = window else {
        let good = units
            .iter()
            .filter(|u| u.condition == crate::models::Condition::Good)
            .count();
        return Ok((good, total));
    };
    let mut free = 0;
    for unit in &units {
        if domain::unit_fits(db, unit, window.start, window.end, now, None).await? {
            free += 1;
        }
    }
    Ok((free, total))
}

pub fn home(cx: &Cx, routes: AppRoutes, deps: (Db, Auth<BorrowAuth>)) -> BoxView<'_> {
    view! {
        let page = home_page(cx, routes, deps).await?;
        (page)
    }
    .boxed()
}

async fn home_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
) -> Result<ViewHandle> {
    let viewer = viewer(cx, &auth)?;
    let desks = locations(&mut db).await?;
    let map = Unescaped::new_unchecked(art::DESK_MAP);
    let catalog = routes.catalog.url_static().to_string();
    let categories: Vec<(String, &'static str, &'static str)> = Category::ALL
        .iter()
        .map(|c| {
            let href = routes
                .catalog
                .url_static()
                .with_query(&CatalogQuery {
                    category: c.slug().to_owned(),
                    ..CatalogQuery::default()
                })
                .map(|u| u.to_string())
                .unwrap_or_default();
            let art = match c {
                Category::Camera => "camera",
                Category::Music => "guitar",
                Category::Camping => "tent",
            };
            (href, c.label(), art)
        })
        .collect();
    let mut tiles = Vec::new();
    for (href, label, art) in categories {
        let plate = ui::plate(cx, art, "h-28").await?;
        tiles.push((href, label, plate));
    }
    let body = view! {
        <section class="grid items-center gap-8 md:grid-cols-[1.2fr_1fr]">
            <div>
                <p class="text-xs font-semibold uppercase tracking-widest text-accent-ink">"Field guide · issue 1"</p>
                <h1 class="mt-2 font-serif text-4xl font-bold leading-tight tracking-tight sm:text-5xl">"Borrow the camera. Skip the purchase."</h1>
                <p class="mt-4 max-w-xl text-lg text-muted-foreground">"Cameras, instruments and camping kit held at two neighborhood desks. Reserve a model for one to fourteen days, collect it with your member reference, bring it back before 10:00."</p>
                <div class="mt-6 flex flex-wrap gap-3">
                    <a href=(catalog.clone()) class=(PRIMARY)>"Browse the catalog"</a>
                </div>
            </div>
            <figure class="rounded-xl border border-border bg-paper p-4 text-ink">
                (map)
                <figcaption class="mt-2 text-xs text-muted-foreground">"Both desks keep their own shelves. A booking is collected and returned at the same desk."</figcaption>
            </figure>
        </section>
        <section class="mt-12" aria-labelledby="how">
            <h2 id="how" class="font-serif text-2xl font-bold">"How a loan works"</h2>
            <ol class="mt-4 grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
                <li class=(CARD)><p class="font-serif text-3xl font-bold text-accent-ink">"1"</p><p class="font-semibold">"Find"</p><p class="text-sm text-muted-foreground">"Filter by dates, category and desk. Day strips show how many units are free."</p></li>
                <li class=(CARD)><p class="font-serif text-3xl font-bold text-accent-ink">"2"</p><p class="font-semibold">"Reserve"</p><p class="text-sm text-muted-foreground">"We hold one physical unit for your dates and give you a pickup reference."</p></li>
                <li class=(CARD)><p class="font-serif text-3xl font-bold text-accent-ink">"3"</p><p class="font-semibold">"Collect 10:00–18:00"</p><p class="text-sm text-muted-foreground">"On the first day, show your member reference. Holds not collected by 18:00 are released."</p></li>
                <li class=(CARD)><p class="font-serif text-3xl font-bold text-accent-ink">"4"</p><p class="font-semibold">"Return before 10:00"</p><p class="text-sm text-muted-foreground">"On the last day. The next borrower can collect from 10:00. Tell staff about any damage."</p></li>
            </ol>
        </section>
        <section class="mt-12" aria-labelledby="shelves">
            <h2 id="shelves" class="font-serif text-2xl font-bold">"On the shelves"</h2>
            <ul class="mt-4 grid gap-4 sm:grid-cols-3">
                for (href, label, plate) in tiles {
                    <li><a href=(href) class="block rounded-xl border border-border bg-card p-3 hover:border-foreground focus-visible:outline-2 focus-visible:outline-ring">(plate)<span class="mt-2 block font-semibold">(label)</span></a></li>
                }
            </ul>
        </section>
        <section class="mt-12" aria-labelledby="desks">
            <h2 id="desks" class="font-serif text-2xl font-bold">"Desks"</h2>
            <ul class="mt-4 grid gap-4 sm:grid-cols-2">
                for desk in desks {
                    <li class=(CARD)>
                        <p class="font-serif text-xl font-bold">(desk.name)</p>
                        <p class="text-sm">(desk.address)</p>
                        <p class="mt-1 text-sm text-muted-foreground">(desk.hours)</p>
                    </li>
                }
            </ul>
        </section>
    }
    .first()
    .await?;
    ui::shell(
        cx,
        &routes,
        viewer.as_ref(),
        Nav::Home,
        "A library of things",
        body,
    )
    .await
}

pub fn catalog(cx: &Cx, routes: AppRoutes, deps: (Db, Auth<BorrowAuth>)) -> BoxView<'_> {
    view! {
        let page = catalog_page(cx, routes, deps).await?;
        (page)
    }
    .boxed()
}

async fn catalog_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
) -> Result<ViewHandle> {
    let viewer = viewer(cx, &auth)?;
    let query: Validated<CatalogQuery> = Validated::from_query(cx)?;
    let query = query.into_inner();
    let now = super::now(cx)?;
    let desks = locations(&mut db).await?;
    let category = Category::from_slug(&query.category);
    let chosen_desks: Vec<Location> = desks
        .iter()
        .filter(|d| query.location.is_empty() || d.slug == query.location)
        .cloned()
        .collect();
    let has_dates = !query.start.is_empty() || !query.end.is_empty();
    let window = if has_dates {
        calendar::booking_window(&query.start, &query.end, now)
    } else {
        Err(calendar::WindowError {
            field: "start",
            message: String::new(),
        })
    };
    let date_problem = match (&window, has_dates) {
        (Err(e), true) => Some(e.message.clone()),
        _ => None,
    };
    let window = window.ok();
    let mut models = ItemModel::all()
        .order_by(ItemModel::fields().id().asc())
        .exec(&mut db)
        .await?;
    if let Some(category) = category {
        models.retain(|m| m.category == category);
    }
    let total = models.len();
    let pages = total.div_ceil(PER_PAGE).max(1);
    let page = query.page.unwrap_or(1).min(pages);
    let shown: Vec<ItemModel> = models
        .into_iter()
        .skip((page - 1) * PER_PAGE)
        .take(PER_PAGE)
        .collect();
    let mut cards = Vec::new();
    for model in shown {
        let mut chips = Vec::new();
        for desk in &chosen_desks {
            let (free, total) = free_units(&mut db, &model, desk, window, now).await?;
            let text = match (window, total) {
                (_, 0) => format!("{}: not stocked", desk.name),
                (Some(_), _) if free == 0 => format!("{}: none free for these dates", desk.name),
                (Some(_), _) => format!("{}: {free} free for these dates", desk.name),
                (None, _) => format!("{}: {free} of {total} in service", desk.name),
            };
            chips.push((text, free > 0));
        }
        let href = routes
            .item
            .url(model.slug.clone())?
            .with_query(&ItemQuery {
                start: query.start.clone(),
                end: query.end.clone(),
            })?
            .to_string();
        let plate = ui::plate(cx, &model.drawing, "h-32").await?;
        cards.push((model, href, plate, chips));
    }
    let page_link = |n: usize| {
        routes
            .catalog
            .url_static()
            .with_query(&CatalogQuery {
                page: Some(n),
                ..query.clone()
            })
            .map(|u| u.to_string())
    };
    let prev = if page > 1 {
        Some(page_link(page - 1)?)
    } else {
        None
    };
    let next = if page < pages {
        Some(page_link(page + 1)?)
    } else {
        None
    };
    let action = routes.catalog.url_static().to_string();
    let clear = routes.catalog.url_static().to_string();
    let lede = match window {
        Some(w) => format!(
            "Showing availability for pickup {} and return before {}.",
            calendar::fmt_date(w.start),
            calendar::fmt_instant(w.due_at)
        ),
        None => "Pick dates to see what is free. Loans run one to fourteen days.".to_owned(),
    };
    let today = calendar::today(now);
    let min_date = today.to_string();
    let empty = if cards.is_empty() {
        Some(
            ui::empty(
                cx,
                "Nothing matches these filters.",
                clear.clone(),
                "Clear filters",
            )
            .await?,
        )
    } else {
        None
    };
    let body = view! {
        (ui::heading(cx, "Catalog", "Find equipment", &lede).await?)
        <form method="get" action=(action) class="mb-8 grid gap-4 rounded-xl border border-border bg-card p-4 sm:grid-cols-2 lg:grid-cols-5 lg:items-end" aria-label="Filter the catalog">
            <div>
                <label for="start" class=(LABEL)>"Pickup date"</label>
                <input id="start" type="date" name="start" min=(min_date.clone()) value=(query.start.as_str()) class=(INPUT)>
            </div>
            <div>
                <label for="end" class=(LABEL)>"Return date"</label>
                <input id="end" type="date" name="end" min=(min_date) value=(query.end.as_str()) class=(INPUT)>
            </div>
            <div>
                <label for="category" class=(LABEL)>"Category"</label>
                <select id="category" name="category" class=(INPUT)>
                    <option value="">"All categories"</option>
                    for c in Category::ALL {
                        <option value=(c.slug()) selected=(category == Some(c))>(c.label())</option>
                    }
                </select>
            </div>
            <div>
                <label for="location" class=(LABEL)>"Desk"</label>
                <select id="location" name="location" class=(INPUT)>
                    <option value="">"Both desks"</option>
                    for d in desks.iter() {
                        <option value=(d.slug.as_str()) selected=(d.slug == query.location)>(d.name.as_str())</option>
                    }
                </select>
            </div>
            <div class="flex gap-2">
                button(size: ButtonSize::Lg, attrs: attributes! { type="submit" class="min-h-11 text-base" }, "Search")
                <a href=(clear) class=(SECONDARY)>"Reset"</a>
            </div>
        </form>
        if let Some(problem) = date_problem {
            <p role="alert" class="mb-6 rounded-lg border-l-4 border-warn bg-warn/15 px-4 py-3 text-sm">"Dates not applied: " (problem)</p>
        }
        (empty)
        <ul class="grid gap-5 md:grid-cols-2" aria-label="Equipment">
            for (model, href, plate, chips) in cards {
                <li class="flex flex-col gap-3 rounded-xl border border-border bg-card p-4 sm:flex-row">
                    <div class="sm:w-40 sm:shrink-0">(plate)</div>
                    <div class="min-w-0 flex-1">
                        <p class="text-xs font-semibold uppercase tracking-widest text-muted-foreground">(model.category.label())</p>
                        <h2 class="font-serif text-xl font-bold"><a href=(href) class="hover:underline">(model.name)</a></h2>
                        <p class="mt-1 text-sm text-muted-foreground">(model.summary)</p>
                        <ul class="mt-3 space-y-1 text-sm">
                            for (text, ok) in chips {
                                <li class="flex items-center gap-2">
                                    <span aria-hidden="true" class=(if ok { "inline-block size-2.5 rounded-full bg-ok" } else { "inline-block size-2.5 rounded-full bg-foreground/25" })></span>
                                    (text)
                                </li>
                            }
                        </ul>
                    </div>
                </li>
            }
        </ul>
        <nav aria-label="Pages" class="mt-8 flex items-center justify-between gap-4 text-sm">
            if let Some(prev) = prev {
                <a rel="prev" href=(prev) class=(SECONDARY)>"← Previous"</a>
            } else {
                <span></span>
            }
            <span class="text-muted-foreground">"Page " (page) " of " (pages) " · " (total) " models"</span>
            if let Some(next) = next {
                <a rel="next" href=(next) class=(SECONDARY)>"Next →"</a>
            } else {
                <span></span>
            }
        </nav>
    }
    .first()
    .await?;
    ui::shell(cx, &routes, viewer.as_ref(), Nav::Catalog, "Catalog", body).await
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

fn default_dates(today: Date) -> (String, String) {
    let start = calendar::add_days(today, 1);
    (start.to_string(), calendar::add_days(start, 2).to_string())
}

pub fn item(cx: &Cx, slug: String, routes: AppRoutes, deps: (Db, Auth<BorrowAuth>)) -> BoxView<'_> {
    view! {
        let page = item_page(cx, slug, routes, deps).await?;
        (page)
    }
    .boxed()
}

async fn item_page(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
) -> Result<ViewHandle> {
    let viewer = viewer(cx, &auth)?;
    let query: Validated<ItemQuery> = Validated::from_query(cx)?;
    let query = query.into_inner();
    let model = ItemModel::filter(ItemModel::fields().slug().eq(slug.clone()))
        .first()
        .exec(&mut db)
        .await?
        .ok_or_else(not_found)?;
    let now = super::now(cx)?;
    let today = calendar::today(now);
    let desks = locations(&mut db).await?;
    let window = calendar::booking_window(&query.start, &query.end, now).ok();
    let selected = window.map(|w| (w.start, w.end));
    let strip_from = window.map_or(today, |w| {
        w.start.min(calendar::add_days(today, 90)).max(today)
    });
    let mut strips = Vec::new();
    let mut stocked = Vec::new();
    for desk in &desks {
        let units: Vec<Unit> = domain::desk_units(&mut db, model.id, desk.id).await?;
        if units.is_empty() {
            continue;
        }
        let cells =
            domain::availability_strip(&mut db, model.id, desk.id, strip_from, STRIP_DAYS, now)
                .await?;
        let repair = units
            .iter()
            .filter(|u| u.condition != crate::models::Condition::Good)
            .count();
        let label = if repair > 0 {
            format!(
                "{} · {}, {repair} in repair",
                desk.name,
                plural(units.len(), "unit")
            )
        } else {
            format!("{} · {}", desk.name, plural(units.len(), "unit"))
        };
        strips.push(ui::strip(cx, &label, &cells, selected).await?);
        stocked.push(desk.clone());
    }
    let legend = ui::legend(cx).await?;
    let mut alternatives = Vec::new();
    let others = ItemModel::filter(ItemModel::fields().category().eq(model.category))
        .order_by(ItemModel::fields().id().asc())
        .exec(&mut db)
        .await?;
    for other in others.into_iter().filter(|o| o.id != model.id) {
        let mut free_total = 0;
        for desk in &desks {
            free_total += free_units(&mut db, &other, desk, window, now).await?.0;
        }
        let href = routes
            .item
            .url(other.slug.clone())?
            .with_query(&ItemQuery {
                start: query.start.clone(),
                end: query.end.clone(),
            })?
            .to_string();
        let note = if window.is_some() {
            format!("{free_total} free for these dates")
        } else {
            format!("{free_total} in service")
        };
        alternatives.push((other.name, href, note));
    }
    let specs: Vec<(String, String)> = model
        .specs
        .lines()
        .filter_map(|l| {
            l.split_once(':')
                .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        })
        .collect();
    let kit: Vec<String> = model
        .kit
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    let plate = ui::plate(cx, &model.drawing, "h-56").await?;
    let flash = cx.flash();
    let (default_start, default_end) = match window {
        Some(w) => (w.start.to_string(), w.end.to_string()),
        None => default_dates(today),
    };
    let start_value = flash
        .old(ReserveForm::START)
        .map_or(default_start, str::to_owned);
    let end_value = flash
        .old(ReserveForm::END)
        .map_or(default_end, str::to_owned);
    let location_value = flash
        .old(ReserveForm::LOCATION)
        .unwrap_or_default()
        .to_owned();
    let start_errors = ui::field_errors(cx, "start", flash.errors(ReserveForm::START)).await?;
    let end_errors = ui::field_errors(cx, "end", flash.errors(ReserveForm::END)).await?;
    let location_errors =
        ui::field_errors(cx, "location", flash.errors(ReserveForm::LOCATION)).await?;
    let reserve = routes.reserve.url(model.slug.clone())?;
    let item_url = routes.item.url(model.slug.clone())?.to_string();
    let login = routes
        .login
        .url_static()
        .with_query(&[("next", item_url.as_str())])?
        .to_string();
    let back = routes.catalog.url_static().to_string();
    let min_date = today.to_string();
    let shell_viewer = viewer.clone();
    let shell_title = model.name.clone();
    let body = view! {
        <p class="mb-4 text-sm"><a href=(back) class=(LINK)>"← Back to catalog"</a></p>
        <article class="grid gap-8 lg:grid-cols-[1fr_22rem]">
            <div class="min-w-0 space-y-8">
                <header class="grid gap-6 sm:grid-cols-[16rem_1fr] sm:items-center">
                    (plate)
                    <div>
                        <p class="text-xs font-semibold uppercase tracking-widest text-accent-ink">(model.category.label())</p>
                        <h1 class="font-serif text-3xl font-bold tracking-tight sm:text-4xl">(model.name.as_str())</h1>
                        <p class="mt-2 text-muted-foreground">(model.summary.as_str())</p>
                            <a href="#reserve-title" class="mt-3 inline-block font-medium text-link underline underline-offset-4 lg:hidden">"Jump to reserve"</a>
                    </div>
                </header>
                <section aria-labelledby="availability" class="space-y-3">
                    <h2 id="availability" class="font-serif text-2xl font-bold">"Availability"</h2>
                    <p class="text-sm text-muted-foreground">"Units free to start a loan on each day (Europe/Paris). Days in your selected range are outlined."</p>
                    if strips.is_empty() {
                        <p class="text-sm">"No desk stocks this model yet."</p>
                    }
                    for s in strips {
                        (s)
                    }
                    (legend)
                </section>
                <section aria-labelledby="specs" class="grid gap-6 sm:grid-cols-2">
                    <div>
                        <h2 id="specs" class="font-serif text-xl font-bold">"Specifications"</h2>
                        <dl class="mt-2 divide-y divide-border text-sm">
                            for (k, v) in specs {
                                <div class="flex justify-between gap-4 py-1.5"><dt class="text-muted-foreground">(k)</dt><dd class="text-right font-medium">(v)</dd></div>
                            }
                        </dl>
                    </div>
                    <div>
                        <h2 class="font-serif text-xl font-bold">"In the bag"</h2>
                        <ul class="mt-2 list-inside list-[square] space-y-1 text-sm">
                            for k in kit {
                                <li>(k)</li>
                            }
                        </ul>
                    </div>
                </section>
                <section aria-labelledby="alternatives">
                    <h2 id="alternatives" class="font-serif text-xl font-bold">"Alternatives"</h2>
                    if alternatives.is_empty() {
                        <p class="mt-2 text-sm text-muted-foreground">"No other models in this category yet."</p>
                    }
                    <ul class="mt-2 space-y-2">
                        for (name, href, note) in alternatives {
                            <li class="flex flex-wrap justify-between gap-2 rounded-lg border border-border bg-card px-4 py-3"><a href=(href) class=(LINK)>(name)</a><span class="text-sm text-muted-foreground">(note)</span></li>
                        }
                    </ul>
                </section>
            </div>
            <aside class="lg:sticky lg:top-4 lg:self-start" aria-labelledby="reserve-title">
                <div class=(CARD)>
                    <h2 id="reserve-title" class="font-serif text-xl font-bold">"Reserve"</h2>
                    <p class="mt-1 text-sm text-muted-foreground">"Pick up 10:00–18:00 on the first day. Return before 10:00 on the last day. 1–14 days."</p>
                    if let Some(viewer) = viewer.as_ref() {
                        <form (reserve.form_attrs()) class="mt-4 space-y-4">
                            <input type="hidden" name="_csrf" value=(viewer.csrf.as_str())>
                            <div>
                                <label for="r-location" class=(LABEL)>"Desk"</label>
                                <select id="r-location" name="location" required=(true) class=(INPUT)>
                                    for d in stocked.iter() {
                                        <option value=(d.id.to_string()) selected=(location_value == d.id.to_string())>(d.name.as_str())</option>
                                    }
                                </select>
                                (location_errors)
                            </div>
                            <div>
                                <label for="r-start" class=(LABEL)>"Pickup date"</label>
                                <input id="r-start" type="date" name="start" required=(true) min=(min_date.clone()) value=(start_value) class=(INPUT)>
                                (start_errors)
                            </div>
                            <div>
                                <label for="r-end" class=(LABEL)>"Return date"</label>
                                <input id="r-end" type="date" name="end" required=(true) min=(min_date) value=(end_value) class=(INPUT)>
                                (end_errors)
                            </div>
                            button(size: ButtonSize::Lg, attrs: attributes! { type="submit" class="min-h-11 w-full text-base" }, "Reserve this model")
                        </form>
                    } else {
                        <p class="mt-4"><a href=(login) class=(PRIMARY)>"Log in to reserve"</a></p>
                    }
                </div>
            </aside>
        </article>
    }
    .first()
    .await?;
    ui::shell(
        cx,
        &routes,
        shell_viewer.as_ref(),
        Nav::Catalog,
        &shell_title,
        body,
    )
    .await
}
