//! Single source of truth for every Backroom HTTP route path, method, and typed capture.
//!
//! Notice `OrdersRoutes` has ZERO knowledge of `AppRoutes` or its mount prefix,
//! so it mounts cleanly under both `/orgs/{org_id}` and `/legacy/orgs/{org_id}`
//! with isolated `RouteId`s, links, forms, and `303 See Other` redirects.

use cadre_route::{Endpoint, Get, Mountable, Post, RouterBuilderExt, Scope, UnmountedEndpoints};
use topcoat::router::{Router, RouterBuilder};

use crate::{
    handlers,
    models::{OrderId, OrgId},
};

/// Portable orders subrouter — reusable under any `Scope<(OrgId,)>`.
#[derive(Clone, Debug)]
pub struct OrdersRoutes {
    pub index: Endpoint<Get, (OrgId,)>,
    pub show: Endpoint<Get, (OrgId, OrderId)>,
    pub refund_form: Endpoint<Post, (OrgId, OrderId)>,
}

impl OrdersRoutes {
    #[must_use]
    pub fn under(org_scope: &Scope<(OrgId,)>) -> Self {
        let orders = org_scope.lit("orders");
        let one = orders.param::<OrderId>("order_id");
        Self {
            index: orders.get(),
            show: one.get(),
            refund_form: one.lit("refund").post(),
        }
    }
}

impl Mountable for &OrdersRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder
            .mount(self.index.page_with(self.clone(), handlers::orders_index))
            .mount(self.show.page_with(self.clone(), handlers::order_show))
            .mount(
                self.refund_form
                    .route_with(self.clone(), handlers::order_refund_form),
            )
    }
}

/// Complete typed route tree for Backroom.
#[derive(Clone, Debug)]
pub struct AppRoutes {
    root: Scope,
    pub home: Endpoint<Get>,
    pub login: Endpoint<Post>,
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
        let orgs = root.lit("orgs").param::<OrgId>("org_id");
        let legacy_orgs = root.lit("legacy").lit("orgs").param::<OrgId>("org_id");
        let api_order = root
            .lit("api")
            .lit("v1")
            .lit("orgs")
            .param::<OrgId>("org_id")
            .lit("orders")
            .param::<OrderId>("order_id");

        Self {
            home: root.get(),
            login: root.lit("login").post(),
            logout: root.lit("logout").post(),
            orders: OrdersRoutes::under(&orgs),
            legacy_orders: OrdersRoutes::under(&legacy_orgs),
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

impl Mountable for &AppRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder
            .mount(self.home.page(handlers::home))
            .mount(self.login.route_with(self.clone(), handlers::login))
            .mount(self.logout.route_with(self.clone(), handlers::logout))
            .mount(&self.orders)
            .mount(&self.legacy_orders)
            .mount(self.api_refund_json.route(handlers::api_refund_json))
    }
}
