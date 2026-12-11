//! Operations commands mounted under `dispatch cli`.

use std::io::{self, Write};

use cadre::{
    App, CliCommands, Error, JobEnqueueOptions, PrimaryDb, Result, SystemClock, Tx,
    auth::{BearerHash, generate_token},
    begin_write_raw,
    data::{OutboxEntry, OutboxState},
};
use jiff::{SignedDuration, tz::TimeZone};

use crate::{
    Account, AnalyticsDb, DailyMetric, DispatchApiKeyRow, DispatchScopes, Invoice, InvoiceStatus,
    Membership, Role, Shipment, ShipmentId, SyncCarrierTracking, TelemetryEvent, Tenant, TenantId,
};

#[derive(Debug, clap::Subcommand)]
pub enum DispatchCli {
    /// Requeue dead jobs whose delivery deadlines have not expired.
    ReconcileDead {
        #[arg(long)]
        queue: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Backfill daily metrics for the previous complete UTC days.
    BackfillMetrics {
        #[arg(long)]
        tenant_id: u64,
        #[arg(long, default_value_t = 7)]
        days: u32,
    },
    /// Report database counts and recent outbox entries.
    AuditSummary {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Revoke the tenant's keys with this label and issue a replacement.
    RotateApiKey {
        #[arg(long)]
        tenant_id: u64,
        #[arg(long)]
        label: String,
    },
    /// Enqueue a carrier tracking sync for one shipment.
    EnqueueSync {
        #[arg(long)]
        shipment_id: u64,
    },
}

impl CliCommands for DispatchCli {
    async fn run(self, app: &App) -> Result<()> {
        match self {
            Self::ReconcileDead { queue, limit } => reconcile_dead(app, queue, limit).await,
            Self::BackfillMetrics { tenant_id, days } => {
                backfill_metrics(app, TenantId(tenant_id), days).await
            }
            Self::AuditSummary { limit } => audit_summary(app, limit).await,
            Self::RotateApiKey { tenant_id, label } => {
                rotate_api_key(app, TenantId(tenant_id), label).await
            }
            Self::EnqueueSync { shipment_id } => {
                let shipment_id = ShipmentId(shipment_id);
                shipment_id.as_i64()?;
                let mut db = app.db();
                let mut tx = Tx::<PrimaryDb>::begin_write_detached(&mut db, SystemClock).await?;
                app.jobs()
                    .enqueue_in(
                        &mut tx,
                        SyncCarrierTracking {
                            shipment_id: Some(shipment_id),
                        },
                        JobEnqueueOptions::default(),
                    )
                    .await?;
                tx.commit().await?;
                Ok(())
            }
        }
    }
}

async fn reconcile_dead(app: &App, queue: Option<String>, limit: usize) -> Result<()> {
    if limit == 0 {
        return Ok(());
    }

    let mut db = app.db();
    let mut tx = begin_write_raw(&mut db).await?;
    let now = app.clock().now_utc();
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

async fn backfill_metrics(app: &App, tenant_id: TenantId, days: u32) -> Result<()> {
    tenant_id.as_i64()?;
    let mut main = app.db();
    let mut analytics = app.db_for::<AnalyticsDb>()?;
    let mut end = app
        .clock()
        .now_utc()
        .to_zoned(TimeZone::UTC)
        .date()
        .at(0, 0, 0, 0)
        .to_zoned(TimeZone::UTC)?
        .timestamp();
    let mut tx = begin_write_raw(&mut analytics).await?;
    let shipments = Shipment::fields();
    let invoices = Invoice::fields();
    let metrics = DailyMetric::fields();
    for _ in 0..days {
        let start = end.checked_sub(SignedDuration::from_hours(24))?;
        let day = start.to_zoned(TimeZone::UTC).date().to_string();
        let shipment_count = Shipment::filter(shipments.tenant_id().eq(tenant_id))
            .filter(shipments.created_at().ge(start))
            .filter(shipments.created_at().lt(end))
            .count()
            .exec(&mut main)
            .await?;
        let paid = Invoice::filter(invoices.tenant_id().eq(tenant_id))
            .filter(invoices.status().eq(InvoiceStatus::Paid))
            .filter(invoices.created_at().ge(start))
            .filter(invoices.created_at().lt(end))
            .select(invoices.total_cents())
            .exec(&mut main)
            .await?;
        let revenue_cents = paid
            .into_iter()
            .try_fold(0i64, i64::checked_add)
            .ok_or_else(|| Error::msg("daily revenue exceeds signed i64 range"))?;
        let shipment_count = i64::try_from(shipment_count)?;

        if let Some(mut metric) = DailyMetric::filter(metrics.tenant_id().eq(tenant_id))
            .filter(metrics.day().eq(day.as_str()))
            .first()
            .exec(&mut tx)
            .await?
        {
            metric
                .update()
                .shipment_count(shipment_count)
                .revenue_cents(revenue_cents)
                .exec(&mut tx)
                .await?;
        } else {
            DailyMetric::create()
                .tenant_id(tenant_id)
                .day(day)
                .shipment_count(shipment_count)
                .revenue_cents(revenue_cents)
                .exec(&mut tx)
                .await?;
        }
        end = start;
    }
    tx.commit().await?;
    Ok(())
}

async fn audit_summary(app: &App, limit: usize) -> Result<()> {
    let mut main = app.db();
    let mut analytics = app.db_for::<AnalyticsDb>()?;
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
    let mut output = io::stdout().lock();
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

async fn rotate_api_key(app: &App, tenant_id: TenantId, label: String) -> Result<()> {
    tenant_id.as_i64()?;
    let mut main = app.db();
    let mut tx = begin_write_raw(&mut main).await?;
    if Tenant::filter(Tenant::fields().id().eq(tenant_id))
        .first()
        .exec(&mut tx)
        .await?
        .is_none()
    {
        return Err(Error::msg("tenant not found"));
    }

    let members = Membership::fields();
    let owners = Membership::filter(members.tenant_id().eq(tenant_id))
        .filter(members.role().eq(Role::Owner))
        .select(members.account_id());
    let accounts = Account::fields();
    let owner = Account::filter(accounts.id().in_query(owners))
        .filter(accounts.disabled_at().is_none())
        .order_by(accounts.id().asc())
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(|| Error::msg("API key rotation requires an active tenant owner"))?;

    let now = app.clock().now_utc();
    let keys = DispatchApiKeyRow::fields();
    let active_keys = DispatchApiKeyRow::filter(keys.tenant_id().eq(Some(tenant_id)))
        .filter(keys.label().eq(label.as_str()))
        .filter(keys.revoked_at().is_none())
        .order_by(keys.id().desc())
        .exec(&mut tx)
        .await?;
    let scopes_json = match active_keys.first() {
        Some(key) => key.scopes_json.clone(),
        None => serde_json::to_string(&DispatchScopes::default())?,
    };
    for mut key in active_keys {
        key.update().revoked_at(Some(now)).exec(&mut tx).await?;
    }

    let raw = generate_token()?.encode();
    DispatchApiKeyRow::create()
        .tenant_id(Some(tenant_id))
        .account_id(owner.id)
        .label(label)
        .token_hash(BearerHash::from_raw(&raw).to_hex())
        .scopes_json(scopes_json)
        .created_at(now)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;
    println!("{raw}");
    Ok(())
}
