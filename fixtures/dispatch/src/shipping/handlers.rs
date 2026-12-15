//! Tenant shipment pages and bearer API.

use cadre::{FlashPayload, Paged, PerPage, data::ToastyErrorExt, prelude::*};
use garde::Validate;
use http::StatusCode;
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use topcoat::{
    router::{
        content::Json,
        error::{SeeOther, not_found},
    },
    view::{BoxView, ViewExt, view},
};

use crate::{
    CreateShipmentAction, CreateShippingLabel, DispatchAuth, DispatchError, FraudScorer, Shipment,
    ShipmentId, ShipmentStatus, TenantId, TenantsRoutes,
};

pub(super) type CreateInputs = (
    Db,
    Service<FraudScorer>,
    Job<CreateShippingLabel>,
    Auth<DispatchAuth>,
);

#[derive(Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct ShipmentFilter {
    #[serde(default)]
    #[garde(dive)]
    per_page: PerPage<50, 25>,
}

pub fn shipments_index(
    cx: &Cx,
    tenant_id: TenantId,
    routes: TenantsRoutes,
    (mut db, auth): (Db, Auth<DispatchAuth>),
) -> BoxView<'_> {
    view! {
        let query = Validated::<Paged<ShipmentFilter>>::from_query(cx)?.into_inner();
        let binding = (tenant_id, "shipments-by-descending-id", &query.filter);
        let shipments = Shipment::filter(Shipment::fields().tenant_id().eq(tenant_id))
            .order_by(Shipment::fields().id().desc())
            .paginate(query.filter.per_page.as_usize());
        let page = match query.cursor.as_deref() {
            Some(token) => shipments.after(cx.open_cursor(&binding, token)?).exec(&mut db).await?,
            None => shipments.exec(&mut db).await?,
        };
        let next = cx.next_cursor(&page, &binding)?;
        let flash: FlashView<'_> = cx.flash();
        let csrf = auth.csrf_field(cx)?;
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
                    <label>"Reference" <input name=(ShipmentInput::REFERENCE) required=(true) value=(flash.old(ShipmentInput::REFERENCE).unwrap_or_default())></label>
                    <label>"Risk score" <input type="number" min="0" name=(ShipmentInput::RISK_SCORE) value=(flash.old(ShipmentInput::RISK_SCORE).unwrap_or_default())></label>
                    for error in flash.errors(ShipmentInput::RISK_SCORE) {
                        <p data-flash-error=(ShipmentInput::RISK_SCORE)>(error)</p>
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

flash_fields!(ShipmentInput {
    reference => REFERENCE,
    risk_score => RISK_SCORE = risk_score.map(|score| score.to_string()),
});

#[derive(Deserialize, Serialize)]
pub struct ShipmentReceipt {
    pub shipment_id: ShipmentId,
    pub status: ShipmentStatus,
}

async fn insert_shipment(
    auth: Auth<DispatchAuth>,
    tx: &mut Tx<'_>,
    proof: cadre::auth::TenantProof<'_, CreateShipmentAction>,
    input: &ShipmentInput,
    labels: Job<CreateShippingLabel>,
) -> Result<ShipmentReceipt> {
    let now = tx.now_utc();
    let shipment = Shipment::create()
        .tenant_id(*proof.tenant_id())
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
    let proof = auth
        .authorize_in_tx(proof.cx(), tx, CreateShipmentAction, &shipment)
        .await?;
    enqueue_label(tx, proof, labels).await
}

async fn enqueue_label(
    tx: &mut Tx<'_>,
    proof: cadre::auth::Proof<'_, CreateShipmentAction>,
    labels: Job<CreateShippingLabel>,
) -> Result<ShipmentReceipt> {
    let shipment = proof.resource();
    labels
        .enqueue(
            tx,
            CreateShippingLabel {
                tenant_id: Some(shipment.tenant_id),
                shipment_id: shipment.id,
            },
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
    (mut db, fraud, labels, auth): CreateInputs,
    ValidatedForm(input): ValidatedForm<ShipmentInput>,
) -> Result<SeeOther> {
    let input = input.into_inner();
    let target = routes.shipments_index.url(tenant_id)?;
    let mut tx = db.begin().await?;
    let proof = auth
        .authorize_tenant_in_tx(cx, &mut tx, CreateShipmentAction)
        .await?;
    if !fraud.allows(input.risk_score) {
        tx.rollback().await?;
        return Flash::redirect_field_error(
            cx,
            target,
            &input,
            ShipmentInput::RISK_SCORE,
            DispatchError::FraudBlocked.to_string(),
        )
        .await;
    }
    insert_shipment(auth, &mut tx, proof, &input, labels).await?;
    tx.commit().await?;
    Flash::put_redirect(cx, target, FlashPayload::message("Shipment created.")).await
}

pub fn shipment_label(
    cx: &Cx,
    (tenant_id, shipment_id): (TenantId, ShipmentId),
    mut db: Db,
) -> BoxView<'_> {
    view! {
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
    _tenant_id: TenantId,
    (mut db, fraud, labels, auth): CreateInputs,
    ValidatedJson(input): ValidatedJson<ShipmentInput>,
) -> Result<(StatusCode, Json<ShipmentReceipt>)> {
    let input = input.into_inner();
    let key = cx.idempotency_key()?;
    let mut tx = db.begin().await?;
    let proof = auth
        .authorize_tenant_in_tx(cx, &mut tx, CreateShipmentAction)
        .await?;
    let binding = (proof.user().id, *proof.tenant_id(), &input);
    let request = &input;
    let receipt = tx
        .idempotent(cx, key, &binding, async move |tx| {
            if !fraud.allows(request.risk_score) {
                return Err(DispatchError::FraudBlocked.into());
            }
            insert_shipment(auth, tx, proof, request, labels).await
        })
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(receipt)))
}
