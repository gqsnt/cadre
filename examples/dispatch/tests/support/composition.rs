use crate::{AuditConfig, AuditSink, DispatchIdentity, audit, shipping};
use cadre::prelude::*;

struct Routes(Scope);

impl Default for Routes {
    fn default() -> Self {
        Self(Scope::root())
    }
}

impl TypedRouteTree for Routes {
    type Needs = RouteNeeds<Enqueue<crate::SyncShipment>>;

    fn root_scope(&self) -> &Scope {
        &self.0
    }

    fn mount_typed(self, router: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        router
    }
}

#[test]
fn fragments_compose_in_either_order() {
    let app = shipping::install!(cadre::app!());
    let _ = audit::install!(app)
        .auth_managed::<DispatchIdentity>()
        .routes::<Routes>();

    let app = audit::install!(cadre::app!());
    let _ = shipping::install!(app)
        .auth_managed::<DispatchIdentity>()
        .routes_typed_with(|_| Ok(Routes::default()));
}

#[test]
fn shipping_accepts_a_provided_sink() -> Result<()> {
    let sink = AuditSink::boot(AuditConfig {
        retention_days: 1,
        environment: "test".into(),
    })?;
    let _ = shipping::install!(cadre::app!().provide(sink))
        .auth_managed::<DispatchIdentity>()
        .routes::<Routes>();
    Ok(())
}
