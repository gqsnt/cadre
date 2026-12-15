#![recursion_limit = "512"]
mod api;
mod assets;
mod auth;
pub mod button;
mod domain;
mod handlers;
mod jobs;
pub mod models;
pub mod seed;
mod views;

use cadre::{
    Guard, GuestCsrfExt,
    auth::{Access, TenantScope},
    prelude::*,
};
use models::{OrgId, ProjectId, ReleaseId};

type ReleasePath = (OrgId, ProjectId, ReleaseId);

#[derive(Clone)]
struct Routes {
    root: Scope,
    health: HealthRoutes,
    home: Endpoint<Get>,
    changelog: Endpoint<Get, (ProjectId,)>,
    css: Endpoint<Get>,
    login: Endpoint<Get>,
    signin: Endpoint<Post>,
    logout: Endpoint<Post>,
    projects: Endpoint<Get, (OrgId,)>,
    release: Endpoint<Get, (ReleaseId,)>,
    settings: Endpoint<Get, (OrgId, ProjectId)>,
    reviews: Endpoint<Get>,
    operations: Endpoint<Get>,
    new: Endpoint<Post, (OrgId, ProjectId)>,
    edit: Endpoint<Post, ReleasePath>,
    request: Endpoint<Post, ReleasePath>,
    review: Endpoint<Post, ReleasePath>,
    manage: Endpoint<Post, ReleasePath>,
    configure: Endpoint<Post, (OrgId, ProjectId)>,
    assign: Endpoint<Post, (OrgId, ProjectId, i64)>,
    retry: Endpoint<Post, (OrgId, ProjectId, i64)>,
    list: Endpoint<Get, (OrgId, ProjectId)>,
    draft: Endpoint<Post, (OrgId, ProjectId)>,
    builds: Endpoint<Post>,
    org: TenantScope,
    api: TenantScope,
}

impl Default for Routes {
    fn default() -> Self {
        let root = Scope::root();
        let org = root.lit("orgs").param::<OrgId>("org");
        let project = org.lit("projects").param::<ProjectId>("project");
        let release = project.lit("releases").param::<ReleaseId>("id");
        let api = root.lit("api").lit("v1").lit("orgs").param::<OrgId>("org");
        let collection = api
            .lit("projects")
            .param::<ProjectId>("project")
            .lit("releases");
        Self {
            health: HealthRoutes::under(&root),
            home: root.get(),
            changelog: root.lit("changelog").param("project").get(),
            css: root.lit("app.css").get(),
            login: root.lit("login").get(),
            signin: root.lit("login").post(),
            logout: root.lit("logout").post(),
            projects: org.lit("projects").get(),
            release: root.lit("releases").param("id").get(),
            settings: project.lit("settings").get(),
            reviews: root.lit("reviews").get(),
            operations: root.lit("operations").get(),
            new: project.lit("releases").post(),
            edit: release.lit("edit").post(),
            request: release.lit("request").post(),
            review: release.lit("review").post(),
            manage: release.lit("manage").post(),
            configure: project.lit("settings").post(),
            assign: project.lit("members").param("user").post(),
            retry: project.lit("notices").param("notice").lit("retry").post(),
            list: collection.get(),
            draft: collection.post(),
            builds: root.lit("hooks").lit("builds").post(),
            org: TenantScope::new(&org),
            api: TenantScope::new(&api),
            root,
        }
    }
}
struct Browser;
impl HttpExtension for Browser {
    type Inputs = ();
    fn install(_: (), p: &mut cadre::HttpPolicies) -> Result<()> {
        p.html_unauthorized_redirect(Routes::default().login.url_static());
        Ok(())
    }
}
pub fn app() -> App {
    cadre::app!()
        .database::<PrimaryDb>(models::SCHEMA)
        .register::<(
            Service<api::Repository>,
            Job<jobs::Publish>,
            Job<jobs::Notify>,
        )>()
        .routine::<jobs::Due>(Cadence::every_minutes(1))
        .auth_managed::<auth::Loader>()
        .error_type::<domain::Conflict>()
        .extend::<Browser>()
        .bind_routes(|r: Routes| {
            let tenant = Access::tenant(&r.org);
            RouteSet::new(&r.root)
                .mount(r.health.clone().public())
                .mount(
                    r.home
                        .page_with_deps(r.clone(), views::home)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.changelog
                        .page_with_deps(r.clone(), views::changelog)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.css
                        .route(assets::stylesheet)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.login
                        .page_with(r.clone(), views::login)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html),
                )
                .mount(
                    r.signin
                        .route_with_deps(r.clone(), handlers::signin)
                        .guest_csrf()
                        .protected(Guard::None, Access::Public)
                        .format(Format::Html)
                        .body_limit(4096),
                )
                .mount(
                    r.logout
                        .route_with_deps(r.clone(), handlers::logout)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.projects
                        .page_with_deps(r.clone(), views::projects)
                        .protected(Guard::Session, tenant.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.settings
                        .page_with_deps(r.clone(), views::settings)
                        .protected(Guard::Session, tenant.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.release
                        .page_with_deps(r.clone(), views::release)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.reviews
                        .page_with_deps(r.clone(), views::reviews)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.operations
                        .page_with_deps(r.clone(), views::operations)
                        .protected(Guard::Session, Access::Authenticated)
                        .format(Format::Html),
                )
                .mount(
                    r.new
                        .route_with_deps(r.clone(), handlers::new)
                        .protected(Guard::Session, tenant.clone())
                        .format(Format::Html)
                        .body_limit(16384),
                )
                .mount(
                    r.edit
                        .route_with_deps(r.clone(), handlers::edit)
                        .protected(Guard::Session, tenant.clone())
                        .format(Format::Html)
                        .body_limit(16384),
                )
                .mount(
                    r.request
                        .route_with_deps(r.clone(), handlers::request)
                        .protected(Guard::Session, tenant.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.review
                        .route_with_deps(r.clone(), handlers::review)
                        .protected(Guard::Session, tenant.clone())
                        .format(Format::Html)
                        .body_limit(4096),
                )
                .mount(
                    r.manage
                        .route_with_deps(r.clone(), handlers::manage)
                        .protected(Guard::Session, tenant.clone())
                        .format(Format::Html)
                        .body_limit(1024),
                )
                .mount(
                    r.configure
                        .route_with_deps(r.clone(), handlers::configure)
                        .protected(Guard::Session, tenant.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.assign
                        .route_with_deps(r.clone(), handlers::assign)
                        .protected(Guard::Session, tenant.clone())
                        .format(Format::Html),
                )
                .mount(
                    r.retry
                        .route_with_deps(r.clone(), handlers::retry)
                        .protected(Guard::Session, tenant)
                        .format(Format::Html),
                )
                .mount(
                    r.list
                        .route_deps(api::list)
                        .protected(Guard::Bearer, Access::tenant(&r.api))
                        .format(Format::Json),
                )
                .mount(
                    r.draft
                        .route_deps(api::draft)
                        .protected(Guard::Bearer, Access::tenant(&r.api))
                        .format(Format::Json)
                        .body_limit(16384),
                )
                .mount(
                    r.builds
                        .route_deps(api::builds)
                        .protected(Guard::None, Access::Public)
                        .format(Format::Json)
                        .body_limit(2048)
                        .webhook_from(api::Repository::verifier),
                )
        })
}
