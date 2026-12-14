//! Every Atelier route: path, method and typed captures. Links, forms and
//! redirects are built from these endpoints, never from string paths.

use cadre::prelude::*;

use crate::models::{BookingId, InstructorId, SessionId, WorkshopId};

#[derive(Clone, Debug)]
pub struct AppRoutes {
    pub(crate) root: Scope,
    pub health: HealthRoutes,
    pub stylesheet: Endpoint<Get>,

    // Public programme.
    pub home: Endpoint<Get>,
    pub workshops: Endpoint<Get>,
    pub workshop: Endpoint<Get, (String,)>,
    pub instructor: Endpoint<Get, (String,)>,

    // Guest account forms.
    pub login: Endpoint<Get>,
    pub login_submit: Endpoint<Post>,
    pub signup: Endpoint<Get>,
    pub signup_submit: Endpoint<Post>,
    pub logout: Endpoint<Post>,

    // Members.
    pub reserve: Endpoint<Post, (SessionId,)>,
    pub waitlist: Endpoint<Post, (SessionId,)>,
    pub cancel_booking: Endpoint<Post, (BookingId,)>,
    pub leave_queue: Endpoint<Post, (BookingId,)>,
    pub bookings: Endpoint<Get>,
    pub mailbox: Endpoint<Get>,

    // Instructors (and managers).
    pub teach: Endpoint<Get>,
    pub roster: Endpoint<Get, (SessionId,)>,
    pub attendance: Endpoint<Post, (SessionId, BookingId)>,
    pub cancel_class: Endpoint<Post, (SessionId,)>,

    // Managers.
    pub manage: Endpoint<Get>,
    pub create_instructor: Endpoint<Post>,
    pub edit_instructor: Endpoint<Get, (InstructorId,)>,
    pub update_instructor: Endpoint<Post, (InstructorId,)>,
    pub create_workshop: Endpoint<Post>,
    pub edit_workshop: Endpoint<Get, (WorkshopId,)>,
    pub update_workshop: Endpoint<Post, (WorkshopId,)>,
    pub create_class: Endpoint<Post>,
    pub edit_class: Endpoint<Get, (SessionId,)>,
    pub update_class: Endpoint<Post, (SessionId,)>,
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
        let workshops = root.lit("workshops");
        let class = root.lit("classes").param::<SessionId>("session_id");
        let booking = root.lit("bookings").param::<BookingId>("booking_id");
        let taught = root
            .lit("teach")
            .lit("classes")
            .param::<SessionId>("session_id");
        let manage = root.lit("manage");
        let m_instructors = manage.lit("instructors");
        let m_instructor = m_instructors.param::<InstructorId>("instructor_id");
        let m_workshops = manage.lit("workshops");
        let m_workshop = m_workshops.param::<WorkshopId>("workshop_id");
        let m_classes = manage.lit("classes");
        let m_class = m_classes.param::<SessionId>("session_id");
        Self {
            health: HealthRoutes::under(&root),
            stylesheet: root.lit("assets").lit("app.css").get(),
            home: root.get(),
            workshops: workshops.get(),
            workshop: workshops.param::<String>("slug").get(),
            instructor: root.lit("instructors").param::<String>("slug").get(),
            login: root.lit("login").get(),
            login_submit: root.lit("login").post(),
            signup: root.lit("signup").get(),
            signup_submit: root.lit("signup").post(),
            logout: root.lit("logout").post(),
            reserve: class.lit("reserve").post(),
            waitlist: class.lit("waitlist").post(),
            cancel_booking: booking.lit("cancel").post(),
            leave_queue: booking.lit("leave").post(),
            bookings: root.lit("bookings").get(),
            mailbox: root.lit("mailbox").get(),
            teach: root.lit("teach").get(),
            roster: taught.get(),
            attendance: taught
                .lit("attendance")
                .param::<BookingId>("booking_id")
                .post(),
            cancel_class: taught.lit("cancel").post(),
            manage: manage.get(),
            create_instructor: m_instructors.post(),
            edit_instructor: m_instructor.get(),
            update_instructor: m_instructor.post(),
            create_workshop: m_workshops.post(),
            edit_workshop: m_workshop.get(),
            update_workshop: m_workshop.post(),
            create_class: m_classes.post(),
            edit_class: m_class.get(),
            update_class: m_class.post(),
            root,
        }
    }
}
