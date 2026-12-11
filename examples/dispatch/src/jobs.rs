//! Dispatch's typed outbox jobs, worker queues, and recurring schedules.

use std::num::NonZeroU32;

pub use cadre::DefaultQueue;
use cadre::{
    Config, CronSchedule, CronScheduleBuilder, Delivery, Error, Job, JobCx, JobError,
    JobRegistryBuilder, MissedTickPolicy, PrimaryDb, Queue, Result, ScheduleExpr, WorkerConfig,
    jobs::BackoffPolicy,
};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    ApproveRefund, AuditEvent, AuditSink, CancelShipmentAction, CarrierClient, Invoice, InvoiceId,
    InvoiceStatus, MailerService, PaymentGateway, Shipment, ShipmentId, ShipmentStatus, TenantId,
};

pub struct CriticalQueue;

impl Queue for CriticalQueue {
    type Db = PrimaryDb;
    const NAME: &'static str = "critical";
}

pub struct NotificationsQueue;

impl Queue for NotificationsQueue {
    type Db = PrimaryDb;
    const NAME: &'static str = "notifications";
}

pub struct AnalyticsQueue;

impl Queue for AnalyticsQueue {
    type Db = PrimaryDb;
    const NAME: &'static str = "analytics";
}

pub fn critical_worker_config(config: &Config) -> Result<WorkerConfig> {
    let queue = config
        .jobs
        .queues
        .get(CriticalQueue::NAME)
        .ok_or_else(|| Error::msg("missing jobs.queues.critical configuration"))?;
    let mut worker = queue.to_worker_config(CriticalQueue::NAME)?;
    worker.backoff = BackoffPolicy {
        base: SignedDuration::from_secs(2),
        max: SignedDuration::from_mins(2),
    };
    Ok(worker)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChargeInvoice {
    pub invoice_id: InvoiceId,
}

impl Job for ChargeInvoice {
    type Queue = CriticalQueue;
    const NAME: &'static str = "dispatch.charge_invoice";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));
    const MAX_ATTEMPTS: u32 = 5;

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        let invoice = load_invoice(cx, self.invoice_id).await?;
        let payments = cx.service::<PaymentGateway>()?;
        let key = delivery.idempotency_key();
        delivery.ensure_before_deadline(cx)?;
        payments.charge_idempotent(&key, invoice.id, invoice.total_cents)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessPaymentWebhook {
    pub invoice_id: InvoiceId,
}

impl Job for ProcessPaymentWebhook {
    type Queue = CriticalQueue;
    const NAME: &'static str = "dispatch.process_payment_webhook";
    const VERSION: u32 = 2;
    const MAX_ATTEMPTS: u32 = 8;

    async fn run(self, cx: &JobCx, _: Delivery) -> Result<()> {
        let audit = cx.service::<AuditSink>()?;
        let mut invoice = load_invoice(cx, self.invoice_id).await?;
        if invoice.status == InvoiceStatus::Refunded {
            return Ok(());
        }
        if invoice.status == InvoiceStatus::Open {
            invoice
                .update()
                .status(InvoiceStatus::Paid)
                .exec(&mut cx.db())
                .await?;
        }
        audit.record(audit_event(
            cx,
            Some(invoice.tenant_id),
            "payment_webhook",
            json!({ "invoice_id": invoice.id }),
        ));
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueRefund {
    pub invoice_id: InvoiceId,
}

impl Job for IssueRefund {
    type Queue = CriticalQueue;
    const NAME: &'static str = "dispatch.issue_refund";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        let invoice = load_invoice(cx, self.invoice_id).await?;
        let proof = cx.authorize_action(ApproveRefund, &invoice).await?;
        let payments = cx.service::<PaymentGateway>()?;
        let mut db = cx.db();
        let mut tx = cx.begin_write(&mut db).await?;
        // Check the authorized snapshot and current membership under the write lock.
        cadre::sql(
            &proof,
            "UPDATE invoices SET status = 'refunded', version = version + 1
             WHERE tenant_id = {tenant} AND id = {1} AND version = {2} AND status = 'paid'
               AND EXISTS (
                   SELECT 1 FROM memberships JOIN accounts ON accounts.id = memberships.account_id
                   WHERE memberships.tenant_id = {tenant} AND memberships.account_id = {3}
                     AND memberships.role = 'owner' AND accounts.disabled_at IS NULL
               )",
        )
        .bind(invoice.id.as_i64()?)
        .bind(invoice.version)
        .bind(proof.user().id.as_i64()?)
        .exec_one_or(&mut tx, || {
            JobError::retryable("invoice_or_authority_changed")
        })
        .await?;
        let key = delivery.idempotency_key();
        delivery.ensure_before_deadline(cx)?;
        payments.refund_idempotent(&key, invoice.id, invoice.total_cents)?;
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateShippingLabel {
    pub shipment_id: ShipmentId,
}

impl Job for CreateShippingLabel {
    type Queue = DefaultQueue;
    const NAME: &'static str = "dispatch.create_shipping_label";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(12));

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        let mut shipment = load_shipment(cx, self.shipment_id).await?;
        if shipment.status != ShipmentStatus::Pending {
            return Ok(());
        }
        let carrier = cx.service::<CarrierClient>()?;
        let key = delivery.idempotency_key();
        delivery.ensure_before_deadline(cx)?;
        let label = carrier.create_label_idempotent(&key, shipment.id)?;
        shipment
            .update()
            .tracking_number(Some(label.tracking_number))
            .status(ShipmentStatus::Labeled)
            .exec(&mut cx.db())
            .await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncCarrierTracking {
    /// An individual shipment for an on-demand sync, or all labeled shipments for cron.
    pub shipment_id: Option<ShipmentId>,
}

impl Job for SyncCarrierTracking {
    type Queue = DefaultQueue;
    const NAME: &'static str = "dispatch.sync_carrier_tracking";

    async fn run(self, cx: &JobCx, _: Delivery) -> Result<()> {
        let carrier = cx.service::<CarrierClient>()?;
        let audit = cx.service::<AuditSink>()?;
        let shipments = match self.shipment_id {
            Some(id) => vec![load_shipment(cx, id).await?],
            None => {
                Shipment::filter(Shipment::fields().status().eq(ShipmentStatus::Labeled))
                    .exec(&mut cx.db())
                    .await?
            }
        };
        for shipment in shipments {
            let status = shipment
                .tracking_number
                .as_deref()
                .and_then(|number| carrier.sync_tracking(number));
            audit.record(audit_event(
                cx,
                Some(shipment.tenant_id),
                "carrier_tracking_sync",
                json!({
                    "shipment_id": shipment.id,
                    "status": status.map(|value| format!("{value:?}")),
                }),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelShipment {
    pub shipment_id: ShipmentId,
}

impl Job for CancelShipment {
    type Queue = DefaultQueue;
    const NAME: &'static str = "dispatch.cancel_shipment";
    const MAX_ATTEMPTS: u32 = 3;

    async fn run(self, cx: &JobCx, _: Delivery) -> Result<()> {
        let shipment = load_shipment(cx, self.shipment_id).await?;
        let proof = cx.authorize_action(CancelShipmentAction, &shipment).await?;
        let mut db = cx.db();
        let mut tx = cx.begin_write(&mut db).await?;
        cadre::sql(
            &proof,
            "UPDATE shipments SET status = 'cancelled', version = version + 1
             WHERE tenant_id = {tenant} AND id = {1} AND version = {2} AND status <> 'cancelled'
               AND EXISTS (
                   SELECT 1 FROM memberships JOIN accounts ON accounts.id = memberships.account_id
                   WHERE memberships.tenant_id = {tenant} AND memberships.account_id = {3}
                     AND memberships.role IN ('owner', 'ops') AND accounts.disabled_at IS NULL
               )",
        )
        .bind(shipment.id.as_i64()?)
        .bind(shipment.version)
        .bind(proof.user().id.as_i64()?)
        .exec_one_or(&mut tx, || {
            JobError::retryable("shipment_or_authority_changed")
        })
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendInvoiceEmail {
    pub invoice_id: InvoiceId,
    pub to: String,
}

impl Job for SendInvoiceEmail {
    type Queue = NotificationsQueue;
    const NAME: &'static str = "dispatch.send_invoice_email";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        let invoice = load_invoice(cx, self.invoice_id).await?;
        cx.service::<MailerService>()?
            .send_idempotent(
                cx,
                &delivery,
                self.to,
                format!("Invoice {}", invoice.reference),
                format!("Invoice total is {} cents.", invoice.total_cents),
            )
            .await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendShipmentAlert {
    pub shipment_id: ShipmentId,
    pub to: String,
}

impl Job for SendShipmentAlert {
    type Queue = NotificationsQueue;
    const NAME: &'static str = "dispatch.send_shipment_alert";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(6));

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        let shipment = load_shipment(cx, self.shipment_id).await?;
        cx.service::<MailerService>()?
            .send_idempotent(
                cx,
                &delivery,
                self.to,
                format!("Shipment {}", shipment.reference),
                format!("Shipment status is {:?}.", shipment.status),
            )
            .await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollupDailyMetrics;

impl Job for RollupDailyMetrics {
    type Queue = AnalyticsQueue;
    const NAME: &'static str = "dispatch.rollup_daily_metrics";

    async fn run(self, cx: &JobCx, _: Delivery) -> Result<()> {
        let mut db = cx.db();
        let shipment_count = Shipment::all().count().exec(&mut db).await?;
        let invoice_count = Invoice::all().count().exec(&mut db).await?;
        cx.service::<AuditSink>()?.record(audit_event(
            cx,
            None,
            "daily_metrics_rollup",
            json!({ "shipment_count": shipment_count, "invoice_count": invoice_count }),
        ));
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PruneAuditTrail;

impl Job for PruneAuditTrail {
    type Queue = AnalyticsQueue;
    const NAME: &'static str = "dispatch.prune_audit_trail";
    const MAX_PAYLOAD_BYTES: usize = 4096;

    async fn run(self, cx: &JobCx, _: Delivery) -> Result<()> {
        let audit = cx.service::<AuditSink>()?;
        audit.record(audit_event(
            cx,
            None,
            "audit_retention_sweep",
            json!({ "retention_days": audit.config().retention_days }),
        ));
        Ok(())
    }
}

pub fn register_jobs(jobs: JobRegistryBuilder) -> JobRegistryBuilder {
    jobs.register::<ChargeInvoice>()
        .register::<ProcessPaymentWebhook>()
        .register::<IssueRefund>()
        .register::<CreateShippingLabel>()
        .register::<SyncCarrierTracking>()
        .register::<CancelShipment>()
        .register::<SendInvoiceEmail>()
        .register::<SendShipmentAlert>()
        .register::<RollupDailyMetrics>()
        .register::<PruneAuditTrail>()
}

pub fn register_cron(cron: CronScheduleBuilder) -> CronScheduleBuilder {
    let purge_interval = ScheduleExpr::every(SignedDuration::from_mins(15)).unwrap();
    cron.flash_purge(purge_interval.clone())
        .idempotency_purge(purge_interval)
        .schedule(
            CronSchedule::new(
                SyncCarrierTracking::NAME,
                ScheduleExpr::every(SignedDuration::from_mins(5)).unwrap(),
                |_| SyncCarrierTracking { shipment_id: None },
            )
            .missed_policy(MissedTickPolicy::Skip),
        )
        .schedule(
            CronSchedule::new(
                RollupDailyMetrics::NAME,
                ScheduleExpr::cron("0 2 * * *", "America/New_York").unwrap(),
                |_| RollupDailyMetrics,
            )
            .missed_policy(MissedTickPolicy::CatchUp {
                max: NonZeroU32::new(3).unwrap(),
            }),
        )
        .schedule(
            CronSchedule::new(
                PruneAuditTrail::NAME,
                ScheduleExpr::cron("0 3 * * *", "Europe/Paris").unwrap(),
                |_| PruneAuditTrail,
            )
            .missed_policy(MissedTickPolicy::RunLatest),
        )
}

async fn load_invoice(cx: &JobCx, id: InvoiceId) -> Result<Invoice> {
    id.as_i64()?;
    Invoice::filter(Invoice::fields().id().eq(id))
        .first()
        .exec(&mut cx.db())
        .await?
        .ok_or_else(|| JobError::dead_letter("invoice_not_found").into())
}

async fn load_shipment(cx: &JobCx, id: ShipmentId) -> Result<Shipment> {
    id.as_i64()?;
    Shipment::filter(Shipment::fields().id().eq(id))
        .first()
        .exec(&mut cx.db())
        .await?
        .ok_or_else(|| JobError::dead_letter("shipment_not_found").into())
}

fn audit_event(
    cx: &JobCx,
    tenant_id: Option<TenantId>,
    action: &str,
    detail: serde_json::Value,
) -> AuditEvent {
    AuditEvent {
        tenant_id,
        action: action.to_owned(),
        detail,
        occurred_at: cx.now_utc(),
        is_error: false,
    }
}
