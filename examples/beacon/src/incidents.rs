use crate::{auth::*, models::*, work::*};
use cadre::{IdempotencyKey, prelude::*, verify_webhook_body};
use garde::Validate;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use topcoat::router::{
    Body,
    content::Json,
    error::{bad_request, not_found},
};

#[derive(Debug)]
pub struct Conflict(pub &'static str);
impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Conflict {}
impl IntoProblem for Conflict {
    fn into_problem(&self) -> Problem {
        Problem::conflict("incident_conflict", self.0)
    }
}

pub type CommandInputs = (Db, Auth<Backend>, Job<SendMessage>, Job<Project>);
#[derive(Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    #[garde(range(min = 1))]
    pub service: i64,
    #[garde(length(min = 1, max = 120))]
    pub title: String,
    #[garde(length(min = 1, max = 96))]
    pub fingerprint: String,
    #[garde(range(min = 1, max = 3))]
    pub severity: i64,
}
flash_fields!(Declaration{service=>SERVICE=Some(service.to_string()),title=>TITLE,fingerprint=>FINGERPRINT,severity=>SEVERITY=Some(severity.to_string())});
pub async fn incident(tx: &mut dyn toasty::Executor, w: i64, id: i64) -> Result<Incident> {
    Incident::filter(Incident::fields().workspace().eq(w))
        .filter(Incident::fields().id().eq(id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(|| not_found().into())
}
// A transition into SEV 1 starts a distinct interval. Closing snapshots retain
// its exact start, so subsequent severity changes cannot overwrite history.
async fn report(tx: &mut Tx<'_>, jobs: &Job<Project>, i: &Incident, closing: bool) -> Result<()> {
    let now = tx.now_utc();
    let starts = if closing {
        let f = ReportEvent::fields();
        ReportEvent::filter(f.workspace().eq(i.workspace))
            .filter(f.incident().eq(i.id))
            .order_by(f.revision().desc())
            .first()
            .exec(tx)
            .await?
            .ok_or_else(|| Error::msg("Missing start of outage"))?
            .starts
    } else if i.revision == 1 {
        i.opened
    } else {
        now
    };
    ReportEvent::create()
        .workspace(i.workspace)
        .component(i.component)
        .incident(i.id)
        .revision(i.revision)
        .starts(starts)
        .ends(closing.then_some(i.resolved.unwrap_or(now)))
        .projected(false)
        .exec(tx)
        .await?;
    jobs.enqueue(
        tx,
        Project {
            workspace: i.workspace,
            rebuild: false,
        },
    )
    .await?;
    Ok(())
}

pub async fn declare(
    tx: &mut Tx<'_>,
    proof: TenantProof<'_, Change>,
    d: &Declaration,
    jobs: &Job<SendMessage>,
    reports: &Job<Project>,
) -> Result<i64> {
    let s = ServiceMap::filter(ServiceMap::fields().workspace().eq(*proof.tenant_id()))
        .filter(ServiceMap::fields().id().eq(d.service))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;
    open(tx, &s, d, &proof.user().name, jobs, reports).await
}
async fn open(
    tx: &mut Tx<'_>,
    s: &ServiceMap,
    d: &Declaration,
    actor: &str,
    jobs: &Job<SendMessage>,
    reports: &Job<Project>,
) -> Result<i64> {
    if d.title.trim().is_empty() || d.fingerprint.trim().is_empty() {
        return Err(bad_request("Enter a title and a fingerprint").into());
    }
    let f = Incident::fields();
    if let Some(i) = Incident::filter(f.workspace().eq(s.workspace))
        .filter(f.service().eq(s.id))
        .filter(f.fingerprint().eq(d.fingerprint.trim()))
        .filter(f.resolved().is_none())
        .first()
        .exec(tx)
        .await?
    {
        return Ok(i.id);
    }
    let t = Team::filter(Team::fields().workspace().eq(s.workspace))
        .filter(Team::fields().id().eq(s.team))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;
    let now = tx.now_utc();
    let i = Incident::create()
        .workspace(s.workspace)
        .service(s.id)
        .team(t.id)
        .component(s.component)
        .fingerprint(d.fingerprint.trim())
        .title(d.title.trim())
        .phase("Investigating")
        .severity(d.severity)
        .opened(now)
        .due(now + SignedDuration::from_mins(t.delay))
        .revision(1)
        .exec(tx)
        .await?;
    Entry::create()
        .workspace(s.workspace)
        .incident(i.id)
        .actor(actor)
        .at(now)
        .previous("New")
        .phase(&i.phase)
        .revision(1)
        .detail(format!("Declared · SEV {}", d.severity))
        .exec(tx)
        .await?;
    for kind in ["primary", "secondary"] {
        queue(
            tx,
            jobs,
            &i,
            Message {
                kind,
                recipient: "",
                body: &i.title,
                subscription: None,
                operation: format!("page:{}:{kind}", i.id),
            },
        )
        .await?;
    }
    if i.severity == 1 {
        report(tx, reports, &i, false).await?;
    }
    Ok(i.id)
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Acknowledge,
    Assign,
    Identify,
    Monitor,
    Note,
    Preview,
    Publish,
    Severity,
    Resolve,
}

#[derive(Deserialize, Validate)]
pub struct Update {
    #[garde(skip)]
    pub event: Event,
    #[garde(range(min = 1))]
    pub revision: i64,
    #[garde(length(max = 800))]
    #[serde(default)]
    pub text: String,
    #[garde(range(min = 1))]
    pub value: Option<i64>,
}
impl Update {
    pub fn permission(&self) -> Respond {
        match self.event {
            Event::Publish | Event::Resolve | Event::Severity | Event::Preview => Respond::Command,
            Event::Acknowledge => Respond::Acknowledge,
            _ => Respond::Coordinate,
        }
    }
    fn value(&self) -> Result<i64> {
        self.value
            .ok_or_else(|| bad_request("Select a value").into())
    }
}

async fn publish(
    tx: &mut Tx<'_>,
    jobs: &Job<SendMessage>,
    i: &Incident,
    actor: &str,
    text: &str,
) -> Result<()> {
    let p = Publication::create()
        .workspace(i.workspace)
        .component(i.component)
        .incident(i.id)
        .actor(actor)
        .at(tx.now_utc())
        .summary(text)
        .impact(if i.resolved.is_some() { 0 } else { i.severity })
        .phase(&i.phase)
        .revision(i.revision)
        .exec(tx)
        .await?;
    let dest = Destination::filter(Destination::fields().workspace().eq(i.workspace))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;
    queue(
        tx,
        jobs,
        i,
        Message {
            kind: "webhook",
            recipient: &dest.channel,
            body: text,
            subscription: None,
            operation: format!("update:{}", p.id),
        },
    )
    .await?;
    let f = Subscription::fields();
    for sub in Subscription::filter(f.workspace().eq(i.workspace))
        .filter(f.component().eq(i.component))
        .filter(f.active().eq(true))
        .filter(f.confirmed().eq(true))
        .exec(tx)
        .await?
    {
        queue(
            tx,
            jobs,
            i,
            Message {
                kind: "email",
                recipient: &sub.email,
                body: text,
                subscription: Some(sub.id),
                operation: format!("mail:{}:{}", p.id, sub.id),
            },
        )
        .await?;
    }
    Ok(())
}

pub async fn respond(
    tx: &mut Tx<'_>,
    proof: Proof<'_, Respond>,
    u: &Update,
    jobs: &Job<SendMessage>,
    reports: &Job<Project>,
) -> Result<i64> {
    let mut i = proof.resource().clone();
    let actor = &proof.user().name;
    if i.resolved.is_some() || i.revision != u.revision {
        return Err(Conflict(
            "This incident changed or closed. Reload its timeline before trying again.",
        )
        .into());
    }
    let now = tx.now_utc();
    let old_phase = i.phase.clone();
    i.revision += 1;
    let text = u.text.trim();
    let detail = match u.event {
        Event::Acknowledge => {
            if Acknowledgement::filter(Acknowledgement::fields().incident().eq(i.id))
                .first()
                .exec(tx)
                .await?
                .is_some()
            {
                return Err(Conflict("Already acknowledged. Refresh the timeline.").into());
            }
            Acknowledgement::create()
                .workspace(i.workspace)
                .incident(i.id)
                .account(proof.user().id)
                .at(now)
                .exec(tx)
                .await?;
            "Acknowledged · future pages stopped".to_string()
        }
        Event::Assign => {
            let account = u.value()?;
            member(tx, i.workspace, account)
                .await?
                .ok_or_else(not_found)?;
            let target = Account::filter(Account::fields().id().eq(account))
                .first()
                .exec(tx)
                .await?
                .ok_or_else(not_found)?;
            i.commander = Some(target.id);
            format!("Commander assigned · {}", target.name)
        }
        Event::Identify | Event::Monitor => {
            i.phase = match (u.event, i.phase.as_str()) {
                (Event::Identify, "Investigating") => "Identified",
                (Event::Monitor, "Identified") => "Monitoring",
                _ => {
                    return Err(
                        Conflict("Identify the cause first, then move to monitoring.").into(),
                    );
                }
            }
            .to_owned();
            format!("Phase changed · {text}")
        }
        Event::Note if !text.is_empty() => text.to_string(),
        Event::Severity if u.value()? <= 3 => {
            let severity = u.value()?;
            if (i.severity == 1) != (severity == 1) {
                report(tx, reports, &i, i.severity == 1).await?;
            }
            i.severity = severity;
            format!("Severity changed · SEV {}", i.severity)
        }
        Event::Publish if !text.is_empty() => {
            publish(tx, jobs, &i, actor, text).await?;
            "Customer update published".to_string()
        }
        Event::Resolve => {
            i.phase = "Resolved".into();
            i.resolved = Some(now);
            if !text.is_empty() {
                publish(tx, jobs, &i, actor, text).await?
            } else if Publication::filter(Publication::fields().incident().eq(i.id))
                .first()
                .exec(tx)
                .await?
                .is_some()
            {
                return Err(Conflict(
                    "Add a customer resolution message to close this published incident.",
                )
                .into());
            }
            if i.severity == 1 {
                report(tx, reports, &i, true).await?;
            }
            "Incident resolved".to_string()
        }
        _ => return Err(bad_request("Enter a message or choose severity 1, 2 or 3.").into()),
    };
    Incident::filter(Incident::fields().id().eq(i.id))
        .filter(Incident::fields().workspace().eq(i.workspace))
        .update()
        .phase(&i.phase)
        .commander(i.commander)
        .severity(i.severity)
        .resolved(i.resolved)
        .revision(i.revision)
        .exec(tx)
        .await?;
    Entry::create()
        .workspace(i.workspace)
        .incident(i.id)
        .actor(actor)
        .at(now)
        .previous(old_phase)
        .phase(&i.phase)
        .revision(i.revision)
        .detail(detail)
        .exec(tx)
        .await?;
    Ok(i.revision)
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct Inbound {
    #[garde(length(min = 1, max = 80))]
    integration: String,
    #[garde(length(min = 1, max = 100))]
    event: String,
    #[garde(length(min = 1, max = 96))]
    fingerprint: String,
    #[garde(range(min = 1))]
    sequence: i64,
    #[garde(length(min = 1, max = 120))]
    title: String,
    #[garde(range(min = 1, max = 3))]
    severity: i64,
}
pub async fn signal(
    cx: &Cx,
    (mut db, jobs, reports): (Db, Job<SendMessage>, Job<Project>),
    body: Body,
) -> Result<Json<Value>> {
    let raw = verify_webhook_body(cx, body, now_utc(cx)?).await?;
    let input = Validated::<Inbound>::check(
        serde_json::from_slice(&raw.body).map_err(|_| bad_request("Invalid signal"))?,
    )?
    .into_inner();
    let s = ServiceMap::filter(ServiceMap::fields().integration().eq(&input.integration))
        .first()
        .exec(&mut db)
        .await?
        .ok_or_else(not_found)?;
    let mut tx = db.begin().await?;
    lock(&mut tx, s.workspace).await?;
    let f = Signal::fields();
    if let Some(sig) = Signal::filter(f.integration().eq(&input.integration))
        .filter(f.event().eq(&input.event))
        .first()
        .exec(&mut tx)
        .await?
    {
        return Ok(Json(json!({"incident":sig.episode,"duplicate":true})));
    }
    let fp = input.fingerprint.trim();
    let older = Signal::filter(f.integration().eq(&input.integration))
        .filter(f.fingerprint().eq(fp))
        .filter(f.sequence().ge(input.sequence))
        .first()
        .exec(&mut tx)
        .await?
        .is_some();
    let episode = if older {
        None
    } else {
        let service = ServiceMap::filter(ServiceMap::fields().id().eq(s.id))
            .filter(ServiceMap::fields().workspace().eq(s.workspace))
            .first()
            .exec(&mut tx)
            .await?
            .ok_or_else(not_found)?;
        let d = Declaration {
            service: s.id,
            title: input.title,
            fingerprint: fp.to_string(),
            severity: input.severity,
        };
        Some(open(&mut tx, &service, &d, "Monitor", &jobs, &reports).await?)
    };
    Signal::create()
        .integration(input.integration)
        .event(input.event)
        .fingerprint(fp)
        .sequence(input.sequence)
        .episode(episode)
        .at(tx.now_utc())
        .exec(&mut tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"incident":episode,"ignored":older})))
}

fn key(cx: &Cx, w: i64, user: i64) -> Result<IdempotencyKey> {
    let raw = cx.idempotency_key()?;
    IdempotencyKey::new(hex::encode(Sha256::digest(format!(
        "{w}:{user}:{}",
        raw.as_str()
    ))))
}
pub async fn list(cx: &Cx, w: i64, (mut db, auth): (Db, Auth<Backend>)) -> Result<Json<Value>> {
    auth.authorize_tenant_read(cx, Browse)?;
    let rows = Incident::filter(Incident::fields().workspace().eq(w))
        .order_by(Incident::fields().id().desc())
        .limit(100)
        .exec(&mut db)
        .await?;
    Ok(Json(
        json!({"incidents":rows.iter().map(|i|json!({"id":i.id,"title":i.title,"phase":i.phase,"revision":i.revision,"severity":i.severity,"commander":i.commander,"service":i.service})).collect::<Vec<_>>()}),
    ))
}
pub async fn api_declare(
    cx: &Cx,
    w: i64,
    (mut db, auth, jobs, reports): CommandInputs,
    ValidatedJson(input): ValidatedJson<Declaration>,
) -> Result<Json<Value>> {
    let input = input.into_inner();
    let mut tx = db.begin().await?;
    lock(&mut tx, w).await?;
    let proof = auth
        .authorize_tenant_in_tx(cx, &mut tx, Change::Declare)
        .await?;
    let user = proof.user().id;
    let binding = (w, user, &input);
    let request = &input;
    let id = tx
        .idempotent(cx, key(cx, w, user)?, &binding, async move |tx| {
            declare(tx, proof, request, &jobs, &reports).await
        })
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"incident":id})))
}

#[derive(Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Ack {
    #[garde(range(min = 1))]
    revision: i64,
}
pub async fn api_ack(
    cx: &Cx,
    (w, id): (i64, i64),
    (mut db, auth, jobs, reports): CommandInputs,
    ValidatedJson(input): ValidatedJson<Ack>,
) -> Result<Json<Value>> {
    let mut tx = db.begin().await?;
    lock(&mut tx, w).await?;
    let i = incident(&mut tx, w, id).await?;
    let proof = auth
        .authorize_in_tx(cx, &mut tx, Respond::Acknowledge, &i)
        .await?;
    let user = proof.user().id;
    let u = Update {
        revision: input.revision,
        event: Event::Acknowledge,
        text: String::new(),
        value: None,
    };
    let revision = tx
        .idempotent(
            cx,
            key(cx, w, user)?,
            &(w, user, id, u.revision),
            async move |tx| respond(tx, proof, &u, &jobs, &reports).await,
        )
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"incident":id,"revision":revision})))
}
