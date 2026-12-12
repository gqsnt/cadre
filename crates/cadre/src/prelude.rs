//! Common imports for authoring Cadre applications and request handlers.
//!
//! Import migration helpers explicitly from `cadre::database`.
//!
//! ```compile_fail,E0432
//! use cadre::prelude::migrate_database_locked;
//! ```
//!
//! Import low-level job APIs explicitly from `cadre`.
//!
//! ```compile_fail,E0432
//! use cadre::prelude::Queue;
//! ```
//!
//! ```compile_fail,E0432
//! use cadre::prelude::On;
//! ```
//!
//! ```compile_fail,E0432
//! use cadre::prelude::enqueue_in;
//! ```

pub use crate::{
    AdmissionScope, App, AppBuilder, AuthSpec, Background, BackgroundConfig, BindingFormatExt,
    BindingPolicyExt, Cadence, CheckedRouter, Conn, Cursor, Cx, CxExt, Database, DatabaseHandle,
    DatabaseInput, Delegated, DelegatedFor, Delivery, Driver, Endpoint, Enqueue, Error, Execution,
    Flash, FlashView, Flashable, Format, FromCx, Get, HealthRoutes, Housekeeping, HttpExtension,
    Identity, IdentityLoader, IntoProblem, Job, JobCx, JobEnqueueOptions, JobInputs, JobNeeds,
    JobProducer, Lease, Limit, ManagedAuth, Mountable, Post, PrimaryDb, Priority, Problem, Result,
    RouteBodyLimitExt, RouteCorsExt, RouteLimitExt, RouteNeeds, RouteTree, RouteUrl,
    RouteWebhookExt, RouterBuilderExt, Routine, RoutineCx, RoutineInputs, SafeRedirect, Schema,
    Scope, Section, Service, Shared, SpawnRejected, Svc, TenantOwned, Tick, Tx, TypedMountable,
    TypedRouteTree, Validated, ValidatedForm, ValidatedJson, ValidatedQuery, flash_fields,
    id_types, load_in_tenant, now_utc, request_id,
};
