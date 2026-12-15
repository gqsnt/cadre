use crate::{auth::*, models::*, work::*};
use cadre::{IdempotencyKey, case, match_case, prelude::*, verify_webhook_body};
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
    proof: Proof<'_, '_, DeclareIncident>,
    d: &Declaration,
    jobs: &Job<SendMessage>,
    reports: &Job<Project>,
) -> Result<i64> {
    let (tx, w, user) = proof.into_parts();
    let s = ServiceMap::filter(ServiceMap::fields().workspace().eq(w))
        .filter(ServiceMap::fields().id().eq(d.service))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(not_found)?;
    open(tx, &s, d, &user.name, jobs, reports).await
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

#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
pub enum Event {
    Internal(Internal),
    Customer(CustomerUpdate),
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Internal {
    Acknowledge,
    Assign,
    Identify,
    Monitor,
    Note,
    Preview,
    Severity,
}

cadre::action_cases! {
    #[derive(Clone, Copy, Deserialize)]
    pub enum CustomerUpdate {
        /// Publish an update and keep the incident open.
        #[serde(rename = "publish")]
        Publish,
        /// Close the incident, publishing a final message when required.
        #[serde(rename = "resolve")]
        Resolve,
    }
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
pub struct Details {
    pub revision: i64,
    pub text: String,
    value: Option<i64>,
}
impl Update {
    pub fn split(self) -> (Event, Details) {
        let Self {
            event,
            revision,
            text,
            value,
        } = self;
        (
            event,
            Details {
                revision,
                text,
                value,
            },
        )
    }
}
impl Details {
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

fn advance(i: &mut Incident, u: &Details) -> Result<String> {
    if i.resolved.is_some() || i.revision != u.revision {
        return Err(Conflict(
            "This incident changed or closed. Reload its timeline before trying again.",
        )
        .into());
    }
    let old_phase = i.phase.clone();
    i.revision += 1;
    Ok(old_phase)
}

pub(crate) async fn respond(
    grant: Proof<'_, '_, Internal>,
    u: Details,
    reports: &Job<Project>,
) -> Result<i64> {
    let event = grant.action();
    let (tx, mut i, user) = grant.into_parts();
    let user_id = user.id;
    let actor = &user.name;
    let now = tx.now_utc();
    let old_phase = advance(&mut i, &u)?;
    let text = u.text.trim();
    let detail = match event {
        Internal::Acknowledge => {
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
                .account(user_id)
                .at(now)
                .exec(tx)
                .await?;
            "Acknowledged · future pages stopped".to_string()
        }
        Internal::Assign => {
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
        Internal::Identify | Internal::Monitor => {
            i.phase = match (event, i.phase.as_str()) {
                (Internal::Identify, "Investigating") => "Identified",
                (Internal::Monitor, "Identified") => "Monitoring",
                _ => {
                    return Err(
                        Conflict("Identify the cause first, then move to monitoring.").into(),
                    );
                }
            }
            .to_owned();
            format!("Phase changed · {text}")
        }
        Internal::Note => {
            if text.is_empty() {
                return Err(bad_request("Enter a message or choose severity 1, 2 or 3.").into());
            }
            text.to_string()
        }
        Internal::Severity => {
            if u.value()? > 3 {
                return Err(bad_request("Enter a message or choose severity 1, 2 or 3.").into());
            }
            let severity = u.value()?;
            if (i.severity == 1) != (severity == 1) {
                report(tx, reports, &i, i.severity == 1).await?;
            }
            i.severity = severity;
            format!("Severity changed · SEV {}", i.severity)
        }
        Internal::Preview => return Err(bad_request("Preview cannot be persisted.").into()),
    };
    save(tx, i, actor, old_phase, detail, now).await
}

pub(crate) async fn communicate(
    grant: Proof<'_, '_, CustomerUpdate>,
    u: Details,
    jobs: &Job<SendMessage>,
    reports: &Job<Project>,
) -> Result<i64> {
    match_case! { grant as checked;
        CustomerUpdate::Publish => publish_update(checked, u, jobs).await,
        CustomerUpdate::Resolve => resolve(checked, u, jobs, reports).await,
    }
}

/// Publish a message and leave the incident open.
async fn publish_update(
    grant: case!(CustomerUpdate::Publish),
    u: Details,
    jobs: &Job<SendMessage>,
) -> Result<i64> {
    let (tx, mut i, user) = grant.into_parts();
    let actor = &user.name;
    let now = tx.now_utc();
    let old_phase = advance(&mut i, &u)?;
    let text = u.text.trim();
    if text.is_empty() {
        return Err(bad_request("Enter a message or choose severity 1, 2 or 3.").into());
    }
    publish(tx, jobs, &i, actor, text).await?;

    save(
        tx,
        i,
        actor,
        old_phase,
        "Customer update published".to_string(),
        now,
    )
    .await
}

/// Close the incident and send a final message when required.
async fn resolve(
    grant: case!(CustomerUpdate::Resolve),
    u: Details,
    jobs: &Job<SendMessage>,
    reports: &Job<Project>,
) -> Result<i64> {
    let (tx, mut i, user) = grant.into_parts();
    let actor = &user.name;
    let now = tx.now_utc();
    let old_phase = advance(&mut i, &u)?;
    let text = u.text.trim();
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

    save(
        tx,
        i,
        actor,
        old_phase,
        "Incident resolved".to_string(),
        now,
    )
    .await
}

async fn save(
    tx: &mut Tx<'_>,
    i: Incident,
    actor: &str,
    old_phase: String,
    detail: String,
    now: jiff::Timestamp,
) -> Result<i64> {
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
pub async fn list(cx: &Cx, _w: i64, (mut db, auth): (Db, Auth<Backend>)) -> Result<Json<Value>> {
    let workspace = auth.read(cx, Browse)?;
    let w = *workspace.tenant_id();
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
    let proof = auth.write(cx, &mut tx, DeclareIncident).await?;
    let user = proof.user().id;
    let binding = (w, user, &input);
    let request = &input;
    let id = proof
        .idempotent(key(cx, w, user)?, &binding, async move |grant| {
            declare(grant, request, &jobs, &reports).await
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
    (mut db, auth, _jobs, reports): CommandInputs,
    ValidatedJson(input): ValidatedJson<Ack>,
) -> Result<Json<Value>> {
    let mut tx = db.begin().await?;
    lock(&mut tx, w).await?;
    let i = incident(&mut tx, w, id).await?;
    let proof = auth.write(cx, &mut tx, Internal::Acknowledge.on(i)).await?;
    let user = proof.user().id;
    let u = Details {
        revision: input.revision,
        text: String::new(),
        value: None,
    };
    let revision = proof
        .idempotent(
            key(cx, w, user)?,
            &(w, user, id, u.revision),
            async move |grant| respond(grant, u, &reports).await,
        )
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"incident":id,"revision":revision})))
}
