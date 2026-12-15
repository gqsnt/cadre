//! Compile downstream examples against the public API without fetching dependencies.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{self, Command},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

static CHECK: Mutex<()> = Mutex::new(());

struct Fixture(PathBuf);

impl Fixture {
    fn new(cadre_dir: &Path, workspace: &Path, target: &Path, source: &str) -> Self {
        fs::create_dir_all(target).unwrap();
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = target.join(format!("fixture-{}-{id}", process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => break dir,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create fixture directory: {e}"),
            }
        };
        // FNV-1a keeps Cargo artifacts distinct even for same-size, same-mtime variants.
        let hash = source.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
        let fixture = Self(dir);
        fs::copy(workspace.join("Cargo.lock"), fixture.0.join("Cargo.lock")).unwrap();
        fs::write(
            fixture.0.join("Cargo.toml"),
            format!(
                r#"
[workspace]

[package]
name = "f{hash:016x}"
version = "0.0.0"
edition = "2024"

[lib]
name = "f{hash:016x}"
path = "lib.rs"

[dependencies]
cadre = {{ path = {cadre_dir:?} }}
"#
            ),
        )
        .unwrap();
        fixture
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("failed to remove {}: {error}", self.0.display());
        }
    }
}

fn missing_dependency(case: &str, source: &str, headline: &str, fix: &str) {
    compile_fail(
        case,
        source,
        &[
            &format!("error[E0277]: {headline}"),
            &format!("note: register it with {fix}"),
        ],
    );
}

fn compile(source: &str) -> (bool, String) {
    let cadre_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory"));
    let cargo = env::var_os("CARGO").expect("Cargo executable");
    let workspace = cadre_dir.parent().unwrap().parent().unwrap();
    // Keep nested Cargo off the outer test build lock and reuse dependencies across runs.
    let target = workspace.join("target/diagnostics-check");
    let output = {
        let _guard = CHECK.lock().unwrap();
        let source = format!("use cadre::prelude::*;\n{source}");
        let fixture = Fixture::new(&cadre_dir, workspace, &target, &source);
        fs::write(fixture.0.join("lib.rs"), source).unwrap();
        Command::new(cargo)
            .current_dir(&fixture.0)
            .args([
                "check",
                "--offline",
                "--color=never",
                "--quiet",
                "--target-dir",
            ])
            .arg(&target)
            .output()
            .expect("run offline cargo check")
    };
    let stderr = String::from_utf8_lossy(&output.stderr)
        .replace("\r\n", "\n")
        .replace(&*workspace.to_string_lossy(), "$WORKSPACE");
    (output.status.success(), stderr)
}

fn compile_fail(case: &str, source: &str, markers: &[&str]) {
    let (success, stderr) = compile(source);
    let lines = stderr.lines().count();
    let bytes = stderr.len();
    eprintln!("{case}: {lines} lines, {bytes} bytes");
    assert!(!success, "{case} unexpectedly compiled");
    assert_eq!(
        stderr
            .lines()
            .filter(|line| line.starts_with("error["))
            .count(),
        1,
        "{case}: expected one compiler error\n{stderr}"
    );
    for marker in markers {
        assert!(
            stderr.contains(marker),
            "{case}: missing {marker:?}\n{stderr}"
        );
    }
    for unwanted in [
        "not implemented for `Nil`",
        "help: the following other types implement",
    ] {
        assert!(
            !stderr.contains(unwanted),
            "{case}: unexpected {unwanted:?}\n{stderr}"
        );
    }
    assert!(
        lines <= 32 && bytes <= 1900,
        "{case}: diagnostic exceeds 32 lines or 1900 bytes ({lines} lines, {bytes} bytes)\n{stderr}"
    );
}

#[test]
fn optional_service_inputs_are_limited_to_config() {
    for input in ["Service<String>", "Db", "Job<cadre::PurgeExpiredFlash>"] {
        compile_fail(
            input,
            &format!(
                "use cadre::ServiceInputs;\nfn check() {{ let _ = Option::<{input}>::resolve; }}"
            ),
            &["E0599", "resolve", "Option", input],
        );
    }
}

#[test]
fn job_inputs_cannot_be_optional() {
    for input in ["Service<String>", "Db", "Job<cadre::PurgeExpiredFlash>"] {
        compile_fail(
            input,
            &format!("fn check() {{ let _ = Option::<{input}>::describe; }}"),
            &["E0599", "describe", "Option", input],
        );
    }
}

#[test]
fn full_apps_require_primary_at_every_finalizer() {
    for start in ["cadre::app!()", "cadre::app!().into_builder()"] {
        for finish in [
            "bind_routes(|_: ()| RouteSet::new(&Scope::root()))",
            "routes::<R>()",
            "routes_typed_with(|_| Ok(R::default()))",
            "routes_unchecked_with(|_| Ok(R::default()))",
        ] {
            let fixture = |registration: &str| {
                format!(
                    r#"
fn build<R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) {{
    let app = {start}{registration};
    app.{finish};
}}
"#
                )
            };
            missing_dependency(
                &format!("{start}.{finish}"),
                &fixture(""),
                "missing database `PrimaryDb` required by `App`",
                ".database::<PrimaryDb>(...) before finalizing routes",
            );
            let (success, stderr) = compile(&fixture(".database::<PrimaryDb>(schema)"));
            assert!(success, "{start}.{finish}\n{stderr}");
        }
    }
}

#[test]
fn primary_is_required_after_builder_transitions_and_managed_work() {
    for chain in [
        ".housekeeping(Housekeeping::Disabled)",
        r#".domain("empty", |app| app)"#,
        ".auth_managed::<L>().job::<J>()",
        ".auth_managed::<L>().work::<C>(Housekeeping::Disabled)",
        ".database::<AnalyticsDb>(schema)",
    ] {
        missing_dependency(
            chain,
            &format!(
                r#"
struct AnalyticsDb;
impl define::Database for AnalyticsDb {{ const NAME: &'static str = "analytics"; }}
fn build<L: IdentityLoader, J: define::Job<Inputs = ()>, C: cadre::Catalog>(schema: Schema) {{
    let app = cadre::app!(){chain};
    app.bind_routes(|_: ()| RouteSet::new(&Scope::root()));
}}
"#
            ),
            "missing database `PrimaryDb` required by `App`",
            ".database::<PrimaryDb>(...) before finalizing routes",
        );
    }
}

#[test]
fn extractor_lookup_requires_explicit_import_but_typed_handlers_infer() {
    let lookup = r#"
#[derive(Clone)]
struct Mail;
fn lookup(cx: &Cx) -> Result<Service<Mail>> { Service::<Mail>::from_cx(cx) }
"#;
    compile_fail(
        "prelude_from_cx",
        lookup,
        &["error[E0599]", "named `from_cx`", "FromCx"],
    );
    let (success, stderr) = compile(&format!("use cadre::FromCx;\n{lookup}"));
    assert!(success, "{stderr}");

    let (success, stderr) = compile(
        r#"
#[derive(Clone)]
struct Mail;
async fn inbox(_: &Cx, _: Service<Mail>) -> Result<&'static str> { Ok("ok") }
fn build(schema: Schema) -> App {
    cadre::app!().provide(Mail).database::<PrimaryDb>(schema).bind_routes(|_: ()| {
        let root = Scope::root();
        RouteSet::new(&root).mount(root.get().route_deps(inbox))
    })
}
"#,
    );
    assert!(success, "{stderr}");
}

#[test]
fn route_missing_database() {
    missing_dependency(
        "route_missing_database",
        r#"
fn build<R: TypedRouteTree<Needs = RouteNeeds<Db>> + Default + 'static>() {
    cadre::app!().routes::<R>();
}
"#,
        "missing database `PrimaryDb` required by `R`",
        ".database::<PrimaryDb>(...) before finalizing routes",
    );
}

#[test]
fn route_missing_second_database() {
    missing_dependency(
        "route_missing_second_database",
        r#"
struct AnalyticsDb;
impl define::Database for AnalyticsDb { const NAME: &'static str = "analytics"; }
fn build<R: TypedRouteTree<Needs = RouteNeeds<(Db, Db<AnalyticsDb>)>> + Default + 'static>(schema: cadre::Schema) {
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.routes::<R>();
}
"#,
        "missing database `AnalyticsDb` required by `R`",
        ".database::<AnalyticsDb>(...) before finalizing routes",
    );
}

#[test]
fn service_missing_second_database() {
    missing_dependency(
        "service_missing_second_database",
        r#"
struct AnalyticsDb;
impl define::Database for AnalyticsDb { const NAME: &'static str = "analytics"; }
#[derive(Clone)]
struct Report;
impl define::Service for Report {
    type Inputs = (Db, Db<AnalyticsDb>);
    fn boot(_: Self::Inputs) -> Result<Self> { Ok(Self) }
}
fn build<R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) {
    let app = cadre::app!().database::<PrimaryDb>(schema).service::<Report>();
    app.routes::<R>();
}
"#,
        "missing database `AnalyticsDb` required by `Report`",
        ".database::<AnalyticsDb>(...) before finalizing routes",
    );
}

#[test]
fn prelude_service_has_no_raw_lookup() {
    compile_fail(
        "prelude_service_has_no_raw_lookup",
        "fn lookup(cx: &Cx) { let _ = Service::<String>::request_ref(cx); }",
        &[
            "error[E0599]",
            "no associated function or constant named `request_ref`",
        ],
    );
}

#[test]
fn route_missing_service() {
    missing_dependency(
        "route_missing_service",
        r#"
fn build<R: TypedRouteTree<Needs = RouteNeeds<Service<String>>> + Default + 'static>(schema: Schema) {
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.routes::<R>();
}
"#,
        "missing service `std::string::String` required by `R`",
        ".service::<std::string::String>() or .provide(...) or Service<std::string::String> in .register",
    );
}

#[test]
fn route_missing_job() {
    missing_dependency(
        "route_missing_job",
        r#"
fn build<R: TypedRouteTree<Needs = RouteNeeds<Job<cadre::PurgeExpiredFlash>>> + Default + 'static>(schema: Schema) {
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.routes::<R>();
}
"#,
        "unregistered job `PurgeExpiredFlash` required by `R`",
        ".job::<PurgeExpiredFlash>() or inside .concurrency::<_>(...) or Job<PurgeExpiredFlash> in .register",
    );
}

#[test]
fn delegated_job_missing_auth() {
    missing_dependency(
        "delegated_job_missing_auth",
        r#"
fn build<B, J, R>(schema: Schema)
where
    B: cadre::AuthBackend,
    J: define::Job<Inputs = Delegated<B>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.job::<J>().routes::<R>();
}
"#,
        "missing auth backend `B` required by `J`",
        ".auth_managed::<...>() before finalizing routes",
    );
}

#[test]
fn service_missing_input() {
    missing_dependency(
        "service_missing_input",
        r#"
#[derive(Clone)]
struct Client;
impl define::Service for Client {
    type Inputs = Service<String>;
    fn boot(_: Self::Inputs) -> Result<Self> { Ok(Self) }
}
fn build<R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) {
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.service::<Client>().routes::<R>();
}
"#,
        "missing service `std::string::String` required by `Client`",
        ".service::<std::string::String>() or .provide(...) or Service<std::string::String> in .register",
    );
}

#[test]
fn shared_job_missing_service() {
    missing_dependency(
        "shared_job_missing_service",
        r#"
fn build<J, L, R>(schema: Schema)
where
    J: define::Job<Inputs = Service<String>>,
    L: Limit,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.concurrency::<L>(2, |g| g.job::<J>(Priority::High)).routes::<R>();
}
"#,
        "missing service `std::string::String` required by `J`",
        ".service::<std::string::String>() or .provide(...) or Service<std::string::String> in .register",
    );
}

#[test]
fn routine_missing_service() {
    missing_dependency(
        "routine_missing_service",
        r#"
fn build<T, R>(schema: Schema)
where
    T: define::Routine<Inputs = Service<String>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.routine::<T>(cadre::Cadence::every_minutes(5)).routes::<R>();
}
"#,
        "missing service `std::string::String` required by `T`",
        ".service::<std::string::String>() or .provide(...) or Service<std::string::String> in .register",
    );
}

#[test]
fn routine_missing_named_database() {
    missing_dependency(
        "routine_missing_named_database",
        r#"
struct AnalyticsDb;
impl Database for AnalyticsDb { const NAME: &'static str = "analytics"; }
fn build<T, R>(schema: Schema)
where
    T: define::Routine<Inputs = Db<AnalyticsDb>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.routine::<T>(cadre::Cadence::every_minutes(5)).routes::<R>();
}
"#,
        "missing database `AnalyticsDb` required by `T`",
        ".database::<AnalyticsDb>(...) before finalizing routes",
    );
}

#[test]
fn job_missing_named_database() {
    missing_dependency(
        "job_missing_named_database",
        r#"
struct AnalyticsDb;
impl Database for AnalyticsDb { const NAME: &'static str = "analytics"; }
fn build<J, R>(schema: Schema)
where
    J: define::Job<Inputs = Db<AnalyticsDb>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.job::<J>().routes::<R>();
}
"#,
        "missing database `AnalyticsDb` required by `J`",
        ".database::<AnalyticsDb>(...) before finalizing routes",
    );
}

#[test]
fn http_extension_missing_service() {
    missing_dependency(
        "http_extension_missing_service",
        r#"
fn build<E, R>(schema: Schema)
where
    E: HttpExtension<Inputs = Service<String>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.extend::<E>().routes::<R>();
}
"#,
        "missing service `std::string::String` required by `E`",
        ".service::<std::string::String>() or .provide(...) or Service<std::string::String> in .register",
    );
}

#[test]
fn routes_typed_with_missing_service() {
    missing_dependency(
        "routes_typed_with_missing_service",
        r#"
fn build<R: TypedRouteTree<Needs = RouteNeeds<Service<String>>> + 'static>(schema: Schema, routes: R) {
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.routes_typed_with(move |_| Ok(routes));
}
"#,
        "missing service `std::string::String` required by `R`",
        ".service::<std::string::String>() or .provide(...) or Service<std::string::String> in .register",
    );
}

#[test]
fn handler_uses_undeclared_service() {
    compile_fail(
        "handler_uses_undeclared_service",
        r#"
struct AppRoutes(Scope);
async fn index(_: &Cx, service: Service<String>) -> Result<String> {
    Ok(service.into_inner())
}
impl TypedRouteTree for AppRoutes {
    type Needs = cadre::Nil;
    fn root_scope(&self) -> &Scope { &self.0 }
    fn mount_typed(self, router: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        router.mount(self.0.get().route_deps(index))
    }
}
"#,
        &[
            "error[E0277]: service `std::string::String` is used by this route but not declared in `type Needs`",
            "note: add `Service<std::string::String>` to `type Needs = RouteNeeds<(...)>`",
        ],
    );
}

#[test]
fn handler_uses_undeclared_database() {
    compile_fail(
        "handler_uses_undeclared_database",
        r#"
struct AnalyticsDb;
impl Database for AnalyticsDb { const NAME: &'static str = "analytics"; }
async fn report(_: &Cx, _: Db<AnalyticsDb>) -> Result<String> {
    Ok(String::new())
}
fn mount(router: CheckedRouter<RouteNeeds<Db>>, scope: Scope) {
    router.mount(scope.get().route_deps(report));
}
"#,
        &[
            "error[E0277]: database `AnalyticsDb` is used by this route but not declared in `type Needs`",
            "note: add `Db<AnalyticsDb>` to `type Needs = RouteNeeds<(...)>`",
        ],
    );
}

#[test]
fn subtree_uses_undeclared_service() {
    compile_fail(
        "subtree_uses_undeclared_service",
        r#"
#[derive(Clone)]
struct Client;
fn mount<R: TypedRouteTree<Needs = RouteNeeds<Service<Client>>>>(router: CheckedRouter<cadre::Nil>, sub: R) {
    router.mount_sub(sub);
}
"#,
        &[
            "error[E0277]: service `Client` is used by this route but not declared in `type Needs`",
            "note: add `Service<Client>` to `type Needs = RouteNeeds<(...)>`",
        ],
    );
}

#[test]
fn route_missing_auth() {
    missing_dependency(
        "route_missing_auth",
        r#"
fn build<L: IdentityLoader, R>(schema: Schema)
where
    R: TypedRouteTree<Needs = RouteNeeds<Auth<ManagedAuth<L>>>> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.routes::<R>();
}
"#,
        "missing auth backend `cadre::ManagedAuth<L>` required by `R`",
        ".auth_managed::<...>() before finalizing routes",
    );
}

#[test]
fn handler_uses_undeclared_auth() {
    compile_fail(
        "handler_uses_undeclared_auth",
        r#"
async fn index<L: IdentityLoader>(_: &Cx, _: Auth<ManagedAuth<L>>) -> Result<String> {
    Ok(String::new())
}
fn mount<L: IdentityLoader>(router: CheckedRouter<RouteNeeds<Db>>, scope: Scope) {
    router.mount(scope.get().route_deps(index::<L>));
}
"#,
        &[
            "error[E0277]: auth backend `cadre::ManagedAuth<L>` is used by this route but not declared in `type Needs`",
            "note: add `Auth<cadre::ManagedAuth<L>>` to `type Needs = RouteNeeds<(...)>`",
        ],
    );
}

#[test]
fn max_concurrent_requires_an_adjacent_uncapped_job() {
    for (case, chain) in [
        ("before_job", "max_concurrent(2)"),
        (
            "enter_domain",
            r#"job::<J>().domain("Inner", |app| app.max_concurrent(2))"#,
        ),
        (
            "leave_domain",
            r#"domain("Inner", |app| app.job::<J>()).max_concurrent(2)"#,
        ),
        ("twice", "job::<J>().max_concurrent(2).max_concurrent(1)"),
        ("after_provider", "job::<J>().provide(42).max_concurrent(2)"),
        (
            "after_housekeeping",
            "job::<J>().housekeeping(Housekeeping::Disabled).max_concurrent(2)",
        ),
        (
            "before_member",
            "concurrency::<L>(4, |g| g.max_concurrent(2))",
        ),
        (
            "twice_in_group",
            "concurrency::<L>(4, |g| g.job::<J>(Priority::Low).max_concurrent(2).max_concurrent(1))",
        ),
        (
            "after_group",
            "concurrency::<L>(4, |g| g.job::<J>(Priority::Low)).max_concurrent(1)",
        ),
    ] {
        for start in ["cadre::app!()", "cadre::app!().into_builder()"] {
            compile_fail(
                &format!("{case} on {start}"),
                &format!(
                    "fn build<J: define::Job<Inputs = ()>, L: Limit>() {{ let _ = {start}.{chain}; }}"
                ),
                &["error[E0599]", "no method named `max_concurrent`"],
            );
        }
    }
}

#[test]
fn job_missing_enqueue_target() {
    missing_dependency(
        "job_missing_enqueue_target",
        r#"
fn build<Producer, R>(schema: Schema)
where
    Producer: define::Job<Inputs = ((), Job<cadre::PurgeExpiredFlash>)>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.job::<Producer>().routes::<R>();
}
"#,
        "unregistered job `PurgeExpiredFlash` required by `Producer`",
        ".job::<PurgeExpiredFlash>() or inside .concurrency::<_>(...) or Job<PurgeExpiredFlash> in .register",
    );
}

#[test]
fn routine_missing_enqueue_target() {
    missing_dependency(
        "routine_missing_enqueue_target",
        r#"
fn build<Producer, R>(schema: Schema)
where
    Producer: define::Routine<Inputs = Job<cadre::PurgeExpiredFlash>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.routine::<Producer>(cadre::Cadence::every_minutes(5)).routes::<R>();
}
"#,
        "unregistered job `PurgeExpiredFlash` required by `Producer`",
        ".job::<PurgeExpiredFlash>() or inside .concurrency::<_>(...) or Job<PurgeExpiredFlash> in .register",
    );
}

const WEBHOOK_TREE: &str = r#"
#[derive(Clone)]
struct Gateway;
impl Gateway {
    fn verifier(&self) -> cadre::WebhookVerifier { unreachable!() }
}
async fn receive(_: &Cx) -> Result<&'static str> { Ok("ok") }
struct Hooks(Scope);
impl TypedRouteTree for Hooks {
    type Needs = NEEDS;
    fn root_scope(&self) -> &Scope { &self.0 }
    fn mount_typed(self, router: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        let hook = self.0.post().route(receive).webhook_from(Gateway::verifier);
        router.mount(hook)
    }
}
"#;

#[test]
fn webhook_from_uses_undeclared_service() {
    compile_fail(
        "webhook_from_uses_undeclared_service",
        &WEBHOOK_TREE.replace("NEEDS", "cadre::Nil"),
        &[
            "error[E0277]: service `Gateway` is used by this route but not declared in `type Needs`",
            "note: add `Service<Gateway>` to `type Needs = RouteNeeds<(...)>`",
        ],
    );
}

#[test]
fn webhook_from_missing_registration() {
    let tree = WEBHOOK_TREE.replace("NEEDS", "RouteNeeds<Service<Gateway>>");
    missing_dependency(
        "webhook_from_missing_registration",
        &format!(
            r#"{tree}
fn build(schema: Schema) {{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.routes_typed_with(|_| Ok(Hooks(Scope::root())));
}}"#
        ),
        "missing service `Gateway` required by `Hooks`",
        ".service::<Gateway>() or .provide(...) or Service<Gateway> in .register",
    );
}

#[test]
fn webhook_from_preserves_handler_needs() {
    compile_fail(
        "webhook_from_preserves_handler_needs",
        r#"
#[derive(Clone)]
struct Gateway;
async fn receive(_: &Cx, _: Db) -> Result<&'static str> { Ok("ok") }
fn mount(router: CheckedRouter<RouteNeeds<Service<Gateway>>>, scope: Scope) {
    let hook = scope.post().route_deps(receive).webhook_from::<Gateway>(|_| unreachable!());
    router.mount(hook);
}
"#,
        &[
            "error[E0277]: database `PrimaryDb` is used by this route but not declared in `type Needs`",
            "note: add `Db<PrimaryDb>` to `type Needs = RouteNeeds<(...)>`",
        ],
    );
}

#[test]
fn shipping_without_audit_names_the_grouped_job() {
    missing_dependency(
        "shipping_without_audit",
        r#"
#[derive(Clone)]
struct AuditSink;
#[derive(Clone)]
struct CarrierClient;
mod shipping {
    macro_rules! install {
        ($app:expr) => {
            ($app).provide($crate::CarrierClient)
                .concurrency::<Carrier>(4, |g| g.job::<SyncShipment>(Priority::Low).max_concurrent(2))
                .routine::<TrackingSweep>(cadre::Cadence::every_minutes(5))
        };
    }
    pub(crate) use install;
}
fn build<Carrier, SyncShipment, TrackingSweep, R>(schema: Schema)
where
    Carrier: Limit,
    SyncShipment: define::Job<Inputs = (Service<CarrierClient>, Service<AuditSink>)>,
    TrackingSweep: define::Routine<Inputs = Job<SyncShipment>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = shipping::install!(cadre::app!().database::<PrimaryDb>(schema));
    app.routes::<R>();
}
"#,
        "missing service `AuditSink` required by `SyncShipment`",
        ".service::<AuditSink>() or .provide(...) or Service<AuditSink> in .register",
    );
}

#[test]
fn registered_shipping_without_audit_names_the_grouped_job() {
    missing_dependency(
        "registered_shipping_without_audit",
        r#"
use cadre::serde::{Deserialize, Serialize};

#[derive(Clone)]
struct AuditSink;
#[derive(Clone)]
struct CarrierClient;
impl define::Service for CarrierClient {
    type Inputs = ();
    fn boot(_: ()) -> Result<Self> { Ok(Self) }
}
struct Carrier;
impl Limit for Carrier {
    const NAME: &'static str = "carrier";
}
#[derive(Serialize, Deserialize)]
#[serde(crate = "cadre::serde")]
struct SyncShipment { shipment_id: u64 }
impl define::Job for SyncShipment {
    type Inputs = (Service<CarrierClient>, Service<AuditSink>);
    const NAME: &'static str = "sync_shipment";
    async fn run(self, _: &JobCx, _: Delivery, _: Self::Inputs) -> Result<()> {
        Ok(())
    }
}
type Shipping = (Service<CarrierClient>, Concurrency<Carrier, 4, (Capped<Low<SyncShipment>, 2>,)>);
fn build<R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) {
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.register::<Shipping>().routes::<R>();
}
"#,
        "missing service `AuditSink` required by `SyncShipment`",
        ".service::<AuditSink>() or .provide(...) or Service<AuditSink> in .register",
    );
}

#[test]
fn shipping_without_sync_names_the_producing_routine() {
    missing_dependency(
        "shipping_without_sync",
        r#"
mod shipping {
    macro_rules! install {
        ($app:expr) => { ($app).routine::<TrackingSweep>(cadre::Cadence::every_minutes(5)) };
    }
    pub(crate) use install;
}
fn build<SyncShipment, TrackingSweep, R>(schema: Schema, routes: R)
where
    SyncShipment: define::Job<Inputs = ()>,
    TrackingSweep: define::Routine<Inputs = Job<SyncShipment>>,
    R: TypedRouteTree<Needs = cadre::Nil> + 'static,
{
    let app = shipping::install!(cadre::app!().database::<PrimaryDb>(schema));
    app.routes_typed_with(move |_| Ok(routes));
}
"#,
        "unregistered job `SyncShipment` required by `TrackingSweep`",
        ".job::<SyncShipment>() or inside .concurrency::<_>(...) or Job<SyncShipment> in .register",
    );
}

#[test]
fn missing_service_across_provider_and_requirement_pages() {
    let mut source = String::from(
        r#"
#[derive(Clone)]
struct S0;
#[derive(Clone)]
struct S150;
impl define::Service for S150 {
    type Inputs = Service<S0>;
    fn boot(_: Self::Inputs) -> Result<Self> { Ok(Self) }
}
#[derive(Clone)]
struct Other<const N: usize>;
impl<const N: usize> define::Service for Other<N> {
    type Inputs = ();
    fn boot(_: ()) -> Result<Self> { Ok(Self) }
}
fn build<R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) {
    let app = cadre::app!().database::<PrimaryDb>(schema).into_builder()
"#,
    );
    for n in 1..300 {
        if n == 150 {
            source.push_str("        .service::<S150>()\n");
        } else {
            source.push_str(&format!("        .service::<Other<{n}>>()\n"));
        }
    }
    source.push_str("        ;\n    app.routes::<R>();\n}\n");
    missing_dependency(
        "missing_service_across_pages",
        &source,
        "missing service `S0` required by `S150`",
        ".service::<S0>() or .provide(...) or Service<S0> in .register",
    );
}

#[test]
fn named_shipping_missing_sync_names_tracking_sweep() {
    missing_dependency(
        "named_shipping_missing_sync",
        r#"
type Shipping = (Job<cadre::PurgeExpiredFlash>,);
fn build<SyncShipment, TrackingSweep, R>(schema: Schema, routes: R)
where
    SyncShipment: define::Job<Inputs = ()>,
    TrackingSweep: define::Routine<Inputs = Job<SyncShipment>>,
    R: TypedRouteTree<Needs = cadre::Nil> + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema).into_builder().register::<Shipping>().routine::<TrackingSweep>(cadre::Cadence::every_minutes(5));
    app.routes_typed_with(move |_| Ok(routes));
}
"#,
        "unregistered job `SyncShipment` required by `TrackingSweep`",
        ".job::<SyncShipment>() or inside .concurrency::<_>(...) or Job<SyncShipment> in .register",
    );
}

#[test]
fn named_shipping_missing_carrier_client() {
    missing_dependency(
        "named_shipping_missing_carrier_client",
        r#"
#[derive(Clone)]
struct CarrierClient;
type Shipping<L, J> = (Concurrency<L, 4, Capped<Low<J>, 2>>,);
fn build<Carrier, SyncShipment, R>(schema: Schema)
where
    Carrier: Limit,
    SyncShipment: define::Job<Inputs = Service<CarrierClient>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema).into_builder().register::<Shipping<Carrier, SyncShipment>>();
    app.routes::<R>();
}
"#,
        "missing service `CarrierClient` required by `SyncShipment`",
        ".service::<CarrierClient>() or .provide(...) or Service<CarrierClient> in .register",
    );
}

#[test]
fn builder_register_missing_database() {
    missing_dependency(
        "builder_register_missing_database",
        r#"
struct AnalyticsDb;
impl Database for AnalyticsDb { const NAME: &'static str = "analytics"; }
type Metrics<J> = (Capped<Job<J>, 3>,);
fn build<RollupDayMetrics, R>(schema: Schema)
where
    RollupDayMetrics: define::Job<Inputs = Db<AnalyticsDb>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema).into_builder().register::<Metrics<RollupDayMetrics>>();
    app.routes::<R>();
}
"#,
        "missing database `AnalyticsDb` required by `RollupDayMetrics`",
        ".database::<AnalyticsDb>(...) before finalizing routes",
    );
}

#[test]
fn named_shipping_missing_auth() {
    missing_dependency(
        "named_shipping_missing_auth",
        r#"
type Shipping<J> = (Job<J>,);
fn build<B, CancelShipment, R>(schema: Schema)
where
    B: cadre::AuthBackend,
    CancelShipment: define::Job<Inputs = Delegated<B>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema).into_builder().register::<Shipping<CancelShipment>>();
    app.routes::<R>();
}
"#,
        "missing auth backend `B` required by `CancelShipment`",
        ".auth_managed::<...>() before finalizing routes",
    );
}

#[test]
fn builder_register_closes_pending_job_slots() {
    for (case, chain) in [
        ("enter_register", "job::<J>().register::<Empty>()"),
        ("leave_register", "register::<Shipping<J>>()"),
    ] {
        compile_fail(
            case,
            &format!(
                r#"
type Empty = ();
type Shipping<J> = (Job<J>,);
fn build<J: define::Job<Inputs = ()>>() {{
    let app = cadre::app!().into_builder().{chain};
    let _ = app.max_concurrent(2);
}}
"#
            ),
            &["error[E0599]", "no method named `max_concurrent`"],
        );
    }
}

#[test]
fn plan_missing_database_names_registered_job() {
    missing_dependency(
        "plan_missing_database",
        r#"
struct AnalyticsDb;
impl Database for AnalyticsDb { const NAME: &'static str = "analytics"; }
type Metrics<J> = (Job<J>,);
fn build<Rollup, R>(schema: Schema)
where
    Rollup: define::Job<Inputs = Db<AnalyticsDb>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema).register::<Metrics<Rollup>>();
    app.routes::<R>();
}
"#,
        "missing database `AnalyticsDb` required by `Rollup`",
        ".database::<AnalyticsDb>(...) before finalizing routes",
    );
}

#[test]
fn direct_plan_service_names_missing_provider_and_owner() {
    missing_dependency(
        "direct_plan_missing_service",
        r#"
#[derive(Clone)]
struct Audit;
#[derive(Clone)]
struct Ledger;
impl define::Service for Ledger {
    type Inputs = Service<Audit>;
    fn boot(_: Self::Inputs) -> Result<Self> { Ok(Self) }
}
fn build<R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) {
    let plan = cadre::app!().database::<PrimaryDb>(schema).service::<Ledger>().provide(42_u32);
    plan.routes::<R>();
}
"#,
        "missing service `Audit` required by `Ledger`",
        ".service::<Audit>() or .provide(...) or Service<Audit> in .register",
    );
}

#[test]
fn plan_factory_missing_service_names_registered_owner() {
    missing_dependency(
        "plan_factory_missing_service",
        r#"
#[derive(Clone)]
struct Audit;
#[derive(Clone)]
struct Ledger;
impl define::Service for Ledger {
    type Inputs = Service<Audit>;
    fn boot(_: Self::Inputs) -> Result<Self> { Ok(Self) }
}
type Billing = (Service<Ledger>,);
fn build<R: TypedRouteTree<Needs = cadre::Nil> + 'static>(schema: Schema, routes: R) {
    let app = cadre::app!().database::<PrimaryDb>(schema).register::<Billing>().provide(42_u32);
    app.routes_typed_with(move |_| Ok(routes));
}
"#,
        "missing service `Audit` required by `Ledger`",
        ".service::<Audit>() or .provide(...) or Service<Audit> in .register",
    );
}

#[test]
fn plan_primary_does_not_cover_analytics() {
    missing_dependency(
        "plan_primary_only",
        r#"
struct AnalyticsDb;
impl Database for AnalyticsDb { const NAME: &'static str = "analytics"; }
type Reporting<J> = (Job<J>,);
fn build<Rollup, R>(schema: cadre::Schema)
where
    Rollup: define::Job<Inputs = (Db<PrimaryDb>, Db<AnalyticsDb>)>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!()
        .database::<PrimaryDb>(schema)
        .register::<Reporting<Rollup>>();
    app.routes::<R>();
}
"#,
        "missing database `AnalyticsDb` required by `Rollup`",
        ".database::<AnalyticsDb>(...) before finalizing routes",
    );
}

#[test]
fn plan_missing_job_names_shipping_routine() {
    missing_dependency(
        "plan_missing_sync",
        r#"
type Shipping = (Job<cadre::PurgeExpiredFlash>,);
fn build<SyncShipment, TrackingSweep, R>(schema: Schema, routes: R)
where
    SyncShipment: define::Job<Inputs = ()>,
    TrackingSweep: define::Routine<Inputs = Job<SyncShipment>>,
    R: TypedRouteTree<Needs = cadre::Nil> + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema).register::<Shipping>().routine::<TrackingSweep>(cadre::Cadence::every_minutes(5));
    app.routes_typed_with(move |_| Ok(routes));
}
"#,
        "unregistered job `SyncShipment` required by `TrackingSweep`",
        ".job::<SyncShipment>() or inside .concurrency::<_>(...) or Job<SyncShipment> in .register",
    );
}

#[test]
fn plan_missing_managed_auth_names_shipping_job() {
    missing_dependency(
        "plan_missing_managed_auth",
        r#"
type Shipping<J> = (Job<J>,);
fn build<L, CancelShipment, R>(schema: Schema)
where
    L: IdentityLoader,
    CancelShipment: define::Job<Inputs = Delegated<ManagedAuth<L>>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema).register::<Shipping<CancelShipment>>();
    app.routes::<R>();
}
"#,
        "missing auth backend `cadre::ManagedAuth<L>` required by `CancelShipment`",
        ".auth_managed::<...>() before finalizing routes",
    );
}

#[test]
fn plan_caps_require_an_adjacent_uncapped_job() {
    for (case, chain) in [
        (
            "plan_twice",
            "job::<J>().max_concurrent(0).max_concurrent(2)",
        ),
        (
            "plan_register_only",
            "register::<Shipping>().max_concurrent(2)",
        ),
        ("plan_provider", "job::<J>().provide(42).max_concurrent(2)"),
        (
            "plan_routine",
            "job::<J>().routine::<R>(cadre::Cadence::every_minutes(5)).max_concurrent(2)",
        ),
        (
            "plan_register",
            "job::<J>().register::<Shipping>().max_concurrent(2)",
        ),
    ] {
        compile_fail(
            case,
            &format!(
                r#"
type Shipping = (Job<cadre::PurgeExpiredFlash>,);
fn build<J: define::Job<Inputs = ()>, R: define::Routine<Inputs = ()>>() {{
    let _ = cadre::app!().{chain};
}}
"#
            ),
            &["error[E0599]", "no method named `max_concurrent`"],
        );
    }
}

#[test]
fn pending_group_member_cannot_be_capped_across_register() {
    compile_fail(
        "group_register_cap",
        r#"
type Empty = ();
fn build<J: define::Job<Inputs = ()>, L: Limit>() {
    let app = cadre::app!()
        .job::<cadre::PurgeExpiredFlash>()
        .concurrency::<L>(3, |group| group.job::<J>(Priority::High))
        .register::<Empty>();
    let _ = app.max_concurrent(1);
}
"#,
        &["error[E0599]", "no method named `max_concurrent`"],
    );
}

#[test]
fn pending_group_preserves_member_inputs_across_register() {
    missing_dependency(
        "group_register_missing_provider",
        r#"
type Empty = ();
#[derive(Clone)]
struct MailClient;
fn build<SendMail, Mailer, Routes>(schema: Schema)
where
    SendMail: define::Job<Inputs = Service<MailClient>>,
    Mailer: Limit,
    Routes: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{
    let app = cadre::app!().database::<PrimaryDb>(schema)
        .concurrency::<Mailer>(2, |g| g.job::<SendMail>(Priority::Normal))
        .register::<Empty>()
        .provide(42_u32);
    app.routes::<Routes>();
}
"#,
        "missing service `MailClient` required by `SendMail`",
        ".service::<MailClient>() or .provide(...) or Service<MailClient> in .register",
    );
}

#[test]
fn direct_plan_preserves_missing_target_owner() {
    for (method, definition, argument) in [
        ("job", "Job", ""),
        ("routine", "Routine", "cadre::Cadence::every_minutes(5)"),
    ] {
        missing_dependency(
            method,
            &format!(
                r#"
fn build<Producer, R>(schema: Schema)
where
    Producer: define::{definition}<Inputs = Job<cadre::PurgeExpiredFlash>>,
    R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static,
{{
    let app = cadre::app!().database::<PrimaryDb>(schema);
    app.{method}::<Producer>({argument}).routes::<R>();
}}
"#
            ),
            "unregistered job `PurgeExpiredFlash` required by `Producer`",
            ".job::<PurgeExpiredFlash>() or inside .concurrency::<_>(...) or Job<PurgeExpiredFlash> in .register",
        );
    }
}

#[test]
fn typed_producer_requires_explicit_delegation() {
    for (shape, inputs, producer) in [
        ("bare", "Delegated<B>", "Job<IssueRefund<B>>"),
        (
            "mixed",
            "(Service<String>, Delegated<B>)",
            "<Job<IssueRefund<B>> as JobInputs>::Values",
        ),
        (
            "nested",
            "(Db, ((), (Delegated<B>,)), Service<String>, ())",
            "<Job<IssueRefund<B>> as RoutineInputs>::Values",
        ),
    ] {
        for (method, call) in [
            ("enqueue", "refunds.enqueue(tx, payload)"),
            ("enqueue_with", "refunds.enqueue_with(tx, payload, opts)"),
        ] {
            compile_fail(
                &format!("{shape}_{method}"),
                &format!(
                    r#"
#[derive(cadre::serde::Serialize, cadre::serde::Deserialize)]
#[serde(crate = "cadre::serde", bound = "")]
struct IssueRefund<B>(std::marker::PhantomData<B>);
impl<B: cadre::AuthBackend> define::Job for IssueRefund<B> {{
    const NAME: &'static str = "refund";
    type Inputs = {inputs};
    async fn run(self, _: &JobCx, _: Delivery, _: Self::Inputs) -> Result<()> {{ Ok(()) }}
}}
async fn submit<B: cadre::AuthBackend>(refunds: {producer}, tx: &mut Tx<'_>, payload: IssueRefund<B>) {{
    let _ = refunds.delegated(cadre::ActorId::new("7"));
    let opts = JobEnqueueOptions::default().delegated(cadre::ActorId::new("8"));
    let _ = {call}.await;
}}
"#
                ),
                &[
                    "error[E0277]: cannot enqueue `IssueRefund",
                    ".delegated(actor) before .enqueue or .enqueue_with",
                ],
            );
        }
    }
}

#[test]
fn generic_plain_producer_needs_a_bound() {
    compile_fail(
        "generic_plain",
        r#"
async fn submit<J: define::Job>(jobs: Job<J>, tx: &mut Tx<'_>, payload: J) {
    let _ = jobs.enqueue(tx, payload).await;
}
"#,
        &["error[E0277]", "J: cadre::jobs::PlainJob"],
    );
}

#[test]
fn typed_producer_requires_primary_transaction_and_matching_payload() {
    compile_fail(
        "wrong_tx",
        r#"
struct Analytics;
impl define::Database for Analytics { const NAME: &'static str = "analytics"; }
async fn submit<J: cadre::jobs::PlainJob>(jobs: Job<J>, tx: &mut Tx<'_, Analytics>, payload: J) {
    let _ = jobs.enqueue(tx, payload).await;
}
"#,
        &["error[E0308]", "PrimaryDb", "Analytics"],
    );
    compile_fail(
        "wrong_payload",
        r#"
async fn submit<J: cadre::jobs::PlainJob, K: define::Job>(jobs: Job<J>, tx: &mut Tx<'_>, payload: K) {
    let _ = jobs.enqueue(tx, payload).await;
}
"#,
        &[
            "error[E0308]",
            "expected type parameter `J`",
            "found type parameter `K`",
        ],
    );
}

#[test]
fn auth_capabilities_are_scope_specific() {
    compile_fail(
        "static_auth",
        "fn invalid<B: cadre::AuthBackend>(cx: &Cx) { let _ = Auth::<B>::identity(cx); }",
        &["error[E0061]", "&Auth<B>"],
    );
    compile_fail(
        "forge_auth",
        "fn invalid<B: cadre::AuthBackend>() { let _ = Auth::<B>(std::marker::PhantomData); }",
        &["error[E0423]", "private fields"],
    );
    for (case, input, method, args, scope) in [
        ("forge_delegated", "Delegated", "new", "", "JobInputs"),
        ("delegated_http", "Delegated", "from_cx", "cx", "FromCx"),
        (
            "delegated_routine",
            "Delegated",
            "describe",
            "needs",
            "RoutineInputs",
        ),
        ("http_job", "Auth", "describe", "needs", "JobInputs"),
    ] {
        // Only bring the trait for the scope under test into method lookup.
        compile_fail(
            case,
            &format!(
                r#"
mod scope {{
    use cadre::{{Cx, JobNeeds, {input}, {scope}}};
    fn invalid<B: cadre::AuthBackend>(cx: &Cx, needs: &mut JobNeeds) {{
        let _ = {input}::<B>::{method}({args});
    }}
}}
"#
            ),
            &[
                "error[E0599]",
                &format!("named `{method}`"),
                &format!("{input}<B>`"),
            ],
        );
    }
}

#[test]
fn bind_routes_checks_modifier_under_real_owner() {
    for (case, plan) in [("direct_bind", ".into_builder()"), ("plan_bind", "")] {
        missing_dependency(
            case,
            &format!(
                r#"
#[derive(Clone)]
struct Gateway;
struct Hooks(Scope);
impl Default for Hooks {{
    fn default() -> Self {{ Self(Scope::root()) }}
}}
async fn receive(_: &Cx) -> Result<&'static str> {{ Ok("ok") }}
fn build(schema: Schema) {{
    let app = cadre::app!().database::<PrimaryDb>(schema){plan};
    app.bind_routes(|r: Hooks| {{
        let hook = r.0.post().route(receive).webhook_from::<Gateway>(|_| unreachable!());
        RouteSet::new(&r.0).mount(hook)
    }});
}}
"#
            ),
            "missing service `Gateway` required by `Hooks`",
            ".service::<Gateway>() or .provide(...) or Service<Gateway> in .register",
        );
    }
}

#[test]
fn bind_routes_rejects_untyped_mounts() {
    compile_fail(
        "raw_mount",
        r#"
fn build<Raw: Mountable>(item: Raw) {
    let _ = RouteSet::new(&Scope::root()).mount(item);
}
"#,
        &["error[E0277]", "Raw", "TypedMountable"],
    );
}

#[test]
fn bind_routes_keeps_existing_input_checks() {
    missing_dependency(
        "bind_missing_input",
        r#"
#[derive(Clone)]
struct Client;
impl define::Service for Client {
    type Inputs = Service<String>;
    fn boot(_: Self::Inputs) -> Result<Self> { Ok(Self) }
}
fn build(schema: Schema) {
    let plan = cadre::app!().database::<PrimaryDb>(schema).service::<Client>();
    plan.bind_routes(|_: ()| RouteSet::new(&Scope::root()));
}
"#,
        "missing service `std::string::String` required by `Client`",
        ".service::<std::string::String>() or .provide(...) or Service<std::string::String> in .register",
    );
}

#[test]
fn bind_routes_checks_nested_route_sets() {
    use std::fmt::Write;

    fn fixture(children: usize, routes: usize, inputs: usize, missing: bool) -> String {
        let mail = "Service<Mail>, ".repeat(inputs);
        let mut mounts =
            String::from("let root = Scope::root();\nlet parent = RouteSet::new(&root);\n");
        for group in 0..children {
            mounts.push_str("let child = RouteSet::new(&root);\n");
            for route in 0..routes {
                let handler = if missing && group + 1 == children && route + 1 == routes {
                    "late"
                } else {
                    "read"
                };
                writeln!(
                    mounts,
                    r#"let child = child.mount(root.lit("item{group}_{route}").get().route_deps({handler}));"#
                )
                .unwrap();
            }
            mounts.push_str("let parent = parent.mount(child);\n");
        }
        let mut source = format!(
            r#"
#[derive(Default)]
struct Inbox;
#[derive(Clone)]
struct Mail;
type Inputs = ({mail});
async fn read(_: &Cx, _: Inputs) -> Result<&'static str> {{ Ok("ok") }}
fn wrap<M: TypedMountable + 'static>(item: M) -> impl TypedMountable<Needs = M::Needs> {{
    RouteSet::new(&Scope::root()).mount(item)
}}
fn build(schema: Schema) {{
    let plan = cadre::app!().database::<PrimaryDb>(schema).provide(Mail);
    plan.bind_routes(|_: Inbox| {{
        {mounts}
        parent
    }});
}}
"#
        );
        if missing {
            writeln!(
                source,
                r#"
#[derive(Clone)]
struct Late;
type LateInputs = ({}Service<Late>);
async fn late(_: &Cx, _: LateInputs) -> Result<&'static str> {{ Ok("ok") }}"#,
                "Service<Mail>, ".repeat(inputs - 1)
            )
            .unwrap();
        } else {
            writeln!(
                source,
                r#"
fn checked(router: CheckedRouter<RouteNeeds<Service<Mail>>>) {{
    {mounts}
    let _ = router.mount_sub(parent);
}}"#
            )
            .unwrap();
        }
        source
    }

    for (children, routes, inputs) in [
        (1, 16, 8),
        (1, 11, 12),
        (1, 16, 12),
        (1, 17, 12),
        (4, 4, 12),
    ] {
        let (success, stderr) = compile(&fixture(children, routes, inputs, false));
        assert!(
            success,
            "{children} children × {routes} routes × {inputs} inputs\n{stderr}"
        );
    }
    missing_dependency(
        "nested_late_missing_provider",
        &fixture(1, 16, 12, true),
        "missing service `Late` required by `Inbox`",
        ".service::<Late>() or .provide(...) or Service<Late> in .register",
    );
}

#[test]
fn bind_routes_checks_three_hundred_mounts() {
    use std::fmt::Write;

    let mut mounts = String::from("let root = Scope::root();\nlet set = RouteSet::new(&root);\n");
    for i in 0..299 {
        writeln!(
            mounts,
            r#"let set = set.mount(root.lit("item{i}").get().route_deps(read));"#
        )
        .unwrap();
    }
    let fixture = |last: &str| {
        format!(
            r#"
#[derive(Default)]
struct ManyRoutes;
type Inputs = (Service<u8>, Service<u16>, Service<u32>, Service<u64>);
async fn read(_: &Cx, _: Inputs) -> Result<&'static str> {{ Ok("ok") }}
fn build(schema: Schema) {{
    let plan = cadre::app!().database::<PrimaryDb>(schema).provide(0u8).provide(0u16).provide(0u32).provide(0u64);
    plan.bind_routes(|_: ManyRoutes| {{
        {mounts}
        set.mount(root.lit("last").get().route_deps({last}))
    }});
}}
"#
        )
    };
    let valid = fixture("read");
    let (success, stderr) = compile(&format!(
        r#"
{valid}
fn nested(router: CheckedRouter<RouteNeeds<Inputs>>) {{
    {mounts}
    let _ = router.mount_sub(RouteSet::new(&root).mount(set));
}}
"#
    ));
    assert!(success, "{stderr}");

    let missing = fixture("late");
    missing_dependency(
        "late_missing_provider",
        &format!(
            r#"
#[derive(Clone)]
struct Late;
type LateInputs = (Service<u8>, Service<u16>, Service<u32>, Service<Late>);
async fn late(_: &Cx, _: LateInputs) -> Result<&'static str> {{ Ok("ok") }}
{missing}
"#
        ),
        "missing service `Late` required by `ManyRoutes`",
        ".service::<Late>() or .provide(...) or Service<Late> in .register",
    );
}

#[test]
fn actorless_schedules_require_plain_jobs() {
    let calls = [
        ("minutes", r#"s.every_minutes("m", 1, make)"#),
        ("seconds", r#"s.every_seconds("s", 1, make)"#),
        ("daily", r#"s.daily_at("d", 0, 0, 0, "UTC", make)"#),
        ("cron", r#"s.cron("c", "* * * * *", "UTC", make)"#),
        ("new", r#"cadre::CronSchedule::new("n", expr, make)"#),
    ];
    let source = |inputs: &str, body: &str| {
        format!(
            r#"
#[derive(cadre::serde::Serialize, cadre::serde::Deserialize)]
#[serde(crate = "cadre::serde", bound = "")]
struct Report<B>(std::marker::PhantomData<B>);
impl<B: cadre::AuthBackend> define::Job for Report<B> {{
    const NAME: &'static str = "report";
    type Inputs = {inputs};
    async fn run(self, _: &JobCx, _: Delivery, _: Self::Inputs) -> Result<()> {{ Ok(()) }}
}}
fn schedule<B: cadre::AuthBackend>(s: &mut cadre::JobSchedules<Report<B>>, expr: cadre::ScheduleExpr) {{
    let make = |_| Report::<B>(std::marker::PhantomData);
    {body}
}}
"#
        )
    };
    let delegated = "(Service<String>, ((), (Delegated<B>,)))";
    for (name, call) in calls {
        compile_fail(
            name,
            &source(delegated, &format!("let _ = {call};")),
            &["error[E0277]", "PlainJob", "CronSchedule::new_with_options"],
        );
    }
    let body = calls.map(|(_, call)| format!("let _ = {call};")).join("\n");
    let (success, stderr) = compile(&source("(Service<String>, ((), Db))", &body));
    assert!(success, "{stderr}");

    let (success, stderr) = compile(&source(
        delegated,
        r#"
        let _ = cadre::JobSchedules::<Report<B>>::collect();
        let _ = cadre::CronSchedule::new_with_options("delegated", expr, move |ts| {
            (make(ts), JobEnqueueOptions::default().delegated(cadre::ActorId::new("7")))
        });
        "#,
    ));
    assert!(success, "{stderr}");
}

#[test]
fn invalid_registrations_point_to_the_register_call() {
    for (registration, hint) in [
        ("Mail", "Service<S>"),
        ("Job<Mail>", "define::Job"),
        (
            "Routine<cadre::PurgeExpiredFlash>",
            ".routine::<R>(cadence)",
        ),
        (
            "Concurrency<Pool, 2, Job<cadre::PurgeExpiredFlash>>",
            "High<J>, Normal<J> or Low<J>",
        ),
        (
            "((), (), (), (), (), (), (), (), (), (), ())",
            "nest tuples",
        ),
    ] {
        for start in ["cadre::app!()", "cadre::app!().into_builder()"] {
            compile_fail(
                registration,
                &format!(
                    r#"
#[derive(Clone)]
struct Mail;
impl define::Service for Mail {{
    type Inputs = ();
    fn boot(_: ()) -> Result<Self> {{ Ok(Self) }}
}}
struct Pool;
impl Limit for Pool {{ const NAME: &'static str = "pool"; }}
type Entries = {registration};
fn build() {{ let _ = {start}.register::<Entries>(); }}
"#
                ),
                &["error[E0277]", "register::<Entries>", hint],
            );
        }
    }
}

#[test]
fn get_handler_dependency_suggests_typed_bindings() {
    compile_fail(
        "get_handler_dependency",
        r#"
async fn inbox(_: &Cx, _: Service<String>) -> Result<String> { Ok(String::new()) }
fn mount(scope: Scope) { let _ = scope.get().route(inbox); }
"#,
        &[
            "Service<String>",
            ".route_deps",
            ".page_deps",
            ".route_with_deps",
            ".page_with_deps",
        ],
    );
}

#[test]
fn nested_registration_and_member_tuples_accept_ten_entries_per_level() {
    let (success, stderr) = compile(
        r#"
struct Pool;
impl Limit for Pool { const NAME: &'static str = "pool"; }
type Ten = ((), (), (), (), (), (), (), (), (), ());
type Maintenance = (Ten, Concurrency<Pool, 2, (Ten, Capped<High<cadre::PurgeExpiredFlash>, 1>)>);
fn build<R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) {
    cadre::app!().register::<Maintenance>().database::<PrimaryDb>(schema).routes::<R>();
}
"#,
    );
    assert!(success, "{stderr}");
}

#[test]
fn register_checks_nested_entries_at_the_call() {
    for start in ["cadre::app!()", "cadre::app!().into_builder()"] {
        for (entry, hint) in [
            (
                "Routine<cadre::PurgeExpiredFlash>",
                ".routine::<R>(cadence)",
            ),
            ("u32", "Service<S>"),
            (
                "Concurrency<Pool, 2, Job<cadre::PurgeExpiredFlash>>",
                "High<J>, Normal<J> or Low<J>",
            ),
        ] {
            compile_fail(
                entry,
                &format!(
                    r#"
struct Pool;
impl Limit for Pool {{ const NAME: &'static str = "pool"; }}
type Entries = ((), ({entry},));
fn build() {{ let _ = {start}.register::<Entries>(); }}
"#
                ),
                &["error[E0277]", "register::<Entries>", hint],
            );
        }
    }
}

#[test]
fn register_closes_pending_job_slots() {
    for start in ["cadre::app!()", "cadre::app!().into_builder()"] {
        for chain in ["job::<J>().register::<()>()", "register::<((Job<J>,),)>()"] {
            compile_fail(
                chain,
                &format!(
                    r#"
fn build<J: define::Job<Inputs = ()>>() {{
    let app = {start}.{chain};
    let _ = app.max_concurrent(2);
}}
"#
                ),
                &["error[E0599]", "max_concurrent"],
            );
        }
    }
}

#[test]
fn register_names_missing_service_and_owner_at_routes() {
    for start in ["cadre::app!()", "cadre::app!().into_builder()"] {
        missing_dependency(
            start,
            &format!(
                r#"
#[derive(Clone)]
struct Audit;
#[derive(Clone)]
struct Ledger;
impl define::Service for Ledger {{
    type Inputs = Service<Audit>;
    fn boot(_: Self::Inputs) -> Result<Self> {{ Ok(Self) }}
}}
type Entries = ((Service<Ledger>,),);
fn build<R: TypedRouteTree<Needs = cadre::Nil> + Default + 'static>(schema: Schema) {{
    let app = {start}.register::<Entries>().database::<PrimaryDb>(schema);
    app.routes::<R>();
}}
"#
            ),
            "missing service `Audit` required by `Ledger`",
            ".service::<Audit>() or .provide(...) or Service<Audit> in .register",
        );
    }
}

// These fixtures compile as a downstream crate. Each negative probe changes
// one part of a working command so a missing import cannot pass as a test.
const AUTH_COMMANDS: &str = r#"
use cadre::{AuthUser, IdentityLoader, toasty::Executor, action_cases, case, match_case};
#[derive(Clone)]
struct User;
impl AuthUser for User { type Id=u64; fn id(&self)->u64{1} }
#[derive(Default)]
struct Loader<const N: usize=0>;
impl<const N:usize> IdentityLoader for Loader<N>{
    type User=User;
    type Membership=Seat;
    type TenantId=u64;
    type BearerGrant=();
    type SessionMeta=();
    async fn load_user(&self,_:&mut dyn Executor,_:u64)->Result<Option<User>>{unreachable!()}
    async fn load_membership(&self,_:&mut dyn Executor,_:&u64,_:&User)->Result<Option<Seat>>{unreachable!()}
}
struct Seat;
impl MemberOf<User,u64> for Seat {fn tenant_for(&self,_:&User)->Option<&u64>{Some(&7)}}
type Backend=ManagedAuth<Loader>;
struct OtherDb;
impl cadre::define::Database for OtherDb {const NAME:&'static str="other";}
struct Incident;
impl ScopedResource for Incident {
    type Backend=Backend;
    fn tenant(&self)->&u64{&7}
}
macro_rules! policy {
    ($name:ident,$on:ty)=>{
        #[derive(Clone, Copy, Default)] struct $name;
        impl Action for $name {
            type On=$on;
            fn decide(self,_:&Check<Self>)->Decision{Decision::Allow}
        }
    }
}
policy!(Browse,Read<Incident>);
policy!(Edit,Write<Incident,ByKey<u64>>);
policy!(Create,Write<Within<Backend>>);
policy!(Access,Write<Incident>);
policy!(Approve,Write<Incident, AllowJobs>);
impl Load<Edit> for Incident {
    async fn load(_:&mut Tx<'_>,_:&User,_:Edit,_:u64)->Result<Self>{Ok(Incident)}
}
action_cases! {
    #[derive(Clone,Copy)]
    enum Update { Publish, Resolve }
}
impl Action for Update {
    type On=Write<Incident>;
    fn decide(self,_:&Check<Self>)->Decision{
        match self { Update::Publish | Update::Resolve=>Decision::Allow }
    }
}
fn publish(g:case!(Update::Publish)){let _=g.into_parts();}
fn resolve(g:case!(Update::Resolve)){let _=g.into_parts();}
fn send(grant:Proof<'_,'_,Update>)->Result<()> {
    match_case! { grant as checked;
        Update::Publish => publish(checked),
        Update::Resolve => resolve(checked),
    }
    Ok(())
}
fn worker<A:cadre::DelegatedAction>(){}
fn approve(g:Proof<'_,'_,Approve>) { let _=g.into_parts(); }
async fn revise(g:Proof<'_,'_,Edit>,_:())->Result<()> {let _=g.into_parts();Ok(())}
async fn command(cx:&Cx,auth:Auth<Backend>,db:&mut Db)->Result<()> {
    worker::<Approve>();
    cx.execute(revise,auth,db,7,()).await
}
async fn in_tx(cx:&Cx,auth:&Auth<Backend>,db:&mut Db)->Result<()> {
    let mut tx=db.begin().await?;
    let grant=auth.write(cx,&mut tx,Edit.on(7)).await?;
    revise(grant,()).await?;
    tx.commit().await?;
    Ok(())
}
struct Slot;
impl cadre::Resource for Slot {
    type TenantId=u64;
    fn tenant_id(&self)->Option<&u64>{None}
}
policy!(Reserve, Write<Global<Backend,Slot>,ByKey<u64>>);
impl Load<Reserve> for Slot {
    async fn load(_:&mut Tx<'_>,_:&User,_:Reserve,_:u64)->Result<Self>{Ok(Slot)}
}
policy!(Archive, Write<Global<Backend,Slot>,ByKey<String, OtherDb>>);
impl Load<Archive> for Slot {
    async fn load(_:&mut Tx<'_, OtherDb>,_:&User,_:Archive,_:String)->Result<Self>{Ok(Slot)}
}
// This tests proof inference only. Managed auth cannot recheck on OtherDb.
fn archive(g:Proof<'_,'_,Archive>){
    let (tx,slot,user) = g.into_parts();
    let _: (&mut Tx<'_,OtherDb>, Slot, User) = (tx,slot,user);
}
async fn reserve(g:Proof<'_,'_,Reserve>,_:())->Result<()>{let _=g.into_parts();Ok(())}
async fn global_command(cx:&Cx,auth:Auth<Backend>,db:&mut Db)->Result<()> {
    cx.execute(reserve,auth,db,7,()).await
}
"#;

#[test]
fn keyed_write_diagnostics() {
    // Infer these from the command before checking the individual arguments.
    for (name, old, new, expected, found) in [
        (
            "wrong command backend",
            "auth:Auth<Backend>",
            "auth:Auth<ManagedAuth<Loader<1>>>",
            "expected struct `Auth<ManagedAuth<Loader<0>>>`",
            "found struct `Auth<ManagedAuth<Loader<1>>>`",
        ),
        (
            "wrong command database",
            "global_command(cx:&Cx,auth:Auth<Backend>,db:&mut Db)",
            "global_command(cx:&Cx,auth:Auth<Backend>,db:&mut Db<OtherDb>)",
            "expected mutable reference `&mut Db<PrimaryDb>`",
            "found mutable reference `&mut Db<OtherDb>`",
        ),
    ] {
        assert!(AUTH_COMMANDS.contains(old));
        compile_fail(
            name,
            &AUTH_COMMANDS.replacen(old, new, 1),
            &["error[E0308]", "cx.execute(", expected, found],
        );
    }

    // Check an action used twice and another with no handler. A failed
    // declaration must not generate extra errors at the call sites.
    for (action, target) in [
        ("Edit", "Incident"),
        ("Reserve", "Slot"),
        ("Archive", "Slot"),
    ] {
        let loader = format!("impl Load<{action}> for {target}");
        let source = AUTH_COMMANDS.replace(&loader, &format!("#[cfg(any())] {loader}"));
        compile_fail(
            action,
            &source,
            &[
                &format!("error[E0277]: no loader for `{action}` on `{target}`"),
                &format!("policy!({action},"),
                &format!("implement Load<{action}> for {target}"),
            ],
        );
    }
    for (name, old, new, expected) in [
        (
            "wrong key",
            "Edit.on(7)",
            "Edit.on(Incident)",
            "expected `u64`, found `Incident`",
        ),
        (
            "wrong global key",
            "cx.execute(reserve,auth,db,7,())",
            "cx.execute(reserve,auth,db,Slot,())",
            "expected `u64`, found `Slot`",
        ),
        (
            "missing auth",
            "cx.execute(reserve,auth,db,7,())",
            "cx.execute(reserve,db,7,())",
            "argument #2 of type `cadre::Auth",
        ),
        (
            "key and payload exchanged",
            "cx.execute(reserve,auth,db,7,())",
            "cx.execute(reserve,auth,db,(),7)",
            "help: swap these arguments",
        ),
        (
            "wrong loader parameter",
            "_:Reserve,_:u64",
            "_:Reserve,_:String",
            "method `load` has an incompatible type",
        ),
        (
            "wrong transaction database",
            "in_tx(cx:&Cx,auth:&Auth<Backend>,db:&mut Db)",
            "in_tx(cx:&Cx,auth:&Auth<Backend>,db:&mut Db<OtherDb>)",
            "OtherDb",
        ),
        (
            "wrong inferred proof database",
            "let _: (&mut Tx<'_,OtherDb>, Slot, User)",
            "let _: (&mut Tx<'_>, Slot, User)",
            "OtherDb",
        ),
    ] {
        assert!(AUTH_COMMANDS.contains(old));
        compile_fail(name, &AUTH_COMMANDS.replacen(old, new, 1), &[expected]);
    }
}

#[test]
fn command_keys_distinguish_id_roles() {
    // Change only the key. Both IDs are positive integers on the wire.
    let good = format!("cadre::id_types!(EventId, TicketId);\n{AUTH_COMMANDS}")
        .replace("Slot>,ByKey<u64>", "Slot>,ByKey<(EventId, TicketId)>")
        .replace("_:Reserve,_:u64", "_:Reserve,_:(EventId, TicketId)")
        .replace("cx.execute(reserve,auth,db,7,())",
            "let event=EventId::new(1)?; let ticket=TicketId::new(2)?;\n    cx.execute(reserve,auth,db,(event,ticket),())");
    let (ok, errors) = compile(&good);
    assert!(ok, "{errors}");
    let swapped = good.replace("(event,ticket)", "(ticket,event)");
    let (ok, errors) = compile(&swapped);
    assert!(
        !ok && errors.contains("expected `EventId`, found `TicketId`")
            && errors.contains("expected `TicketId`, found `EventId`"),
        "{errors}"
    );
}

#[test]
fn discarding_a_command_proof_is_visible() {
    let source = format!(
        r#"{AUTH_COMMANDS}
#[deny(unused_must_use)]
async fn check(cx:&Cx, auth:Auth<Backend>, tx:&mut Tx<'_>)->Result<()> {{
    auth.write(cx, tx, Edit.on(7)).await?;
    Ok(())
}}
"#
    );
    let (ok, errors) = compile(&source);
    assert!(
        !ok && errors.contains("unused `cadre::Proof`")
            && errors.contains("pass the proof to a command"),
        "{errors}"
    );
    let explicit = source.replace("    auth.write(cx, tx,", "    let _ = auth.write(cx, tx,");
    let (ok, errors) = compile(&explicit);
    assert!(ok, "{errors}");
}

#[test]
fn supplied_record_points_to_write() {
    let source = format!(
        r#"{AUTH_COMMANDS}
async fn change(g:Proof<'_,'_,Access>,_:())->Result<()>{{let _=g.into_parts();Ok(())}}
async fn invalid(cx:&Cx,auth:Auth<Backend>,db:&mut Db)->Result<()> {{
    cx.execute(change,auth,db,Incident,()).await
}}
"#
    );
    let (ok, errors) = compile(&source);
    let first = errors.split("= help:").next().unwrap();
    assert!(
        !ok && first.starts_with("error[E0277]: cx.execute requires a keyed action")
            && first.contains("use auth.write")
            && first.contains("ByKey"),
        "{errors}"
    );
}

#[test]
fn keyed_write_corrections_appear_on_the_first_span() {
    // rustc repeats an async bound at the call and await. Keep the remedy on
    // the initial span, before any discussion of lower-level traits.
    for (action, record) in [("Edit", "Incident"), ("Reserve", "Slot")] {
        let source = format!(
            r#"{AUTH_COMMANDS}
async fn borrowed(cx:&Cx, auth:Auth<Backend>, tx:&mut Tx<'_>, row:&{record})->Result<()> {{
    auth.authorize_in_tx(cx, tx, {action}, row).await?;
    Ok(())
}}
"#
        );
        let (ok, errors) = compile(&source);
        let first = errors.split("\nhelp:").next().unwrap();
        assert!(
            !ok && first.starts_with(&format!(
                "error[E0277]: `{action}` cannot authorize a borrowed record"
            )) && first.contains(&format!("auth.write(cx, tx, {action}.on(key)).await")),
            "{errors}"
        );
    }
}

#[test]
fn managed_auth_requires_a_supported_command_database() {
    let source = format!(
        r#"{AUTH_COMMANDS}
async fn store(g:Proof<'_,'_,Archive>,_:())->Result<()>{{archive(g);Ok(())}}
async fn invalid(cx:&Cx,auth:Auth<Backend>,db:&mut Db<OtherDb>)->Result<()> {{
    cx.execute(store,auth,db,String::new(),()).await
}}
"#
    );
    let (ok, errors) = compile(&source);
    assert!(
        !ok && errors.contains("does not support transactional auth rechecks")
            && errors.contains("OtherDb")
            && errors.contains("select a database")
            && !errors.contains("pass `&mut tx`"),
        "{errors}"
    );
}

#[test]
fn command_proof_contracts() {
    let (ok, errors) = compile(AUTH_COMMANDS);
    assert!(ok, "{errors}");
    for (name, old, new, expected) in [
        (
            "publish cannot close",
            "publish(checked)",
            "resolve(checked)",
            "expected `Resolve",
        ),
        (
            "resolve cannot publish",
            "resolve(checked)",
            "publish(checked)",
            "expected `Publish",
        ),
        (
            "unnarrowed update",
            "publish(checked)",
            "publish(grant)",
            "expected `Publish",
        ),
        (
            "consumed grant",
            "revise(grant,()).await?;",
            "revise(grant,()).await?; revise(grant,()).await?;",
            "E0382",
        ),
        (
            "commit before use",
            "revise(grant,()).await?;\n    tx.commit().await?;",
            "tx.commit().await?; revise(grant,()).await?;",
            "E0505",
        ),
        (
            "exclusive borrow",
            "revise(grant,()).await?;",
            "let _other = &mut tx; revise(grant,()).await?;",
            "E0499",
        ),
        (
            "ordinary worker",
            "worker::<Approve>();",
            "worker::<Access>();",
            "not enabled for delegated jobs",
        ),
        (
            "wildcard",
            "Update::Resolve => resolve(checked)",
            "_ => ()",
            "expected Action::Variant",
        ),
        (
            "new operation",
            "Publish, Resolve",
            "Publish, Resolve, Retract",
            "Retract",
        ),
    ] {
        assert!(AUTH_COMMANDS.contains(old));
        let source = AUTH_COMMANDS.replacen(old, new, 1);
        let (ok, errors) = compile(&source);
        assert!(!ok && errors.contains(expected), "{name}: {errors}");
        if name == "new operation" {
            assert_eq!(errors.matches("error[E0004]").count(), 2, "{errors}");
        }
    }
    for (source, expected) in [
        (
            "fn wrong_worker(){worker::<Edit>();}",
            "not enabled for delegated jobs",
        ),
        (
            "policy!(Invalid, Write<Incident, (ByKey<u64>, AllowJobs)>);",
            "invalid write policy",
        ),
        (
            "impl Load<Access> for Incident {async fn load(_:&mut Tx<'_>,_:&User,_:Access,_:Incident)->Result<Self>{Ok(Incident)}}",
            "Keyed",
        ),
        (
            "policy!(Nested, Write<ByKey<Incident>, ByKey<u64>>);",
            "Bound",
        ),
        (
            "policy!(Collection, Write<Within<Backend>, ByKey<u64>>);",
            "Resource",
        ),
        ("fn read(g:Proof<Browse>){let _=g.into_parts();}", "E0599"),
        ("fn receipt(g:Proof<Access>){approve(g);}", "E0308"),
        ("fn tenant(g:Proof<Create>){approve(g);}", "E0308"),
        (
            "fn wrong_db(g:Proof<'_,'_,Approve,OtherDb>){approve(g);}",
            "E0308",
        ),
        (
            "fn borrowed(g:cadre::auth::Proof<Approve>){approve(g);}",
            "E0308",
        ),
        (
            "impl cadre::DelegatedAction for Access {fn decide_delegated(self,_:&User,_:Option<&Seat>,_:Option<&()>,_:&Incident)->Decision{Decision::Allow}}",
            "Sealed",
        ),
        (
            "fn forge(g:case!(Update::Publish)){let _=g.proof;}",
            "E0616",
        ),
    ] {
        let (ok, errors) = compile(&format!("{AUTH_COMMANDS}\n{source}"));
        assert!(!ok && errors.contains(expected), "{source}: {errors}");
    }
}
