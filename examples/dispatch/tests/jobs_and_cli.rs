use std::{
    num::NonZeroU32,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use cadre::{
    ActorId, App, CancellationToken, Cli, Clock, Config, Job, JobEnqueueOptions, JobId,
    MissedTickPolicy, PrimaryDb, PurgeExpiredFlash, PurgeExpiredIdempotency, Queue, Result,
    ScheduleExpr, TestClock, Tx,
    auth::BearerHash,
    data::{OutboxEntry, OutboxState},
    jobs::{BackoffPolicy, ProcessOutcome},
};
use dispatch::{
    Account, AnalyticsDb, CancelShipment, ChargeInvoice, CreateShippingLabel, DailyMetric,
    DispatchApiKeyRow, DispatchCli, DispatchServices, Invoice, InvoiceStatus, IssueRefund,
    Membership, PaymentOperation, ProcessPaymentWebhook, PruneAuditTrail, Role, RollupDailyMetrics,
    SendInvoiceEmail, SendShipmentAlert, Shipment, ShipmentStatus, SyncCarrierTracking, Tenant,
    TrackingStatus, app_builder_from_config, critical_worker_config,
};
use jiff::{SignedDuration, Timestamp};

fn now() -> Timestamp {
    "2026-03-05T12:00:00Z".parse().unwrap()
}

fn config() -> Result<(tempfile::TempDir, Config)> {
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let source = std::fs::read_to_string(dir.join("cadre.toml"))?;
    let mut config = Config::from_toml_str_with_env(&source, None, |_| None)?;
    let temp = tempfile::tempdir()?;
    for database in config.databases.values_mut() {
        database.path = Some(temp.path().join(database.path.as_ref().unwrap()));
    }
    Ok((temp, config))
}

async fn fixture(clock: impl Clock) -> Result<(tempfile::TempDir, App, DispatchServices)> {
    let (temp, config) = config()?;
    let services = DispatchServices::from_config(&config)?;
    let app = app_builder_from_config(config, services.clone())?
        .clock(clock)
        .build()
        .await?;
    Ok((temp, app, services))
}

#[tokio::test]
async fn registers_dispatch_queues_jobs_and_cron() -> Result<()> {
    let (_temp, app, _) = fixture(TestClock::new(now())).await?;
    assert_eq!(
        app.queue_names(),
        ["analytics", "critical", "default", "notifications"]
    );
    let worker = critical_worker_config(app.config().unwrap())?;
    assert_eq!(worker.concurrency, 2);
    assert_eq!(worker.lease_duration, SignedDuration::from_secs(60));
    assert_ne!(worker.backoff, BackoffPolicy::default());

    let registered = app.jobs().registered_jobs();
    let expected = [
        (ChargeInvoice::NAME, 1, "critical"),
        (ProcessPaymentWebhook::NAME, 2, "critical"),
        (IssueRefund::NAME, 1, "critical"),
        (CreateShippingLabel::NAME, 1, "default"),
        (SyncCarrierTracking::NAME, 1, "default"),
        (CancelShipment::NAME, 1, "default"),
        (SendInvoiceEmail::NAME, 1, "notifications"),
        (SendShipmentAlert::NAME, 1, "notifications"),
        (RollupDailyMetrics::NAME, 1, "analytics"),
        (PruneAuditTrail::NAME, 1, "analytics"),
        (PurgeExpiredFlash::NAME, 1, "default"),
        (PurgeExpiredIdempotency::NAME, 1, "default"),
    ];
    assert_eq!(registered.len(), expected.len());
    for spec in expected {
        assert!(registered.contains(&spec), "missing job {spec:?}");
    }

    let schedules = app.cron_scheduler().unwrap().schedules();
    assert_eq!(schedules.len(), 5);
    let schedule = |id| {
        schedules
            .iter()
            .find(|schedule| schedule.id() == id)
            .unwrap()
    };
    for (id, minutes) in [
        (PurgeExpiredFlash::NAME, 15),
        (PurgeExpiredIdempotency::NAME, 15),
        (SyncCarrierTracking::NAME, 5),
    ] {
        assert!(matches!(
            schedule(id).expr(),
            ScheduleExpr::Every { interval, anchor_utc }
                if *interval == SignedDuration::from_mins(minutes)
                    && *anchor_utc == Timestamp::UNIX_EPOCH
        ));
    }
    assert_eq!(
        schedule(SyncCarrierTracking::NAME).policy(),
        MissedTickPolicy::Skip
    );
    for (id, zone, policy) in [
        (
            RollupDailyMetrics::NAME,
            "America/New_York",
            MissedTickPolicy::CatchUp {
                max: NonZeroU32::new(3).unwrap(),
            },
        ),
        (
            PruneAuditTrail::NAME,
            "Europe/Paris",
            MissedTickPolicy::RunLatest,
        ),
    ] {
        assert!(matches!(
            schedule(id).expr(),
            ScheduleExpr::Cron { tz, .. } if tz.iana_name() == Some(zone)
        ));
        assert_eq!(schedule(id).policy(), policy);
    }
    Ok(())
}

async fn records(app: &App) -> Result<(Tenant, Account, Shipment, Invoice)> {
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

async fn enqueue<J>(app: &App, job: J, options: JobEnqueueOptions) -> Result<JobId>
where
    J: Job,
    J::Queue: Queue<Db = PrimaryDb>,
{
    let mut main = app.db();
    let mut tx = Tx::<PrimaryDb>::begin_write_detached(&mut main, TestClock::new(now())).await?;
    let id = app.jobs().enqueue_in(&mut tx, job, options).await?;
    tx.commit().await?;
    Ok(id)
}

async fn process<J: Job>(app: &App) -> Result<ProcessOutcome> {
    app.worker_pool_for::<J::Queue>()
        .unwrap()
        .process_one(CancellationToken::new())
        .await
}

async fn execute<J>(app: &App, job: J, options: JobEnqueueOptions) -> Result<()>
where
    J: Job,
    J::Queue: Queue<Db = PrimaryDb>,
{
    let id = enqueue(app, job, options).await?;
    let outcome = process::<J>(app).await?;
    if outcome != (ProcessOutcome::Acked { id }) {
        let row = outbox(app, id).await?;
        panic!("{} returned {outcome:?}: {:?}", J::NAME, row.last_error);
    }
    Ok(())
}

async fn outbox(app: &App, id: JobId) -> Result<OutboxEntry> {
    Ok(OutboxEntry::filter(OutboxEntry::fields().id().eq(id))
        .first()
        .exec(&mut app.db())
        .await?
        .unwrap())
}

#[tokio::test]
async fn workers_apply_provider_and_delegated_changes() -> Result<()> {
    let (_temp, app, services) = fixture(TestClock::new(now())).await?;
    let (tenant, owner, shipment, invoice) = records(&app).await?;
    let mut main = app.db();
    let invoice_id = invoice.id;
    let shipment_id = shipment.id;
    let default = JobEnqueueOptions::default();
    let delegated = default
        .clone()
        .delegated(ActorId::new(owner.id.to_string()));

    execute(&app, ChargeInvoice { invoice_id }, default.clone()).await?;
    execute(&app, ProcessPaymentWebhook { invoice_id }, default.clone()).await?;
    assert_eq!(
        Invoice::get_by_id(&mut main, invoice_id).await?.status,
        InvoiceStatus::Paid
    );
    let unauthorized = enqueue(&app, IssueRefund { invoice_id }, default.clone()).await?;
    assert_eq!(
        process::<IssueRefund>(&app).await?,
        ProcessOutcome::DeadLettered { id: unauthorized }
    );
    execute(&app, IssueRefund { invoice_id }, delegated.clone()).await?;
    let refunded = Invoice::get_by_id(&mut main, invoice_id).await?;
    assert_eq!(refunded.status, InvoiceStatus::Refunded);
    assert_eq!(refunded.version, invoice.version + 2);
    let receipts = services.payments.receipts();
    assert_eq!(receipts.len(), 2);
    for operation in [PaymentOperation::Charge, PaymentOperation::Refund] {
        assert!(receipts.iter().any(|receipt| receipt.operation == operation
            && receipt.invoice_id == invoice_id
            && receipt.amount_cents == 1250));
    }

    execute(&app, CreateShippingLabel { shipment_id }, default.clone()).await?;
    let labeled = Shipment::get_by_id(&mut main, shipment_id).await?;
    assert_eq!(labeled.status, ShipmentStatus::Labeled);
    let tracking = labeled.tracking_number.unwrap();
    assert_eq!(services.carrier.labels()[0].tracking_number, tracking);
    services
        .carrier
        .set_tracking_status(&tracking, TrackingStatus::InTransit)?;
    execute(
        &app,
        SyncCarrierTracking { shipment_id: None },
        default.clone(),
    )
    .await?;
    execute(&app, CancelShipment { shipment_id }, delegated).await?;
    let cancelled = Shipment::get_by_id(&mut main, shipment_id).await?;
    assert_eq!(cancelled.status, ShipmentStatus::Cancelled);
    assert_eq!(cancelled.version, shipment.version + 2);

    let to = owner.email;
    execute(
        &app,
        SendInvoiceEmail {
            invoice_id,
            to: to.clone(),
        },
        default.clone(),
    )
    .await?;
    execute(
        &app,
        SendShipmentAlert {
            shipment_id,
            to: to.clone(),
        },
        default.clone(),
    )
    .await?;
    assert_eq!(services.mailer.sent_messages().len(), 2);
    assert!(
        services
            .mailer
            .sent_messages()
            .iter()
            .all(|message| message.to == to)
    );

    execute(&app, RollupDailyMetrics, default.clone()).await?;
    execute(&app, PruneAuditTrail, default).await?;
    let events = services.audit.events();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0].tenant_id, Some(tenant.id));
    assert_eq!(events[1].detail["status"], "InTransit");
    assert_eq!(events[2].detail["shipment_count"], 1);
    assert_eq!(events[2].detail["invoice_count"], 1);
    assert_eq!(events[3].detail["retention_days"], 30);
    Ok(())
}

// The claim sees zero elapsed time. The pre-provider check sees a deadline that
// elapsed during execution while wall time remains inside the worker lease.
#[derive(Clone, Default)]
struct DeadlineClock(Arc<AtomicU64>);

impl Clock for DeadlineClock {
    fn now_utc(&self) -> Timestamp {
        now()
    }

    fn monotonic(&self) -> Duration {
        Duration::from_secs(self.0.fetch_add(1, Ordering::SeqCst))
    }
}

#[tokio::test]
async fn jobs_crossing_delivery_deadline_do_not_call_providers() -> Result<()> {
    let clock = DeadlineClock::default();
    let (_temp, app, services) = fixture(clock).await?;
    let (_, owner, _, invoice) = records(&app).await?;
    let invoice_id = invoice.id;
    let options = JobEnqueueOptions::default().max_age(SignedDuration::from_secs(1));
    let charge = enqueue(&app, ChargeInvoice { invoice_id }, options.clone()).await?;
    let email = enqueue(
        &app,
        SendInvoiceEmail {
            invoice_id,
            to: owner.email,
        },
        options,
    )
    .await?;
    assert_eq!(
        process::<ChargeInvoice>(&app).await?,
        ProcessOutcome::DeadLettered { id: charge }
    );
    assert_eq!(
        process::<SendInvoiceEmail>(&app).await?,
        ProcessOutcome::DeadLettered { id: email }
    );
    for id in [charge, email] {
        let row = outbox(&app, id).await?;
        assert_eq!(row.state, OutboxState::Dead);
        assert!(
            row.last_error
                .unwrap()
                .contains("idempotency_window_expired")
        );
    }
    assert!(services.payments.receipts().is_empty());
    assert!(services.mailer.sent_messages().is_empty());
    Ok(())
}

async fn run_cli(app: &App, args: &[&str]) -> Result<()> {
    let cli = Cli::<DispatchCli>::try_parse_from(
        ["dispatch", "cli"].into_iter().chain(args.iter().copied()),
    )?;
    app.run_with_output(cli, Vec::new()).await
}

#[tokio::test]
async fn tenant_bound_bearer_only_authorizes_its_own_tenant() -> Result<()> {
    use cadre::{Action, AuthBackend, CredentialGrant, Decision, auth::TenantAction};
    use dispatch::{
        ApproveRefund, CancelShipmentAction, CreateShipmentAction, DailyMetricId, DispatchAuth,
        DispatchScopes, ReadAnalyticsAction,
    };

    let (_temp, app, _) = fixture(TestClock::new(now())).await?;
    let (tenant_a, owner, mut shipment, mut invoice) = records(&app).await?;
    invoice.status = InvoiceStatus::Paid;
    let mut db = app.db();
    let tenant_b = Tenant::create().name("Other tenant").exec(&mut db).await?;
    Membership::create()
        .tenant_id(tenant_b.id)
        .account_id(owner.id)
        .role(Role::Owner)
        .exec(&mut db)
        .await?;
    let hash = BearerHash::from_raw("tenant-binding-test-fixture");
    DispatchApiKeyRow::create()
        .tenant_id(Some(tenant_a.id))
        .account_id(owner.id)
        .label("test")
        .token_hash(hash.to_hex())
        .scopes_json(serde_json::to_string(&DispatchScopes {
            shipments_write: true,
            billing_refund: true,
            analytics_read: true,
        })?)
        .created_at(now())
        .exec(&mut db)
        .await?;

    let auth = DispatchAuth::new(db);
    let bearer = auth.load_bearer(&hash).await?.unwrap();
    let grant = CredentialGrant::Bearer(&bearer.grant);
    for (tenant_id, expected) in [
        (tenant_a.id, Decision::Allow),
        (tenant_b.id, Decision::Hide),
    ] {
        let member = auth
            .load_membership(&tenant_id, &bearer.user)
            .await?
            .unwrap();
        shipment.tenant_id = tenant_id;
        invoice.tenant_id = tenant_id;
        let metric = DailyMetric {
            id: DailyMetricId(1),
            tenant_id,
            day: "2026-03-05".into(),
            shipment_count: 1,
            revenue_cents: 0,
        };
        let decisions = [
            Action::decide(
                CreateShipmentAction,
                &bearer.user,
                Some(&member),
                grant,
                &shipment,
            ),
            CancelShipmentAction.decide(&bearer.user, Some(&member), grant, &shipment),
            ApproveRefund.decide(&bearer.user, Some(&member), grant, &invoice),
            Action::decide(
                ReadAnalyticsAction,
                &bearer.user,
                Some(&member),
                grant,
                &metric,
            ),
            TenantAction::decide(CreateShipmentAction, &bearer.user, &member, grant),
            TenantAction::decide(ReadAnalyticsAction, &bearer.user, &member, grant),
        ];
        assert_eq!(decisions, [expected; 6], "tenant {tenant_id}");
    }
    Ok(())
}

#[tokio::test]
async fn api_key_rotation_preserves_scopes_from_latest_active_key() -> Result<()> {
    use dispatch::DispatchScopes;

    let (_temp, app, _) = fixture(TestClock::new(now())).await?;
    let (tenant, owner, _, _) = records(&app).await?;
    let mut db = app.db();
    let default_scopes = serde_json::to_string(&DispatchScopes::default())?;
    let latest_scopes = serde_json::to_string(&DispatchScopes {
        shipments_write: true,
        analytics_read: true,
        ..DispatchScopes::default()
    })?;
    let mut prior_ids = Vec::new();
    for (fixture_token, scopes_json, revoked_at) in [
        ("older-active", &default_scopes, None),
        ("latest-active", &latest_scopes, None),
        ("already-revoked", &default_scopes, Some(now())),
    ] {
        let key = DispatchApiKeyRow::create()
            .tenant_id(Some(tenant.id))
            .account_id(owner.id)
            .label("ops")
            .token_hash(BearerHash::from_raw(fixture_token).to_hex())
            .scopes_json(scopes_json.as_str())
            .revoked_at(revoked_at)
            .created_at(now())
            .exec(&mut db)
            .await?;
        prior_ids.push(key.id);
    }

    run_cli(
        &app,
        &[
            "rotate-api-key",
            "--tenant-id",
            &tenant.id.to_string(),
            "--label",
            "ops",
        ],
    )
    .await?;

    let fields = DispatchApiKeyRow::fields();
    let keys = DispatchApiKeyRow::filter(fields.tenant_id().eq(Some(tenant.id)))
        .filter(fields.label().eq("ops"))
        .exec(&mut db)
        .await?;
    assert_eq!(keys.len(), prior_ids.len() + 1);
    for id in prior_ids {
        let key = keys.iter().find(|key| key.id == id).unwrap();
        assert_eq!(key.revoked_at, Some(now()));
    }
    let replacement = keys.iter().find(|key| key.revoked_at.is_none()).unwrap();
    assert_eq!(replacement.scopes_json, latest_scopes);
    Ok(())
}

#[tokio::test]
async fn dispatch_cli_commands_operate_on_the_configured_databases() -> Result<()> {
    let clock = TestClock::new(now());
    let (_temp, app, _) = fixture(clock.clone()).await?;
    let (tenant, owner, shipment, mut invoice) = records(&app).await?;
    let mut main = app.db();
    let mut analytics = app.db_for::<AnalyticsDb>()?;
    let tenant_arg = tenant.id.to_string();
    let shipment_arg = shipment.id.to_string();
    invoice
        .update()
        .status(InvoiceStatus::Paid)
        .exec(&mut main)
        .await?;

    let charge = ChargeInvoice {
        invoice_id: invoice.id,
    };
    let default = JobEnqueueOptions::default();
    let live_dead = enqueue(&app, charge.clone(), default.clone()).await?;
    let expired = enqueue(
        &app,
        charge,
        default.clone().max_age(SignedDuration::from_secs(1)),
    )
    .await?;
    let other_queue = enqueue(&app, RollupDailyMetrics, default).await?;
    for id in [live_dead, expired, other_queue] {
        outbox(&app, id)
            .await?
            .update()
            .state(OutboxState::Dead)
            .attempt(5)
            .last_error(Some("test failure".to_owned()))
            .exec(&mut main)
            .await?;
    }
    clock.advance(SignedDuration::from_secs(1));
    run_cli(
        &app,
        &["reconcile-dead", "--queue", "critical", "--limit", "1"],
    )
    .await?;
    let requeued = outbox(&app, live_dead).await?;
    assert_eq!(requeued.state, OutboxState::Ready);
    assert_eq!(requeued.attempt, 1);
    assert!(requeued.last_error.is_none());
    assert_eq!(outbox(&app, expired).await?.state, OutboxState::Dead);
    assert_eq!(outbox(&app, other_queue).await?.state, OutboxState::Dead);
    run_cli(&app, &["reconcile-dead"]).await?;
    assert_eq!(outbox(&app, other_queue).await?.state, OutboxState::Ready);

    for _ in 0..2 {
        run_cli(
            &app,
            &[
                "backfill-metrics",
                "--tenant-id",
                &tenant_arg,
                "--days",
                "2",
            ],
        )
        .await?;
    }
    let metrics = DailyMetric::all().exec(&mut analytics).await?;
    assert_eq!(metrics.len(), 2);
    let metric = metrics
        .iter()
        .find(|metric| metric.day == "2026-03-04")
        .unwrap();
    assert_eq!(metric.tenant_id, tenant.id);
    assert_eq!(metric.shipment_count, 1);
    assert_eq!(metric.revenue_cents, 1250);

    let other_tenant = Tenant::create()
        .name("Other tenant")
        .exec(&mut main)
        .await?;
    Membership::create()
        .tenant_id(other_tenant.id)
        .account_id(owner.id)
        .role(Role::Owner)
        .exec(&mut main)
        .await?;
    let other_hash = BearerHash::from_raw("fixture-key").to_hex();
    let untouched = DispatchApiKeyRow::create()
        .tenant_id(Some(other_tenant.id))
        .account_id(owner.id)
        .label("ops")
        .token_hash(other_hash.clone())
        .scopes_json("{}")
        .created_at(now())
        .exec(&mut main)
        .await?;
    let rotate = [
        "rotate-api-key",
        "--tenant-id",
        &tenant_arg,
        "--label",
        "ops",
    ];
    run_cli(&app, &rotate).await?;
    let key_fields = DispatchApiKeyRow::fields();
    let first = DispatchApiKeyRow::filter(key_fields.tenant_id().eq(Some(tenant.id)))
        .first()
        .exec(&mut main)
        .await?
        .unwrap();
    run_cli(&app, &rotate).await?;
    let keys = DispatchApiKeyRow::filter(key_fields.tenant_id().eq(Some(tenant.id)))
        .exec(&mut main)
        .await?;
    assert_eq!(keys.len(), 2);
    assert_eq!(
        keys.iter().filter(|key| key.revoked_at.is_none()).count(),
        1
    );
    assert!(
        keys.iter()
            .find(|key| key.id == first.id)
            .unwrap()
            .revoked_at
            .is_some()
    );
    let replacement = keys.iter().find(|key| key.revoked_at.is_none()).unwrap();
    assert_eq!(replacement.account_id, owner.id);
    assert_eq!(replacement.label, "ops");
    assert_ne!(replacement.token_hash, first.token_hash);
    assert_eq!(replacement.token_hash.len(), other_hash.len());
    assert!(
        replacement
            .token_hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    );
    assert!(
        DispatchApiKeyRow::get_by_id(&mut main, untouched.id)
            .await?
            .revoked_at
            .is_none()
    );

    run_cli(&app, &["enqueue-sync", "--shipment-id", &shipment_arg]).await?;
    let sync = OutboxEntry::filter(
        OutboxEntry::fields()
            .job_name()
            .eq(SyncCarrierTracking::NAME),
    )
    .first()
    .exec(&mut main)
    .await?
    .unwrap();
    let job: SyncCarrierTracking = serde_json::from_str(&sync.payload_json)?;
    assert_eq!(sync.state, OutboxState::Ready);
    assert_eq!(sync.queue, "default");
    assert_eq!(job.shipment_id, Some(shipment.id));

    run_cli(&app, &["audit-summary", "--limit", "1"]).await?;
    assert_eq!(DailyMetric::all().count().exec(&mut analytics).await?, 2);
    assert_eq!(OutboxEntry::all().count().exec(&mut main).await?, 4);
    Ok(())
}
