//! Register, sign in, and end a browser session.

use super::*;

#[derive(Debug, Default, Deserialize, Serialize, Validate)]
pub struct LoginQuery {
    #[serde(default, deserialize_with = "deserialize_opt_trimmed")]
    #[garde(length(max = 512))]
    pub next: Option<String>,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RegisterForm {
    #[serde(default, deserialize_with = "deserialize_trimmed")]
    #[garde(length(min = 1, max = 80))]
    pub display_name: String,
    #[serde(default, deserialize_with = "deserialize_trimmed")]
    #[garde(email, length(max = 254))]
    pub email: String,
    #[serde(default)]
    #[garde(length(min = 8, max = 200))]
    pub password: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 200))]
    pub confirm_password: String,
}

flash_fields!(RegisterForm {
    display_name => DISPLAY_NAME,
    email => EMAIL,
} skip { password, confirm_password });

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct LoginForm {
    #[serde(default, deserialize_with = "deserialize_trimmed")]
    #[garde(email, length(max = 254))]
    pub email: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 200))]
    pub password: String,
    #[serde(default, deserialize_with = "deserialize_checkbox")]
    #[garde(skip)]
    pub remember_me: bool,
    #[serde(default, deserialize_with = "deserialize_opt_trimmed")]
    #[garde(length(max = 512))]
    pub next: Option<String>,
}

flash_fields!(LoginForm {
    email => EMAIL,
    remember_me => REMEMBER_ME = remember_me.then(|| "true".to_owned()),
    next => NEXT = next.clone(),
} skip { password });

pub fn register_page(cx: &Cx, routes: AppRoutes, auth: Auth<StarterAuth>) -> BoxView<'_> {
    view! {
        let () = redirect_if_authenticated(cx, &routes, &auth)?;
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let display_name = flash.old(RegisterForm::DISPLAY_NAME).unwrap_or_default();
        let email = flash.old(RegisterForm::EMAIL).unwrap_or_default();

        auth_panel(
            title: "Create account",
            heading: "Create your account",
            subtitle: "We’ll send a confirmation link to your email address.",
            theme: Theme::System,
            routes: routes.clone(),
            <div class="space-y-5">
                (flash_region(cx, &flash))

                <form (routes.register_submit.url_static().form_attrs()) class="space-y-4">
                    <input type="hidden" name="_csrf" value=(&csrf)>
                    (form_field(
                        cx,
                        "register-display-name",
                        RegisterForm::DISPLAY_NAME,
                        "Display name",
                        "text",
                        display_name,
                        "name",
                        true,
                        None,
                        &flash,
                    ))
                    (form_field(
                        cx,
                        "register-email",
                        RegisterForm::EMAIL,
                        "Email address",
                        "email",
                        email,
                        "email",
                        true,
                        None,
                        &flash,
                    ))
                    (form_field(
                        cx,
                        "register-password",
                        "password",
                        "Password",
                        "password",
                        "",
                        "new-password",
                        true,
                        Some("Use at least 8 characters."),
                        &flash,
                    ))
                    (form_field(
                        cx,
                        "register-confirm-password",
                        "confirm_password",
                        "Confirm password",
                        "password",
                        "",
                        "new-password",
                        true,
                        None,
                        &flash,
                    ))
                    <div class="pt-1">
                        button(
                            variant: ButtonVariant::Primary,
                            size: ButtonSize::Md,
                            attrs: attributes! { type="submit" class="w-full" },
                            "Create account"
                        )
                    </div>
                </form>

                <p class="border-t border-border pt-4 text-center text-sm text-muted-foreground">
                    "Already have an account? "
                    <a
                        href=(routes.login.url_static())
                        class="font-medium text-foreground underline underline-offset-4 hover:text-primary"
                    >
                        "Sign in"
                    </a>
                </p>
            </div>
        )
    }
    .boxed()
}

pub async fn register_submit(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, mail, deliver_mail, auth): (
        Db,
        Service<MailboxService>,
        Job<DeliverAccountMail>,
        Auth<StarterAuth>,
    ),
    form: FlashForm<RegisterForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.register.url_static(), invalid).await;
        }
    };

    if input.password != input.confirm_password {
        return Flash::redirect_field_error(
            cx,
            routes.register.url_static(),
            &input,
            "confirm_password",
            "Passwords do not match.",
        )
        .await;
    }

    let normalized_email = normalize_email(&input.email);
    let password_hash = cx
        .password_hasher()?
        .hash_password(&input.password)
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let session_meta = request_session_meta(cx);

    let mut tx = db.begin().await?;
    let now = tx.now_utc();

    let account = match Account::create()
        .email(normalized_email.clone())
        .display_name(input.display_name.clone())
        .password_hash(password_hash)
        .verified_at(None)
        .theme(Theme::System)
        .deleted_at(None)
        .created_at(now)
        .updated_at(now)
        .exec(&mut tx)
        .await
    {
        Ok(acc) => acc,
        Err(err) if err.is_unique_violation() => {
            drop(tx);
            return Flash::redirect_field_error(
                cx,
                routes.register.url_static(),
                &input,
                RegisterForm::EMAIL,
                "An account with this email address already exists.",
            )
            .await;
        }
        Err(err) => return Err(err.into()),
    };

    issue_challenge_and_enqueue_mail(
        &mut tx,
        &mail,
        &deliver_mail,
        account.id,
        &normalized_email,
        ChallengePurpose::VerifyEmail,
    )
    .await?;

    let cookie = auth
        .login_in_tx_with(cx, &mut tx, &account, LoginOptions::with_meta(session_meta))
        .await?;

    tx.commit_and(cookie).await?;

    Flash::put_redirect(
        cx,
        routes.verify_email.url_static(),
        FlashPayload::message(
            "Account created. Open the verification message in your local mailbox to confirm your email address.",
        ),
    )
    .await
}

pub fn login_page(
    cx: &Cx,
    routes: AppRoutes,
    auth: Auth<StarterAuth>,
    ValidatedQuery(query): ValidatedQuery<LoginQuery>,
) -> BoxView<'_> {
    view! {
        let () = redirect_if_authenticated(cx, &routes, &auth)?;
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let email = flash.old(LoginForm::EMAIL).unwrap_or_default();
        let remember_checked = flash.old(LoginForm::REMEMBER_ME).is_some();
        let next_value = flash
            .old(LoginForm::NEXT)
            .map(str::to_owned)
            .or_else(|| {
                query
                    .next
                    .as_deref()
                    .and_then(|candidate| SafeRedirect::parse(candidate, cadre::public_origin(cx)))
                    .map(|safe| safe.as_str().to_owned())
            });

        auth_panel(
            title: "Sign in",
            heading: "Sign in to Starter",
            subtitle: "Enter your email address and password to continue.",
            theme: Theme::System,
            routes: routes.clone(),
            <div class="space-y-5">
                (flash_region(cx, &flash))

                <form (routes.login_submit.url_static().form_attrs()) class="space-y-4">
                    <input type="hidden" name="_csrf" value=(&csrf)>
                    if let Some(next) = next_value {
                        <input type="hidden" name=(LoginForm::NEXT) value=(next)>
                    }
                    (form_field(
                        cx,
                        "login-email",
                        LoginForm::EMAIL,
                        "Email address",
                        "email",
                        email,
                        "email",
                        true,
                        None,
                        &flash,
                    ))
                    <div class="space-y-1.5">
                        <div class="flex items-center justify-between gap-2">
                            <label for="login-password" class="block text-sm font-medium text-foreground">
                                "Password"
                            </label>
                            <a
                                href=(routes.forgot_password.url_static())
                                class="text-xs font-medium text-muted-foreground underline-offset-4 hover:text-foreground hover:underline"
                            >
                                "Forgot password?"
                            </a>
                        </div>
                        <input
                            id="login-password"
                            name="password"
                            type="password"
                            autocomplete="current-password"
                            required=(true)
                            class="block h-10 w-full rounded-lg border border-border bg-background px-3 text-sm text-foreground transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-background"
                        >
                        for err in flash.errors("password") {
                            <p data-flash-error="password" role="alert" class="text-xs font-medium text-destructive">
                                (err)
                            </p>
                        }
                    </div>
                    <label class="flex items-center gap-2.5 text-sm text-muted-foreground">
                        <input
                            type="checkbox"
                            name=(LoginForm::REMEMBER_ME)
                            value="true"
                            checked=(remember_checked)
                            class="size-4 rounded border-border accent-primary"
                        >
                        <span>"Keep this browser signed in for 30 days"</span>
                    </label>
                    <div class="pt-1">
                        button(
                            variant: ButtonVariant::Primary,
                            size: ButtonSize::Md,
                            attrs: attributes! { type="submit" class="w-full" },
                            "Sign in"
                        )
                    </div>
                </form>

                <div class="space-y-3 border-t border-border pt-4 text-center text-sm text-muted-foreground">
                    <p>
                        "New here? "
                        <a
                            href=(routes.register.url_static())
                            class="font-medium text-foreground underline underline-offset-4 hover:text-primary"
                        >
                            "Create an account"
                        </a>
                    </p>
                    <form (routes.session_reset.url_static().form_attrs())>
                        <button
                            type="submit"
                            class="text-xs text-muted-foreground underline-offset-4 hover:text-foreground hover:underline"
                        >
                            "Clear a stale session cookie"
                        </button>
                    </form>
                </div>
            </div>
        )
    }
    .boxed()
}

pub async fn login_submit(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
    form: FlashForm<LoginForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.login.url_static(), invalid).await;
        }
    };

    let normalized_email = normalize_email(&input.email);
    let account = Account::filter(Account::fields().email().eq(normalized_email))
        .first()
        .exec(&mut db)
        .await?
        .filter(Account::is_active);

    let hasher = cx.password_hasher()?;
    let (outcome, upgraded_hash) = hasher
        .verify_and_upgrade(
            &input.password,
            account.as_ref().map(|acc| acc.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;

    let (VerifyOutcome::Valid { .. }, Some(verified_account)) = (outcome, account) else {
        return Flash::redirect_field_error(
            cx,
            routes.login.url_static(),
            &input,
            LoginForm::EMAIL,
            "Invalid email address or password.",
        )
        .await;
    };

    let session_meta = request_session_meta(cx);
    let mut tx = db.begin().await?;
    let now = tx.now_utc();

    let Some(mut live_account) = Account::filter(Account::fields().id().eq(verified_account.id))
        .filter(
            Account::fields()
                .password_hash()
                .eq(verified_account.password_hash),
        )
        .first()
        .exec(&mut tx)
        .await?
        .filter(Account::is_active)
    else {
        drop(tx);
        return Flash::redirect_field_error(
            cx,
            routes.login.url_static(),
            &input,
            LoginForm::EMAIL,
            "Invalid email address or password.",
        )
        .await;
    };

    if let Some(hash) = upgraded_hash {
        live_account
            .update()
            .password_hash(hash)
            .updated_at(now)
            .exec(&mut tx)
            .await?;
    }

    let mut options = LoginOptions::with_meta(session_meta);
    if input.remember_me {
        options = options.with_ttl(SignedDuration::from_hours(24 * 30));
    }
    let cookie = auth
        .login_in_tx_with(cx, &mut tx, &live_account, options)
        .await?;
    tx.commit_and(cookie).await?;

    if !live_account.is_verified() {
        return Flash::put_redirect(
            cx,
            routes.verify_email.url_static(),
            FlashPayload::message("Signed in. Confirm your email address to open the dashboard."),
        )
        .await;
    }

    let fallback = routes.dashboard.url_static();
    let safe = cx.safe_redirect(input.next.as_deref(), &fallback);
    if safe.as_str() == fallback.as_str() {
        Flash::put_redirect(cx, fallback, FlashPayload::message("Welcome back.")).await
    } else {
        Ok(safe.into_see_other())
    }
}

pub async fn session_reset(
    cx: &Cx,
    routes: AppRoutes,
    auth: Auth<StarterAuth>,
) -> Result<Response> {
    auth.clear_stale_session_response(cx, routes.login.url_static())
        .await
}

pub async fn logout(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<StarterAuth>),
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let mut tx = db.begin().await?;
    let cookie = identity.logout_in(&mut tx).await?;
    tx.commit_and(cookie).await?;

    Flash::put_redirect(
        cx,
        routes.home.url_static(),
        FlashPayload::message("You have been signed out."),
    )
    .await
}
