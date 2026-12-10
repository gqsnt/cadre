//! Cadre's application runtime and public framework surface.

pub mod app;
pub mod config;
pub mod database;
mod managed_auth;
pub mod prelude;

pub use app::{App, AppBuilder, ConfigAppBuilder};
pub use cadre_auth as auth;
pub use cadre_core as core;
pub use cadre_data as data;
pub use cadre_forms as forms;
pub use cadre_http as http;
pub use cadre_jobs as jobs;
pub use cadre_route as route;
pub use jiff;
pub use toasty;
pub use topcoat;

pub use auth::{
    Access, Action, Auth, AuthBackend, AuthRecheck, AuthSessionTx, BindingPolicyExt,
    CredentialGrant, Decision, Guard, Identity, PasswordHasher, PolicyGroup, Proof, Read,
    ReadProof, Resource, SessionCookie, SignedUrlConfig, Write, guest_csrf_token,
    verify_guest_csrf,
};
pub use config::{
    AppConfig, AuthConfig, Config, ConfigError, ConfigSection, CronSectionConfig, DatabaseConfig,
    DatabaseDriver, DerivedKeys, FlashConfig, JobsConfig, QueueConfig, SecretsConfig, ServerConfig,
};
pub use core::{
    AfterCommit, Clock, Format, Profile, PublicOrigin, RequestId, Secret, SystemClock, TestClock,
};
pub use data::{
    AuthUser, CadreApp, ClearStaleDecision, Data, Database, IdentityLoader, ManagedAuth, Paged,
    PerPage, PrimaryDb, StartupErrors, Tx, begin, begin_for, begin_immediate, begin_write,
    begin_write_for, begin_write_raw, db, db_for, framework_models, now_utc, password_hasher,
    public_origin, rate_limiter, sql, sql_query, with_framework_models,
};
pub use database::{
    MigrationFile, MigrationReport, MigrationSet, connect_database, migrate_database,
    migrate_database_locked, prepare_database_schema, verify_migrations_applied,
};
pub use forms::{
    BindingFormatExt, ErrorMapper, ErrorObserver, Flash, FlashPayload, HtmlErrorRenderer, Problem,
    Validated, ValidatedForm, ValidatedJson, ValidatedQuery,
};
pub use http::{
    BodyLimit, CorsPolicy, HstsPolicy, RateLimit, RateLimiter, RouteBodyLimitExt, RouteCorsExt,
    RouteLimitExt, TraceLayer, request_id,
};
pub use jobs::{
    ActorId, CancellationToken, CronConfig, CronSchedule, CronScheduleBuilder, CronScheduler,
    DefaultQueue, DelegatedAction, DelegatedAuthBackend, Delivery, Job, JobCx, JobEnqueueOptions,
    JobError, JobId, JobRegistry, JobRegistryBuilder, MissedTickPolicy, PurgeExpiredFlash, Queue,
    ScheduleExpr, ShutdownReport, Supervisor, SupervisorHandle, WorkerConfig, WorkerPool,
    enqueue_in, livez, readyz, shutdown_signal, shutdown_token, tracked_upgrade,
};
pub use managed_auth::{IdentityRecentAuth, clear_stale_session_response};
pub use route::{
    Delete, Endpoint, Get, Head, Mountable, Options, Patch, Post, Put, RouteTree, RouteUrl,
    RouterBuilderExt, Scope,
};
pub use toasty::Db;
pub use topcoat::{Error, Result, context::Cx, router::Router};
