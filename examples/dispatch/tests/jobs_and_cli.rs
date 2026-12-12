mod support;
#[path = "support/config.rs"]
mod test_config;

use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use cadre::{
    ActorId, BearerLabel, Cadence, CancellationToken, Clock, ConfigDocument, Cursor,
    JobEnqueueOptions, JobId, ManagedAuth, MissedTickPolicy, PrimaryDb, PurgeExpiredFlash,
    PurgeExpiredIdempotency, ResolvedConfig, Result, Runtime, RuntimeScope, TestClock, TestLoader,
    auth::BearerHash,
    data::{CadreBearerToken, OutboxEntry, OutboxState},
    define::Job as _,
    define::Routine as _,
    define::Service as _,
    jobs::ProcessOutcome,
};
use dispatch::{
    Account, AnalyticsDb, AuditSink, CancelShipment, CarrierClient, ChargeInvoice,
    CreateShippingLabel, DailyMetric, DailyRollupTrigger, Invoice, InvoiceStatus, IssueRefund,
    MailerService, Membership, PaymentGateway, PaymentOperation, ProcessPaymentWebhook,
    PruneAuditTrail, Role, RollupDayMetrics, SendInvoiceEmail, SendShipmentAlert, Shipment,
    ShipmentStatus, SyncShipment, Tenant, TrackingStatus, TrackingSweep, app, audit_summary,
    backfill_metrics, enqueue_sync, rotate_api_key,
};
use jiff::{SignedDuration, Timestamp};

fn now() -> Timestamp {
    "2026-03-05T12:00:00Z".parse().unwrap()
}

const CONFIG: &str = include_str!("../cadre.toml");

fn config() -> Result<ResolvedConfig> {
    Ok(ResolvedConfig::from_toml_str_with_env(
        CONFIG,
        None,
        |_| None,
    )?)
}

fn fixture(url: &str, clock: impl Clock) -> Result<TestLoader<'static>> {
    let document = ConfigDocument::from_toml_str_with_env(CONFIG, None, |_| None)?;
    Ok(app()
        .test()
        .postgres(url)
        .clock(clock)
        .config_document(document))
}

async fn open_ops(app_runtime: &Runtime, clock: TestClock) -> Result<RuntimeScope> {
    let source = test_config::for_runtime(app_runtime);
    app()
        .runtime()
        .config_document(ConfigDocument::from_toml_str_with_env(
            &source,
            None,
            |_| None,
        )?)
        .database::<AnalyticsDb>()
        .jobs()
        .clock(clock)
        .open()
        .await
}

#[tokio::test]
async fn registers_dispatch_limits_jobs_and_routines() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let app = fixture(&pg.url, TestClock::new(now()))?.open().await?;
    let desc = app.describe();
    assert_eq!(
        desc.limits
            .iter()
            .map(|l| (l.name, l.max))
            .collect::<Vec<_>>(),
        [("carrier", 4), ("mailer", 2), ("payments", 2)]
    );
    let jobs = app.config().unwrap().jobs();
    assert_eq!(jobs.lease_duration_secs, Some(60));
    for name in [
        ChargeInvoice::NAME,
        ProcessPaymentWebhook::NAME,
        IssueRefund::NAME,
    ] {
        let policy = &jobs.policy[name];
        assert_eq!(policy.backoff_base_secs, Some(2));
        assert_eq!(policy.backoff_max_secs, Some(120));
    }
    assert_eq!(
        jobs.policy[RollupDayMetrics::NAME].lease_duration_secs,
        Some(90)
    );
    let expected = [
        (ChargeInvoice::NAME, 1, Some("payments"), "normal"),
        (ProcessPaymentWebhook::NAME, 2, Some("payments"), "high"),
        (IssueRefund::NAME, 1, Some("payments"), "high"),
        (CreateShippingLabel::NAME, 1, Some("carrier"), "high"),
        (SyncShipment::NAME, 1, Some("carrier"), "low"),
        (CancelShipment::NAME, 1, None, "normal"),
        (SendInvoiceEmail::NAME, 1, Some("mailer"), "normal"),
        (SendShipmentAlert::NAME, 1, Some("mailer"), "high"),
        (RollupDayMetrics::NAME, 1, None, "normal"),
    ];
    assert_eq!(desc.jobs.len(), expected.len());
    assert_eq!(app.jobs().registered_jobs().len(), expected.len());
    for (name, version, limit, priority) in expected {
        let job = desc.jobs.iter().find(|j| j.name == name).unwrap();
        assert_eq!(
            (job.version, job.limit, job.priority),
            (version, limit, priority)
        );
        if name == SyncShipment::NAME {
            assert_eq!(job.cap, Some(2));
        }
        if name == CreateShippingLabel::NAME {
            assert_eq!(job.cap, Some(4));
        }
        if name == RollupDayMetrics::NAME || name == CancelShipment::NAME {
            assert_eq!(job.cap, Some(1));
        }
    }

    assert_eq!(desc.routines.len(), 5);
    for (name, cadence, cursor) in [
        (
            PurgeExpiredFlash::NAME,
            Cadence::every_hours(1),
            Cursor::Memory,
        ),
        (
            PurgeExpiredIdempotency::NAME,
            Cadence::every_hours(1),
            Cursor::Memory,
        ),
        (
            TrackingSweep::NAME,
            Cadence::every_minutes(5),
            Cursor::Durable(MissedTickPolicy::Skip),
        ),
        (
            DailyRollupTrigger::NAME,
            Cadence::cron("0 2 * * *", "America/New_York"),
            Cursor::Durable(MissedTickPolicy::CatchUp {
                max: NonZeroU32::new(3).unwrap(),
            }),
        ),
        (
            PruneAuditTrail::NAME,
            Cadence::cron("0 3 * * *", "Europe/Paris"),
            Cursor::Durable(MissedTickPolicy::RunLatest),
        ),
    ] {
        let routine = desc.routines.iter().find(|r| r.name == name).unwrap();
        assert!(routine.enabled);
        assert_eq!(routine.lease, "exclusive");
        assert_eq!(routine.lease_duration_secs, 45);
        assert_eq!(routine.cadence, format!("{cadence:?}"));
        assert_eq!(routine.cursor, format!("{cursor:?}").to_lowercase());
    }
    Ok(())
}

async fn records(app: &Runtime) -> Result<(Tenant, Account, Shipment, Invoice)> {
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

async fn enqueue<J: cadre::define::Job>(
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

async fn process(app: &Runtime) -> Result<ProcessOutcome> {
    for arbiter in app.admissions() {
        let outcome = arbiter.process_one(CancellationToken::new()).await?;
        if outcome != ProcessOutcome::Idle {
            return Ok(outcome);
        }
    }
    Ok(ProcessOutcome::Idle)
}

fn rollup() -> RollupDayMetrics {
    RollupDayMetrics {
        end: "2026-03-05T00:00:00Z".parse().unwrap(),
    }
}

async fn execute<J: cadre::define::Job>(
    app: &Runtime,
    job: J,
    options: JobEnqueueOptions,
) -> Result<()> {
    let id = enqueue(app, job, options).await?;
    let outcome = process(app).await?;
    if outcome != (ProcessOutcome::Acked { id }) {
        let row = outbox(app, id).await?;
        panic!("{} returned {outcome:?}: {:?}", J::NAME, row.last_error);
    }
    Ok(())
}

async fn outbox(app: &Runtime, id: JobId) -> Result<OutboxEntry> {
    Ok(OutboxEntry::filter(OutboxEntry::fields().id().eq(id))
        .first()
        .exec(&mut app.db())
        .await?
        .unwrap())
}

#[tokio::test]
async fn workers_apply_provider_and_delegated_changes() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let config = config()?;
    let payments = PaymentGateway::boot(cadre::Config(config.require()?))?;
    let carrier = CarrierClient::boot(cadre::Config(config.require()?))?;
    let mailer = MailerService::boot(cadre::Config(config.require()?))?;
    let audit = AuditSink::boot(cadre::Config(config.require()?))?;
    let app = fixture(&pg.url, TestClock::new(now()))?
        .replace(payments.clone())
        .replace(carrier.clone())
        .replace(mailer.clone())
        .replace(audit.clone())
        .open()
        .await?;
    let (tenant, owner, shipment, invoice) = records(&app).await?;
    let mut main = app.db();
    let invoice_id = invoice.id;
    let shipment_id = shipment.id;
    let default = JobEnqueueOptions::default();
    let delegated = default
        .clone()
        .delegated(ActorId::new(owner.id.to_string()));

    let mismatched = enqueue(
        &app,
        ProcessPaymentWebhook {
            tenant_id: Some(dispatch::TenantId::new(i64::MAX)?),
            invoice_id,
        },
        default.clone(),
    )
    .await?;
    assert_eq!(
        process(&app).await?,
        ProcessOutcome::DeadLettered { id: mismatched }
    );
    assert_eq!(
        Invoice::get_by_id(&mut main, invoice_id).await?.status,
        InvoiceStatus::Open
    );

    execute(
        &app,
        ChargeInvoice {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        default.clone(),
    )
    .await?;
    execute(
        &app,
        ProcessPaymentWebhook {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        default.clone(),
    )
    .await?;
    assert_eq!(
        Invoice::get_by_id(&mut main, invoice_id).await?.status,
        InvoiceStatus::Paid
    );
    let unauthorized = enqueue(
        &app,
        IssueRefund {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        default.clone(),
    )
    .await?;
    assert_eq!(
        process(&app).await?,
        ProcessOutcome::DeadLettered { id: unauthorized }
    );
    execute(
        &app,
        IssueRefund {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        delegated.clone(),
    )
    .await?;
    execute(
        &app,
        IssueRefund {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        delegated.clone(),
    )
    .await?;
    let refunded = Invoice::get_by_id(&mut main, invoice_id).await?;
    assert_eq!(refunded.status, InvoiceStatus::Refunded);
    assert_eq!(refunded.version, invoice.version + 2);
    let receipts = payments.receipts();
    assert_eq!(receipts.len(), 2);
    for operation in [PaymentOperation::Charge, PaymentOperation::Refund] {
        assert!(receipts.iter().any(|receipt| receipt.operation == operation
            && receipt.invoice_id == invoice_id
            && receipt.amount_cents == 1250));
    }

    execute(
        &app,
        CreateShippingLabel {
            tenant_id: Some(shipment.tenant_id),
            shipment_id,
        },
        default.clone(),
    )
    .await?;
    let labeled = Shipment::get_by_id(&mut main, shipment_id).await?;
    assert_eq!(labeled.status, ShipmentStatus::Labeled);
    let tracking = labeled.tracking_number.unwrap();
    assert_eq!(carrier.labels()[0].tracking_number, tracking);
    carrier.set_tracking_status(&tracking, TrackingStatus::InTransit)?;
    let runner = app.routine_runner().unwrap();
    assert_eq!(runner.tick_once().await?, 1);
    let sync = OutboxEntry::filter(OutboxEntry::fields().job_name().eq(SyncShipment::NAME))
        .first()
        .exec(&mut main)
        .await?
        .unwrap();
    assert_eq!(process(&app).await?, ProcessOutcome::Acked { id: sync.id });
    execute(
        &app,
        CancelShipment {
            tenant_id: Some(shipment.tenant_id),
            shipment_id,
        },
        delegated,
    )
    .await?;
    let cancelled = Shipment::get_by_id(&mut main, shipment_id).await?;
    assert_eq!(cancelled.status, ShipmentStatus::Cancelled);
    assert_eq!(cancelled.version, shipment.version + 2);

    let to = owner.email;
    execute(
        &app,
        SendInvoiceEmail {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
            to: to.clone(),
        },
        default.clone(),
    )
    .await?;
    execute(
        &app,
        SendShipmentAlert {
            tenant_id: Some(shipment.tenant_id),
            shipment_id,
            to: to.clone(),
        },
        default.clone(),
    )
    .await?;
    assert_eq!(mailer.sent_messages().len(), 2);
    assert!(
        mailer
            .sent_messages()
            .iter()
            .all(|message| message.to == to)
    );

    execute(&app, rollup(), default.clone()).await?;
    runner
        .seed_cursor(
            PruneAuditTrail::NAME,
            now() - SignedDuration::from_hours(24),
        )
        .await?;
    assert_eq!(runner.tick_once().await?, 1);
    let events = audit.events();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0].tenant_id, Some(tenant.id));
    assert_eq!(events[1].detail["status"], "InTransit");
    assert_eq!(events[2].detail["shipment_count"], 1);
    assert_eq!(events[2].detail["invoice_count"], 1);
    assert_eq!(events[3].detail["retention_days"], 30);

    let mut analytics = app.db_for::<AnalyticsDb>()?;
    let metric = DailyMetric::all()
        .first()
        .exec(&mut analytics)
        .await?
        .unwrap();
    assert_eq!(metric.tenant_id, tenant.id);
    assert_eq!(metric.day, "2026-03-04");
    assert_eq!(metric.shipment_count, 1);
    assert_eq!(metric.revenue_cents, 0);
    let mut refunded = refunded;
    refunded
        .update()
        .status(InvoiceStatus::Paid)
        .exec(&mut main)
        .await?;
    execute(&app, rollup(), JobEnqueueOptions::default()).await?;
    let metrics = DailyMetric::all().exec(&mut analytics).await?;
    assert_eq!(metrics.len(), 1);
    assert_eq!(metrics[0].id, metric.id);
    assert_eq!(metrics[0].revenue_cents, 1250);
    Ok(())
}

#[tokio::test]
async fn rollup_catch_up_uses_the_scheduled_day() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let app = fixture(&pg.url, TestClock::new(now()))?.open().await?;
    let (tenant, _, _, _) = records(&app).await?;
    let runner = app.routine_runner().unwrap();
    runner.seed_cursor(TrackingSweep::NAME, now()).await?;
    runner
        .seed_cursor(
            DailyRollupTrigger::NAME,
            now() - SignedDuration::from_hours(96),
        )
        .await?;
    assert_eq!(runner.tick_once().await?, 3);
    let rows = OutboxEntry::filter(OutboxEntry::fields().job_name().eq(RollupDayMetrics::NAME))
        .order_by(OutboxEntry::fields().id().asc())
        .exec(&mut app.db())
        .await?;
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(process(&app).await?, ProcessOutcome::Acked { id: row.id });
    }
    let mut analytics = app.db_for::<AnalyticsDb>()?;
    let metrics = DailyMetric::all()
        .order_by(DailyMetric::fields().day().asc())
        .exec(&mut analytics)
        .await?;
    assert_eq!(
        metrics
            .iter()
            .map(|metric| (metric.tenant_id, metric.day.as_str(), metric.shipment_count))
            .collect::<Vec<_>>(),
        [
            (tenant.id, "2026-03-02", 0),
            (tenant.id, "2026-03-03", 0),
            (tenant.id, "2026-03-04", 1)
        ]
    );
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
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let clock = DeadlineClock::default();
    let config = config()?;
    let payments = PaymentGateway::boot(cadre::Config(config.require()?))?;
    let mailer = MailerService::boot(cadre::Config(config.require()?))?;
    let app = fixture(&pg.url, clock)?
        .replace(payments.clone())
        .replace(mailer.clone())
        .open()
        .await?;
    let (_, owner, _, invoice) = records(&app).await?;
    let invoice_id = invoice.id;
    let options = JobEnqueueOptions::default().max_age(SignedDuration::from_secs(1));
    let charge = enqueue(
        &app,
        ChargeInvoice {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
        },
        options.clone(),
    )
    .await?;
    let email = enqueue(
        &app,
        SendInvoiceEmail {
            tenant_id: Some(invoice.tenant_id),
            invoice_id,
            to: owner.email,
        },
        options,
    )
    .await?;
    assert_eq!(
        process(&app).await?,
        ProcessOutcome::DeadLettered { id: charge }
    );
    assert_eq!(
        process(&app).await?,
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
    assert!(payments.receipts().is_empty());
    assert!(mailer.sent_messages().is_empty());
    Ok(())
}

#[tokio::test]
async fn tenant_bound_bearer_only_authorizes_its_own_tenant() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    use cadre::{Action, AuthBackend, CredentialGrant, Decision, auth::TenantAction};
    use dispatch::{
        ApproveRefund, CancelShipmentAction, CreateShipmentAction, DailyMetricId, DispatchIdentity,
        DispatchScopes, ReadAnalyticsAction,
    };

    let app = fixture(&pg.url, TestClock::new(now()))?.open().await?;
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
    let auth = ManagedAuth::new(db.db(), DispatchIdentity);
    let issued = auth
        .issue_api_key(
            &owner,
            &DispatchScopes {
                shipments_write: true,
                billing_refund: true,
                analytics_read: true,
            },
            BearerLabel::new("test")?,
            Some(tenant_a.id),
            None,
            now(),
        )
        .await?;
    let bearer = auth
        .load_bearer(&BearerHash::from_raw(&issued.token))
        .await?
        .unwrap();
    assert_eq!(bearer.binding.tenant, Some(tenant_a.id));
    let grant = CredentialGrant::Bearer(&bearer.grant);
    for (tenant_id, status) in [
        (tenant_a.id, http::StatusCode::OK),
        (tenant_b.id, http::StatusCode::FORBIDDEN),
    ] {
        let request = http::Request::builder()
            .uri(format!(
                "http://127.0.0.1:4000/api/v1/tenants/{tenant_id}/analytics"
            ))
            .header(
                http::header::AUTHORIZATION,
                format!("Bearer {}", issued.token),
            )
            .body(topcoat::router::Body::empty())?;
        assert_eq!(app.router().handle(request).await.status(), status);
    }
    let tenant_id = tenant_a.id;
    let member = auth
        .load_membership(&tenant_id, &bearer.user)
        .await?
        .unwrap();
    shipment.tenant_id = tenant_id;
    invoice.tenant_id = tenant_id;
    let metric = DailyMetric {
        id: DailyMetricId::new(1).unwrap(),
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
    assert_eq!(decisions, [Decision::Allow; 6], "tenant {tenant_id}");
    Ok(())
}

#[tokio::test]
async fn api_key_rotation_preserves_scopes_from_latest_active_key() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    use dispatch::DispatchScopes;

    let clock = TestClock::new(now());
    let app = fixture(&pg.url, clock.clone())?.open().await?;
    let runtime = open_ops(&app, clock).await?;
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
        let key = CadreBearerToken::create()
            .tenant_id(Some(tenant.id.to_string()))
            .user_id(owner.id.to_string())
            .label(Some("ops".to_owned()))
            .token_hash(BearerHash::from_raw(fixture_token).to_hex())
            .grant_json(scopes_json.as_str())
            .revoked_at(revoked_at)
            .created_at(now())
            .exec(&mut db)
            .await?;
        prior_ids.push(key.id);
    }

    let raw = rotate_api_key(&runtime, tenant.id, BearerLabel::new("ops")?).await?;

    let fields = CadreBearerToken::fields();
    let keys = CadreBearerToken::filter(fields.tenant_id().eq(Some(tenant.id.to_string())))
        .filter(fields.label().eq(Some("ops".to_owned())))
        .exec(&mut db)
        .await?;
    assert_eq!(keys.len(), prior_ids.len() + 1);
    for id in prior_ids {
        let key = keys.iter().find(|key| key.id == id).unwrap();
        assert_eq!(key.revoked_at, Some(now()));
    }
    let replacement = keys.iter().find(|key| key.revoked_at.is_none()).unwrap();
    assert_eq!(replacement.grant_json, latest_scopes);
    assert_eq!(replacement.token_hash, BearerHash::from_raw(&raw).to_hex());
    Ok(())
}

#[tokio::test]
async fn dispatch_ops_operate_on_the_configured_databases() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let clock = TestClock::new(now());

    let app = fixture(&pg.url, clock.clone())?.open().await?;
    let runtime = open_ops(&app, clock.clone()).await?;
    assert!(runtime.service::<PaymentGateway>().is_err());
    let (tenant, owner, shipment, mut invoice) = records(&app).await?;
    let mut main = app.db();
    let mut analytics = app.db_for::<AnalyticsDb>()?;
    invoice
        .update()
        .status(InvoiceStatus::Paid)
        .exec(&mut main)
        .await?;

    let charge = ChargeInvoice {
        tenant_id: Some(invoice.tenant_id),
        invoice_id: invoice.id,
    };
    let default = JobEnqueueOptions::default();
    let other_job = enqueue(&app, rollup(), default.clone()).await?;
    let live_dead = enqueue(&app, charge.clone(), default.clone()).await?;
    let expired = enqueue(&app, charge, default.max_age(SignedDuration::from_secs(1))).await?;
    for id in [live_dead, expired, other_job] {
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
    let report = runtime
        .requeue_dead(cadre::DeadFilter {
            job_name: Some(ChargeInvoice::NAME.to_owned()),
            limit: 1.try_into()?,
        })
        .await?;
    assert_eq!(report.requeued, 1);
    let requeued = outbox(&app, live_dead).await?;
    assert_eq!(requeued.state, OutboxState::Ready);
    assert_eq!(requeued.attempt, 1);
    assert!(requeued.last_error.is_none());
    assert_eq!(outbox(&app, expired).await?.state, OutboxState::Dead);
    assert_eq!(outbox(&app, other_job).await?.state, OutboxState::Dead);
    let report = runtime
        .requeue_dead(cadre::DeadFilter {
            job_name: None,
            limit: 50.try_into()?,
        })
        .await?;
    assert_eq!(report.requeued, 1);
    assert_eq!(outbox(&app, other_job).await?.state, OutboxState::Ready);
    assert_eq!(outbox(&app, expired).await?.state, OutboxState::Dead);

    for _ in 0..2 {
        backfill_metrics(&runtime, tenant.id, 2).await?;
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
    let untouched = CadreBearerToken::create()
        .tenant_id(Some(other_tenant.id.to_string()))
        .user_id(owner.id.to_string())
        .label(Some("ops".to_owned()))
        .token_hash(other_hash.clone())
        .grant_json("{}")
        .created_at(now())
        .exec(&mut main)
        .await?;
    rotate_api_key(&runtime, tenant.id, BearerLabel::new("ops")?).await?;
    let key_fields = CadreBearerToken::fields();
    let first = CadreBearerToken::filter(key_fields.tenant_id().eq(Some(tenant.id.to_string())))
        .first()
        .exec(&mut main)
        .await?
        .unwrap();
    rotate_api_key(&runtime, tenant.id, BearerLabel::new("ops")?).await?;
    let keys = CadreBearerToken::filter(key_fields.tenant_id().eq(Some(tenant.id.to_string())))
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
    assert_eq!(replacement.user_id, owner.id.to_string());
    assert_eq!(replacement.label.as_deref(), Some("ops"));
    assert_ne!(replacement.token_hash, first.token_hash);
    assert_eq!(replacement.token_hash.len(), other_hash.len());
    assert!(
        replacement
            .token_hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    );
    assert!(
        CadreBearerToken::get_by_id(&mut main, untouched.id)
            .await?
            .revoked_at
            .is_none()
    );

    enqueue_sync(runtime.db()?, runtime.jobs()?, shipment.id).await?;
    let sync = OutboxEntry::filter(OutboxEntry::fields().job_name().eq(SyncShipment::NAME))
        .first()
        .exec(&mut main)
        .await?
        .unwrap();
    let job: SyncShipment = serde_json::from_str(&sync.payload_json)?;
    assert_eq!(sync.state, OutboxState::Ready);
    assert_eq!(sync.queue, "default");
    assert_eq!(sync.run_at, clock.now_utc());
    assert_eq!(job.shipment_id, shipment.id);
    assert_eq!(job.tenant_id, tenant.id);

    let mut output = Vec::new();
    audit_summary(&runtime, 1, &mut output).await?;
    let output = String::from_utf8(output)?;
    assert!(output.contains("main shipments=1 invoices=1"));
    assert!(output.contains("analytics daily_metrics=2 telemetry_events=0"));
    assert_eq!(
        output
            .lines()
            .filter(|line| line.starts_with("job "))
            .count(),
        1
    );
    assert!(output.contains(SyncShipment::NAME));
    assert_eq!(DailyMetric::all().count().exec(&mut analytics).await?, 2);
    assert_eq!(OutboxEntry::all().count().exec(&mut main).await?, 4);
    Ok(())
}

#[tokio::test]
async fn filtered_analytics_worker_delivers_without_payment_secrets() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    struct UnrelatedDb;
    impl cadre::Database for UnrelatedDb {
        const NAME: &'static str = "unrelated";
    }

    let temp = tempfile::tempdir()?;
    let app = fixture(&pg.url, TestClock::new(now()))?.open().await?;
    let scope = open_ops(&app, TestClock::new(cadre::SystemClock.now_utc())).await?;
    let mut main = scope.db()?;
    Tenant::create()
        .name("analytics tenant")
        .exec(&mut main)
        .await?;
    let mut tx = main.begin().await?;
    let id = scope.jobs()?.enqueue_in(&mut tx, rollup()).await?;
    tx.commit().await?;

    let source =
        test_config::for_runtime(&app).replace("dev-payments-key", "${secret:unused_payment_key}");
    let unrelated = temp.path().join("unrelated-socket");
    let config = temp.path().join("cadre.toml");
    std::fs::write(
        &config,
        format!(
            "{source}\n[databases.unrelated]\nurl='postgresql:///postgres?host={}'\n",
            unrelated.display()
        ),
    )?;
    std::fs::write(temp.path().join("cadre.secrets.toml"), "invalid TOML [[[")?;
    let worker = dispatch::app()
        .database::<UnrelatedDb>(cadre::Schema::postgres(
            toasty::ModelSet::new,
            Default::default(),
        ))
        .run_with(
            [
                "dispatch",
                "--config",
                config.to_str().unwrap(),
                "worker",
                "--only",
                RollupDayMetrics::NAME,
            ],
            Vec::new(),
        );
    let delivery = async {
        while OutboxEntry::get_by_id(&mut main, id).await?.state != OutboxState::Done {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<(), cadre::Error>(())
    };
    tokio::select! {
        result = worker => panic!("worker exited before delivery: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), delivery) => result??,
    }
    assert!(!unrelated.exists());
    assert_eq!(
        DailyMetric::all()
            .count()
            .exec(&mut scope.database::<AnalyticsDb>()?)
            .await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn tracking_sweep_records_a_cursor_with_only_the_primary_database() -> Result<()> {
    let Some(pg) = support::Postgres::start()? else {
        return Ok(());
    };
    let temp = tempfile::tempdir()?;
    let app = fixture(&pg.url, TestClock::new(now()))?.open().await?;
    let analytics = temp.path().join("unused-socket");
    let main = app
        .config()
        .unwrap()
        .database()
        .url
        .as_ref()
        .unwrap()
        .expose();
    let source = test_config::with_targets(
        main,
        &format!("postgresql:///postgres?host={}", analytics.display()),
    )
    .replace("dev-payments-key", "${secret:unused_payment_key}");
    let config = temp.path().join("cadre.toml");
    std::fs::write(&config, source)?;
    std::fs::write(temp.path().join("cadre.secrets.toml"), "invalid TOML [[[")?;
    let document =
        ConfigDocument::from_toml_str_with_env(&std::fs::read_to_string(&config)?, None, |_| None)?;
    let scope = dispatch::app()
        .runtime()
        .config_document(document)
        .database::<PrimaryDb>()
        .open()
        .await?;
    let mut db = scope.db()?;
    let sweep = dispatch::app().run_with(
        [
            "dispatch",
            "--config",
            config.to_str().unwrap(),
            "worker",
            "--only",
            TrackingSweep::NAME,
        ],
        Vec::new(),
    );
    let first_cursor = async {
        while cadre::data::CronCursor::all().count().exec(&mut db).await? == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<(), cadre::Error>(())
    };
    tokio::select! {
        result = sweep => panic!("tracking sweep exited before persisting a cursor: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), first_cursor) => result??,
    }
    assert!(!analytics.exists());
    Ok(())
}

#[tokio::test]
async fn describe_tree_tracks_checked_dispatch_dependencies_offline() -> Result<()> {
    use dispatch::{AppRoutes, Carrier, DispatchHttp, FraudScorer, Mailer, Payments};
    use std::any::type_name;

    let dir = tempfile::tempdir()?;
    let config = dir.path().join("cadre.toml");
    let base = test_config::with_targets(
        "postgresql://offline/main",
        "postgresql://offline/analytics",
    );
    std::fs::write(&config, &base)?;
    let args = [
        "dispatch",
        "--config",
        config.to_str().unwrap(),
        "--secrets",
        "missing.toml",
        "describe",
        "--tree",
    ];
    let mut human = Vec::new();
    app().run_with(args, &mut human).await?;
    let human = String::from_utf8(human)?;
    for expected in [
        "Shipping",
        "Audit",
        "needs service Audit::AuditSink",
        "enqueues SyncShipment",
        "limit Carrier (carrier) max=4",
        "priority=low cap=2 limit=carrier",
    ] {
        assert!(human.contains(expected), "{human}");
    }

    std::fs::write(
        &config,
        format!(
            "{base}\n[limits.carrier]\nmax = 7\n[jobs.policy.\"dispatch.sync_shipment\"]\nconcurrency = 3\n"
        ),
    )?;
    let json = || async {
        let mut bytes = Vec::new();
        app()
            .run_with(args.into_iter().chain(["--json"]), &mut bytes)
            .await
            .unwrap();
        String::from_utf8(bytes).unwrap()
    };
    let output = json().await;
    assert_eq!(output, json().await);
    for private in ["postgresql", "dev-carrier-token", config.to_str().unwrap()] {
        assert!(!output.contains(private));
    }
    let tree: serde_json::Value = serde_json::from_str(&output)?;
    let node = |ty: &str| {
        tree["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["rust_type"] == ty)
            .unwrap()
    };
    for (ty, domain) in [
        (type_name::<PrimaryDb>(), "root"),
        (type_name::<AnalyticsDb>(), "root"),
        (type_name::<AppRoutes>(), "root"),
        (type_name::<DispatchHttp>(), "root"),
        (type_name::<PaymentGateway>(), "Billing"),
        (type_name::<Payments>(), "Billing"),
        (type_name::<ProcessPaymentWebhook>(), "Billing"),
        (type_name::<IssueRefund>(), "Billing"),
        (type_name::<ChargeInvoice>(), "Billing"),
        (type_name::<FraudScorer>(), "Shipping"),
        (type_name::<CarrierClient>(), "Shipping"),
        (type_name::<Carrier>(), "Shipping"),
        (type_name::<CreateShippingLabel>(), "Shipping"),
        (type_name::<SyncShipment>(), "Shipping"),
        (type_name::<CancelShipment>(), "Shipping"),
        (type_name::<TrackingSweep>(), "Shipping"),
        (type_name::<MailerService>(), "Notifications"),
        (type_name::<Mailer>(), "Notifications"),
        (type_name::<SendShipmentAlert>(), "Notifications"),
        (type_name::<SendInvoiceEmail>(), "Notifications"),
        (type_name::<RollupDayMetrics>(), "Reporting"),
        (type_name::<DailyRollupTrigger>(), "Reporting"),
        (type_name::<AuditSink>(), "Audit"),
        (type_name::<PruneAuditTrail>(), "Audit"),
    ] {
        assert_eq!(node(ty)["domain"], domain, "{ty}");
    }
    assert_eq!(node(type_name::<dispatch::Carrier>())["max"], 7);
    assert_eq!(node(type_name::<CreateShippingLabel>())["cap"], 7);
    let sync = node(type_name::<SyncShipment>());
    assert_eq!(sync["domain"], "Shipping");
    assert_eq!(sync["priority"], "low");
    assert_eq!(sync["cap"], 3);
    assert_eq!(sync["limit"], "carrier");
    let edge = |owner: &str, kind: &str, target: &str| {
        tree["edges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["owner"] == owner && e["kind"] == kind && e["target"] == target)
            .unwrap()
    };
    assert_eq!(
        edge(
            type_name::<SyncShipment>(),
            "service",
            type_name::<AuditSink>()
        )["target_domain"],
        "Audit"
    );
    assert_eq!(
        edge(
            type_name::<TrackingSweep>(),
            "enqueue",
            type_name::<SyncShipment>()
        )["owner_domain"],
        "Shipping"
    );
    assert_eq!(
        edge(
            type_name::<dispatch::DispatchHttp>(),
            "service",
            type_name::<AuditSink>()
        )["target_domain"],
        "Audit"
    );
    for (kind, target, domain) in [
        ("database", type_name::<PrimaryDb>(), "root"),
        ("database", type_name::<AnalyticsDb>(), "root"),
        (
            "auth",
            type_name::<ManagedAuth<dispatch::DispatchIdentity>>(),
            "root",
        ),
        ("service", type_name::<PaymentGateway>(), "Billing"),
        ("enqueue", type_name::<IssueRefund>(), "Billing"),
        ("enqueue", type_name::<ProcessPaymentWebhook>(), "Billing"),
        ("service", type_name::<FraudScorer>(), "Shipping"),
        ("enqueue", type_name::<CreateShippingLabel>(), "Shipping"),
    ] {
        let dependency = edge(type_name::<AppRoutes>(), kind, target);
        assert_eq!(dependency["owner_domain"], "root");
        assert_eq!(dependency["target_domain"], domain, "{target}");
    }
    for (owner, domain) in [
        (type_name::<ProcessPaymentWebhook>(), "Billing"),
        (type_name::<RollupDayMetrics>(), "Reporting"),
    ] {
        let dependency = edge(owner, "service", type_name::<AuditSink>());
        assert_eq!(dependency["owner_domain"], domain);
        assert_eq!(dependency["target_domain"], "Audit");
    }
    Ok(())
}

#[tokio::test]
async fn describe_models_reports_dispatch_schema_ownership_offline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("cadre.toml");
    std::fs::write(
        &config,
        test_config::with_targets(
            "postgresql://offline/main",
            "postgresql://offline/analytics",
        ),
    )?;
    let mut output = Vec::new();
    app()
        .run_with(
            [
                "dispatch",
                "--config",
                config.to_str().unwrap(),
                "--secrets",
                "missing.toml",
                "describe",
                "--models",
                "--json",
            ],
            &mut output,
        )
        .await?;
    let report: serde_json::Value = serde_json::from_slice(&output)?;
    assert_eq!(report["package"], "dispatch");
    let models = report["models"].as_array().unwrap();
    assert_eq!(models.len(), 7);
    for (model, (name, table, owner)) in models.iter().zip([
        ("Account", "accounts", "main"),
        ("DailyMetric", "daily_metrics", "analytics"),
        ("Invoice", "invoices", "main"),
        ("Membership", "memberships", "main"),
        ("Shipment", "shipments", "main"),
        ("TelemetryEvent", "telemetry_events", "analytics"),
        ("Tenant", "tenants", "main"),
    ]) {
        assert_eq!(model["name"], name);
        assert_eq!(model["table"], table);
        assert_eq!(model["owners"], serde_json::json!([owner]));
        assert_eq!(model["candidate"], true);
        assert!(model["advisory"].is_null());
    }
    assert!(!String::from_utf8(output)?.contains("postgresql://"));
    Ok(())
}
