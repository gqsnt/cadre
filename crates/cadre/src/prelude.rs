//! Common imports for authoring Cadre applications and request handlers.
//!
//! Import migration helpers explicitly from `cadre::database`.
//!
//! ```compile_fail,E0432
//! use cadre::prelude::migrate_database_locked;
//! ```

pub use crate::{
    App, AuthSpec, BindingFormatExt, BindingPolicyExt, Cron, Cx, CxExt, Database, DatabaseHandle,
    DefaultQueue, Delivery, Driver, Endpoint, Error, Flash, FlashView, Format, Get, HttpExtension,
    Identity, IdentityLoader, IntoProblem, Job, JobCx, JobNeeds, ManagedAuth, Mountable, Post,
    PrimaryDb, Problem, Queue, Result, RouteBodyLimitExt, RouteCorsExt, RouteLimitExt, RouteTree,
    RouteUrl, RouteWebhookExt, RouterBuilderExt, SafeRedirect, Schema, Scope, Section, Service,
    Shared, TenantOwned, Tx, Validated, ValidatedForm, ValidatedJson, ValidatedQuery, enqueue_in,
    id_types, load_in_tenant, now_utc, request_id,
};
