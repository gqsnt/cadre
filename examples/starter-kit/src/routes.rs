//! Single source of truth for every Starter Kit HTTP route, method, and typed capture.

use cadre::{prelude::*, route::UnmountedEndpoints};
use topcoat::router::Router;

use crate::models::{ChallengeToken, SessionParam};

const TOKEN_PARAM: &str = "token";
const SESSION_ID_PARAM: &str = "session_id";

/// Complete typed route tree for Starter Kit.
#[derive(Clone, Debug)]
pub struct AppRoutes {
    pub(crate) root: Scope,
    pub health: HealthRoutes,
    pub stylesheet: Endpoint<Get>,
    pub home: Endpoint<Get>,

    // Guest authentication & recovery
    pub register: Endpoint<Get>,
    pub register_submit: Endpoint<Post>,
    pub login: Endpoint<Get>,
    pub login_submit: Endpoint<Post>,
    pub session_reset: Endpoint<Post>,
    pub forgot_password: Endpoint<Get>,
    pub forgot_password_submit: Endpoint<Post>,
    pub reset_password: Endpoint<Get, (ChallengeToken,)>,
    pub reset_password_submit: Endpoint<Post, (ChallengeToken,)>,

    // Email verification
    pub verify_confirm: Endpoint<Get, (ChallengeToken,)>,
    pub verify_consume: Endpoint<Post, (ChallengeToken,)>,
    pub verify_email: Endpoint<Get>,
    pub verify_email_resend: Endpoint<Post>,
    pub verify_email_update: Endpoint<Post>,

    // Signed-in shell & account management
    pub logout: Endpoint<Post>,
    pub dashboard: Endpoint<Get>,
    pub account: Endpoint<Get>,
    pub account_profile: Endpoint<Post>,
    pub account_email: Endpoint<Post>,
    pub account_password: Endpoint<Post>,
    pub account_appearance: Endpoint<Post>,
    pub account_session_revoke: Endpoint<Post, (SessionParam,)>,
    pub account_delete: Endpoint<Post>,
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
        let register = root.lit("register");
        let login = root.lit("login");
        let forgot = root.lit("forgot-password");
        let reset = root
            .lit("reset-password")
            .param::<ChallengeToken>(TOKEN_PARAM);
        let verify = root.lit("verify").param::<ChallengeToken>(TOKEN_PARAM);
        let verify_email = root.lit("verify-email");
        let account = root.lit("account");
        let session_one = account
            .lit("sessions")
            .param::<SessionParam>(SESSION_ID_PARAM);

        Self {
            health: HealthRoutes::under(&root),
            stylesheet: root.lit("assets").lit("app.css").get(),
            home: root.get(),

            register: register.get(),
            register_submit: register.post(),
            login: login.get(),
            login_submit: login.post(),
            session_reset: root.lit("session").lit("reset").post(),
            forgot_password: forgot.get(),
            forgot_password_submit: forgot.post(),
            reset_password: reset.get(),
            reset_password_submit: reset.post(),

            verify_confirm: verify.get(),
            verify_consume: verify.post(),
            verify_email: verify_email.get(),
            verify_email_resend: verify_email.lit("resend").post(),
            verify_email_update: verify_email.lit("email").post(),

            logout: root.lit("logout").post(),
            dashboard: root.lit("dashboard").get(),
            account: account.get(),
            account_profile: account.lit("profile").post(),
            account_email: account.lit("email").post(),
            account_password: account.lit("password").post(),
            account_appearance: account.lit("appearance").post(),
            account_session_revoke: session_one.lit("revoke").post(),
            account_delete: account.lit("delete").post(),
            root,
        }
    }

    /// Verifies that every declared endpoint is mounted on `router`.
    pub fn verify_mounted(&self, router: &Router) -> std::result::Result<(), UnmountedEndpoints> {
        self.root.verify_mounted(router)
    }
}
