//! Operations shared by the standalone Dispatch scripts.

use std::io::Write;

use cadre::{
    BearerLabel, Error, JobEnqueueOptions, ManagedAuth, PasswordHasher, Result, RuntimeScope,
    auth::PasswordHasherConfig,
    data::{CadreBearerToken, OutboxEntry, OutboxState},
};
use jiff::{SignedDuration, tz::TimeZone};

use crate::{
    Account, AnalyticsDb, DailyMetric, DispatchIdentity, DispatchScopes, Invoice, InvoiceStatus,
    Membership, Role, Shipment, ShipmentId, ShipmentStatus, SyncCarrierTracking, TelemetryEvent,
    Tenant, TenantId,
    metrics::{utc_midnight, write_daily_metric},
};

/// Seeds the demo tenant and its initial metric in a non-production runtime.
pub async fn seed_demo(runtime: &RuntimeScope) -> Result<()> {
    runtime.require_non_production()?;
    let mut main = runtime.db()?;
    let mut analytics = runtime.db_for::<AnalyticsDb>()?;
    let now = runtime.clock().now_utc();
    const TENANT_NAME: &str = "Dispatch Demo";
    const OWNER_EMAIL: &str = "admin@dispatch.example";
    const SHIPMENT_REFERENCE: &str = "DEMO-SHIPMENT";
    const INVOICE_REFERENCE: &str = "DEMO-INVOICE";
    const TOTAL_CENTS: i64 = 10_000;

    let mut tx = main.begin().await?;
    let tenant = match Tenant::filter(Tenant::fields().name().eq(TENANT_NAME))
        .order_by(Tenant::fields().id().asc())
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(tenant) => tenant,
        None => Tenant::create().name(TENANT_NAME).exec(&mut tx).await?,
    };
    let owner = match Account::filter(Account::fields().email().eq(OWNER_EMAIL))
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(owner) => owner,
        None => {
            let hasher = PasswordHasher::new(PasswordHasherConfig::default())?;
            let hash = hasher.hash_password("dispatch-demo").await?;
            Account::create()
                .email(OWNER_EMAIL)
                .name("Dispatch Demo Owner")
                .password_hash(hash)
                .exec(&mut tx)
                .await?
        }
    };
    if Membership::filter(Membership::fields().tenant_id().eq(tenant.id))
        .filter(Membership::fields().account_id().eq(owner.id))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        Membership::create()
            .tenant_id(tenant.id)
            .account_id(owner.id)
            .role(Role::Owner)
            .exec(&mut tx)
            .await?;
    }
    if Shipment::filter(Shipment::fields().tenant_id().eq(tenant.id))
        .filter(Shipment::fields().reference().eq(SHIPMENT_REFERENCE))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        Shipment::create()
            .tenant_id(tenant.id)
            .reference(SHIPMENT_REFERENCE)
            .status(ShipmentStatus::Labeled)
            .tracking_number(Some("DSP-DEMO".to_owned()))
            .version(1)
            .created_at(now)
            .exec(&mut tx)
            .await?;
    }
    let invoice = match Invoice::filter(Invoice::fields().tenant_id().eq(tenant.id))
        .filter(Invoice::fields().reference().eq(INVOICE_REFERENCE))
        .first()
        .exec(&mut tx)
        .await?
    {
        Some(invoice) => invoice,
        None => {
            Invoice::create()
                .tenant_id(tenant.id)
                .reference(INVOICE_REFERENCE)
                .status(InvoiceStatus::Paid)
                .total_cents(TOTAL_CENTS)
                .version(1)
                .created_at(now)
                .exec(&mut tx)
                .await?
        }
    };
    tx.commit().await?;

    // Use the persisted seed date so rerunning after a partial failure fills the same row.
    let day = invoice
        .created_at
        .to_zoned(TimeZone::UTC)
        .date()
        .to_string();
    let mut tx = analytics.begin().await?;
    if DailyMetric::filter(DailyMetric::fields().tenant_id().eq(tenant.id))
        .filter(DailyMetric::fields().day().eq(&day))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        DailyMetric::create()
            .tenant_id(tenant.id)
            .day(day)
            .shipment_count(1)
            .revenue_cents(invoice.total_cents)
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn reconcile_dead(
    runtime: &RuntimeScope,
    queue: Option<String>,
    limit: usize,
) -> Result<()> {
    if limit == 0 {
        return Ok(());
    }

    let mut db = runtime.db()?;
    let mut tx = db.begin().await?;
    let now = runtime.clock().now_utc();
    let fields = OutboxEntry::fields();
    let mut jobs = OutboxEntry::filter(fields.state().eq(OutboxState::Dead)).filter(
        fields
            .deadline_utc()
            .is_none()
            .or(fields.deadline_utc().gt(Some(now))),
    );
    if let Some(queue) = queue {
        jobs = jobs.filter(fields.queue().eq(queue));
    }

    for mut job in jobs
        .order_by(fields.id().asc())
        .limit(limit.min(i64::MAX as usize))
        .exec(&mut tx)
        .await?
    {
        job.update()
            .state(OutboxState::Ready)
            .attempt(1)
            .run_at(now)
            .lease_until(None)
            .last_error(None)
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn backfill_metrics(
    runtime: &RuntimeScope,
    tenant_id: TenantId,
    days: u32,
) -> Result<()> {
    let mut main = runtime.db()?;
    let mut analytics = runtime.db_for::<AnalyticsDb>()?;
    let mut end = utc_midnight(runtime.clock().now_utc())?;
    let mut tx = analytics.begin().await?;
    for _ in 0..days {
        let start = end.checked_sub(SignedDuration::from_hours(24))?;
        write_daily_metric(&mut main, &mut tx, tenant_id, start, end).await?;
        end = start;
    }
    tx.commit().await?;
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
    let metrics = DailyMetric::all().count().exec(&mut analytics).await?;
    let telemetry = TelemetryEvent::all().count().exec(&mut analytics).await?;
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
        "analytics daily_metrics={metrics} telemetry_events={telemetry}"
    )?;
    for job in recent_jobs {
        writeln!(
            output,
            "job {} {} {} {:?}",
            job.id, job.queue, job.job_name, job.state
        )?;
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
    let auth = ManagedAuth::new(main.db(), DispatchIdentity);
    let mut tx = main.begin().await?;
    // Serialize concurrent rotations, including the first rotation for a new label.
    // SQLite already holds the write lock from begin().
    let tenant_exists = if toasty::Executor::capability(&mut tx).select_for_update {
        !toasty::sql::query("SELECT id FROM tenants WHERE id = $1 FOR UPDATE")
            .bind(tenant_id.get())
            .exec(&mut tx)
            .await?
            .is_empty()
    } else {
        Tenant::filter(Tenant::fields().id().eq(tenant_id))
            .first()
            .exec(&mut tx)
            .await?
            .is_some()
    };
    if !tenant_exists {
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
        .unwrap_or_default();
    auth.revoke_bearer_by_label(&mut tx, Some(&tenant_id), None, &label, now)
        .await?;
    let key = auth
        .issue_api_key_in_tx(&mut tx, &owner, &scopes, label, Some(tenant_id), None)
        .await?;
    tx.commit().await?;
    Ok(key.token)
}

/// Enqueues a carrier tracking sync using the runtime clock.
pub async fn enqueue_sync(runtime: &RuntimeScope, shipment_id: ShipmentId) -> Result<()> {
    let mut db = runtime.db()?;
    let mut tx = db.begin().await?;
    let tenant_id = Shipment::filter(Shipment::fields().id().eq(shipment_id))
        .select(Shipment::fields().tenant_id())
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(|| Error::msg("shipment not found"))?;
    runtime
        .jobs()?
        .enqueue_in(
            &mut tx,
            SyncCarrierTracking {
                tenant_id: Some(tenant_id),
                shipment_id: Some(shipment_id),
            },
            JobEnqueueOptions::default(),
        )
        .await?;
    tx.commit().await?;
    Ok(())
}
