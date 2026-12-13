//! Typed Dispatch endpoints and their HTTP admission policies.

use std::{num::NonZeroU32, time::Duration};

use cadre::{
    CorsPolicy, Guard, GuestCsrfExt, RateLimit,
    auth::{Access, TenantScope},
    http::LimitKey,
    prelude::*,
    route::{PageBinding, RouteBinding},
};
use topcoat::router::RouterBuilder;

pub use crate::shipping::routes::TenantsRoutes;
use crate::{InvoiceId, TenantId, handlers};

const TENANT_ID: &str = "tenant_id";
const INVOICE_ID: &str = "invoice_id";

/// Dispatch's complete typed route tree.
#[derive(Clone)]
pub struct AppRoutes {
    pub(crate) root: Scope,
    pub(crate) api_tenant: TenantScope,
    pub health: HealthRoutes,
    pub login: Endpoint<Get>,
    pub login_submit: Endpoint<Post>,
    pub logout: Endpoint<Post>,
    pub tenants: TenantsRoutes,
    pub api_create_shipment: Endpoint<Post, (TenantId,)>,
    pub api_refund_invoice: Endpoint<Post, (TenantId, InvoiceId)>,
    pub api_tenant_analytics: Endpoint<Get, (TenantId,)>,
    pub payment_webhook: Endpoint<Post>,
}

impl Default for AppRoutes {
    fn default() -> Self {
        Self::new()
    }
}

impl AppRoutes {
    fn login_endpoint(root: &Scope) -> Endpoint<Get> {
        root.lit("login").get()
    }

    pub fn login_url() -> RouteUrl<Get> {
        Self::login_endpoint(&Scope::root()).url_static()
    }

    pub fn new() -> Self {
        let root = Scope::root();
        let tenant = root.lit("tenants").param::<TenantId>(TENANT_ID);
        let api_tenant = root
            .lit("api")
            .lit("v1")
            .lit("tenants")
            .param::<TenantId>(TENANT_ID);
        let invoice = api_tenant.lit("invoices").param::<InvoiceId>(INVOICE_ID);
        Self {
            health: HealthRoutes::under(&root),
            login: Self::login_endpoint(&root),
            login_submit: root.lit("login").post(),
            logout: root.lit("logout").post(),
            tenants: TenantsRoutes::under(&tenant),
            api_create_shipment: api_tenant.lit("shipments").post(),
            api_refund_invoice: invoice.lit("refunds").post(),
            api_tenant_analytics: api_tenant.lit("analytics").get(),
            payment_webhook: root.lit("webhooks").lit("payments").post(),
            api_tenant: TenantScope::new(&api_tenant),
            root,
        }
    }
}

// Managed auth requires an explicit public policy on health endpoints.
pub(crate) struct PublicHealth(pub(crate) HealthRoutes);

impl TypedMountable for PublicHealth {
    type Needs = <HealthRoutes as TypedMountable>::Needs;

    fn mount_into_builder(self, builder: RouterBuilder) -> RouterBuilder {
        self.0.mount_public(builder)
    }
}

pub(crate) fn portal_cors() -> CorsPolicy {
    CorsPolicy::origins(["https://portal.dispatch.example"])
        .allow_headers(["authorization", "content-type", "idempotency-key"])
        .max_age(Duration::from_secs(600))
}

impl AppRoutes {
    pub(crate) fn login(&self) -> PageBinding<(), Self> {
        self.login
            .page_with_deps(self.clone(), handlers::login_page)
            .protected(Guard::None, Access::Public)
            .format(Format::Html)
    }

    pub(crate) fn login_submit(
        &self,
    ) -> RouteBinding<Post, (), Self, RouteNeeds<handlers::SessionInputs>> {
        self.login_submit
            .route_with_deps(self.clone(), handlers::login_submit)
            .guest_csrf()
            .protected(Guard::None, Access::Public)
            .format(Format::Html)
            .pre_auth_rate_limited("dispatch.login", quota(5, 5, LimitKey::Ip))
    }

    pub(crate) fn logout(
        &self,
    ) -> RouteBinding<Post, (), Self, RouteNeeds<handlers::SessionInputs>> {
        self.logout
            .route_with_deps(self.clone(), handlers::logout)
            .protected(Guard::Session, Access::Authenticated)
            .format(Format::Html)
    }

    pub(crate) fn api_refund_invoice(
        &self,
        cors: CorsPolicy,
    ) -> RouteBinding<Post, (TenantId, InvoiceId), (), RouteNeeds<handlers::RefundInputs>> {
        self.api_refund_invoice
            .route_deps(handlers::api_refund_invoice)
            .protected(Guard::Bearer, Access::tenant(&self.api_tenant))
            .format(Format::Json)
            .cors(cors)
    }

    pub(crate) fn api_tenant_analytics(
        &self,
    ) -> RouteBinding<Get, (TenantId,), (), RouteNeeds<handlers::AnalyticsInputs>> {
        self.api_tenant_analytics
            .route_deps(handlers::api_tenant_analytics)
            .protected(Guard::Bearer, Access::tenant(&self.api_tenant))
            .format(Format::Json)
    }

    pub(crate) fn payment_webhook(
        &self,
    ) -> RouteBinding<Post, (), (), RouteNeeds<handlers::WebhookInputs>> {
        self.payment_webhook
            .route_deps(handlers::payment_webhook)
            .protected(Guard::None, Access::Public)
            .format(Format::Json)
    }
}

pub(crate) fn quota(per_min: u32, burst: u32, key: LimitKey) -> RateLimit {
    RateLimit::per_min(NonZeroU32::new(per_min).expect("positive Dispatch quota"))
        .burst(NonZeroU32::new(burst).expect("positive Dispatch burst"))
        .by(key)
}
