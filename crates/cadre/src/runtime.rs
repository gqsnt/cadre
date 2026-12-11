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
    App, Clock, Config, ConfigDocument, Database, DatabaseConfig, DatabaseHandle, Db, Error,
    JobRegistry, PrimaryDb, Profile, Result, Runtime, Service, ServiceOverrides, SharedClock,
    SystemClock, Tx,
    jobs::shutdown_signal,
    service::{ScopedDatabases, ServiceConfig, ServiceResolver, ServiceValues},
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
    pub fn profile(&self) -> Profile {
        self.profile
    }

    pub fn clock(&self) -> &dyn Clock {
        self.clock.0.as_ref()
    }

    pub fn shared_clock(&self) -> SharedClock {
        self.clock.clone()
    }

    pub fn db<D: Database>(&self) -> Result<Db> {
        Ok(self.database::<D>()?.db())
    }

    pub fn primary_db(&self) -> Result<Db> {
        self.databases
            .handle_for::<PrimaryDb>()
            .map(|handle| handle.db())
            .ok_or_else(|| Error::msg("primary database was not requested"))
    }

    pub fn database<D: Database>(&self) -> Result<DatabaseHandle<D>> {
        self.databases
            .handle_for::<D>()
            .ok_or_else(|| Error::msg(format!("database `{}` was not requested", D::NAME)))
    }

    /// Begins a detached write transaction with the runtime clock.
    pub async fn begin_write<'a, D: Database>(&self, db: &'a mut Db) -> Result<Tx<'a, D>> {
        Ok(Tx::begin_write_detached(db, self.shared_clock()).await?)
    }

    pub fn service<S: Send + Sync + 'static>(&self) -> Result<&S> {
        self.services
            .get(&TypeId::of::<S>())
            .and_then(|value| value.downcast_ref())
            .ok_or_else(|| Error::msg(format!("service `{}` was not requested", type_name::<S>())))
    }

    pub fn jobs(&self) -> Result<&JobRegistry> {
        self.jobs
            .as_ref()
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

    pub fn service<S: Service>(mut self) -> Self {
        self.services.push((TypeId::of::<S>(), type_name::<S>()));
        self
    }

    pub fn jobs(mut self) -> Self {
        self.jobs = true;
        self
    }

    pub async fn open(self) -> Result<RuntimeScope> {
        let Self {
            blueprint,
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
            None => blueprint.load_document(config_path, secrets_path)?,
        };
        let profile = document.profile();
        let overrides = ServiceOverrides::new();
        databases.extend(
            blueprint
                .services
                .requested_databases(&services, &overrides)?,
        );
        if jobs {
            databases.insert(TypeId::of::<PrimaryDb>(), PrimaryDb::NAME);
        }
        if let Some(name) = databases.remove(&TypeId::of::<PrimaryDb>()) {
            let primary = blueprint
                .databases
                .first()
                .ok_or_else(|| Error::msg(format!("undeclared primary database `{name}`")))?;
            databases.insert(primary.marker, primary.name);
        }
        for (&marker, &name) in &databases {
            if !blueprint.databases.iter().any(|db| db.marker == marker) {
                return Err(Error::msg(format!("undeclared database `{name}`")));
            }
        }
        blueprint.validate_database_declarations()?;

        let mut opened = ScopedDatabases::default();
        for (index, declaration) in blueprint.databases.iter().enumerate() {
            if all_databases || databases.contains_key(&declaration.marker) {
                let primary = index == 0;
                let config = document.database(declaration.name)?;
                let database = declaration
                    .open(config, primary, check_schema.then_some(profile))
                    .await?;
                opened.register(declaration, database.db, primary);
            }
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
            let registry = JobRegistry::builder()
                .with_databases(databases.primary_map()?.clone())
                .with_shared_services(Arc::new(services.clone()));
            Some(blueprint.register_scope_jobs(registry).build()?)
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

/// Builds a full application with isolated SQLite databases and ephemeral keys.
#[must_use]
pub struct TestLoader<'configure> {
    blueprint: App,
    clock: SharedClock,
    profile: Profile,
    overrides: ServiceOverrides,
    configure: Vec<ConfigureTest<'configure>>,
    paths: HashMap<TypeId, (&'static str, PathBuf)>,
}

type ConfigureTest<'configure> = Box<dyn FnOnce(&mut Config) + 'configure>;

impl<'configure> TestLoader<'configure> {
    pub fn clock(mut self, clock: impl Clock) -> Self {
        self.clock = SharedClock(Arc::new(clock));
        self
    }

    pub fn profile(mut self, profile: Profile) -> Self {
        self.profile = profile;
        self
    }

    pub fn replace<S: Clone + Send + Sync + 'static>(mut self, value: S) -> Self {
        self.overrides = self.overrides.replace(value);
        self
    }

    /// Applies changes after the default database and queue settings are synthesized.
    pub fn config(mut self, configure: impl FnOnce(&mut Config) + 'configure) -> Self {
        self.configure.push(Box::new(configure));
        self
    }

    pub fn database_at<D: Database>(mut self, path: impl Into<PathBuf>) -> Self {
        self.paths.insert(TypeId::of::<D>(), (D::NAME, path.into()));
        self
    }

    pub async fn open(self) -> Result<Runtime> {
        let Self {
            blueprint,
            clock,
            profile,
            overrides,
            configure,
            mut paths,
        } = self;
        if let Some((_, path)) = paths.remove(&TypeId::of::<PrimaryDb>())
            && let Some(primary) = blueprint.databases.first()
        {
            paths.entry(primary.marker).or_insert((primary.name, path));
        }
        let mut config = Config::test();
        config.profile = profile;
        config.app.profile = Some(profile);
        config.databases.clear();
        config.jobs.queues.clear();
        blueprint.default_queue_configs(&mut config);
        for (index, declaration) in blueprint.databases.iter().enumerate() {
            let path = paths.remove(&declaration.marker).map(|(_, path)| path);
            let database = DatabaseConfig {
                memory: path.is_none(),
                path,
                auto_schema: true,
                ..DatabaseConfig::default()
            };
            if index == 0 {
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
        Ok(blueprint
            .build(
                config.clone(),
                ServiceConfig::Resolved(&config),
                overrides,
                clock.0,
                Profile::Test,
                true,
            )
            .await?)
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
    },
    /// Run the cron scheduler.
    Cron,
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
            profile: Profile::Test,
            overrides: ServiceOverrides::new(),
            configure: Vec::new(),
            paths: HashMap::new(),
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
        let document = self.load_document(args.config, args.secrets)?;
        if let Mode::Migrate { database } = mode {
            return self
                .migrate_document(&document, database.as_deref(), out)
                .await;
        }
        let runtime = self
            .build_document(
                &document,
                ServiceOverrides::new(),
                Arc::new(SystemClock),
                true,
            )
            .await?;
        drop(document);
        runtime.run_mode(mode, out).await
    }

    fn load_document(
        &self,
        config_path: Option<PathBuf>,
        secrets_path: Option<PathBuf>,
    ) -> Result<ConfigDocument<'static>> {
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
        Ok(ConfigDocument::load_files(
            config_path,
            secrets_path.as_deref(),
        )?)
    }

    fn validate_database_declarations(&self) -> Result<()> {
        let mut names = HashSet::new();
        for (index, declaration) in self.databases.iter().enumerate() {
            if !names.insert(declaration.name) {
                return Err(Error::msg(format!(
                    "duplicate database declaration for `{}`",
                    declaration.name
                )));
            }
            if index != 0 && declaration.marker == TypeId::of::<PrimaryDb>() {
                return Err(Error::msg(
                    "PrimaryDb is reserved for the first database declaration",
                ));
            }
        }
        Ok(())
    }

    async fn migrate_document(
        self,
        document: &ConfigDocument<'_>,
        target: Option<&str>,
        mut out: impl Write,
    ) -> Result<()> {
        self.validate_database_declarations()?;
        if let Some(name) = target
            && !self.databases.iter().any(|db| db.name == name)
        {
            return Err(Error::msg(format!("undeclared database `{name}`")));
        }
        if self.databases.is_empty() {
            return Err(Error::msg(
                "declare a primary database via .database::<D>()",
            ));
        }
        let mut opened = Vec::new();
        for (index, declaration) in self.databases.iter().enumerate() {
            if target.is_none_or(|name| name == declaration.name) {
                let config = document.database(declaration.name)?;
                let db = declaration.open(config, index == 0, None).await?;
                opened.push((declaration.name, index == 0, db));
            }
        }
        for (name, primary, db) in opened {
            let report = db
                .migrate()
                .await
                .map_err(|error| error.context(format!("database `{name}`")))?;
            let framework = if primary {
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
                Mode::Serve | Mode::ServeHttp | Mode::Worker { .. } | Mode::Cron
            )
        {
            return Err(Error::msg("application is already draining"));
        }
        match mode {
            Mode::Serve => self.serve_configured(true).await?,
            Mode::ServeHttp => self.serve_configured(false).await?,
            Mode::Worker { queues } => self.run_configured_workers(&queues).await?,
            Mode::Cron => {
                self.run_cron_until_ref(shutdown_signal()).await?;
            }
            Mode::Check => {
                self.check_databases().await?;
                writeln!(out, "OK")?;
            }
            Mode::Describe { json } => self.write_description(json, out)?,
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

    fn write_description(&self, json: bool, mut out: impl Write) -> Result<()> {
        let description = self.describe();
        if json {
            serde_json::to_writer_pretty(&mut out, &description)?;
            writeln!(out)?;
        } else {
            write!(out, "{description}")?;
        }
        Ok(())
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
    use crate::{App, PrimaryDb, Supervisor};

    #[tokio::test]
    async fn supervisor_modes_reject_a_draining_runtime() {
        let runtime = App::new()
            .database::<PrimaryDb>()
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
            .run_mode(Mode::Describe { json: false }, Vec::new())
            .await
            .unwrap();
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
                queues: vec!["a".into(), "b".into()]
            }
        );
    }
}
