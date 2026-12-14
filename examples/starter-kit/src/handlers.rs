//! HTTP handlers, validated PRG forms, and transactional account operations for Starter Kit.

use std::fmt;

use cadre::{
    FlashPayload,
    auth::{LoginOptions, PasswordHashError, VerifyOutcome, constant_time_eq, token_hash_hex},
    data::{CadreSession, ToastyErrorExt, timestamp_bind_value},
    exec_sql_with_placeholders,
    forms::FlashForm,
    guest_csrf_token,
    prelude::*,
};
use garde::Validate;
use http::header;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Deserializer, Serialize};
use toasty::Executor;
use topcoat::{
    router::{
        error::{SeeOther, not_found},
        request::headers,
        response::Response,
    },
    view::{BoxView, ViewExt, attributes, view},
};

use crate::{
    auth::{
        AccessVerifiedDashboard, ManageOwnAccount, RevokeSessionAction, SessionMeta, StarterAuth,
    },
    button::{ButtonSize, ButtonVariant, button, button_variants},
    mail::{DeliverAccountMail, MailboxService},
    models::{
        Account, AccountId, AuthChallenge, ChallengeId, ChallengePurpose, ChallengeToken,
        OwnedSession, SessionParam, Theme, generate_challenge_token, normalize_email,
    },
    routes::AppRoutes,
    ui::{
        ActiveNav, BadgeTone, app_shell, auth_panel, badge, empty_canvas_graphic, flash_region,
        form_field, public_shell, section_card, status_banner, welcome_art,
    },
};

mod account;
mod recovery;
mod sessions;
mod verification;

pub use account::*;
pub use recovery::*;
pub use sessions::*;
pub use verification::*;

/// Domain errors surfaced as Problem Details (rendered via `StarterHtmlErrorRenderer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StarterError {
    CannotRevokeCurrentSession,
    ConcurrentAccountUpdate,
}

impl fmt::Display for StarterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CannotRevokeCurrentSession => {
                f.write_str("Use Sign out to end your current session.")
            }
            Self::ConcurrentAccountUpdate => f.write_str(
                "Your account changed while this request was running. Please try again.",
            ),
        }
    }
}

impl std::error::Error for StarterError {}

impl IntoProblem for StarterError {
    fn into_problem(&self) -> Problem {
        match self {
            Self::CannotRevokeCurrentSession => Problem::conflict(
                "cannot_revoke_current_session",
                "Cannot revoke active session",
            )
            .with_detail("Use the Sign out button to end the session you are currently using."),
            Self::ConcurrentAccountUpdate => Problem::conflict(
                "concurrent_account_update",
                "Account state changed",
            )
            .with_detail(
                "Your account changed while this request was being processed. Please try again.",
            ),
        }
    }
}

fn deserialize_trimmed<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    Ok(raw.trim().to_owned())
}

fn deserialize_opt_trimmed<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()))
}

fn deserialize_checkbox<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(matches!(
        raw.as_deref().map(str::trim),
        Some("true" | "1" | "on" | "yes")
    ))
}

#[derive(Debug, Default, Deserialize, Serialize, Validate)]
pub struct DashboardQuery {
    #[serde(default)]
    #[garde(skip)]
    pub verified: Option<bool>,
}

fn request_session_meta(cx: &Cx) -> SessionMeta {
    let raw = headers(cx)
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    SessionMeta::from_user_agent(raw)
}

fn format_utc(ts: Timestamp) -> String {
    ts.strftime("%Y-%m-%d %H:%M UTC").to_string()
}

fn authenticated_landing(routes: &AppRoutes, account: &Account) -> RouteUrl<Get> {
    if account.is_verified() {
        routes.dashboard.url_static()
    } else {
        routes.verify_email.url_static()
    }
}

fn redirect_if_authenticated(cx: &Cx, routes: &AppRoutes, auth: &Auth<StarterAuth>) -> Result<()> {
    if let Some(identity) = auth.try_identity(cx)? {
        return Err(authenticated_landing(routes, identity.user())
            .see_other()
            .into());
    }
    Ok(())
}

fn redirect_if_verified(routes: &AppRoutes, account: &Account) -> Result<()> {
    if account.is_verified() {
        return Err(routes.dashboard.url_static().see_other().into());
    }
    Ok(())
}

async fn require_verified_dashboard(
    cx: &Cx,
    routes: &AppRoutes,
    identity: &Identity<'_, StarterAuth>,
    account: &Account,
) -> Result<()> {
    if identity
        .authorize_read(AccessVerifiedDashboard, account)
        .is_err()
    {
        let redirect = Flash::put_redirect(
            cx,
            routes.verify_email.url_static(),
            FlashPayload::message("Confirm your email address before opening the dashboard."),
        )
        .await?;
        return Err(redirect.into());
    }
    Ok(())
}

/// Invalidates older pending challenges of `purpose` and inserts a new hashed challenge row,
/// returning `(challenge_id, sealed_token)` ready to enqueue in the same primary transaction.
pub async fn create_challenge_in_tx(
    tx: &mut Tx<'_>,
    mail: &MailboxService,
    account_id: AccountId,
    normalized_email: &str,
    purpose: ChallengePurpose,
) -> Result<(ChallengeId, String)> {
    let now = tx.now_utc();
    invalidate_challenges_by_purpose(tx, account_id, purpose, now).await?;

    let token = generate_challenge_token()?;
    let expires_at = now
        .checked_add(purpose.ttl())
        .map_err(|err| Error::msg(format!("challenge expiry overflow: {err}")))?;

    let challenge = AuthChallenge::create()
        .account_id(account_id)
        .email(normalized_email.to_owned())
        .purpose(purpose)
        .token_hash(token.hash_hex())
        .expires_at(expires_at)
        .created_at(now)
        .exec(tx)
        .await?;

    let sealed_token = mail.seal_token(&token)?;
    Ok((challenge.id, sealed_token))
}

/// Invalidates older pending challenges of `purpose`, creates a new hashed challenge row,
/// and enqueues `DeliverAccountMail` with a sealed token inside the same primary transaction.
pub async fn issue_challenge_and_enqueue_mail(
    tx: &mut Tx<'_>,
    mail: &MailboxService,
    jobs: &Job<DeliverAccountMail>,
    account_id: AccountId,
    normalized_email: &str,
    purpose: ChallengePurpose,
) -> Result<ChallengeId> {
    let (challenge_id, sealed_token) =
        create_challenge_in_tx(tx, mail, account_id, normalized_email, purpose).await?;
    jobs.enqueue(
        tx,
        DeliverAccountMail {
            challenge_id,
            sealed_token,
        },
    )
    .await?;

    Ok(challenge_id)
}

async fn invalidate_challenges_by_purpose(
    tx: &mut Tx<'_>,
    account_id: AccountId,
    purpose: ChallengePurpose,
    now: Timestamp,
) -> Result<u64> {
    let now_val = timestamp_bind_value(tx.capability().native_timestamp, now);
    exec_sql_with_placeholders(
        tx,
        "UPDATE auth_challenges SET invalidated_at = {1} \
         WHERE account_id = {2} AND purpose = {3} AND consumed_at IS NULL AND invalidated_at IS NULL",
        [now_val, account_id.get().into(), purpose.sql_value().into()],
    )
    .await
}

async fn invalidate_all_challenges(
    tx: &mut Tx<'_>,
    account_id: AccountId,
    now: Timestamp,
) -> Result<u64> {
    let now_val = timestamp_bind_value(tx.capability().native_timestamp, now);
    exec_sql_with_placeholders(
        tx,
        "UPDATE auth_challenges SET invalidated_at = {1} \
         WHERE account_id = {2} AND consumed_at IS NULL AND invalidated_at IS NULL",
        [now_val, account_id.get().into()],
    )
    .await
}

async fn revoke_all_sessions(
    tx: &mut Tx<'_>,
    account_id: AccountId,
    now: Timestamp,
) -> Result<u64> {
    let now_val = timestamp_bind_value(tx.capability().native_timestamp, now);
    exec_sql_with_placeholders(
        tx,
        "UPDATE cadre_sessions SET revoked_at = {1} \
         WHERE user_id = {2} AND revoked_at IS NULL",
        [now_val, account_id.to_string().into()],
    )
    .await
}

async fn revoke_other_sessions(
    tx: &mut Tx<'_>,
    account_id: AccountId,
    keep_token_hash_hex: &str,
    now: Timestamp,
) -> Result<u64> {
    let now_val = timestamp_bind_value(tx.capability().native_timestamp, now);
    exec_sql_with_placeholders(
        tx,
        "UPDATE cadre_sessions SET revoked_at = {1} \
         WHERE user_id = {2} AND token_hash <> {3} AND revoked_at IS NULL",
        [
            now_val,
            account_id.to_string().into(),
            keep_token_hash_hex.to_owned().into(),
        ],
    )
    .await
}

async fn consume_challenge_atomically(
    tx: &mut Tx<'_>,
    challenge_id: ChallengeId,
    purpose: ChallengePurpose,
    now: Timestamp,
) -> Result<bool> {
    let now_val = timestamp_bind_value(tx.capability().native_timestamp, now);
    let changed = exec_sql_with_placeholders(
        tx,
        "UPDATE auth_challenges SET consumed_at = {1} \
         WHERE id = {2} AND purpose = {3} AND consumed_at IS NULL AND invalidated_at IS NULL AND expires_at > {1}",
        [now_val, challenge_id.get().into(), purpose.sql_value().into()],
    )
    .await?;
    Ok(changed == 1)
}

async fn load_usable_challenge(
    db: &mut Db,
    token: &ChallengeToken,
    expected_purpose: ChallengePurpose,
    now: Timestamp,
) -> Result<Option<(AuthChallenge, Account)>> {
    let Some(challenge) =
        AuthChallenge::filter(AuthChallenge::fields().token_hash().eq(token.hash_hex()))
            .first()
            .exec(db)
            .await?
    else {
        return Ok(None);
    };
    let Some(account) = Account::filter(Account::fields().id().eq(challenge.account_id))
        .first()
        .exec(db)
        .await?
    else {
        return Ok(None);
    };
    if !challenge.is_usable_for(expected_purpose, &account, now) {
        return Ok(None);
    }
    Ok(Some((challenge, account)))
}

pub fn home(cx: &Cx, routes: AppRoutes, auth: Auth<StarterAuth>) -> BoxView<'_> {
    view! {
        let identity = auth.try_identity(cx)?;
        let signed_in = identity.as_ref().map(|id| id.user().clone());
        let theme = signed_in.as_ref().map_or(Theme::System, |acc| acc.theme);
        let csrf_field = match &identity {
            Some(id) => Some(id.csrf_field()?),
            None => None,
        };
        let flash = cx.flash();

        public_shell(
            title: "Welcome",
            theme: theme,
            routes: routes.clone(),
            signed_in: signed_in.clone(),
            csrf_field: csrf_field,
            <div class="space-y-10">
                (flash_region(cx, &flash))

                <section class="welcome">
                    welcome_art()
                    <div class="welcome-copy">
                        <p class="text-xs font-semibold tracking-widest uppercase text-muted-foreground">"Cadre Starter"</p>
                        if let Some(person) = signed_in.as_ref() {
                            <h1>"Welcome back, " (person.display_name.as_str()) "."</h1>
                            <p>"Continue to your dashboard or update your account settings."</p>
                        } else {
                            <h1>"Welcome."</h1>
                            <p>"Create your account with an email address, or sign in to pick up where you left off."</p>
                        }
                    <div class="flex flex-wrap items-center gap-3 pt-1">
                        if let Some(account) = signed_in.as_ref() {
                            let dest = authenticated_landing(&routes, account);
                            let dest_label = if account.is_verified() {
                                "Open dashboard"
                            } else {
                                "Finish email verification"
                            };
                            <a
                                href=(dest)
                                class=(button_variants(ButtonVariant::Primary, ButtonSize::Lg))
                            >
                                (dest_label)
                            </a>
                            <a
                                href=(routes.account.url_static())
                                class=(button_variants(ButtonVariant::Outline, ButtonSize::Lg))
                            >
                                "Account settings"
                            </a>
                        } else {
                            <a
                                href=(routes.register.url_static())
                                class=(button_variants(ButtonVariant::Primary, ButtonSize::Lg))
                            >
                                "Create account"
                            </a>
                            <a
                                href=(routes.login.url_static())
                                class=(button_variants(ButtonVariant::Outline, ButtonSize::Lg))
                            >
                                "Sign in"
                            </a>
                        }
                    </div>
                    </div>
                </section>
            </div>
        )
    }
    .boxed()
}

pub fn dashboard_page(
    cx: &Cx,
    routes: AppRoutes,
    auth: Auth<StarterAuth>,
    ValidatedQuery(query): ValidatedQuery<DashboardQuery>,
) -> BoxView<'_> {
    view! {
        let identity = auth.identity(cx)?;
        let account = identity.user().clone();
        let () = require_verified_dashboard(cx, &routes, &identity, &account).await?;
        let flash = cx.flash();
        let csrf_field = identity.csrf_field()?;
        let verified_notice = query.verified == Some(true) && flash.message().is_none();

        app_shell(
            title: "Dashboard",
            active: ActiveNav::Dashboard,
            account: account.clone(),
            routes: routes.clone(),
            csrf_field: csrf_field,
            <div class="space-y-6">
                if verified_notice {
                    (status_banner(
                        cx,
                        "Your email address is verified. Welcome to your dashboard.",
                        false,
                    ))
                }
                (flash_region(cx, &flash))

                <div class="flex flex-wrap items-start justify-between gap-4">
                    <div class="space-y-1">
                        <h1 class="text-2xl font-semibold tracking-tight text-foreground">
                            "Welcome, " (account.display_name.as_str())
                        </h1>
                        <p class="text-sm text-muted-foreground">
                            "This is your dashboard."
                        </p>
                    </div>
                    (badge(cx, "Verified account", BadgeTone::Success))
                </div>

                <section
                    aria-labelledby="empty-dashboard-heading"
                    class="rounded-2xl border border-dashed border-border bg-card px-6 py-12 text-center shadow-xs sm:px-10"
                >
                    empty_canvas_graphic()
                    <h2
                        id="empty-dashboard-heading"
                        class="mt-5 text-lg font-semibold tracking-tight text-card-foreground"
                    >
                        "Your account is ready"
                    </h2>
                    <p class="mx-auto mt-2 max-w-md text-sm leading-relaxed text-muted-foreground">
                        "Update your profile, choose a theme or review your active sessions."
                    </p>
                    <div class="mt-6 flex flex-wrap items-center justify-center gap-3">
                        <a
                            href=(routes.account.url_static())
                            class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))
                        >
                            "Manage account & sessions"
                        </a>
                    </div>
                </section>
            </div>
        )
    }
    .boxed()
}
