use crate::{auth::*, models::*, payments::*, sales::*};
use cadre::{MissedTickPolicy, prelude::*};
use serde::{Deserialize, Serialize};
use toasty::sql;

#[derive(Serialize, Deserialize)]
pub enum Work {
    Issue(i64),
    Refund(i64),
    Notify(i64),
}

pub async fn notify(tx: &mut Tx<'_>, jobs: &Job<Work>, email: &str, message: &str) -> Result<()> {
    let n = Notice::create()
        .recipient(email)
        .body(message)
        .delivered(false)
        .exec(tx)
        .await?;
    jobs.enqueue(tx, Work::Notify(n.id)).await?;
    Ok(())
}

async fn issue(tx: &mut Tx<'_>, id: i64) -> Result<()> {
    sql::query("SELECT id FROM orders WHERE id=$1 FOR UPDATE")
        .bind(id)
        .exec(tx)
        .await?;
    let order = Order::filter(Order::fields().id().eq(id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(missing)?;
    if order.issued {
        return Ok(());
    }
    let h = hold(tx, order.hold_id).await?;
    for line in lines(tx, h.id).await? {
        for _ in 0..line.quantity {
            Ticket::create()
                .order_id(id)
                .category_id(line.category_id)
                .owner(h.payer)
                .event_id(h.event_id)
                .token(token()?)
                .amount(line.amount)
                .state("valid")
                .exec(tx)
                .await?;
        }
    }
    Order::filter(Order::fields().id().eq(id))
        .update()
        .issued(true)
        .exec(tx)
        .await?;
    Ok(())
}

// The local refund provider stores its confirmation in callbacks under the
// operation key. Both sides live in this database for the simulator.
async fn refund(tx: &mut Tx<'_>, id: i64) -> Result<()> {
    sql::query("SELECT id FROM refunds WHERE id=$1 FOR UPDATE")
        .bind(id)
        .exec(tx)
        .await?;
    let r = Refund::filter(Refund::fields().id().eq(id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(missing)?;
    if r.confirmed {
        return Ok(());
    }
    ProviderEvent::create()
        .reference(format!("refund/{}", r.operation))
        .payload(serde_json::to_string(&(
            r.payment_id,
            r.amount,
            &r.currency,
        ))?)
        .result("refunded")
        .attempts(1)
        .due(tx.now_utc())
        .exec(tx)
        .await?;
    if let Some(tid) = r.ticket_id {
        let t = lock_ticket(tx, tid).await?;
        if t.state != "refund pending" {
            return Err(conflict("Ticket no longer refundable."));
        }
        let show = lock_event(tx, t.event_id).await?;
        Ticket::filter(Ticket::fields().id().eq(tid))
            .update()
            .state("refunded")
            .exec(tx)
            .await?;
        if show.open(tx.now_utc()) {
            sql::statement(
                "UPDATE categories SET sold=sold-1 WHERE id=$1 AND event_id=$2 AND sold>0",
            )
            .bind(t.category_id)
            .bind(show.id.get())
            .exec(tx)
            .await?;
        }
        post(tx, &show, &r.operation, -r.amount).await?;
    }
    Refund::filter(Refund::fields().id().eq(id))
        .update()
        .confirmed(true)
        .exec(tx)
        .await?;
    Ok(())
}

impl define::Job for Work {
    type Inputs = ();
    const NAME: &'static str = "onsale.fulfil";
    async fn run(self, cx: &JobCx, delivery: Delivery, _: ()) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        delivery.ensure_before_deadline(cx)?;
        match self {
            Self::Issue(id) => issue(&mut tx, id).await?,
            Self::Refund(id) => refund(&mut tx, id).await?,
            Self::Notify(id) => {
                Notice::filter(Notice::fields().id().eq(id))
                    .update()
                    .delivered(true)
                    .exec(&mut tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub struct Broadcast {
    pub event_id: EventId,
    pub message: String,
}
impl define::Job for Broadcast {
    type Inputs = (Delegated<Backend>, Job<Work>);
    const NAME: &'static str = "onsale.broadcast";
    async fn run(self, cx: &JobCx, delivery: Delivery, (auth, jobs): Self::Inputs) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let e = event(&mut tx, self.event_id).await?;
        auth.authorize_action_in(&mut tx, ManageEvent, &e).await?;
        let key = delivery.idempotency_key();
        if sql::statement("INSERT INTO broadcasts (operation) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(key)
            .exec(&mut tx)
            .await?
            == 1
        {
            let h = Hold::fields();
            let buyers = Hold::filter(h.event_id().eq(e.id))
                .filter(h.state().eq("paid"))
                .select(h.payer())
                .exec(&mut tx)
                .await?;
            if !buyers.is_empty() {
                for user in User::filter(toasty::stmt::Expr::in_list(User::fields().id(), buyers))
                    .exec(&mut tx)
                    .await?
                {
                    notify(
                        &mut tx,
                        &jobs,
                        &user.email,
                        &format!("{} • {}", e.title, self.message),
                    )
                    .await?;
                }
            }
        }
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub struct Project {
    pub rebuild: bool,
}
impl define::Job for Project {
    type Inputs = Db<Reports>;
    const NAME: &'static str = "onsale.project";
    async fn run(self, cx: &JobCx, _: Delivery, mut reports: Self::Inputs) -> Result<()> {
        let mut db = cx.db();
        let mut tx = reports.begin().await?;
        sql::query("SELECT 1::bigint FROM pg_advisory_xact_lock(4105)")
            .exec(&mut tx)
            .await?;
        if self.rebuild {
            sql::statement("DELETE FROM entries").exec(&mut tx).await?;
        }
        let rows = Ledger::all().exec(&mut db).await?;
        for row in &rows {
            sql::statement("INSERT INTO entries (id,org_id,event_id,operation,amount,recorded) VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (id) DO NOTHING")
 .bind(row.id).bind(row.org_id.get()).bind(row.event_id.get()).bind(row.operation.clone()).bind(row.amount).bind(row.recorded).exec(&mut tx).await?;
        }
        tx.commit().await?;
        let mut tx = db.begin().await?;
        for row in rows {
            sql::statement(
                "INSERT INTO acknowledgements (ledger_id) VALUES ($1) ON CONFLICT DO NOTHING",
            )
            .bind(row.id)
            .exec(&mut tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

pub async fn reconcile(tx: &mut Tx<'_>, jobs: &Job<Work>) -> Result<()> {
    let c = ProviderEvent::fields();
    for row in ProviderEvent::filter(c.result().eq("scheduled"))
        .filter(c.due().le(tx.now_utc()))
        .order_by(c.id().asc())
        .exec(tx)
        .await?
    {
        receive(tx, jobs, &serde_json::from_str(&row.payload)?, row.due).await?;
    }
    let h = Hold::fields();
    Hold::filter(h.state().eq("held"))
        .filter(h.until().le(tx.now_utc()))
        .update()
        .state("expired")
        .exec(tx)
        .await?;
    for row in Refund::filter(Refund::fields().confirmed().eq(false))
        .exec(tx)
        .await?
    {
        jobs.enqueue(tx, Work::Refund(row.id)).await?;
    }
    for row in Order::filter(Order::fields().issued().eq(false))
        .exec(tx)
        .await?
    {
        jobs.enqueue(tx, Work::Issue(row.id)).await?;
    }
    for row in Notice::filter(Notice::fields().delivered().eq(false))
        .exec(tx)
        .await?
    {
        jobs.enqueue(tx, Work::Notify(row.id)).await?;
    }
    Ok(())
}

pub struct Sweep(Job<Work>, Job<Project>);
impl define::Routine for Sweep {
    type Inputs = (Job<Work>, Job<Project>);
    const NAME: &'static str = "onsale.sweep";
    const LEASE: Lease = Lease::Exclusive;
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::Skip);
    fn boot((work, project): Self::Inputs) -> Result<Self> {
        Ok(Self(work, project))
    }
    async fn tick(&self, _: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        tick.atomic(async |tx| {
            reconcile(tx, &self.0).await?;
            self.1.enqueue(tx, Project { rebuild: false }).await?;
            Ok(())
        })
        .await
    }
}
