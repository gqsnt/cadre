//! Request a password reset and consume a single-use link.

use super::*;

const GENERIC_RECOVERY_MESSAGE: &str = "If an active account matches that email address, we have queued a password reset link. Check your local mailbox.";

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ForgotPasswordForm {
    #[serde(default, deserialize_with = "deserialize_trimmed")]
    #[garde(email, length(max = 254))]
    pub email: String,
}

flash_fields!(ForgotPasswordForm {
    email => EMAIL,
});

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ResetPasswordForm {
    #[serde(default)]
    #[garde(length(min = 8, max = 200))]
    pub new_password: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 200))]
    pub confirm_password: String,
}

flash_fields!(ResetPasswordForm {} skip { new_password, confirm_password });

pub fn forgot_password_page(cx: &Cx, routes: AppRoutes, auth: Auth<StarterAuth>) -> BoxView<'_> {
    view! {
        let () = redirect_if_authenticated(cx, &routes, &auth)?;
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let email = flash.old(ForgotPasswordForm::EMAIL).unwrap_or_default();

        auth_panel(
            title: "Reset password",
            heading: "Recover your account",
            subtitle: "Enter your email address and we will queue a single-use reset link valid for 30 minutes.",
            theme: Theme::System,
            routes: routes.clone(),
            <div class="space-y-5">
                (flash_region(cx, &flash))

                <form (routes.forgot_password_submit.url_static().form_attrs()) class="space-y-4">
                    <input type="hidden" name="_csrf" value=(&csrf)>
                    (form_field(
                        cx,
                        "forgot-email",
                        ForgotPasswordForm::EMAIL,
                        "Email address",
                        "email",
                        email,
                        "email",
                        true,
                        None,
                        &flash,
                    ))
                    button(
                        variant: ButtonVariant::Primary,
                        size: ButtonSize::Md,
                        attrs: attributes! { type="submit" class="w-full" },
                        "Send recovery link"
                    )
                </form>

                <p class="border-t border-border pt-4 text-center text-sm text-muted-foreground">
                    <a
                        href=(routes.login.url_static())
                        class="font-medium text-foreground underline underline-offset-4 hover:text-primary"
                    >
                        "Back to sign in"
                    </a>
                </p>
            </div>
        )
    }
    .boxed()
}

pub async fn forgot_password_submit(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, mail, deliver_mail): (Db, Service<MailboxService>, Job<DeliverAccountMail>),
    form: FlashForm<ForgotPasswordForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.forgot_password.url_static(), invalid).await;
        }
    };

    let normalized_email = normalize_email(&input.email);
    let mut tx = db.begin().await?;
    if let Some(account) = Account::filter(Account::fields().email().eq(normalized_email.clone()))
        .first()
        .exec(&mut tx)
        .await?
        .filter(Account::is_active)
    {
        issue_challenge_and_enqueue_mail(
            &mut tx,
            &mail,
            &deliver_mail,
            account.id,
            &account.email,
            ChallengePurpose::PasswordReset,
        )
        .await?;
        tx.commit().await?;
    } else {
        drop(tx);
    }

    // Always return the same generic response regardless of whether the email exists.
    Flash::put_redirect(
        cx,
        routes.forgot_password.url_static(),
        FlashPayload::message(GENERIC_RECOVERY_MESSAGE),
    )
    .await
}

pub fn reset_password_page(
    cx: &Cx,
    token: ChallengeToken,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
) -> BoxView<'_> {
    view! {
        let () = redirect_if_authenticated(cx, &routes, &auth)?;
        let now = cadre::now_utc(cx)?;
        let usable = load_usable_challenge(&mut db, &token, ChallengePurpose::PasswordReset, now).await?;
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();

        if let Some((_challenge, account)) = usable {
            let submit_form = routes.reset_password_submit.url(token)?.form_attrs();
            auth_panel(
                title: "Choose new password",
                heading: "Set a new password",
                subtitle: "Updating your password signs out all existing sessions and invalidates pending recovery links.",
                theme: Theme::System,
                routes: routes.clone(),
                <div class="space-y-5">
                    (flash_region(cx, &flash))
                    <p class="rounded-lg border border-border bg-surface-muted px-3.5 py-2.5 text-xs text-muted-foreground">
                        "Account: " <strong class="font-medium text-foreground">(account.email)</strong>
                    </p>
                    <form (submit_form) class="space-y-4">
                        <input type="hidden" name="_csrf" value=(&csrf)>
                        (form_field(
                            cx,
                            "reset-new-password",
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
                            "reset-confirm-password",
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
                            variant: ButtonVariant::Primary,
                            size: ButtonSize::Md,
                            attrs: attributes! { type="submit" class="w-full" },
                            "Update password"
                        )
                    </form>
                    <p class="border-t border-border pt-4 text-center text-sm text-muted-foreground">
                        <a
                            href=(routes.login.url_static())
                            class="font-medium text-foreground underline underline-offset-4 hover:text-primary"
                        >
                            "Back to sign in"
                        </a>
                    </p>
                </div>
            )
        } else {
            auth_panel(
                title: "Reset link expired",
                heading: "This reset link is no longer valid",
                subtitle: "Password reset links expire after 30 minutes, work once, and are replaced when you request a newer link.",
                theme: Theme::System,
                routes: routes.clone(),
                <div class="space-y-5">
                    (status_banner(
                        cx,
                        "This recovery link is invalid, expired, or has already been used.",
                        true,
                    ))
                    <div class="flex flex-col gap-2.5">
                        <a
                            href=(routes.forgot_password.url_static())
                            class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))
                        >
                            "Request a new reset link"
                        </a>
                        <a
                            href=(routes.login.url_static())
                            class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))
                        >
                            "Back to sign in"
                        </a>
                    </div>
                </div>
            )
        }
    }
    .boxed()
}

pub async fn reset_password_submit(
    cx: &Cx,
    token: ChallengeToken,
    routes: AppRoutes,
    mut db: Db,
    form: FlashForm<ResetPasswordForm>,
) -> Result<SeeOther> {
    let reset_url = routes.reset_password.url(token.clone())?;
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, reset_url, invalid).await;
        }
    };

    if input.new_password != input.confirm_password {
        return Flash::redirect_field_error(
            cx,
            reset_url,
            &input,
            "confirm_password",
            "Passwords do not match.",
        )
        .await;
    }

    let new_password_hash = cx
        .password_hasher()?
        .hash_password(&input.new_password)
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;

    let mut tx = db.begin().await?;
    let now = tx.now_utc();

    let Some(challenge) =
        AuthChallenge::filter(AuthChallenge::fields().token_hash().eq(token.hash_hex()))
            .first()
            .exec(&mut tx)
            .await?
    else {
        drop(tx);
        return Flash::put_redirect(
            cx,
            routes.forgot_password.url_static(),
            FlashPayload::default().with_field_error(
                "_form",
                "That password reset link is invalid, expired, or has already been used.",
            ),
        )
        .await;
    };

    let Some(mut account) = Account::filter(Account::fields().id().eq(challenge.account_id))
        .first()
        .exec(&mut tx)
        .await?
    else {
        drop(tx);
        return Flash::put_redirect(
            cx,
            routes.forgot_password.url_static(),
            FlashPayload::default().with_field_error(
                "_form",
                "That password reset link is invalid, expired, or has already been used.",
            ),
        )
        .await;
    };

    if !challenge.is_usable_for(ChallengePurpose::PasswordReset, &account, now)
        || !consume_challenge_atomically(
            &mut tx,
            challenge.id,
            ChallengePurpose::PasswordReset,
            now,
        )
        .await?
    {
        drop(tx);
        return Flash::put_redirect(
            cx,
            routes.forgot_password.url_static(),
            FlashPayload::default().with_field_error(
                "_form",
                "That password reset link is invalid, expired, or has already been used.",
            ),
        )
        .await;
    }

    account
        .update()
        .password_hash(new_password_hash)
        .updated_at(now)
        .exec(&mut tx)
        .await?;

    invalidate_challenges_by_purpose(&mut tx, account.id, ChallengePurpose::PasswordReset, now)
        .await?;
    revoke_all_sessions(&mut tx, account.id, now).await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.login.url_static(),
        FlashPayload::message(
            "Your password has been reset and earlier sessions were ended. Sign in with your new password.",
        ),
    )
    .await
}
