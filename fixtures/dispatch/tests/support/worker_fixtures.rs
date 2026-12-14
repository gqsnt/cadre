use cadre::{
    CancellationToken, Clock, ConfigDocument, JobEnqueueOptions, JobId, ResolvedConfig, Result,
    Runtime, TestLoader, data::OutboxEntry, jobs::ProcessOutcome,
};
use dispatch::{
    Account, Invoice, InvoiceStatus, Membership, Role, RollupDayMetrics, Shipment, ShipmentStatus,
    Tenant, app,
};
use jiff::{SignedDuration, Timestamp};

pub(super) fn now() -> Timestamp {
    "2026-03-05T12:00:00Z".parse().unwrap()
}

const CONFIG: &str = include_str!("../../cadre.toml");

pub(super) fn config() -> Result<ResolvedConfig> {
    Ok(ResolvedConfig::from_toml_str_with_env(
        CONFIG,
        None,
        |_| None,
    )?)
}

pub(super) fn fixture(url: &str, clock: impl Clock) -> Result<TestLoader<'static>> {
    let document = ConfigDocument::from_toml_str_with_env(CONFIG, None, |_| None)?;
    Ok(app()
        .test()
        .postgres(url)
        .clock(clock)
        .config_document(document))
}

pub(super) async fn records(app: &Runtime) -> Result<(Tenant, Account, Shipment, Invoice)> {
    let mut main = app.db();
    let tenant = Tenant::create()
        .name("Dispatch test")
        .exec(&mut main)
        .await?;
    let owner = Account::create()
        .email("owner@dispatch.example")
        .name("Dispatch owner")
        .password_hash("fixture")
        .exec(&mut main)
        .await?;
    Membership::create()
        .tenant_id(tenant.id)
        .account_id(owner.id)
        .role(Role::Owner)
        .exec(&mut main)
        .await?;
    let yesterday = now() - SignedDuration::from_hours(24);
    let shipment = Shipment::create()
        .tenant_id(tenant.id)
        .reference("SHIP-1")
        .status(ShipmentStatus::Pending)
        .created_at(yesterday)
        .exec(&mut main)
        .await?;
    let invoice = Invoice::create()
        .tenant_id(tenant.id)
        .reference("INV-1")
        .status(InvoiceStatus::Open)
        .total_cents(1250)
        .created_at(yesterday)
        .exec(&mut main)
        .await?;
    Ok((tenant, owner, shipment, invoice))
}

pub(super) async fn enqueue<J: cadre::define::Job>(
    app: &Runtime,
    job: J,
    options: JobEnqueueOptions,
) -> Result<JobId> {
    let mut main = app.db();
    let mut tx = main.begin().await?;
    let id = app
        .admission()
        .unwrap()
        .producer()
        .enqueue_with(&mut tx, job, options)
        .await?;
    tx.commit().await?;
    Ok(id)
}

pub(super) async fn process(app: &Runtime) -> Result<ProcessOutcome> {
    for arbiter in app.admissions() {
        let outcome = arbiter.process_one(CancellationToken::new()).await?;
        if outcome != ProcessOutcome::Idle {
            return Ok(outcome);
        }
    }
    Ok(ProcessOutcome::Idle)
}

pub(super) fn rollup() -> RollupDayMetrics {
    RollupDayMetrics {
        end: "2026-03-05T00:00:00Z".parse().unwrap(),
    }
}

pub(super) async fn outbox(app: &Runtime, id: JobId) -> Result<OutboxEntry> {
    Ok(OutboxEntry::filter(OutboxEntry::fields().id().eq(id))
        .first()
        .exec(&mut app.db())
        .await?
        .unwrap())
}
