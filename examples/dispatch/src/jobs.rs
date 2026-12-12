//! Dispatch's typed outbox jobs, shared limits, and routines.

use crate::DispatchIdentity;
use cadre::{
    Cadence, Cursor, DatabaseHandle, DatabaseInput, Delegated, DelegatedFor, Delivery, Enqueue,
    JobCx, JobError, Lease, ManagedAuth, MissedTickPolicy, Result, RoutineCx, Service, TenantOwned,
    Tick, define,
};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::num::NonZeroU32;
use toasty::Executor;

use crate::{
    AnalyticsDb, ApproveRefund, AuditEvent, AuditSink, CancelShipmentAction, CarrierClient,
    Invoice, InvoiceId, InvoiceStatus, MailerService, PaymentGateway, Shipment, ShipmentId,
    ShipmentStatus, Tenant, TenantId,
    metrics::{utc_midnight, write_daily_metric},
};

pub struct Payments;
impl define::Limit for Payments {
    const NAME: &'static str = "payments";
}

pub struct Carrier;
impl define::Limit for Carrier {
    const NAME: &'static str = "carrier";
}

pub struct Mailer;
impl define::Limit for Mailer {
    const NAME: &'static str = "mailer";
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChargeInvoice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<TenantId>,
    pub invoice_id: InvoiceId,
}

impl define::Job for ChargeInvoice {
    type Inputs = Service<PaymentGateway>;
    const NAME: &'static str = "dispatch.charge_invoice";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));
    const MAX_ATTEMPTS: u32 = 5;

    async fn run(self, cx: &JobCx, delivery: Delivery, payments: Self::Inputs) -> Result<()> {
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

impl define::Job for ProcessPaymentWebhook {
    type Inputs = Service<AuditSink>;
    const NAME: &'static str = "dispatch.process_payment_webhook";
    const VERSION: u32 = 2;
    const MAX_ATTEMPTS: u32 = 8;

    async fn run(self, cx: &JobCx, _: Delivery, audit: Self::Inputs) -> Result<()> {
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
            cx.now_utc(),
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

impl define::Job for IssueRefund {
    type Inputs = (
        Service<PaymentGateway>,
        Delegated<ManagedAuth<DispatchIdentity>>,
    );
    const NAME: &'static str = "dispatch.issue_refund";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));

    async fn run(
        self,
        cx: &JobCx,
        delivery: Delivery,
        (payments, auth): (
            Service<PaymentGateway>,
            DelegatedFor<ManagedAuth<DispatchIdentity>>,
        ),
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

impl define::Job for CreateShippingLabel {
    type Inputs = Service<CarrierClient>;
    const NAME: &'static str = "dispatch.create_shipping_label";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(12));

    async fn run(self, cx: &JobCx, delivery: Delivery, carrier: Self::Inputs) -> Result<()> {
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
pub struct SyncShipment {
    pub tenant_id: TenantId,
    pub shipment_id: ShipmentId,
}

pub struct TrackingSweep(Enqueue<SyncShipment>);

impl define::Routine for TrackingSweep {
    type Inputs = Enqueue<SyncShipment>;
    const NAME: &'static str = "dispatch.tracking_sweep";
    const LEASE: Lease = Lease::Exclusive;
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::Skip);

    fn cadence() -> Cadence {
        Cadence::every_minutes(5)
    }
    fn boot(jobs: Self::Inputs) -> Result<Self> {
        Ok(Self(jobs))
    }

    async fn tick(&self, _: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        tick.atomic(async |tx| {
            let fields = Shipment::fields();
            let shipments = Shipment::filter(fields.status().eq(ShipmentStatus::Labeled))
                .select((fields.tenant_id(), fields.id()))
                .exec(tx)
                .await?;
            for (tenant_id, shipment_id) in shipments {
                self.0
                    .in_tx(
                        tx,
                        SyncShipment {
                            tenant_id,
                            shipment_id,
                        },
                    )
                    .await?;
            }
            Ok(())
        })
        .await
    }
}

impl define::Job for SyncShipment {
    type Inputs = (Service<CarrierClient>, Service<AuditSink>);
    const NAME: &'static str = "dispatch.sync_shipment";

    async fn run(self, cx: &JobCx, _: Delivery, (carrier, audit): Self::Inputs) -> Result<()> {
        let shipment = load_shipment(&mut cx.db(), Some(self.tenant_id), self.shipment_id).await?;
        let status = shipment
            .tracking_number
            .as_deref()
            .and_then(|number| carrier.sync_tracking(number));
        audit.record(audit_event(
            cx.now_utc(),
            Some(shipment.tenant_id),
            "carrier_tracking_sync",
            json!({
                "shipment_id": shipment.id,
                "status": status.map(|value| format!("{value:?}")),
            }),
        ));
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelShipment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<TenantId>,
    pub shipment_id: ShipmentId,
}

impl define::Job for CancelShipment {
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

impl define::Job for SendInvoiceEmail {
    type Inputs = Service<MailerService>;
    const NAME: &'static str = "dispatch.send_invoice_email";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));

    async fn run(self, cx: &JobCx, delivery: Delivery, mailer: Self::Inputs) -> Result<()> {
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

impl define::Job for SendShipmentAlert {
    type Inputs = Service<MailerService>;
    const NAME: &'static str = "dispatch.send_shipment_alert";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(6));

    async fn run(self, cx: &JobCx, delivery: Delivery, mailer: Self::Inputs) -> Result<()> {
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
pub struct RollupDayMetrics {
    #[serde(with = "timestamp")]
    pub end: Timestamp,
}

mod timestamp {
    use jiff::Timestamp;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &Timestamp, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

pub struct DailyRollupTrigger(Enqueue<RollupDayMetrics>);

impl define::Routine for DailyRollupTrigger {
    type Inputs = Enqueue<RollupDayMetrics>;
    const NAME: &'static str = "dispatch.daily_rollup_trigger";
    const LEASE: Lease = Lease::Exclusive;
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::CatchUp {
        max: NonZeroU32::new(3).unwrap(),
    });

    fn cadence() -> Cadence {
        Cadence::cron("0 2 * * *", "America/New_York")
    }
    fn boot(jobs: Self::Inputs) -> Result<Self> {
        Ok(Self(jobs))
    }

    async fn tick(&self, _: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        let end = utc_midnight(tick.scheduled_for())?;
        tick.atomic(async |tx| {
            self.0.in_tx(tx, RollupDayMetrics { end }).await?;
            Ok(())
        })
        .await
    }
}

impl define::Job for RollupDayMetrics {
    type Inputs = (Service<AuditSink>, DatabaseInput<AnalyticsDb>);
    const NAME: &'static str = "dispatch.rollup_day_metrics";

    async fn run(
        self,
        cx: &JobCx,
        _: Delivery,
        (audit, mut analytics): (Service<AuditSink>, DatabaseHandle<AnalyticsDb>),
    ) -> Result<()> {
        let mut db = cx.db();
        let shipment_count = Shipment::all().count().exec(&mut db).await?;
        let invoice_count = Invoice::all().count().exec(&mut db).await?;
        let end = self.end;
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
            cx.now_utc(),
            None,
            "daily_metrics_rollup",
            json!({ "shipment_count": shipment_count, "invoice_count": invoice_count }),
        ));
        Ok(())
    }
}

pub struct PruneAuditTrail(AuditSink);

impl define::Routine for PruneAuditTrail {
    type Inputs = Service<AuditSink>;
    const NAME: &'static str = "dispatch.prune_audit_trail";
    const LEASE: Lease = Lease::Exclusive;
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::RunLatest);

    fn cadence() -> Cadence {
        Cadence::cron("0 3 * * *", "Europe/Paris")
    }
    fn boot(audit: Self::Inputs) -> Result<Self> {
        Ok(Self(audit.into_inner()))
    }

    async fn tick(&self, cx: &RoutineCx, _: &mut Tick<'_>) -> Result<()> {
        self.0.record(audit_event(
            cx.now_utc(),
            None,
            "audit_retention_sweep",
            json!({ "retention_days": self.0.retention_days() }),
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
    occurred_at: Timestamp,
    tenant_id: Option<TenantId>,
    action: &str,
    detail: serde_json::Value,
) -> AuditEvent {
    AuditEvent {
        tenant_id,
        action: action.to_owned(),
        detail,
        occurred_at,
        is_error: false,
    }
}
