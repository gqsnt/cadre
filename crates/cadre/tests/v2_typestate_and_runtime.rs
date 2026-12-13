use cadre::define::Job as _;
use cadre::define::Routine as _;
use cadre::{
    ConfigDocument, CxUntypedExt, DefaultQueue, On, Queue,
    blueprint::modules::{Capped, Concurrency, High, Job, Low, Module, Normal},
    jobs::{JobAuthKind, ProcessOutcome},
    topcoat::router::{Body, request::Request},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use cadre::{MigrationSet, prelude::*, toasty::ModelSet};
use serde::{Deserialize, Serialize};

const SCHEMA: Schema = Schema::sqlite(ModelSet::new, MigrationSet::new(&[]));

struct Routes(Scope);
impl Default for Routes {
    fn default() -> Self {
        Self(Scope::root())
    }
}
impl TypedRouteTree for Routes {
    type Needs = cadre::Nil;

    fn root_scope(&self) -> &Scope {
        &self.0
    }

    fn mount_typed(self, builder: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        builder
    }
}

#[derive(Clone)]
struct Client(String);
impl define::Service for Client {
    type Inputs = (Service<String>, (Db<PrimaryDb>,));
    fn boot((value, _): Self::Inputs) -> Result<Self> {
        Ok(Self(value.into_inner()))
    }
}
struct Budget;
impl Limit for Budget {
    const NAME: &'static str = "budget";
}

#[derive(Serialize, Deserialize)]
struct Message;
impl define::Job for Message {
    type Inputs = Service<Client>;
    const NAME: &'static str = "message";
    async fn run(self, _: &JobCx, _: Delivery, _: Self::Inputs) -> Result<()> {
        Ok(())
    }
}

struct Refresh;
impl define::Routine for Refresh {
    type Inputs = (Service<Client>, Job<Message>);
    const NAME: &'static str = "refresh";
    fn boot((client, _): Self::Inputs) -> Result<Self> {
        assert_eq!(client.0, "fake");
        Ok(Self)
    }
    async fn tick(&self, _: &RoutineCx, _: &mut Tick<'_>) -> Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn reverse_wiring_and_group_inputs() {
    let runtime = cadre::app!()
        .concurrency::<Budget>(2, |g| {
            g.job::<Message>(Priority::High)
                .job::<cadre::PurgeExpiredFlash>(Priority::Low)
                .max_concurrent(1)
        })
        .routine::<Refresh>(Cadence::every_hours(1))
        .service::<Client>()
        .provide::<String>("fake".into())
        .database::<PrimaryDb>(SCHEMA)
        .routes::<Routes>()
        .test()
        .open()
        .await
        .unwrap();
    assert!(runtime.admission().is_some());
    assert_eq!(runtime.jobs().registered_jobs().len(), 2);
    assert!(runtime.routine_runner().is_some());
}

mod shipping {
    use super::*;

    pub(super) type Registrations = (
        Concurrency<
            Budget,
            4,
            (
                High<Message>,
                (
                    Capped<Low<Trace>, 2>,
                    Capped<Normal<cadre::PurgeExpiredFlash>, 0>,
                ),
            ),
        >,
    );
}

struct Shipping;
impl Module for Shipping {
    type Registrations = (shipping::Registrations, Job<cadre::PurgeExpiredIdempotency>);
}

enum Clients {}
impl Module for Clients {
    type Registrations = Service<Client>;
}

struct AnalyticsDb;
impl Database for AnalyticsDb {
    const NAME: &'static str = "analytics";
}

#[tokio::test]
async fn plan_bindings_show_only_installed_steps() -> Result<()> {
    use cadre::blueprint::modules::Provide;
    use std::any::{type_name, type_name_of_val};

    let app = cadre::app!();
    assert_eq!(type_name_of_val(&app), type_name::<AppPlan>());
    let app = app.database::<PrimaryDb>(SCHEMA);
    assert_eq!(
        type_name_of_val(&app),
        type_name::<AppPlan<(Db<PrimaryDb>,)>>()
    );
    let app = app.database::<AnalyticsDb>(SCHEMA);
    assert_eq!(
        type_name_of_val(&app),
        type_name::<AppPlan<(Db<PrimaryDb>, Db<AnalyticsDb>)>>()
    );
    let app = app.module::<Clients>();
    assert_eq!(
        type_name_of_val(&app),
        type_name::<AppPlan<(Db<PrimaryDb>, Db<AnalyticsDb>, Clients)>>()
    );
    let app = app.module::<Shipping>();
    assert_eq!(
        type_name_of_val(&app),
        type_name::<AppPlan<(Db<PrimaryDb>, Db<AnalyticsDb>, Clients, Shipping)>>()
    );
    let app = app.provide(String::from("fake"));
    assert_eq!(
        type_name_of_val(&app),
        type_name::<
            AppPlan<(
                Db<PrimaryDb>,
                Db<AnalyticsDb>,
                Clients,
                Shipping,
                Provide<String>
            )>,
        >()
    );
    #[derive(Clone)]
    struct Stores;
    impl define::Service for Stores {
        type Inputs = (Db, Db<AnalyticsDb>);
        fn boot((primary, analytics): Self::Inputs) -> Result<Self> {
            assert!(!primary.raw()?.schema().app.models.is_empty());
            assert!(analytics.raw()?.schema().app.models.is_empty());
            Ok(Self)
        }
    }
    let app = app
        .routine::<Refresh>(Cadence::every_hours(1))
        .service::<Stores>()
        .routes_typed_with(|boot| {
            boot.service::<Stores>()?;
            assert_eq!(boot.service::<Client>()?.0, "fake");
            Ok(Routes::default())
        });
    assert_eq!(app.debug_fallback_dir(), cadre::app!().debug_fallback_dir());
    assert_eq!(app.debug_fallback_dir().is_some(), cfg!(debug_assertions));
    let runtime = app
        .test()
        .config_document(document(
            "[databases.analytics]\nmemory=true\nauto_schema=true",
        ))
        .open()
        .await?;
    runtime.db_for::<PrimaryDb>()?;
    runtime.db_for::<AnalyticsDb>()?;
    Ok(())
}

#[tokio::test]
async fn plan_replays_across_tuple_chunks() -> Result<()> {
    struct Services<T>(std::marker::PhantomData<T>);
    impl<T: define::Service<Inputs: cadre::InputNeeds>> Module for Services<T> {
        type Registrations = Service<T>;
    }

    let app = cadre::app!()
        .module::<Shipping>()
        .routine::<Refresh>(Cadence::every_hours(1))
        .provide(1_u8)
        .provide(2_u16)
        .provide(3_u32)
        .provide(4_u64)
        .provide(5_i8)
        .provide(6_i16)
        .provide(7_i32)
        .provide(8_i64)
        .module::<Services<Client>>()
        .provide(String::from("fake"))
        .database::<PrimaryDb>(SCHEMA);
    let runtime = app
        .routes_typed_with(|boot| {
            assert_eq!(boot.service::<u8>()?, 1);
            assert_eq!(boot.service::<i64>()?, 8);
            assert_eq!(boot.service::<Client>()?.0, "fake");
            Ok(Routes::default())
        })
        .test()
        .open()
        .await?;
    assert!(runtime.routine_runner().is_some());
    Ok(())
}

#[path = "support/test_dir.rs"]
mod test_dir;

async fn registration_tree(app: App) -> Result<serde_json::Value> {
    let dir = test_dir::TestDir::new();
    let config = dir.write(
        "cadre.toml",
        "[app]\nprofile='test'\n[databases.main]\nmemory=true\nauto_schema=true",
    );
    let mut output = Vec::new();
    app.run_with(
        [
            "app",
            "--config",
            config.to_str().unwrap(),
            "describe",
            "--tree",
            "--json",
        ],
        &mut output,
    )
    .await?;
    Ok(serde_json::from_slice(&output)?)
}

#[tokio::test]
async fn register_preserves_tuple_order_without_adding_domains() -> Result<()> {
    let app = cadre::app!()
        .register::<(
            shipping::Registrations,
            (Service<Client>, Job<cadre::PurgeExpiredIdempotency>),
        )>()
        .provide(String::from("fake"))
        .database::<PrimaryDb>(SCHEMA)
        .routes::<Routes>();
    let tree = registration_tree(app).await?;
    let nodes = tree["nodes"].as_array().unwrap();
    assert!(nodes.iter().all(|node| node["domain"] == "root"));
    let kinds: Vec<_> = nodes
        .iter()
        .map(|node| node["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "limit", "job", "job", "job", "service", "job", "provided", "database", "routes",
            "routine", "routine"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn plan_preserves_registration_order_and_root_labels() -> Result<()> {
    let app = cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .module::<Shipping>()
        .routine::<Refresh>(Cadence::every_hours(1))
        .module::<Clients>()
        .provide(String::from("fake"))
        .routes::<Routes>();
    let tree = registration_tree(app).await?;
    let nodes = tree["nodes"].as_array().unwrap();
    let registrations: Vec<_> = nodes
        .iter()
        .map(|node| {
            (
                node["kind"].as_str().unwrap(),
                node["domain"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        registrations,
        [
            ("database", "root"),
            ("limit", "Shipping"),
            ("job", "Shipping"),
            ("job", "Shipping"),
            ("job", "Shipping"),
            ("job", "Shipping"),
            ("routine", "root"),
            ("service", "Clients"),
            ("provided", "root"),
            ("routes", "root"),
            // Finalization adds the two default housekeeping routines.
            ("routine", "root"),
            ("routine", "root"),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn direct_plan_service_and_module_resolve_in_either_order() -> Result<()> {
    #[derive(Clone)]
    struct Report(String);
    impl define::Service for Report {
        type Inputs = Service<Client>;

        fn boot(client: Self::Inputs) -> Result<Self> {
            Ok(Self(client.into_inner().0))
        }
    }

    struct Reporting;
    impl define::Module for Reporting {
        type Registrations = (Service<Report>, Job<Message>);
    }

    let empty = cadre::app!();
    let size = std::mem::size_of_val(&empty);
    let direct: AppPlan<(cadre::Service<Client>,)> = empty.service::<Client>();
    assert_eq!(std::mem::size_of_val(&direct), size);
    let bound: App = cadre::app!()
        .service::<Client>()
        .module::<Reporting>()
        .routine::<Refresh>(Cadence::every_hours(1))
        .provide(String::from("fake"))
        .database::<PrimaryDb>(SCHEMA)
        .bind_routes(|r: Routes| RouteSet::new(&r.0));
    for app in [
        bound,
        direct
            .module::<Reporting>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .provide(String::from("fake"))
            .database::<PrimaryDb>(SCHEMA)
            .routes_typed_with(|boot| {
                assert_eq!(boot.service::<Report>()?.0, "fake");
                Ok(Routes::default())
            }),
        cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .provide(String::from("fake"))
            .module::<Reporting>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .service::<Client>()
            .routes::<Routes>(),
    ] {
        let runtime = app.test().open().await?;
        assert!(runtime.routine_runner().is_some());
        assert!(
            runtime
                .describe()
                .routines
                .iter()
                .any(|r| r.name == Refresh::NAME)
        );
    }
    Ok(())
}

#[tokio::test]
async fn named_modules_compose_in_both_orders() -> Result<()> {
    for app in [
        cadre::app!()
            .register::<(
                Service<Client>,
                shipping::Registrations,
                Capped<Job<cadre::PurgeExpiredIdempotency>, 1>,
            )>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .provide(String::from("fake"))
            .database::<PrimaryDb>(SCHEMA)
            .routes::<Routes>(),
        cadre::app!()
            .into_builder()
            .register::<(
                shipping::Registrations,
                (Service<Client>, Job<cadre::PurgeExpiredIdempotency>),
            )>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .provide(String::from("fake"))
            .database::<PrimaryDb>(SCHEMA)
            .routes::<Routes>(),
        cadre::app!()
            .module::<Shipping>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .provide(String::from("fake"))
            .module::<Clients>()
            .database::<PrimaryDb>(SCHEMA)
            .routes::<Routes>(),
        cadre::app!()
            .module::<Clients>()
            .database::<PrimaryDb>(SCHEMA)
            .module::<Shipping>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .provide(String::from("fake"))
            .routes_typed_with(|boot| {
                assert_eq!(boot.service::<Client>()?.0, "fake");
                Ok(Routes::default())
            }),
        cadre::app!()
            .into_builder()
            .module::<Shipping>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .provide(String::from("fake"))
            .module::<Clients>()
            .database::<PrimaryDb>(SCHEMA)
            .routes::<Routes>(),
        cadre::app!()
            .into_builder()
            .module::<Clients>()
            .database::<PrimaryDb>(SCHEMA)
            .module::<Shipping>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .provide(String::from("fake"))
            .routes_typed_with(|boot| {
                assert_eq!(boot.service::<Client>()?.0, "fake");
                Ok(Routes::default())
            }),
    ] {
        let runtime = app.test().open().await?;
        assert!(runtime.routine_runner().is_some());
        let description = runtime.describe();
        assert_eq!(description.jobs.len(), 4);
        for (name, priority, limit, cap) in [
            (Message::NAME, "high", Some(Budget::NAME), 4),
            (Trace::NAME, "low", Some(Budget::NAME), 2),
            (
                <cadre::PurgeExpiredFlash as define::Job>::NAME,
                "normal",
                Some(Budget::NAME),
                0,
            ),
            (
                <cadre::PurgeExpiredIdempotency as define::Job>::NAME,
                "normal",
                None,
                1,
            ),
        ] {
            let job = description
                .jobs
                .iter()
                .find(|job| job.name == name)
                .unwrap();
            assert_eq!(
                (job.priority, job.limit, job.cap),
                (priority, limit, Some(cap))
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn named_module_accepts_inline_service_before_or_after_and_provided_service() -> Result<()> {
    struct GroupedMessage;
    impl Module for GroupedMessage {
        type Registrations = Concurrency<Budget, 4, (High<Message>,)>;
    }
    struct Cleanup;
    impl Limit for Cleanup {
        const NAME: &'static str = "cleanup";
    }

    for app in [
        cadre::app!()
            .service::<Client>()
            .module::<GroupedMessage>()
            .concurrency::<Cleanup>(3, |g| g.job::<Trace>(Priority::Low))
            .provide(String::from("fake"))
            .database::<PrimaryDb>(SCHEMA)
            .routes::<Routes>(),
        cadre::app!()
            .concurrency::<Cleanup>(3, |g| g.job::<Trace>(Priority::Low))
            .module::<GroupedMessage>()
            .service::<Client>()
            .provide(String::from("fake"))
            .database::<PrimaryDb>(SCHEMA)
            .routes::<Routes>(),
        cadre::app!()
            .module::<GroupedMessage>()
            .provide(Client("fake".into()))
            .job::<Trace>()
            .database::<PrimaryDb>(SCHEMA)
            .routes_typed_with(|_| Ok(Routes::default())),
    ] {
        let runtime = app.test().open().await?;
        let description = runtime.describe();
        assert_eq!(description.jobs.len(), 2);
        let grouped = description
            .jobs
            .iter()
            .find(|job| job.name == Message::NAME)
            .unwrap();
        assert_eq!((grouped.limit, grouped.cap), (Some(Budget::NAME), Some(4)));
    }
    Ok(())
}

#[tokio::test]
async fn invalid_cadence_survives_plan_replay() {
    let error = cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .routine::<cadre::PurgeExpiredFlash>(Cadence::every_secs(0))
        .routes::<Routes>()
        .test()
        .clock(cadre::TestClock::new(cadre::jiff::Timestamp::UNIX_EPOCH))
        .open()
        .await
        .expect_err("an invalid explicit cadence must fail at startup");
    assert!(
        error
            .to_string()
            .contains("interval must be strictly positive"),
        "{error}"
    );
}

#[tokio::test]
async fn explicit_purge_replaces_only_its_automatic_schedule() -> Result<()> {
    let clock = cadre::TestClock::new("2026-07-01T10:00:00Z".parse().unwrap());
    let cadence = Cadence::every_minutes(7).run_on_startup();
    let expected = format!("{cadence:?}");
    let runtime = cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .routine::<cadre::PurgeExpiredFlash>(cadence)
        .routes::<Routes>()
        .test()
        .clock(clock.clone())
        .open()
        .await?;
    let description = runtime.describe();
    assert_eq!(description.routines.len(), 2);
    let explicit = description
        .routines
        .iter()
        .find(|r| r.name == <cadre::PurgeExpiredFlash as define::Routine>::NAME)
        .unwrap();
    assert!(!explicit.housekeeping);
    assert_eq!(explicit.cadence, expected);
    assert_eq!(
        description
            .to_string()
            .matches("framework housekeeping")
            .count(),
        1
    );
    let runner = runtime.routine_runner().unwrap();
    assert_eq!(runner.tick_once().await?, 1);
    clock.advance(cadre::jiff::SignedDuration::from_secs(419));
    assert_eq!(runner.tick_once().await?, 0);
    clock.advance(cadre::jiff::SignedDuration::from_secs(1));
    assert_eq!(runner.tick_once().await?, 1);
    Ok(())
}

#[tokio::test]
async fn automatic_housekeeping_and_opt_out() {
    let clock = cadre::TestClock::new("2026-07-01T10:00:00Z".parse().unwrap());
    let runtime = cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .routes::<Routes>()
        .test()
        .clock(clock.clone())
        .open()
        .await
        .unwrap();
    let description = runtime.describe();
    assert_eq!(description.routines.len(), 2);
    assert!(
        description
            .routines
            .iter()
            .all(|r| r.housekeeping && r.cadence == format!("{:?}", Cadence::every_hours(1)))
    );
    assert_eq!(
        description
            .to_string()
            .matches("framework housekeeping")
            .count(),
        2
    );
    let json = serde_json::to_value(&description).unwrap();
    assert!(
        json["routines"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["housekeeping"] == true)
    );
    let runner = runtime.routine_runner().unwrap();
    assert_eq!(runner.tick_once().await.unwrap(), 0);
    clock.advance(cadre::jiff::SignedDuration::from_secs(3600));
    assert_eq!(runner.tick_once().await.unwrap(), 2);
    let runtime = cadre::app!()
        .job::<Message>()
        .max_concurrent(1)
        .provide(Client("fake".into()))
        .database::<PrimaryDb>(SCHEMA)
        .housekeeping(Housekeeping::Disabled)
        .routes_unchecked_with(|boot| {
            assert_eq!(boot.service::<Client>()?.0, "fake");
            Ok(Routes::default())
        })
        .test()
        .open()
        .await
        .unwrap();
    assert!(runtime.routine_runner().is_none());
    let description = runtime.describe();
    assert!(description.routines.is_empty());
    assert!(!description.to_string().contains("framework housekeeping"));
    assert_eq!(
        serde_json::to_value(description).unwrap()["routines"],
        serde_json::json!([])
    );
    assert!(runtime.admission().is_some());
}

#[tokio::test]
async fn standalone_and_catalog_jobs_share_the_default_queue() {
    type CatalogWork = (On<DefaultQueue, (cadre::PurgeExpiredFlash,)>,);
    let runtime = cadre::app!()
        .job::<Message>()
        .work::<CatalogWork>(Housekeeping::Disabled)
        .provide(Client("fake".into()))
        .database::<PrimaryDb>(SCHEMA)
        .routes::<Routes>()
        .test()
        .open()
        .await
        .unwrap();
    assert_eq!(runtime.queue_names(), [DefaultQueue::NAME]);
    assert_eq!(runtime.jobs().registered_jobs().len(), 2);
    assert!(runtime.admission().is_some());
}

#[derive(Serialize, Deserialize)]
struct Trace(String);
impl define::Job for Trace {
    type Inputs = ();
    const NAME: &'static str = "trace";
    async fn run(self, cx: &JobCx, _: Delivery, _: ()) -> Result<()> {
        assert_eq!(cx.caused_by_request_id(), Some(self.0.as_str()));
        assert_eq!(
            cx.auth().kind(),
            JobAuthKind::Delegated(&cadre::ActorId::new("42"))
        );
        Ok(())
    }
}

async fn submit(cx: &Cx, mut db: Db) -> Result<&'static str> {
    let mut tx = db.begin().await?;
    cx.jobs()?
        .delegated(cadre::ActorId::new("42"))
        .enqueue_in(&mut tx, Trace(cx.request_id().unwrap().to_string()))
        .await?;
    tx.commit().await?;
    let done = cx.service::<Arc<AtomicBool>>()?.clone();
    let drain = cx.service::<cadre::SupervisorHandle>()?.drain_token();
    cx.background()?.spawn("finish", async move {
        drain.cancelled().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        done.store(true, Ordering::SeqCst);
        Ok(())
    })?;
    Ok("ok")
}

#[tokio::test]
async fn correlated_delegation_and_supervised_background() -> Result<()> {
    let done = Arc::new(AtomicBool::new(false));
    let runtime = cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .provide(done.clone())
        .job::<Trace>()
        .routes::<SubmitRoutes>()
        .test()
        .open()
        .await?;
    let response = runtime
        .router()
        .handle(Request::get("/submit").body(Body::empty())?)
        .await;
    assert_eq!(response.status(), 200);
    let outcome = runtime
        .admission()
        .unwrap()
        .process_one(cadre::CancellationToken::new())
        .await?;
    assert!(
        matches!(outcome, ProcessOutcome::Acked { .. }),
        "{outcome:?}"
    );
    let background = runtime.background();
    assert!(
        runtime
            .run_workers_until(None, async {})
            .await?
            .drained_cleanly()
    );
    assert!(done.load(Ordering::SeqCst));
    assert_eq!(
        background.spawn("late", async { Ok(()) }).unwrap_err(),
        SpawnRejected::Draining
    );
    Ok(())
}

#[derive(Default)]
struct SubmitRoutes(Routes);
impl TypedRouteTree for SubmitRoutes {
    type Needs = RouteNeeds<Db>;

    fn root_scope(&self) -> &Scope {
        TypedRouteTree::root_scope(&self.0)
    }

    fn mount_typed(self, builder: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        builder.mount(
            self.0
                .0
                .lit("submit")
                .get()
                .route_deps(submit)
                .format(Format::Html),
        )
    }
}

fn configured() -> App {
    cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .provide(Client("fake".into()))
        .concurrency::<Budget>(4, |g| {
            g.job::<Message>(Priority::High).job::<Trace>(Priority::Low)
        })
        .routine::<Refresh>(Cadence::every_hours(1))
        .housekeeping(Housekeeping::Disabled)
        .routes::<Routes>()
}

fn document(body: &str) -> ConfigDocument<'static> {
    ConfigDocument::from_toml_str_with_env(
        &format!("[app]\nprofile='test'\n[databases.main]\nmemory=true\nauto_schema=true\n{body}"),
        None,
        |_| None,
    )
    .unwrap()
}

#[tokio::test]
async fn repeated_module_rejects_duplicate_jobs_like_inline_registration() {
    struct Tracing;
    impl Module for Tracing {
        type Registrations = Job<Trace>;
    }

    for app in [
        cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .module::<Tracing>()
            .module::<Tracing>()
            .routes::<Routes>(),
        cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .job::<Trace>()
            .job::<Trace>()
            .routes::<Routes>(),
    ] {
        let Err(error) = app.test().open().await else {
            panic!("duplicate trace job was accepted");
        };
        let startup = error.downcast_ref::<cadre::StartupErrors>().unwrap();
        assert_eq!(startup.errors(), ["duplicate admission job name: trace"]);
    }
}

#[tokio::test]
async fn toml_overrides_named_and_inline_group_limits_and_caps() -> Result<()> {
    for app in [
        cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .provide(Client("fake".into()))
            .module::<Shipping>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .routes::<Routes>(),
        cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .provide(Client("fake".into()))
            .concurrency::<Budget>(4, |g| {
                g.job::<Message>(Priority::High)
                    .job::<Trace>(Priority::Low)
                    .max_concurrent(2)
                    .job::<cadre::PurgeExpiredFlash>(Priority::Normal)
                    .max_concurrent(0)
            })
            .routine::<Refresh>(Cadence::every_hours(1))
            .job::<cadre::PurgeExpiredIdempotency>()
            .routes::<Routes>(),
    ] {
        let runtime = app
            .test()
            .config_document(document(
                "[limits.budget]\nmax=3\n[jobs.policy.trace]\nconcurrency=1",
            ))
            .open()
            .await?;
        let desc = runtime.describe();
        assert_eq!(desc.limits.len(), 1);
        assert_eq!((desc.limits[0].name, desc.limits[0].max), (Budget::NAME, 3));
        assert_eq!(desc.jobs.len(), 4);
        for (name, priority, cap) in [
            (Message::NAME, "high", 3),
            (Trace::NAME, "low", 1),
            (<cadre::PurgeExpiredFlash as define::Job>::NAME, "normal", 0),
        ] {
            let job = desc.jobs.iter().find(|job| job.name == name).unwrap();
            assert_eq!(
                (job.limit, job.priority, job.cap),
                (Some(Budget::NAME), priority, Some(cap))
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn plan_caps_stay_on_their_jobs_across_chunks_and_modules() -> Result<()> {
    struct Cleanup;
    impl define::Module for Cleanup {
        type Registrations = Capped<Job<cadre::PurgeExpiredFlash>, 2>;
    }

    let plan = || {
        cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .provide(Client("fake".into()))
            .provide(1_u8)
            .provide(2_u16)
            .provide(3_u32)
            .provide(4_u64)
            .provide(5_i8)
            .provide(6_i16)
            .routine::<Refresh>(Cadence::every_hours(1))
            // Steps ten and eleven straddle the tuple boundary.
            .job::<Message>()
            .max_concurrent(0)
            .job::<Trace>()
            .max_concurrent(3)
            .module::<Cleanup>()
            .job::<cadre::PurgeExpiredIdempotency>()
    };

    for (app, last_cap) in [
        (plan().routes::<Routes>(), 1),
        (plan().routes_typed_with(|_| Ok(Routes::default())), 1),
        (plan().max_concurrent(4).routes::<Routes>(), 4),
    ] {
        let runtime = app.test().open().await?;
        let desc = runtime.describe();
        assert!(desc.routines.iter().any(|r| r.name == Refresh::NAME));
        assert_eq!(desc.jobs.len(), 4);
        for (name, cap) in [
            (Message::NAME, 0),
            (Trace::NAME, 3),
            (cadre::PurgeExpiredFlash::NAME, 2),
            (cadre::PurgeExpiredIdempotency::NAME, last_cap),
        ] {
            let job = desc.jobs.iter().find(|job| job.name == name).unwrap();
            assert_eq!((job.limit, job.cap), (None, Some(cap)));
        }
    }
    Ok(())
}

#[tokio::test]
async fn named_standalone_caps_apply_only_to_their_jobs() -> Result<()> {
    struct Standalone;
    impl Module for Standalone {
        type Registrations = (
            Capped<Job<Message>, 0>,
            Capped<Job<Trace>, 3>,
            Job<cadre::PurgeExpiredFlash>,
        );
    }

    let runtime = cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .provide(Client("fake".into()))
        .module::<Standalone>()
        .routes::<Routes>()
        .test()
        .open()
        .await?;
    let desc = runtime.describe();
    assert_eq!(desc.jobs.len(), 3);
    for (name, cap) in [
        (Message::NAME, 0),
        (Trace::NAME, 3),
        (<cadre::PurgeExpiredFlash as define::Job>::NAME, 1),
    ] {
        let job = desc.jobs.iter().find(|job| job.name == name).unwrap();
        assert_eq!((job.limit, job.cap), (None, Some(cap)));
    }
    Ok(())
}

#[tokio::test]
async fn standalone_caps_are_independent_and_policy_can_pause_a_job() -> Result<()> {
    for (policy, expected) in [
        ("", [1, 3]),
        (
            "[jobs.policy.message]\nconcurrency=2\n[jobs.policy.trace]\nconcurrency=0",
            [2, 0],
        ),
    ] {
        let runtime = cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .provide(Client("fake".into()))
            .job::<Message>()
            .job::<Trace>()
            .max_concurrent(3)
            .routes::<Routes>()
            .test()
            .config_document(document(policy))
            .open()
            .await?;
        let desc = runtime.describe();
        assert_eq!(desc.jobs.len(), 2);
        for (name, cap) in [Message::NAME, Trace::NAME].into_iter().zip(expected) {
            let job = desc.jobs.iter().find(|job| job.name == name).unwrap();
            assert_eq!(job.cap, Some(cap));
            assert_eq!(job.limit, None);
        }
    }
    Ok(())
}

#[tokio::test]
async fn caps_stay_with_their_members_across_groups() -> Result<()> {
    struct Cleanup;
    impl Limit for Cleanup {
        const NAME: &'static str = "cleanup";
    }

    let runtime = cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .provide(Client("fake".into()))
        .concurrency::<Budget>(4, |g| {
            g.job::<Message>(Priority::Low)
                .max_concurrent(2)
                .job::<Trace>(Priority::High)
        })
        .concurrency::<Cleanup>(3, |g| {
            g.job::<cadre::PurgeExpiredFlash>(Priority::Normal)
                .max_concurrent(0)
        })
        .routes::<Routes>()
        .test()
        .open()
        .await?;
    let desc = runtime.describe();
    assert_eq!(desc.limits.len(), 2);
    assert_eq!(desc.jobs.len(), 3);
    for (name, limit, cap) in [
        (Message::NAME, Budget::NAME, 2),
        (Trace::NAME, Budget::NAME, 4),
        (
            <cadre::PurgeExpiredFlash as define::Job>::NAME,
            Cleanup::NAME,
            0,
        ),
    ] {
        let job = desc.jobs.iter().find(|job| job.name == name).unwrap();
        assert_eq!((job.limit, job.cap), (Some(limit), Some(cap)));
    }
    Ok(())
}

const OVERRIDES: &str = r#"
[jobs]
lease_duration_secs=21
[jobs.policy.message]
lease_duration_secs=6
backoff_base_secs=2
backoff_max_secs=12
concurrency=2
[limits.budget]
max=1
[routines]
lease_duration_secs=25
[routines.refresh]
enabled=true
lease_duration_secs=8
"#;

#[tokio::test]
async fn routine_lease_precedence() -> Result<()> {
    for (overrides, expected) in [
        ("", 41),
        ("[routines]\nlease_duration_secs=23", 23),
        (
            "[routines]\nlease_duration_secs=23\n[routines.refresh]\nlease_duration_secs=7",
            7,
        ),
    ] {
        let config = format!("[cron]\nlease_duration_secs=41\npoll_interval_ms=375\n{overrides}");
        let runtime = configured()
            .test()
            .config_document(document(&config))
            .open()
            .await?;
        assert_eq!(runtime.describe().routines[0].lease_duration_secs, expected);
    }
    Ok(())
}

#[tokio::test]
async fn work_config_and_description() -> Result<()> {
    let runtime = configured()
        .test()
        .config_document(document(OVERRIDES))
        .open()
        .await?;
    let desc = runtime.describe();
    assert_eq!(desc.jobs[0].cap, Some(2));
    assert_eq!(desc.jobs[1].cap, Some(1));
    assert_eq!(desc.jobs[0].priority, "high");
    assert_eq!(desc.jobs[0].execution, "async");
    assert_eq!(desc.jobs[0].limit, Some("budget"));
    assert_eq!(desc.limits[0].max, 1);
    assert_eq!(desc.limits[0].scope, "process");
    assert_eq!(desc.routines[0].lease_duration_secs, 8);
    assert_eq!(desc.routines[0].cursor, "memory");
    assert_eq!(desc.routines[0].lease, "per_replica");
    assert!(desc.routines[0].cadence.contains("Every"));
    assert_eq!(runtime.admissions().len(), 2);
    let disabled = configured()
        .test()
        .config_document(document("[routines.refresh]\nenabled=false"))
        .open()
        .await?;
    assert!(disabled.routine_runner().is_none());
    for bad in [
        "[jobs.policy.unknown]\nconcurrency=1",
        "[limits.unknown]\nmax=1",
        "[routines.unknown]\nenabled=false",
        "[jobs]\nlease_duration_secs=0",
        "[jobs.policy.message]\nbackoff_base_secs=9\nbackoff_max_secs=2",
        "[routines.refresh]\ntypo=3",
        "[limits.budget]\nmax=1\ntypo=true",
    ] {
        assert!(
            configured()
                .test()
                .config_document(document(bad))
                .open()
                .await
                .is_err(),
            "{bad}"
        );
    }
    Ok(())
}

#[derive(Deserialize)]
struct PaymentConfig {
    key: cadre::Secret<String>,
}
impl cadre::ConfigSection for PaymentConfig {
    const PATH: &'static str = "services.payment";
}
#[derive(Clone)]
struct Payment;
impl define::Service for Payment {
    type Inputs = Config<PaymentConfig>;
    fn boot(config: Self::Inputs) -> Result<Self> {
        assert!(!config.key.expose().is_empty());
        Ok(Self)
    }
}
#[derive(Serialize, Deserialize)]
struct Charge;
impl define::Job for Charge {
    type Inputs = Service<Payment>;
    const NAME: &'static str = "charge";
    async fn run(self, _: &JobCx, _: Delivery, _: Self::Inputs) -> Result<()> {
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct SubmitCharge;
impl define::Job for SubmitCharge {
    type Inputs = (Job<Charge>, Job<Message>);
    const NAME: &'static str = "submit_charge";
    async fn run(self, _: &JobCx, _: Delivery, _: Self::Inputs) -> Result<()> {
        Ok(())
    }
}

mod definition_namespace {
    use cadre::prelude::*;

    fn from_legacy<S, J, R, C, D, M, L>()
    where
        S: cadre::service::Service,
        J: cadre::jobs::Job,
        R: cadre::jobs::Routine,
        C: cadre::ConfigSection,
        D: cadre::Database,
        M: cadre::blueprint::modules::Module,
        L: cadre::Limit,
    {
        through_define::<S, J, R, C, D, M, L>();
    }

    fn through_define<S, J, R, C, D, M, L>()
    where
        S: define::Service,
        J: define::Job,
        R: define::Routine,
        C: define::Config,
        D: define::Database,
        M: define::Module,
        L: define::Limit,
    {
        to_legacy::<S, J, R, C, D, M, L>();
    }

    fn to_legacy<S, J, R, C, D, M, L>()
    where
        S: cadre::service::Service,
        J: cadre::jobs::Job,
        R: cadre::jobs::Routine,
        C: cadre::config::ConfigSection,
        D: cadre::data::Database,
        M: cadre::blueprint::modules::Module,
        L: cadre::jobs::Limit,
    {
    }

    #[tokio::test]
    async fn prelude_definitions_share_legacy_bounds_and_build_a_runtime() -> Result<()> {
        use super::{
            Budget, Client, Message, Payment, PaymentConfig, Refresh, Routes, SCHEMA, document,
        };
        use cadre::blueprint::modules::{Concurrency, Normal};

        struct Definitions;
        impl define::Module for Definitions {
            type Registrations = (
                Service<Client>,
                Service<Payment>,
                Concurrency<Budget, 1, Normal<Message>>,
            );
        }

        from_legacy::<Payment, Message, Refresh, PaymentConfig, PrimaryDb, Definitions, Budget>();

        let runtime = cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .module::<Definitions>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .provide(String::from("fake"))
            .routes_typed_with(|boot| {
                boot.service::<Payment>()?;
                Ok(Routes::default())
            })
            .test()
            .config_document(document("[services.payment]\nkey='test-key'"))
            .open()
            .await?;
        assert_eq!(runtime.jobs().registered_jobs().len(), 1);
        assert!(runtime.admission().is_some());
        assert!(runtime.routine_runner().is_some());
        Ok(())
    }
}

#[tokio::test]
async fn narrow_workers_skip_unused_secrets() -> Result<()> {
    let app = || {
        cadre::app!()
            .database::<PrimaryDb>(SCHEMA)
            .job::<SubmitCharge>()
            .service::<Payment>()
            .provide(Client("fake".into()))
            .concurrency::<Budget>(1, |g| g.job::<Message>(Priority::Normal))
            .job::<Charge>()
            .routine::<Refresh>(Cadence::every_hours(1))
            .routes::<Routes>()
    };
    let config = document("[services.payment]\nkey='${secret:missing_payment}'");
    for name in [
        "submit_charge",
        "message",
        "limit:budget",
        "routine:refresh",
    ] {
        app().run_selected_until(&config, &[name], async {}).await?;
    }
    assert!(
        app()
            .run_selected_until(&config, &["charge"], async {})
            .await
            .is_err()
    );
    assert!(
        app()
            .run_selected_until(&config, &["missing"], async {})
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn mixed_policy_limit_survives_transient_claim_failure() -> Result<()> {
    let runtime = configured()
        .test()
        .config_document(document(OVERRIDES))
        .open()
        .await?;
    let mut db = runtime.db();
    let mut tx = db.begin().await?;
    runtime
        .jobs()
        .enqueue_in(&mut tx, Message, Default::default())
        .await?;
    tx.commit().await?;
    cadre::exec_sql_with_placeholders(
        &mut db,
        "CREATE TRIGGER busy BEFORE UPDATE ON cadre_outbox BEGIN SELECT RAISE(ABORT,'busy'); END",
        [],
    )
    .await?;
    let signal = async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        cadre::exec_sql_with_placeholders(&mut db, "DROP TRIGGER busy", [])
            .await
            .unwrap();
        loop {
            let rows = cadre::data::OutboxEntry::all().exec(&mut db).await.unwrap();
            if rows[0].state == cadre::data::OutboxState::Done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let report = tokio::time::timeout(
        Duration::from_secs(5),
        runtime.run_workers_until(None, signal),
    )
    .await??;
    assert!(report.drained_cleanly());
    Ok(())
}

struct BoundRoutes(Scope);

impl Default for BoundRoutes {
    fn default() -> Self {
        Self(Scope::root())
    }
}

#[tokio::test]
async fn bind_routes_reports_checked_owner_and_first_use_order() -> Result<()> {
    async fn read(_: &Cx, _: Db) -> Result<&'static str> {
        Ok("ok")
    }
    async fn receive(_: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    #[derive(Clone)]
    struct Gateway;

    let dir = test_dir::TestDir::new();
    let config = dir.write(
        "cadre.toml",
        "[app]\nprofile='test'\n[databases.main]\nmemory=true\nauto_schema=true",
    );
    let bind = |r: BoundRoutes| {
        let hook =
            r.0.lit("hook")
                .post()
                .route(receive)
                .webhook_from::<Gateway>(|_| unreachable!());
        let set = RouteSet::new(&r.0)
            .mount(r.0.get().route_deps(read))
            .mount(hook)
            .mount(SubmitRoutes(Routes(r.0)));
        // Both database occurrences survive in the proof, including the child's.
        fn check(_: &impl TypedMountable<Needs = RouteNeeds<(Db, Service<Gateway>, Db)>>) {}
        check(&set);
        set
    };
    let direct = cadre::app!()
        .into_builder()
        .database::<PrimaryDb>(SCHEMA)
        .provide(Gateway)
        .bind_routes(bind);
    let compact = cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .provide(Gateway)
        .bind_routes(bind);
    for app in [direct, compact] {
        let mut output = Vec::new();
        app.run_with(
            [
                "app",
                "--config",
                config.to_str().unwrap(),
                "describe",
                "--tree",
                "--json",
            ],
            &mut output,
        )
        .await?;
        let tree: serde_json::Value = serde_json::from_slice(&output)?;
        let owner = std::any::type_name::<BoundRoutes>();
        let routes = tree["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["kind"] == "routes")
            .unwrap();
        assert_eq!(routes["rust_type"], owner);
        assert_eq!(routes["opaque"], false);
        let edges = tree["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 2);
        assert!(edges.iter().all(|edge| edge["owner"] == owner));
        assert_eq!(edges[0]["target"], std::any::type_name::<PrimaryDb>());
        assert_eq!(edges[1]["target"], std::any::type_name::<Gateway>());
    }
    Ok(())
}

#[tokio::test]
async fn bind_routes_replays_nested_mounts_lazily_in_order() -> Result<()> {
    use cadre::topcoat::router::RouterBuilder;
    use std::{cell::RefCell, rc::Rc};

    struct Record(Rc<RefCell<Vec<u8>>>, u8);
    impl TypedMountable for Record {
        type Needs = cadre::Nil;
        fn mount_into_builder(self, builder: RouterBuilder) -> RouterBuilder {
            self.0.borrow_mut().push(self.1);
            builder
        }
    }

    let log = Rc::new(RefCell::new(Vec::new()));
    let events = log.clone();
    let app = cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .bind_routes(move |r: BoundRoutes| {
            events.borrow_mut().push(0);
            let child = RouteSet::new(&r.0).mount(Record(events.clone(), 2));
            RouteSet::new(&r.0)
                .mount(Record(events.clone(), 1))
                .mount(child)
                .mount(Record(events, 3))
        });
    assert!(log.borrow().is_empty());
    let _runtime = app.test().open().await?;
    assert_eq!(*log.borrow(), [0, 1, 2, 3]);
    Ok(())
}
