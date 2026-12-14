use crate::{auth::*, models::*, payments::*, sales::*, work::*};
use cadre::{CredentialGrant, prelude::*, verify_webhook_body};
use garde::Validate;
use serde_json::{Value, json};
use topcoat::router::{Body, content::Json};

fn caller(cx: &Cx, auth: &Session) -> Result<String> {
    let CredentialGrant::Bearer(p) = auth.grant(cx)? else {
        return Err(refused());
    };
    Ok(format!("partner/{}/{}", auth.user(cx)?.id, p.client))
}
pub async fn availability(
    cx: &Cx,
    (org, id): (OrgId, i64),
    (mut db, auth): (Db, Session),
) -> Result<Json<Value>> {
    auth.authorize_tenant_read(cx, Inspect)?;
    let e = event(&mut db, id).await?;
    if e.org_id != org || e.state == "draft" {
        return Err(missing());
    }
    let now = now_utc(cx)?;
    let rows = inventory(&mut db, id, now)
        .await?
        .into_iter()
        .map(|(c, left)| json!({"name":c.name,"amount":c.amount,"remaining":left}))
        .collect::<Vec<_>>();
    Ok(Json(
        json!({"event":id,"open":e.open(now),"currency":"EUR","categories":rows}),
    ))
}
pub async fn allocate(
    cx: &Cx,
    (org, id): (OrgId, i64),
    (mut db, auth): (Db, Session),
    cart: ValidatedJson<Cart>,
) -> Result<Json<Value>> {
    let mut tx = db.begin().await?;
    let show = lock_event(&mut tx, id).await?;
    if show.org_id != org {
        return Err(missing());
    }
    let proof = auth.authorize_in_tx(cx, &mut tx, Manage, &show).await?;
    let client = caller(cx, &auth)?;
    let key = cx.idempotency_key()?;
    let h = reserve(
        &mut tx,
        proof.resource(),
        proof.user().id,
        &client,
        key.as_str(),
        &cart.into_inner(),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(
        json!({"hold":h.id,"until":h.until.to_string(),"amount":h.amount,"currency":"EUR"}),
    ))
}
pub async fn status(
    cx: &Cx,
    (org, id): (OrgId, i64),
    (mut db, auth): (Db, Session),
) -> Result<Json<Value>> {
    auth.authorize_tenant_read(cx, Inspect)?;
    let h = hold(&mut db, id).await?;
    let show = event(&mut db, h.event_id).await?;
    if h.caller != caller(cx, &auth)? || show.org_id != org {
        return Err(missing());
    }
    let order = Order::filter(Order::fields().hold_id().eq(id))
        .first()
        .exec(&mut db)
        .await?;
    let now = now_utc(cx)?;
    let state = if h.state == "held" && (now >= h.until || !show.open(now)) {
        "expired"
    } else {
        &h.state
    };
    Ok(Json(
        json!({"hold":id,"order":order.as_ref().map(|o|o.id),"issued":order.is_some_and(|o|o.issued),"state":state,"amount":h.amount,"currency":"EUR"}),
    ))
}
pub async fn hook(cx: &Cx, (mut db, jobs): (Db, Job<Work>), body: Body) -> Result<Json<Value>> {
    let now = now_utc(cx)?;
    let verified = verify_webhook_body(cx, body, now).await?;
    let invalid = || Problem::bad_request("invalid_payment", "Expected a valid payment event.");
    let payload: Capture = serde_json::from_slice(&verified.body).map_err(|_| invalid())?;
    payload.validate().map_err(|_| invalid())?;
    if !payload
        .reference
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        || !payload.currency.bytes().all(|c| c.is_ascii_uppercase())
    {
        return Err(invalid().into());
    }
    let mut tx = db.begin().await?;
    let outcome = receive(&mut tx, &jobs, &payload, now).await?;
    tx.commit().await?;
    Ok(Json(json!({"outcome":outcome})))
}
