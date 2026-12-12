//! Typed configuration, layered TOML loading, and application key derivation.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    fmt, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use cadre_auth::SignedUrlKeyRing;
use cadre_core::{Profile, SECRET_SERDE_NEWTYPE, Secret, with_secret_serde_check};
use cadre_http::HstsPolicy;
use cadre_jobs::WorkerConfig;
use hkdf::Hkdf;
use jiff::SignedDuration;
use serde::{
    Deserialize, Deserializer,
    de::{self, DeserializeOwned, IntoDeserializer, Visitor, value},
};
use sha2::{Digest, Sha256};
use toml::{Table, Value};

pub(crate) const DEFAULT_BIND_ADDR: &str = "127.0.0.1:3000";

/// Category of configuration failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigErrorKind {
    InvalidValue,
    InvalidProfile,
    InvalidToml,
    Io,
}

/// Origin of a configuration diagnostic. Line and column are one-based.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigLocation {
    pub origin: String,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

/// A configuration error with diagnostics that omit input values.
#[derive(Debug, Clone)]
pub struct ConfigError {
    path: String,
    problem: &'static str,
    kind: ConfigErrorKind,
    location: Option<Box<ConfigLocation>>,
    field: Option<String>,
}

impl ConfigError {
    fn new(path: impl Into<String>, problem: &'static str) -> Self {
        Self {
            path: path.into(),
            problem,
            kind: ConfigErrorKind::InvalidValue,
            location: None,
            field: None,
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }
    pub fn kind(&self) -> ConfigErrorKind {
        self.kind
    }
    pub fn source_location(&self) -> Option<&ConfigLocation> {
        self.location.as_deref()
    }

    fn invalid_profile(path: &str, origin: &str) -> Self {
        let mut error = Self::new(path, "must be production, development, or test");
        error.kind = ConfigErrorKind::InvalidProfile;
        error.location = Some(Box::new(ConfigLocation {
            origin: origin.to_owned(),
            line: None,
            column: None,
        }));
        error
    }

    fn file_error(label: &str, path: &Path, problem: &'static str) -> Self {
        let mut error = Self::new(label, problem);
        error.kind = ConfigErrorKind::Io;
        error.location = Some(Box::new(ConfigLocation {
            origin: path.display().to_string(),
            line: None,
            column: None,
        }));
        error
    }

    fn at(mut self, path: &str) -> Self {
        if let Some(field) = self.field.take() {
            self.path = child_path(path, &field);
        } else if self.path.is_empty() {
            self.path = path.to_owned();
        }
        self
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.path.is_empty() {
            write!(f, "`{}` ", self.path)?;
        }
        f.write_str(self.problem)
    }
}

impl std::error::Error for ConfigError {}

impl de::Error for ConfigError {
    fn custom<T: fmt::Display>(_: T) -> Self {
        Self::new("", "has an invalid value or type")
    }

    fn unknown_field(field: &str, _: &'static [&'static str]) -> Self {
        let mut error = Self::new("", "is an unknown field");
        error.field = Some(field.to_owned());
        error
    }

    fn missing_field(field: &'static str) -> Self {
        let mut error = Self::new("", "is missing a required field");
        error.field = Some(field.into());
        error
    }
}

/// A typed application configuration section, addressed by a dotted TOML path.
///
/// Deserialize secret references directly into `Secret<T>` fields. Serde representations that buffer
/// and replay secret fields (such as untagged enums) cannot prove their provenance.
pub trait ConfigSection: DeserializeOwned + Send + Sync + 'static {
    const PATH: &'static str;
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DatabaseConfig {
    pub url: Option<Secret<String>>,
    /// SQLite filename as supplied by the configuration.
    pub path: Option<PathBuf>,
    /// Absolute base for relative filenames, captured when loading a configuration file.
    #[serde(skip)]
    pub config_dir: Option<PathBuf>,
    pub memory: bool,
    pub max_pool_size: Option<usize>,
    pub table_name_prefix: Option<String>,
    pub auto_schema: bool,
}

impl DatabaseConfig {
    /// Returns the SQLite filename anchored to the loaded configuration file.
    pub fn sqlite_path(&self) -> Option<Cow<'_, Path>> {
        let path = self.path.as_deref()?;
        if path.is_relative()
            && path != Path::new(":memory:")
            && let Some(base) = &self.config_dir
        {
            Some(Cow::Owned(base.join(path)))
        } else {
            Some(Cow::Borrowed(path))
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QueueConfig {
    pub concurrency: usize,
    pub lease_duration_secs: u64,
    pub renew_interval_secs: u64,
    #[serde(deserialize_with = "positive_poll_interval")]
    pub poll_interval_ms: u64,
    pub backoff_base_secs: Option<u64>,
    pub backoff_max_secs: Option<u64>,
}

fn positive_poll_interval<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    std::num::NonZeroU64::deserialize(deserializer).map(std::num::NonZeroU64::get)
}

impl Default for QueueConfig {
    fn default() -> Self {
        Self {
            concurrency: 4,
            lease_duration_secs: 30,
            renew_interval_secs: 10,
            poll_interval_ms: 50,
            backoff_base_secs: None,
            backoff_max_secs: None,
        }
    }
}

impl QueueConfig {
    /// Converts the settings for a named queue to runtime worker settings.
    pub fn to_worker_config(&self, name: impl Into<String>) -> Result<WorkerConfig, ConfigError> {
        let queue = name.into();
        let lease_duration = SignedDuration::try_from(Duration::from_secs(
            self.lease_duration_secs,
        ))
        .map_err(|_| {
            ConfigError::new(
                child_path(&child_path("jobs.queues", &queue), "lease_duration_secs"),
                "is out of range",
            )
        })?;
        let mut backoff = cadre_jobs::BackoffPolicy::default();
        for (field, seconds, duration) in [
            (
                "backoff_base_secs",
                self.backoff_base_secs,
                &mut backoff.base,
            ),
            ("backoff_max_secs", self.backoff_max_secs, &mut backoff.max),
        ] {
            if let Some(seconds) = seconds {
                *duration = i64::try_from(seconds)
                    .ok()
                    .filter(|&seconds| seconds > 0)
                    .map(SignedDuration::from_secs)
                    .ok_or_else(|| {
                        ConfigError::new(
                            child_path(&child_path("jobs.queues", &queue), field),
                            "must be a positive signed duration in seconds",
                        )
                    })?;
            }
        }
        if backoff.base > backoff.max {
            return Err(ConfigError::new(
                child_path(&child_path("jobs.queues", &queue), "backoff_base_secs"),
                "must be less than or equal to backoff_max_secs",
            ));
        }
        Ok(WorkerConfig {
            queue,
            concurrency: self.concurrency,
            lease_duration,
            renew_interval: Duration::from_secs(self.renew_interval_secs),
            poll_interval: Duration::from_millis(self.poll_interval_ms),
            backoff,
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JobsConfig {
    pub lease_duration_secs: Option<u64>,
    pub policy: BTreeMap<String, JobPolicyConfig>,
    pub queues: BTreeMap<String, QueueConfig>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JobPolicyConfig {
    pub lease_duration_secs: Option<u64>,
    pub backoff_base_secs: Option<u64>,
    pub backoff_max_secs: Option<u64>,
    pub concurrency: Option<usize>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitConfig {
    pub max: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoutineConfig {
    pub enabled: Option<bool>,
    pub lease_duration_secs: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct RoutinesConfig {
    pub lease_duration_secs: Option<u64>,
    #[serde(flatten)]
    pub entries: BTreeMap<String, RoutineConfig>,
}

impl JobsConfig {
    pub(crate) fn validate_work(
        &self,
        limits: &BTreeMap<String, LimitConfig>,
        routines: &RoutinesConfig,
    ) -> Result<(), ConfigError> {
        fn lease(path: &str, seconds: Option<u64>) -> Result<(), ConfigError> {
            if seconds.is_some_and(|s| s == 0 || s > i64::MAX as u64) {
                return Err(ConfigError::new(
                    format!("{path}.lease_duration_secs"),
                    "must be a positive signed duration",
                ));
            }
            Ok(())
        }
        lease("jobs", self.lease_duration_secs)?;
        lease("routines", routines.lease_duration_secs)?;
        for (name, r) in &routines.entries {
            lease(&child_path("routines", name), r.lease_duration_secs)?;
        }
        for (name, l) in limits {
            if l.max > tokio::sync::Semaphore::MAX_PERMITS {
                return Err(ConfigError::new(
                    format!("limits.{name}.max"),
                    "capacity out of range",
                ));
            }
        }
        for (name, p) in &self.policy {
            let path = child_path("jobs.policy", name);
            lease(&path, p.lease_duration_secs)?;
            if p.concurrency
                .is_some_and(|n| n > tokio::sync::Semaphore::MAX_PERMITS)
            {
                return Err(ConfigError::new(
                    format!("{path}.concurrency"),
                    "capacity out of range",
                ));
            }
            let base = p.backoff_base_secs.unwrap_or(1);
            let max = p.backoff_max_secs.unwrap_or(300);
            if base == 0 || base > max || max > i64::MAX as u64 {
                return Err(ConfigError::new(
                    format!("{path}.backoff_base_secs"),
                    "backoff must be positive and no greater than backoff_max_secs",
                ));
            }
        }
        Ok(())
    }
}

/// Built-in application settings. Other fields under `app` remain available to typed sections.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub name: String,
    #[serde(deserialize_with = "deserialize_app_profile")]
    pub profile: Option<Profile>,
    pub public_origin: Option<String>,
}

fn deserialize_app_profile<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Profile>, D::Error> {
    let name = String::deserialize(deserializer)?;
    parse_profile(&name)
        .map(Some)
        .ok_or_else(|| de::Error::custom("must be production, development, or test"))
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            name: "app".to_owned(),
            profile: None,
            public_origin: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub bind: String,
    pub public_origin: Option<String>,
    pub drain_timeout_secs: u64,
    pub readiness_grace_secs: u64,
    pub hsts_max_age_secs: Option<u64>,
    pub hsts_include_subdomains: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND_ADDR.to_owned(),
            public_origin: None,
            drain_timeout_secs: 25,
            readiness_grace_secs: 0,
            hsts_max_age_secs: None,
            hsts_include_subdomains: false,
        }
    }
}

impl ServerConfig {
    pub fn hsts_policy(&self) -> HstsPolicy {
        match self.hsts_max_age_secs {
            Some(max_age_secs) => HstsPolicy::Enabled {
                max_age_secs,
                include_subdomains: self.hsts_include_subdomains,
            },
            None => HstsPolicy::Disabled,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthConfig {
    pub cookie_base: Option<String>,
    pub session_ttl_secs: Option<u64>,
    pub signed_url_audience: Option<String>,
    pub signed_url_max_ttl_secs: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FlashConfig {
    pub enabled: bool,
    pub ttl_secs: u64,
    pub max_payload_bytes: Option<usize>,
}

impl Default for FlashConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            ttl_secs: 300,
            max_payload_bytes: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CronSectionConfig {
    pub enabled: bool,
    pub lease_duration_secs: u64,
    #[serde(deserialize_with = "positive_poll_interval")]
    pub poll_interval_ms: u64,
}

impl Default for CronSectionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            lease_duration_secs: 15,
            poll_interval_ms: 250,
        }
    }
}

/// Master key and optional subsystem overrides. Previous masters are keyed by signing key ID.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecretsConfig {
    pub master_key: Option<Secret<String>>,
    pub key_id: Option<String>,
    pub previous_keys: BTreeMap<String, Secret<String>>,
    pub cursor_key: Option<Secret<String>>,
    pub flash_key: Option<Secret<String>>,
    pub signed_url_key: Option<Secret<String>>,
}

/// Keys for the configured subsystems, separated by HKDF context.
#[derive(Clone, Debug)]
pub struct DerivedKeys {
    pub cursor_key: Secret<[u8; 32]>,
    pub flash_key: Secret<[u8; 32]>,
    pub signed_url_keys: SignedUrlKeyRing,
}

const CURSOR: &[u8] = b"cadre/v1/cursor";
const FLASH: &[u8] = b"cadre/v1/flash";
const SIGNED_URL: &[u8] = b"cadre/v1/signed-url";

impl SecretsConfig {
    fn derive(&self, profile: Profile) -> Result<DerivedKeys, ConfigError> {
        let mut ephemeral = [0; 32];
        let master = match &self.master_key {
            Some(key) => key_material(key, "secrets.master_key")?,
            None if profile == Profile::Production => {
                return Err(ConfigError::new(
                    "secrets.master_key",
                    "is required in Production",
                ));
            }
            None => {
                getrandom::fill(&mut ephemeral).map_err(|_| {
                    ConfigError::new("secrets.master_key", "could not generate an ephemeral key")
                })?;
                Cow::Borrowed(ephemeral.as_slice())
            }
        };
        let hkdf = Hkdf::<Sha256>::new(None, &master);
        let cursor_key = subsystem_key(&hkdf, CURSOR, &self.cursor_key, "secrets.cursor_key")?;
        let flash_key = subsystem_key(&hkdf, FLASH, &self.flash_key, "secrets.flash_key")?;
        let signed_url_key = subsystem_key(
            &hkdf,
            SIGNED_URL,
            &self.signed_url_key,
            "secrets.signed_url_key",
        )?;
        let kid = self
            .key_id
            .clone()
            .unwrap_or_else(|| hex::encode(&Sha256::digest(signed_url_key.expose())[..16]));
        let mut signed_url_keys = SignedUrlKeyRing::new(kid, signed_url_key)
            .map_err(|_| ConfigError::new("secrets.key_id", "is an invalid signing key ID"))?;
        for (kid, key) in &self.previous_keys {
            let path = child_path("secrets.previous_keys", kid);
            let former = Hkdf::<Sha256>::new(None, &key_material(key, &path)?);
            signed_url_keys = signed_url_keys
                .with_key(kid, expand(&former, SIGNED_URL))
                .map_err(|_| ConfigError::new(path, "is an invalid or duplicate signing key ID"))?;
        }
        Ok(DerivedKeys {
            cursor_key,
            flash_key,
            signed_url_keys,
        })
    }
}

fn key_material<'a>(key: &'a Secret<String>, path: &str) -> Result<Cow<'a, [u8]>, ConfigError> {
    let bytes = key.expose().as_bytes();
    if bytes.len() == 64
        && let Ok(decoded) = hex::decode(bytes)
    {
        return Ok(Cow::Owned(decoded));
    }
    if bytes.len() >= 32 {
        return Ok(Cow::Borrowed(bytes));
    }
    Err(ConfigError::new(
        path,
        "must contain at least 32 bytes or 64 hex digits",
    ))
}

fn expand(hkdf: &Hkdf<Sha256>, info: &[u8]) -> Secret<[u8; 32]> {
    let mut output = [0; 32];
    hkdf.expand(info, &mut output)
        .expect("32 bytes is within the HKDF-SHA256 output limit");
    Secret::new(output)
}

fn subsystem_key(
    hkdf: &Hkdf<Sha256>,
    info: &[u8],
    key: &Option<Secret<String>>,
    path: &str,
) -> Result<Secret<[u8; 32]>, ConfigError> {
    match key {
        Some(key) => <[u8; 32]>::try_from(key_material(key, path)?.as_ref())
            .map(Secret::new)
            .map_err(|_| ConfigError::new(path, "must contain 32 bytes or 64 hex digits")),
        None => Ok(expand(hkdf, info)),
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FileConfig {
    app: AppConfig,
    database: Option<DatabaseConfig>,
    databases: BTreeMap<String, DatabaseConfig>,
    queue: Option<QueueConfig>,
    jobs: JobsConfig,
    limits: BTreeMap<String, LimitConfig>,
    routines: RoutinesConfig,
    server: ServerConfig,
    auth: AuthConfig,
    flash: FlashConfig,
    cron: CronSectionConfig,
    secrets: SecretsConfig,
    // Application-defined sections are deserialized on demand from the original tree.
    #[serde(rename = "services")]
    _services: BTreeMap<String, de::IgnoredAny>,
}

/// Loaded configuration and its derived keys.
///
/// ```compile_fail
/// let mut config = cadre::ResolvedConfig::test();
/// config.profile = cadre::Profile::Production;
/// ```
///
/// ```compile_fail
/// let mut config = cadre::ResolvedConfig::test();
/// config.derived_keys = cadre::ResolvedConfig::test().derived_keys().clone();
/// ```
#[derive(Clone)]
pub struct ResolvedConfig {
    profile: Profile,
    app: AppConfig,
    pub(crate) database: DatabaseConfig,
    pub(crate) databases: BTreeMap<String, DatabaseConfig>,
    pub(crate) queue: QueueConfig,
    pub(crate) jobs: JobsConfig,
    pub(crate) limits: BTreeMap<String, LimitConfig>,
    pub(crate) routines: RoutinesConfig,
    pub(crate) server: ServerConfig,
    pub(crate) auth: AuthConfig,
    pub(crate) flash: FlashConfig,
    pub(crate) cron: CronSectionConfig,
    secrets: SecretsConfig,
    derived_keys: DerivedKeys,
    values: Value,
    secret_paths: HashSet<String>,
}

impl fmt::Debug for ResolvedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedConfig")
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

impl ResolvedConfig {
    pub fn profile(&self) -> Profile {
        self.profile
    }
    pub fn app(&self) -> &AppConfig {
        &self.app
    }
    pub fn database(&self) -> &DatabaseConfig {
        &self.database
    }
    pub fn databases(&self) -> &BTreeMap<String, DatabaseConfig> {
        &self.databases
    }
    pub fn databases_mut(&mut self) -> &mut BTreeMap<String, DatabaseConfig> {
        &mut self.databases
    }
    pub fn queue(&self) -> &QueueConfig {
        &self.queue
    }
    pub fn limits(&self) -> &BTreeMap<String, LimitConfig> {
        &self.limits
    }
    pub fn routines(&self) -> &RoutinesConfig {
        &self.routines
    }
    pub fn jobs(&self) -> &JobsConfig {
        &self.jobs
    }
    pub fn jobs_mut(&mut self) -> &mut JobsConfig {
        &mut self.jobs
    }
    pub fn server(&self) -> &ServerConfig {
        &self.server
    }
    pub fn server_mut(&mut self) -> &mut ServerConfig {
        &mut self.server
    }
    pub fn auth(&self) -> &AuthConfig {
        &self.auth
    }
    pub fn auth_mut(&mut self) -> &mut AuthConfig {
        &mut self.auth
    }
    pub fn flash(&self) -> &FlashConfig {
        &self.flash
    }
    pub fn flash_mut(&mut self) -> &mut FlashConfig {
        &mut self.flash
    }
    pub fn cron(&self) -> &CronSectionConfig {
        &self.cron
    }
    pub fn cron_mut(&mut self) -> &mut CronSectionConfig {
        &mut self.cron
    }
    pub fn secrets(&self) -> &SecretsConfig {
        &self.secrets
    }
    pub fn derived_keys(&self) -> &DerivedKeys {
        &self.derived_keys
    }

    pub fn set_app_name(&mut self, name: String) {
        self.app.name = name;
    }
    pub fn set_public_origin(&mut self, origin: Option<String>) {
        self.app.public_origin = origin;
    }

    /// Loads `cadre.toml`, an optional profile overlay, and an optional secrets file.
    pub fn load_from_dir(dir: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::load_files(dir.as_ref().join("cadre.toml"), None)
    }

    /// The explicit secrets path takes precedence over `CADRE_SECRETS_FILE` and the sibling
    /// `cadre.secrets.toml`. An explicit or environment-selected file must exist.
    pub fn load_files(
        config_path: impl AsRef<Path>,
        secrets_path_override: Option<&Path>,
    ) -> Result<Self, ConfigError> {
        ConfigDocument::load_files(config_path, secrets_path_override)?.into_config()
    }

    /// Loads TOML strings with the process environment as the secret fallback.
    pub fn from_toml_str<'a>(
        base: &str,
        secrets: impl Into<Option<&'a str>>,
    ) -> Result<Self, ConfigError> {
        Self::from_toml_str_with_env(base, secrets, process_env)
    }

    /// Loads TOML strings with an injected environment lookup.
    pub fn from_toml_str_with_env<'a>(
        base: &str,
        secrets: impl Into<Option<&'a str>>,
        env_lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        ConfigDocument::from_toml_str_with_env(base, secrets, env_lookup)?.into_config()
    }

    /// Builds default configuration with a fresh ephemeral master key for tests.
    pub fn test() -> Self {
        Self::from_toml_str_with_env(
            r#"
[app]
name = "test"
profile = "test"
public_origin = "https://app.test"
[databases.main]
memory = true
[jobs.queues.default]
"#,
            None,
            |_| None,
        )
        .expect("test configuration requires system randomness")
    }

    /// Adds or replaces a named queue in the typed settings.
    pub fn with_queue(mut self, name: impl Into<String>, config: QueueConfig) -> Self {
        self.jobs.queues.insert(name.into(), config);
        self
    }

    /// Adds or replaces a named database in the typed settings.
    pub fn with_database(mut self, name: impl Into<String>, config: DatabaseConfig) -> Self {
        self.databases.insert(name.into(), config);
        self
    }

    /// Returns the configured public origin, preferring the application setting.
    pub fn public_origin(&self) -> Option<&str> {
        self.app
            .public_origin
            .as_deref()
            .or(self.server.public_origin.as_deref())
    }

    /// Loads a required typed section.
    pub fn require<S: ConfigSection>(&self) -> Result<S, ConfigError> {
        self.optional()?
            .ok_or_else(|| ConfigError::new(S::PATH, "is a required configuration section"))
    }

    /// Loads a typed section when present, with the same secret policy as the built-in sections.
    pub fn optional<S: ConfigSection>(&self) -> Result<Option<S>, ConfigError> {
        find_section(
            self.values
                .as_table()
                .expect("configuration root is a table"),
            S::PATH,
        )?
        .map(|value| {
            CheckedValueDeserializer {
                value,
                path: section_path(S::PATH),
                profile: self.profile,
                secret_paths: &self.secret_paths,
            }
            .decode()
        })
        .transpose()
    }

    fn from_resolved(
        values: Value,
        profile: Profile,
        secret_paths: HashSet<String>,
        config_dir: Option<&Path>,
    ) -> Result<Self, ConfigError> {
        let mut config: FileConfig = CheckedValueDeserializer {
            value: &values,
            path: String::new(),
            profile,
            secret_paths: &secret_paths,
        }
        .decode()?;
        config
            .jobs
            .validate_work(&config.limits, &config.routines)?;
        if config.database.is_some() && !config.databases.is_empty() {
            return Err(ConfigError::new(
                "database",
                "cannot be combined with [databases.*]",
            ));
        }
        if config.queue.is_some() && !config.jobs.queues.is_empty() {
            return Err(ConfigError::new(
                "queue",
                "cannot be combined with [jobs.queues.*]",
            ));
        }
        if let Some(database) = &mut config.database {
            prepare_database_config("main", "database", database, config_dir)?;
            validate_auto_schema(profile, "database", database.auto_schema)?;
        }
        for (name, database) in &mut config.databases {
            prepare_database_config(name, &child_path("databases", name), database, config_dir)?;
            validate_auto_schema(
                profile,
                &child_path("databases", name),
                database.auto_schema,
            )?;
        }
        if let Some(database) = &config.database {
            config
                .databases
                .entry("main".to_owned())
                .or_insert_with(|| database.clone());
        }
        if let Some(queue) = &config.queue {
            config
                .jobs
                .queues
                .entry("default".to_owned())
                .or_insert_with(|| queue.clone());
        }
        config.app.profile = Some(profile);
        let derived_keys = config.secrets.derive(profile)?;
        Ok(Self {
            profile,
            app: config.app,
            database: config.database.unwrap_or_default(),
            databases: config.databases,
            queue: config.queue.unwrap_or_default(),
            jobs: config.jobs,
            limits: config.limits,
            routines: config.routines,
            server: config.server,
            auth: config.auth,
            flash: config.flash,
            cron: config.cron,
            secrets: config.secrets,
            derived_keys,
            values,
            secret_paths,
        })
    }
}

/// Parsed configuration with its profile overlay applied and secret references unresolved.
pub struct ConfigDocument<'env> {
    config_dir: Option<PathBuf>,
    profile: Profile,
    values: Table,
    secrets: SecretSource,
    env_lookup: Box<EnvLookup<'env>>,
}

enum SecretSource {
    Loaded(Table),
    File {
        path: PathBuf,
        optional: bool,
        cache: std::cell::OnceCell<Result<Table, ConfigError>>,
    },
}

impl SecretSource {
    fn table(&self) -> Result<&Table, ConfigError> {
        match self {
            Self::Loaded(table) => Ok(table),
            Self::File {
                path,
                optional,
                cache,
            } => cache
                .get_or_init(|| read_table(path, "secrets file", *optional))
                .as_ref()
                .map_err(Clone::clone),
        }
    }
}

type EnvLookup<'env> = dyn Fn(&str) -> Option<String> + 'env;

impl fmt::Debug for ConfigDocument<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigDocument")
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

impl ConfigDocument<'static> {
    /// Loads the base file, the selected profile overlay, and the secrets file.
    ///
    /// The explicit secrets path takes precedence over `CADRE_SECRETS_FILE` and the sibling
    /// `cadre.secrets.toml`. An explicit or environment-selected file must exist.
    pub fn load_files(
        config_path: impl AsRef<Path>,
        secrets_path_override: Option<&Path>,
    ) -> Result<Self, ConfigError> {
        let document = Self::load_scoped(config_path.as_ref(), secrets_path_override)?;
        document.secrets.table()?;
        Ok(document)
    }

    pub(crate) fn load_scoped(
        config_path: &Path,
        secrets_path_override: Option<&Path>,
    ) -> Result<Self, ConfigError> {
        let (values, profile) = Self::base_and_overlay(config_path, &process_env)?;
        let env_path = process_env("CADRE_SECRETS_FILE");
        let explicit = secrets_path_override.or_else(|| env_path.as_deref().map(Path::new));
        let path = explicit.map_or_else(
            || config_path.with_file_name("cadre.secrets.toml"),
            Path::to_owned,
        );
        let mut document = Self::new(
            values,
            SecretSource::File {
                path,
                optional: explicit.is_none(),
                cache: Default::default(),
            },
            profile,
            process_env,
        );
        let absolute = std::path::absolute(config_path).map_err(|_| {
            ConfigError::file_error(
                "base configuration file",
                config_path,
                "cannot resolve file path",
            )
        })?;
        document.config_dir = absolute.parent().map(Path::to_owned);
        Ok(document)
    }
}

impl<'env> ConfigDocument<'env> {
    pub(crate) fn load_plan(path: &Path) -> Result<Self, ConfigError> {
        let (values, profile) = Self::base_and_overlay(path, &process_env)?;
        Ok(Self::new(
            values,
            SecretSource::Loaded(Table::new()),
            profile,
            |_| None,
        ))
    }

    fn base_and_overlay(
        config_path: &Path,
        env_lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<(Table, Profile), ConfigError> {
        let mut values = read_table(config_path, "base configuration file", false)?;
        let (profile, suffixes) =
            select_profile(&values, &config_path.display().to_string(), env_lookup)?;
        for suffix in suffixes {
            let overlay_path = config_path.with_extension(format!("{suffix}.toml"));
            if let Some(overlay) = read_optional_table(&overlay_path, "profile overlay file")? {
                for path in ["profile", "app.profile"] {
                    if let Some(value) = find_value(&overlay, path)
                        && value.as_str().and_then(parse_profile) != Some(profile)
                    {
                        return Err(ConfigError::new(path, "must match the selected overlay"));
                    }
                }
                merge(&mut values, overlay);
                break;
            }
        }
        reject_database_drivers(&values)?;
        Ok((values, profile))
    }

    /// Parses TOML strings with an injected environment lookup for profile and secrets.
    pub fn from_toml_str_with_env<'a>(
        base: &str,
        secrets: impl Into<Option<&'a str>>,
        env_lookup: impl Fn(&str) -> Option<String> + 'env,
    ) -> Result<Self, ConfigError> {
        let values = parse_table(base, "base configuration")?;
        reject_database_drivers(&values)?;
        let (profile, _) = select_profile(&values, "base configuration", &env_lookup)?;
        let secrets = parse_table(secrets.into().unwrap_or_default(), "secrets")?;
        Ok(Self::new(
            values,
            SecretSource::Loaded(secrets),
            profile,
            env_lookup,
        ))
    }

    fn new(
        mut values: Table,
        secrets: SecretSource,
        profile: Profile,
        env_lookup: impl Fn(&str) -> Option<String> + 'env,
    ) -> Self {
        values.remove("profile");
        Self {
            profile,
            values,
            secrets,
            config_dir: None,
            env_lookup: Box::new(env_lookup),
        }
    }

    /// Returns the selected deployment profile.
    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// Lists configured database names without resolving secrets.
    pub fn database_names(&self) -> Result<Vec<String>, ConfigError> {
        let databases = self.named_databases()?;
        if self.values.contains_key("database") {
            return Ok(vec!["main".to_owned()]);
        }
        let mut names: Vec<_> = databases
            .into_iter()
            .flat_map(Table::keys)
            .cloned()
            .collect();
        names.sort_unstable();
        Ok(names)
    }

    /// Resolves and validates the settings for one database.
    pub fn database(&self, name: &str) -> Result<DatabaseConfig, ConfigError> {
        let databases = self.named_databases()?;
        let (value, path) = match (name, self.values.get("database")) {
            ("main", Some(value)) => (Some(value), "database".to_owned()),
            _ => (
                databases.and_then(|table| table.get(name)),
                child_path("databases", name),
            ),
        };
        let value =
            value.ok_or_else(|| ConfigError::new(&path, "is a required configuration section"))?;
        let mut database: DatabaseConfig = self.decode(value, &path)?;
        prepare_database_config(name, &path, &mut database, self.config_dir.as_deref())?;
        validate_auto_schema(self.profile, &path, database.auto_schema)?;
        Ok(database)
    }

    /// Resolves a required typed section.
    pub fn require<S: ConfigSection>(&self) -> Result<S, ConfigError> {
        self.optional()?
            .ok_or_else(|| ConfigError::new(S::PATH, "is a required configuration section"))
    }

    /// Resolves a typed section when present.
    pub fn optional<S: ConfigSection>(&self) -> Result<Option<S>, ConfigError> {
        find_section(&self.values, S::PATH)?
            .map(|value| {
                let segments: Vec<_> = S::PATH.split('.').collect();
                let path = section_path(S::PATH);
                let (value, secret_paths) = self.resolve(value.clone(), &path)?;
                self.validate_section_auto_schema(&value, &path, &segments)?;
                self.deserialize(&value, &path, &secret_paths)
            })
            .transpose()
    }

    pub(crate) fn jobs_config(
        &self,
        selected: impl Fn(&str) -> bool,
    ) -> Result<JobsConfig, ConfigError> {
        let mut jobs = self
            .values
            .get("jobs")
            .map(|value| {
                let mut value = value.clone();
                if let Some(queues) = value.get_mut("queues").and_then(Value::as_table_mut) {
                    queues.retain(|name, _| selected(name));
                }
                self.decode::<JobsConfig>(&value, "jobs")
            })
            .transpose()?
            .unwrap_or_default();
        if let Some(value) = self.values.get("queue") {
            if !jobs.queues.is_empty() {
                return Err(ConfigError::new(
                    "queue",
                    "cannot be combined with [jobs.queues.*]",
                ));
            }
            if selected("default") {
                jobs.queues
                    .insert("default".into(), self.decode(value, "queue")?);
            }
        }
        Ok(jobs)
    }

    pub(crate) fn flash_enabled(&self) -> Result<bool, ConfigError> {
        self.setting("flash.enabled", FlashConfig::default().enabled)
    }

    pub(crate) fn setting<T: DeserializeOwned>(
        &self,
        path: &str,
        default: T,
    ) -> Result<T, ConfigError> {
        find_value(&self.values, path)
            .map(|value| self.decode(value, path))
            .transpose()
            .map(|value| value.unwrap_or(default))
    }

    /// Resolves the secrets section and derives the application keys.
    pub fn derived_keys(&self) -> Result<DerivedKeys, ConfigError> {
        let secrets: SecretsConfig = self
            .values
            .get("secrets")
            .map(|value| self.decode(value, "secrets"))
            .transpose()?
            .unwrap_or_default();
        secrets.derive(self.profile)
    }

    /// Resolves the full document and validates all built-in configuration.
    pub fn into_config(mut self) -> Result<ResolvedConfig, ConfigError> {
        let values = Value::Table(std::mem::take(&mut self.values));
        let (values, secret_paths) = self.resolve(values, "")?;
        ResolvedConfig::from_resolved(
            values,
            self.profile,
            secret_paths,
            self.config_dir.as_deref(),
        )
    }

    pub(crate) fn framework_config(
        &self,
        active: &[&str],
        skipped: &[&str],
    ) -> Result<ResolvedConfig, ConfigError> {
        let mut values = self.values.clone();
        let mut secret_paths = HashSet::new();
        let active: Vec<_> = active.iter().map(|path| section_path(path)).collect();
        let skipped: Vec<_> = skipped.iter().map(|path| section_path(path)).collect();
        let skip = |path: &str| {
            let within = |section: &String| {
                path.strip_prefix(section)
                    .is_some_and(|tail| tail.is_empty() || tail.starts_with(['.', '[']))
            };
            skipped.iter().any(within) && !active.iter().any(within)
        };
        // Framework settings and keys must validate before service configuration.
        for (key, value) in &mut values {
            if key != "services" {
                let skip_application_slot = |path: &str| {
                    key == "app"
                        && !matches!(path, "app.name" | "app.profile" | "app.public_origin")
                        && skip(path)
                };
                resolve(
                    value,
                    &child_path("", key),
                    &self.secrets,
                    &*self.env_lookup,
                    &mut secret_paths,
                    &skip_application_slot,
                )?;
            }
        }
        let mut config = ResolvedConfig::from_resolved(
            Value::Table(values),
            self.profile,
            secret_paths,
            self.config_dir.as_deref(),
        )?;
        if let Some(services) = config.values.get_mut("services") {
            resolve(
                services,
                "services",
                &self.secrets,
                &*self.env_lookup,
                &mut config.secret_paths,
                &skip,
            )?;
        }
        Ok(config)
    }

    pub(crate) fn set_profile(&mut self, profile: Profile) {
        self.profile = profile;
    }

    pub(crate) fn insert_section(&mut self, path: &str, body: Table) -> Result<(), ConfigError> {
        let mut table = &mut self.values;
        let mut segments = path.split('.').peekable();
        while let Some(segment) = segments.next() {
            if segments.peek().is_none() {
                table.insert(segment.to_owned(), Value::Table(body));
                return Ok(());
            }
            table = table
                .entry(segment)
                .or_insert_with(|| Value::Table(Table::new()))
                .as_table_mut()
                .ok_or_else(|| ConfigError::new(path, "section parent must be a table"))?;
        }
        Ok(())
    }

    fn named_databases(&self) -> Result<Option<&Table>, ConfigError> {
        let databases = self
            .values
            .get("databases")
            .map(|value| {
                value
                    .as_table()
                    .ok_or_else(|| ConfigError::new("databases", "must be a table"))
            })
            .transpose()?;
        if self.values.contains_key("database") && databases.is_some_and(|table| !table.is_empty())
        {
            return Err(ConfigError::new(
                "database",
                "cannot be combined with [databases.*]",
            ));
        }
        Ok(databases)
    }

    fn validate_section_auto_schema(
        &self,
        value: &Value,
        path: &str,
        segments: &[&str],
    ) -> Result<(), ConfigError> {
        match segments {
            ["database"] | ["databases", _] => {
                let enabled = value.get("auto_schema").and_then(Value::as_bool) == Some(true);
                validate_auto_schema(self.profile, path, enabled)
            }
            ["databases"] => {
                if let Some(table) = value.as_table() {
                    for (name, database) in table {
                        let enabled =
                            database.get("auto_schema").and_then(Value::as_bool) == Some(true);
                        validate_auto_schema(self.profile, &child_path(path, name), enabled)?;
                    }
                }
                Ok(())
            }
            ["database", "auto_schema"] | ["databases", _, "auto_schema"]
                if self.profile == Profile::Production && value.as_bool() == Some(true) =>
            {
                Err(ConfigError::new(path, "must be false in Production"))
            }
            _ => Ok(()),
        }
    }

    fn decode<T: DeserializeOwned>(&self, value: &Value, path: &str) -> Result<T, ConfigError> {
        let (value, secret_paths) = self.resolve(value.clone(), path)?;
        self.deserialize(&value, path, &secret_paths)
    }

    fn deserialize<T: DeserializeOwned>(
        &self,
        value: &Value,
        path: &str,
        secret_paths: &HashSet<String>,
    ) -> Result<T, ConfigError> {
        CheckedValueDeserializer {
            value,
            path: path.to_owned(),
            profile: self.profile,
            secret_paths,
        }
        .decode()
    }

    fn resolve(
        &self,
        mut value: Value,
        path: &str,
    ) -> Result<(Value, HashSet<String>), ConfigError> {
        let mut secret_paths = HashSet::new();
        resolve(
            &mut value,
            path,
            &self.secrets,
            &*self.env_lookup,
            &mut secret_paths,
            &|_| false,
        )?;
        Ok((value, secret_paths))
    }
}

fn reject_database_drivers(values: &Table) -> Result<(), ConfigError> {
    let check = |path: String, value: &Value| {
        if value.get("driver").is_some() {
            Err(ConfigError::new(
                format!("{path}.driver"),
                "declare the driver in Rust via Schema::sqlite or Schema::postgres",
            ))
        } else {
            Ok(())
        }
    };
    if let Some(value) = values.get("database") {
        check("database".into(), value)?;
    }
    if let Some(databases) = values.get("databases").and_then(Value::as_table) {
        for (name, value) in databases {
            check(child_path("databases", name), value)?;
        }
    }
    Ok(())
}

fn prepare_database_config(
    name: &str,
    section: &str,
    database: &mut DatabaseConfig,
    config_dir: Option<&Path>,
) -> Result<(), ConfigError> {
    if name == "main" && database.table_name_prefix.is_some() {
        return Err(ConfigError::new(
            child_path(section, "table_name_prefix"),
            "is unsupported on the primary database",
        ));
    }
    database.config_dir = config_dir.map(Path::to_owned);
    Ok(())
}

pub(crate) fn validate_auto_schema(
    profile: Profile,
    database_path: &str,
    enabled: bool,
) -> Result<(), ConfigError> {
    if profile == Profile::Production && enabled {
        return Err(ConfigError::new(
            child_path(database_path, "auto_schema"),
            "must be false in Production",
        ));
    }
    Ok(())
}

fn parse_profile(name: &str) -> Option<Profile> {
    match name {
        "production" | "prod" => Some(Profile::Production),
        "development" | "dev" => Some(Profile::Development),
        "test" => Some(Profile::Test),
        _ => None,
    }
}

fn process_env(name: &str) -> Option<String> {
    if name == "CADRE_PROFILE" {
        // Non-Unicode profile names are invalid too. Preserve their presence for validation.
        std::env::var_os(name).map(|name| name.to_string_lossy().into_owned())
    } else {
        std::env::var(name).ok()
    }
}

fn select_profile(
    table: &Table,
    origin: &str,
    env_lookup: &impl Fn(&str) -> Option<String>,
) -> Result<(Profile, [&'static str; 2]), ConfigError> {
    let env = env_lookup("CADRE_PROFILE");
    let app_profile = find_value(table, "app.profile");
    let path = if app_profile.is_some() {
        "app.profile"
    } else {
        "profile"
    };
    let name = match (env.as_deref(), app_profile.or_else(|| table.get("profile"))) {
        (Some(name), _) => name,
        (None, Some(value)) => value
            .as_str()
            .ok_or_else(|| ConfigError::invalid_profile(path, origin))?,
        (None, None) => "production",
    };
    let profile = parse_profile(name).ok_or_else(|| {
        if env.is_some() {
            ConfigError::invalid_profile("CADRE_PROFILE", "environment")
        } else {
            ConfigError::invalid_profile(path, origin)
        }
    })?;
    let suffixes = match (profile, name) {
        (Profile::Production, "prod") => ["prod", "production"],
        (Profile::Production, _) => ["production", "prod"],
        (Profile::Development, "dev") => ["dev", "development"],
        (Profile::Development, _) => ["development", "dev"],
        (Profile::Test, _) => ["test", "test"],
    };
    Ok((profile, suffixes))
}

fn read_optional_table(path: &Path, label: &'static str) -> Result<Option<Table>, ConfigError> {
    match fs::read_to_string(path) {
        Ok(source) => parse_table(&source, &path.display().to_string()).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ConfigError::file_error(label, path, "could not be read")),
    }
}

fn read_table(path: &Path, label: &'static str, optional: bool) -> Result<Table, ConfigError> {
    match read_optional_table(path, label)? {
        Some(table) => Ok(table),
        None if optional => Ok(Table::new()),
        None => Err(ConfigError::file_error(label, path, "was not found")),
    }
}

pub(crate) fn parse_table(source: &str, label: &str) -> Result<Table, ConfigError> {
    source.parse().map_err(|err: toml::de::Error| {
        let prefix = err.span().and_then(|span| source.get(..span.start));
        let mut error = ConfigError::new(label, "contains invalid TOML");
        error.kind = ConfigErrorKind::InvalidToml;
        error.location = Some(Box::new(ConfigLocation {
            origin: label.to_owned(),
            line: prefix.map(|s| s.bytes().filter(|&b| b == b'\n').count() + 1),
            column: prefix.map(|s| s.rsplit('\n').next().unwrap().chars().count() + 1),
        }));
        error
    })
}

fn merge(base: &mut Table, overlay: Table) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(Value::Table(base)), Value::Table(overlay)) => merge(base, overlay),
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

fn bare_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn child_path(parent: &str, key: &str) -> String {
    let separator = if parent.is_empty() { "" } else { "." };
    if bare_key(key) {
        format!("{parent}{separator}{key}")
    } else {
        format!("{parent}{separator}{key:?}")
    }
}

fn section_path(path: &str) -> String {
    path.split('.')
        .fold(String::new(), |parent, key| child_path(&parent, key))
}

fn find_section<'a>(mut table: &'a Table, path: &str) -> Result<Option<&'a Value>, ConfigError> {
    let mut remaining = path;
    while let Some((parent, rest)) = remaining.split_once('.') {
        let Some(value) = table.get(parent) else {
            return Ok(None);
        };
        table = value.as_table().ok_or_else(|| {
            ConfigError::new(section_path(path), "section parent must be a table")
        })?;
        remaining = rest;
    }
    Ok(table.get(remaining))
}

fn find_value<'a>(table: &'a Table, path: &str) -> Option<&'a Value> {
    let mut segments = path.split('.');
    let first = table.get(segments.next()?)?;
    segments.try_fold(first, |value, segment| value.get(segment))
}

fn resolve(
    value: &mut Value,
    path: &str,
    secrets: &SecretSource,
    env_lookup: &EnvLookup<'_>,
    secret_paths: &mut HashSet<String>,
    skip: &dyn Fn(&str) -> bool,
) -> Result<(), ConfigError> {
    match value {
        Value::Table(table) => {
            for (key, value) in table {
                resolve(
                    value,
                    &child_path(path, key),
                    secrets,
                    env_lookup,
                    secret_paths,
                    skip,
                )?;
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter_mut().enumerate() {
                resolve(
                    value,
                    &format!("{path}[{index}]"),
                    secrets,
                    env_lookup,
                    secret_paths,
                    skip,
                )?;
            }
        }
        Value::String(text) if text.contains("${secret") && !skip(path) => {
            let reference = text
                .strip_prefix("${secret:")
                .and_then(|s| s.strip_suffix('}'))
                .filter(|s| s.split('.').all(bare_key))
                .ok_or_else(|| ConfigError::new(path, "contains a malformed secret reference"))?;
            let resolved = match find_value(secrets.table()?, reference) {
                Some(Value::String(secret)) => Some(secret.clone()),
                Some(_) => {
                    return Err(ConfigError::new(
                        path,
                        "references a secret that must be a string",
                    ));
                }
                None => {
                    let env_name = reference
                        .replace('.', "__")
                        .replace('-', "_")
                        .to_ascii_uppercase();
                    env_lookup(&format!("CADRE_SECRET_{env_name}"))
                }
            };
            *text =
                resolved.ok_or_else(|| ConfigError::new(path, "references a missing secret"))?;
            if text.trim().is_empty() {
                return Err(ConfigError::new(path, "references an empty secret"));
            }
            secret_paths.insert(path.to_owned());
        }
        _ => {}
    }
    Ok(())
}

struct CheckedValueDeserializer<'a> {
    value: &'a Value,
    path: String,
    profile: Profile,
    secret_paths: &'a HashSet<String>,
}

impl<'a> CheckedValueDeserializer<'a> {
    fn decode<T: DeserializeOwned>(self) -> Result<T, ConfigError> {
        let path = self.path.clone();
        let result = if self.profile == Profile::Production {
            with_secret_serde_check(false, || T::deserialize(self))
        } else {
            T::deserialize(self)
        };
        result.map_err(|error| error.at(&path))
    }

    fn check_plain(&self) -> Result<(), ConfigError> {
        if self.secret_paths.contains(&self.path) {
            return Err(ConfigError::new(
                &self.path,
                "must deserialize through Secret<T>",
            ));
        }
        if self.value.as_str().is_some_and(|s| s.contains("${secret")) {
            return Err(ConfigError::new(
                &self.path,
                "secret was skipped for an overridden service",
            ));
        }
        Ok(())
    }

    fn child(&self, value: &'a Value, path: String) -> Self {
        Self {
            value,
            path,
            profile: self.profile,
            secret_paths: self.secret_paths,
        }
    }
}

impl<'de> IntoDeserializer<'de, ConfigError> for CheckedValueDeserializer<'de> {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

impl<'de> Deserializer<'de> for CheckedValueDeserializer<'de> {
    type Error = ConfigError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ConfigError> {
        self.check_plain()?;
        let result = match self.value {
            Value::String(text) => visitor.visit_borrowed_str(text),
            Value::Integer(value) => visitor.visit_i64(*value),
            Value::Float(value) => visitor.visit_f64(*value),
            Value::Boolean(value) => visitor.visit_bool(*value),
            Value::Datetime(value) => visitor.visit_string(value.to_string()),
            Value::Array(values) => value::SeqDeserializer::new(
                values
                    .iter()
                    .enumerate()
                    .map(|(index, value)| self.child(value, format!("{}[{index}]", self.path))),
            )
            .deserialize_any(visitor),
            Value::Table(table) => value::MapDeserializer::new(table.iter().map(|(key, value)| {
                (key.as_str(), self.child(value, child_path(&self.path, key)))
            }))
            .deserialize_any(visitor),
        };
        result.map_err(|error| error.at(&self.path))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ConfigError> {
        visitor.visit_some(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, ConfigError> {
        self.check_plain()?;
        if let Value::Table(table) = self.value
            && table.len() == 1
        {
            let entries = table
                .iter()
                .map(|(key, value)| (key.as_str(), self.child(value, child_path(&self.path, key))));
            return visitor
                .visit_enum(value::MapAccessDeserializer::new(
                    value::MapDeserializer::new(entries),
                ))
                .map_err(|error: ConfigError| error.at(&self.path));
        }
        let variant = self
            .value
            .as_str()
            .ok_or_else(|| ConfigError::new(&self.path, "must be an enum variant string"))?;
        visitor
            .visit_enum(variant.into_deserializer())
            .map_err(|error: ConfigError| error.at(&self.path))
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, ConfigError> {
        if name == SECRET_SERDE_NEWTYPE {
            if self.secret_paths.contains(&self.path) {
                let text = self.value.as_str().expect("resolved secret is a string");
                return with_secret_serde_check(true, || {
                    visitor.visit_newtype_struct(
                        value::BorrowedStrDeserializer::<ConfigError>::new(text),
                    )
                })
                .map_err(|_| ConfigError::new(&self.path, "has an invalid secret value or type"));
            }
            self.check_plain()?;
            if self.profile == Profile::Production {
                return Err(ConfigError::new(
                    self.path,
                    "must use a secret reference in Production",
                ));
            }
            if self.value.as_str().is_some_and(|s| s.trim().is_empty()) {
                return Err(ConfigError::new(self.path, "must not be an empty secret"));
            }
        }
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ConfigError> {
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        unit unit_struct seq tuple tuple_struct map struct identifier
    }
}
