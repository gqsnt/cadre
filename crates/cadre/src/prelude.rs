//! Common imports for authoring Cadre applications and request handlers.
//!
//! Low-level lookups require an explicit import of [`crate::CxUntypedExt`],
//! [`crate::JobCxUntypedExt`] or [`crate::RoutineCxUntypedExt`].
//!
//! ```compile_fail,E0599
//! use cadre::prelude::*;
//! fn lookup(cx: &RoutineCx) { let _ = cx.jobs(); }
//! ```
//!
//! ```compile_fail,E0599
//! use cadre::prelude::*;
//! async fn follow<J: Job>(cx: &JobCx, tx: &mut Tx<'_>, job: J) {
//!     cx.enqueue_in(tx, job, Default::default()).await.unwrap();
//! }
//! ```
//!
//! ```compile_fail,E0599
//! use cadre::prelude::*;
//! fn lookup(cx: &Cx) { let _ = cx.db(); }
//! ```
//!
//! ```compile_fail,E0599
//! use cadre::prelude::*;
//! struct S;
//! fn lookup(cx: &Cx) { let _ = cx.service::<S>(); }
//! ```
//!
//! ```compile_fail,E0599
//! use cadre::prelude::*;
//! fn lookup(cx: &Cx) { let _ = cx.jobs(); }
//! ```
//!
//! ```compile_fail,E0599
//! use cadre::prelude::*;
//! fn lookup<L: IdentityLoader>(cx: &Cx) { let _ = cx.identity::<L>(); }
//! ```
//!
//! ```compile_fail,E0599
//! use cadre::prelude::*;
//! fn lookup<L: IdentityLoader>(cx: &Cx) { let _ = cx.try_identity::<L>(); }
//! ```
//!
//! Use the checked extractor for authentication.
//!
//! ```compile_fail,E0432
//! use cadre::prelude::Auth;
//! ```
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
//! use cadre::prelude::JobProducer;
//! ```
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
    AdmissionScope, App, AppBuilder, AuthCx, AuthSpec, Background, BackgroundConfig,
    BindingFormatExt, BindingPolicyExt, Cadence, CheckedRouter, Conn, Cursor, Cx, CxExt, Database,
    DatabaseHandle, DatabaseInput, Delegated, DelegatedFor, Delivery, Driver, Endpoint, Enqueue,
    Error, Execution, Flash, FlashView, Flashable, Format, FromCx, Get, HealthRoutes, Housekeeping,
    HttpExtension, Identity, IdentityLoader, IntoProblem, Job, JobCx, JobEnqueueOptions, JobInputs,
    JobNeeds, Lease, Limit, ManagedAuth, Mountable, Post, PrimaryDb, Priority, Problem, Result,
    RouteBodyLimitExt, RouteCorsExt, RouteLimitExt, RouteNeeds, RouteTree, RouteUrl,
    RouteWebhookExt, RouterBuilderExt, Routine, RoutineCx, RoutineInputs, SafeRedirect, Schema,
    Scope, Section, Service, Shared, SpawnRejected, Svc, TenantOwned, Tick, Tx, TypedMountable,
    TypedRouteTree, Validated, ValidatedForm, ValidatedJson, ValidatedQuery, define, flash_fields,
    id_types, load_in_tenant, now_utc, request_id,
};
