//! Dispatch's typed outbox jobs, worker queues, and recurring schedules.

use crate::DispatchIdentity;
pub use cadre::DefaultQueue;
use cadre::{
    DatabaseHandle, DatabaseInput, Delegated, DelegatedFor, ManagedAuth, Shared, TenantOwned,
};
use cadre::{
    Delivery, Job, JobCx, JobError, JobSchedules, PrimaryDb, Queue, Result, data::CronTick,
};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::json;
use toasty::Executor;

use crate::{
    AnalyticsDb, ApproveRefund, AuditEvent, AuditSink, CancelShipmentAction, CarrierClient,
    Invoice, InvoiceId, InvoiceStatus, MailerService, PaymentGateway, Shipment, ShipmentId,
    ShipmentStatus, Tenant, TenantId,
    metrics::{utc_midnight, write_daily_metric},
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChargeInvoice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<TenantId>,
    pub invoice_id: InvoiceId,
}

impl Job for ChargeInvoice {
    type Inputs = Shared<PaymentGateway>;
    const NAME: &'static str = "dispatch.charge_invoice";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));
    const MAX_ATTEMPTS: u32 = 5;

    async fn run(self, cx: &JobCx, delivery: Delivery, payments: PaymentGateway) -> Result<()> {
        let invoice = load_invoice(&mut cx.db(), self.tenant_id, self.invoice_id).await?;
        let key = delivery.idempotency_key();
        delivery.ensure_before_deadline(cx)?;
        payments.charge_idempotent(&key, invoice.id, invoice.total_cents)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessPaymentWebhook {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<TenantId>,
    pub invoice_id: InvoiceId,
}

impl Job for ProcessPaymentWebhook {
    type Inputs = Shared<AuditSink>;
    const NAME: &'static str = "dispatch.process_payment_webhook";
    const VERSION: u32 = 2;
    const MAX_ATTEMPTS: u32 = 8;

    async fn run(self, cx: &JobCx, _: Delivery, audit: AuditSink) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let mut invoice = load_invoice(&mut tx, self.tenant_id, self.invoice_id).await?;
        if invoice.status == InvoiceStatus::Refunded {
            tx.commit().await?;
            return Ok(());
        }
        if invoice.status == InvoiceStatus::Open {
            invoice
                .update()
                .status(InvoiceStatus::Paid)
                .exec(&mut tx)
                .await?;
        }
        tx.commit().await?;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<TenantId>,
    pub invoice_id: InvoiceId,
}

impl Job for IssueRefund {
    type Inputs = (
        Shared<PaymentGateway>,
        Delegated<ManagedAuth<DispatchIdentity>>,
    );
    const NAME: &'static str = "dispatch.issue_refund";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));

    async fn run(
        self,
        cx: &JobCx,
        delivery: Delivery,
        (payments, auth): (PaymentGateway, DelegatedFor<ManagedAuth<DispatchIdentity>>),
    ) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let invoice = load_invoice(&mut tx, self.tenant_id, self.invoice_id).await?;
        if invoice.status == InvoiceStatus::Refunded {
            auth.authorize_action_in(&mut tx, crate::auth::RefundAccess, &invoice)
                .await?;
            tx.commit().await?;
            return Ok(());
        }
        auth.authorize_action_in(&mut tx, ApproveRefund, &invoice)
            .await?;
        let next_version = invoice
            .version
            .checked_add(1)
            .ok_or_else(|| JobError::dead_letter("invoice_version_overflow"))?;
        tx.commit().await?;

        // Two queued requests for this same full refund must share one provider effect.
        let key = format!("invoice-refund/{}/{}", invoice.tenant_id, invoice.id);
        delivery.ensure_before_deadline(cx)?;
        payments.refund_idempotent(&key, invoice.id, invoice.total_cents)?;

        let mut tx = db.begin().await?;
        let fields = Invoice::fields();
        let update = Invoice::filter(fields.tenant_id().eq(invoice.tenant_id))
            .filter(fields.id().eq(invoice.id))
            .filter(fields.version().eq(invoice.version))
            .filter(fields.status().eq(InvoiceStatus::Paid))
            .update()
            .status(InvoiceStatus::Refunded)
            .version(next_version);
        if !cadre::update_one(&mut tx, update).await? {
            return Err(JobError::retryable("invoice_changed").into());
        }
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateShippingLabel {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<TenantId>,
    pub shipment_id: ShipmentId,
}

impl Job for CreateShippingLabel {
    type Inputs = Shared<CarrierClient>;
    const NAME: &'static str = "dispatch.create_shipping_label";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(12));

    async fn run(self, cx: &JobCx, delivery: Delivery, carrier: CarrierClient) -> Result<()> {
        let mut shipment = load_shipment(&mut cx.db(), self.tenant_id, self.shipment_id).await?;
        if shipment.status != ShipmentStatus::Pending {
            return Ok(());
        }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<TenantId>,
    /// An individual shipment for an on-demand sync, or all labeled shipments for cron.
    pub shipment_id: Option<ShipmentId>,
}

impl Job for SyncCarrierTracking {
    type Inputs = (Shared<CarrierClient>, Shared<AuditSink>);
    const NAME: &'static str = "dispatch.sync_carrier_tracking";

    fn schedules(s: &mut JobSchedules<Self>) {
        s.every_minutes(SyncCarrierTracking::NAME, 5, |_| SyncCarrierTracking {
            tenant_id: None,
            shipment_id: None,
        })
        .skip_missed();
    }

    async fn run(
        self,
        cx: &JobCx,
        _: Delivery,
        (carrier, audit): (CarrierClient, AuditSink),
    ) -> Result<()> {
        let shipments = match self.shipment_id {
            Some(id) => vec![load_shipment(&mut cx.db(), self.tenant_id, id).await?],
            None => {
                let mut shipments =
                    Shipment::filter(Shipment::fields().status().eq(ShipmentStatus::Labeled));
                if let Some(tenant) = self.tenant_id {
                    shipments = shipments.filter(Shipment::fields().tenant_id().eq(tenant));
                }
                shipments.exec(&mut cx.db()).await?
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<TenantId>,
    pub shipment_id: ShipmentId,
}

impl Job for CancelShipment {
    type Inputs = Delegated<ManagedAuth<DispatchIdentity>>;
    const NAME: &'static str = "dispatch.cancel_shipment";
    const MAX_ATTEMPTS: u32 = 3;

    async fn run(
        self,
        cx: &JobCx,
        _: Delivery,
        auth: DelegatedFor<ManagedAuth<DispatchIdentity>>,
    ) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let shipment = load_shipment(&mut tx, self.tenant_id, self.shipment_id).await?;
        auth.authorize_action_in(&mut tx, CancelShipmentAction, &shipment)
            .await?;
        let next_version = shipment
            .version
            .checked_add(1)
            .ok_or_else(|| JobError::dead_letter("shipment_version_overflow"))?;
        let fields = Shipment::fields();
        let update = Shipment::filter(fields.tenant_id().eq(shipment.tenant_id))
            .filter(fields.id().eq(shipment.id))
            .filter(fields.version().eq(shipment.version))
            .filter(fields.status().eq(shipment.status))
            .update()
            .status(ShipmentStatus::Cancelled)
            .version(next_version);
        if !cadre::update_one(&mut tx, update).await? {
            return Err(JobError::retryable("shipment_changed").into());
        }
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendInvoiceEmail {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<TenantId>,
    pub invoice_id: InvoiceId,
    pub to: String,
}

impl Job for SendInvoiceEmail {
    type Inputs = Shared<MailerService>;
    const NAME: &'static str = "dispatch.send_invoice_email";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));

    async fn run(self, cx: &JobCx, delivery: Delivery, mailer: MailerService) -> Result<()> {
        let invoice = load_invoice(&mut cx.db(), self.tenant_id, self.invoice_id).await?;
        mailer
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<TenantId>,
    pub shipment_id: ShipmentId,
    pub to: String,
}

impl Job for SendShipmentAlert {
    type Inputs = Shared<MailerService>;
    const NAME: &'static str = "dispatch.send_shipment_alert";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(6));

    async fn run(self, cx: &JobCx, delivery: Delivery, mailer: MailerService) -> Result<()> {
        let shipment = load_shipment(&mut cx.db(), self.tenant_id, self.shipment_id).await?;
        mailer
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
    type Inputs = (Shared<AuditSink>, DatabaseInput<AnalyticsDb>);
    const NAME: &'static str = "dispatch.rollup_daily_metrics";

    fn schedules(s: &mut JobSchedules<Self>) {
        JobSchedules::cron(
            s,
            RollupDailyMetrics::NAME,
            "0 2 * * *",
            "America/New_York",
            |_| RollupDailyMetrics,
        )
        .catch_up(3);
    }

    async fn run(
        self,
        cx: &JobCx,
        delivery: Delivery,
        (audit, mut analytics): (AuditSink, DatabaseHandle<AnalyticsDb>),
    ) -> Result<()> {
        let mut db = cx.db();
        let shipment_count = Shipment::all().count().exec(&mut db).await?;
        let invoice_count = Invoice::all().count().exec(&mut db).await?;
        // A catch-up delivery rolls up the day preceding its original scheduled tick.
        let tick = CronTick::fields();
        let scheduled_for = CronTick::filter(tick.schedule_id().eq(Self::NAME))
            .filter(tick.outbox_id().eq(delivery.id()))
            .select(tick.scheduled_for_utc())
            .first()
            .exec(&mut db)
            .await?;
        let end = utc_midnight(scheduled_for.unwrap_or_else(|| cx.now_utc()))?;
        let start = end.checked_sub(SignedDuration::from_hours(24))?;
        let tenants = Tenant::all()
            .select(Tenant::fields().id())
            .exec(&mut db)
            .await?;
        let mut tx = analytics.begin().await?;
        for tenant_id in tenants {
            write_daily_metric(&mut db, &mut tx, tenant_id, start, end).await?;
        }
        tx.commit().await?;
        audit.record(audit_event(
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
    type Inputs = Shared<AuditSink>;
    const NAME: &'static str = "dispatch.prune_audit_trail";
    const MAX_PAYLOAD_BYTES: usize = 4096;

    fn schedules(s: &mut JobSchedules<Self>) {
        JobSchedules::cron(
            s,
            PruneAuditTrail::NAME,
            "0 3 * * *",
            "Europe/Paris",
            |_| PruneAuditTrail,
        )
        .run_latest();
    }

    async fn run(self, cx: &JobCx, _: Delivery, audit: AuditSink) -> Result<()> {
        audit.record(audit_event(
            cx,
            None,
            "audit_retention_sweep",
            json!({ "retention_days": audit.config().retention_days }),
        ));
        Ok(())
    }
}

async fn load_invoice(
    exec: &mut dyn Executor,
    tenant: Option<TenantId>,
    id: InvoiceId,
) -> Result<Invoice> {
    // Older outbox rows and signed provider events carry only the global resource ID.
    let fields = Invoice::fields();
    let tenant = match tenant {
        Some(tenant) => tenant,
        None => Invoice::filter(fields.id().eq(id))
            .select(fields.tenant_id())
            .first()
            .exec(exec)
            .await?
            .ok_or_else(|| JobError::dead_letter("invoice_not_found"))?,
    };
    Invoice::in_tenant(tenant, id)
        .first()
        .exec(exec)
        .await?
        .ok_or_else(|| JobError::dead_letter("invoice_not_found").into())
}

async fn load_shipment(
    exec: &mut dyn Executor,
    tenant: Option<TenantId>,
    id: ShipmentId,
) -> Result<Shipment> {
    // Older outbox rows and signed provider events carry only the global resource ID.
    let fields = Shipment::fields();
    let tenant = match tenant {
        Some(tenant) => tenant,
        None => Shipment::filter(fields.id().eq(id))
            .select(fields.tenant_id())
            .first()
            .exec(exec)
            .await?
            .ok_or_else(|| JobError::dead_letter("shipment_not_found"))?,
    };
    Shipment::in_tenant(tenant, id)
        .first()
        .exec(exec)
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
