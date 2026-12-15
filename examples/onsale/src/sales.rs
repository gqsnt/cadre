use crate::{
    auth::{ManageEvent, Personal},
    models::*,
};
use cadre::prelude::*;
use garde::Validate;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use toasty::{Executor, sql};

pub fn conflict(detail: &'static str) -> Error {
    Problem::conflict("state_changed", detail).into()
}
pub fn missing() -> Error {
    Problem::not_found("missing", "This record is unavailable.").into()
}
pub fn refused() -> Error {
    Problem::forbidden("access_denied", "Check your account and assigned role.").into()
}
pub fn token() -> Result<String> {
    let mut bytes = [0; 12];
    getrandom::fill(&mut bytes).map_err(|_| Error::msg("Randomness unavailable"))?;
    Ok(hex::encode(bytes))
}
pub fn digest(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

impl Event {
    pub fn open(&self, now: Timestamp) -> bool {
        self.state == "published" && self.opens <= now && now < self.closes
    }
    pub fn status(&self, now: Timestamp) -> &str {
        if self.state == "draft" {
            "Draft"
        } else if self.state == "closed" || now >= self.closes {
            "Closed"
        } else if now < self.opens {
            "Upcoming"
        } else {
            "On sale"
        }
    }
}
pub async fn event(db: &mut dyn Executor, id: EventId) -> Result<Event> {
    Event::filter(Event::fields().id().eq(id))
        .first()
        .exec(db)
        .await?
        .ok_or_else(missing)
}
// Lock the show first across all stock changes, including closing the sale.
// One deterministic category order even for carts containing both types.
pub async fn lock_event(tx: &mut Tx<'_>, id: EventId) -> Result<Event> {
    sql::query("SELECT id FROM events WHERE id=$1 FOR UPDATE")
        .bind(id.get())
        .exec(tx)
        .await?;
    sql::query("SELECT id FROM categories WHERE event_id=$1 ORDER BY id FOR UPDATE")
        .bind(id.get())
        .exec(tx)
        .await?;
    event(tx, id).await
}
pub async fn lock_ticket(tx: &mut Tx<'_>, id: TicketId) -> Result<Ticket> {
    sql::query("SELECT id FROM tickets WHERE id=$1 FOR UPDATE")
        .bind(id.get())
        .exec(tx)
        .await?;
    Ticket::filter(Ticket::fields().id().eq(id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(missing)
}
pub async fn hold(db: &mut dyn Executor, id: i64) -> Result<Hold> {
    Hold::filter(Hold::fields().id().eq(id))
        .first()
        .exec(db)
        .await?
        .ok_or_else(missing)
}
pub async fn lines(db: &mut dyn Executor, id: i64) -> Result<Vec<Line>> {
    Ok(Line::filter(Line::fields().hold_id().eq(id))
        .order_by(Line::fields().category_id().asc())
        .exec(db)
        .await?)
}
pub async fn inventory(
    db: &mut dyn Executor,
    id: EventId,
    now: Timestamp,
) -> Result<Vec<(Category, i64)>> {
    let categories = Category::filter(Category::fields().event_id().eq(id))
        .order_by(Category::fields().id().asc())
        .exec(db)
        .await?;
    let h = Hold::fields();
    let active = Hold::filter(h.event_id().eq(id))
        .filter(h.state().eq("held"))
        .filter(h.until().gt(now))
        .select(h.id())
        .exec(db)
        .await?;
    let reserved = if active.is_empty() {
        vec![]
    } else {
        Line::filter(toasty::stmt::Expr::in_list(
            Line::fields().hold_id(),
            active,
        ))
        .exec(db)
        .await?
    };
    Ok(categories
        .into_iter()
        .map(|cat| {
            let remaining = cat.capacity
                - cat.sold
                - reserved
                    .iter()
                    .filter(|l| l.category_id == cat.id)
                    .map(|l| l.quantity)
                    .sum::<i64>();
            (cat, remaining)
        })
        .collect())
}

#[derive(Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Cart {
    #[garde(range(min = 0, max = 8))]
    pub floor: i64,
    #[garde(range(min = 0, max = 8))]
    pub balcony: i64,
}

pub async fn reserve_for_partner(
    proof: Proof<'_, '_, ManageEvent>,
    caller: &str,
    key: &str,
    cart: &Cart,
) -> Result<Hold> {
    let (tx, show, partner) = proof.into_parts();
    reserve(tx, &show, partner.id, caller, key, cart).await
}

// A buyer needs a live personal account, without an organizer membership.
// The show is public inventory, so the account check only identifies the payer.
pub async fn reserve_for_buyer(
    proof: Proof<'_, '_, Personal>,
    show: Event,
    key: &str,
    cart: &Cart,
) -> Result<Hold> {
    let (tx, _, buyer) = proof.into_parts();
    let uid = buyer.id;
    reserve(tx, &show, uid, &format!("buyer/{uid}"), key, cart).await
}

async fn reserve(
    tx: &mut Tx<'_>,
    show: &Event,
    payer: UserId,
    caller: &str,
    key: &str,
    cart: &Cart,
) -> Result<Hold> {
    let request_key = digest(&serde_json::to_string(&(
        show.org_id,
        "reserve",
        caller,
        key,
    ))?);
    let fingerprint = digest(&serde_json::to_string(&(show.id, payer, cart))?);
    // A caller can reuse a key concurrently on different shows. The event lock
    // alone does not serialize that case.
    sql::query("SELECT 1::bigint FROM pg_advisory_xact_lock(hashtextextended($1, 1))")
        .bind(request_key.clone())
        .exec(tx)
        .await?;
    if let Some(old) = Hold::filter(Hold::fields().request_key().eq(&request_key))
        .first()
        .exec(tx)
        .await?
    {
        if old.fingerprint != fingerprint {
            return Err(conflict("Request key already used with a different cart."));
        }
        return Ok(old);
    }
    let now = tx.now_utc();
    if !show.open(now) {
        return Err(conflict("This sale is closed. Check the sale window."));
    }
    if !(1..=8).contains(&(cart.floor + cart.balcony)) {
        return Err(conflict("Choose between one and eight tickets in total."));
    }
    let mut selected = vec![];
    let mut amount = 0;
    for (cat, left) in inventory(tx, show.id, now).await? {
        let n = if cat.name == "Floor" {
            cart.floor
        } else {
            cart.balcony
        };
        if n > left {
            return Err(conflict(
                "Insufficient inventory. Refresh the show and choose fewer tickets.",
            ));
        }
        if n > 0 {
            amount += cat.amount * n;
            selected.push((cat, n));
        }
    }
    if selected.iter().map(|(_, n)| n).sum::<i64>() != cart.floor + cart.balcony {
        return Err(conflict("Category unavailable."));
    }
    let row = Hold::create()
        .payer(payer)
        .event_id(show.id)
        .state("held")
        .until(show.closes.min(now + SignedDuration::from_mins(10)))
        .amount(amount)
        .caller(caller)
        .request_key(request_key)
        .fingerprint(fingerprint)
        .exec(tx)
        .await?;
    for (cat, quantity) in selected {
        Line::create()
            .hold_id(row.id)
            .category_id(cat.id)
            .quantity(quantity)
            .amount(cat.amount)
            .exec(tx)
            .await?;
    }
    Ok(row)
}

pub async fn create_categories(
    tx: &mut Tx<'_>,
    id: EventId,
    prices: [(i64, i64); 2],
) -> Result<()> {
    for (name, (capacity, amount)) in ["Floor", "Balcony"].into_iter().zip(prices) {
        Category::create()
            .event_id(id)
            .name(name)
            .capacity(capacity)
            .amount(amount)
            .sold(0)
            .exec(tx)
            .await?;
    }
    Ok(())
}

pub async fn post(tx: &mut Tx<'_>, show: &Event, key: &str, amount: i64) -> Result<()> {
    Ledger::create()
        .org_id(show.org_id)
        .event_id(show.id)
        .operation(key)
        .amount(amount)
        .recorded(tx.now_utc())
        .exec(tx)
        .await?;
    Ok(())
}

pub async fn assign_staff(tx: &mut Tx<'_>, show: &Event, email: &str) -> Result<usize> {
    let mut assigned = 0;
    for member in Membership::filter(Membership::fields().org_id().eq(show.org_id))
        .filter(Membership::fields().role().eq("gate"))
        .exec(tx)
        .await?
    {
        if !email.is_empty()
            && User::filter(User::fields().id().eq(member.user_id))
                .filter(User::fields().email().eq(email))
                .first()
                .exec(tx)
                .await?
                .is_none()
        {
            continue;
        }
        Assignment::create()
            .event_id(show.id)
            .user_id(member.user_id)
            .exec(tx)
            .await?;
        assigned += 1;
    }
    Ok(assigned)
}
