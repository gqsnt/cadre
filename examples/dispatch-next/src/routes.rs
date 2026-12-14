//! Every path, including callback and static asset paths, is declared here.
use crate::{handlers as h, jobs::*, pages as p, *};
use cadre::{
    CorsPolicy, Guard, GuestCsrfExt, RateLimit,
    auth::{Access, TenantScope},
    http::LimitKey,
    prelude::*,
};
use std::{num::NonZeroU32, time::Duration};

#[derive(Clone)]
pub struct AppRoutes {
    root: Scope,
    web: TenantScope,
    api: TenantScope,
    health: HealthRoutes,
    pub css: Endpoint<Get>,
    pub home: Endpoint<Get>,
    pub login: Endpoint<Get>,
    pub login_submit: Endpoint<Post>,
    pub logout: Endpoint<Post>,
    pub track: Endpoint<Get, (String,)>,
    pub orders: Endpoint<Get, (TenantId,)>,
    pub detail: Endpoint<Get, (TenantId, OrderId)>,
    pub shipments: Endpoint<Get, (TenantId,)>,
    pub label: Endpoint<Get, (TenantId, ShipmentId)>,
    pub invoices: Endpoint<Get, (TenantId,)>,
    pub ops: Endpoint<Get, (TenantId,)>,
    pub admin: Endpoint<Get, (TenantId,)>,
    pub create: Endpoint<Post, (TenantId,)>,
    pub edit: Endpoint<Post, (TenantId, OrderId, i64)>,
    pub buy: Endpoint<Post, (TenantId, OrderId)>,
    pub pickup: Endpoint<Post, (TenantId, ShipmentId)>,
    pub cancel: Endpoint<Post, (TenantId, ShipmentId)>,
    pub advance: Endpoint<Post, (TenantId, ShipmentId)>,
    pub capture: Endpoint<Post, (TenantId, InvoiceId)>,
    pub refund: Endpoint<Post, (TenantId, InvoiceId)>,
    pub replay: Endpoint<Post, (TenantId,)>,
    pub rebuild: Endpoint<Post, (TenantId,)>,
    pub settings: Endpoint<Post, (TenantId,)>,
    pub member: Endpoint<Post, (TenantId,)>,
    pub client: Endpoint<Post, (TenantId,)>,
    pub api_import: Endpoint<Post, (TenantId,)>,
    pub api_buy: Endpoint<Post, (TenantId, OrderId)>,
    pub api_status: Endpoint<Get, (TenantId, OrderId)>,
    pub api_refund: Endpoint<Post, (TenantId, InvoiceId)>,
    pub api_analytics: Endpoint<Get, (TenantId,)>,
    pub carrier: Endpoint<Post>,
    pub payments: Endpoint<Post>,
}
impl Default for AppRoutes {
    fn default() -> Self {
        let root = Scope::root();
        let web = root.lit("orgs").param::<TenantId>("org");
        let api = root
            .lit("api")
            .lit("v1")
            .lit("orgs")
            .param::<TenantId>("org");
        let order = web.lit("orders").param::<OrderId>("order");
        let shipment = web.lit("shipments").param::<ShipmentId>("shipment");
        let invoice = web.lit("invoices").param::<InvoiceId>("invoice");
        let api_order = api.lit("orders").param::<OrderId>("order");
        Self {
            health: HealthRoutes::under(&root),
            web: TenantScope::new(&web),
            api: TenantScope::new(&api),
            css: root.lit("app.css").get(),
            home: root.get(),
            login: root.lit("login").get(),
            login_submit: root.lit("login").post(),
            logout: root.lit("logout").post(),
            track: root.lit("track").param::<String>("reference").get(),
            orders: web.lit("orders").get(),
            detail: order.get(),
            shipments: web.lit("shipments").get(),
            label: shipment.lit("label").get(),
            invoices: web.lit("invoices").get(),
            ops: web.lit("ops").get(),
            admin: web.lit("admin").get(),
            create: web.lit("orders").post(),
            edit: order.lit("parcel").param::<i64>("revision").post(),
            buy: order.lit("buy").post(),
            pickup: shipment.lit("pickup").post(),
            cancel: shipment.lit("cancel").post(),
            advance: shipment.lit("advance").post(),
            capture: invoice.lit("charge").post(),
            refund: invoice.lit("refund").post(),
            replay: web.lit("ops").lit("replay").post(),
            rebuild: web.lit("ops").lit("rebuild").post(),
            settings: web.lit("admin").lit("settings").post(),
            member: web.lit("admin").lit("member").post(),
            client: web.lit("admin").lit("client").post(),
            api_import: api.lit("orders").post(),
            api_buy: api_order.lit("buy").post(),
            api_status: api_order.get(),
            api_refund: api
                .lit("invoices")
                .param::<InvoiceId>("invoice")
                .lit("refunds")
                .post(),
            api_analytics: api.lit("analytics").get(),
            carrier: root.lit("hooks").lit("carrier").post(),
            payments: root.lit("hooks").lit("payments").post(),
            root,
        }
    }
}
impl AppRoutes {
    pub fn login_url() -> RouteUrl<Get> {
        Self::default().login.url_static()
    }
}
impl TypedRouteTree for AppRoutes {
    type Needs = RouteNeeds<(
        Db,
        Db<AnalyticsDb>,
        Auth<DispatchAuth>,
        Service<FraudScorer>,
        Service<Provider>,
        Job<Buy>,
        Job<Payment>,
        Job<Project>,
        Job<IssueRefund>,
    )>;
    fn root_scope(&self) -> &Scope {
        &self.root
    }
    fn mount_typed(self, r: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        let cors = CorsPolicy::origins(["https://portal.dispatch.example"])
            .allow_headers(["authorization", "content-type", "idempotency-key"])
            .max_age(Duration::from_secs(600));
        r.mount(self.health.clone().public())
            .mount(
                self.css
                    .route(assets::stylesheet)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                self.home
                    .page_with(self.clone(), p::login)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                self.login
                    .page_with(self.clone(), p::login)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                self.login_submit
                    .route_with_deps(self.clone(), h::login_submit)
                    .guest_csrf()
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html)
                    .pre_auth_rate_limited("dispatch.login", quota(5, 5, LimitKey::Ip)),
            )
            .mount(
                self.logout
                    .route_with_deps(self.clone(), h::logout)
                    .protected(Guard::Session, Access::Authenticated)
                    .format(Format::Html),
            )
            .mount(
                self.track
                    .page_with_deps(self.clone(), p::track)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                self.orders
                    .page_with_deps(self.clone(), p::orders)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.detail
                    .page_with_deps(self.clone(), p::detail)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.shipments
                    .page_with_deps(self.clone(), p::shipments)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.label
                    .page_with_deps(self.clone(), p::label)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.invoices
                    .page_with_deps(self.clone(), p::invoices)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.ops
                    .page_with_deps(self.clone(), p::ops)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.admin
                    .page_with_deps(self.clone(), p::admin)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.create
                    .route_with_deps(self.clone(), h::create)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.edit
                    .route_with_deps(self.clone(), h::edit)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.buy
                    .route_with_deps(self.clone(), h::buy)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.pickup
                    .route_with_deps(self.clone(), h::pickup)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.cancel
                    .route_with_deps(self.clone(), h::cancel)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.advance
                    .route_with_deps(self.clone(), h::advance)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.capture
                    .route_with_deps(self.clone(), h::capture)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.refund
                    .route_with_deps(self.clone(), h::refund)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.replay
                    .route_with_deps(self.clone(), h::replay)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.rebuild
                    .route_with_deps(self.clone(), h::rebuild)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.settings
                    .route_with_deps(self.clone(), h::settings)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.member
                    .route_with_deps(self.clone(), h::member)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.client
                    .route_with_deps(self.clone(), h::client)
                    .protected(Guard::Session, Access::tenant(&self.web))
                    .format(Format::Html),
            )
            .mount(
                self.api_import
                    .route_deps(h::api_import)
                    .protected(Guard::Bearer, Access::tenant(&self.api))
                    .format(Format::Json)
                    .body_limit(16384)
                    .cors(cors.clone())
                    .rate_limited(
                        "dispatch.api.orders",
                        RateLimit::both(
                            quota(30, 10, LimitKey::ApiToken),
                            quota(60, 20, LimitKey::Ip),
                        ),
                    ),
            )
            .mount(
                self.api_buy
                    .route_deps(h::api_buy)
                    .protected(Guard::Bearer, Access::tenant(&self.api))
                    .format(Format::Json)
                    .body_limit(16384)
                    .cors(cors.clone()),
            )
            .mount(
                self.api_status
                    .route_deps(h::api_status)
                    .protected(Guard::Bearer, Access::tenant(&self.api))
                    .format(Format::Json)
                    .body_limit(16384)
                    .cors(cors.clone()),
            )
            .mount(
                self.api_refund
                    .route_deps(h::api_refund)
                    .protected(Guard::Bearer, Access::tenant(&self.api))
                    .format(Format::Json)
                    .body_limit(16384)
                    .cors(cors.clone()),
            )
            .mount(
                self.api_analytics
                    .route_deps(h::api_analytics)
                    .protected(Guard::Bearer, Access::tenant(&self.api))
                    .format(Format::Json)
                    .body_limit(16384)
                    .cors(cors.clone()),
            )
            .mount(
                self.carrier
                    .route_deps(h::carrier)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Json)
                    .body_limit(8192)
                    .webhook_from(Provider::carrier),
            )
            .mount(
                self.payments
                    .route_deps(h::payments)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Json)
                    .body_limit(8192)
                    .webhook_from(Provider::payments),
            )
    }
}
fn quota(per_min: u32, burst: u32, key: LimitKey) -> RateLimit {
    RateLimit::per_min(NonZeroU32::new(per_min).expect("positive Dispatch quota"))
        .burst(NonZeroU32::new(burst).expect("positive Dispatch burst"))
        .by(key)
}
