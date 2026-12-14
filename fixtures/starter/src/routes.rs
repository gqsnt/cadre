use cadre::prelude::*;

#[derive(Clone, Debug)]
pub struct AppRoutes {
    pub(crate) root: Scope,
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
