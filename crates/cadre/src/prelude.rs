//! Common imports for authoring Cadre applications and request handlers.
//!
//! A handler’s `Db` carries the request’s transaction guard.
//!
//! A named database must be registered before finalizing the tree.
//!
//! ```compile_fail,E0277
//! use cadre::prelude::*;
//! struct AnalyticsDb;
//! impl define::Database for AnalyticsDb { const NAME: &'static str = "analytics"; }
//! fn missing<R: TypedRouteTree<Needs = RouteNeeds<Db<AnalyticsDb>>> + Default + 'static>(schema: Schema) {
//!     cadre::app!().database::<PrimaryDb>(schema).routes::<R>();
//! }
//! ```
//!
//! ```compile_fail,E0599
//! use cadre::prelude::*;
//! fn lookup(cx: &Cx) { let _ = Service::<String>::request_ref(cx); }
//! ```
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
//! async fn follow<J: define::Job>(cx: &JobCx, tx: &mut Tx<'_>, job: J) {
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
//! Handlers receive a checked `Auth<B>`. The static API lives at `cadre::auth::Auth`.
//!
//! ```compile_fail,E0061
//! use cadre::prelude::*;
//! fn lookup<B: cadre::AuthBackend>(cx: &Cx) { let _ = Auth::<B>::identity(cx); }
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
    AdmissionScope, App, AppBuilder, AppPlan, Auth, AuthSpec, Background, BackgroundConfig,
    BindingFormatExt, BindingPolicyExt, Cadence, Capped, CheckedRouter, Concurrency, Config,
    Cursor, Cx, CxExt, Database, Db, Delegated, Delivery, Driver, Endpoint, Error, Execution,
    Flash, FlashView, Flashable, Format, Get, HealthRoutes, High, Housekeeping, HttpExtension,
    Identity, IdentityLoader, IntoProblem, Job, JobCx, JobEnqueueOptions, JobInputs, JobNeeds,
    Lease, Limit, Low, ManagedAuth, Mountable, Normal, PlanConcurrency, PlanRoutes, Post,
    PrimaryDb, Priority, Problem, Proof, ReadTx, Result, RouteBodyLimitExt, RouteCorsExt,
    RouteLimitExt, RouteNeeds, RouteSet, RouteTree, RouteUrl, RouteWebhookExt, RouterBuilderExt,
    Routine, RoutineCx, RoutineInputs, SafeRedirect, Schema, Scope, Service, SpawnRejected,
    TenantOwned, Tick, Tx, TypedMountable, TypedRouteTree, Validated, ValidatedForm, ValidatedJson,
    ValidatedQuery, define, flash_fields, id_types, load_in_tenant, now_utc, request_id,
};

pub use crate::auth::unified::TenantScope;
pub use crate::{
    Action, AllowJobs, ByKey, Check, Decision, Execute, Global, Load, MemberOf, Read,
    ScopedResource, Within, Write,
};
