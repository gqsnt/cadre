//! Every Borrow route, typed captures included. Links, forms and redirects are built from
//! these endpoints, never from string paths.

use cadre::prelude::*;

use crate::models::{LoanId, LocationId, MaintenanceId, ReservationId, UnitId};

#[derive(Clone, Debug)]
pub struct AppRoutes {
    pub(crate) root: Scope,
    pub health: HealthRoutes,
    pub stylesheet: Endpoint<Get>,
    // Public catalog
    pub home: Endpoint<Get>,
    pub catalog: Endpoint<Get>,
    pub item: Endpoint<Get, (String,)>,
    // Accounts
    pub signup_page: Endpoint<Get>,
    pub signup: Endpoint<Post>,
    pub login: Endpoint<Get>,
    pub login_submit: Endpoint<Post>,
    pub logout: Endpoint<Post>,
    // Member
    pub reserve: Endpoint<Post, (String,)>,
    pub loans: Endpoint<Get>,
    pub cancel: Endpoint<Post, (ReservationId,)>,
    // Staff desk
    pub desk: Endpoint<Get>,
    pub checkout: Endpoint<Post, (LocationId, ReservationId)>,
    pub resolve: Endpoint<Post, (LocationId, ReservationId)>,
    pub return_loan: Endpoint<Post, (LocationId, LoanId)>,
    // Staff inventory
    pub inventory: Endpoint<Get>,
    pub unit: Endpoint<Get, (LocationId, UnitId)>,
    pub add_unit: Endpoint<Post, (LocationId,)>,
    pub schedule_maintenance: Endpoint<Post, (LocationId, UnitId)>,
    pub complete_maintenance: Endpoint<Post, (LocationId, MaintenanceId)>,
    pub update_location: Endpoint<Post, (LocationId,)>,
}

impl Default for AppRoutes {
    fn default() -> Self {
        Self::new()
    }
}

impl AppRoutes {
    #[must_use]
    pub fn new() -> Self {
        let root = Scope::root();
        let item = root.lit("items").param::<String>("slug");
        let reservation = root.lit("loans").param::<ReservationId>("reservation_id");
        let desk = root.lit("desk").param::<LocationId>("location_id");
        let inventory = root.lit("inventory").param::<LocationId>("location_id");
        let unit = inventory.lit("units").param::<UnitId>("unit_id");
        Self {
            health: HealthRoutes::under(&root),
            stylesheet: root.lit("assets").lit("app.css").get(),
            home: root.get(),
            catalog: root.lit("catalog").get(),
            item: item.get(),
            signup_page: root.lit("signup").get(),
            signup: root.lit("signup").post(),
            login: root.lit("login").get(),
            login_submit: root.lit("login").post(),
            logout: root.lit("logout").post(),
            reserve: item.lit("reserve").post(),
            loans: root.lit("loans").get(),
            cancel: reservation.lit("cancel").post(),
            desk: root.lit("desk").get(),
            checkout: desk
                .lit("reservations")
                .param::<ReservationId>("reservation_id")
                .lit("checkout")
                .post(),
            resolve: desk
                .lit("reservations")
                .param::<ReservationId>("reservation_id")
                .lit("resolve")
                .post(),
            return_loan: desk
                .lit("loans")
                .param::<LoanId>("loan_id")
                .lit("return")
                .post(),
            inventory: root.lit("inventory").get(),
            unit: unit.get(),
            add_unit: inventory.lit("units").post(),
            schedule_maintenance: unit.lit("maintenance").post(),
            complete_maintenance: inventory
                .lit("maintenance")
                .param::<MaintenanceId>("maintenance_id")
                .lit("complete")
                .post(),
            update_location: inventory.lit("details").post(),
            root,
        }
    }
}
