//! Application operations and startup for scripts and tests.

use std::{
    any::{TypeId, type_name},
    collections::{HashMap, HashSet},
    ffi::OsString,
    fmt,
    future::Future,
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
};

use clap::{Parser, Subcommand, error::ErrorKind};
use tokio::net::TcpListener;

use crate::{
    App, Clock, ConfigDocument, Database, DatabaseConfig, Db, Driver, Error, JobRegistry,
    PrimaryDb, Profile, ResolvedConfig, Result, Runtime, ServiceOverrides, SharedClock,
    SystemClock, define,
    jobs::shutdown_signal,
    service::{ScopedDatabases, ServiceConfig, ServiceResolver, ServiceValues},
    toasty::Db as RawDb,
};

/// Opened databases, services, and optional enqueue support for one script.
pub struct RuntimeScope {
    profile: Profile,
    clock: SharedClock,
    databases: ScopedDatabases,
    services: ServiceValues,
    jobs: Option<JobRegistry>,
}

impl fmt::Debug for RuntimeScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeScope")
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

impl RuntimeScope {
    pub async fn requeue_dead(&self, filter: crate::DeadFilter) -> Result<crate::RequeueReport> {
        crate::requeue_dead(&mut self.primary_db()?, filter, self.clock().now_utc()).await
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    pub fn clock(&self) -> &dyn Clock {
        self.clock.0.as_ref()
    }

    pub fn shared_clock(&self) -> SharedClock {
        self.clock.clone()
    }

    pub fn db(&self) -> Result<Db<PrimaryDb>> {
        self.db_for::<PrimaryDb>()
    }

    pub fn db_for<D: Database>(&self) -> Result<Db<D>> {
        self.database::<D>()
    }

    pub fn primary_db(&self) -> Result<RawDb> {
        self.databases
            .handle::<PrimaryDb>(self.shared_clock())
            .ok_or_else(|| Error::msg("primary database was not requested"))?
            .raw()
    }

    pub fn database<D: Database>(&self) -> Result<Db<D>> {
        self.databases
            .handle::<D>(self.shared_clock())
            .ok_or_else(|| Error::msg(format!("database `{}` was not requested", D::NAME)))
    }

    pub fn service<S: Send + Sync + 'static>(&self) -> Result<&S> {
        self.services
            .get(&TypeId::of::<S>())
            .and_then(|value| value.downcast_ref())
            .ok_or_else(|| Error::msg(format!("service `{}` was not requested", type_name::<S>())))
    }

    pub fn jobs_for<C: crate::Catalog>(&self) -> Result<crate::Jobs<C>> {
        self.jobs()?.jobs_for::<C>()
    }

    pub fn jobs(&self) -> Result<crate::JobProducer> {
        self.jobs
            .clone()
            .map(crate::JobProducer::new)
            .ok_or_else(|| Error::msg("jobs were not requested (call .jobs() on RuntimeLoader)"))
    }

    pub fn require_non_production(&self) -> Result<()> {
        if self.profile == Profile::Production {
            return Err(Error::msg("this operation is disabled in Production"));
        }
        Ok(())
    }
}

/// Opens the application resources requested by a script.
#[must_use]
pub struct RuntimeLoader<'env> {
    blueprint: App,
    config_path: Option<PathBuf>,
    secrets_path: Option<PathBuf>,
    document: Option<ConfigDocument<'env>>,
    clock: SharedClock,
    databases: HashMap<TypeId, &'static str>,
    services: Vec<(TypeId, &'static str)>,
    all_databases: bool,
    jobs: bool,
    check_schema: bool,
}

impl<'env> RuntimeLoader<'env> {
    pub fn config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_path = Some(path.into());
        self
    }

    pub fn secrets_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.secrets_path = Some(path.into());
        self
    }

    /// Uses an already parsed document in place of loading the configured paths.
    pub fn config_document<'doc>(self, document: ConfigDocument<'doc>) -> RuntimeLoader<'doc> {
        RuntimeLoader {
            blueprint: self.blueprint,
            config_path: self.config_path,
            secrets_path: self.secrets_path,
            document: Some(document),
            clock: self.clock,
            databases: self.databases,
            services: self.services,
            all_databases: self.all_databases,
            jobs: self.jobs,
            check_schema: self.check_schema,
        }
    }

    pub fn clock(mut self, clock: impl Clock) -> Self {
        self.clock = SharedClock(Arc::new(clock));
        self
    }

    pub fn skip_schema_check(mut self) -> Self {
        self.check_schema = false;
        self
    }

    pub fn database<D: Database>(mut self) -> Self {
        self.databases.insert(TypeId::of::<D>(), D::NAME);
        self
    }

    pub fn all_databases(mut self) -> Self {
        self.all_databases = true;
        self
    }

    pub fn service<S: define::Service>(mut self) -> Self {
        self.services.push((TypeId::of::<S>(), type_name::<S>()));
        self
    }

    pub fn jobs(mut self) -> Self {
        self.jobs = true;
        self
    }

    pub async fn open(self) -> Result<RuntimeScope> {
        let Self {
            mut blueprint,
            config_path,
            secrets_path,
            document,
            clock,
            mut databases,
            services,
            all_databases,
            jobs,
            check_schema,
        } = self;
        let document = match document {
            Some(document) => document,
            None => ConfigDocument::load_files(
                blueprint.config_path(config_path)?,
                secrets_path.as_deref(),
            )?,
        };
        let profile = document.profile();
        let overrides = ServiceOverrides::new();
        blueprint.validate_inputs(&overrides)?;
        databases.extend(
            blueprint
                .services
                .requested_databases(&services, &overrides)?,
        );
        let registry = blueprint.prepare_scope_jobs(&document)?;
        if jobs {
            databases.insert(TypeId::of::<PrimaryDb>(), PrimaryDb::NAME);
        }
        for (&marker, &name) in &databases {
            if !blueprint.databases.iter().any(|db| db.marker == marker) {
                return Err(Error::msg(format!("undeclared database `{name}`")));
            }
        }
        blueprint.validate_database_declarations()?;

        let mut opened = ScopedDatabases::default();
        let selected = blueprint
            .open_selected(&document, check_schema.then_some(profile), |db| {
                all_databases || databases.contains_key(&db.marker)
            })
            .await?;
        for (declaration, database) in selected {
            opened.register(declaration, database.db);
        }

        let resolver = ServiceResolver::from_source(
            &blueprint.services,
            ServiceConfig::Document(&document),
            opened,
            Arc::clone(&clock.0),
            &overrides,
        );
        for (id, name) in services {
            resolver.value(id, name)?;
        }
        let (databases, services) = resolver.into_scope();
        let jobs = if jobs {
            Some(
                registry
                    .with_databases(databases.primary_map()?.clone())
                    .with_shared_services(Arc::new(services.clone()))
                    .build()?,
            )
        } else {
            None
        };
        Ok(RuntimeScope {
            profile,
            clock,
            databases,
            services,
            jobs,
        })
    }

    /// Opens the scope and runs a script on a new Tokio multi-thread runtime.
    pub fn run<F, Fut>(self, f: F) -> Result<()>
    where
        F: FnOnce(RuntimeScope) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        tokio_runtime()?.block_on(async { f(self.open().await?).await })
    }
}

/// Builds a full application with isolated databases and ephemeral keys.
#[must_use]
pub struct TestLoader<'configure> {
    blueprint: App,
    clock: SharedClock,
    profile: Option<Profile>,
    document: Option<ConfigDocument<'configure>>,
    sections: Vec<(&'static str, toml::Table)>,
    overrides: ServiceOverrides,
    configure: Vec<ConfigureTest<'configure>>,
    postgres: Option<String>,
    paths: HashMap<TypeId, (&'static str, PathBuf)>,
}

type ConfigureTest<'configure> = Box<dyn FnOnce(&mut ResolvedConfig) + 'configure>;

impl<'configure> TestLoader<'configure> {
    pub fn clock(mut self, clock: impl Clock) -> Self {
        self.clock = SharedClock(Arc::new(clock));
        self
    }

    pub fn profile(mut self, profile: Profile) -> Self {
        self.profile = Some(profile);
        self
    }

    /// Replaces the table at the typed section's path with the parsed TOML body.
    /// Section overrides apply to the supplied document or the synthesized test defaults.
    pub fn section_toml<S: crate::ConfigSection>(
        mut self,
        body: &str,
    ) -> std::result::Result<Self, crate::ConfigError> {
        self.sections
            .push((S::PATH, crate::config::parse_table(body, S::PATH)?));
        Ok(self)
    }

    /// Uses the document's profile and settings with isolated test databases.
    /// An explicit `profile` takes precedence before validating secrets and deriving keys.
    pub fn config_document(mut self, document: ConfigDocument<'configure>) -> Self {
        self.document = Some(document);
        self
    }

    pub fn replace<S: Clone + Send + Sync + 'static>(mut self, value: S) -> Self {
        self.overrides = self.overrides.replace(value);
        self
    }

    /// Applies changes after the default database and queue settings are synthesized.
    pub fn config(mut self, configure: impl FnOnce(&mut ResolvedConfig) + 'configure) -> Self {
        self.configure.push(Box::new(configure));
        self
    }

    /// Uses this PostgreSQL server for isolated test schemas.
    /// Defaults to CADRE_TEST_POSTGRES_URL.
    pub fn postgres(mut self, server_url: impl Into<String>) -> Self {
        self.postgres = Some(server_url.into());
        self
    }

    pub fn database_at<D: Database>(mut self, path: impl Into<PathBuf>) -> Self {
        self.paths.insert(TypeId::of::<D>(), (D::NAME, path.into()));
        self
    }

    pub async fn open(self) -> Result<Runtime> {
        let Self {
            mut blueprint,
            clock,
            profile,
            overrides,
            configure,
            mut paths,
            postgres,
            document,
            sections,
        } = self;
        let mut document = match document {
            Some(document) => document,
            None => ConfigDocument::from_toml_str_with_env(
                "[app]\nname = 'test'\nprofile = 'test'\npublic_origin = 'https://app.test'",
                None,
                |_| None,
            )?,
        };
        for (path, body) in sections {
            document.insert_section(path, body)?;
        }
        let profile = profile.unwrap_or(document.profile());
        document.set_profile(profile);
        let mut config = blueprint.resolve_config(&document, &overrides)?;
        config.databases.clear();
        blueprint.default_queue_configs(&mut config);
        blueprint.validate_database_declarations()?;
        let server = postgres.or_else(|| std::env::var("CADRE_TEST_POSTGRES_URL").ok());
        let mut pending_schemas = Vec::new();
        for (index, declaration) in blueprint.databases.iter().enumerate() {
            let path = paths.remove(&declaration.marker).map(|(_, path)| path);
            let url = if declaration.schema.driver() == Driver::Postgres {
                let name = declaration.name;
                if path.is_some() {
                    return Err(Error::msg(format!(
                        "database_at is only for SQLite; database `{name}` declares PostgreSQL"
                    )));
                }
                let server = server.as_deref().filter(|url| !url.is_empty()).ok_or_else(||
                    Error::msg(format!("PostgreSQL database `{name}` needs a server URL via postgres() or CADRE_TEST_POSTGRES_URL"))
                )?;
                let (schema, url) = TestSchema::target(server)?;
                pending_schemas.push((index, server, schema, url.clone()));
                Some(url.into())
            } else {
                None
            };
            let database = DatabaseConfig {
                memory: url.is_none() && path.is_none(),
                path,
                url,
                auto_schema: profile != Profile::Production,
                ..DatabaseConfig::default()
            };
            if declaration.is_primary {
                config.database = database.clone();
            }
            config.databases.insert(declaration.name.into(), database);
        }
        if let Some((name, _)) = paths.into_values().next() {
            return Err(Error::msg(format!("undeclared database `{name}`")));
        }
        for apply in configure {
            apply(&mut config);
        }
        if config.profile() != profile {
            return Err(Error::msg(
                "configured profile must match the TestLoader profile",
            ));
        }
        crate::database::validate_database_targets(blueprint.databases.iter().filter_map(|db| {
            config
                .databases
                .get(db.name)
                .map(|cfg| (db.name, db.schema.driver(), cfg))
        }))?;
        let plan = blueprint.prepare_build(&mut config, &overrides)?;
        let mut schemas = Vec::new();
        for (index, server, schema, url) in pending_schemas {
            let declaration = &blueprint.databases[index];
            let database = config
                .databases
                .get(declaration.name)
                .ok_or_else(|| Error::msg(format!("missing database `{}`", declaration.name)))?;
            if database.url.as_ref().map(|value| value.expose()) != Some(&url) {
                return Err(Error::msg(
                    "TestLoader requires its isolated PostgreSQL URL",
                ));
            }
            schemas.push(TestSchema::create(server, schema).await?);
            if !database.auto_schema {
                let (opened, activation) = declaration.prepare(database.clone(), false).await?;
                activation.activate().await?;
                opened.migrate().await?;
            }
        }
        let mut runtime = blueprint
            .build_prepared(config, overrides, clock.0, plan)
            .await?;
        runtime.test_schemas = schemas;
        Ok(runtime)
    }
}

// Keep each schema alive for the runtime, including all of its pooled connections.
pub(crate) struct TestSchema {
    server: crate::Secret<String>,
    name: String,
}

impl TestSchema {
    pub(crate) fn target(server: &str) -> Result<(String, String)> {
        let nonce = getrandom::u64().map_err(|_| Error::msg("cannot generate test schema name"))?;
        let schema = format!("cadre_test_{nonce:016x}");
        if server.contains('#') {
            return Err(Error::msg(
                "PostgreSQL test server URL cannot contain a fragment",
            ));
        }
        let separator = if server.contains('?') { '&' } else { '?' };
        let url = format!("{server}{separator}options=-c%20search_path%3D{schema}");
        Ok((schema, url))
    }

    async fn admin(server: &str) -> Result<RawDb> {
        let config = DatabaseConfig {
            url: Some(server.to_owned().into()),
            ..Default::default()
        };
        crate::connect_database(Driver::Postgres, &config, toasty::ModelSet::new()).await
    }

    pub(crate) async fn create(server: &str, name: String) -> Result<Self> {
        let mut admin = Self::admin(server).await?;
        toasty::sql::statement(format!("CREATE SCHEMA {name}"))
            .exec(&mut admin)
            .await?;
        Ok(Self {
            server: server.to_owned().into(),
            name,
        })
    }
}

impl Drop for TestSchema {
    fn drop(&mut self) {
        // Tests often drop the Tokio runtime immediately after the app. Finish
        // cleanup on an independent executor so it cannot be cancelled there.
        std::thread::scope(|scope| {
            let cleanup = scope.spawn(|| -> Result<()> {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(async {
                        let mut admin = Self::admin(self.server.expose()).await?;
                        toasty::sql::statement(format!("DROP SCHEMA {} CASCADE", self.name))
                            .exec(&mut admin)
                            .await?;
                        Ok(())
                    })
            });
            if !matches!(cleanup.join(), Ok(Ok(()))) {
                eprintln!("could not remove PostgreSQL test schema {}", self.name);
            }
        });
    }
}

#[derive(Parser)]
#[command(disable_help_subcommand = true)]
struct RunnerArgs {
    /// Explicit path to the Cadre configuration file.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Explicit path to the Cadre secrets file.
    #[arg(long, global = true)]
    secrets: Option<PathBuf>,
    #[command(subcommand)]
    mode: Option<Mode>,
}

#[derive(Debug, Default, PartialEq, Eq, Subcommand)]
enum Mode {
    /// Serve HTTP and start all configured workers and cron.
    #[default]
    Serve,
    /// Serve HTTP only.
    ServeHttp,
    /// Run worker pools.
    Worker {
        /// Comma-separated queue names. Defaults to all configured queues.
        #[arg(long, value_delimiter = ',')]
        queues: Vec<String>,
        /// Job, limit or routine names, optionally qualified with job:, limit: or routine:.
        #[arg(long, value_delimiter = ',', conflicts_with = "queues")]
        only: Vec<String>,
    },
    /// Run the cron scheduler.
    Cron {
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
    },
    /// Apply database migrations.
    Migrate {
        /// Apply migrations to only this database.
        #[arg(long)]
        database: Option<String>,
    },
    /// Probe all opened databases.
    Check,
    /// Show registered routes, databases, queues, jobs, and crons.
    Describe {
        /// Show declared application dependencies grouped by domain.
        #[arg(long)]
        tree: bool,
        /// Show declared Toasty roots and advisory ownership findings.
        #[arg(long, conflicts_with = "tree")]
        models: bool,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
}

fn parse_mode<I, T>(args: I) -> std::result::Result<(RunnerArgs, Mode), clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let mut args = RunnerArgs::try_parse_from(args)?;
    let mode = args.mode.take().unwrap_or_default();
    Ok((args, mode))
}

impl App {
    /// Run only the named jobs, limits or routines, resolving their inputs on demand.
    pub async fn run_selected_until(
        self,
        document: &ConfigDocument<'_>,
        only: &[&str],
        signal: impl Future<Output = ()>,
    ) -> Result<()> {
        if only.is_empty() {
            return Err(Error::msg("expected a job, limit or routine selector"));
        }
        let names = only.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        self.background(document, Some(&[]), &names, signal).await
    }

    pub fn runtime(self) -> RuntimeLoader<'static> {
        RuntimeLoader {
            blueprint: self,
            config_path: None,
            secrets_path: None,
            document: None,
            clock: SharedClock(Arc::new(SystemClock)),
            databases: HashMap::new(),
            services: Vec::new(),
            all_databases: false,
            jobs: false,
            check_schema: true,
        }
    }

    pub fn test<'configure>(self) -> TestLoader<'configure> {
        TestLoader {
            blueprint: self,
            clock: SharedClock(Arc::new(SystemClock)),
            profile: None,
            document: None,
            sections: Vec::new(),
            overrides: ServiceOverrides::new(),
            configure: Vec::new(),
            paths: HashMap::new(),
            postgres: None,
        }
    }

    /// Runs the selected built-in mode with the process arguments on a Tokio runtime.
    pub fn run(self) -> Result<()> {
        tokio_runtime()?.block_on(self.run_with(std::env::args_os(), io::stdout()))
    }

    /// Runs a built-in mode using arguments including the binary name.
    pub async fn run_with<I, T>(self, args: I, mut out: impl Write) -> Result<()>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let (args, mode) = match parse_mode(args) {
            Ok(parsed) => parsed,
            Err(error) if error.kind() == ErrorKind::DisplayHelp => {
                write!(out, "{error}")?;
                return Ok(());
            }
            Err(error) => return Err(Error::msg(error.to_string())),
        };
        let mut app = self;
        let path = app.config_path(args.config)?;
        let document = match mode {
            Mode::Describe { .. } => ConfigDocument::load_plan(&path)?,
            Mode::Worker { .. } | Mode::Cron { .. } => {
                ConfigDocument::load_scoped(&path, args.secrets.as_deref())?
            }
            _ => ConfigDocument::load_files(&path, args.secrets.as_deref())?,
        };
        match &mode {
            Mode::Describe { json, tree, models } => {
                return app.write_plan(&document, *tree, *models, *json, out);
            }
            Mode::Worker { queues, only } => {
                return app
                    .background(&document, Some(queues), only, shutdown_signal())
                    .await;
            }
            Mode::Cron { only } => {
                return app
                    .background(&document, None, only, shutdown_signal())
                    .await;
            }
            Mode::Check => app.read_only = true,
            _ => {}
        }
        if let Mode::Migrate { database } = mode {
            return app
                .migrate_document(&document, database.as_deref(), out)
                .await;
        }
        let runtime = app
            .build_with_document(&document, ServiceOverrides::new(), Arc::new(SystemClock))
            .await?;
        drop(document);
        runtime.run_mode(mode, out).await
    }

    fn config_path(&self, config_path: Option<PathBuf>) -> Result<PathBuf> {
        let config_path =
            match config_path.or_else(|| std::env::var_os("CADRE_CONFIG").map(PathBuf::from)) {
                Some(path) => path,
                None => {
                    let local = PathBuf::from("cadre.toml");
                    if cfg!(debug_assertions)
                        && !local.try_exists()?
                        && let Some(dir) = self.debug_fallback_dir()
                    {
                        dir.join(local)
                    } else {
                        local
                    }
                }
            };
        Ok(config_path)
    }

    pub(crate) fn validate_database_declarations(&self) -> Result<()> {
        let mut names = HashSet::new();
        for declaration in &self.databases {
            if !names.insert(declaration.name) {
                return Err(Error::msg(format!(
                    "duplicate database declaration for `{}`",
                    declaration.name
                )));
            }
            if !declaration.is_primary && declaration.name == PrimaryDb::NAME {
                return Err(Error::msg(
                    "database `main` is reserved for .database::<PrimaryDb>(schema)",
                ));
            }
        }
        if !self.databases.is_empty() && !self.databases.iter().any(|db| db.is_primary) {
            return Err(Error::msg(
                "declare a primary database via .database::<PrimaryDb>(schema)",
            ));
        }
        Ok(())
    }

    pub(crate) async fn open_selected(
        &self,
        document: &ConfigDocument<'_>,
        schema_profile: Option<Profile>,
        select: impl Fn(&crate::app::DatabaseDeclaration) -> bool,
    ) -> Result<Vec<(&crate::app::DatabaseDeclaration, crate::app::OpenDatabase)>> {
        let mut selected = Vec::new();
        for declaration in self.databases.iter().filter(|db| select(db)) {
            let config = document.database(declaration.name)?;
            selected.push((declaration, config));
        }
        crate::database::validate_database_targets(
            selected
                .iter()
                .map(|(db, cfg)| (db.name, db.schema.driver(), cfg)),
        )?;
        let mut prepared = Vec::new();
        for (declaration, config) in selected {
            let (database, activation) = declaration
                .prepare(config, false)
                .await
                .map_err(|error| error.context(format!("database `{}`", declaration.name)))?;
            prepared.push((declaration, database, activation));
        }
        let mut opened = Vec::new();
        for (declaration, database, activation) in prepared {
            database
                .activate(activation, schema_profile)
                .await
                .map_err(|error| error.context(format!("database `{}`", declaration.name)))?;
            opened.push((declaration, database));
        }
        Ok(opened)
    }

    async fn migrate_document(
        mut self,
        document: &ConfigDocument<'_>,
        target: Option<&str>,
        mut out: impl Write,
    ) -> Result<()> {
        self.validate_inputs(&ServiceOverrides::new())?;
        self.prepare_scope_jobs(document)?;
        self.validate_database_declarations()?;
        if self.databases.is_empty() {
            return Err(Error::msg(
                "declare a primary database via .database::<PrimaryDb>(schema)",
            ));
        }
        if let Some(name) = target
            && !self.databases.iter().any(|db| db.name == name)
        {
            return Err(Error::msg(format!("undeclared database `{name}`")));
        }
        let opened = self
            .open_selected(document, None, |db| {
                target.is_none_or(|name| name == db.name)
            })
            .await?;
        for (declaration, db) in opened {
            let name = declaration.name;
            let report = db
                .migrate()
                .await
                .map_err(|error| error.context(format!("database `{name}`")))?;
            let framework = if declaration.is_primary {
                " (framework migrations up to date)"
            } else {
                ""
            };
            writeln!(
                out,
                "{name}: {} app migrations applied, {} skipped{framework}",
                report.applied(),
                report.skipped()
            )?;
        }
        Ok(())
    }
}

impl Runtime {
    async fn run_mode(&self, mode: Mode, mut out: impl Write) -> Result<()> {
        if self.supervisor_handle().is_draining()
            && matches!(
                &mode,
                Mode::Serve | Mode::ServeHttp | Mode::Worker { .. } | Mode::Cron { .. }
            )
        {
            return Err(Error::msg("application is already draining"));
        }
        match mode {
            Mode::Serve => self.serve_configured(true).await?,
            Mode::ServeHttp => self.serve_configured(false).await?,
            Mode::Worker { queues, .. } => self.run_configured_workers(&queues).await?,
            Mode::Cron { .. } => {
                self.run_cron_until_ref(shutdown_signal()).await?;
            }
            Mode::Check => {
                self.check_databases().await?;
                writeln!(out, "OK")?;
            }
            Mode::Describe { tree: true, .. } => {
                return Err(Error::msg(
                    "describe --tree requires the builder dependency graph. Run describe on App before building Runtime.",
                ));
            }
            Mode::Describe { models: true, .. } => {
                return Err(Error::msg(
                    "describe --models requires declared schemas. Run describe on App before building Runtime.",
                ));
            }
            Mode::Describe { json, .. } => self.write_description(json, out)?,
            Mode::Migrate { .. } => unreachable!("migrate is dispatched before full startup"),
        }
        Ok(())
    }

    async fn serve_configured(&self, background: bool) -> Result<()> {
        let listener = TcpListener::bind(self.bind_addr()).await?;
        if background {
            self.serve_until_ref(listener, shutdown_signal()).await?;
        } else {
            self.serve_http_until_ref(listener, shutdown_signal())
                .await?;
        }
        Ok(())
    }

    async fn run_configured_workers(&self, queues: &[String]) -> Result<()> {
        if queues.is_empty() && self.queue_names().is_empty() {
            return Err(Error::msg("no worker queues configured"));
        }
        let names: Vec<_> = queues.iter().map(String::as_str).collect();
        let filter = (!names.is_empty()).then_some(names.as_slice());
        self.run_workers_until_ref(filter, shutdown_signal())
            .await?;
        Ok(())
    }

    fn write_description(&self, json: bool, out: impl Write) -> Result<()> {
        self.describe().write_to(json, out)
    }
}

fn tokio_runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
}

#[cfg(test)]
mod tests {
    use super::{Mode, parse_mode};
    use crate::{Schema, Supervisor, advanced::UncheckedAppBuilder};

    #[tokio::test]
    async fn supervisor_modes_reject_a_draining_runtime() {
        let runtime = UncheckedAppBuilder::new()
            .database::<crate::PrimaryDb>(Schema::sqlite(toasty::ModelSet::new, Default::default()))
            .finish()
            .test()
            .open()
            .await
            .unwrap();
        let handle = runtime.supervisor_handle();
        Supervisor::background_only(handle.clone())
            .run_until(std::future::ready(()))
            .await;
        assert!(handle.is_draining());
        for command in ["serve", "serve-http", "worker", "cron"] {
            let mode = parse_mode(["app", command]).unwrap().1;
            let error = runtime.run_mode(mode, Vec::new()).await.unwrap_err();
            assert!(
                error.to_string().contains("already draining"),
                "{command}: {error}"
            );
        }
        runtime
            .run_mode(
                Mode::Describe {
                    json: false,
                    tree: false,
                    models: false,
                },
                Vec::new(),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn legacy_runtime_describe_supports_only_flat_output() -> crate::Result<()> {
        let runtime = UncheckedAppBuilder::new()
            .database::<crate::PrimaryDb>(Schema::sqlite(toasty::ModelSet::new, Default::default()))
            .finish()
            .test()
            .open()
            .await?;
        for flag in ["--tree", "--models"] {
            let mode = parse_mode(["app", "describe", flag, "--json"]).unwrap().1;
            let mut out = Vec::new();
            let error = runtime
                .run_mode(mode, &mut out)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(flag) && error.contains("App"), "{error}");
            assert!(out.is_empty());
        }
        for args in [vec!["app", "describe"], vec!["app", "describe", "--json"]] {
            let mut out = Vec::new();
            let json = args.contains(&"--json");
            runtime
                .run_mode(parse_mode(args).unwrap().1, &mut out)
                .await?;
            let mut expected = Vec::new();
            runtime.describe().write_to(json, &mut expected)?;
            assert_eq!(out, expected);
        }
        Ok(())
    }

    #[test]
    fn bare_invocation_selects_serve() {
        assert_eq!(parse_mode(["app"]).unwrap().1, Mode::Serve);
        assert_eq!(parse_mode(["app", "serve"]).unwrap().1, Mode::Serve);
    }

    #[test]
    fn parses_worker_queues_and_global_paths_after_mode() {
        let (args, mode) = parse_mode([
            "app",
            "--config",
            "config.toml",
            "worker",
            "--queues",
            "a,b",
            "--secrets",
            "secrets.toml",
        ])
        .unwrap();
        assert_eq!(args.config.unwrap().to_str(), Some("config.toml"));
        assert_eq!(args.secrets.unwrap().to_str(), Some("secrets.toml"));
        assert_eq!(
            mode,
            Mode::Worker {
                queues: vec!["a".into(), "b".into()],
                only: vec![]
            }
        );
    }
}
