use cadre::{
    ActorId, CancellationToken, FromCx, MigrationSet,
    data::garde::{Path, Report, Validate},
    jobs::{JobAuthKind, ProcessOutcome},
    prelude::*,
    toasty::{ModelSet, sql},
    topcoat::router::{Body, request::Request},
};
use serde::{Deserialize, Serialize};

const SCHEMA: Schema = Schema::sqlite(ModelSet::new, MigrationSet::new(&[]));

#[derive(Clone)]
struct Brand(&'static str);

impl define::Service for Brand {
    type Inputs = ();
    fn boot(_: ()) -> Result<Self> {
        Ok(Self("Cadre"))
    }
}

struct Budget;
impl Limit for Budget {
    const NAME: &'static str = "notifications";
}

#[derive(Deserialize)]
struct Refund {
    amount: u32,
    commit: bool,
}

impl Validate for Refund {
    type Context = ();
    fn validate_into(&self, _: &(), path: &mut dyn FnMut() -> Path, report: &mut Report) {
        if self.amount == 0 {
            report.append(path(), cadre::data::garde::Error::new("zero refund"));
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Notify {
    request: String,
    message: String,
}

impl define::Job for Notify {
    type Inputs = Service<Brand>;
    const NAME: &'static str = "notify";

    async fn run(self, cx: &JobCx, delivery: Delivery, brand: Self::Inputs) -> Result<()> {
        assert_eq!(self.message, format!("{} refunded 42", brand.0));
        assert_eq!(cx.caused_by_request_id(), Some(self.request.as_str()));
        assert_eq!(cx.auth().kind(), JobAuthKind::Delegated(&ActorId::new("7")));
        assert_eq!(delivery.max_attempts(), 2);
        Ok(())
    }
}

type Dependencies = (Db, Service<Brand>, Job<Notify>);

async fn refund(
    cx: &Cx,
    (mut conn, brand, notify): Dependencies,
    input: ValidatedForm<Refund>,
) -> Result<&'static str> {
    let mut tx = conn.begin().await?;
    sql::statement("INSERT INTO refunds (id) VALUES (1)")
        .exec(&mut tx)
        .await?;
    let job = Notify {
        request: cx.request_id().unwrap().to_string(),
        message: format!("{} refunded {}", brand.0, input.amount),
    };
    if input.commit {
        notify
            .delegated(ActorId::new("7"))
            .enqueue_with(&mut tx, job, JobEnqueueOptions::default().max_attempts(2))
            .await?;
        tx.commit().await?;
    } else {
        notify.enqueue(&mut tx, job).await?;
        tx.rollback().await?;
    }
    Ok("ok")
}

struct AppRoutes(Scope);
impl Default for AppRoutes {
    fn default() -> Self {
        Self(Scope::root())
    }
}
impl TypedRouteTree for AppRoutes {
    type Needs = RouteNeeds<Dependencies>;
    fn root_scope(&self) -> &Scope {
        &self.0
    }
    fn mount_typed(self, router: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        router.mount(
            self.0
                .lit("refund")
                .post()
                .route_deps(refund)
                .format(Format::Html),
        )
    }
}

#[tokio::test]
async fn validated_refund_and_notification_commit_together() -> Result<()> {
    let runtime = cadre::app!()
        .concurrency::<Budget>(2, |g| g.job::<Notify>(Priority::High))
        .service::<Brand>()
        .database::<PrimaryDb>(SCHEMA)
        .routes::<AppRoutes>()
        .test()
        .open()
        .await?;
    let mut db = runtime.db().raw().unwrap();
    sql::statement("CREATE TABLE refunds (id INTEGER PRIMARY KEY)")
        .exec(&mut db)
        .await?;
    let worker = runtime.admission().unwrap();
    for (form, status, rows) in [
        ("amount=0&commit=true", 422, 0),
        ("amount=42&commit=false", 200, 0),
        ("amount=42&commit=true", 200, 1),
    ] {
        let request = Request::post("/refund")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(form))?;
        assert_eq!(runtime.router().handle(request).await.status(), status);
        assert_eq!(
            sql::query("SELECT id FROM refunds")
                .exec(&mut db)
                .await?
                .len(),
            rows
        );
        assert_eq!(
            sql::query("SELECT id FROM cadre_outbox")
                .exec(&mut db)
                .await?
                .len(),
            rows
        );
    }
    let outcome = worker.process_one(CancellationToken::new()).await?;
    assert!(
        matches!(outcome, ProcessOutcome::Acked { .. }),
        "{outcome:?}"
    );
    Ok(())
}

#[tokio::test]
async fn checked_routes_accept_mixed_direct_and_module_registrations() -> Result<()> {
    struct Cleanup;
    impl define::Module for Cleanup {
        type Registrations = Job<cadre::PurgeExpiredFlash>;
    }

    let plan = cadre::app!()
        .job::<cadre::PurgeExpiredIdempotency>()
        .max_concurrent(0)
        .concurrency::<Budget>(3, |group| {
            group.job::<Notify>(Priority::High).max_concurrent(2)
        })
        .module::<Cleanup>()
        .service::<Brand>()
        .database::<PrimaryDb>(SCHEMA);
    type Registrations = (
        Job<cadre::PurgeExpiredIdempotency>,
        cadre::InlineGroup<Budget, (Job<Notify>,)>,
        Cleanup,
        Service<Brand>,
        Db<PrimaryDb>,
    );
    let _: &AppPlan<Registrations> = &plan;
    let runtime = plan.routes::<AppRoutes>().test().open().await?;
    let description = runtime.describe();
    let jobs: Vec<_> = description
        .jobs
        .iter()
        .map(|job| (job.name.as_str(), job.limit, job.cap))
        .collect();
    use cadre::define::Job as _;
    assert_eq!(
        jobs,
        [
            (cadre::PurgeExpiredFlash::NAME, None, Some(1)),
            (cadre::PurgeExpiredIdempotency::NAME, None, Some(0)),
            (Notify::NAME, Some(Budget::NAME), Some(2)),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn standalone_and_capped_registrations_provide_the_job() -> Result<()> {
    let apps = [
        cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .provide(Brand("A"))
            .job::<Notify>()
            .routes_typed_with::<AppRoutes, _>(|boot| {
                assert_eq!(boot.service::<Brand>()?.0, "A");
                Ok(AppRoutes::default())
            }),
        cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .service::<Brand>()
            .job::<Notify>()
            .max_concurrent(1)
            .routes::<AppRoutes>(),
        cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .service::<Brand>()
            .concurrency::<Budget>(2, |g| g.job::<Notify>(Priority::Normal).max_concurrent(1))
            .routes::<AppRoutes>(),
    ];
    for app in apps {
        let runtime = app.test().open().await?;
        assert_eq!(runtime.jobs().registered_jobs().len(), 1);
    }
    Ok(())
}

#[test]
fn twelve_extractors_preserve_their_needs() {
    fn check<T: FromCx<Needs = RouteNeeds<Dependencies>>>() {}
    check::<(
        (),
        (),
        (),
        Db,
        (),
        (),
        (),
        Service<Brand>,
        (),
        (),
        (),
        Job<Notify>,
    )>();
}
