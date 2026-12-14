//! Beacon · incident coordination and public service health.
pub mod assets;
pub mod auth;
pub mod button;
pub mod incidents;
pub mod models;
mod pages;
pub mod seed;
mod settings;
mod status;
pub mod work;
use auth::Directory;
use cadre::{
    Guard, GuestCsrfExt,
    auth::{Access, TenantScope},
    prelude::*,
};
use models::{ANALYTICS, Analytics, MAIN};
use work::{Project, Reconcile, Relay, SendMessage};

#[derive(Clone)]
pub struct Routes {
    root: Scope,
    tenant: TenantScope,
    api: TenantScope,
    health: HealthRoutes,
    home: Endpoint<Get>,
    css: Endpoint<Get>,
    login: Endpoint<Post>,
    logout: Endpoint<Post>,
    status: Endpoint<Get, (String,)>,
    subscribe: Endpoint<Post, (String,)>,
    subscription: Endpoint<Get, (String,)>,
    confirm: Endpoint<Post, (String,)>,
    unsubscribe: Endpoint<Post, (String,)>,
    queue: Endpoint<Get, (i64,)>,
    create: Endpoint<Post, (i64,)>,
    detail: Endpoint<Get, (i64, i64)>,
    update: Endpoint<Post, (i64, i64)>,
    config: Endpoint<Get, (i64,)>,
    edit: Endpoint<Post, (i64,)>,
    ops_index: Endpoint<Get>,
    ops: Endpoint<Get, (i64,)>,
    replay: Endpoint<Post, (i64, i64)>,
    rebuild: Endpoint<Post, (i64,)>,
    list: Endpoint<Get, (i64,)>,
    api_create: Endpoint<Post, (i64,)>,
    api_ack: Endpoint<Post, (i64, i64)>,
    signals: Endpoint<Post>,
}
impl Default for Routes {
    fn default() -> Self {
        let root = Scope::root();
        let status = root.lit("status").param::<String>("slug");
        let sub = root.lit("subscriptions").param::<String>("token");
        let w = root.lit("workspaces").param::<i64>("id");
        let incidents = w.lit("incidents");
        let detail = incidents.param::<i64>("incident");
        let api = root
            .lit("api")
            .lit("v1")
            .lit("workspaces")
            .param::<i64>("id");
        let commands = api.lit("incidents");
        let ops = w.lit("ops");
        Self {
            health: HealthRoutes::under(&root),
            home: root.get(),
            css: root.lit("app.css").get(),
            login: root.lit("login").post(),
            logout: root.lit("logout").post(),
            status: status.get(),
            subscribe: status.lit("subscribe").post(),
            subscription: sub.get(),
            confirm: sub.lit("confirm").post(),
            unsubscribe: sub.lit("unsubscribe").post(),
            tenant: TenantScope::new(&w),
            api: TenantScope::new(&api),
            queue: w.get(),
            create: incidents.post(),
            detail: detail.get(),
            update: detail.post(),
            config: w.lit("settings").get(),
            edit: w.lit("settings").post(),
            ops_index: root.lit("ops").get(),
            ops: ops.get(),
            replay: ops.lit("replay").param::<i64>("delivery").post(),
            rebuild: ops.lit("rebuild").post(),
            list: commands.get(),
            api_create: commands.post(),
            api_ack: commands.param::<i64>("incident").lit("acknowledge").post(),
            signals: root.lit("hooks").lit("signals").post(),
            root,
        }
    }
}

pub fn app() -> cadre::App {
    cadre::app!()
        .database::<PrimaryDb>(MAIN)
        .database::<Analytics>(ANALYTICS)
        .register::<(Service<Relay>, Job<SendMessage>, Job<Project>)>()
        .routine::<Reconcile>(Cadence::every_minutes(1))
        .auth_managed::<Directory>()
        .error_type::<incidents::Conflict>()
        .bind_routes(|r: Routes| {
            let member = Access::tenant(&r.tenant);
            let token = Access::tenant(&r.api);
            RouteSet::new(&r.root)
                .mount(r.health.clone().public())
                .mount(
                    r.css
                        .route(assets::stylesheet)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.home
                        .page_with_deps(r.clone(), pages::home)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.login
                        .route_with_deps(r.clone(), pages::login)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.logout
                        .route_with_deps(r.clone(), pages::logout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.status
                        .page_with_deps(r.clone(), status::status)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.subscribe
                        .route_with_deps(r.clone(), status::subscribe)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.subscription
                        .page_with_deps(r.clone(), status::subscription)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.confirm
                        .route_with_deps(r.clone(), status::confirm)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.unsubscribe
                        .route_with_deps(r.clone(), status::unsubscribe)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.queue
                        .page_with_deps(r.clone(), pages::triage)
                        .protected(Guard::Session, member.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.create
                        .route_with_deps(r.clone(), pages::create)
                        .protected(Guard::Session, member.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.detail
                        .page_with_deps(r.clone(), pages::detail)
                        .protected(Guard::Session, member.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.update
                        .route_with_deps(r.clone(), pages::update)
                        .protected(Guard::Session, member.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.config
                        .page_with_deps(r.clone(), settings::config)
                        .protected(Guard::Session, member.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.edit
                        .route_with_deps(r.clone(), settings::edit)
                        .protected(Guard::Session, member.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.ops_index
                        .route_with_deps(r.clone(), settings::ops_index)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.ops
                        .page_with_deps(r.clone(), settings::ops)
                        .protected(Guard::Session, member.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.replay
                        .route_with_deps(r.clone(), settings::replay)
                        .protected(Guard::Session, member.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.rebuild
                        .route_with_deps(r.clone(), settings::rebuild)
                        .protected(Guard::Session, member)
                        .format(Format::Html),
                )
                .mount(
                    r.list
                        .route_deps(incidents::list)
                        .protected(Guard::Bearer, token.clone())
                        .format(Format::Json),
                )
                .mount(
                    r.api_create
                        .route_deps(incidents::api_declare)
                        .protected(Guard::Bearer, token.clone())
                        .format(Format::Json)
                        .body_limit(8192),
                )
                .mount(
                    r.api_ack
                        .route_deps(incidents::api_ack)
                        .protected(Guard::Bearer, token)
                        .format(Format::Json)
                        .body_limit(4096),
                )
                .mount(
                    r.signals
                        .route_deps(incidents::signal)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Json)
                        .body_limit(8192)
                        .webhook_from(|r: &Relay| r.inbound.clone()),
                )
        })
}
