//! Confirm an email address, resend a link, or correct the address.

use super::*;

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ChangeEmailForm {
    #[serde(default, deserialize_with = "deserialize_trimmed")]
    #[garde(email, length(max = 254))]
    pub new_email: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 200))]
    pub email_current_password: String,
}

flash_fields!(ChangeEmailForm {
    new_email => NEW_EMAIL,
} skip { email_current_password });

pub fn verify_confirm_page(
    cx: &Cx,
    token: ChallengeToken,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
) -> BoxView<'_> {
    view! {
        let now = cadre::now_utc(cx)?;
        let identity = auth.try_identity(cx)?;
        let theme = identity.as_ref().map_or(Theme::System, |id| id.user().theme);
        let usable = load_usable_challenge(&mut db, &token, ChallengePurpose::VerifyEmail, now).await?;
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();

        if let Some((challenge, _account)) = usable {
            let consume_form = routes.verify_consume.url(token)?.form_attrs();
            auth_panel(
                title: "Confirm email address",
                heading: "Confirm your email address",
                subtitle: "Confirming this link activates full access to your account dashboard.",
                theme: theme,
                routes: routes.clone(),
                <div class="space-y-5">
                    (flash_region(cx, &flash))
                    <div class="rounded-xl border border-border bg-surface-muted px-4 py-3 text-sm">
                        <p class="text-xs font-medium uppercase tracking-wider text-muted-foreground">
                            "Email to verify"
                        </p>
                        <p class="mt-1 font-medium text-foreground">(challenge.email)</p>
                    </div>
                    <form (consume_form)>
                        <input type="hidden" name="_csrf" value=(&csrf)>
                        button(
                            variant: ButtonVariant::Primary,
                            size: ButtonSize::Md,
                            attrs: attributes! { type="submit" class="w-full" },
                            "Confirm email address"
                        )
                    </form>
                    <p class="border-t border-border pt-4 text-center text-xs text-muted-foreground">
                        "Opening this page did not change your account yet. Select Confirm to complete verification."
                    </p>
                </div>
            )
        } else {
            let back_url = if let Some(id) = identity {
                authenticated_landing(&routes, id.user())
            } else {
                routes.login.url_static()
            };
            let back_label = if back_url == routes.verify_email.url_static() {
                "Request a fresh verification link"
            } else if back_url == routes.dashboard.url_static() {
                "Go to dashboard"
            } else {
                "Back to sign in"
            };
            auth_panel(
                title: "Verification link expired",
                heading: "This verification link is no longer valid",
                subtitle: "Verification links expire after 24 hours, work once, and are invalidated if a newer link is requested or your email changes.",
                theme: theme,
                routes: routes.clone(),
                <div class="space-y-5">
                    (status_banner(
                        cx,
                        "This verification link is invalid, expired, or has already been used.",
                        true,
                    ))
                    <a
                        href=(back_url)
                        class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))
                    >
                        (back_label.to_owned())
                    </a>
                </div>
            )
        }
    }
    .boxed()
}

pub async fn verify_consume(
    cx: &Cx,
    token: ChallengeToken,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let now = tx.now_utc();

    let Some(challenge) =
        AuthChallenge::filter(AuthChallenge::fields().token_hash().eq(token.hash_hex()))
            .first()
            .exec(&mut tx)
            .await?
    else {
        drop(tx);
        return Ok(routes.verify_confirm.url(token)?.see_other());
    };

    let Some(mut account) = Account::filter(Account::fields().id().eq(challenge.account_id))
        .first()
        .exec(&mut tx)
        .await?
    else {
        drop(tx);
        return Ok(routes.verify_confirm.url(token)?.see_other());
    };

    if !challenge.is_usable_for(ChallengePurpose::VerifyEmail, &account, now)
        || !consume_challenge_atomically(&mut tx, challenge.id, ChallengePurpose::VerifyEmail, now)
            .await?
    {
        drop(tx);
        return Ok(routes.verify_confirm.url(token)?.see_other());
    }

    account
        .update()
        .verified_at(Some(now))
        .updated_at(now)
        .exec(&mut tx)
        .await?;

    invalidate_challenges_by_purpose(&mut tx, account.id, ChallengePurpose::VerifyEmail, now)
        .await?;

    tx.commit().await?;

    // If the browser already carries a session cookie, send it straight to the verified dashboard;
    // otherwise send the guest to sign in with a consume-once flash notice.
    if auth.raw_session_cookies(cx)?.next().is_some() {
        let dest = routes.dashboard.url_static().with_query(&DashboardQuery {
            verified: Some(true),
        })?;
        Ok(dest.see_other())
    } else {
        Flash::put_redirect(
            cx,
            routes.login.url_static(),
            FlashPayload::message(
                "Your email address is verified. Sign in to open your dashboard.",
            ),
        )
        .await
    }
}

pub fn verify_email_page(
    cx: &Cx,
    routes: AppRoutes,
    (auth, mail): (Auth<StarterAuth>, Service<MailboxService>),
) -> BoxView<'_> {
    view! {
        let identity = auth.identity(cx)?;
        let account = identity.user().clone();
        let () = redirect_if_verified(&routes, &account)?;
        let flash = cx.flash();
        let header_csrf = identity.csrf_field()?;
        let resend_csrf = identity.csrf_field()?;
        let email_csrf = identity.csrf_field()?;
        let new_email = flash
            .old(ChangeEmailForm::NEW_EMAIL)
            .unwrap_or(account.email.as_str());
        let mailbox_hint = mail
            .mailbox_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "starter_kit_mailbox.jsonl".to_owned());

        app_shell(
            title: "Verify your email",
            active: ActiveNav::VerifyEmail,
            account: account.clone(),
            routes: routes.clone(),
            csrf_field: header_csrf,
            <div class="mx-auto max-w-2xl space-y-6">
                <div class="flex flex-wrap items-center justify-between gap-3">
                    <div class="space-y-1">
                        <h1 class="text-2xl font-semibold tracking-tight text-foreground">
                            "Confirm your email address"
                        </h1>
                        <p class="text-sm text-muted-foreground">
                            "Verify " <strong class="font-medium text-foreground">(account.email.as_str())</strong> " before opening your dashboard."
                        </p>
                    </div>
                    (badge(cx, "Verification pending", BadgeTone::Warning))
                </div>

                (flash_region(cx, &flash))

                section_card(
                    id: "verify-instructions",
                    heading: "Check your local mailbox",
                    description: "A single-use verification link (valid for 24 hours) was queued for your address.",
                    <div class="space-y-4">
                        <div class="rounded-xl border border-border bg-surface-muted p-4 text-xs leading-relaxed text-muted-foreground">
                            <p class="font-medium text-foreground">"Local development delivery"</p>
                            <p class="mt-1">
                                "Run "
                                <code class="rounded bg-background px-1.5 py-0.5 font-mono text-foreground [overflow-wrap:anywhere]">
                                    (format!("cargo run --offline -p starter-kit --bin starter-kit-mailbox -- --path {mailbox_hint} --latest --links"))
                                </code>
                                " or inspect "
                                <code class="rounded bg-background px-1.5 py-0.5 font-mono text-foreground [overflow-wrap:anywhere]">
                                    (mailbox_hint)
                                </code>
                                " to open your verification link."
                            </p>
                        </div>

                        <form (routes.verify_email_resend.url_static().form_attrs())>
                            (resend_csrf)
                            button(
                                variant: ButtonVariant::Primary,
                                size: ButtonSize::Md,
                                attrs: attributes! { type="submit" },
                                "Resend verification email"
                            )
                        </form>
                    </div>
                )

                section_card(
                    id: "correct-email",
                    heading: "Need to correct your email address?",
                    description: "Updating your address invalidates earlier links and queues a fresh verification message.",
                    <form (routes.verify_email_update.url_static().form_attrs()) class="space-y-4">
                        (email_csrf)
                        (form_field(
                            cx,
                            "verify-new-email",
                            ChangeEmailForm::NEW_EMAIL,
                            "Email address",
                            "email",
                            new_email,
                            "email",
                            true,
                            None,
                            &flash,
                        ))
                        (form_field(
                            cx,
                            "verify-current-password",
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
                            "Update email and send link"
                        )
                    </form>
                )
            </div>
        )
    }
    .boxed()
}

pub async fn verify_email_resend(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, mail, deliver_mail, auth): (
        Db,
        Service<MailboxService>,
        Job<DeliverAccountMail>,
        Auth<StarterAuth>,
    ),
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let account_id = identity.user().id;

    let mut tx = db.begin().await?;
    let Some(account) = Account::filter(Account::fields().id().eq(account_id))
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

    if account.is_verified() {
        drop(tx);
        return Flash::put_redirect(
            cx,
            routes.dashboard.url_static(),
            FlashPayload::message("Your email address is already verified."),
        )
        .await;
    }

    issue_challenge_and_enqueue_mail(
        &mut tx,
        &mail,
        &deliver_mail,
        account.id,
        &account.email,
        ChallengePurpose::VerifyEmail,
    )
    .await?;
    tx.commit().await?;

    Flash::put_redirect(
        cx,
        routes.verify_email.url_static(),
        FlashPayload::message(
            "A fresh verification link has been queued. Earlier verification links are now invalid.",
        ),
    )
    .await
}

pub async fn verify_email_update(
    cx: &Cx,
    routes: AppRoutes,
    deps: (
        Db,
        Service<MailboxService>,
        Job<DeliverAccountMail>,
        Auth<StarterAuth>,
    ),
    form: FlashForm<ChangeEmailForm>,
) -> Result<SeeOther> {
    update_email_impl(
        cx,
        routes.verify_email.url_static(),
        routes.verify_email.url_static(),
        deps,
        form,
    )
    .await
}

pub async fn account_email_submit(
    cx: &Cx,
    routes: AppRoutes,
    deps: (
        Db,
        Service<MailboxService>,
        Job<DeliverAccountMail>,
        Auth<StarterAuth>,
    ),
    form: FlashForm<ChangeEmailForm>,
) -> Result<SeeOther> {
    update_email_impl(
        cx,
        routes.account.url_static(),
        routes.verify_email.url_static(),
        deps,
        form,
    )
    .await
}

async fn update_email_impl(
    cx: &Cx,
    error_redirect: RouteUrl<Get>,
    success_redirect: RouteUrl<Get>,
    (mut db, mail, deliver_mail, auth): (
        Db,
        Service<MailboxService>,
        Job<DeliverAccountMail>,
        Auth<StarterAuth>,
    ),
    form: FlashForm<ChangeEmailForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, error_redirect, invalid).await;
        }
    };

    let identity = auth.identity(cx)?;
    let admitted = identity.user().clone();
    let normalized_new_email = normalize_email(&input.new_email);

    let (outcome, _) = cx
        .password_hasher()?
        .verify_and_upgrade(
            &input.email_current_password,
            Some(admitted.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let VerifyOutcome::Valid { .. } = outcome else {
        return Flash::redirect_field_error(
            cx,
            error_redirect,
            &input,
            "email_current_password",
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

    if account.email == normalized_new_email {
        drop(tx);
        return Flash::put_redirect(
            cx,
            error_redirect,
            FlashPayload::message("That is already your current email address."),
        )
        .await;
    }

    let update_res = account
        .update()
        .email(normalized_new_email.clone())
        .verified_at(None)
        .updated_at(now)
        .exec(&mut tx)
        .await;
    if let Err(err) = update_res {
        drop(tx);
        if err.is_unique_violation() {
            return Flash::redirect_field_error(
                cx,
                error_redirect,
                &input,
                ChangeEmailForm::NEW_EMAIL,
                "That email address is already in use.",
            )
            .await;
        }
        return Err(err.into());
    }

    // Invalidate pending verification and recovery links tied to the previous address.
    invalidate_all_challenges(&mut tx, account.id, now).await?;
    issue_challenge_and_enqueue_mail(
        &mut tx,
        &mail,
        &deliver_mail,
        account.id,
        &normalized_new_email,
        ChallengePurpose::VerifyEmail,
    )
    .await?;

    tx.commit().await?;

    Flash::put_redirect(
        cx,
        success_redirect,
        FlashPayload::message(
            "Email address updated. Confirm your new address from your local mailbox to re-verify your account.",
        ),
    )
    .await
}
