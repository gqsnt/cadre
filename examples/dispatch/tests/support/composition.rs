use crate::{
    ANALYTICS_SCHEMA, AnalyticsDb, AppRoutes, AuditConfig, AuditSink, CancelShipment, Carrier,
    CarrierClient, ChargeInvoice, CreateShippingLabel, DailyRollupTrigger, DispatchError,
    DispatchHttp, DispatchIdentity, FraudScorer, IssueRefund, Mailer, MailerService,
    PRIMARY_SCHEMA, PaymentGateway, Payments, ProcessPaymentWebhook, RollupDayMetrics,
    SendInvoiceEmail, SendShipmentAlert, SyncShipment, TrackingSweep, audit::Audit,
    shipping::Shipping,
};
use cadre::Priority::{High, Low, Normal};
use cadre::prelude::*;

struct Routes(Scope);

impl Default for Routes {
    fn default() -> Self {
        Self(Scope::root())
    }
}

impl TypedRouteTree for Routes {
    type Needs = RouteNeeds<Enqueue<SyncShipment>>;

    fn root_scope(&self) -> &Scope {
        &self.0
    }

    fn mount_typed(self, router: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        router
    }
}

#[test]
fn fragments_compose_in_either_order() {
    let app = cadre::app!().module::<Shipping>();
    let _ = app
        .module::<Audit>()
        .auth_managed::<DispatchIdentity>()
        .routes::<Routes>();

    let app = cadre::app!().module::<Audit>();
    let _ = app
        .module::<Shipping>()
        .auth_managed::<DispatchIdentity>()
        .routes_typed_with(|_| Ok(Routes::default()));
}

#[test]
fn shipping_accepts_a_provided_sink() -> Result<()> {
    let sink = AuditSink::boot(AuditConfig {
        retention_days: 1,
        environment: "test".into(),
    })?;
    let _ = cadre::app!()
        .provide(sink)
        .module::<Shipping>()
        .auth_managed::<DispatchIdentity>()
        .routes::<Routes>();
    Ok(())
}

fn inline_shipping() -> cadre::App {
    let app = cadre::app!()
        .database::<cadre::PrimaryDb>(PRIMARY_SCHEMA)
        .database::<AnalyticsDb>(ANALYTICS_SCHEMA)
        .service::<MailerService>()
        .service::<PaymentGateway>()
        .service::<FraudScorer>()
        .concurrency::<Payments>(2, |p| {
            p.job::<ProcessPaymentWebhook>(High)
                .job::<IssueRefund>(High)
                .job::<ChargeInvoice>(Normal)
        });
    let app = app.domain("Shipping", |app| {
        app.service::<CarrierClient>()
            .concurrency::<Carrier>(4, |group| {
                group
                    .job::<CreateShippingLabel>(High)
                    .job::<SyncShipment>(Low)
                    .max_concurrent(2)
            })
            .job::<CancelShipment>()
            .routine::<TrackingSweep>()
    });
    let app = app
        .concurrency::<Mailer>(2, |m| {
            m.job::<SendShipmentAlert>(High)
                .job::<SendInvoiceEmail>(Normal)
        })
        .job::<RollupDayMetrics>()
        .max_concurrent(1)
        .routine::<DailyRollupTrigger>();
    app.module::<Audit>()
        .auth_managed::<DispatchIdentity>()
        .error_type::<DispatchError>()
        .extend::<DispatchHttp>()
        .routes::<AppRoutes>()
}

#[tokio::test]
async fn named_and_inline_shipping_describe_the_same_app() -> Result<()> {
    for flags in [&["--json"][..], &["--tree", "--json"]] {
        let mut named = Vec::new();
        let mut inline = Vec::new();
        let args = [
            "dispatch",
            "--config",
            concat!(env!("CARGO_MANIFEST_DIR"), "/cadre.toml"),
            "--secrets",
            "missing.toml",
            "describe",
        ];
        crate::app()
            .run_with(args.into_iter().chain(flags.iter().copied()), &mut named)
            .await?;
        inline_shipping()
            .run_with(args.into_iter().chain(flags.iter().copied()), &mut inline)
            .await?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&named)?,
            serde_json::from_slice::<serde_json::Value>(&inline)?
        );
    }
    Ok(())
}
