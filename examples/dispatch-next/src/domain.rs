//! All writers acquire the merchant row before reloading authority and state.
//! This intentionally trades within-merchant parallelism for short, ordered writes.
use crate::{jobs::*, *};
use DispatchError::Conflict;
use cadre::{ActorId, prelude::*};
use garde::Validate;
use serde::{Deserialize, Serialize};
use toasty::Executor;
use topcoat::router::error::not_found;

pub async fn lock(tx: &mut Tx<'_>, tenant: TenantId) -> Result<Tenant> {
    if toasty::sql::query("SELECT id FROM tenants WHERE id=$1 FOR UPDATE")
        .bind(tenant.get())
        .exec(tx)
        .await?
        .is_empty()
    {
        return Err(not_found().into());
    }
    Ok(Tenant::filter(Tenant::fields().id().eq(tenant))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?)
}

pub async fn audit(tx: &mut Tx<'_>, t: TenantId, action: impl Into<String>) -> Result<()> {
    Audit::create()
        .tenant_id(t)
        .action(action.into())
        .occurred_at(tx.now_utc())
        .exec(tx)
        .await?;
    Ok(())
}

pub fn opaque() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::msg("randomness unavailable"))?;
    Ok(hex::encode(bytes))
}

pub async fn order(db: &mut dyn Executor, t: TenantId, id: OrderId) -> Result<MerchantOrder> {
    Ok(
        MerchantOrder::filter(MerchantOrder::fields().tenant_id().eq(t))
            .filter(MerchantOrder::fields().id().eq(id))
            .first()
            .exec(db)
            .await?
            .ok_or_else(not_found)?,
    )
}

#[derive(Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Parcel {
    #[garde(length(min = 1, max = 48))]
    pub reference: String,
    #[garde(length(min = 6, max = 220))]
    pub destination: String,
    #[garde(range(min = 1, max = 30000))]
    pub grams: i64,
    #[garde(range(min = 1, max = 150))]
    pub length_cm: i64,
    #[garde(range(min = 1, max = 100))]
    pub width_cm: i64,
    #[garde(range(min = 1, max = 100))]
    pub height_cm: i64,
}
flash_fields!(Parcel{
 reference=>REFERENCE,destination=>DESTINATION,grams=>GRAMS=Some(grams.to_string()),
 length_cm=>LENGTH=Some(length_cm.to_string()),width_cm=>WIDTH=Some(width_cm.to_string()),height_cm=>HEIGHT=Some(height_cm.to_string()),
});
#[derive(Deserialize, Serialize)]
pub struct Price {
    pub quote_id: QuoteId,
    pub cents: i64,
    pub service: String,
    pub expires_at: String,
}
#[derive(Deserialize, Serialize)]
pub struct Offer {
    pub order_id: OrderId,
    pub revision: i64,
    pub quotes: Vec<Price>,
}

pub async fn quote(tx: &mut Tx<'_>, o: &MerchantOrder) -> Result<Offer> {
    let expires = tx
        .now_utc()
        .checked_add(jiff::SignedDuration::from_mins(15))?;
    let billable = o.grams.max(o.length_cm * o.width_cm * o.height_cm / 5);
    let mut quotes = vec![];
    for (service, cents) in [
        ("Road · 3 days", 495 + billable / 12),
        ("Air · next day", 920 + billable / 6),
    ] {
        let q = Quote::create()
            .tenant_id(o.tenant_id)
            .order_id(o.id)
            .revision(o.revision)
            .service(service)
            .cents(cents)
            .expires_at(expires)
            .exec(tx)
            .await?;
        quotes.push(Price {
            quote_id: q.id,
            cents,
            service: service.into(),
            expires_at: expires.to_string(),
        });
    }
    Ok(Offer {
        order_id: o.id,
        revision: o.revision,
        quotes,
    })
}

pub async fn save(
    tx: &mut Tx<'_>,
    proof: TenantProof<'_, CreateShipmentAction>,
    fraud: &FraudScorer,
    input: &Parcel,
    edit: Option<(OrderId, i64)>,
) -> Result<Offer> {
    let t = *proof.tenant_id();
    let risk = if input.length_cm + input.width_cm + input.height_cm > 280 {
        90
    } else {
        15
    };
    if !fraud.allows(Some(risk)) {
        return Err(DispatchError::FraudBlocked.into());
    }
    let reference = input.reference.trim();
    if reference.is_empty() || input.destination.trim().len() < 6 {
        return Err(Conflict("Enter a reference and complete destination.").into());
    }
    if MerchantOrder::filter(MerchantOrder::fields().tenant_id().eq(t))
        .filter(MerchantOrder::fields().reference().eq(reference))
        .first()
        .exec(tx)
        .await?
        .is_some_and(|o| Some(o.id) != edit.map(|v| v.0))
    {
        return Err(Conflict("Reference already in use. Choose another reference.").into());
    }
    let o = if let Some((id, revision)) = edit {
        let mut o = order(tx, t, id).await?;
        if o.state != "Quoted" || o.revision != revision {
            return Err(Conflict("Order changed. Reload before editing.").into());
        }
        o.update()
            .reference(reference)
            .destination(input.destination.trim())
            .grams(input.grams)
            .length_cm(input.length_cm)
            .width_cm(input.width_cm)
            .height_cm(input.height_cm)
            .revision(revision + 1)
            .exec(tx)
            .await?;
        o
    } else {
        MerchantOrder::create()
            .tenant_id(t)
            .reference(reference)
            .destination(input.destination.trim())
            .grams(input.grams)
            .length_cm(input.length_cm)
            .width_cm(input.width_cm)
            .height_cm(input.height_cm)
            .revision(1)
            .state("Quoted")
            .created_at(tx.now_utc())
            .exec(tx)
            .await?
    };
    audit(
        tx,
        t,
        format!(
            "Account {} quoted order {} · revision {}",
            proof.user().id,
            o.id,
            o.revision
        ),
    )
    .await?;
    quote(tx, &o).await
}

pub async fn purchase(
    tx: &mut Tx<'_>,
    proof: TenantProof<'_, CreateShipmentAction>,
    tenant: &Tenant,
    id: OrderId,
    quote_id: QuoteId,
    jobs: Job<Buy>,
) -> Result<String> {
    let t = *proof.tenant_id();
    let mut o = order(tx, t, id).await?;
    let q = Quote::filter(Quote::fields().tenant_id().eq(t))
        .filter(Quote::fields().order_id().eq(id))
        .filter(Quote::fields().id().eq(quote_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;
    if o.state != "Quoted" {
        return Err(
            Conflict("A label has already been requested. Check the carrier outcome.").into(),
        );
    }
    if o.revision != q.revision || q.expires_at <= tx.now_utc() {
        return Err(
            Conflict("Quote expired or replaced. Save the parcel again for fresh rates.").into(),
        );
    }
    let key = format!("label-{t}-{id}-{}", o.revision);
    Purchase::create()
        .tenant_id(t)
        .operation(&key)
        .order_id(id)
        .quote_id(q.id)
        .revision(o.revision)
        .cents(q.cents)
        .exec(tx)
        .await?;
    o.update().state("Pending").exec(tx).await?;
    let job = jobs
        .enqueue(
            tx,
            Buy {
                tenant: t,
                key: key.clone(),
            },
        )
        .await?;
    pending(tx, tenant, &key, "Label", job.get()).await?;
    audit(
        tx,
        t,
        format!("Account {} requested {key}", proof.user().id),
    )
    .await?;
    Ok(key)
}

pub async fn pending(
    tx: &mut Tx<'_>,
    tenant: &Tenant,
    key: &str,
    kind: &str,
    job_id: i64,
) -> Result<()> {
    Operation::create()
        .tenant_id(tenant.id)
        .operation(key)
        .kind(kind)
        .job_id(job_id)
        .applied(false)
        .timeout(if kind == "Label" {
            tenant.carrier_timeout
        } else {
            tenant.payment_timeout
        })
        .created_at(tx.now_utc())
        .exec(tx)
        .await?;
    Ok(())
}

impl ShipmentStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Labeled => "Labeled",
            Self::Collected => "Collected",
            Self::InTransit => "In transit",
            Self::Delivered => "Delivered",
            Self::Cancelled => "Cancelled",
        }
    }
    pub fn next(self) -> Option<Self> {
        match self {
            Self::Labeled => Some(Self::Collected),
            Self::Collected => Some(Self::InTransit),
            Self::InTransit => Some(Self::Delivered),
            _ => None,
        }
    }
}
pub async fn observe(
    tx: &mut Tx<'_>,
    s: &mut Shipment,
    event: &str,
    stage: ShipmentStatus,
) -> Result<()> {
    let t = s.tenant_id;
    if let Some(old) = Observation::filter(Observation::fields().tenant_id().eq(t))
        .filter(Observation::fields().event().eq(event))
        .first()
        .exec(tx)
        .await?
    {
        if old.shipment_id != s.id || old.stage != stage {
            return Err(Conflict("Carrier event ID already used for a different update.").into());
        }
        return Ok(());
    }
    let advanced = stage == ShipmentStatus::Cancelled && s.status == ShipmentStatus::Labeled
        || s.status != ShipmentStatus::Cancelled
            && stage != ShipmentStatus::Cancelled
            && (stage as u8) > (s.status as u8);
    if advanced {
        s.update().status(stage).exec(tx).await?;
        let mut o = order(tx, t, s.order_id).await?;
        o.update().state(stage.name()).exec(tx).await?;
    }
    Observation::create()
        .tenant_id(t)
        .shipment_id(s.id)
        .event(event)
        .stage(stage)
        .advanced(advanced || event.starts_with("label-"))
        .occurred_at(tx.now_utc())
        .exec(tx)
        .await?;
    audit(
        tx,
        t,
        format!("Shipment {} · {} · {event}", s.id, stage.name()),
    )
    .await
}
pub async fn balance(db: &mut dyn Executor, inv: &Invoice) -> Result<i64> {
    let reserved = Refund::filter(Refund::fields().tenant_id().eq(inv.tenant_id))
        .filter(Refund::fields().invoice_id().eq(inv.id))
        .select(Refund::fields().cents())
        .exec(db)
        .await?
        .into_iter()
        .sum::<i64>();
    Ok(if inv.status == InvoiceStatus::Paid {
        inv.total_cents - reserved
    } else {
        0
    })
}
pub async fn refund(
    tx: &mut Tx<'_>,
    proof: Proof<'_, ApproveRefund>,
    tenant: &Tenant,
    cents: i64,
    reason: &str,
    jobs: Job<IssueRefund>,
) -> Result<String> {
    let inv = proof.resource();
    if cents <= 0 || cents > balance(tx, inv).await? {
        return Err(Conflict(
            "Amount exceeds captured funds after reserved refunds. Check the available balance.",
        )
        .into());
    }
    let key = format!("refund-{}", opaque()?);
    Refund::create()
        .tenant_id(inv.tenant_id)
        .invoice_id(inv.id)
        .operation(&key)
        .cents(cents)
        .reason(reason)
        .exec(tx)
        .await?;
    let job = jobs
        .delegated(ActorId::from_display(proof.user().id))
        .enqueue(
            tx,
            IssueRefund {
                tenant: tenant.id,
                key: key.clone(),
            },
        )
        .await?;
    pending(tx, tenant, &key, "Refund", job.get()).await?;
    audit(
        tx,
        tenant.id,
        format!(
            "Account {} reserved {cents} cents on invoice {}",
            proof.user().id,
            inv.id
        ),
    )
    .await?;
    Ok(key)
}

pub async fn void_credit(
    tx: &mut Tx<'_>,
    tenant: &Tenant,
    inv: &Invoice,
    jobs: &Job<Payment>,
) -> Result<()> {
    let cents = balance(tx, inv).await?;
    if cents > 0 {
        let key = format!("credit-{}-{}", tenant.id, inv.id);
        Refund::create()
            .tenant_id(tenant.id)
            .invoice_id(inv.id)
            .operation(&key)
            .cents(cents)
            .reason("Carrier void")
            .exec(tx)
            .await?;
        let id = jobs
            .enqueue(
                tx,
                Payment {
                    tenant: tenant.id,
                    key: key.clone(),
                },
            )
            .await?;
        pending(tx, tenant, &key, "Void credit", id.get()).await?;
    }
    Ok(())
}

pub async fn charge(
    tx: &mut Tx<'_>,
    tenant: &Tenant,
    inv: &Invoice,
    jobs: &Job<Payment>,
) -> Result<()> {
    if inv.status != InvoiceStatus::Open
        || Charge::filter(Charge::fields().invoice_id().eq(inv.id))
            .first()
            .exec(tx)
            .await?
            .is_some()
    {
        return Err(Conflict("Charge already requested. Check its status in Operations.").into());
    }
    let key = format!("charge-{}-{}", tenant.id, inv.id);
    Charge::create()
        .tenant_id(tenant.id)
        .invoice_id(inv.id)
        .operation(&key)
        .cents(inv.total_cents)
        .exec(tx)
        .await?;
    let id = jobs
        .enqueue(
            tx,
            Payment {
                tenant: tenant.id,
                key: key.clone(),
            },
        )
        .await?;
    pending(tx, tenant, &key, "Charge", id.get()).await
}
