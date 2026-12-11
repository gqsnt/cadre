//! Common imports for authoring Cadre applications and request handlers.
//!
//! Import migration helpers explicitly from `cadre::database`.
//!
//! ```compile_fail,E0432
//! use cadre::prelude::migrate_database_locked;
//! ```

pub use crate::{
    App, AuthSpec, BindingFormatExt, BindingPolicyExt, Catalog, ContainsJob, ContainsQueue, Cx,
    CxExt, Database, DatabaseHandle, DatabaseInput, DefaultQueue, Delegated, DelegatedFor,
    Delivery, Driver, Endpoint, Error, Flash, FlashView, Flashable, Format, Get, HealthRoutes,
    Housekeeping, HttpExtension, Identity, IdentityLoader, IntoProblem, Job, JobCx,
    JobEnqueueOptions, JobInputs, JobNeeds, JobSchedules, Jobs, ManagedAuth, Mountable, On, Post,
    PrimaryDb, Problem, Queue, Result, RouteBodyLimitExt, RouteCorsExt, RouteLimitExt, RouteTree,
    RouteUrl, RouteWebhookExt, RouterBuilderExt, SafeRedirect, Schema, Scope, Section, Service,
    Shared, TenantOwned, Tx, Validated, ValidatedForm, ValidatedJson, ValidatedQuery, enqueue_in,
    flash_fields, id_types, load_in_tenant, now_utc, request_id,
};
