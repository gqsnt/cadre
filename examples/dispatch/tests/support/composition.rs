use super::{Carrier, CarrierClient, Shipping, TrackingSweep};
use crate::{
    ANALYTICS_SCHEMA, AnalyticsDb, AppRoutes, AuditConfig, AuditSink, CancelShipment,
    ChargeInvoice, CreateShippingLabel, DailyRollupTrigger, DispatchError, DispatchHttp,
    DispatchIdentity, FraudScorer, IssueRefund, Mailer, MailerService, PRIMARY_SCHEMA,
    PaymentGateway, Payments, ProcessPaymentWebhook, PruneAuditTrail, RollupDayMetrics,
    SendInvoiceEmail, SendShipmentAlert, SyncShipment, audit::Audit,
};
use cadre::Priority::{High, Low, Normal};
use cadre::prelude::*;
use std::{ffi::OsStr, path::PathBuf};

struct Routes(Scope);

impl Default for Routes {
    fn default() -> Self {
        Self(Scope::root())
    }
}

impl TypedRouteTree for Routes {
    type Needs = RouteNeeds<Job<SyncShipment>>;

    fn root_scope(&self) -> &Scope {
        &self.0
    }

    fn mount_typed(self, router: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        router
    }
}

#[test]
fn fragments_compose_in_either_order() {
    let app = cadre::app!().into_builder().module::<Shipping>();
    let _ = app
        .module::<Audit>()
        .routine::<TrackingSweep>(Cadence::every_minutes(5))
        .routine::<PruneAuditTrail>(Cadence::daily_at(3, 0, "Europe/Paris"))
        .auth_managed::<DispatchIdentity>()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .routes::<Routes>();

    let app = cadre::app!().into_builder().module::<Audit>();
    let _ = app
        .module::<Shipping>()
        .routine::<TrackingSweep>(Cadence::every_minutes(5))
        .routine::<PruneAuditTrail>(Cadence::daily_at(3, 0, "Europe/Paris"))
        .auth_managed::<DispatchIdentity>()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .routes_typed_with(|_| Ok(Routes::default()));
}

#[test]
fn compact_plan_accepts_audit_before_shipping_with_a_route_factory() {
    let _ = cadre::app!()
        .module::<Audit>()
        .module::<Shipping>()
        .routine::<TrackingSweep>(Cadence::every_minutes(5))
        .routine::<PruneAuditTrail>(Cadence::daily_at(3, 0, "Europe/Paris"))
        .auth_managed::<DispatchIdentity>()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .routes_typed_with(|_| Ok(Routes::default()));
}

#[test]
fn shipping_accepts_a_provided_sink() -> Result<()> {
    let sink = AuditSink::boot(Config(AuditConfig {
        retention_days: 1,
        environment: "test".into(),
    }))?;
    let _ = cadre::app!()
        .provide(sink)
        .module::<Shipping>()
        .routine::<TrackingSweep>(Cadence::every_minutes(5))
        .auth_managed::<DispatchIdentity>()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .routes::<Routes>();
    Ok(())
}

fn inline_shipping() -> cadre::App {
    let app = cadre::app!()
        .into_builder()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .database::<AnalyticsDb>(ANALYTICS_SCHEMA)
        .domain("Billing", |app| {
            app.service::<PaymentGateway>()
                .concurrency::<Payments>(2, |p| {
                    p.job::<ProcessPaymentWebhook>(High)
                        .job::<IssueRefund>(High)
                        .job::<ChargeInvoice>(Normal)
                })
        });
    let app = app.domain("Shipping", |app| {
        app.service::<FraudScorer>()
            .service::<CarrierClient>()
            .concurrency::<Carrier>(4, |group| {
                group
                    .job::<CreateShippingLabel>(High)
                    .job::<SyncShipment>(Low)
                    .max_concurrent(2)
            })
            .job::<CancelShipment>()
    });
    let app = app
        .domain("Notifications", |app| {
            app.service::<MailerService>()
                .concurrency::<Mailer>(2, |m| {
                    m.job::<SendShipmentAlert>(High)
                        .job::<SendInvoiceEmail>(Normal)
                })
        })
        .domain("Reporting", |app| {
            app.job::<RollupDayMetrics>().max_concurrent(1)
        });
    app.domain("Audit", |app| app.service::<AuditSink>())
        .routine::<TrackingSweep>(Cadence::every_minutes(5))
        .routine::<DailyRollupTrigger>(Cadence::daily_at(2, 0, "America/New_York"))
        .routine::<PruneAuditTrail>(Cadence::daily_at(3, 0, "Europe/Paris"))
        .auth_managed::<DispatchIdentity>()
        .error_type::<DispatchError>()
        .extend::<DispatchHttp>()
        .bind_routes(|r: AppRoutes| {
            let cors = crate::routes::portal_cors();
            RouteSet::new(&r.root)
                .mount(r.health.clone().public())
                .mount(r.login())
                .mount(r.login_submit())
                .mount(r.logout())
                .mount(r.tenants.clone())
                .mount(r.create_shipment(cors.clone()))
                .mount(r.api_refund_invoice(cors))
                .mount(r.api_tenant_analytics())
                .mount(
                    r.payment_webhook()
                        .webhook_from(PaymentGateway::webhook_verifier),
                )
        })
}

#[tokio::test]
async fn named_and_inline_shipping_describe_the_same_app() -> Result<()> {
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR")
        .filter(|dir| !dir.is_empty())
        .expect("Cargo must supply CARGO_MANIFEST_DIR at test runtime");
    let config = PathBuf::from(manifest).join("cadre.toml");
    let args = [
        OsStr::new("dispatch"),
        OsStr::new("--config"),
        config.as_os_str(),
        OsStr::new("--secrets"),
        OsStr::new("missing.toml"),
        OsStr::new("describe"),
    ];
    for flags in [&["--json"][..], &["--tree", "--json"]] {
        let mut named = Vec::new();
        let mut inline = Vec::new();
        let args = args.into_iter().chain(flags.iter().map(OsStr::new));
        crate::app().run_with(args.clone(), &mut named).await?;
        inline_shipping().run_with(args, &mut inline).await?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&named)?,
            serde_json::from_slice::<serde_json::Value>(&inline)?
        );
    }
    Ok(())
}
