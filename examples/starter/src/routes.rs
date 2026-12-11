use cadre::{
    BindingFormatExt, Endpoint, Format, Get, Mountable, Post, RouteTree, RouterBuilderExt, Scope,
};
use topcoat::router::RouterBuilder;

use crate::handlers;

#[derive(Clone, Debug)]
pub struct AppRoutes {
    root: Scope,
    pub home: Endpoint<Get>,
    pub create_note: Endpoint<Post>,
    pub api_notes: Endpoint<Get>,
    pub livez: Endpoint<Get>,
    pub readyz: Endpoint<Get>,
}

impl AppRoutes {
    pub fn new() -> Self {
        let root = Scope::root();
        Self {
            home: root.get(),
            create_note: root.lit("notes").post(),
            api_notes: root.lit("api").lit("notes").get(),
            livez: root.lit("livez").get(),
            readyz: root.lit("readyz").get(),
            root,
        }
    }
}

impl Default for AppRoutes {
    fn default() -> Self {
        Self::new()
    }
}

impl RouteTree for AppRoutes {
    fn root_scope(&self) -> &Scope {
        &self.root
    }
}

impl Mountable for AppRoutes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder
            .mount(
                self.home
                    .page_with(self.clone(), handlers::home)
                    .format(Format::Html),
            )
            .mount(
                self.create_note
                    .route_with(self.clone(), handlers::create_note)
                    .format(Format::Html),
            )
            .mount(
                self.api_notes
                    .route(handlers::api_notes)
                    .format(Format::Json),
            )
            .mount(self.livez.route(cadre::livez).format(Format::Json))
            .mount(self.readyz.route(cadre::readyz).format(Format::Json))
    }
}
