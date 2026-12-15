use crate::{models::*, sales::*, work::Work};
use cadre::{Secret, WebhookVerifier, prelude::*};
use garde::Validate;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::sql;

#[derive(Clone, Deserialize)]
pub struct Settings {
    secret: Secret<String>,
}
impl define::Config for Settings {
    const PATH: &'static str = "services.gateway";
}
#[derive(Clone)]
pub struct Gateway(WebhookVerifier);
impl define::Service for Gateway {
    type Inputs = Config<Settings>;
    fn boot(config: Self::Inputs) -> Result<Self> {
        Ok(Self(WebhookVerifier::new(
            config.into_inner().secret.into_inner().into_bytes(),
        )?))
    }
}
impl Gateway {
    pub fn verifier(&self) -> WebhookVerifier {
        self.0.clone()
    }
}

#[derive(Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    #[garde(length(min = 1, max = 80))]
    pub reference: String,
    #[garde(range(min = 1))]
    pub hold: i64,
    #[garde(range(min = 1, max = 8000000))]
    pub amount: i64,
    #[garde(length(min = 3, max = 3))]
    pub currency: String,
    #[garde(skip)]
    pub success: bool,
}

pub async fn receive(
    tx: &mut Tx<'_>,
    jobs: &Job<Work>,
    input: &Capture,
    due: Timestamp,
) -> Result<String> {
    let payload = serde_json::to_string(input)?;
    // Serialize even the first delivery, when there is no payment row to lock yet.
    sql::query("SELECT 1::bigint FROM pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(input.reference.clone())
        .exec(tx)
        .await?;
    let callback = if let Some(row) =
        ProviderEvent::filter(ProviderEvent::fields().reference().eq(&input.reference))
            .first()
            .exec(tx)
            .await?
    {
        if row.payload != payload {
            return Err(conflict(
                "Provider ID already used with a different payload.",
            ));
        }
        row
    } else {
        ProviderEvent::create()
            .reference(&input.reference)
            .payload(payload)
            .due(due)
            .result("scheduled")
            .attempts(0)
            .exec(tx)
            .await?
    };
    let result = if callback.result != "scheduled" || tx.now_utc() < callback.due {
        callback.result
    } else if !input.success {
        "declined".to_owned()
    } else {
        capture(tx, jobs, input).await?.to_owned()
    };
    ProviderEvent::filter(ProviderEvent::fields().id().eq(callback.id))
        .update()
        .result(&result)
        .attempts(callback.attempts + 1)
        .exec(tx)
        .await?;
    Ok(result)
}

async fn capture(tx: &mut Tx<'_>, jobs: &Job<Work>, input: &Capture) -> Result<&'static str> {
    let mut matched = None;
    if let Some(h) = Hold::filter(Hold::fields().id().eq(input.hold))
        .first()
        .exec(tx)
        .await?
    {
        let show = lock_event(tx, h.event_id).await?;
        let h = hold(tx, h.id).await?;
        let now = tx.now_utc();
        if h.state == "held"
            && now < h.until
            && show.open(now)
            && h.amount == input.amount
            && input.currency == "EUR"
        {
            matched = Some((show, h));
        }
    }
    let payment = Payment::create()
        .reference(&input.reference)
        .hold_id(input.hold)
        .amount(input.amount)
        .currency(&input.currency)
        .matched(matched.is_some())
        .exec(tx)
        .await?;
    if let Some((show, h)) = matched {
        Hold::filter(Hold::fields().id().eq(h.id))
            .update()
            .state("paid")
            .exec(tx)
            .await?;
        for line in lines(tx, h.id).await? {
            if sql::statement("UPDATE categories SET sold=sold+$1 WHERE id=$2 AND event_id=$3 AND sold+$1 <= capacity").bind(line.quantity).bind(line.category_id).bind(show.id.get()).exec(tx).await?!=1{
 return Err(conflict("Inventory changed during capture."))
 }
        }
        let order = Order::create()
            .hold_id(h.id)
            .payment_id(payment.id)
            .issued(false)
            .exec(tx)
            .await?;
        post(tx, &show, &format!("sale-{}", payment.id), payment.amount).await?;
        jobs.enqueue(tx, Work::Issue(order.id)).await?;
        Ok("confirmed")
    } else {
        request_refund(tx, jobs, &payment, None).await?;
        Ok("unmatched")
    }
}

pub async fn request_refund(
    tx: &mut Tx<'_>,
    jobs: &Job<Work>,
    payment: &Payment,
    ticket: Option<&Ticket>,
) -> Result<()> {
    let (operation, amount) = if let Some(t) = ticket {
        (format!("ticket-{}", t.id), t.amount)
    } else {
        (format!("compensate-{}", payment.id), payment.amount)
    };
    let refund = Refund::create()
        .operation(operation)
        .payment_id(payment.id)
        .ticket_id(ticket.map(|t| t.id))
        .amount(amount)
        .currency(&payment.currency)
        .confirmed(false)
        .exec(tx)
        .await?;
    jobs.enqueue(tx, Work::Refund(refund.id)).await?;
    Ok(())
}
