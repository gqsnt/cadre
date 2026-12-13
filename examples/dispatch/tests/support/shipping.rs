use super::{CarrierClient, carrier::TrackingStatus};
use crate::{
    AnalyticsDb, AuditSink, CancelShipment, ChargeInvoice, CreateShippingLabel, DailyMetric,
    Invoice, InvoiceStatus, IssueRefund, MailerService, PaymentGateway, PaymentOperation,
    ProcessPaymentWebhook, PruneAuditTrail, SendInvoiceEmail, SendShipmentAlert, Shipment,
    ShipmentId, ShipmentStatus, SyncShipment, app, test_postgres as support,
};
use cadre::{
    ActorId, ConfigDocument, JobEnqueueOptions, Result, Runtime, TestClock,
    data::OutboxEntry,
    define::{Job as _, Routine as _, Service as _},
    jobs::ProcessOutcome,
};
use jiff::{SignedDuration, Timestamp};

mod worker_fixtures {
    use crate as dispatch;
    include!("worker_fixtures.rs");
}
use worker_fixtures::*;

#[tokio::test]
async fn payment_and_carrier_retries_reuse_provider_results() -> Result<()> {
    let runtime = app()
        .runtime()
        .config_document(ConfigDocument::from_toml_str_with_env(
            include_str!("../../cadre.toml"),
            None,
            |_| None,
        )?)
        .service::<PaymentGateway>()
        .service::<CarrierClient>()
        .open()
        .await?;
    let payments = runtime.service::<PaymentGateway>()?;
    let carrier = runtime.service::<CarrierClient>()?;
    assert!(runtime.primary_db().is_err());
    assert!(runtime.jobs().is_err());
    assert!(runtime.service::<AuditSink>().is_err());
    let payment = payments.charge_idempotent("charge", crate::InvoiceId::new(1).unwrap(), 500)?;
    assert_eq!(
        payment,
        payments
            .clone()
            .charge_idempotent("charge", payment.invoice_id, 500)?
    );
    assert!(
        payments
            .charge_idempotent("charge", payment.invoice_id, 600)
            .is_err()
    );
    assert_eq!(payments.receipts().len(), 1);
    let verifier = payments.webhook_verifier();
    let signature = verifier.sign(0, b"event");
    assert!(
        verifier
            .verify("0", &signature, b"event", Timestamp::UNIX_EPOCH)
            .is_ok()
    );

    let label = carrier.create_label_idempotent("label", ShipmentId::new(1).unwrap())?;
    assert_eq!(
        label,
        carrier.create_label_idempotent("label", ShipmentId::new(1).unwrap())?
    );
    carrier.set_tracking_status(&label.tracking_number, TrackingStatus::InTransit)?;
    assert_eq!(
        carrier.sync_tracking(&label.tracking_number),
        Some(TrackingStatus::InTransit)
    );
    assert!(
        carrier
            .create_label_idempotent("label", ShipmentId::new(2).unwrap())
            .is_err()
    );
    assert_eq!(carrier.labels().as_slice(), std::slice::from_ref(&label));
    carrier.set_tracking_status(&label.tracking_number, TrackingStatus::Delivered)?;
    assert_eq!(
        carrier.sync_tracking(&label.tracking_number),
        Some(TrackingStatus::Delivered)
    );
    Ok(())
}

async fn execute<J: cadre::define::Job>(
    app: &Runtime,
    job: J,
    options: JobEnqueueOptions,
) -> Result<()> {
    let id = enqueue(app, job, options).await?;
    let outcome = process(app).await?;
    if outcome != (ProcessOutcome::Acked { id }) {
        let row = outbox(app, id).await?;
        panic!("{} returned {outcome:?}: {:?}", J::NAME, row.last_error);
    }
    Ok(())
}

#[tokio::test]
async fn workers_apply_provider_and_delegated_changes() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let config = config()?;
    let payments = PaymentGateway::boot(cadre::Config(config.require()?))?;
    let carrier = CarrierClient::boot(cadre::Config(config.require()?))?;
    let mailer = MailerService::boot(cadre::Config(config.require()?))?;
    let audit = AuditSink::boot(cadre::Config(config.require()?))?;
    let app = fixture(&pg.url, TestClock::new(now()))?
        .replace(payments.clone())
        .replace(carrier.clone())
        .replace(mailer.clone())
        .replace(audit.clone())
        .open()
        .await?;
    let (tenant, owner, shipment, invoice) = records(&app).await?;
    let mut main = app.db();
    let invoice_id = invoice.id;
    let shipment_id = shipment.id;
    let default = JobEnqueueOptions::default();
    let delegated = default
        .clone()
        .delegated(ActorId::new(owner.id.to_string()));

    let mismatched = enqueue(
        &app,
        ProcessPaymentWebhook {
            tenant_id: Some(crate::TenantId::new(i64::MAX)?),
            invoice_id,
        },
        default.clone(),
    )
    .await?;
    assert_eq!(
        process(&app).await?,
        ProcessOutcome::DeadLettered { id: mismatched }
    );
    assert_eq!(
        Invoice::get_by_id(&mut main, invoice_id).await?.status,
        InvoiceStatus::Open
    );

    execute(
        &app,
        ChargeInvoice {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        default.clone(),
    )
    .await?;
    execute(
        &app,
        ProcessPaymentWebhook {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        default.clone(),
    )
    .await?;
    let paid = Invoice::get_by_id(&mut main, invoice_id).await?;
    assert_eq!(paid.status, InvoiceStatus::Paid);
    let receipts_before = payments.receipts().len();
    let unauthorized = enqueue(
        &app,
        IssueRefund {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        default.clone(),
    )
    .await
    .unwrap_err();
    assert!(
        unauthorized
            .to_string()
            .contains("delegated_authority_required"),
        "{unauthorized}"
    );
    assert!(
        OutboxEntry::filter(OutboxEntry::fields().job_name().eq(IssueRefund::NAME))
            .exec(&mut main)
            .await?
            .is_empty()
    );
    let unchanged = Invoice::get_by_id(&mut main, invoice_id).await?;
    assert_eq!(unchanged.status, paid.status);
    assert_eq!(unchanged.version, paid.version);
    assert_eq!(payments.receipts().len(), receipts_before);
    execute(
        &app,
        IssueRefund {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        delegated.clone(),
    )
    .await?;
    execute(
        &app,
        IssueRefund {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        delegated.clone(),
    )
    .await?;
    let refunded = Invoice::get_by_id(&mut main, invoice_id).await?;
    assert_eq!(refunded.status, InvoiceStatus::Refunded);
    assert_eq!(refunded.version, invoice.version + 2);
    let receipts = payments.receipts();
    assert_eq!(receipts.len(), 2);
    for operation in [PaymentOperation::Charge, PaymentOperation::Refund] {
        assert!(receipts.iter().any(|receipt| receipt.operation == operation
            && receipt.invoice_id == invoice_id
            && receipt.amount_cents == 1250));
    }

    execute(
        &app,
        CreateShippingLabel {
            tenant_id: Some(shipment.tenant_id),
            shipment_id,
        },
        default.clone(),
    )
    .await?;
    let labeled = Shipment::get_by_id(&mut main, shipment_id).await?;
    assert_eq!(labeled.status, ShipmentStatus::Labeled);
    let tracking = labeled.tracking_number.unwrap();
    assert_eq!(carrier.labels()[0].tracking_number, tracking);
    carrier.set_tracking_status(&tracking, TrackingStatus::InTransit)?;
    let runner = app.routine_runner().unwrap();
    assert_eq!(runner.tick_once().await?, 1);
    let sync = OutboxEntry::filter(OutboxEntry::fields().job_name().eq(SyncShipment::NAME))
        .first()
        .exec(&mut main)
        .await?
        .unwrap();
    assert_eq!(process(&app).await?, ProcessOutcome::Acked { id: sync.id });
    execute(
        &app,
        CancelShipment {
            tenant_id: Some(shipment.tenant_id),
            shipment_id,
        },
        delegated,
    )
    .await?;
    let cancelled = Shipment::get_by_id(&mut main, shipment_id).await?;
    assert_eq!(cancelled.status, ShipmentStatus::Cancelled);
    assert_eq!(cancelled.version, shipment.version + 2);

    let to = owner.email;
    execute(
        &app,
        SendInvoiceEmail {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
            to: to.clone(),
        },
        default.clone(),
    )
    .await?;
    execute(
        &app,
        SendShipmentAlert {
            tenant_id: Some(shipment.tenant_id),
            shipment_id,
            to: to.clone(),
        },
        default.clone(),
    )
    .await?;
    assert_eq!(mailer.sent_messages().len(), 2);
    assert!(
        mailer
            .sent_messages()
            .iter()
            .all(|message| message.to == to)
    );

    execute(&app, rollup(), default.clone()).await?;
    runner
        .seed_cursor(
            PruneAuditTrail::NAME,
            now() - SignedDuration::from_hours(24),
        )
        .await?;
    assert_eq!(runner.tick_once().await?, 1);
    let events = audit.events();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0].tenant_id, Some(tenant.id));
    assert_eq!(events[1].detail["status"], "InTransit");
    assert_eq!(events[2].detail["shipment_count"], 1);
    assert_eq!(events[2].detail["invoice_count"], 1);
    assert_eq!(events[3].detail["retention_days"], 30);

    let mut analytics = app.db_for::<AnalyticsDb>()?;
    let metric = DailyMetric::all()
        .first()
        .exec(&mut analytics)
        .await?
        .unwrap();
    assert_eq!(metric.tenant_id, tenant.id);
    assert_eq!(metric.day, "2026-03-04");
    assert_eq!(metric.shipment_count, 1);
    assert_eq!(metric.revenue_cents, 0);
    let mut refunded = refunded;
    refunded
        .update()
        .status(InvoiceStatus::Paid)
        .exec(&mut main)
        .await?;
    execute(&app, rollup(), JobEnqueueOptions::default()).await?;
    let metrics = DailyMetric::all().exec(&mut analytics).await?;
    assert_eq!(metrics.len(), 1);
    assert_eq!(metrics[0].id, metric.id);
    assert_eq!(metrics[0].revenue_cents, 1250);
    Ok(())
}
