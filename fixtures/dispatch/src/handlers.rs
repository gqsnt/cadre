//! Dispatch's browser, bearer API, and payment webhook handlers.

use cadre::{
    ActorId, IdempotencyKey,
    auth::{BearerHash, LoginOptions, PasswordHashError, VerifyOutcome},
    guest_csrf_token,
    prelude::*,
    verify_webhook_body,
};
use garde::Validate;
use http::{StatusCode, header};
use serde::{Deserialize, Serialize};
use topcoat::{
    router::{
        Body,
        content::Json,
        error::{SeeOther, bad_request, not_found},
        request::headers,
    },
    view::{BoxView, ViewExt, view},
};

use crate::{
    Account, AnalyticsDb, AppRoutes, ApproveRefund, BillingRefundScope, DailyMetric,
    DeviceSessionMeta, DispatchAuth, DispatchError, Invoice, InvoiceId, InvoiceStatus, IssueRefund,
    Membership, ProcessPaymentWebhook, ReadAnalyticsAction, TenantId, auth::RefundAccess,
};

pub use crate::shipping::handlers::{
    ShipmentInput, ShipmentReceipt, api_create_shipment, shipment_create_form, shipment_label,
    shipments_index,
};

pub(crate) type SessionInputs = (Db, Auth<DispatchAuth>);
pub(crate) type RefundInputs = (Db, Job<IssueRefund>, Auth<DispatchAuth>);
pub(crate) type AnalyticsInputs = (Db<AnalyticsDb>, Auth<DispatchAuth>);
pub(crate) type WebhookInputs = (Db, Job<ProcessPaymentWebhook>);

#[derive(Deserialize, Validate)]
struct LoginQuery {
    #[garde(length(max = 2048))]
    next: Option<String>,
}

#[derive(Deserialize, Validate)]
pub struct LoginForm {
    #[garde(email)]
    email: String,
    #[garde(length(min = 1, max = 200))]
    password: String,
    #[garde(length(max = 2048))]
    next: Option<String>,
}

pub fn login_page(cx: &Cx, routes: AppRoutes) -> BoxView<'_> {
    view! {
        let query = Validated::<LoginQuery>::from_query(cx)?.into_inner();
        let csrf = guest_csrf_token(cx)?;
        <html lang="en">
            <head><title>"Sign in | Dispatch"</title></head>
            <body>
                <h1>"Sign in to Dispatch"</h1>
                <form (routes.login_submit.url_static().form_attrs())>
                    <input type="hidden" name="_csrf" value=(&csrf)>
                    if let Some(next) = query.next {
                        <input type="hidden" name="next" value=(next)>
                    }
                    <label>"Email" <input type="email" name="email" required=(true)></label>
                    <label>"Password" <input type="password" name="password" required=(true)></label>
                    <button type="submit">"Sign in"</button>
                </form>
            </body>
        </html>
    }
    .boxed()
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
        Some(membership) => routes.tenants.shipments_index.url(membership.tenant_id)?,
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

#[derive(Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RefundInput {
    #[garde(range(min = 1))]
    amount_cents: Option<i64>,
    #[garde(length(max = 500))]
    reason: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct RefundReceipt {
    pub invoice_id: InvoiceId,
    pub status: String,
}

pub async fn api_refund_invoice(
    cx: &Cx,
    (tenant_id, invoice_id): (TenantId, InvoiceId),
    (mut db, refunds, auth): RefundInputs,
    ValidatedJson(input): ValidatedJson<RefundInput>,
) -> Result<(StatusCode, Json<RefundReceipt>)> {
    let input = input.into_inner();
    let key = cx.idempotency_key()?;
    let mut tx = db.begin().await?;
    let invoice = Invoice::in_tenant(tenant_id, invoice_id)
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let access = auth
        .authorize_in_tx(cx, &mut tx, RefundAccess, &invoice)
        .await?;
    let binding = (access.user().id, tenant_id, invoice_id, &input);
    let amount = input.amount_cents;
    let receipt = tx
        .idempotent_scoped::<BillingRefundScope, _>(key, &binding, async move |tx| {
            let invoice = cadre::load_in_tenant::<Invoice>(&access, invoice_id, tx)
                .await?
                .ok_or_else(not_found)?;
            if invoice.status != InvoiceStatus::Paid
                || invoice.total_cents <= 0
                || amount.is_some_and(|amount| amount != invoice.total_cents)
            {
                return Err(DispatchError::InvoiceNotRefundable.into());
            }
            let proof = auth
                .authorize_in_tx(cx, tx, ApproveRefund, &invoice)
                .await?;
            queue_refund(tx, proof, refunds).await
        })
        .await?;
    tx.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(receipt)))
}

async fn queue_refund(
    tx: &mut Tx<'_>,
    proof: cadre::auth::Proof<'_, ApproveRefund>,
    refunds: Job<IssueRefund>,
) -> Result<RefundReceipt> {
    let invoice = proof.resource();
    refunds
        .delegated(ActorId::from_display(proof.user().id))
        .enqueue(
            tx,
            IssueRefund {
                tenant_id: Some(invoice.tenant_id),
                invoice_id: invoice.id,
            },
        )
        .await?;
    Ok(RefundReceipt {
        invoice_id: invoice.id,
        status: "queued".into(),
    })
}

#[derive(Serialize)]
pub struct AnalyticsMetric {
    pub day: String,
    pub shipment_count: i64,
    pub revenue_cents: i64,
}

pub async fn api_tenant_analytics(
    cx: &Cx,
    _tenant_id: TenantId,
    (db, auth): AnalyticsInputs,
) -> Result<Json<Vec<AnalyticsMetric>>> {
    let proof = auth.authorize_tenant_read(cx, ReadAnalyticsAction)?;
    list_analytics(db, proof).await
}

async fn list_analytics(
    mut db: Db<AnalyticsDb>,
    proof: cadre::auth::TenantProof<'_, ReadAnalyticsAction>,
) -> Result<Json<Vec<AnalyticsMetric>>> {
    let tenant_id = *proof.tenant_id();
    let metrics = DailyMetric::filter(DailyMetric::fields().tenant_id().eq(tenant_id))
        .order_by(DailyMetric::fields().day().desc())
        .exec(&mut db)
        .await?;
    Ok(Json(
        metrics
            .into_iter()
            .map(|metric| AnalyticsMetric {
                day: metric.day,
                shipment_count: metric.shipment_count,
                revenue_cents: metric.revenue_cents,
            })
            .collect(),
    ))
}

pub async fn payment_webhook(
    cx: &Cx,
    (mut db, webhooks): WebhookInputs,
    body: Body,
) -> Result<(StatusCode, Json<serde_json::Value>)> {
    let verified = verify_webhook_body(cx, body, now_utc(cx)?).await?;
    let job: ProcessPaymentWebhook = serde_json::from_slice(&verified.body)
        .map_err(|_| bad_request("invalid payment webhook payload"))?;
    let mut tx = db.begin().await?;
    tx.idempotent(
        cx,
        IdempotencyKey::new(verified.replay_key)?,
        &(),
        async move |tx| {
            webhooks.enqueue(tx, job).await?;
            Ok(())
        },
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "status": "queued" })),
    ))
}
