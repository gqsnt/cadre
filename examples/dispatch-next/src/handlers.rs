use crate::{auth::RefundAccess, domain::*, jobs::*, *};
use DispatchError::Conflict;
use cadre::{
    ActorId, BearerLabel, FlashPayload, IdempotencyKey,
    auth::{BearerHash, LoginOptions, PasswordHashError, VerifyOutcome},
    prelude::*,
    verify_webhook_body,
};
use garde::Validate;
use http::{StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use topcoat::router::{
    Body,
    content::Json,
    error::{SeeOther, bad_request, not_found},
    request::headers,
};

pub type SessionInputs = (Db, Auth<DispatchAuth>);
type Draft = (Db, Auth<DispatchAuth>, Service<FraudScorer>);
type Labels = (Db, Auth<DispatchAuth>, Job<Buy>);
type Money = (Db, Auth<DispatchAuth>, Job<Payment>);
type Refunds = (Db, Auth<DispatchAuth>, Job<IssueRefund>);
#[derive(Deserialize, Validate)]
pub struct LoginForm {
    #[garde(email)]
    email: String,
    #[garde(length(min = 1, max = 200))]
    password: String,
    #[garde(length(max = 2048))]
    next: Option<String>,
}
pub async fn login_submit(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): SessionInputs,
    ValidatedForm(input): ValidatedForm<LoginForm>,
) -> Result<SeeOther> {
    let input = input.into_inner();

    let user = Account::filter(Account::fields().email().eq(input.email))
        .first()
        .exec(&mut db)
        .await?
        .filter(|user| user.disabled_at.is_none());
    let outcome = cx
        .password_hasher()?
        .verify_password(
            &input.password,
            user.as_ref().map(|user| user.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let VerifyOutcome::Valid { .. } = outcome else {
        return Err(DispatchError::InvalidCredentials.into());
    };
    let verified = user.ok_or(DispatchError::InvalidCredentials)?;
    let user_agent: String = headers(cx)
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("unknown")
        .chars()
        .take(200)
        .collect();
    let meta = DeviceSessionMeta {
        device_fingerprint: BearerHash::from_raw(&user_agent).to_hex(),
        user_agent,
    };

    let mut tx = db.begin().await?;
    let user = Account::filter(Account::fields().id().eq(verified.id))
        .filter(Account::fields().password_hash().eq(verified.password_hash))
        .first()
        .exec(&mut tx)
        .await?
        .filter(|user| user.disabled_at.is_none())
        .ok_or(DispatchError::InvalidCredentials)?;
    let membership = Membership::filter(Membership::fields().account_id().eq(user.id))
        .order_by(Membership::fields().id().asc())
        .first()
        .exec(&mut tx)
        .await?;
    let fallback = match membership {
        Some(membership) => routes.orders.url(membership.tenant_id)?,
        None => routes.login.url_static(),
    };
    let redirect = cx.safe_redirect(input.next.as_deref(), &fallback);
    let cookie = auth
        .login_in_tx_with(cx, &mut tx, &user, LoginOptions::with_meta(meta))
        .await?;
    tx.commit_and(cookie).await?;
    Ok(redirect.into_see_other())
}

pub async fn logout(cx: &Cx, routes: AppRoutes, (mut db, auth): SessionInputs) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let cookie = auth.logout_in_tx(cx, &mut tx).await?;
    tx.commit_and(cookie).await?;
    Ok(routes.login.url_static().see_other())
}

async fn saved(cx: &Cx, target: RouteUrl<Get>, message: &str) -> Result<SeeOther> {
    Flash::put_redirect(cx, target, FlashPayload::message(message.to_owned())).await
}
pub async fn create(
    cx: &Cx,
    t: TenantId,
    r: AppRoutes,
    d: Draft,
    input: cadre::forms::FlashForm<Parcel>,
) -> Result<SeeOther> {
    save_form(cx, t, r, d, input, None).await
}
pub async fn edit(
    cx: &Cx,
    (t, id, revision): (TenantId, OrderId, i64),
    r: AppRoutes,
    d: Draft,
    input: cadre::forms::FlashForm<Parcel>,
) -> Result<SeeOther> {
    save_form(cx, t, r, d, input, Some((id, revision))).await
}
async fn save_form(
    cx: &Cx,
    t: TenantId,
    r: AppRoutes,
    (mut db, auth, fraud): Draft,
    input: cadre::forms::FlashForm<Parcel>,
    edit: Option<(OrderId, i64)>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    lock(&mut tx, t).await?;
    let proof = auth.write(cx, &mut tx, TenantScope).await?;
    let target = match edit {
        Some((id, _)) => r.detail.url((t, id))?,
        None => r.orders.url(t)?,
    };
    let input = match input.validate() {
        Ok(input) => input.into_inner(),
        Err(invalid) => {
            tx.rollback().await?;
            return Flash::redirect_invalid(cx, target, invalid).await;
        }
    };
    let result = save(proof, &fraud, &input, edit).await;
    match result {
        Ok(offer) => {
            tx.commit().await?;
            saved(
                cx,
                r.detail.url((t, offer.order_id))?,
                "Rates are valid for 15 minutes.",
            )
            .await
        }
        Err(err) if err.downcast_ref::<DispatchError>().is_some() => {
            tx.rollback().await?;
            Flash::redirect_field_error(cx, target, &input, Parcel::REFERENCE, err.to_string())
                .await
        }
        Err(err) => Err(err),
    }
}

#[derive(Validate, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    #[garde(skip)]
    quote_id: QuoteId,
}
pub async fn buy(
    cx: &Cx,
    (t, id): (TenantId, OrderId),
    r: AppRoutes,
    (mut db, auth, jobs): Labels,
    ValidatedForm(choice): ValidatedForm<Choice>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let tenant = lock(&mut tx, t).await?;
    let proof = auth.write(cx, &mut tx, TenantScope).await?;
    purchase(proof, &tenant, id, choice.into_inner().quote_id, jobs).await?;
    tx.commit().await?;
    saved(
        cx,
        r.detail.url((t, id))?,
        "Label requested. Refresh for the carrier response.",
    )
    .await
}

pub async fn pickup(
    cx: &Cx,
    (t, id): (TenantId, ShipmentId),
    r: AppRoutes,
    (mut db, auth): SessionInputs,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    lock(&mut tx, t).await?;
    let s = Shipment::in_tenant(t, id)
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let shipment = auth.write(cx, &mut tx, s).await?;
    book_pickup(shipment).await?;
    tx.commit().await?;
    saved(
        cx,
        r.label.url((t, id))?,
        "Pickup booked with local carrier.",
    )
    .await
}
async fn book_pickup(grant: Proof<'_, '_, OperateShipment>) -> Result<()> {
    let (tx, s, actor) = grant.into_parts();
    let (t, id) = (s.tenant_id, s.id);
    if s.status != ShipmentStatus::Labeled
        || Pickup::filter(Pickup::fields().shipment_id().eq(id))
            .first()
            .exec(&mut *tx)
            .await?
            .is_some()
    {
        return Err(Conflict("Pickup already booked or shipment no longer eligible.").into());
    }
    Pickup::create()
        .tenant_id(t)
        .shipment_id(id)
        .booked_at(tx.now_utc())
        .exec(&mut *tx)
        .await?;
    audit(
        &mut *tx,
        t,
        format!("Account {} booked collection for {id}", actor.id),
    )
    .await
}
#[derive(Validate, Deserialize)]
pub struct Stage {
    #[garde(skip)]
    stage: ShipmentStatus,
}
pub async fn advance(
    cx: &Cx,
    (t, id): (TenantId, ShipmentId),
    r: AppRoutes,
    (mut db, auth): SessionInputs,
    ValidatedForm(input): ValidatedForm<Stage>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    lock(&mut tx, t).await?;
    let s = Shipment::in_tenant(t, id)
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let proof = auth.write(cx, &mut tx, OperateShipment.on(s)).await?;
    advance_shipment(proof, input.into_inner().stage).await?;
    tx.commit().await?;
    saved(cx, r.label.url((t, id))?, "Carrier observation recorded.").await
}

async fn advance_shipment(
    proof: Proof<'_, '_, OperateShipment>,
    stage: ShipmentStatus,
) -> Result<()> {
    let (tx, mut s, _) = proof.into_parts();
    let (t, id) = (s.tenant_id, s.id);
    if Pickup::filter(Pickup::fields().shipment_id().eq(id))
        .filter(Pickup::fields().tenant_id().eq(t))
        .first()
        .exec(tx)
        .await?
        .is_none()
        || stage == ShipmentStatus::Cancelled
        || stage == ShipmentStatus::Labeled
    {
        return Err(Conflict("Book a pickup before advancing tracking.").into());
    }
    observe(tx, &mut s, &format!("sim-{id}-{stage:?}"), stage).await
}

pub async fn cancel(
    cx: &Cx,
    (t, id): (TenantId, ShipmentId),
    r: AppRoutes,
    (mut db, auth, pay): Money,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let tenant = lock(&mut tx, t).await?;
    let s = Shipment::in_tenant(t, id)
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    auth.authorize_in_tx(cx, &mut tx, OperateShipment, &s)
        .await?;
    if s.status != ShipmentStatus::Labeled {
        return Err(Conflict("Only an uncollected label can be voided.").into());
    }
    let approval = auth.write(cx, &mut tx, CancelShipmentAction.on(s)).await?;
    cancel_label(approval, &tenant, &pay).await?;
    tx.commit().await?;
    saved(
        cx,
        r.label.url((t, id))?,
        "Carrier confirmed void. Captured funds will be returned.",
    )
    .await
}
async fn cancel_label(
    approval: Proof<'_, '_, CancelShipmentAction>,
    tenant: &Tenant,
    pay: &Job<Payment>,
) -> Result<()> {
    let (tx, mut s, _) = approval.into_parts();
    if s.tenant_id != tenant.id {
        return Err(not_found().into());
    }
    let (t, id) = (s.tenant_id, s.id);
    let key = format!("void-{t}-{id}");
    ProviderReceipt::create()
        .tenant_id(t)
        .operation(&key)
        .accepted_at(tx.now_utc())
        .exec(&mut *tx)
        .await?;
    observe(tx, &mut s, &key, ShipmentStatus::Cancelled).await?;
    let inv = Invoice::filter(Invoice::fields().tenant_id().eq(t))
        .filter(Invoice::fields().shipment_id().eq(id))
        .first()
        .exec(&mut *tx)
        .await?
        .ok_or_else(not_found)?;
    stop_if_unaccepted(tx, &inv).await?;
    void_credit(tx, tenant, &inv, pay).await
}
pub async fn capture(
    cx: &Cx,
    (t, id): (TenantId, InvoiceId),
    r: AppRoutes,
    (mut db, auth, jobs): Money,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let tenant = lock(&mut tx, t).await?;
    auth.authorize_tenant_in_tx(cx, &mut tx, Reconcile).await?;
    let inv = Invoice::in_tenant(t, id)
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    if Shipment::in_tenant(t, inv.shipment_id)
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?
        .status
        == ShipmentStatus::Cancelled
    {
        return Err(Conflict("This label was cancelled. No charge is due.").into());
    }
    charge(&mut tx, &tenant, &inv, &jobs).await?;
    tx.commit().await?;
    saved(cx, r.invoices.url(t)?, "Charge submitted.").await
}
#[derive(Validate, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Credit {
    #[garde(range(min = 1, max = 1000000))]
    amount_cents: i64,
    #[garde(length(min = 1, max = 160))]
    reason: String,
}
#[derive(Deserialize, Validate)]
pub struct BrowserCredit {
    #[garde(range(min = 1, max = 1000000))]
    amount_cents: i64,
    #[garde(length(min = 1, max = 160))]
    reason: String,
    #[garde(length(min = 32, max = 32))]
    request: String,
}
pub async fn refund(
    cx: &Cx,
    ids: (TenantId, InvoiceId),
    r: AppRoutes,
    d: Refunds,
    ValidatedForm(input): ValidatedForm<BrowserCredit>,
) -> Result<SeeOther> {
    let input = input.into_inner();
    let actor = d.1.user(cx)?.id;
    let key = IdempotencyKey::new(format!("html-{}-{actor}-{}", ids.0, input.request))?;
    request_credit(
        cx,
        ids,
        d,
        Credit {
            amount_cents: input.amount_cents,
            reason: input.reason,
        },
        key,
    )
    .await?;
    saved(
        cx,
        r.invoices.url(ids.0)?,
        "Refund reserved for payment processing.",
    )
    .await
}
async fn request_credit(
    cx: &Cx,
    (t, id): (TenantId, InvoiceId),
    (mut db, auth, jobs): Refunds,
    input: Credit,
    key: IdempotencyKey,
) -> Result<String> {
    let mut tx = db.begin().await?;
    let tenant = lock(&mut tx, t).await?;
    let inv = Invoice::in_tenant(t, id)
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let access = auth
        .authorize_in_tx(cx, &mut tx, RefundAccess, &inv)
        .await?;
    let binding = (access.user().id, t, id, &input);
    let request = &input;
    let op = tx
        .idempotent_scoped::<BillingRefundScope, _>(key, &binding, async move |tx| {
            if inv.status != InvoiceStatus::Paid {
                return Err(DispatchError::InvoiceNotRefundable.into());
            }
            let approved = auth.write(cx, tx, inv).await?;
            domain::refund(
                approved,
                &tenant,
                request.amount_cents,
                &request.reason,
                jobs,
            )
            .await
        })
        .await?;
    tx.commit().await?;
    Ok(op)
}

// A shared client-supplied key is independent across credentials and merchants.
fn api_key(cx: &Cx, t: TenantId) -> Result<IdempotencyKey> {
    let mut digest = Sha256::new();
    digest.update(t.get().to_be_bytes());
    digest.update(
        headers(cx)
            .get(header::AUTHORIZATION)
            .ok_or_else(not_found)?
            .as_bytes(),
    );
    digest.update([0]);
    digest.update(cx.idempotency_key()?.as_str());
    IdempotencyKey::new(hex::encode(digest.finalize()))
}
pub async fn api_import(
    cx: &Cx,
    t: TenantId,
    (mut db, auth, fraud): Draft,
    ValidatedJson(input): ValidatedJson<Parcel>,
) -> Result<(StatusCode, Json<Offer>)> {
    let input = input.into_inner();
    let mut tx = db.begin().await?;
    lock(&mut tx, t).await?;
    let proof = auth.write(cx, &mut tx, CreateShipment).await?;
    let request = &input;
    let actor = proof.user().id;
    let offer = proof
        .idempotent(api_key(cx, t)?, &(t, actor, &input), async move |grant| {
            save(grant, &fraud, request, None).await
        })
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(offer)))
}
pub async fn api_buy(
    cx: &Cx,
    (t, id): (TenantId, OrderId),
    (mut db, auth, jobs): Labels,
    ValidatedJson(input): ValidatedJson<Choice>,
) -> Result<(StatusCode, Json<Value>)> {
    let q = input.into_inner().quote_id;
    let mut tx = db.begin().await?;
    let tenant = lock(&mut tx, t).await?;
    let proof = auth.write(cx, &mut tx, CreateShipment).await?;
    let actor = proof.user().id;
    let op = proof
        .idempotent(api_key(cx, t)?, &(t, actor, id, q), async move |grant| {
            purchase(grant, &tenant, id, q, jobs).await
        })
        .await?;
    tx.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"operation":op}))))
}
pub async fn api_refund(
    cx: &Cx,
    ids: (TenantId, InvoiceId),
    d: Refunds,
    ValidatedJson(input): ValidatedJson<Credit>,
) -> Result<(StatusCode, Json<Value>)> {
    let op = request_credit(cx, ids, d, input.into_inner(), api_key(cx, ids.0)?).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"operation":op}))))
}
pub async fn api_status(
    cx: &Cx,
    (_, id): (TenantId, OrderId),
    (mut db, auth): SessionInputs,
) -> Result<Json<Value>> {
    let grant = auth.read(cx, ReadOrders)?;
    let t = *grant.tenant_id();
    let o = order(&mut db, t, id).await?;
    let s = Shipment::filter(Shipment::fields().tenant_id().eq(t))
        .filter(Shipment::fields().order_id().eq(id))
        .first()
        .exec(&mut db)
        .await?;
    let invoice = Invoice::filter(Invoice::fields().tenant_id().eq(t))
        .filter(Invoice::fields().reference().eq(&o.reference))
        .first()
        .exec(&mut db)
        .await?;
    Ok(Json(
        json!({"reference":o.reference,"state":o.state,"revision":o.revision,"tracking":s.map(|r|r.tracking_number),"invoice_id":invoice.map(|r|r.id)}),
    ))
}
pub async fn api_analytics(
    cx: &Cx,
    _t: TenantId,
    (mut db, auth): (Db<AnalyticsDb>, Auth<DispatchAuth>),
) -> Result<Json<Value>> {
    let grant = auth.read(cx, ReadAnalyticsAction)?;
    let t = *grant.tenant_id();
    let rows = Settlement::filter(Settlement::fields().tenant_id().eq(t))
        .exec(&mut db)
        .await?;
    Ok(Json(
        json!({"events":rows.len(),"net_cents":rows.iter().map(|r|r.cents).sum::<i64>()}),
    ))
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct Callback {
    #[garde(skip)]
    tenant: TenantId,
    #[garde(length(min = 1, max = 100))]
    operation: Option<String>,
    #[garde(skip)]
    shipment: Option<ShipmentId>,
    #[garde(skip)]
    stage: Option<ShipmentStatus>,
    #[garde(length(min = 1, max = 80))]
    event: Option<String>,
}
type Hooks = (Db, Job<Payment>, Job<Project>);
pub async fn carrier(cx: &Cx, d: Hooks, body: Body) -> Result<Json<Value>> {
    callback(cx, d, body, true).await
}
pub async fn payments(cx: &Cx, d: Hooks, body: Body) -> Result<Json<Value>> {
    callback(cx, d, body, false).await
}
async fn callback(
    cx: &Cx,
    (mut db, pay, report): Hooks,
    body: Body,
    carrier: bool,
) -> Result<Json<Value>> {
    let verified = verify_webhook_body(cx, body, now_utc(cx)?).await?;
    let input: Callback =
        serde_json::from_slice(&verified.body).map_err(|_| bad_request("Invalid callback"))?;
    input
        .validate()
        .map_err(|_| bad_request("Invalid callback fields"))?;
    let t = input.tenant;
    let mut tx = db.begin().await?;
    let tenant = lock(&mut tx, t).await?;
    match (input.operation, input.shipment, input.stage, input.event) {
        (Some(key), None, None, None) => {
            confirm(&mut tx, &tenant, &key, carrier, &pay, &report).await?
        }
        (None, Some(id), Some(stage), Some(event))
            if carrier && stage != ShipmentStatus::Cancelled =>
        {
            let mut s = Shipment::in_tenant(t, id)
                .first()
                .exec(&mut tx)
                .await?
                .ok_or_else(not_found)?;
            observe(&mut tx, &mut s, &format!("hook-{event}"), stage).await?;
        }
        _ => {
            return Err(
                bad_request("Expected a provider operation or a carrier observation").into(),
            );
        }
    }
    tx.commit().await?;
    Ok(Json(json!({"status":"recorded"})))
}
#[derive(Deserialize, Validate)]
pub struct Retry {
    #[garde(length(min = 1, max = 100))]
    operation: String,
}
type Recovery = (
    Db,
    Auth<DispatchAuth>,
    Job<Buy>,
    Job<Payment>,
    Job<IssueRefund>,
    Job<Project>,
);
pub async fn replay(
    cx: &Cx,
    t: TenantId,
    r: AppRoutes,
    (mut db, auth, buy, pay, refund, report): Recovery,
    ValidatedForm(input): ValidatedForm<Retry>,
) -> Result<SeeOther> {
    let key = input.into_inner().operation;
    let mut tx = db.begin().await?;
    let tenant = lock(&mut tx, t).await?;
    let mut op = operation(&mut tx, t, &key).await?;
    let carrier = op.kind == "Label";
    let proof = auth.authorize_tenant_in_tx(cx, &mut tx, Reconcile).await?;
    if op.state == OperationState::Suppressed {
        return Err(Conflict("Charge stopped before acceptance. Nothing to replay.").into());
    }
    if accepted(&mut tx, t, &key).await? {
        confirm(&mut tx, &tenant, &key, carrier, &pay, &report).await?;
    } else {
        let id = if carrier {
            auth.authorize_tenant_in_tx(cx, &mut tx, CreateShipment)
                .await?;
            buy.enqueue(
                &mut tx,
                Buy {
                    tenant: t,
                    key: key.clone(),
                },
            )
            .await?
        } else if op.kind == "Refund" {
            refund
                .delegated(ActorId::from_display(proof.user().id))
                .enqueue(
                    &mut tx,
                    IssueRefund {
                        tenant: t,
                        key: key.clone(),
                    },
                )
                .await?
        } else {
            pay.enqueue(
                &mut tx,
                Payment {
                    tenant: t,
                    key: key.clone(),
                },
            )
            .await?
        };
        op.update().job_id(id.get()).exec(&mut tx).await?;
    }
    audit(
        &mut tx,
        t,
        format!("Account {} reconciled {key}", proof.user().id),
    )
    .await?;
    tx.commit().await?;
    saved(
        cx,
        r.ops.url(t)?,
        "Reconciliation complete. Refresh for pending worker results.",
    )
    .await
}
pub async fn rebuild(
    cx: &Cx,
    t: TenantId,
    r: AppRoutes,
    (mut db, auth, jobs): (Db, Auth<DispatchAuth>, Job<Project>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    lock(&mut tx, t).await?;
    auth.authorize_tenant_in_tx(cx, &mut tx, Reconcile).await?;
    for event in Ledger::filter(Ledger::fields().tenant_id().eq(t))
        .exec(&mut tx)
        .await?
    {
        jobs.enqueue(
            &mut tx,
            Project {
                tenant: t,
                event: event.id,
            },
        )
        .await?;
    }
    audit(&mut tx, t, "Requested reporting rebuild").await?;
    tx.commit().await?;
    saved(
        cx,
        r.ops.url(t)?,
        "Reporting rebuild queued. Existing events are preserved.",
    )
    .await
}

#[derive(Deserialize, Validate)]
pub struct Settings {
    #[garde(skip)]
    carrier: bool,
    #[garde(skip)]
    payments: bool,
}
pub async fn settings(
    cx: &Cx,
    t: TenantId,
    r: AppRoutes,
    (mut db, auth): SessionInputs,
    ValidatedForm(input): ValidatedForm<Settings>,
) -> Result<SeeOther> {
    let input = input.into_inner();
    let mut tx = db.begin().await?;
    let mut tenant = lock(&mut tx, t).await?;
    let proof = auth.authorize_tenant_in_tx(cx, &mut tx, Manage).await?;
    tenant
        .update()
        .carrier_timeout(input.carrier)
        .payment_timeout(input.payments)
        .exec(&mut tx)
        .await?;
    audit(
        &mut tx,
        t,
        format!("Account {} changed simulator settings", proof.user().id),
    )
    .await?;
    tx.commit().await?;
    saved(
        cx,
        r.admin.url(t)?,
        "Simulator settings apply to new requests.",
    )
    .await
}
#[derive(Deserialize, Validate)]
pub struct Member {
    #[garde(skip)]
    account: AccountId,
    #[garde(skip)]
    role: Role,
}
pub async fn member(
    cx: &Cx,
    t: TenantId,
    r: AppRoutes,
    (mut db, auth): SessionInputs,
    ValidatedForm(input): ValidatedForm<Member>,
) -> Result<SeeOther> {
    let input = input.into_inner();
    let mut tx = db.begin().await?;
    lock(&mut tx, t).await?;
    let proof = auth.authorize_tenant_in_tx(cx, &mut tx, Manage).await?;
    if proof.user().id == input.account {
        return Err(Conflict("Another admin must change your own role.").into());
    }
    let mut member = Membership::filter(Membership::fields().tenant_id().eq(t))
        .filter(Membership::fields().account_id().eq(input.account))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    member.update().role(input.role).exec(&mut tx).await?;
    audit(
        &mut tx,
        t,
        format!(
            "Account {} assigned {:?} to {}",
            proof.user().id,
            input.role,
            input.account
        ),
    )
    .await?;
    tx.commit().await?;
    saved(cx, r.admin.url(t)?, "Member role updated.").await
}
#[derive(Deserialize, Validate)]
pub struct Client {
    #[garde(length(min = 1, max = 48))]
    label: String,
    #[garde(skip)]
    scope: ScopeChoice,
}
#[derive(Deserialize)]
enum ScopeChoice {
    Shipping,
    Finance,
    Read,
    Revoke,
}
pub async fn client(
    cx: &Cx,
    t: TenantId,
    r: AppRoutes,
    (mut db, auth): SessionInputs,
    ValidatedForm(input): ValidatedForm<Client>,
) -> Result<topcoat::router::response::Response> {
    use topcoat::router::response::IntoResponse;
    let input = input.into_inner();
    let mut tx = db.begin().await?;
    lock(&mut tx, t).await?;
    let proof = auth.authorize_tenant_in_tx(cx, &mut tx, Manage).await?;
    let label = BearerLabel::new(input.label)?;
    let backend = auth.backend(cx)?;
    let now = tx.now_utc();
    backend
        .revoke_bearer_by_label(&mut tx, Some(&t), None, &label, now)
        .await?;
    let message = if matches!(input.scope, ScopeChoice::Revoke) {
        "Client revoked.".to_owned()
    } else {
        let scopes = DispatchScopes {
            orders_read: true,
            shipments_write: matches!(input.scope, ScopeChoice::Shipping),
            billing_refund: matches!(input.scope, ScopeChoice::Finance),
            analytics_read: matches!(input.scope, ScopeChoice::Finance),
        };
        let key = backend
            .issue_api_key_in_tx(&mut tx, proof.user(), &scopes, label, Some(t), None)
            .await?;
        format!("Save this token now. It is shown only once.\n{}", key.token)
    };
    audit(
        &mut tx,
        t,
        format!("Account {} changed API credentials", proof.user().id),
    )
    .await?;
    tx.commit().await?;
    let link = r.admin.url(t)?;
    let html = topcoat::router::content::Html(format!(
        "<!doctype html><html lang=en><head><title>API client · Dispatch</title><link rel=stylesheet href=\"{}\"></head><body><main><h1>API client</h1><p>{}</p><a href=\"{}\">Back to settings</a></main></body></html>",
        r.css.url_static().as_str(),
        cadre::forms::escape_html(&message),
        link.as_str()
    ));
    ([(header::CACHE_CONTROL, "no-store")], html).into_response(cx)
}
