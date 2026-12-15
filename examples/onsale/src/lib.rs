mod api;
mod assets;
mod auth;
pub mod button;
mod forms;
pub mod models;
mod pages;
mod payments;
mod sales;
mod seed;
mod work;
use cadre::{
    Guard, GuestCsrfExt,
    auth::{Access, TenantScope},
    prelude::*,
};
use models::*;
use payments::Gateway;
pub use seed::{partner_key, seed_demo};
use work::*;

#[derive(Clone)]
struct Routes {
    root: Scope,
    health: HealthRoutes,
    org_scope: TenantScope,
    partner_scope: TenantScope,
    pub home: Endpoint<Get>,
    pub css: Endpoint<Get>,
    pub events: Endpoint<Get>,
    pub detail: Endpoint<Get, (String,)>,
    pub buy: Endpoint<Post, (String,)>,
    pub checkout: Endpoint<Get, (i64,)>,
    pub pay: Endpoint<Post, (i64,)>,
    pub tickets: Endpoint<Get>,
    pub transfer: Endpoint<Post, (TicketId,)>,
    pub accept: Endpoint<Post, (TransferId,)>,
    pub login: Endpoint<Get>,
    pub sign_in: Endpoint<Post>,
    pub signup: Endpoint<Post>,
    pub logout: Endpoint<Post>,
    pub office: Endpoint<Get, (OrgId,)>,
    pub create: Endpoint<Post, (OrgId,)>,
    pub publish: Endpoint<Post, (OrgId, EventId)>,
    pub close: Endpoint<Post, (OrgId, EventId)>,
    pub notify: Endpoint<Post, (OrgId, EventId)>,
    pub refund: Endpoint<Post, (OrgId, EventId, TicketId)>,
    pub gate: Endpoint<Get, (EventId,)>,
    pub scan: Endpoint<Post, (EventId,)>,
    pub ops: Endpoint<Get>,
    pub sync: Endpoint<Post>,
    pub rebuild: Endpoint<Post>,
    pub replay: Endpoint<Post, (i64,)>,
    pub availability: Endpoint<Get, (OrgId, EventId)>,
    pub allocate: Endpoint<Post, (OrgId, EventId)>,
    pub status: Endpoint<Get, (OrgId, i64)>,
    pub hook: Endpoint<Post>,
}
impl Default for Routes {
    fn default() -> Self {
        let root = Scope::root();
        let shows = root.lit("events");
        let detail = shows.param::<String>("slug");
        let checkout = root.lit("checkout").param::<i64>("hold");
        let tickets = root.lit("tickets");
        let org = root.lit("orgs").param::<OrgId>("org");
        let office = org.lit("events");
        let show = office.param::<EventId>("event");
        let gate = root.lit("gate").param::<EventId>("event");
        let ops = root.lit("ops");
        let api = root.lit("api").lit("v1").lit("orgs").param::<OrgId>("org");
        Self {
            health: HealthRoutes::under(&root),
            org_scope: TenantScope::new(&org),
            partner_scope: TenantScope::new(&api),
            home: root.get(),
            css: root.lit("app.css").get(),
            events: shows.get(),
            detail: detail.get(),
            buy: detail.lit("holds").post(),
            checkout: checkout.get(),
            pay: checkout.lit("pay").post(),
            tickets: tickets.get(),
            transfer: tickets.param::<TicketId>("ticket").lit("transfer").post(),
            accept: root
                .lit("transfers")
                .param::<TransferId>("transfer")
                .lit("accept")
                .post(),
            login: root.lit("login").get(),
            sign_in: root.lit("login").post(),
            signup: root.lit("signup").post(),
            logout: root.lit("logout").post(),
            office: office.get(),
            create: office.post(),
            publish: show.lit("publish").post(),
            close: show.lit("close").post(),
            notify: show.lit("notify").post(),
            refund: show
                .lit("tickets")
                .param::<TicketId>("ticket")
                .lit("refund")
                .post(),
            gate: gate.get(),
            scan: gate.post(),
            ops: ops.get(),
            sync: ops.lit("reconcile").post(),
            rebuild: ops.lit("rebuild").post(),
            replay: ops.lit("replay").param::<i64>("callback").post(),
            availability: api.lit("events").param::<EventId>("event").get(),
            allocate: api
                .lit("events")
                .param::<EventId>("event")
                .lit("holds")
                .post(),
            status: api.lit("orders").param::<i64>("hold").get(),
            hook: root.lit("hooks").lit("payments").post(),

            root,
        }
    }
}

pub fn app() -> cadre::App {
    cadre::app!()
        .database::<PrimaryDb>(MAIN)
        .database::<Reports>(ANALYTICS)
        .register::<(Service<Gateway>, Job<Work>, Job<Broadcast>, Job<Project>)>()
        .routine::<Sweep>(Cadence::every_minutes(1))
        .auth_managed::<auth::Directory>()
        .bind_routes(|r: Routes| {
            RouteSet::new(&r.root)
                .mount(r.health.clone().public())
                .mount(
                    r.home
                        .page_with_deps(r.clone(), pages::events)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.css
                        .route(assets::stylesheet)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.events
                        .page_with_deps(r.clone(), pages::events)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.detail
                        .page_with_deps(r.clone(), pages::detail)
                        .protected(Guard::Session, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.buy
                        .route_with_deps(r.clone(), forms::buy)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.checkout
                        .page_with_deps(r.clone(), pages::checkout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.pay
                        .route_with_deps(r.clone(), forms::pay)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.tickets
                        .page_with_deps(r.clone(), pages::tickets)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.transfer
                        .route_with_deps(r.clone(), forms::transfer)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.accept
                        .route_with_deps(r.clone(), forms::accept)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.login
                        .page_with(r.clone(), pages::login)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.sign_in
                        .route_with_deps(r.clone(), forms::sign_in)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.signup
                        .route_with_deps(r.clone(), forms::signup)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.logout
                        .route_with_deps(r.clone(), forms::logout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.office
                        .page_with_deps(r.clone(), pages::office)
                        .protected(Guard::Session, Access::tenant(&r.org_scope))
                        .format(Format::Html),
                )
                .mount(
                    r.create
                        .route_with_deps(r.clone(), forms::create)
                        .protected(Guard::Session, Access::tenant(&r.org_scope))
                        .format(Format::Html),
                )
                .mount(
                    r.publish
                        .route_with_deps(r.clone(), forms::publish)
                        .protected(Guard::Session, Access::tenant(&r.org_scope))
                        .format(Format::Html),
                )
                .mount(
                    r.close
                        .route_with_deps(r.clone(), forms::close)
                        .protected(Guard::Session, Access::tenant(&r.org_scope))
                        .format(Format::Html),
                )
                .mount(
                    r.notify
                        .route_with_deps(r.clone(), forms::notify)
                        .protected(Guard::Session, Access::tenant(&r.org_scope))
                        .format(Format::Html),
                )
                .mount(
                    r.refund
                        .route_with_deps(r.clone(), forms::refund)
                        .protected(Guard::Session, Access::tenant(&r.org_scope))
                        .format(Format::Html),
                )
                .mount(
                    r.gate
                        .page_with_deps(r.clone(), pages::gate)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.scan
                        .route_with_deps(r.clone(), forms::scan)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.ops
                        .page_with_deps(r.clone(), pages::ops)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.sync
                        .route_with_deps(r.clone(), forms::sync)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.rebuild
                        .route_with_deps(r.clone(), forms::rebuild)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.replay
                        .route_with_deps(r.clone(), forms::replay)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.availability
                        .route_deps(api::availability)
                        .protected(Guard::Bearer, Access::tenant(&r.partner_scope))
                        .format(Format::Json),
                )
                .mount(
                    r.allocate
                        .route_deps(api::allocate)
                        .protected(Guard::Bearer, Access::tenant(&r.partner_scope))
                        .format(Format::Json),
                )
                .mount(
                    r.status
                        .route_deps(api::status)
                        .protected(Guard::Bearer, Access::tenant(&r.partner_scope))
                        .format(Format::Json),
                )
                .mount(
                    r.hook
                        .route_deps(api::hook)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Json)
                        .webhook_from(Gateway::verifier),
                )
        })
}
