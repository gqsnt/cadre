use topcoat::router::RouterBuilder;

use crate::{
    Access, BindingFormatExt, BindingPolicyExt, Endpoint, Format, Get, Guard, Mountable,
    RouterBuilderExt, Scope, livez, readyz, route::RouteBinding,
};

/// Typed health probes. Mount explicitly to expose them in an application.
#[derive(Clone, Debug)]
pub struct HealthRoutes {
    pub livez: Endpoint<Get>,
    pub readyz: Endpoint<Get>,
}

impl HealthRoutes {
    pub fn new() -> Self {
        Self::under(&Scope::root())
    }

    /// Declare both probes in the application's route tree for mount verification.
    pub fn under(scope: &Scope) -> Self {
        Self {
            livez: scope.lit("livez").get(),
            readyz: scope.lit("readyz").get(),
        }
    }

    fn bindings(&self) -> [RouteBinding<Get, (), ()>; 2] {
        [self.livez.route(livez), self.readyz.route(readyz)].map(|route| route.format(Format::Json))
    }

    /// Opt both JSON probes into public access when mounting in a [`crate::RouteSet`].
    /// Mounting `HealthRoutes` directly leaves the policy unspecified.
    pub fn public(self) -> impl cadre_route::TypedMountable<Needs = cadre_core::Nil> {
        PublicHealth(self)
    }

    /// Mount with an explicit public policy for applications using the auth layer.
    pub fn mount_public(&self, builder: RouterBuilder) -> RouterBuilder {
        self.mount_protected(builder, Guard::None, Access::Public)
    }

    pub fn mount_protected(
        &self,
        builder: RouterBuilder,
        guard: Guard,
        access: Access,
    ) -> RouterBuilder {
        self.bindings().into_iter().fold(builder, |builder, route| {
            builder.mount(route.protected(guard, access.clone()))
        })
    }
}

impl Default for HealthRoutes {
    fn default() -> Self {
        Self::new()
    }
}

impl Mountable for HealthRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        self.bindings()
            .into_iter()
            .fold(builder, |builder, route| builder.mount(route))
    }
}

impl cadre_route::TypedMountable for HealthRoutes {
    type Needs = cadre_core::Nil;

    fn mount_into_builder(self, builder: RouterBuilder) -> RouterBuilder {
        self.mount_into(builder)
    }
}

struct PublicHealth(HealthRoutes);

impl cadre_route::TypedMountable for PublicHealth {
    type Needs = cadre_core::Nil;

    fn mount_into_builder(self, builder: RouterBuilder) -> RouterBuilder {
        self.0.mount_public(builder)
    }
}
