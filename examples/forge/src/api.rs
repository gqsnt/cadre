use crate::{auth::*, domain::*, models::*};
use cadre::{IdempotencyKey, Secret, WebhookVerifier, prelude::*, verify_webhook_body};
use garde::Validate;
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use topcoat::router::{
    Body,
    content::Json,
    error::{bad_request, not_found},
};

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Page {
    #[garde(range(min = 1))]
    before: Option<i64>,
}
pub async fn list(
    cx: &Cx,
    (org, id): (OrgId, ProjectId),
    (mut db, auth): Session,
) -> Result<Json<Value>> {
    let query = Validated::<Page>::from_query(cx)?;
    let p = Project::filter_by_id(id)
        .first()
        .exec(&mut db)
        .await?
        .filter(|p| p.org == org)
        .ok_or_else(not_found)?;
    let record = AccessRecord::load(&mut db, p, auth.user(cx)?.id).await?;
    let proof = auth.read(cx, &record)?;
    releases(proof, &mut db, query).await
}
async fn releases(
    project: Proof<'_, '_, Browse>,
    db: &mut Db,
    query: Validated<Page>,
) -> Result<Json<Value>> {
    let id = project.resource().project.id;
    let f = Release::fields();
    let mut releases = vec![];
    for r in Release::filter(f.project().eq(id))
        .filter(f.id().lt(ReleaseId::new(query.before.unwrap_or(i64::MAX))?))
        .order_by(f.id().desc())
        .limit(50)
        .exec(&mut *db)
        .await?
    {
        let v = head(&mut *db, &r).await?;
        releases.push(json!({"id":r.id,"status":r.status,"revision":r.revision,"version":v.version,"commit":v.digest,"target":v.target,"notes":v.notes}));
    }
    Ok(Json(json!({"releases":releases})))
}

pub async fn draft(
    cx: &Cx,
    (org, id): (OrgId, ProjectId),
    (mut db, auth): Session,
    ValidatedJson(input): ValidatedJson<Draft>,
) -> Result<(StatusCode, Json<Value>)> {
    let input = input.into_inner();
    if let Some(msg) = input.invalid() {
        return Err(bad_request(msg).into());
    }
    let raw = cx.idempotency_key()?;
    let mut tx = db.begin().await?;
    let record = writer(&mut tx, org, id, auth.user(cx)?.id).await?;
    let proof = auth.write(cx, &mut tx, CreateDraft.on(record)).await?;
    let binding = (org, id, proof.user().id);
    let key = IdempotencyKey::new(hex::encode(Sha256::digest(serde_json::to_vec(&(
        binding,
        raw.as_str(),
    ))?)))?;
    let payload = &input;
    let release = proof
        .idempotent(key, &(binding, payload), async move |grant| {
            create(grant, payload).await
        })
        .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"id":release,"revision":1,"status":"draft"})),
    ))
}

#[derive(Deserialize)]
pub struct RepositoryConfig {
    webhook_secret: Secret<String>,
}
impl define::Config for RepositoryConfig {
    const PATH: &'static str = "services.repository";
}
#[derive(Clone)]
pub struct Repository(WebhookVerifier);
impl define::Service for Repository {
    type Inputs = Config<RepositoryConfig>;
    fn boot(config: Self::Inputs) -> Result<Self> {
        Ok(Self(WebhookVerifier::new(
            config.into_inner().webhook_secret.into_inner().into_bytes(),
        )?))
    }
}
impl Repository {
    pub fn verifier(&self) -> WebhookVerifier {
        self.0.clone()
    }
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct Event {
    #[garde(skip)]
    project: ProjectId,
    #[garde(range(min = 1))]
    run_id: i64,
    #[garde(range(min = 1))]
    attempt: i64,
    #[garde(range(min = 1))]
    sequence: i64,
    #[garde(length(min = 7, max = 64))]
    commit: String,
    #[garde(length(min = 1, max = 12))]
    result: String,
}
pub async fn builds(cx: &Cx, mut db: Db, body: Body) -> Result<Json<Value>> {
    let verified = verify_webhook_body(cx, body, now_utc(cx)?).await?;
    let e: Event =
        serde_json::from_slice(&verified.body).map_err(|_| bad_request("Malformed build event"))?;
    let e = Validated::check(e)?.into_inner();
    if !digest_ok(&e.commit) || !matches!(e.result.as_str(), "running" | "success" | "failure") {
        return Err(bad_request("Invalid commit or result").into());
    }
    let mut tx = db.begin().await?;
    let project = lock(&mut tx, e.project).await?;
    if !project.connected {
        return Err(Conflict("Build integration disabled.").into());
    }
    let f = Observation::fields();
    if Observation::filter(f.project().eq(e.project))
        .filter(f.run_id().eq(e.run_id))
        .first()
        .exec(&mut tx)
        .await?
        .is_some_and(|b| b.digest != e.commit)
    {
        return Err(Conflict("Run already bound to another commit.").into());
    }
    if let Some(old) = Observation::filter_by_project_and_run_id_and_attempt_and_sequence(
        e.project, e.run_id, e.attempt, e.sequence,
    )
    .first()
    .exec(&mut tx)
    .await?
    {
        if old.result != e.result {
            return Err(Conflict("Sequence already used for a different build result.").into());
        }
    } else {
        Observation::create()
            .project(e.project)
            .run_id(e.run_id)
            .attempt(e.attempt)
            .sequence(e.sequence)
            .digest(e.commit)
            .result(e.result)
            .received_at(tx.now_utc())
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"status":"recorded"})))
}
