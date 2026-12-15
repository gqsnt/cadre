use crate::{
    button::{ButtonSize, ButtonVariant, button_variants},
    domain::*,
    handlers::SessionInputs,
    *,
};
use cadre::{
    Paged,
    data::{CadreBearerToken, OutboxEntry},
    guest_csrf_token,
    prelude::*,
};
use garde::Validate;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use topcoat::{
    router::error::{forbidden, not_found},
    view::{BoxView, ViewExt, view},
};

fn time(ts: Timestamp) -> String {
    ts.strftime("%d %b %Y · %H:%M UTC").to_string()
}
fn money(cents: i64) -> String {
    format!(
        "{}€{}.{:02}",
        if cents < 0 { "−" } else { "" },
        cents.abs() / 100,
        cents.abs() % 100
    )
}
fn head<'a>(cx: &'a Cx, r: &AppRoutes, title: &str) -> BoxView<'a> {
    let css = r.css.url_static();
    let title = title.to_owned();
    view! {
        <head>
            <meta charset="utf-8">
            <meta name="viewport" content="width=device-width, initial-scale=1">
            <title>
                (title)
                " · Dispatch"
            </title>
            <link rel="stylesheet" href=(css)>
        </head>
    }
    .boxed()
}
fn nav<'a>(
    cx: &'a Cx,
    r: &AppRoutes,
    tenant: &Tenant,
    auth: Auth<DispatchAuth>,
    active: &'static str,
) -> BoxView<'a> {
    let r = r.clone();
    let t = tenant.id;
    let name = tenant.name.clone();
    view! {
        let role = auth.membership(cx)?.role;
        <header>
            <div class="brand">
                <b>"◩ Dispatch"</b>
                <span>(name)</span>
                <small>(format!("{role:?}"))</small>
                <form (r.logout.url_static().form_attrs())>
                    (auth.csrf_field(cx)?)
                    <button class="link">"Sign out"</button>
                </form>
            </div>
            <nav>
                for (text, link, allowed) in [
                    ("Orders", r.orders.url(t)?, true),
                    ("Shipments", r.shipments.url(t)?, true),
                    ("Invoices", r.invoices.url(t)?, role.finance()),
                    ("Operations", r.ops.url(t)?, role.finance()),
                    ("Settings", r.admin.url(t)?, role == Role::Owner),
                ] {
                    if allowed {
                        <a class=(if text == active { "here" } else { "" }) href=(link)>
                            (text)
                        </a>
                    }
                }
            </nav>
        </header>
        if let Some(message) = cx.flash().message() {
            <p class="notice" role="status">(message)</p>
        }
    }
    .boxed()
}
async fn merchant(db: &mut Db, t: TenantId) -> Result<Tenant> {
    Ok(Tenant::filter(Tenant::fields().id().eq(t))
        .first()
        .exec(db)
        .await?
        .ok_or_else(not_found)?)
}
fn diagram<'a>(cx: &'a Cx) -> BoxView<'a> {
    view!{
        <svg
            viewBox="0 0 310 200"
            role="img"
            aria-label="Parcel with measured length, width and height"
        >
            <path d="M37 129 148 76 274 137 167 192Z" fill="#9ea7a0" opacity=".3" />
            <g stroke="currentColor" stroke-width="2" stroke-linejoin="round">
                <path d="M52 62 151 15 255 62 157 111Z" fill="#ffda91" />
                <path d="M52 62 157 111 157 175 52 126Z" fill="#f3a342" />
                <path d="M157 111 255 62 255 126 157 175Z" fill="#cc6a27" />
                <path d="M94 42 195 92 195 119 215 109 215 82 114 32Z" fill="#fff2cb" />
                <path d="M68 90 107 108 107 132 68 114Z" fill="#fff" />
                <path
                    d="M74 98 99 110M74 105 93 114M36 64V124M31 64H41M31 124H41M54 141 145 185M168 185 254 143"
                    fill="none"
                />
            </g>
            <g fill="currentColor" font-size="12" font-weight="700">
                <text x="15" y="98">"H"</text>
                <text x="83" y="175">"L"</text>
                <text x="224" y="175">"W"</text>
            </g>
        </svg>
    }.boxed()
}

#[derive(Validate, Deserialize)]
struct LoginQuery {
    #[garde(length(max = 2048))]
    next: Option<String>,
}
pub fn login(cx: &Cx, r: AppRoutes) -> BoxView<'_> {
    view! {
        let q = Validated::<LoginQuery>::from_query(cx)?.into_inner();
        let csrf = guest_csrf_token(cx)?;
        <html lang="en">
            (head(cx, &r, "Sign in"))
            <body class="entry">
                <main class="welcome">
                    <section class="poster">
                        <b>"◩ Dispatch"</b>
                        <h1>"From order to doorstep."</h1>
                        (diagram(cx))
                        <p>
                            "Compare rates, print labels and follow every parcel through delivery."
                        </p>
                    </section>
                    <section class="signin">
                        <small>"Merchant desk"</small>
                        <h2>"Sign in"</h2>
                        <form (r.login_submit.url_static().form_attrs())>
                            <input type="hidden" name="_csrf" value=(csrf)>
                            if let Some(next) = q.next {
                                <input type="hidden" name="next" value=(next)>
                            }
                            <label>
                                "Work email"
                                <input
                                    type="email"
                                    name="email"
                                    required=(true)
                                    autocomplete="username"
                                >
                            </label>
                            <label>
                                "Password"
                                <input
                                    type="password"
                                    name="password"
                                    required=(true)
                                    autocomplete="current-password"
                                >
                            </label>
                            <button
                                class=(button_variants(
                                    ButtonVariant::Primary,
                                    ButtonSize::Lg,
                                ))
                            >
                                "Open merchant desk →"
                            </button>
                        </form>
                        <p>"Local simulator · No real shipments or charges."</p>
                    </section>
                </main>
            </body>
        </html>
    }
    .boxed()
}

fn parcel_form<'a>(
    cx: &'a Cx,
    auth: Auth<DispatchAuth>,
    action: RouteUrl<Post>,
    o: Option<&'a MerchantOrder>,
) -> BoxView<'a> {
    view! {
        let flash = cx.flash();
        <form class="parcel" (action.form_attrs())>
            (auth.csrf_field(cx)?)
            for field in [
                Parcel::REFERENCE,
                Parcel::DESTINATION,
                Parcel::LENGTH,
                Parcel::WIDTH,
                Parcel::HEIGHT,
                Parcel::GRAMS,
                "_form",
            ] {
                for error in flash.errors(field) {
                    <p class="notice" role="alert">
                        (field)
                        " · "
                        (error)
                    </p>
                }
            }
            <label>
                "Order reference"
                <input
                    required=(true)
                    maxlength="48"
                    name="reference"
                    placeholder="e.g. AC-8421"
                    value=(flash
                        .old(Parcel::REFERENCE)
                        .unwrap_or_else(|| o.map_or("", |o| o.reference.as_str())))
                >
            </label>
            <label>
                "Destination address"
                <input
                    required=(true)
                    minlength="6"
                    maxlength="220"
                    placeholder="Street, city, postal code"
                    name="destination"
                    value=(flash
                        .old(Parcel::DESTINATION)
                        .unwrap_or_else(|| o.map_or("", |o| o.destination.as_str())))
                >
            </label>
            <div class="dims">
                for (field, title, value, max) in [
                    (Parcel::LENGTH, "L · cm", o.map_or(30, |o| o.length_cm), 150),
                    (Parcel::WIDTH, "W · cm", o.map_or(20, |o| o.width_cm), 100),
                    (Parcel::HEIGHT, "H · cm", o.map_or(10, |o| o.height_cm), 100),
                    (Parcel::GRAMS, "Weight · g", o.map_or(500, |o| o.grams), 30000),
                ] {
                    <label>
                        (title)
                        <input
                            type="number"
                            min="1"
                            max=(max)
                            required=(true)
                            name=(field)
                            value=(flash
                                .old(field)
                                .map(str::to_owned)
                                .unwrap_or_else(|| value.to_string()))
                        >
                    </label>
                }
            </div>
            <p>"Maximum total dimensions 280 cm. Prices in EUR."</p>
            <button class=(button_variants(ButtonVariant::Primary, ButtonSize::Lg))>
                if o.is_some() {
                    "Save & refresh quotes"
                } else {
                    "Get two quotes →"
                }
            </button>
        </form>
    }
    .boxed()
}
#[derive(Clone, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct Filter {
    #[serde(default)]
    #[garde(length(max = 48))]
    q: String,
    #[serde(default)]
    #[garde(length(max = 24))]
    state: String,
}
pub fn orders(cx: &Cx, t: TenantId, r: AppRoutes, (mut db, auth): SessionInputs) -> BoxView<'_> {
    view!{
        let tenant = merchant(&mut db, t).await?;
        let query = Validated::<Paged<Filter>>::from_query(cx)?.into_inner();
        let filter = &query.filter;
        let f = MerchantOrder::fields();
        let items = {
            let mut items = MerchantOrder::filter(f.tenant_id().eq(t));
            if !filter.q.is_empty() {
                items = items.filter(f.reference().like(format!("%{}%", filter.q)));
            }
            if !filter.state.is_empty() {
                items = items.filter(f.state().eq(&filter.state));
            }
            items
        };
        let binding = (t, "orders", filter);
        let list = items.order_by(f.id().desc()).paginate(6);
        let page = match query.cursor.as_deref() {
            Some(c) => list.after(cx.open_cursor(&binding, c)?).exec(&mut db).await?,
            None => list.exec(&mut db).await?,
        };
        let next = cx.next_cursor(&page, &binding)?;
        <html lang="en">
            (head(cx, &r, "Orders"))
            <body>
                (nav(cx, &r, &tenant, auth, "Orders"))
                <main>
                    <small>"Fulfillment"</small>
                    <h1>"Orders"</h1>
                    <div class="split">
                        <section>
                            <form class="bar" (r.orders.url(t)?.form_attrs())>
                                <label>
                                    "Reference"
                                    <input
                                        name="q"
                                        value=(&filter.q)
                                        placeholder="Search"
                                        maxlength="48"
                                    >
                                </label>
                                <label>
                                    "Status"
                                    <select name="state">
                                        <option value="">"All stages"</option>
                                        for state in [
                                            "Quoted",
                                            "Pending",
                                            "Labeled",
                                            "Collected",
                                            "In transit",
                                            "Delivered",
                                            "Cancelled",
                                        ] {
                                            <option selected=(state == filter.state)>(state)</option>
                                        }
                                    </select>
                                </label>
                                <button>"Filter"</button>
                            </form>
                            if page.items.is_empty() {
                                <p>
                                    "No orders match. Clear the filters or enter a new parcel."
                                </p>
                            }
                            for o in page.items {
                                <a class="row" href=(r.detail.url((t, o.id))?)>
                                    <div>
                                        <strong>(o.reference)</strong>
                                        <p>(o.destination)</p>
                                    </div>
                                    <span class="tag">(o.state)</span>
                                    <b>"→"</b>
                                </a>
                            }
                            <div class="bar">
                                <a href=(r.orders.url(t)?)>"All orders"</a>
                                if let Some(cursor) = next {
                                    let link = r
                                        .orders
                                        .url(t)?
                                        .with_query(
                                            &Paged {
                                                cursor: Some(cursor),
                                                filter: query.filter.clone(),
                                            },
                                        )?;
                                    <a rel="next" href=(link)>"Next page →"</a>
                                }
                            </div>
                        </section>
                        if auth.membership(cx)?.role.fulfill() {
                            <aside>
                                <h2>"New order"</h2>
                                (diagram(cx))
                                (parcel_form(cx, auth, r.create.url(t)?, None))
                            </aside>
                        }
                    </div>
                </main>
            </body>
        </html>
    }.boxed()
}

pub fn detail(
    cx: &Cx,
    (t, id): (TenantId, OrderId),
    r: AppRoutes,
    (mut db, auth): SessionInputs,
) -> BoxView<'_> {
    view!{
        let tenant = merchant(&mut db, t).await?;
        let o = order(&mut db, t, id).await?;
        let can = auth.membership(cx)?.role.fulfill();
        <html lang="en">
            (head(cx, &r, &o.reference))
            <body>
                (nav(cx, &r, &tenant, auth, "Orders"))
                <main>
                    <a href=(r.orders.url(t)?)>"← Orders"</a>
                    <h1>(&o.reference)</h1>
                    <div class="split">
                        <section>
                            <span class="tag">(&o.state)</span>
                            if o.state == "Quoted" {
                                <h2>"Select a service"</h2>
                                let quotes = Quote::filter(
                                    Quote::fields().tenant_id().eq(t),
                                )
                                    .filter(Quote::fields().order_id().eq(id))
                                    .filter(Quote::fields().revision().eq(o.revision))
                                    .order_by(Quote::fields().cents().asc())
                                    .exec(&mut db)
                                    .await?;
                                for q in quotes {
                                    <div class="row">
                                        <div>
                                            <strong>(q.service)</strong>
                                            <p>
                                                "Expires "
                                                (time(q.expires_at))
                                            </p>
                                        </div>
                                        <b>(money(q.cents))</b>
                                        if q.expires_at <= now_utc(cx)? {
                                            <p>"Expired · refresh quotes"</p>
                                        } else if can {
                                            <form (r.buy.url((t, id))?.form_attrs())>
                                                (auth.csrf_field(cx)?)
                                                <input
                                                    type="hidden"
                                                    name="quote_id"
                                                    value=(q.id.to_string())
                                                >
                                                <button>"Buy label"</button>
                                            </form>
                                        }
                                    </div>
                                }
                            } else if o.state == "Pending" {
                                <h2>"Waiting for carrier confirmation"</h2>
                                <p>
                                    "Do not buy another label. Refresh to check the response or ask Finance to reconcile the purchase."
                                </p>
                                <a href=(r.detail.url((t, id))?)>"Refresh purchase"</a>
                                if auth.membership(cx)?.role.finance() {
                                    <a href=(r.ops.url(t)?)>"Reconcile in Operations →"</a>
                                }
                            } else {
                                let s = Shipment::filter(
                                    Shipment::fields().tenant_id().eq(t),
                                )
                                    .filter(Shipment::fields().order_id().eq(id))
                                    .first()
                                    .exec(&mut db)
                                    .await?
                                    .ok_or_else(not_found)?;
                                <h2>
                                    "Shipment "
                                    (s.id.to_string())
                                </h2>
                                <a href=(r.label.url((t, s.id))?)>
                                    "Label, collection & tracking →"
                                </a>
                            }
                        </section>
                        <aside>
                            <h2>
                                "Parcel · revision "
                                (o.revision)
                            </h2>
                            (diagram(cx))
                            if can && o.state == "Quoted" {
                                (parcel_form(
                                    cx,
                                    auth,
                                    r.edit.url((t, id, o.revision))?,
                                    Some(&o),
                                ))
                            } else {
                                <strong>(&o.destination)</strong>
                                <p>(dimensions(&o))</p>
                            }
                        </aside>
                    </div>
                </main>
            </body>
        </html>
    }.boxed()
}
fn dimensions(o: &MerchantOrder) -> String {
    format!(
        "{} × {} × {} cm · {} g",
        o.length_cm, o.width_cm, o.height_cm, o.grams
    )
}
async fn timeline(db: &mut Db, s: &Shipment) -> Result<Vec<Observation>> {
    Ok(
        Observation::filter(Observation::fields().tenant_id().eq(s.tenant_id))
            .filter(Observation::fields().shipment_id().eq(s.id))
            .order_by(Observation::fields().id().desc())
            .exec(db)
            .await?,
    )
}
fn rail(cx: &Cx, events: Vec<Observation>) -> BoxView<'_> {
    view! {
        <ol class="rail">
            for event in events {
                <li>
                    <b>(event.stage.name())</b>
                    if !event.advanced {
                        <span>" · late update"</span>
                    }
                    <p>(time(event.occurred_at))</p>
                </li>
            }
        </ol>
    }
    .boxed()
}
pub fn track(cx: &Cx, reference: String, r: AppRoutes, mut db: Db) -> BoxView<'_> {
    view! {
        let s = Shipment::filter(Shipment::fields().tracking_number().eq(reference))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        <html lang="en">
            (head(cx, &r, "Track a parcel"))
            <body>
                <main class="track">
                    <section>
                        <small>"◩ Dispatch · Parcel tracking"</small>
                        <h1>(s.status.name())</h1>
                        (diagram(cx))
                        <p>
                            "Tracking reference "
                            (&s.tracking_number)
                        </p>
                        (rail(cx, timeline(&mut db, &s).await?))
                        <a href=(r.track.url(s.tracking_number.clone())?)>
                            "Refresh tracking"
                        </a>
                    </section>
                </main>
            </body>
        </html>
    }
    .boxed()
}
pub fn shipments(cx: &Cx, t: TenantId, r: AppRoutes, (mut db, auth): SessionInputs) -> BoxView<'_> {
    view! {
        let tenant = merchant(&mut db, t).await?;
        let pickups = Pickup::filter(Pickup::fields().tenant_id().eq(t))
            .select(Pickup::fields().shipment_id())
            .exec(&mut db)
            .await?;
        let shipments = Shipment::filter(Shipment::fields().tenant_id().eq(t))
            .order_by(Shipment::fields().id().desc())
            .exec(&mut db)
            .await?;
        <html lang="en">
            (head(cx, &r, "Shipments"))
            <body>
                (nav(cx, &r, &tenant, auth, "Shipments"))
                <main>
                    <small>"Carrier desk"</small>
                    <h1>"Shipments"</h1>
                    <section>
                        if shipments.is_empty() {
                            <p>
                                "Buy a label from Orders to book your first collection."
                            </p>
                        }
                        for s in shipments {
                            let booked = pickups.contains(&s.id);
                            <a class="row" href=(r.label.url((t, s.id))?)>
                                <div>
                                    <strong>(s.reference)</strong>
                                    <p>(time(s.created_at))</p>
                                </div>
                                <span class="tag">(s.status.name())</span>
                                if s.status == ShipmentStatus::Labeled {
                                    <b>
                                        if booked {
                                            "Awaiting collection"
                                        } else {
                                            "Book pickup"
                                        }
                                    </b>
                                } else {
                                    <b>"History →"</b>
                                }
                            </a>
                        }
                    </section>
                </main>
            </body>
        </html>
    }
    .boxed()
}
pub fn label(
    cx: &Cx,
    (t, id): (TenantId, ShipmentId),
    r: AppRoutes,
    (mut db, auth): SessionInputs,
) -> BoxView<'_> {
    view! {
        let tenant = merchant(&mut db, t).await?;
        let s = Shipment::in_tenant(t, id)
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        let o = order(&mut db, t, s.order_id).await?;
        let intent = Purchase::filter(Purchase::fields().tenant_id().eq(t))
            .filter(Purchase::fields().order_id().eq(o.id))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        let q = Quote::filter(Quote::fields().tenant_id().eq(t))
            .filter(Quote::fields().id().eq(intent.quote_id))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        let pickup = Pickup::filter(Pickup::fields().tenant_id().eq(t))
            .filter(Pickup::fields().shipment_id().eq(id))
            .first()
            .exec(&mut db)
            .await?;
        <html lang="en">
            (head(cx, &r, "Shipping label"))
            <body>
                (nav(cx, &r, &tenant, auth, "Shipments"))
                <main>
                    <a href=(r.shipments.url(t)?)>"← Shipments"</a>
                    <h1>(&s.reference)</h1>
                    <div class="split">
                        <section>
                            <div class="paper">
                                <div class="row">
                                    <strong>"◩ DISPATCH"</strong>
                                    <b>(q.service)</b>
                                </div>
                                if s.status == ShipmentStatus::Cancelled {
                                    <h2>"VOID · DO NOT SHIP"</h2>
                                }
                                <small>
                                    "From "
                                    (&tenant.name)
                                </small>
                                <h2>(&o.destination)</h2>
                                <p>(dimensions(&o))</p>
                                <div class="barcode" aria-hidden="true"></div>
                                <code>(&s.tracking_number)</code>
                                <p>
                                    "Local label · "
                                    (&s.reference)
                                </p>
                            </div>
                            <p>
                                "Use your browser’s Print command to print just this label."
                            </p>
                            <div class="bar">
                                <a href=(r.detail.url((t, o.id))?)>"Order details"</a>
                                <a href=(r.track.url(s.tracking_number.clone())?)>
                                    "Public tracking ↗"
                                </a>
                            </div>
                        </section>
                        <aside>
                            <span class="tag">(s.status.name())</span>
                            if s.status != ShipmentStatus::Cancelled {
                                if let Some(ref p) = pickup {
                                    <p>
                                        "Pickup booked "
                                        (time(p.booked_at))
                                    </p>
                                }
                                if auth.membership(cx)?.role.fulfill() {
                                    if s.status == ShipmentStatus::Labeled {
                                        if pickup.is_none() {
                                            <form (r.pickup.url((t, id))?.form_attrs())>
                                                (auth.csrf_field(cx)?)
                                                <button>"Book pickup"</button>
                                            </form>
                                        }
                                        <form (r.cancel.url((t, id))?.form_attrs())>
                                            (auth.csrf_field(cx)?)
                                            <button class="danger">"Void label & refund"</button>
                                        </form>
                                    }
                                    if pickup.is_some() {
                                        if let Some(next) = s.status.next() {
                                            <form (r.advance.url((t, id))?.form_attrs())>
                                                (auth.csrf_field(cx)?)
                                                <input
                                                    type="hidden"
                                                    name="stage"
                                                    value=(format!("{next:?}"))
                                                >
                                                <button>
                                                    "Simulate "
                                                    (next.name())
                                                </button>
                                            </form>
                                        }
                                    }
                                }
                            } else {
                                <p>
                                    "Pickup closed. Any captured balance returns to the invoice."
                                </p>
                            }
                            <h2>"Carrier history"</h2>
                            (rail(cx, timeline(&mut db, &s).await?))
                        </aside>
                    </div>
                </main>
            </body>
        </html>
    }
    .boxed()
}
fn finance(cx: &Cx, auth: Auth<DispatchAuth>) -> Result<()> {
    if !auth.membership(cx)?.role.finance() {
        return Err(forbidden().into());
    }
    Ok(())
}
pub fn invoices(cx: &Cx, t: TenantId, r: AppRoutes, (mut db, auth): SessionInputs) -> BoxView<'_> {
    view! {
        let () = finance(cx, auth)?;
        let tenant = merchant(&mut db, t).await?;
        let shipments = Shipment::filter(Shipment::fields().tenant_id().eq(t)).exec(
            &mut db,
        ).await?;
        let stopped = Operation::filter(Operation::fields().tenant_id().eq(t))
            .filter(Operation::fields().state().eq(OperationState::Suppressed))
            .select(Operation::fields().operation()).exec(&mut db).await?;
        let charges = Charge::filter(Charge::fields().tenant_id().eq(t)).exec(&mut db).await?;
        let credits = Refund::filter(Refund::fields().tenant_id().eq(t)).exec(&mut db).await?;
        let paid = Ledger::filter(Ledger::fields().tenant_id().eq(t))
            .select(Ledger::fields().operation())
            .exec(&mut db)
            .await?;
        let invoices = Invoice::filter(Invoice::fields().tenant_id().eq(t))
            .order_by(Invoice::fields().id().desc())
            .exec(&mut db)
            .await?;
        <html lang="en">
            (head(cx, &r, "Invoices"))
            <body>
                (nav(cx, &r, &tenant, auth, "Invoices"))
                <main>
                    <small>"Finance"</small>
                    <h1>"Invoices"</h1>
                    if invoices.is_empty() {
                        <p>
                            "No invoices yet. A confirmed label opens the first invoice."
                        </p>
                    }
                    for inv in invoices {
                        let shipment = shipments
                            .iter()
                            .find(|s| s.id == inv.shipment_id)
                            .ok_or_else(not_found)?;
                        let charge = charges.iter().find(|c| c.invoice_id == inv.id);
                        let voided = shipment.status == ShipmentStatus::Cancelled && charge.is_none_or(|c|stopped.contains(&c.operation));
                        let refunds = credits
                            .iter()
                            .filter(|c| c.invoice_id == inv.id)
                            .collect::<Vec<_>>();
                        let available = if inv.status == InvoiceStatus::Paid {
                            inv.total_cents
                                - refunds.iter().map(|c| c.cents).sum::<i64>()
                        } else {
                            0
                        };
                        <section class="invoice">
                            <div class="row">
                                <div>
                                    <a href=(r.label.url((t, inv.shipment_id))?)>
                                        (inv.reference)
                                    </a>
                                    <p>
                                        "Invoice #"
                                        (inv.id.to_string())
                                        " · "
                                        (time(inv.created_at))
                                    </p>
                                </div>
                                <b>(money(inv.total_cents))</b>
                                <span class="tag">(if voided { "Voided".to_owned() } else { format!("{:?}", inv.status) })</span>
                            </div>
                            if charge.is_none() {
                                if shipment.status == ShipmentStatus::Cancelled {
                                    <p>"Voided before charge · nothing due"</p>
                                } else {
                                    <form (r.capture.url((t, inv.id))?.form_attrs())>
                                        (auth.csrf_field(cx)?)
                                        <button>
                                            "Charge "
                                            (money(inv.total_cents))
                                        </button>
                                    </form>
                                }
                            } else if voided {
                                <p>"Charge stopped before acceptance · nothing due"</p>
                            } else if inv.status == InvoiceStatus::Open {
                                <a href=(r.ops.url(t)?)>
                                    "Charge pending · inspect outcome"
                                </a>
                            }
                            for refund in refunds {
                                let settled = paid.contains(&refund.operation);
                                <p>
                                    <b>
                                        "Refund "
                                        (money(refund.cents))
                                    </b>
                                    " · "
                                    (&refund.reason)
                                    " · "
                                    if settled {
                                        "Settled"
                                    } else {
                                        "Pending"
                                    }
                                </p>
                            }
                            if available > 0 {
                                <details>
                                    <summary>
                                        "Refund up to "
                                        (money(available))
                                    </summary>
                                    <form
                                        class="bar"
                                        (r.refund.url((t, inv.id))?.form_attrs())
                                    >
                                        (auth.csrf_field(cx)?)
                                        <input type="hidden" name="request" value=(opaque()?)>
                                        <label>
                                            "Amount in cents"
                                            <input
                                                type="number"
                                                min="1"
                                                max=(available)
                                                name="amount_cents"
                                                required=(true)
                                            >
                                        </label>
                                        <label>
                                            "Reason"
                                            <input maxlength="160" name="reason" required=(true)>
                                        </label>
                                        <button>"Request refund"</button>
                                    </form>
                                </details>
                            }
                        </section>
                    }
                </main>
            </body>
        </html>
    }
    .boxed()
}

pub fn ops(
    cx: &Cx,
    t: TenantId,
    r: AppRoutes,
    (mut db, auth, mut reports): (Db, Auth<DispatchAuth>, Db<AnalyticsDb>),
) -> BoxView<'_> {
    view!{
        let () = finance(cx, auth)?;
        let tenant = merchant(&mut db, t).await?;
        let pending = Operation::filter(Operation::fields().tenant_id().eq(t))
            .filter(Operation::fields().state().eq(OperationState::Pending))
            .order_by(Operation::fields().id().desc())
            .exec(&mut db)
            .await?;
        let receipts = ProviderReceipt::filter(
            ProviderReceipt::fields().tenant_id().eq(t),
        ).select(ProviderReceipt::fields().operation()).exec(&mut db).await?;
        let ids = pending
            .iter()
            .map(|o| cadre::data::OutboxId::try_from(o.job_id))
            .collect::<Result<Vec<_>>>()?;
        let jobs = if ids.is_empty() {
            vec![]
        } else {
            OutboxEntry::filter(
                toasty::stmt::Expr::in_list(OutboxEntry::fields().id(), ids),
            ).exec(&mut db).await?
        };
        let ledger = Ledger::filter(Ledger::fields().tenant_id().eq(t)).exec(&mut db).await?;
        let events = Settlement::filter(Settlement::fields().tenant_id().eq(t))
            .order_by(Settlement::fields().event_id().desc())
            .exec(&mut reports)
            .await;
        let log = Audit::filter(Audit::fields().tenant_id().eq(t))
            .order_by(Audit::fields().id().desc())
            .limit(40)
            .exec(&mut db)
            .await?;
        <html lang="en">
            (head(cx, &r, "Operations"))
            <body>
                (nav(cx, &r, &tenant, auth, "Operations"))
                <main>
                    <small>"Finance"</small>
                    <h1>"Operations"</h1>
                    <div class="split">
                        <div>
                            <section>
                                <h2>"Pending outcomes & dead work"</h2>
                                if pending.is_empty() {
                                    <p>"No pending provider requests."</p>
                                }
                                for op in pending {
                                    let accepted = receipts.contains(&op.operation);
                                    let job = jobs.iter().find(|j| j.id.get() == op.job_id);
                                    <div class="row">
                                        <div>
                                            <strong>
                                                (op.kind)
                                                " · "
                                                if accepted {
                                                    "Accepted, awaiting confirmation"
                                                } else {
                                                    "Awaiting provider"
                                                }
                                            </strong>
                                            <p>(op.operation.clone())</p>
                                            <p>
                                                (time(op.created_at))
                                                if let Some(job) = job {
                                                    (format!(" · {:?} · attempt {}", job.state, job.attempt))
                                                }
                                            </p>
                                        </div>
                                        <form (r.replay.url(t)?.form_attrs())>
                                            (auth.csrf_field(cx)?)
                                            <input type="hidden" name="operation" value=(op.operation)>
                                            <button>
                                                if accepted {
                                                    "Reconcile"
                                                } else {
                                                    "Replay"
                                                }
                                            </button>
                                        </form>
                                    </div>
                                }
                            </section>
                            <section>
                                <h2>"Settlement report"</h2>
                                if let Ok(rows) = events {
                                    <strong>
                                        (money(rows.iter().map(|e| e.cents).sum()))
                                        " net"
                                    </strong>
                                    <p>
                                        (rows.len())
                                        " of "
                                        (ledger.len())
                                        " ledger events reported · "
                                        (ledger.iter().filter(|e| !e.projected).count())
                                        " awaiting acknowledgement"
                                    </p>
                                    for event in rows.into_iter().take(12) {
                                        <div class="row">
                                            <div>
                                                "Invoice #"
                                                (event.invoice_id.to_string())
                                                <p>(time(event.occurred_at))</p>
                                            </div>
                                            <b>(money(event.cents))</b>
                                        </div>
                                    }
                                } else {
                                    <p role="alert">
                                        "Reporting unavailable. Primary records are safe. Retry after reconnecting."
                                    </p>
                                }
                                <form (r.rebuild.url(t)?.form_attrs())>
                                    (auth.csrf_field(cx)?)
                                    <button>"Rebuild from ledger"</button>
                                </form>
                            </section>
                        </div>
                        <aside>
                            <h2>"Audit history"</h2>
                            if log.is_empty() {
                                <p>"No activity yet."</p>
                            }
                            <ol class="rail">
                                for entry in log {
                                    <li>
                                        (entry.action)
                                        <p>(time(entry.occurred_at))</p>
                                    </li>
                                }
                            </ol>
                        </aside>
                    </div>
                </main>
            </body>
        </html>
    }.boxed()
}
pub fn admin(cx: &Cx, t: TenantId, r: AppRoutes, (mut db, auth): SessionInputs) -> BoxView<'_> {
    view!{
        let () = if auth.membership(cx)?.role == Role::Owner {
            Ok(())
        } else {
            Err(forbidden())
        }?;
        let tenant = merchant(&mut db, t).await?;
        let members = Membership::filter(Membership::fields().tenant_id().eq(t)).exec(
            &mut db,
        ).await?;
        let accounts = Account::filter(
            toasty::stmt::Expr::in_list(
                Account::fields().id(),
                members.iter().map(|m| m.account_id).collect::<Vec<_>>(),
            ),
        ).exec(&mut db).await?;
        let clients = CadreBearerToken::filter(
            CadreBearerToken::fields().tenant_id().eq(Some(t.to_string())),
        ).filter(CadreBearerToken::fields().revoked_at().is_none()).exec(&mut db).await?;
        <html lang="en">
            (head(cx, &r, "Settings"))
            <body>
                (nav(cx, &r, &tenant, auth, "Settings"))
                <main>
                    <small>"Administration"</small>
                    <h1>"Settings"</h1>
                    <div class="split">
                        <div>
                            <section>
                                <h2>"Members"</h2>
                                for member in members {
                                    let user = accounts
                                        .iter()
                                        .find(|a| a.id == member.account_id)
                                        .ok_or_else(not_found)?;
                                    <div class="row">
                                        <div>
                                            <strong>(&user.email)</strong>
                                            <p>(format!("{:?}", member.role))</p>
                                        </div>
                                        if user.id != auth.user(cx)?.id {
                                            <form class="bar" (r.member.url(t)?.form_attrs())>
                                                (auth.csrf_field(cx)?)
                                                <input
                                                    type="hidden"
                                                    name="account"
                                                    value=(user.id.to_string())
                                                >
                                                <label>
                                                    "Role"
                                                    <select name="role">
                                                        for role in [
                                                            Role::Ops,
                                                            Role::Finance,
                                                            Role::Viewer,
                                                            Role::Owner,
                                                        ] {
                                                            <option selected=(role == member.role)>
                                                                (format!("{role:?}"))
                                                            </option>
                                                        }
                                                    </select>
                                                </label>
                                                <button>"Save"</button>
                                            </form>
                                        }
                                    </div>
                                }
                            </section>
                            <section>
                                <h2>"API clients"</h2>
                                if clients.is_empty() {
                                    <p>"No active keys."</p>
                                }
                                for client in clients {
                                    <div class="row">
                                        <div>
                                            <strong>(client.label.unwrap_or_default())</strong>
                                            <p>(client.grant_json)</p>
                                        </div>
                                    </div>
                                }
                                <p>
                                    "Reuse a label to rotate or revoke it. New secrets appear once."
                                </p>
                                <form class="bar" (r.client.url(t)?.form_attrs())>
                                    (auth.csrf_field(cx)?)
                                    <label>
                                        "Client label"
                                        <input name="label" maxlength="48" required=(true)>
                                    </label>
                                    <label>
                                        "Access"
                                        <select name="scope">
                                            <option>"Read"</option>
                                            <option>"Shipping"</option>
                                            <option>"Finance"</option>
                                            <option>"Revoke"</option>
                                        </select>
                                    </label>
                                    <button>"Apply"</button>
                                </form>
                            </section>
                        </div>
                        <aside>
                            <h2>"Local integrations"</h2>
                            <p>
                                "Simulate a lost callback after acceptance. Finance can reconcile the stable key in Operations."
                            </p>
                            <form (r.settings.url(t)?.form_attrs())>
                                (auth.csrf_field(cx)?)
                                for (field, title, enabled) in [
                                    ("carrier", "Carrier", tenant.carrier_timeout),
                                    ("payments", "Payments", tenant.payment_timeout),
                                ] {
                                    <label>
                                        (title)
                                        <select name=(field)>
                                            <option value="false" selected=(!enabled)>
                                                "Normal delivery"
                                            </option>
                                            <option value="true" selected=(enabled)>
                                                "Timeout after acceptance"
                                            </option>
                                        </select>
                                    </label>
                                }
                                <button>"Save settings"</button>
                            </form>
                        </aside>
                    </div>
                </main>
            </body>
        </html>
    }.boxed()
}
