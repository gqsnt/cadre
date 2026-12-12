//! Single source of truth for every Backroom HTTP route path, method, typed capture,
//! and explicit `cadre-auth` policy (`Guard` + `Access` + `TenantScope`).
//!
//! Notice `OrdersRoutes` has ZERO knowledge of `AppRoutes` or its mount prefix,
//! so it mounts cleanly under both `/orgs/{org_id}` and `/legacy/orgs/{org_id}`
//! with isolated `RouteId`s, tenant membership checks, links, forms, and redirects.

use std::num::NonZeroU32;

use cadre::{
    AuthCx, Guard, GuestCsrfExt, RateLimit,
    auth::{Access, TenantScope},
    http::LimitKey,
    prelude::*,
    route::UnmountedEndpoints,
};
use topcoat::router::{Router, RouterBuilder};

use crate::{
    BackroomAuth, BrandService, handlers,
    jobs::{NotifyRefund, SendWelcomeEmail},
    models::{OrderId, OrgId},
};

const ORG_ID_PARAM: &str = "org_id";
const ORDER_ID_PARAM: &str = "order_id";

/// Portable orders subrouter — reusable under any `Scope<(OrgId,)>`.
#[derive(Clone, Debug)]
pub struct OrdersRoutes {
    tenant: TenantScope,
    receipt_leaf_name: &'static str,
    pub index: Endpoint<Get, (OrgId,)>,
    pub show: Endpoint<Get, (OrgId, OrderId)>,
    pub receipt: Endpoint<Get, (OrgId, OrderId)>,
    pub refund_form: Endpoint<Post, (OrgId, OrderId)>,
}

impl OrdersRoutes {
    #[must_use]
    pub fn under(org_scope: &Scope<(OrgId,)>) -> Self {
        Self::under_with_receipt_leaf(org_scope, "orders.receipt")
    }

    fn under_with_receipt_leaf(
        org_scope: &Scope<(OrgId,)>,
        receipt_leaf_name: &'static str,
    ) -> Self {
        let orders = org_scope.lit("orders");
        let one = orders.param::<OrderId>(ORDER_ID_PARAM);
        Self {
            tenant: TenantScope::new(org_scope),
            receipt_leaf_name,
            index: orders.get(),
            show: one.get(),
            receipt: one.lit("receipt").get(),
            refund_form: one.lit("refund").post(),
        }
    }

    #[must_use]
    pub fn receipt_leaf_name(&self) -> &'static str {
        self.receipt_leaf_name
    }
}

impl TypedMountable for OrdersRoutes {
    type Needs = RouteNeeds<(AuthCx<BackroomAuth>, Conn, Enqueue<NotifyRefund>)>;

    fn mount_into_builder(self, builder: RouterBuilder) -> RouterBuilder {
        (&self).mount_into_builder(builder)
    }
}

impl TypedMountable for &OrdersRoutes {
    type Needs = <OrdersRoutes as TypedMountable>::Needs;

    fn mount_into_builder(self, builder: RouterBuilder) -> RouterBuilder {
        CheckedRouter::<Self::Needs>::new(builder)
            .mount(
                self.index
                    .page_with_deps(self.clone(), handlers::orders_index)
                    .protected(Guard::Session, Access::tenant(&self.tenant))
                    .format(Format::Html),
            )
            .mount(
                self.show
                    .page_with_deps(self.clone(), handlers::order_show)
                    .protected(Guard::Session, Access::tenant(&self.tenant))
                    .format(Format::Html),
            )
            .mount(
                self.refund_form
                    .route_with_deps(self.clone(), handlers::order_refund_form)
                    .protected(Guard::Session, Access::tenant(&self.tenant))
                    .format(Format::Html),
            )
            .mount(
                self.receipt
                    .page_deps(handlers::order_receipt)
                    .protected(Guard::None, Access::signed_url(self.receipt_leaf_name))
                    .format(Format::Html),
            )
            .into_inner()
    }
}

/// Complete typed route tree for Backroom.
#[derive(Clone, Debug)]
pub struct AppRoutes {
    root: Scope,
    api_tenant: TenantScope,
    pub home: Endpoint<Get>,
    pub health: HealthRoutes,
    pub signup: Endpoint<Post>,
    pub login: Endpoint<Get>,
    pub login_submit: Endpoint<Post>,
    pub session_reset: Endpoint<Post>,
    pub logout: Endpoint<Post>,
    pub orders: OrdersRoutes,
    pub legacy_orders: OrdersRoutes,
    pub api_refund_json: Endpoint<Post, (OrgId, OrderId)>,
}

impl Default for AppRoutes {
    fn default() -> Self {
        Self::new()
    }
}

impl AppRoutes {
    #[must_use]
    pub fn new() -> Self {
        let root = Scope::root();
        let orgs = root.lit("orgs").param::<OrgId>(ORG_ID_PARAM);
        let legacy_orgs = root.lit("legacy").lit("orgs").param::<OrgId>(ORG_ID_PARAM);
        let api_orgs = root
            .lit("api")
            .lit("v1")
            .lit("orgs")
            .param::<OrgId>(ORG_ID_PARAM);
        let api_order = api_orgs.lit("orders").param::<OrderId>(ORDER_ID_PARAM);

        Self {
            home: root.get(),
            health: HealthRoutes::under(&root),
            signup: root.lit("signup").post(),
            login: root.lit("login").get(),
            login_submit: root.lit("login").post(),
            session_reset: root.lit("session").lit("reset").post(),
            logout: root.lit("logout").post(),
            orders: OrdersRoutes::under(&orgs),
            legacy_orders: OrdersRoutes::under_with_receipt_leaf(
                &legacy_orgs,
                "legacy_orders.receipt",
            ),
            api_tenant: TenantScope::new(&api_orgs),
            api_refund_json: api_order.lit("refunds").post(),
            root,
        }
    }

    /// Verifies that every endpoint defined in `AppRoutes` was actually mounted on `router`.
    pub fn verify_mounted(&self, router: &Router) -> Result<(), UnmountedEndpoints> {
        self.root.verify_mounted(router)
    }

    /// Panics at startup if any endpoint defined in `AppRoutes` was forgotten when building `router`.
    #[track_caller]
    pub fn assert_all_mounted(&self, router: &Router) {
        self.root.assert_all_mounted(router);
    }
}

// The default HealthRoutes mount omits the policy required by managed auth.
struct PublicHealth(HealthRoutes);

impl TypedMountable for PublicHealth {
    type Needs = <HealthRoutes as TypedMountable>::Needs;

    fn mount_into_builder(self, builder: RouterBuilder) -> RouterBuilder {
        self.0.mount_public(builder)
    }
}

impl TypedRouteTree for AppRoutes {
    type Needs = RouteNeeds<(
        AuthCx<BackroomAuth>,
        Conn,
        Service<BrandService>,
        Enqueue<SendWelcomeEmail>,
        Enqueue<NotifyRefund>,
    )>;

    fn root_scope(&self) -> &Scope<()> {
        &self.root
    }

    fn mount_typed(self, router: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        router
            .mount(PublicHealth(self.health.clone()))
            .mount(
                self.home
                    .page_with_deps(self.clone(), handlers::home)
                    .protected(Guard::Session, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                self.signup
                    .route_with_deps(self.clone(), handlers::signup)
                    .guest_csrf()
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html)
                    .pre_auth_rate_limited(
                        "backroom.signup",
                        RateLimit::per_min(NonZeroU32::new(5).unwrap())
                            .burst(NonZeroU32::new(5).unwrap())
                            .by(LimitKey::Ip),
                    ),
            )
            .mount(
                self.login
                    .page_with(self.clone(), handlers::login_page)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                self.session_reset
                    .route_with_deps(self.clone(), handlers::session_reset)
                    .csrf_exempt()
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                self.login_submit
                    .route_with_deps(self.clone(), handlers::login)
                    .guest_csrf()
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html)
                    .pre_auth_rate_limited(
                        "backroom.login",
                        RateLimit::per_min(NonZeroU32::new(5).unwrap())
                            .burst(NonZeroU32::new(5).unwrap())
                            .by(LimitKey::Ip),
                    ),
            )
            .mount(
                self.logout
                    .route_with_deps(self.clone(), handlers::logout)
                    .protected(Guard::Session, Access::Authenticated)
                    .format(Format::Html),
            )
            .mount(&self.orders)
            .mount(&self.legacy_orders)
            .mount(
                self.api_refund_json
                    .route_deps(handlers::api_refund_json)
                    .body_limit(16 * 1024)
                    .protected(Guard::Bearer, Access::tenant(&self.api_tenant))
                    .format(Format::Json),
            )
    }
}
