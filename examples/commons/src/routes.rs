//! Every Commons endpoint: method, path and typed captures in one place.
//! Links, form actions and redirects are all built from these values.

use cadre::prelude::*;

use crate::models::{InviteId, NotificationId, PostId, ThreadId, UserId};

#[derive(Clone, Debug)]
pub struct AppRoutes {
    pub(crate) root: Scope,
    pub health: HealthRoutes,
    pub stylesheet: Endpoint<Get>,

    pub home: Endpoint<Get>,
    pub search: Endpoint<Get>,
    pub person: Endpoint<Get, (String,)>,

    pub signup_page: Endpoint<Get>,
    pub signup: Endpoint<Post>,
    pub login_page: Endpoint<Get>,
    pub login: Endpoint<Post>,
    pub logout: Endpoint<Post>,

    pub group: Endpoint<Get, (String,)>,
    pub join_page: Endpoint<Get, (String,)>,
    pub join: Endpoint<Post, (String,)>,
    pub leave: Endpoint<Post, (String,)>,
    pub preferences: Endpoint<Post, (String,)>,
    pub new_thread: Endpoint<Post, (String,)>,

    pub manage: Endpoint<Get, (String,)>,
    pub invite: Endpoint<Post, (String,)>,
    pub remove_member: Endpoint<Post, (String, UserId)>,
    pub set_role: Endpoint<Post, (String, UserId)>,
    pub resolve_report: Endpoint<Post, (String, crate::models::ReportId)>,

    pub thread: Endpoint<Get, (ThreadId,)>,
    pub reply: Endpoint<Post, (ThreadId,)>,
    pub lock: Endpoint<Post, (ThreadId,)>,
    pub mute: Endpoint<Post, (ThreadId,)>,
    pub mark_read: Endpoint<Post, (ThreadId,)>,

    pub edit_page: Endpoint<Get, (PostId,)>,
    pub edit: Endpoint<Post, (PostId,)>,
    pub retract: Endpoint<Post, (PostId,)>,
    pub react: Endpoint<Post, (PostId,)>,
    pub report: Endpoint<Post, (PostId,)>,

    pub inbox: Endpoint<Get>,
    pub inbox_read_all: Endpoint<Post>,
    pub inbox_read: Endpoint<Post, (NotificationId,)>,

    pub invitation: Endpoint<Get, (InviteId,)>,
    pub accept_invitation: Endpoint<Post, (InviteId,)>,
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
        let group = root.lit("groups").param::<String>("slug");
        let manage = group.lit("manage");
        let member = manage.lit("members").param::<UserId>("user_id");
        let thread = root.lit("threads").param::<ThreadId>("thread_id");
        let post = root.lit("posts").param::<PostId>("post_id");
        let inbox = root.lit("inbox");
        let invite = root.lit("invites").param::<InviteId>("invite_id");

        Self {
            health: HealthRoutes::under(&root),
            stylesheet: root.lit("assets").lit("app.css").get(),

            home: root.get(),
            search: root.lit("search").get(),
            person: root.lit("people").param::<String>("handle").get(),

            signup_page: root.lit("signup").get(),
            signup: root.lit("signup").post(),
            login_page: root.lit("login").get(),
            login: root.lit("login").post(),
            logout: root.lit("logout").post(),

            group: group.get(),
            join_page: group.lit("join").get(),
            join: group.lit("join").post(),
            leave: group.lit("leave").post(),
            preferences: group.lit("preferences").post(),
            new_thread: group.lit("threads").post(),

            manage: manage.get(),
            invite: manage.lit("invites").post(),
            remove_member: member.lit("remove").post(),
            set_role: member.lit("role").post(),
            resolve_report: manage
                .lit("reports")
                .param::<crate::models::ReportId>("report_id")
                .lit("resolve")
                .post(),

            thread: thread.get(),
            reply: thread.lit("replies").post(),
            lock: thread.lit("lock").post(),
            mute: thread.lit("mute").post(),
            mark_read: thread.lit("read").post(),

            edit_page: post.lit("edit").get(),
            edit: post.lit("edit").post(),
            retract: post.lit("retract").post(),
            react: post.lit("react").post(),
            report: post.lit("report").post(),

            inbox: inbox.get(),
            inbox_read_all: inbox.lit("read").post(),
            inbox_read: inbox
                .param::<NotificationId>("notification_id")
                .lit("read")
                .post(),

            invitation: invite.get(),
            accept_invitation: invite.lit("accept").post(),
            root,
        }
    }
}
