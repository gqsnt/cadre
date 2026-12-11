//! Typed Dispatch endpoints and their HTTP admission policies.

use std::{num::NonZeroU32, time::Duration};

use cadre::{
    Guard, PolicyGroup, Profile, RateLimit,
    auth::{Access, TenantScope},
    http::LimitKey,
    livez,
    prelude::*,
    readyz,
};
use topcoat::router::{
    Body, LayerFn, LayerFuture, Next, RouterBuilder, error::bad_request, try_raw_path_params,
};

use crate::{InvoiceId, PaymentGateway, ShipmentId, TenantId, handlers};

const TENANT_ID: &str = "tenant_id";
const SHIPMENT_ID: &str = "shipment_id";
const INVOICE_ID: &str = "invoice_id";

fn validate_id_captures<'a>(cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
    Box::pin(async move {
        if let Some(params) = try_raw_path_params(cx) {
            for (name, value) in params {
                if matches!(name, TENANT_ID | SHIPMENT_ID | INVOICE_ID)
                    && !value.as_str().parse::<i64>().is_ok_and(|id| id > 0)
                {
                    return Err(bad_request(format!("invalid path parameter `{name}`")).into());
                }
            }
        }
        next.run(cx, body).await
    })
}

/// HTML shipments under a caller-supplied tenant scope.
#[derive(Clone, Debug)]
pub struct TenantsRoutes {
    tenant: TenantScope,
    pub shipments_index: Endpoint<Get, (TenantId,)>,
    pub shipment_create_form: Endpoint<Post, (TenantId,)>,
    pub shipment_label: Endpoint<Get, (TenantId, ShipmentId)>,
}

impl TenantsRoutes {
    pub fn under(scope: &Scope<(TenantId,)>) -> Self {
        let shipments = scope.lit("shipments");
        Self {
            tenant: TenantScope::new(scope),
            shipments_index: shipments.get(),
            shipment_create_form: shipments.post(),
            shipment_label: shipments
                .param::<ShipmentId>(SHIPMENT_ID)
                .lit("label")
                .get(),
        }
    }
}

impl Mountable for TenantsRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        (&self).mount_into(builder)
    }
}

impl Mountable for &TenantsRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder
            .mount(
                PolicyGroup::new(Guard::Session, Access::tenant(&self.tenant))
                    .format(Format::Html)
                    .mount(
                        self.shipments_index
                            .page_with(self.clone(), handlers::shipments_index),
                    )
                    .mount(
                        self.shipment_create_form
                            .route_with(self.clone(), handlers::shipment_create_form),
                    ),
            )
            .mount(
                self.shipment_label
                    .page(handlers::shipment_label)
                    .protected(Guard::None, Access::signed_url("shipments.label"))
                    .format(Format::Html),
            )
    }
}

/// Dispatch's complete typed route tree.
#[derive(Clone)]
pub struct AppRoutes {
    root: Scope,
    pub(crate) profile: Profile,
    api_tenant: TenantScope,
    pub livez: Endpoint<Get>,
    pub readyz: Endpoint<Get>,
    pub login: Endpoint<Get>,
    pub login_submit: Endpoint<Post>,
    pub logout: Endpoint<Post>,
    pub tenants: TenantsRoutes,
    pub api_create_shipment: Endpoint<Post, (TenantId,)>,
    pub api_refund_invoice: Endpoint<Post, (TenantId, InvoiceId)>,
    pub api_tenant_analytics: Endpoint<Get, (TenantId,)>,
    pub payment_webhook: Endpoint<Post>,
}

impl AppRoutes {
    fn login_endpoint(root: &Scope) -> Endpoint<Get> {
        root.lit("login").get()
    }

    pub fn login_url() -> RouteUrl<Get> {
        Self::login_endpoint(&Scope::root()).url_static()
    }

    pub fn for_profile(profile: Profile) -> Self {
        let root = Scope::root();
        let tenant = root.lit("tenants").param::<TenantId>(TENANT_ID);
        let api_tenant = root
            .lit("api")
            .lit("v1")
            .lit("tenants")
            .param::<TenantId>(TENANT_ID);
        let invoice = api_tenant.lit("invoices").param::<InvoiceId>(INVOICE_ID);
        Self {
            livez: root.lit("livez").get(),
            readyz: root.lit("readyz").get(),
            login: Self::login_endpoint(&root),
            login_submit: root.lit("login").post(),
            logout: root.lit("logout").post(),
            tenants: TenantsRoutes::under(&tenant),
            api_create_shipment: api_tenant.lit("shipments").post(),
            api_refund_invoice: invoice.lit("refunds").post(),
            api_tenant_analytics: api_tenant.lit("analytics").get(),
            payment_webhook: root.lit("webhooks").lit("payments").post(),
            api_tenant: TenantScope::new(&api_tenant),
            profile,
            root,
        }
    }
}

impl RouteTree for AppRoutes {
    fn root_scope(&self) -> &Scope {
        &self.root
    }
}

impl Mountable for AppRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        (&self).mount_into(builder)
    }
}

impl Mountable for &AppRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        let cors = CorsPolicy::origins(["https://portal.dispatch.example"])
            .allow_headers(["authorization", "content-type", "idempotency-key"])
            .max_age(Duration::from_secs(600));
        builder
            .layer(LayerFn::new(Some("/"), validate_id_captures))
            .mount(
                self.livez
                    .route(livez)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Json),
            )
            .mount(
                self.readyz
                    .route(readyz)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Json),
            )
            .mount(
                self.login
                    .page_with(self.clone(), handlers::login_page)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                self.login_submit
                    .route_with(self.clone(), handlers::login_submit)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html)
                    .pre_auth_rate_limited("dispatch.login", quota(5, 5, LimitKey::Ip)),
            )
            .mount(
                self.logout
                    .route_with(self.clone(), handlers::logout)
                    .protected(Guard::Session, Access::Authenticated)
                    .format(Format::Html),
            )
            .mount(&self.tenants)
            .mount(
                self.api_create_shipment
                    .route(handlers::api_create_shipment)
                    .protected(Guard::Bearer, Access::tenant(&self.api_tenant))
                    .format(Format::Json)
                    .body_limit(32 * 1024)
                    .cors(cors.clone())
                    .rate_limited(
                        "dispatch.api.shipments",
                        RateLimit::both(
                            quota(30, 10, LimitKey::ApiToken),
                            quota(60, 20, LimitKey::Ip),
                        ),
                    ),
            )
            .mount(
                self.api_refund_invoice
                    .route(handlers::api_refund_invoice)
                    .protected(Guard::Bearer, Access::tenant(&self.api_tenant))
                    .format(Format::Json)
                    .cors(cors),
            )
            .mount(
                self.api_tenant_analytics
                    .route(handlers::api_tenant_analytics)
                    .protected(Guard::Bearer, Access::tenant(&self.api_tenant))
                    .format(Format::Json),
            )
            .mount(
                self.payment_webhook
                    .route(handlers::payment_webhook)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Json)
                    .webhook_from::<PaymentGateway>(PaymentGateway::webhook_verifier),
            )
    }
}

fn quota(per_min: u32, burst: u32, key: LimitKey) -> RateLimit {
    RateLimit::per_min(NonZeroU32::new(per_min).expect("positive Dispatch quota"))
        .burst(NonZeroU32::new(burst).expect("positive Dispatch burst"))
        .by(key)
}
