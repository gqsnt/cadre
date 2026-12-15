use crate::{
    domain::*,
    jobs::{SyncShipment, project},
    *,
};
use cadre::{
    BearerLabel, Error, JobProducer, PasswordHasher, Result, RuntimeScope,
    auth::PasswordHasherConfig,
    data::{CadreBearerToken, OutboxEntry},
};
use jiff::SignedDuration;
use std::io::Write;

pub async fn seed_demo(runtime: &RuntimeScope) -> Result<()> {
    runtime.require_non_production()?;
    let mut db = runtime.db()?;
    let mut analytics = runtime.db_for::<AnalyticsDb>()?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    for (name, domain) in [("Aster Supply", "aster"), ("Pine Studio", "pine")] {
        if Tenant::filter(Tenant::fields().name().eq(name))
            .first()
            .exec(&mut tx)
            .await?
            .is_some()
        {
            continue;
        }
        let t = Tenant::create()
            .name(name)
            .carrier_timeout(false)
            .payment_timeout(false)
            .exec(&mut tx)
            .await?
            .id;
        for (login, role) in [
            ("admin", Role::Owner),
            ("operator", Role::Ops),
            ("finance", Role::Finance),
            ("viewer", Role::Viewer),
        ] {
            let hash = PasswordHasher::new(PasswordHasherConfig::default())?
                .hash_password("dispatch-demo")
                .await?;
            let user = Account::create()
                .name(login)
                .email(format!("{login}@{domain}.example"))
                .password_hash(hash)
                .exec(&mut tx)
                .await?;
            Membership::create()
                .tenant_id(t)
                .account_id(user.id)
                .role(role)
                .exec(&mut tx)
                .await?;
        }
        for (index, address) in [
            "16 Willow Alley, Lyon",
            "2 Rue du Port, Nantes",
            "17 Bluebird Lane, Nice",
            "55 Mill Road, Lille",
            "20 Square St, Tours",
            "74 Harbour Lane, Brest",
            "8 Rue Verte, Paris",
        ]
        .iter()
        .enumerate()
        {
            let reference = format!("{}-{}", domain.to_uppercase(), 1001 + index);
            let state = [
                "Delivered",
                "In transit",
                "Collected",
                "Labeled",
                "Labeled",
                "Quoted",
                "Quoted",
            ][index];
            let o = MerchantOrder::create()
                .tenant_id(t)
                .reference(&reference)
                .destination(*address)
                .grams(520 + index as i64 * 220)
                .length_cm(30)
                .width_cm(20)
                .height_cm(10)
                .revision(1)
                .state(state)
                .created_at(now)
                .exec(&mut tx)
                .await?;
            let q = quote(&mut tx, &o).await?.quotes.remove(0);
            if state == "Quoted" {
                continue;
            }
            let label = format!("label-{t}-{}-1", o.id);
            Purchase::create()
                .tenant_id(t)
                .order_id(o.id)
                .revision(1)
                .quote_id(q.quote_id)
                .cents(q.cents)
                .operation(&label)
                .exec(&mut tx)
                .await?;
            let mut s = Shipment::create()
                .tenant_id(t)
                .reference(&reference)
                .order_id(o.id)
                .tracking_number(opaque()?)
                .status(ShipmentStatus::Labeled)
                .created_at(now)
                .exec(&mut tx)
                .await?;
            observe(&mut tx, &mut s, &label, ShipmentStatus::Labeled).await?;
            if state != "Labeled" {
                Pickup::create()
                    .tenant_id(t)
                    .shipment_id(s.id)
                    .booked_at(now)
                    .exec(&mut tx)
                    .await?;
            }
            while s.status.name() != state {
                let stage = s.status.next().unwrap();
                observe(&mut tx, &mut s, &opaque()?, stage).await?;
            }
            let open = index == 4;
            let inv = Invoice::create()
                .tenant_id(t)
                .shipment_id(s.id)
                .reference(&reference)
                .total_cents(q.cents)
                .status(if open {
                    InvoiceStatus::Open
                } else {
                    InvoiceStatus::Paid
                })
                .created_at(now)
                .exec(&mut tx)
                .await?;
            let charge = format!("charge-{t}-{}", inv.id);
            if !open {
                Charge::create()
                    .tenant_id(t)
                    .invoice_id(inv.id)
                    .operation(&charge)
                    .cents(q.cents)
                    .exec(&mut tx)
                    .await?;
                Ledger::create()
                    .tenant_id(t)
                    .invoice_id(inv.id)
                    .operation(&charge)
                    .cents(q.cents)
                    .occurred_at(now)
                    .projected(false)
                    .exec(&mut tx)
                    .await?;
            }
            for (kind, key) in [("Label", label), ("Charge", charge)] {
                if kind == "Charge" && open {
                    continue;
                }
                Operation::create()
                    .tenant_id(t)
                    .operation(&key)
                    .kind(kind)
                    .job_id(0)
                    .state(OperationState::Applied)
                    .timeout(false)
                    .created_at(now)
                    .exec(&mut tx)
                    .await?;
                ProviderReceipt::create()
                    .tenant_id(t)
                    .operation(&key)
                    .accepted_at(now)
                    .exec(&mut tx)
                    .await?;
            }
        }
    }
    tx.commit().await?;
    for event in Ledger::filter(Ledger::fields().projected().eq(false))
        .exec(&mut db)
        .await?
    {
        project(&mut db, &mut analytics, event).await?;
    }
    Ok(())
}

pub async fn backfill_metrics(runtime: &RuntimeScope, t: TenantId, days: u32) -> Result<()> {
    let mut db = runtime.db()?;
    let mut analytics = runtime.db_for::<AnalyticsDb>()?;
    let start = runtime
        .clock()
        .now_utc()
        .checked_sub(SignedDuration::from_hours(i64::from(days) * 24))?;
    for event in Ledger::filter(Ledger::fields().tenant_id().eq(t))
        .filter(Ledger::fields().occurred_at().ge(start))
        .exec(&mut db)
        .await?
    {
        project(&mut db, &mut analytics, event).await?;
    }
    Ok(())
}
pub async fn audit_summary(
    runtime: &RuntimeScope,
    limit: usize,
    mut output: impl Write,
) -> Result<()> {
    let mut main = runtime.db()?;
    let mut analytics = runtime.db_for::<AnalyticsDb>()?;
    let shipments = Shipment::all().count().exec(&mut main).await?;
    let invoices = Invoice::all().count().exec(&mut main).await?;
    let metrics = Settlement::all().count().exec(&mut analytics).await?;
    let telemetry = Audit::all().count().exec(&mut main).await?;
    let recent_jobs = if limit == 0 {
        Vec::new()
    } else {
        OutboxEntry::all()
            .order_by(OutboxEntry::fields().id().desc())
            .limit(limit.min(i64::MAX as usize))
            .exec(&mut main)
            .await?
    };
    writeln!(output, "main shipments={shipments} invoices={invoices}")?;
    writeln!(
        output,
        "analytics settlements={metrics} primary_audits={telemetry}"
    )?;
    for job in recent_jobs {
        writeln!(output, "job {} {} {:?}", job.id, job.job_name, job.state)?;
    }
    Ok(())
}

/// Atomically replaces a tenant's keys for the label and returns the new secret once.
pub async fn rotate_api_key(
    runtime: &RuntimeScope,
    tenant_id: TenantId,
    label: BearerLabel,
) -> Result<String> {
    let mut main = runtime.db()?;
    let auth = DispatchAuth::new(main.raw()?, DispatchIdentity);
    let mut tx = main.begin().await?;
    // Serialize concurrent rotations, including the first rotation for a new label.
    if toasty::sql::query("SELECT id FROM tenants WHERE id = $1 FOR UPDATE")
        .bind(tenant_id.get())
        .exec(&mut tx)
        .await?
        .is_empty()
    {
        return Err(Error::msg("tenant not found"));
    }

    let members = Membership::fields();
    // Toasty 0.11 cannot lower an embedded i64 column cast in an IN subquery.
    let owners = Membership::filter(members.tenant_id().eq(tenant_id))
        .filter(members.role().eq(Role::Owner))
        .select(members.account_id())
        .exec(&mut tx)
        .await?;
    let accounts = Account::fields();
    let owner = Account::filter(toasty::stmt::Expr::in_list(accounts.id(), owners))
        .filter(accounts.disabled_at().is_none())
        .order_by(accounts.id().asc())
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(|| Error::msg("API key rotation requires an active tenant owner"))?;

    let now = runtime.clock().now_utc();
    let fields = CadreBearerToken::fields();
    let latest = CadreBearerToken::filter(fields.tenant_id().eq(Some(tenant_id.to_string())))
        .filter(fields.label().eq(Some(label.as_str().to_owned())))
        .filter(fields.revoked_at().is_none())
        .filter(
            fields
                .expires_at()
                .is_none()
                .or(fields.expires_at().gt(now)),
        )
        .order_by(fields.id().desc())
        .first()
        .exec(&mut tx)
        .await?;
    let scopes: DispatchScopes = latest
        .map(|key| serde_json::from_str(&key.grant_json))
        .transpose()?
        .unwrap_or(DispatchScopes {
            shipments_write: true,
            billing_refund: false,
            orders_read: true,
            analytics_read: false,
        });
    auth.revoke_bearer_by_label(&mut tx, Some(&tenant_id), None, &label, now)
        .await?;
    let key = auth
        .issue_api_key_in_tx(&mut tx, &owner, &scopes, label, Some(tenant_id), None)
        .await?;
    tx.commit().await?;
    Ok(key.token)
}

/// Enqueues a carrier tracking sync using the runtime clock.
pub async fn enqueue_sync(
    mut db: cadre::Db,
    jobs: JobProducer,
    shipment_id: ShipmentId,
) -> Result<()> {
    let mut tx = db.begin().await?;
    let tenant_id = Shipment::filter(Shipment::fields().id().eq(shipment_id))
        .select(Shipment::fields().tenant_id())
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(|| Error::msg("shipment not found"))?;
    jobs.enqueue_in(
        &mut tx,
        SyncShipment {
            tenant_id,
            shipment_id,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
