//! Cadre's application runtime and public framework surface.

pub mod app;
mod authorized;
pub use auth::rules::{
    Action, AllowJobs, Check, Global, MemberOf, Read, ScopedResource, Within, Write,
};
pub use authorized::{ByKey, Execute, Load, Proof};
#[doc(hidden)]
pub use authorized::{CaseAt, CaseParts};
pub mod blueprint;
mod composition;
pub mod config;
pub mod cx_ext;
pub mod database;
/// Traits implemented to define application components.
pub mod define {
    pub use crate::config::ConfigSection as Config;
    pub use crate::service::Service;
    pub use cadre_data::Database;
    pub use cadre_jobs::{Job, Limit, Routine};
}
pub mod describe;
pub mod env;
pub mod extractors;
pub use env::*;
pub use extractors::{Auth, Job, Service};
mod health;
mod managed_auth;
mod model_inventory;
pub mod prelude;
pub mod runtime;
pub mod service;

pub use app::{ConfigRuntimeBuilder, Runtime, RuntimeBuilder};
pub use blueprint::advanced;
pub use blueprint::modules::{
    AppPlan, Capped, CatalogWork, Concurrency, High, InlineGroup, Low, Normal, PlanConcurrency,
    PlanGroup, PlanRoutes, Routine,
};
pub use blueprint::{
    App, AppBuilder, AuthSpec, Boot, HttpExtension, HttpPolicies, JobGroup, JobSlot, RouteSet,
};
pub use cadre_auth as auth;
pub use cadre_core as core;
pub use cadre_data as data;
pub use cadre_forms as forms;
/// Standard HTTP types and Cadre's HTTP boundary extensions.
pub mod http {
    pub use ::http::*;
    pub use cadre_http::*;
}
/// Job registration, workers, scheduling, and housekeeping.
pub mod jobs {
    pub use crate::cx_ext::JobProducer;
    pub use cadre_data::purge_expired_idempotency;
    pub use cadre_jobs::*;
}
pub use cadre_route as route;
pub use jiff;
pub use serde;
pub use serde_json;
pub use toasty;
pub use toasty::codegen_support::core as toasty_core;
pub use topcoat;

pub use auth::{
    Access, AuthBackend, AuthRecheck, AuthSessionTx, BearerBinding, BearerLabel, BindingPolicyExt,
    CredentialGrant, Decision, Guard, GuestCsrf, GuestCsrfExt, Identity, PasswordHasher,
    PolicyGroup, Resource, SessionCookie, SignedHref, SignedUrlConfig, guest_csrf_token,
    verify_guest_csrf, verify_guest_csrf_routes,
};
pub use config::{
    AppConfig, AuthConfig, ConfigDocument, ConfigError, ConfigErrorKind, ConfigLocation,
    ConfigSection, CronSectionConfig, DatabaseConfig, DerivedKeys, FlashConfig, JobPolicyConfig,
    JobsConfig, LimitConfig, QueueConfig, ResolvedConfig, RoutineConfig, RoutinesConfig,
    SecretsConfig, ServerConfig,
};
pub use core::{
    AfterCommit, Clock, Format, Profile, PublicOrigin, RequestId, Secret, SharedClock, SystemClock,
    TestClock,
};
pub use cx_ext::{CxExt, CxUntypedExt};
pub use data::{
    AuthUser, BearerTokenMetadata, CadreApp, ClearStaleDecision, Data, Database, DatabaseHandle,
    DatabaseMap, Db, DbAuth, DelegatedAuthRecheck, Driver, ExecAuthBackend, ExecDelegatedActor,
    IdempotencyConflictError, IdempotencyEntry, IdempotencyKey, IdempotencyScope, IdentityLoader,
    IssuedBearer, ManagedAuth, Paged, PerPage, PrimaryDb, ReadTx, Schema, StartupErrors,
    TenantAuthority, TenantKey, TenantOwned, Tx, begin_write_raw, database, db, db_for,
    exec_sql_with_placeholders, framework_models, idempotency_key, load_in_tenant, now_utc,
    password_hasher, public_origin, purge_expired_idempotency, rate_limiter, sql, sql_query,
    try_idempotency_key, update_one, with_framework_models,
};
pub use database::{
    MigrationFile, MigrationReport, MigrationSet, connect_database, migrate_database,
    migrate_database_locked, migrate_framework_migrations, migrate_primary_database_locked,
    prepare_database_schema, prepare_primary_database_schema, verify_framework_migrations_applied,
    verify_migrations_applied, verify_schema_matches_migrations,
};
pub use describe::{
    AppDescription, AuthDescription, CronDescription, JobDescription, LimitDescription,
    PolicyDescription, QueueDescription, RouteDescription, RoutineDescription, ScheduleDescription,
    ServiceDescription,
};
pub use forms::{
    BindingFormatExt, ErrorMapper, ErrorObserver, Flash, FlashPayload, FlashView, Flashable,
    HtmlErrorRenderer, IntoProblem, Problem, Validated, ValidatedForm, ValidatedJson,
    ValidatedQuery, flash_fields,
};
pub use health::HealthRoutes;
pub use http::{
    BodyLimit, BodyLimitBytes, CorsPolicy, HstsPolicy, LimitFuture, RateLimit, RateLimiter,
    RouteBodyLimitExt, RouteCorsExt, RouteLimitExt, RouteWebhookExt, TraceLayer, VerifiedWebhook,
    WebhookError, WebhookResolver, WebhookVerifier, request_id, verify_webhook_body,
};
pub use jobs::{
    ActorId, AdmissionArbiter, AdmissionConfig, Background, BackgroundConfig, Cadence,
    CancellationToken, Catalog, ContainsJob, ContainsQueue, CronConfig, CronSchedule,
    CronScheduleBuilder, CronScheduler, Cursor, DeadFilter, DefaultQueue, Delegated,
    DelegatedAction, DelegatedAuthBackend, Delivery, DrainOutcome, Execution, Housekeeping, JobCx,
    JobCxUntypedExt, JobEnqueueOptions, JobError, JobId, JobInputs, JobNeeds, JobProducer,
    JobRegistry, JobRegistryBuilder, JobSchedules, Jobs, Lease, LeaseLost, Limit, MissedTickPolicy,
    On, Priority, PurgeExpiredFlash, PurgeExpiredIdempotency, Queue, RequeueReport, RoutineCx,
    RoutineCxUntypedExt, RoutineInputs, RoutineInputsContext, RoutineRegistry, RoutineRunner,
    ScheduleExpr, SchedulePolicy, Scope as AdmissionScope, ShutdownReport, SpawnRejected,
    Supervisor, SupervisorHandle, Tick, WorkPlan, WorkerConfig, WorkerPool, enqueue_in, livez,
    readyz, requeue_dead, shutdown_signal, shutdown_token, tracked_upgrade,
};
pub use managed_auth::{IdentityRecentAuth, clear_stale_session_response};
pub use route::{
    CheckedRouter, Delete, Endpoint, FromCx, Get, Head, Mountable, Options, Patch, Post, Put,
    RouteNeeds, RouteTree, RouteUrl, RouterBuilderExt, SafeRedirect, Scope, TypedMountable,
    TypedRouteTree,
};
pub use runtime::{RuntimeLoader, RuntimeScope, TestLoader};
pub use service::{
    AppClock, Config, ServiceGraph, ServiceInputs, ServiceOverrides, ServiceResolver,
};
pub use topcoat::{Error, Result, context::Cx, router::Router};

/// Imports used by the upstream derives in an `id_types!` expansion.
#[doc(hidden)]
pub mod __id_types {
    pub use crate::{serde as __cadre_id_serde, toasty};
}

/// Error returned for a nonpositive, out-of-range, or noncanonical identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidId;

impl ::core::fmt::Display for InvalidId {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        f.write_str("expected a canonical positive signed 64-bit identifier")
    }
}

impl ::std::error::Error for InvalidId {}

/// Defines public, distinct positive `i64` identifiers for routes, Toasty models, and tenant SQL.
///
/// ```
/// cadre::id_types!(OrgId, OrderId);
/// let org: OrgId = "42".parse().unwrap();
/// assert_eq!(org.get(), 42);
/// ```
///
/// ```compile_fail,E0423
/// mod ids { cadre::id_types!(OrderId); }
/// let _ = ids::OrderId(0);
/// ```
///
/// ```compile_fail,E0599
/// cadre::id_types!(OrderId);
/// let _ = OrderId::new(1).unwrap().as_i64();
/// ```
#[macro_export]
macro_rules! id_types {
    ($($name:ident),+ $(,)?) => {
        // The Toasty derive looks up `toasty` by name. A glob allows repeated
        // invocations in the same module and coexists with explicit imports.
        #[allow(unused_imports)]
        use $crate::__id_types::*;

        $(
            #[derive(
                Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord,
                $crate::serde::Serialize, $crate::serde::Deserialize, $crate::toasty::Embed,
            )]
            #[serde(crate = "__cadre_id_serde", try_from = "i64", into = "i64")]
            pub struct $name(i64);

            impl $name {
                pub const fn get(self) -> i64 {
                    self.0
                }

                pub const fn new(value: i64) -> ::core::result::Result<Self, $crate::InvalidId> {
                    if value > 0 { Ok(Self(value)) } else { Err($crate::InvalidId) }
                }
            }

            impl ::core::convert::TryFrom<i64> for $name {
                type Error = $crate::InvalidId;

                fn try_from(value: i64) -> ::core::result::Result<Self, Self::Error> {
                    Self::new(value)
                }
            }

            impl From<$name> for i64 {
                fn from(id: $name) -> Self {
                    id.get()
                }
            }

            impl ::core::fmt::Display for $name {
                fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                    ::core::fmt::Display::fmt(&self.0, f)
                }
            }

            impl ::core::str::FromStr for $name {
                type Err = $crate::InvalidId;

                fn from_str(s: &str) -> ::core::result::Result<Self, Self::Err> {
                    if !matches!(s.as_bytes().first(), Some(b'1'..=b'9')) {
                        return Err($crate::InvalidId);
                    }
                    Self::new(s.parse().map_err(|_| $crate::InvalidId)?)
                }
            }

            impl $crate::data::TenantKey for $name {
                fn to_sql_value(&self) -> $crate::Result<$crate::toasty_core::stmt::Value> {
                    Ok(self.get().into())
                }
            }
        )+
    };
}
