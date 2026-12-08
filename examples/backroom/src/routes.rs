//! Single source of truth for every Backroom HTTP route path, method, and typed capture.
//!
//! Notice `OrdersRoutes` has ZERO knowledge of `AppRoutes` or its mount prefix,
//! so it mounts cleanly under both `/orgs/{org_id}` and `/legacy/orgs/{org_id}`
//! with isolated `RouteId`s, links, and `303 See Other` redirects.

use cadre_route::{Endpoint, Get, Post, Scope};
use topcoat::router::RouterBuilder;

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

    #[must_use]
    pub fn mount(&self, mut builder: RouterBuilder) -> RouterBuilder {
        builder = self
            .index
            .register_page_with(builder, self.clone(), handlers::orders_index);
        builder = self
            .show
            .register_page_with(builder, self.clone(), handlers::order_show);
        builder = self.refund_form.register_route_with(
            builder,
            self.clone(),
            handlers::order_refund_form,
        );
        builder
    }
}

/// Complete typed route tree for Backroom.
#[derive(Clone, Debug)]
pub struct AppRoutes {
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
        }
    }

    #[must_use]
    pub fn mount(&self, mut builder: RouterBuilder) -> RouterBuilder {
        builder = self.home.register_page(builder, handlers::home);
        builder = self
            .login
            .register_route_with(builder, self.clone(), handlers::login);
        builder = self
            .logout
            .register_route_with(builder, self.clone(), handlers::logout);
        builder = self.orders.mount(builder);
        builder = self.legacy_orders.mount(builder);
        builder = self
            .api_refund_json
            .register_route(builder, handlers::api_refund_json);
        builder
    }
}
