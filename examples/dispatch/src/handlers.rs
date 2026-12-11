//! Dispatch's browser, bearer API, and payment webhook handlers.

use cadre::{
    ActorId, Auth, FlashPayload, IdempotencyKey, JobEnqueueOptions, Paged, PerPage,
    auth::{BearerHash, LoginOptions, PasswordHashError, VerifyOutcome},
    data::ToastyErrorExt,
    forms::{FlashOldInput, Flashable},
    guest_csrf_token,
    prelude::*,
    verify_webhook_body,
};
use garde::Validate;
use http::{StatusCode, header};
use jiff::SignedDuration;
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
    Account, AnalyticsDb, AppRoutes, ApproveRefund, BillingRefundScope, CreateShipmentAction,
    CreateShippingLabel, DailyMetric, DeviceSessionMeta, DispatchError, DispatchIdentity,
    FraudScorer, Invoice, InvoiceId, InvoiceStatus, IssueRefund, Membership, ProcessPaymentWebhook,
    ReadAnalyticsAction, Shipment, ShipmentId, ShipmentStatus, TenantId, TenantsRoutes,
    auth::RefundAccess,
};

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
    ValidatedForm(input): ValidatedForm<LoginForm>,
) -> Result<SeeOther> {
    let input = input.into_inner();

    let mut db = cx.db()?;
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
    let cookie = Auth::<ManagedAuth<DispatchIdentity>>::login_in_tx_with(
        cx,
        &mut tx,
        &user,
        LoginOptions::with_meta(meta),
    )
    .await?;
    tx.commit_and(cookie).await?;
    Ok(redirect.into_see_other())
}

pub async fn logout(cx: &Cx, routes: AppRoutes) -> Result<SeeOther> {
    let mut db = cx.db()?;
    let mut tx = db.begin().await?;
    let cookie = Auth::<ManagedAuth<DispatchIdentity>>::logout_in_tx(cx, &mut tx).await?;
    tx.commit_and(cookie).await?;
    Ok(routes.login.url_static().see_other())
}

#[derive(Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct ShipmentFilter {
    #[serde(default)]
    #[garde(dive)]
    per_page: PerPage<50, 25>,
}

pub fn shipments_index(cx: &Cx, tenant_id: TenantId, routes: TenantsRoutes) -> BoxView<'_> {
    view! {
        let query = Validated::<Paged<ShipmentFilter>>::from_query(cx)?.into_inner();
        let binding = (tenant_id, "shipments-by-descending-id", &query.filter);
        let mut db = cx.db()?;
        let shipments = Shipment::filter(Shipment::fields().tenant_id().eq(tenant_id))
            .order_by(Shipment::fields().id().desc())
            .paginate(query.filter.per_page.as_usize());
        let page = match query.cursor.as_deref() {
            Some(token) => shipments.after(cx.open_cursor(&binding, token)?).exec(&mut db).await?,
            None => shipments.exec(&mut db).await?,
        };
        let next = cx.next_cursor(&page, &binding)?;
        let flash: FlashView<'_> = cx.flash();
        let csrf = Auth::<ManagedAuth<DispatchIdentity>>::csrf_field(cx)?;
        let create = routes.shipment_create_form.url(tenant_id)?;

        <html lang="en">
            <head><title>"Shipments | Dispatch"</title></head>
            <body>
                <h1>"Shipments"</h1>
                if let Some(message) = flash.message() {
                    <p data-flash="message">(message)</p>
                }
                <form (create.form_attrs())>
                    (csrf)
                    <label>"Reference" <input name="reference" required=(true) value=(flash.old("reference").unwrap_or_default())></label>
                    <label>"Risk score" <input type="number" min="0" name="risk_score" value=(flash.old("risk_score").unwrap_or_default())></label>
                    for error in flash.errors("risk_score") {
                        <p data-flash-error="risk_score">(error)</p>
                    }
                    <button type="submit">"Create shipment"</button>
                </form>
                <ul>
                    for shipment in page.items {
                        let label = routes.shipment_label.url((tenant_id, shipment.id))?;
                        let href = cx.sign_url(&label, SignedDuration::from_mins(15))?;
                        <li>
                            (shipment.reference) " " <a href=(href)>"View label"</a>
                        </li>
                    }
                </ul>
                if let Some(cursor) = next {
                    let href = routes.shipments_index.url(tenant_id)?.with_query(&Paged {
                        cursor: Some(cursor),
                        filter: query.filter,
                    })?;
                    <a rel="next" href=(href)>"Next"</a>
                }
            </body>
        </html>
    }
    .boxed()
}

#[derive(Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ShipmentInput {
    #[garde(length(min = 1, max = 120))]
    reference: String,
    // Optional form number inputs arrive as an empty string when left blank.
    #[serde(
        default,
        deserialize_with = "deserialize_risk_score",
        skip_serializing_if = "Option::is_none"
    )]
    #[garde(skip)]
    risk_score: Option<u32>,
}

fn deserialize_risk_score<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u32>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Score {
        Number(u32),
        Text(String),
    }
    match Option::<Score>::deserialize(deserializer)? {
        None => Ok(None),
        Some(Score::Number(value)) => Ok(Some(value)),
        Some(Score::Text(value)) if value.is_empty() => Ok(None),
        Some(Score::Text(value)) => value.parse().map(Some).map_err(serde::de::Error::custom),
    }
}

impl Flashable for ShipmentInput {
    const ALLOWED_RAW_FIELDS: &'static [&'static str] = &["reference", "risk_score"];

    fn write_flash_old_input(&self, out: &mut FlashOldInput) {
        let Self {
            reference,
            risk_score,
        } = self;
        out.insert("reference", reference);
        if let Some(score) = risk_score {
            out.insert("risk_score", score.to_string());
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct ShipmentReceipt {
    pub shipment_id: ShipmentId,
    pub status: ShipmentStatus,
}

async fn insert_shipment(
    cx: &Cx,
    tx: &mut Tx<'_>,
    tenant_id: TenantId,
    input: &ShipmentInput,
) -> Result<ShipmentReceipt> {
    let now = tx.now_utc();
    let shipment = Shipment::create()
        .tenant_id(tenant_id)
        .reference(&input.reference)
        .status(ShipmentStatus::Pending)
        .version(1)
        .created_at(now)
        .exec(tx)
        .await
        .map_err(|error| {
            if error.is_unique_violation() {
                DispatchError::ShipmentConflict.into()
            } else {
                Error::from(error)
            }
        })?;
    Auth::<ManagedAuth<DispatchIdentity>>::authorize_in_tx(cx, tx, CreateShipmentAction, &shipment)
        .await?;
    Jobs::<crate::DispatchWork>::from_http(cx)?
        .enqueue_in(
            tx,
            CreateShippingLabel {
                tenant_id: Some(tenant_id),
                shipment_id: shipment.id,
            },
            JobEnqueueOptions::default(),
        )
        .await?;
    Ok(ShipmentReceipt {
        shipment_id: shipment.id,
        status: shipment.status,
    })
}

pub async fn shipment_create_form(
    cx: &Cx,
    tenant_id: TenantId,
    routes: TenantsRoutes,
    ValidatedForm(input): ValidatedForm<ShipmentInput>,
) -> Result<SeeOther> {
    let input = input.into_inner();
    let target = routes.shipments_index.url(tenant_id)?;
    let mut db = cx.db()?;
    let mut tx = db.begin().await?;
    Auth::<ManagedAuth<DispatchIdentity>>::authorize_tenant_in_tx(
        cx,
        &mut tx,
        CreateShipmentAction,
    )
    .await?;
    if !cx.service::<FraudScorer>()?.allows(input.risk_score) {
        tx.rollback().await?;
        return Flash::redirect_field_error(
            cx,
            target,
            &input,
            "risk_score",
            DispatchError::FraudBlocked.to_string(),
        )
        .await;
    }
    insert_shipment(cx, &mut tx, tenant_id, &input).await?;
    tx.commit().await?;
    Flash::put_redirect(cx, target, FlashPayload::message("Shipment created.")).await
}

pub fn shipment_label(cx: &Cx, (tenant_id, shipment_id): (TenantId, ShipmentId)) -> BoxView<'_> {
    view! {
        let mut db = cx.db()?;
        let shipment = Shipment::in_tenant(tenant_id, shipment_id)
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(not_found)?;
        <html lang="en">
            <head><title>"Shipping label | Dispatch"</title></head>
            <body>
                <h1>"Shipping label for " (shipment.reference)</h1>
                if let Some(tracking) = shipment.tracking_number {
                    <p>"Tracking number " (tracking)</p>
                } else {
                    <p>"Tracking number unavailable."</p>
                }
            </body>
        </html>
    }
    .boxed()
}

pub async fn api_create_shipment(
    cx: &Cx,
    tenant_id: TenantId,
    ValidatedJson(input): ValidatedJson<ShipmentInput>,
) -> Result<(StatusCode, Json<ShipmentReceipt>)> {
    let input = input.into_inner();
    let key = cx.idempotency_key()?;
    let mut db = cx.db()?;
    let mut tx = db.begin().await?;
    let proof = Auth::<ManagedAuth<DispatchIdentity>>::authorize_tenant_in_tx(
        cx,
        &mut tx,
        CreateShipmentAction,
    )
    .await?;
    let binding = (proof.user().id, tenant_id, &input);
    let request = &input;
    let receipt = tx
        .idempotent(cx, key, &binding, async move |tx| {
            if !cx.service::<FraudScorer>()?.allows(request.risk_score) {
                return Err(DispatchError::FraudBlocked.into());
            }
            insert_shipment(cx, tx, tenant_id, request).await
        })
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(receipt)))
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
    ValidatedJson(input): ValidatedJson<RefundInput>,
) -> Result<(StatusCode, Json<RefundReceipt>)> {
    let input = input.into_inner();
    let key = cx.idempotency_key()?;
    let mut db = cx.db()?;
    let mut tx = db.begin().await?;
    let invoice = Invoice::in_tenant(tenant_id, invoice_id)
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let access =
        Auth::<ManagedAuth<DispatchIdentity>>::authorize_in_tx(cx, &mut tx, RefundAccess, &invoice)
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
            let proof = Auth::<ManagedAuth<DispatchIdentity>>::authorize_in_tx(
                cx,
                tx,
                ApproveRefund,
                &invoice,
            )
            .await?;
            Jobs::<crate::DispatchWork>::from_http(cx)?
                .enqueue_in(
                    tx,
                    IssueRefund {
                        tenant_id: Some(tenant_id),
                        invoice_id,
                    },
                    JobEnqueueOptions::default().delegated(ActorId::from_display(proof.user().id)),
                )
                .await?;
            Ok(RefundReceipt {
                invoice_id,
                status: "queued".into(),
            })
        })
        .await?;
    tx.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(receipt)))
}

#[derive(Serialize)]
pub struct AnalyticsMetric {
    pub day: String,
    pub shipment_count: i64,
    pub revenue_cents: i64,
}

pub async fn api_tenant_analytics(
    cx: &Cx,
    tenant_id: TenantId,
) -> Result<Json<Vec<AnalyticsMetric>>> {
    Auth::<ManagedAuth<DispatchIdentity>>::authorize_tenant_read(cx, ReadAnalyticsAction)?;
    let mut db = cx.db_for::<AnalyticsDb>()?;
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

pub async fn payment_webhook(cx: &Cx, body: Body) -> Result<(StatusCode, Json<serde_json::Value>)> {
    let verified = verify_webhook_body(cx, body, now_utc(cx)?).await?;
    let job: ProcessPaymentWebhook = serde_json::from_slice(&verified.body)
        .map_err(|_| bad_request("invalid payment webhook payload"))?;
    let mut db = cx.db()?;
    let mut tx = db.begin().await?;
    tx.idempotent(
        cx,
        IdempotencyKey::new(verified.replay_key)?,
        &(),
        async move |tx| {
            Jobs::<crate::DispatchWork>::from_http(cx)?
                .enqueue_in(tx, job, JobEnqueueOptions::default())
                .await?;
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
