//! Durable paging, a local signed receiver and independent report projection.
use crate::{
    auth::{lock, member},
    models::*,
};
use cadre::{
    Cursor, JobEnqueueOptions, Lease, MissedTickPolicy, Secret, WebhookVerifier, prelude::*,
};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use topcoat::router::error::not_found;

#[derive(Clone, Deserialize)]
pub struct Keys {
    inbound: Secret<String>,
    outbound: Secret<String>,
}
impl define::Config for Keys {
    const PATH: &'static str = "services.relay";
}
#[derive(Clone)]
pub struct Relay {
    pub inbound: WebhookVerifier,
    outbound: WebhookVerifier,
}
impl define::Service for Relay {
    type Inputs = Config<Keys>;
    fn boot(config: Self::Inputs) -> Result<Self> {
        let c = config.into_inner();
        Ok(Self {
            inbound: WebhookVerifier::new(c.inbound.into_inner().into_bytes())?,
            outbound: WebhookVerifier::new(c.outbound.into_inner().into_bytes())?,
        })
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct SendMessage {
    pub workspace: i64,
    pub id: i64,
}

pub struct Message<'a> {
    pub kind: &'a str,
    pub recipient: &'a str,
    pub body: &'a str,
    pub subscription: Option<i64>,
    pub operation: String,
}

pub async fn queue(
    tx: &mut Tx<'_>,
    jobs: &Job<SendMessage>,
    i: &Incident,
    msg: Message<'_>,
) -> Result<()> {
    let due = if msg.kind == "secondary" {
        i.due
    } else {
        tx.now_utc()
    };
    let d = Dispatch::create()
        .workspace(i.workspace)
        .incident(i.id)
        .kind(msg.kind)
        .recipient(msg.recipient)
        .payload(msg.body)
        .due(due)
        .state("queued")
        .attempts(0)
        .subscription(msg.subscription)
        .operation(msg.operation)
        .exec(tx)
        .await?;
    jobs.enqueue_with(
        tx,
        SendMessage {
            workspace: i.workspace,
            id: d.id,
        },
        JobEnqueueOptions::default().run_at(due),
    )
    .await?;
    Ok(())
}

pub async fn on_call(
    db: &mut dyn toasty::Executor,
    w: i64,
    team: i64,
    secondary: bool,
    now: Timestamp,
) -> Result<Option<(Account, &'static str)>> {
    let mut candidates = Vec::new();
    let f = Override::fields();
    for a in Override::filter(f.workspace().eq(w))
        .filter(f.team().eq(team))
        .filter(f.secondary().eq(secondary))
        .filter(f.starts().le(now))
        .filter(f.ends().gt(now))
        .order_by(f.id().desc())
        .exec(db)
        .await?
    {
        candidates.push((a.account, "override"));
    }
    let f = Shift::fields();
    for a in Shift::filter(f.workspace().eq(w))
        .filter(f.team().eq(team))
        .filter(f.secondary().eq(secondary))
        .filter(f.starts().le(now))
        .filter(f.ends().gt(now))
        .order_by(f.id().desc())
        .exec(db)
        .await?
    {
        candidates.push((a.account, "shift"));
    }
    for m in Member::filter(Member::fields().workspace().eq(w))
        .filter(Member::fields().manager().eq(true))
        .order_by(Member::fields().id().asc())
        .exec(db)
        .await?
    {
        candidates.push((m.account, "gap · manager fallback"));
    }
    for (id, source) in candidates {
        if member(db, w, id).await?.is_some()
            && let Some(a) = Account::filter(Account::fields().id().eq(id))
                .first()
                .exec(db)
                .await?
        {
            return Ok(Some((a, source)));
        }
    }
    Ok(None)
}

// Local receiver. A duplicate after a lost response returns success with no second effect.
async fn receive(
    tx: &mut Tx<'_>,
    verifier: &WebhookVerifier,
    d: &Dispatch,
    raw: &[u8],
    stamp: i64,
    signature: &str,
) -> Result<&'static str> {
    verifier.verify(&stamp.to_string(), signature, raw, tx.now_utc())?;
    if Acceptance::filter(Acceptance::fields().dispatch().eq(d.id))
        .first()
        .exec(tx)
        .await?
        .is_some()
    {
        return Ok("duplicate accepted");
    }
    let dest = Destination::filter(Destination::fields().workspace().eq(d.workspace))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;
    if !dest.online {
        return Ok("unavailable");
    }
    Acceptance::create()
        .workspace(d.workspace)
        .dispatch(d.id)
        .at(tx.now_utc())
        .payload(String::from_utf8(raw.to_vec())?)
        .exec(tx)
        .await?;
    Ok("accepted")
}

async fn handoff(
    tx: &mut Tx<'_>,
    relay: &Relay,
    d: &Dispatch,
    i: &Incident,
) -> Result<(String, String)> {
    let w = i.workspace;
    let now = tx.now_utc();
    let cancelled = || ("cancelled".to_owned(), String::new());
    match d.kind.as_str() {
        "primary" | "secondary" => {
            if i.resolved.is_some()
                || Acknowledgement::filter(Acknowledgement::fields().incident().eq(i.id))
                    .first()
                    .exec(tx)
                    .await?
                    .is_some()
            {
                return Ok(cancelled());
            }
            match on_call(tx, w, i.team, d.kind == "secondary", now).await? {
                Some((a, source)) => Ok(("handed off".into(), format!("{} · {source}", a.name))),
                None => Ok(("no coverage".into(), String::new())),
            }
        }
        "email" => {
            let active = Subscription::filter(Subscription::fields().workspace().eq(w))
                .filter(Subscription::fields().component().eq(i.component))
                .filter(
                    Subscription::fields()
                        .id()
                        .eq(d.subscription.ok_or_else(not_found)?),
                )
                .filter(Subscription::fields().confirmed().eq(true))
                .filter(Subscription::fields().active().eq(true))
                .first()
                .exec(tx)
                .await?;
            Ok(if let Some(sub) = active {
                ("handed off".into(), sub.email)
            } else {
                cancelled()
            })
        }
        "webhook" => {
            let raw = serde_json::to_vec(
                &serde_json::json!({"event":d.operation,"channel":d.recipient,"summary":d.payload,"incident":i.id}),
            )?;
            let stamp = now.as_second();
            let signature = relay.outbound.sign(stamp, &raw);
            let result = receive(tx, &relay.outbound, d, &raw, stamp, &signature).await?;
            Ok((result.into(), d.recipient.clone()))
        }
        _ => Err(Error::msg("unrecognized delivery type")),
    }
}
impl define::Job for SendMessage {
    type Inputs = Service<Relay>;
    const NAME: &'static str = "beacon.deliver";
    async fn run(self, cx: &JobCx, _: Delivery, relay: Self::Inputs) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        lock(&mut tx, self.workspace).await?;
        let d = Dispatch::filter(Dispatch::fields().workspace().eq(self.workspace))
            .filter(Dispatch::fields().id().eq(self.id))
            .first()
            .exec(&mut tx)
            .await?
            .ok_or_else(not_found)?;
        let now = tx.now_utc();
        if d.state != "queued" || d.due > now {
            return Ok(());
        }
        let i = Incident::filter(Incident::fields().workspace().eq(self.workspace))
            .filter(Incident::fields().id().eq(d.incident))
            .first()
            .exec(&mut tx)
            .await?
            .ok_or_else(not_found)?;
        if d.kind == "secondary" && now < i.due {
            return Ok(());
        }
        let (outcome, recipient) = handoff(&mut tx, &relay, &d, &i).await?;
        Attempt::create()
            .workspace(self.workspace)
            .dispatch(d.id)
            .at(now)
            .recipient(&recipient)
            .outcome(&outcome)
            .exec(&mut tx)
            .await?;
        let state = match outcome.as_str() {
            "unavailable" | "no coverage" if d.attempts < 2 => "queued",
            "unavailable" | "no coverage" => "failed",
            "cancelled" => "cancelled",
            _ => "sent",
        };
        Dispatch::filter(Dispatch::fields().id().eq(d.id))
            .update()
            .state(state)
            .attempts(d.attempts + 1)
            .recipient(recipient)
            .due(if state == "queued" {
                now + SignedDuration::from_mins(1)
            } else {
                d.due
            })
            .exec(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub struct Project {
    pub workspace: i64,
    pub rebuild: bool,
}
impl define::Job for Project {
    type Inputs = Db<Analytics>;
    const NAME: &'static str = "beacon.project";
    async fn run(self, cx: &JobCx, _: Delivery, mut reports: Self::Inputs) -> Result<()> {
        let mut db = cx.db();
        let w = self.workspace;
        // Serialize snapshots on analytics only. Waiting for a report or losing
        // analytics connectivity must never hold the primary paging lock.
        let mut dest = reports.begin().await?;
        toasty::sql::query("SELECT 1 FROM pg_advisory_xact_lock($1)")
            .bind(w)
            .exec(&mut dest)
            .await?;
        let events = ReportEvent::filter(ReportEvent::fields().workspace().eq(w))
            .exec(&mut db)
            .await?;
        if self.rebuild {
            Projection::filter(Projection::fields().workspace().eq(w))
                .delete()
                .exec(&mut dest)
                .await?;
        }
        for e in events.iter().filter(|e| self.rebuild || !e.projected) {
            if Projection::filter(Projection::fields().id().eq(e.id))
                .first()
                .exec(&mut dest)
                .await?
                .is_none()
            {
                Projection::create()
                    .id(e.id)
                    .workspace(w)
                    .component(e.component)
                    .incident(e.incident)
                    .starts(e.starts)
                    .ends(e.ends)
                    .revision(e.revision)
                    .exec(&mut dest)
                    .await?;
            }
        }
        dest.commit().await?;
        // If this acknowledgement is lost, the projection ID check makes replay safe.
        let mut tx = db.begin().await?;
        let f = ReportEvent::fields();
        for e in events.iter().filter(|e| !e.projected) {
            ReportEvent::filter(f.workspace().eq(w))
                .filter(f.id().eq(e.id))
                .update()
                .projected(true)
                .exec(&mut tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

pub fn maintenance_state(m: &Maintenance, now: Timestamp) -> &'static str {
    if now < m.starts {
        "scheduled"
    } else if now < m.ends {
        "in progress"
    } else {
        "completed"
    }
}
pub struct Reconcile(Job<SendMessage>, Job<Project>);
impl define::Routine for Reconcile {
    type Inputs = (Job<SendMessage>, Job<Project>);
    const NAME: &'static str = "beacon.reconcile";
    const LEASE: Lease = Lease::Exclusive;
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::RunLatest);
    fn boot((send, project): Self::Inputs) -> Result<Self> {
        Ok(Self(send, project))
    }
    async fn tick(&self, _: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        tick.atomic(async |tx| {
            let now = tx.now_utc();
            for d in Dispatch::filter(Dispatch::fields().state().eq("queued"))
                .filter(Dispatch::fields().due().le(now))
                .exec(tx)
                .await?
            {
                self.0
                    .enqueue(
                        tx,
                        SendMessage {
                            workspace: d.workspace,
                            id: d.id,
                        },
                    )
                    .await?;
            }
            let pending = ReportEvent::filter(ReportEvent::fields().projected().eq(false))
                .select(ReportEvent::fields().workspace())
                .exec(tx)
                .await?;
            for workspace in pending
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
            {
                self.1
                    .enqueue(
                        tx,
                        Project {
                            workspace,
                            rebuild: false,
                        },
                    )
                    .await?;
            }
            for m in Maintenance::all().exec(tx).await? {
                let state = maintenance_state(&m, now);
                if state != m.state {
                    Maintenance::filter(Maintenance::fields().id().eq(m.id))
                        .filter(Maintenance::fields().starts().eq(m.starts))
                        .filter(Maintenance::fields().ends().eq(m.ends))
                        .update()
                        .state(state)
                        .exec(tx)
                        .await?;
                }
            }
            Ok(())
        })
        .await
    }
}

// Clip each interval before counting only the part after the covered prefix.
pub fn union_minutes(
    intervals: impl IntoIterator<Item = (Timestamp, Timestamp)>,
    from: Timestamp,
    to: Timestamp,
) -> i64 {
    let mut v = intervals.into_iter().collect::<Vec<_>>();
    v.sort_unstable();
    let mut cursor = from;
    let mut total = SignedDuration::ZERO;
    for (a, b) in v {
        let start = cursor.max(a);
        let end = b.min(to);
        if start < end {
            total += end.duration_since(start);
            cursor = end;
        }
    }
    total.as_secs() / 60
}
