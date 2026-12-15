//! Manage a profile, theme, password, and active sessions.

use super::*;

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ProfileForm {
    #[serde(default, deserialize_with = "deserialize_trimmed")]
    #[garde(length(min = 1, max = 80))]
    pub display_name: String,
}

flash_fields!(ProfileForm {
    display_name => DISPLAY_NAME,
});

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ChangePasswordForm {
    #[serde(default)]
    #[garde(length(min = 1, max = 200))]
    pub current_password: String,
    #[serde(default)]
    #[garde(length(min = 8, max = 200))]
    pub new_password: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 200))]
    pub confirm_password: String,
}

flash_fields!(ChangePasswordForm {} skip { current_password, new_password, confirm_password });

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct AppearanceForm {
    #[serde(default, deserialize_with = "deserialize_trimmed")]
    #[garde(custom(validate_theme_str))]
    pub theme: String,
}

flash_fields!(AppearanceForm {
    theme => THEME,
});

fn validate_theme_str(value: &str, _ctx: &()) -> garde::Result {
    value
        .parse::<Theme>()
        .map(|_| ())
        .map_err(garde::Error::new)
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct DeleteAccountForm {
    #[serde(default)]
    #[garde(length(min = 1, max = 200))]
    pub delete_current_password: String,
    #[serde(default, deserialize_with = "deserialize_checkbox")]
    #[garde(skip)]
    pub confirm_delete: bool,
}

flash_fields!(DeleteAccountForm {} skip { delete_current_password, confirm_delete });

struct SessionRowView {
    id: SessionParam,
    device_label: String,
    user_agent: String,
    created_at_label: String,
    expires_at_label: String,
    is_current: bool,
}

async fn load_active_sessions(
    db: &mut Db,
    account_id: AccountId,
    current_hash: &str,
    now: Timestamp,
) -> Result<Vec<SessionRowView>> {
    let mut raw_sessions =
        CadreSession::filter(CadreSession::fields().user_id().eq(account_id.to_string()))
            .exec(db)
            .await?;
    raw_sessions.retain(|s| s.revoked_at.is_none() && now < s.expires_at);
    raw_sessions.sort_by(|a, b| {
        let a_cur = constant_time_eq(&a.token_hash, current_hash);
        let b_cur = constant_time_eq(&b.token_hash, current_hash);
        b_cur
            .cmp(&a_cur)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    Ok(raw_sessions
        .into_iter()
        .map(|row| {
            let meta: SessionMeta = serde_json::from_str(&row.meta_json).unwrap_or_default();
            let is_current = constant_time_eq(&row.token_hash, current_hash);
            SessionRowView {
                id: SessionParam::from(row.id),
                device_label: if meta.device_label.is_empty() {
                    "Web browser".to_owned()
                } else {
                    meta.device_label
                },
                user_agent: meta.user_agent,
                created_at_label: format_utc(row.created_at),
                expires_at_label: format_utc(row.expires_at),
                is_current,
            }
        })
        .collect())
}

pub fn account_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
) -> BoxView<'_> {
    view! {
        let identity = auth.identity(cx)?;
        let account = identity.user().clone();
        let now = cadre::now_utc(cx)?;
        let current_hash = identity
            .session_token_hash()
            .map(token_hash_hex)
            .unwrap_or_default();
        let sessions = load_active_sessions(&mut db, account.id, &current_hash, now).await?;

        let flash = cx.flash();
        let header_csrf = identity.csrf_field()?;
        let profile_csrf = identity.csrf_field()?;
        let email_csrf = identity.csrf_field()?;
        let password_csrf = identity.csrf_field()?;
        let appearance_csrf = identity.csrf_field()?;
        let delete_csrf = identity.csrf_field()?;
        let csrf_token_str = identity.csrf_token()?.to_owned();

        let display_name_val = flash
            .old(ProfileForm::DISPLAY_NAME)
            .unwrap_or(account.display_name.as_str());
        let new_email_val = flash
            .old(ChangeEmailForm::NEW_EMAIL)
            .unwrap_or(account.email.as_str());
        let active_session_count = sessions.len();

        app_shell(
            title: "Account settings",
            active: ActiveNav::Account,
            account: account.clone(),
            routes: routes.clone(),
            csrf_field: header_csrf,
            <div class="space-y-8">
                <div class="flex flex-wrap items-center justify-between gap-3">
                    <div class="space-y-1">
                        <h1 class="text-2xl font-semibold tracking-tight text-foreground">
                            "Account settings"
                        </h1>
                        <p class="text-sm text-muted-foreground">
                            "Manage your personal profile, security credentials, active sessions, and appearance."
                        </p>
                    </div>
                    if account.is_verified() {
                        <a
                            href=(routes.dashboard.url_static())
                            class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))
                        >
                            "Back to dashboard"
                        </a>
                    } else {
                        <a
                            href=(routes.verify_email.url_static())
                            class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))
                        >
                            "Verify email"
                        </a>
                    }
                </div>

                (flash_region(cx, &flash))

                if !account.is_verified() {
                    <div class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-warning/40 bg-warning/10 px-4 py-3 text-sm">
                        <p class="text-foreground">
                            "Your email address (" <strong>(account.email.as_str())</strong> ") is not verified yet."
                        </p>
                        <a
                            href=(routes.verify_email.url_static())
                            class="font-medium text-foreground underline underline-offset-4"
                        >
                            "Open verification instructions"
                        </a>
                    </div>
                }

                // 1. Profile
                section_card(
                    id: "profile",
                    heading: "Profile",
                    description: "How your name appears in the application shell and account emails.",
                    <form (routes.account_profile.url_static().form_attrs()) class="max-w-md space-y-4">
                        (profile_csrf)
                        (form_field(
                            cx,
                            "account-display-name",
                            ProfileForm::DISPLAY_NAME,
                            "Display name",
                            "text",
                            display_name_val,
                            "name",
                            true,
                            None,
                            &flash,
                        ))
                        button(
                            variant: ButtonVariant::Primary,
                            size: ButtonSize::Md,
                            attrs: attributes! { type="submit" },
                            "Save profile"
                        )
                    </form>
                )

                // 2. Email address
                section_card(
                    id: "email",
                    heading: "Email address",
                    description: "Changing your email address requires your current password and resets verification until you confirm the new address.",
                    <div class="space-y-4">
                        <div class="flex flex-wrap items-center gap-2 text-sm">
                            <span class="text-muted-foreground">"Current address:"</span>
                            <span class="font-medium text-foreground">(account.email.as_str())</span>
                            if let Some(verified_at) = account.verified_at {
                                (badge(cx, "Verified", BadgeTone::Success))
                                <span class="text-xs tabular-nums text-muted-foreground">
                                    "on " (format_utc(verified_at))
                                </span>
                            } else {
                                (badge(cx, "Unverified", BadgeTone::Warning))
                            }
                        </div>
                        <form (routes.account_email.url_static().form_attrs()) class="max-w-md space-y-4">
                            (email_csrf)
                            (form_field(
                                cx,
                                "account-new-email",
                                ChangeEmailForm::NEW_EMAIL,
                                "New email address",
                                "email",
                                new_email_val,
                                "email",
                                true,
                                None,
                                &flash,
                            ))
                            (form_field(
                                cx,
                                "account-email-password",
                                "email_current_password",
                                "Current password",
                                "password",
                                "",
                                "current-password",
                                true,
                                None,
                                &flash,
                            ))
                            button(
                                variant: ButtonVariant::Outline,
                                size: ButtonSize::Md,
                                attrs: attributes! { type="submit" },
                                "Change email address"
                            )
                        </form>
                    </div>
                )

                // 3. Password
                section_card(
                    id: "password",
                    heading: "Password",
                    description: "Updating your password refreshes your current session cookie and signs out other active browsers.",
                    <form (routes.account_password.url_static().form_attrs()) class="max-w-md space-y-4">
                        (password_csrf)
                        (form_field(
                            cx,
                            "account-current-password",
                            "current_password",
                            "Current password",
                            "password",
                            "",
                            "current-password",
                            true,
                            None,
                            &flash,
                        ))
                        (form_field(
                            cx,
                            "account-new-password",
                            "new_password",
                            "New password",
                            "password",
                            "",
                            "new-password",
                            true,
                            Some("Use at least 8 characters."),
                            &flash,
                        ))
                        (form_field(
                            cx,
                            "account-confirm-password",
                            "confirm_password",
                            "Confirm new password",
                            "password",
                            "",
                            "new-password",
                            true,
                            None,
                            &flash,
                        ))
                        button(
                            variant: ButtonVariant::Outline,
                            size: ButtonSize::Md,
                            attrs: attributes! { type="submit" },
                            "Update password"
                        )
                    </form>
                )

                // 4. Active sessions
                section_card(
                    id: "sessions",
                    heading: "Active sessions",
                    description: "Review browsers currently signed in to your account and sign out any session you no longer recognize.",
                    <div class="space-y-3">
                        <p class="text-xs font-medium tabular-nums text-muted-foreground">
                            (format!(
                                "{active_session_count} active {}",
                                if active_session_count == 1 { "session" } else { "sessions" }
                            ))
                        </p>
                        <ul class="divide-y divide-border rounded-xl border border-border">
                            for session in sessions {
                                <li
                                    data-session-id=(session.id.to_string())
                                    data-current-session=(session.is_current.then_some("true"))
                                    class="flex flex-col gap-3 p-4 sm:flex-row sm:items-center sm:justify-between"
                                >
                                    <div class="min-w-0 space-y-1">
                                        <div class="flex flex-wrap items-center gap-2">
                                            <span class="text-sm font-medium text-foreground">
                                                (session.device_label)
                                            </span>
                                            if session.is_current {
                                                (badge(cx, "This session", BadgeTone::Primary))
                                            }
                                        </div>
                                        <p class="truncate text-xs text-muted-foreground" title=(session.user_agent.clone())>
                                            (session.user_agent)
                                        </p>
                                        <p class="text-xs tabular-nums text-muted-foreground">
                                            "Signed in " (session.created_at_label) " · Expires " (session.expires_at_label)
                                        </p>
                                    </div>
                                    if !session.is_current {
                                        let revoke_form = routes
                                            .account_session_revoke
                                            .url(session.id)?
                                            .form_attrs();
                                        <form (revoke_form) class="shrink-0">
                                            <input type="hidden" name="_csrf" value=(csrf_token_str.as_str())>
                                            button(
                                                variant: ButtonVariant::Outline,
                                                size: ButtonSize::Sm,
                                                attrs: attributes! { type="submit" },
                                                "End session"
                                            )
                                        </form>
                                    }
                                </li>
                            }
                        </ul>
                    </div>
                )

                // 5. Appearance
                section_card(
                    id: "appearance",
                    heading: "Appearance",
                    description: "Choose a theme preference that persists across sessions and browsers.",
                    <form (routes.account_appearance.url_static().form_attrs()) class="space-y-4">
                        (appearance_csrf)
                        <fieldset class="grid gap-3 sm:grid-cols-3">
                            <legend class="sr-only">"Theme preference"</legend>
                            for option in Theme::ALL {
                                let checked = account.theme == option;
                                let card_ring = if checked {
                                    "border-primary bg-surface-muted"
                                } else {
                                    "border-border bg-background hover:bg-surface-muted/60"
                                };
                                <label class=(format!(
                                    "flex cursor-pointer flex-col gap-1.5 rounded-xl border p-4 transition-colors {card_ring}"
                                ))>
                                    <span class="flex items-center justify-between gap-2">
                                        <span class="text-sm font-medium text-foreground">
                                            (option.label())
                                        </span>
                                        <input
                                            type="radio"
                                            name=(AppearanceForm::THEME)
                                            value=(option.as_str())
                                            checked=(checked)
                                            class="size-4 accent-primary"
                                        >
                                    </span>
                                    <span class="text-xs leading-relaxed text-muted-foreground">
                                        (option.description())
                                    </span>
                                </label>
                            }
                        </fieldset>
                        for err in flash.errors(AppearanceForm::THEME) {
                            <p data-flash-error=(AppearanceForm::THEME) role="alert" class="text-xs font-medium text-destructive">
                                (err)
                            </p>
                        }
                        button(
                            variant: ButtonVariant::Outline,
                            size: ButtonSize::Md,
                            attrs: attributes! { type="submit" },
                            "Save appearance"
                        )
                    </form>
                )

                // 6. Separate danger area
                <div class="pt-4">
                    section_card(
                        id: "danger-zone",
                        heading: "Danger area — Delete account",
                        description: "Permanently disable this account, revoke all active sessions, invalidate pending links, and clear your session cookie.",
                        danger: true,
                        <form (routes.account_delete.url_static().form_attrs()) class="max-w-md space-y-4">
                            (delete_csrf)
                            (form_field(
                                cx,
                                "account-delete-password",
                                "delete_current_password",
                                "Current password",
                                "password",
                                "",
                                "current-password",
                                true,
                                Some("Enter your current password to confirm account deletion."),
                                &flash,
                            ))
                            <div class="space-y-1">
                                <label class="flex items-start gap-2.5 text-sm text-foreground">
                                    <input
                                        type="checkbox"
                                        name="confirm_delete"
                                        value="true"
                                        required=(true)
                                        class="mt-0.5 size-4 rounded border-border accent-destructive"
                                    >
                                    <span>"I understand this permanently disables access to my account."</span>
                                </label>
                                for err in flash.errors("confirm_delete") {
                                    <p data-flash-error="confirm_delete" role="alert" class="text-xs font-medium text-destructive">
                                        (err)
                                    </p>
                                }
                            </div>
                            button(
                                variant: ButtonVariant::Destructive,
                                size: ButtonSize::Md,
                                attrs: attributes! { type="submit" },
                                "Delete account"
                            )
                        </form>
                    )
                </div>
            </div>
        )
    }
    .boxed()
}

pub async fn account_profile_submit(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
    form: FlashForm<ProfileForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.account.url_static(), invalid).await;
        }
    };

    let identity = auth.identity(cx)?;
    let account_id = identity.user().id;

    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let Some(mut account) = Account::filter(Account::fields().id().eq(account_id))
        .first()
        .exec(&mut tx)
        .await?
        .filter(Account::is_active)
    else {
        return Err(StarterError::ConcurrentAccountUpdate.into());
    };
    identity
        .authorize_in(&mut tx, ManageOwnAccount, &account)
        .await?;

    account
        .update()
        .display_name(input.display_name)
        .updated_at(now)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.account.url_static(),
        FlashPayload::message("Profile updated."),
    )
    .await
}

pub async fn account_password_submit(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
    form: FlashForm<ChangePasswordForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.account.url_static(), invalid).await;
        }
    };

    if input.new_password != input.confirm_password {
        return Flash::redirect_field_error(
            cx,
            routes.account.url_static(),
            &input,
            "confirm_password",
            "New passwords do not match.",
        )
        .await;
    }

    let identity = auth.identity(cx)?;
    let admitted = identity.user().clone();
    let current_hash = identity
        .session_token_hash()
        .map(token_hash_hex)
        .unwrap_or_default();

    let hasher = cx.password_hasher()?;
    let (outcome, _) = hasher
        .verify_and_upgrade(
            &input.current_password,
            Some(admitted.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let VerifyOutcome::Valid { .. } = outcome else {
        return Flash::redirect_field_error(
            cx,
            routes.account.url_static(),
            &input,
            "current_password",
            "Current password is incorrect.",
        )
        .await;
    };

    let new_password_hash = hasher
        .hash_password(&input.new_password)
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let session_meta = request_session_meta(cx);

    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let Some(mut account) = Account::filter(Account::fields().id().eq(admitted.id))
        .filter(Account::fields().password_hash().eq(admitted.password_hash))
        .first()
        .exec(&mut tx)
        .await?
        .filter(Account::is_active)
    else {
        return Err(StarterError::ConcurrentAccountUpdate.into());
    };
    identity
        .authorize_in(&mut tx, ManageOwnAccount, &account)
        .await?;

    account
        .update()
        .password_hash(new_password_hash.clone())
        .updated_at(now)
        .exec(&mut tx)
        .await?;

    let mut updated_account = account;
    updated_account.password_hash = new_password_hash;
    updated_account.updated_at = now;

    // Revoke all other sessions and invalidate pending password recovery links.
    revoke_other_sessions(&mut tx, updated_account.id, &current_hash, now).await?;
    invalidate_challenges_by_purpose(
        &mut tx,
        updated_account.id,
        ChallengePurpose::PasswordReset,
        now,
    )
    .await?;

    // `login_in_tx_with` atomically revokes the prior session cookie and creates a fresh session
    // bound to the updated `session_auth_hash()` in the same transaction.
    let cookie = auth
        .login_in_tx_with(
            cx,
            &mut tx,
            &updated_account,
            LoginOptions::with_meta(session_meta),
        )
        .await?;
    tx.commit_and(cookie).await?;

    Flash::put_redirect(
        cx,
        routes.account.url_static(),
        FlashPayload::message(
            "Password updated. Your current session was refreshed and any other sessions were ended.",
        ),
    )
    .await
}

pub async fn account_appearance_submit(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
    form: FlashForm<AppearanceForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.account.url_static(), invalid).await;
        }
    };

    let theme: Theme = input
        .theme
        .parse()
        .map_err(|msg: &str| Error::msg(msg.to_owned()))?;

    let identity = auth.identity(cx)?;
    let account_id = identity.user().id;

    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let Some(mut account) = Account::filter(Account::fields().id().eq(account_id))
        .first()
        .exec(&mut tx)
        .await?
        .filter(Account::is_active)
    else {
        return Err(StarterError::ConcurrentAccountUpdate.into());
    };
    identity
        .authorize_in(&mut tx, ManageOwnAccount, &account)
        .await?;

    account
        .update()
        .theme(theme)
        .updated_at(now)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.account.url_static(),
        FlashPayload::message(format!("Appearance set to {}.", theme.label())),
    )
    .await
}

pub async fn account_session_revoke(
    cx: &Cx,
    session_param: SessionParam,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let current_hash = identity
        .session_token_hash()
        .map(token_hash_hex)
        .unwrap_or_default();

    let mut tx = db.begin().await?;

    let Some(session) =
        CadreSession::filter(CadreSession::fields().id().eq(session_param.entry_id()))
            .first()
            .exec(&mut tx)
            .await?
    else {
        return Err(not_found().into());
    };

    let owned = OwnedSession { session };
    let grant = auth
        .write(cx, &mut tx, RevokeSessionAction.on(owned))
        .await?;
    let ended = revoke_session(grant, &current_hash).await?;
    tx.commit().await?;

    let message = if ended {
        "Session ended."
    } else {
        "That session had already ended."
    };
    Flash::put_redirect(
        cx,
        routes.account.url_static(),
        FlashPayload::message(message),
    )
    .await
}

async fn revoke_session(
    grant: cadre::Proof<'_, '_, RevokeSessionAction>,
    current_hash: &str,
) -> Result<bool> {
    let (tx, owned, account) = grant.into_parts();
    let now = tx.now_utc();
    if constant_time_eq(&owned.session.token_hash, current_hash) {
        return Err(StarterError::CannotRevokeCurrentSession.into());
    }

    let now_val = timestamp_bind_value(tx.capability().native_timestamp, now);
    let session_id_i64 = i64::try_from(owned.session.id.0)
        .map_err(|_| Error::msg("session ID exceeds SQLite signed i64 range"))?;
    let changed = exec_sql_with_placeholders(
        tx,
        "UPDATE cadre_sessions SET revoked_at = {1} \
         WHERE id = {2} AND user_id = {3} AND revoked_at IS NULL AND expires_at > {1}",
        [
            now_val,
            session_id_i64.into(),
            account.id.to_string().into(),
        ],
    )
    .await?;
    Ok(changed == 1)
}

pub async fn account_delete_submit(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
    form: FlashForm<DeleteAccountForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.account.url_static(), invalid).await;
        }
    };

    if !input.confirm_delete {
        return Flash::redirect_field_error(
            cx,
            routes.account.url_static(),
            &input,
            "confirm_delete",
            "Confirm that you want to permanently disable this account.",
        )
        .await;
    }

    let identity = auth.identity(cx)?;
    let admitted = identity.user().clone();

    let (outcome, _) = cx
        .password_hasher()?
        .verify_and_upgrade(
            &input.delete_current_password,
            Some(admitted.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let VerifyOutcome::Valid { .. } = outcome else {
        return Flash::redirect_field_error(
            cx,
            routes.account.url_static(),
            &input,
            "delete_current_password",
            "Current password is incorrect.",
        )
        .await;
    };

    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let Some(mut account) = Account::filter(Account::fields().id().eq(admitted.id))
        .filter(Account::fields().password_hash().eq(admitted.password_hash))
        .first()
        .exec(&mut tx)
        .await?
        .filter(Account::is_active)
    else {
        return Err(StarterError::ConcurrentAccountUpdate.into());
    };
    identity
        .authorize_in(&mut tx, ManageOwnAccount, &account)
        .await?;

    // Logout current session first so `logout_in` revokes the live row and yields the expired cookie.
    let cookie = identity.logout_in(&mut tx).await?;
    revoke_all_sessions(&mut tx, account.id, now).await?;
    invalidate_all_challenges(&mut tx, account.id, now).await?;

    let tombstone_email = format!("deleted-{}-{}@deleted.invalid", account.id, now.as_second());
    let tombstone_hash = format!("deleted:{}:{}", account.id, now.as_second());
    account
        .update()
        .email(tombstone_email)
        .display_name("Deleted account".to_owned())
        .password_hash(tombstone_hash)
        .verified_at(None)
        .deleted_at(Some(now))
        .updated_at(now)
        .exec(&mut tx)
        .await?;

    tx.commit_and(cookie).await?;

    Flash::put_redirect(
        cx,
        routes.home.url_static(),
        FlashPayload::message("Your account has been deleted and all sessions have been ended."),
    )
    .await
}
