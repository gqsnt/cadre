//! Shipment bindings for browser and bearer requests.
use super::handlers;
use crate::{AppRoutes, ShipmentId, TenantId, routes::quota};
use cadre::{
    CorsPolicy, Guard, RateLimit,
    auth::{Access, TenantScope},
    http::LimitKey,
    prelude::*,
    route::RouteBinding,
};
use topcoat::router::RouterBuilder;

const SHIPMENT_ID: &str = "shipment_id";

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

impl TypedMountable for TenantsRoutes {
    type Needs = RouteNeeds<handlers::CreateInputs>;

    fn mount_into_builder(self, builder: RouterBuilder) -> RouterBuilder {
        (&self).mount_into_builder(builder)
    }
}

impl TypedMountable for &TenantsRoutes {
    type Needs = <TenantsRoutes as TypedMountable>::Needs;

    fn mount_into_builder(self, builder: RouterBuilder) -> RouterBuilder {
        CheckedRouter::<Self::Needs>::new(builder)
            .mount(
                self.shipments_index
                    .page_with_deps(self.clone(), handlers::shipments_index)
                    .protected(Guard::Session, Access::tenant(&self.tenant))
                    .format(Format::Html),
            )
            .mount(
                self.shipment_create_form
                    .route_with_deps(self.clone(), handlers::shipment_create_form)
                    .protected(Guard::Session, Access::tenant(&self.tenant))
                    .format(Format::Html),
            )
            .mount(
                self.shipment_label
                    .page_deps(handlers::shipment_label)
                    .protected(Guard::None, Access::signed_url("shipments.label"))
                    .format(Format::Html),
            )
            .into_inner()
    }
}

impl AppRoutes {
    pub(crate) fn create_shipment(
        &self,
        cors: CorsPolicy,
    ) -> RouteBinding<Post, (TenantId,), (), RouteNeeds<handlers::CreateInputs>> {
        self.api_create_shipment
            .route_deps(handlers::api_create_shipment)
            .protected(Guard::Bearer, Access::tenant(&self.api_tenant))
            .format(Format::Json)
            .body_limit(32 * 1024)
            .cors(cors)
            .rate_limited(
                "dispatch.api.shipments",
                RateLimit::both(
                    quota(30, 10, LimitKey::ApiToken),
                    quota(60, 20, LimitKey::Ip),
                ),
            )
    }
}
