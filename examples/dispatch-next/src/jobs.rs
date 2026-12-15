//! Durable local provider. Acceptance and callback are separate commits.
//! Re-delivery always looks up the original provider key before submitting.
use crate::{domain::*, *};
use cadre::{JobError, MissedTickPolicy, prelude::*};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use topcoat::router::error::not_found;

pub struct Carrier;
impl define::Limit for Carrier {
    const NAME: &'static str = "carrier";
}
pub struct Payments;
impl define::Limit for Payments {
    const NAME: &'static str = "payments";
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Buy {
    pub tenant: TenantId,
    pub key: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Payment {
    pub tenant: TenantId,
    pub key: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct IssueRefund {
    pub tenant: TenantId,
    pub key: String,
}

type Followup = (Job<Payment>, Job<Project>);
impl define::Job for Buy {
    type Inputs = Followup;
    const NAME: &'static str = "dispatch.buy";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(12));
    async fn run(self, cx: &JobCx, delivery: Delivery, jobs: Self::Inputs) -> Result<()> {
        submit(cx, delivery, self.tenant, self.key, Submission::Label, jobs).await
    }
}
impl define::Job for Payment {
    type Inputs = Followup;
    const NAME: &'static str = "dispatch.payment";
    async fn run(self, cx: &JobCx, delivery: Delivery, jobs: Self::Inputs) -> Result<()> {
        submit(
            cx,
            delivery,
            self.tenant,
            self.key,
            Submission::Payment,
            jobs,
        )
        .await
    }
}
impl define::Job for IssueRefund {
    type Inputs = (Delegated<DispatchAuth>, Job<Payment>, Job<Project>);
    const NAME: &'static str = "dispatch.issue_refund";
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));
    async fn run(
        self,
        cx: &JobCx,
        delivery: Delivery,
        (actor, pay, report): Self::Inputs,
    ) -> Result<()> {
        submit(
            cx,
            delivery,
            self.tenant,
            self.key,
            Submission::Refund(actor),
            (pay, report),
        )
        .await
    }
}
pub async fn operation(tx: &mut Tx<'_>, t: TenantId, key: &str) -> Result<Operation> {
    Ok(Operation::filter(Operation::fields().tenant_id().eq(t))
        .filter(Operation::fields().operation().eq(key))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?)
}
pub async fn accepted(db: &mut dyn toasty::Executor, t: TenantId, key: &str) -> Result<bool> {
    Ok(
        ProviderReceipt::filter(ProviderReceipt::fields().tenant_id().eq(t))
            .filter(ProviderReceipt::fields().operation().eq(key))
            .first()
            .exec(db)
            .await?
            .is_some(),
    )
}

enum Submission {
    Label,
    Payment,
    Refund(Delegated<DispatchAuth>),
}

impl Submission {
    fn accepts(&self, kind: &str) -> bool {
        match self {
            Self::Label => kind == "Label",
            Self::Payment => matches!(kind, "Charge" | "Void credit"),
            Self::Refund(_) => kind == "Refund",
        }
    }
}

// Only valid under the tenant lock in this local single-database simulator.
pub async fn stop_if_unaccepted(tx: &mut Tx<'_>, inv: &Invoice) -> Result<()> {
    let t = inv.tenant_id;
    let Some(c) = Charge::filter(Charge::fields().tenant_id().eq(t))
        .filter(Charge::fields().invoice_id().eq(inv.id))
        .first()
        .exec(tx)
        .await?
    else {
        return Ok(());
    };
    let mut op = operation(tx, t, &c.operation).await?;
    if op.state == OperationState::Pending && !accepted(tx, t, &c.operation).await? {
        op.update()
            .state(OperationState::Suppressed)
            .exec(tx)
            .await?;
        audit(tx, t, format!("Stopped {} before acceptance", c.operation)).await?;
    }
    Ok(())
}

async fn submit(
    cx: &JobCx,
    delivery: Delivery,
    t: TenantId,
    key: String,
    submission: Submission,
    jobs: Followup,
) -> Result<()> {
    let mut db = cx.db();
    let mut tx = db.begin().await?;
    lock(&mut tx, t).await?;
    let op = operation(&mut tx, t, &key).await?;
    match op.state {
        OperationState::Applied | OperationState::Suppressed => return Ok(()),
        OperationState::Pending => {}
    }
    if !submission.accepts(&op.kind) {
        return Err(JobError::dead_letter("wrong_provider").into());
    }
    let carrier = matches!(&submission, Submission::Label);
    if !accepted(&mut tx, t, &key).await? {
        // Also cover outstanding jobs created before this change.
        if op.kind == "Charge" {
            let charge = Charge::filter(Charge::fields().tenant_id().eq(t))
                .filter(Charge::fields().operation().eq(&key))
                .first()
                .exec(&mut tx)
                .await?
                .ok_or_else(not_found)?;
            let inv = Invoice::in_tenant(t, charge.invoice_id)
                .first()
                .exec(&mut tx)
                .await?
                .ok_or_else(not_found)?;
            let shipment = Shipment::in_tenant(t, inv.shipment_id)
                .first()
                .exec(&mut tx)
                .await?
                .ok_or_else(not_found)?;
            if shipment.status == ShipmentStatus::Cancelled {
                stop_if_unaccepted(&mut tx, &inv).await?;
                tx.commit().await?;
                return Ok(());
            }
        }
        if let Submission::Refund(auth) = submission {
            let refund = refund_row(&mut tx, t, &key).await?;
            let invoice = Invoice::in_tenant(t, refund.invoice_id)
                .first()
                .exec(&mut tx)
                .await?
                .ok_or_else(not_found)?;
            auth.authorize_action_in(&mut tx, ApproveRefund, &invoice)
                .await?;
        }
        delivery.ensure_before_deadline(cx)?;
        ProviderReceipt::create()
            .tenant_id(t)
            .operation(&key)
            .accepted_at(tx.now_utc())
            .exec(&mut tx)
            .await?;
        audit(&mut tx, t, format!("Provider accepted {key}")).await?;
        tx.commit().await?;
        if op.timeout {
            return Ok(());
        }
    } else {
        tx.commit().await?
    }
    let mut tx = db.begin().await?;
    let tenant = lock(&mut tx, t).await?;
    confirm(&mut tx, &tenant, &key, carrier, &jobs.0, &jobs.1).await?;
    tx.commit().await?;
    Ok(())
}

async fn refund_row(tx: &mut Tx<'_>, t: TenantId, key: &str) -> Result<Refund> {
    Ok(Refund::filter(Refund::fields().tenant_id().eq(t))
        .filter(Refund::fields().operation().eq(key))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?)
}

/// Invoked by signed callbacks, the local simulator and routine catch-up alike.
pub async fn confirm(
    tx: &mut Tx<'_>,
    tenant: &Tenant,
    key: &str,
    carrier: bool,
    pay: &Job<Payment>,
    report: &Job<Project>,
) -> Result<()> {
    let t = tenant.id;
    let mut op = operation(tx, t, key).await?;
    if carrier != (op.kind == "Label") || !accepted(tx, t, key).await? {
        return Err(not_found().into());
    }
    if op.state == OperationState::Applied {
        return Ok(());
    }
    if carrier {
        let purchase = Purchase::filter(Purchase::fields().tenant_id().eq(t))
            .filter(Purchase::fields().operation().eq(key))
            .first()
            .exec(tx)
            .await?
            .ok_or_else(not_found)?;
        let mut o = order(tx, t, purchase.order_id).await?;
        if o.revision != purchase.revision || o.state != "Pending" {
            return Err(DispatchError::Conflict("Order changed during purchase.").into());
        }
        let mut s = Shipment::create()
            .tenant_id(t)
            .reference(&o.reference)
            .order_id(o.id)
            .status(ShipmentStatus::Labeled)
            .tracking_number(opaque()?)
            .created_at(tx.now_utc())
            .exec(tx)
            .await?;
        o.update().state("Labeled").exec(tx).await?;
        observe(tx, &mut s, key, ShipmentStatus::Labeled).await?;
        let inv = Invoice::create()
            .tenant_id(t)
            .shipment_id(s.id)
            .reference(&s.reference)
            .total_cents(purchase.cents)
            .status(InvoiceStatus::Open)
            .created_at(tx.now_utc())
            .exec(tx)
            .await?;
        charge(tx, tenant, &inv, pay).await?;
    } else {
        let (id, cents) = if op.kind == "Charge" {
            let c = Charge::filter(Charge::fields().tenant_id().eq(t))
                .filter(Charge::fields().operation().eq(key))
                .first()
                .exec(tx)
                .await?
                .ok_or_else(not_found)?;
            (c.invoice_id, c.cents)
        } else {
            let r = refund_row(tx, t, key).await?;
            (r.invoice_id, -r.cents)
        };
        let mut inv = Invoice::in_tenant(t, id)
            .first()
            .exec(tx)
            .await?
            .ok_or_else(not_found)?;
        let event = Ledger::create()
            .tenant_id(t)
            .operation(key)
            .invoice_id(id)
            .cents(cents)
            .occurred_at(tx.now_utc())
            .projected(false)
            .exec(tx)
            .await?;
        report
            .enqueue(
                tx,
                Project {
                    tenant: t,
                    event: event.id,
                },
            )
            .await?;
        let net = Ledger::filter(Ledger::fields().tenant_id().eq(t))
            .filter(Ledger::fields().invoice_id().eq(id))
            .select(Ledger::fields().cents())
            .exec(tx)
            .await?
            .into_iter()
            .sum::<i64>();
        inv.update()
            .status(if net == 0 {
                InvoiceStatus::Refunded
            } else {
                InvoiceStatus::Paid
            })
            .exec(tx)
            .await?;
        if cents > 0
            && Shipment::in_tenant(t, inv.shipment_id)
                .first()
                .exec(tx)
                .await?
                .ok_or_else(not_found)?
                .status
                == ShipmentStatus::Cancelled
        {
            void_credit(tx, tenant, &inv, pay).await?;
        }
    }
    op.update().state(OperationState::Applied).exec(tx).await?;
    audit(tx, t, format!("Confirmed {key}")).await
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Project {
    pub tenant: TenantId,
    pub event: i64,
}
impl define::Job for Project {
    type Inputs = Db<AnalyticsDb>;
    const NAME: &'static str = "dispatch.project";
    async fn run(self, cx: &JobCx, _: Delivery, mut analytics: Self::Inputs) -> Result<()> {
        let mut db = cx.db();
        let event = Ledger::filter(Ledger::fields().tenant_id().eq(self.tenant))
            .filter(Ledger::fields().id().eq(self.event))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        project(&mut db, &mut analytics, event).await
    }
}

pub async fn project(
    db: &mut Db,
    analytics: &mut Db<AnalyticsDb>,
    mut event: Ledger,
) -> Result<()> {
    let mut tx = analytics.begin().await?;
    toasty::sql::statement("INSERT INTO settlements(event_id, tenant_id, invoice_id, cents, occurred_at) VALUES($1,$2,$3,$4,$5) ON CONFLICT(event_id) DO NOTHING")
 .bind(event.id).bind(event.tenant_id.get()).bind(event.invoice_id.get()).bind(event.cents).bind(event.occurred_at).exec(&mut tx).await?;
    tx.commit().await?;
    if !event.projected {
        event.update().projected(true).exec(db).await?;
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SyncShipment {
    pub tenant_id: TenantId,
    pub shipment_id: ShipmentId,
}
impl define::Job for SyncShipment {
    type Inputs = ();
    const NAME: &'static str = "dispatch.sync_shipment";
    async fn run(self, cx: &JobCx, _: Delivery, _: ()) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        lock(&mut tx, self.tenant_id).await?;
        let s = Shipment::in_tenant(self.tenant_id, self.shipment_id)
            .first()
            .exec(&mut tx)
            .await?
            .ok_or_else(not_found)?;
        audit(
            &mut tx,
            self.tenant_id,
            format!("Tracking sync · {} · {}", s.id, s.status.name()),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

pub struct Sweep(Job<Payment>, Job<Project>);
impl define::Routine for Sweep {
    type Inputs = Followup;
    const NAME: &'static str = "dispatch.reconcile";
    const LEASE: Lease = Lease::Exclusive;
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::RunLatest);
    fn boot((payment, project): Self::Inputs) -> Result<Self> {
        Ok(Self(payment, project))
    }
    async fn tick(&self, _: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        tick.atomic(async |tx| {
            let pending =
                Operation::filter(Operation::fields().state().eq(OperationState::Pending))
                    .order_by(Operation::fields().tenant_id().asc())
                    .exec(tx)
                    .await?;
            for op in pending {
                if accepted(tx, op.tenant_id, &op.operation).await? {
                    let tenant = lock(tx, op.tenant_id).await?;
                    confirm(
                        tx,
                        &tenant,
                        &op.operation,
                        op.kind == "Label",
                        &self.0,
                        &self.1,
                    )
                    .await?;
                }
            }
            for row in Ledger::filter(Ledger::fields().projected().eq(false))
                .exec(tx)
                .await?
            {
                self.1
                    .enqueue(
                        tx,
                        Project {
                            tenant: row.tenant_id,
                            event: row.id,
                        },
                    )
                    .await?;
            }
            Ok(())
        })
        .await
    }
}
