use cadre::prelude::*;

use crate::handlers;

#[derive(Clone, Debug)]
pub struct AppRoutes {
    root: Scope,
    pub home: Endpoint<Get>,
    pub create_note: Endpoint<Post>,
    pub api_notes: Endpoint<Get>,
    pub health: HealthRoutes,
}

impl AppRoutes {
    pub fn new() -> Self {
        let root = Scope::root();
        Self {
            home: root.get(),
            create_note: root.lit("notes").post(),
            api_notes: root.lit("api").lit("notes").get(),
            health: HealthRoutes::under(&root),
            root,
        }
    }
}

impl Default for AppRoutes {
    fn default() -> Self {
        Self::new()
    }
}

impl TypedRouteTree for AppRoutes {
    type Needs = RouteNeeds<Conn>;

    fn root_scope(&self) -> &Scope {
        &self.root
    }

    fn mount_typed(self, builder: CheckedRouter<Self::Needs>) -> CheckedRouter<Self::Needs> {
        builder
            .mount(
                self.home
                    .page_with_deps(self.clone(), handlers::home)
                    .format(Format::Html),
            )
            .mount(
                self.create_note
                    .route_with_deps(self.clone(), handlers::create_note)
                    .format(Format::Html),
            )
            .mount(
                self.api_notes
                    .route_deps(handlers::api_notes)
                    .format(Format::Json),
            )
            .mount(self.health)
    }
}
