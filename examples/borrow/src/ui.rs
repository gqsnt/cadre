//! Shared Borrow views: the page shell, flash banners, status tags, the availability strip
//! and form pieces. Handlers compose these instead of repeating utility classes.

use cadre::{Cx, CxExt, Result};
use jiff::Timestamp;
use topcoat::view::{Unescaped, ViewExt, ViewHandle, view};

use crate::{
    art, calendar,
    domain::DayCell,
    models::{Condition, ReservationStatus},
    routes::AppRoutes,
};

/// The signed-in account as shown in the header.
#[derive(Debug, Clone)]
pub struct Viewer {
    pub name: String,
    pub staff: bool,
    pub csrf: String,
}

/// Which header link is current.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Home,
    Catalog,
    Loans,
    Desk,
    Inventory,
    Account,
}

/// Field name for action-level refusals carried by flash.
pub const ACTION: &str = "action";

async fn nav_link(cx: &Cx, href: String, label: &'static str, current: bool) -> Result<ViewHandle> {
    view! {
        <a
            href=(href)
            class="rounded-md px-3 py-2 text-sm font-medium underline-offset-4 hover:underline focus-visible:outline-2 focus-visible:outline-ring aria-[current=page]:bg-foreground/10"
            aria-current=(if current { "page" } else { "false" })
        >
            (label)
        </a>
    }
    .first()
    .await
}

/// Full HTML document with header, flash banners and footer.
pub async fn shell(
    cx: &Cx,
    routes: &AppRoutes,
    viewer: Option<&Viewer>,
    nav: Nav,
    title: &str,
    body: ViewHandle,
) -> Result<ViewHandle> {
    let flash = cx.flash();
    let message = flash.message().map(str::to_owned);
    let refusals: Vec<String> = flash
        .errors(ACTION)
        .into_iter()
        .map(str::to_owned)
        .collect();
    let css = routes.stylesheet.url_static().to_string();
    let home = routes.home.url_static().to_string();
    let catalog = routes.catalog.url_static().to_string();
    let loans = routes.loans.url_static().to_string();
    let desk = routes.desk.url_static().to_string();
    let inventory = routes.inventory.url_static().to_string();
    let login = routes.login.url_static().to_string();
    let signup = routes.signup_page.url_static().to_string();
    let logout = routes.logout.url_static();
    let viewer = viewer.cloned();
    let catalog = nav_link(cx, catalog, "Catalog", nav == Nav::Catalog).await?;
    let loans = nav_link(cx, loans, "My loans", nav == Nav::Loans).await?;
    let desk = nav_link(cx, desk, "Desk", nav == Nav::Desk).await?;
    let inventory = nav_link(cx, inventory, "Inventory", nav == Nav::Inventory).await?;
    let login = nav_link(cx, login, "Log in", nav == Nav::Account).await?;
    let page_title = format!("{title} · Borrow");
    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>(page_title)</title>
                <link rel="stylesheet" href=(css)>
            </head>
            <body class="min-h-screen">
                <a href="#main" class="sr-only focus:not-sr-only focus:absolute focus:left-2 focus:top-2 focus:z-10 focus:rounded focus:bg-card focus:px-3 focus:py-2">"Skip to content"</a>
                <header class="border-b-2 border-foreground/80 bg-paper">
                    <div class="mx-auto flex max-w-6xl flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3">
                        <a href=(home) class="flex items-baseline gap-2 font-serif text-2xl font-bold tracking-tight">
                            <span aria-hidden="true" class="inline-block size-3 rotate-45 bg-accent"></span>
                            "Borrow"
                            <span class="hidden font-sans text-xs font-medium uppercase tracking-widest text-muted-foreground sm:inline">"Library of things"</span>
                        </a>
                        <nav aria-label="Main" class="flex flex-1 flex-wrap items-center gap-1">
                            (catalog)
                            if let Some(viewer) = viewer.as_ref() {
                                (loans)
                                if viewer.staff {
                                    (desk)
                                    (inventory)
                                }
                            }
                        </nav>
                        if let Some(viewer) = viewer.as_ref() {
                            <form (logout.form_attrs()) class="flex items-center gap-2">
                                <input type="hidden" name="_csrf" value=(viewer.csrf.as_str())>
                                <span class="text-sm text-muted-foreground">(viewer.name.as_str()) if viewer.staff { " · staff" }</span>
                                <button type="submit" class="rounded-md border border-border px-3 py-2 text-sm hover:bg-foreground/5 focus-visible:outline-2 focus-visible:outline-ring">"Log out"</button>
                            </form>
                        } else {
                            <div class="flex items-center gap-1">
                                (login)
                                <a href=(signup) class="rounded-md bg-primary px-3 py-2 text-sm font-medium text-primary-foreground hover:bg-primary/90">"Join"</a>
                            </div>
                        }
                    </div>
                </header>
                <main id="main" class="mx-auto max-w-6xl px-4 py-6 sm:py-10">
                    if let Some(message) = message {
                        <p role="status" data-flash="message" class="mb-6 rounded-lg border-l-4 border-ok bg-ok/10 px-4 py-3 text-sm">(message)</p>
                    }
                    for refusal in refusals {
                        <p role="alert" data-flash-error="action" class="mb-6 rounded-lg border-l-4 border-destructive bg-destructive/10 px-4 py-3 text-sm">(refusal)</p>
                    }
                    (body)
                </main>
                <footer class="border-t border-border">
                    <div class="mx-auto flex max-w-6xl flex-wrap justify-between gap-2 px-4 py-6 text-xs text-muted-foreground">
                        <p>"All times Europe/Paris. Pickups 10:00–18:00 on the first day; returns due before 10:00 on the last."</p>
                        <p>"Borrow · two neighborhood desks · no fees"</p>
                    </div>
                </footer>
            </body>
        </html>
    }
    .first()
    .await
}

/// Page heading with an optional kicker line.
pub async fn heading(cx: &Cx, kicker: &str, title: &str, lede: &str) -> Result<ViewHandle> {
    let kicker = kicker.to_owned();
    let title = title.to_owned();
    let lede = lede.to_owned();
    view! {
        <div class="mb-8 max-w-3xl">
            if !kicker.is_empty() {
                <p class="text-xs font-semibold uppercase tracking-widest text-accent-ink">(kicker)</p>
            }
            <h1 class="mt-1 font-serif text-3xl font-bold tracking-tight sm:text-4xl">(title)</h1>
            if !lede.is_empty() {
                <p class="mt-3 text-base text-muted-foreground">(lede)</p>
            }
        </div>
    }
    .first()
    .await
}

/// A line drawing in a framed plate.
pub async fn plate(cx: &Cx, drawing: &str, size: &'static str) -> Result<ViewHandle> {
    let svg = Unescaped::new_unchecked(art::drawing(drawing));
    view! {
        <div class=(format!("{} plate grid place-items-center rounded-lg border border-border bg-paper p-3 text-ink", size))>
            (svg)
        </div>
    }
    .first()
    .await
}

pub async fn status_tag(cx: &Cx, status: ReservationStatus) -> Result<ViewHandle> {
    let tone = match status {
        ReservationStatus::Booked => "border-ok text-ok",
        ReservationStatus::Collected => "border-foreground text-foreground",
        ReservationStatus::Attention => "border-warn bg-warn/15 text-foreground",
        ReservationStatus::Returned => "border-border text-muted-foreground",
        ReservationStatus::Cancelled | ReservationStatus::Expired => {
            "border-border text-muted-foreground line-through decoration-1"
        }
    };
    view! {
        <span class=(format!("{} inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-semibold", tone)) data-status=(status.label())>
            (status.label())
        </span>
    }
    .first()
    .await
}

pub async fn condition_tag(cx: &Cx, condition: Condition) -> Result<ViewHandle> {
    let tone = match condition {
        Condition::Good => "border-ok text-ok",
        Condition::Damaged => "border-destructive text-destructive",
        Condition::Retired => "border-border text-muted-foreground",
    };
    view! {
        <span class=(format!("{} inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-semibold", tone))>(condition.label())</span>
    }
    .first()
    .await
}

/// Field errors under an input.
pub async fn field_errors(cx: &Cx, field: &'static str, errors: Vec<&str>) -> Result<ViewHandle> {
    let errors: Vec<String> = errors.into_iter().map(str::to_owned).collect();
    view! {
        for error in errors {
            <p class="mt-1 text-sm font-medium text-destructive" data-flash-error=(field)>(error)</p>
        }
    }
    .first()
    .await
}

pub const INPUT: &str = "mt-1 block h-11 w-full rounded-md border border-border bg-card px-3 text-base focus-visible:outline-2 focus-visible:outline-ring";
pub const LABEL: &str = "block text-sm font-semibold";
pub const PRIMARY: &str = "inline-flex min-h-11 items-center justify-center rounded-lg bg-primary px-5 text-base font-semibold text-primary-foreground hover:bg-primary/90 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring";
pub const SECONDARY: &str = "inline-flex min-h-11 items-center justify-center rounded-lg border border-foreground/40 px-4 text-base font-medium hover:bg-foreground/5 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring";
pub const DANGER: &str = "inline-flex min-h-11 items-center justify-center rounded-lg bg-destructive px-4 text-base font-semibold text-destructive-foreground hover:bg-destructive/90 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring";
pub const CARD: &str = "rounded-xl border border-border bg-card p-4 sm:p-5";
pub const LINK: &str = "font-medium text-link underline underline-offset-4 hover:decoration-2";

/// Explicit confirmation checkbox required by every staff mutation.
pub async fn confirm_box(cx: &Cx, label: String, errors: Vec<&str>) -> Result<ViewHandle> {
    let errors = field_errors(cx, "confirm", errors).await?;
    view! {
        <label class="flex min-h-11 items-start gap-3 rounded-md border border-dashed border-foreground/40 p-3 text-sm">
            <input type="checkbox" name="confirm" value="yes" required=(true) class="mt-0.5 size-5 accent-primary">
            <span>(label)</span>
        </label>
        (errors)
    }
    .first()
    .await
}

/// Legend for the availability strip.
pub async fn legend(cx: &Cx) -> Result<ViewHandle> {
    view! {
        <ul class="flex flex-wrap gap-x-4 gap-y-1 text-xs text-muted-foreground" aria-label="Availability legend">
            <li class="flex items-center gap-1"><span class="cell-free inline-block size-3 rounded-sm"></span>"Free (count shown)"</li>
            <li class="flex items-center gap-1"><span class="cell-last inline-block size-3 rounded-sm"></span>"Last unit"</li>
            <li class="flex items-center gap-1"><span class="cell-full inline-block size-3 rounded-sm"></span>"All out"</li>
            <li class="flex items-center gap-1"><span class="cell-maint inline-block size-3 rounded-sm"></span>"Maintenance or repair"</li>
            <li class="flex items-center gap-1"><span class="cell-closed inline-block size-3 rounded-sm"></span>"Past / pickup closed"</li>
        </ul>
    }
    .first()
    .await
}

/// One row of day cells. Each cell carries a text label for screen readers.
pub async fn strip(
    cx: &Cx,
    label: &str,
    cells: &[DayCell],
    selected: Option<(jiff::civil::Date, jiff::civil::Date)>,
) -> Result<ViewHandle> {
    let label = label.to_owned();
    let aria = format!("Daily availability at {label}");
    let rows: Vec<(String, String, String, String, &'static str, bool)> = cells
        .iter()
        .map(|cell| {
            let (dow, day) = calendar::short_day(cell.date);
            let (class, text) = if cell.closed {
                ("cell-closed", "closed".to_owned())
            } else if cell.free == 0 && cell.in_maintenance > 0 && cell.in_maintenance == cell.total
            {
                ("cell-maint", "maintenance".to_owned())
            } else if cell.free == 0 {
                ("cell-full", "all out".to_owned())
            } else if cell.free == 1 {
                ("cell-last", "1 free".to_owned())
            } else {
                ("cell-free", format!("{} free", cell.free))
            };
            let picked = selected.is_some_and(|(s, e)| cell.date >= s && cell.date < e);
            let title = format!("{}: {text}", calendar::fmt_date(cell.date));
            let count = if cell.closed {
                String::new()
            } else {
                cell.free.to_string()
            };
            (dow, day, title, count, class, picked)
        })
        .collect();
    view! {
        <div class="min-w-0">
            <p class="mb-1 text-sm font-semibold">(label)</p>
            <ol class="strip grid grid-flow-col auto-cols-[minmax(2.25rem,1fr)] gap-1 overflow-x-auto pb-1" aria-label=(aria)>
                for (dow, day, title, count, class, picked) in rows {
                    <li class=(format!("{} flex flex-col items-center rounded-md py-1 text-center", class)) data-picked=(if picked { "yes" } else { "no" }) title=(title.clone())>
                        <span class="text-[0.65rem] uppercase">(dow)</span>
                        <span class="font-serif text-sm font-bold">(day)</span>
                        <span class="text-[0.7rem] tabular-nums" aria-hidden="true">(count)</span>
                        <span class="sr-only">(title)</span>
                    </li>
                }
            </ol>
        </div>
    }
    .first()
    .await
}

/// A due or deadline time with zone, e.g. `Mon 21 Dec 2026, 10:00 CET`.
pub async fn when(cx: &Cx, ts: Timestamp) -> Result<ViewHandle> {
    let text = calendar::fmt_instant(ts);
    let iso = ts.to_string();
    view! { <time datetime=(iso)>(text)</time> }.first().await
}

/// Empty state with a next step.
pub async fn empty(cx: &Cx, text: &str, href: String, action: &str) -> Result<ViewHandle> {
    let text = text.to_owned();
    let action = action.to_owned();
    view! {
        <div class="rounded-xl border border-dashed border-foreground/30 p-6 text-center">
            <p class="text-muted-foreground">(text)</p>
            if !action.is_empty() {
                <a href=(href) class=(format!("{} mt-2 inline-block", LINK))>(action)</a>
            }
        </div>
    }
    .first()
    .await
}
