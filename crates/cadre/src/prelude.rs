//! Common imports for authoring Cadre applications and request handlers.
//!
//! Import migration helpers explicitly from `cadre::database`.
//!
//! ```compile_fail,E0432
//! use cadre::prelude::migrate_database_locked;
//! ```

pub use crate::{
    AdmissionScope, App, AppBuilder, AuthSpec, Background, BackgroundConfig, BindingFormatExt,
    BindingPolicyExt, Cadence, Catalog, ContainsJob, ContainsQueue, Cursor, Cx, CxExt, Database,
    DatabaseHandle, DatabaseInput, DefaultQueue, Delegated, DelegatedFor, Delivery, Driver,
    Endpoint, Error, Execution, Flash, FlashView, Flashable, Format, Get, HealthRoutes,
    Housekeeping, HttpExtension, Identity, IdentityLoader, IntoProblem, Job, JobCx,
    JobEnqueueOptions, JobInputs, JobNeeds, JobProducer, JobSchedules, Jobs, Lease, Limit,
    ManagedAuth, Mountable, On, Post, PrimaryDb, Priority, Problem, Queue, Result,
    RouteBodyLimitExt, RouteCorsExt, RouteLimitExt, RouteTree, RouteUrl, RouteWebhookExt,
    RouterBuilderExt, Routine, RoutineCx, RoutineInputs, SafeRedirect, Schema, Scope, Section,
    Service, Shared, SpawnRejected, TenantOwned, Tick, Tx, Validated, ValidatedForm, ValidatedJson,
    ValidatedQuery, enqueue_in, flash_fields, id_types, load_in_tenant, now_utc, request_id,
};
