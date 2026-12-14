//! Authentication handlers: signup, login, stale session reset, and POST logout.

use cadre::{
    FlashPayload,
    auth::{LoginOptions, PasswordHashError, VerifyOutcome},
    data::ToastyErrorExt,
    guest_csrf_token,
    prelude::*,
};
use jiff::SignedDuration;
use topcoat::{
    router::{error::SeeOther, response::Response},
    view::{BoxView, ViewExt, attributes, view},
};

use crate::{
    auth::{GazetteAuth, SessionMeta},
    button::{ButtonSize, ButtonVariant, button},
    editorial::{is_valid_slug, slugify},
    error::GazetteError,
    handlers::{LoginForm, SignupForm, request_user_agent},
    models::{User, UserRole},
    routes::AppRoutes,
    views::{PageHead, flash_field_errors, page_shell},
};

pub fn login_page(cx: &Cx, routes: AppRoutes) -> BoxView<'_> {
    view! {
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let login_attrs = routes.login_submit.url_static().form_attrs();
        let reset_attrs = routes.session_reset.url_static().form_attrs();
        let signup_href = routes.signup.url_static();
        let old_email = flash.old(LoginForm::EMAIL).unwrap_or_default();

        let content = view! {
            <div class="mx-auto max-w-md space-y-6">
                <div class="border border-border bg-card p-6 sm:p-8 shadow-xs">
                    <p class="font-mono text-xs uppercase tracking-widest text-primary">"Subscriber & Staff Access"</p>
                    <h1 class="mt-1 font-serif text-3xl font-bold text-foreground">"Sign in"</h1>
                    <p class="mt-2 text-sm text-muted-foreground">
                        "Sign in to manage saved stories, join the reader discussion, or enter the editorial desk."
                    </p>

                    <form (login_attrs) class="mt-6 space-y-4">
                        <input type="hidden" name="_csrf" value=(&csrf) />
                        <div>
                            <label for="login-email" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                "Email"
                            </label>
                            <input
                                id="login-email"
                                type="email"
                                name=(LoginForm::EMAIL)
                                value=(old_email)
                                required=(true)
                                autocomplete="email"
                                class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm"
                            />
                            (flash_field_errors(cx, &flash, LoginForm::EMAIL))
                        </div>
                        <div>
                            <label for="login-password" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                                "Password"
                            </label>
                            <input
                                id="login-password"
                                type="password"
                                name="password"
                                required=(true)
                                autocomplete="current-password"
                                class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm"
                            />
                            (flash_field_errors(cx, &flash, "password"))
                        </div>
                        <label class="flex items-center gap-2 text-sm text-muted-foreground">
                            <input type="checkbox" name="remember_me" value="true" class="rounded border-border" />
                            "Keep me signed in for 30 days"
                        </label>
                        <div class="pt-2">
                            button(
                                variant: ButtonVariant::Primary,
                                size: ButtonSize::Md,
                                attrs: attributes! { type="submit" class="w-full" },
                                "Sign in"
                            )
                        </div>
                    </form>

                    <div class="mt-6 pt-5 border-t border-border flex items-center justify-between text-sm">
                        <span class="text-muted-foreground">"New to The Gazette?"</span>
                        <a href=(signup_href) class="font-medium text-primary hover:underline">
                            "Create a reader account"
                        </a>
                    </div>
                </div>

                <div class="rounded-md border border-border/70 bg-card/50 p-4 flex items-center justify-between gap-3 text-xs text-muted-foreground">
                    <span>"Having trouble with an expired cookie?"</span>
                    <form (reset_attrs)>
                        <button type="submit" class="underline hover:text-foreground cursor-pointer">
                            "Clear stale session"
                        </button>
                    </form>
                </div>
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("Sign in"), None, flash.message(), content))
    }
    .boxed()
}

pub fn signup_page(cx: &Cx, routes: AppRoutes) -> BoxView<'_> {
    view! {
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let signup_attrs = routes.signup_submit.url_static().form_attrs();
        let login_href = routes.login.url_static();
        let old_name = flash.old(SignupForm::NAME).unwrap_or_default();
        let old_email = flash.old(SignupForm::EMAIL).unwrap_or_default();
        let old_bio = flash.old(SignupForm::BIO).unwrap_or_default();

        let content = view! {
            <div class="mx-auto max-w-md border border-border bg-card p-6 sm:p-8 shadow-xs">
                <p class="font-mono text-xs uppercase tracking-widest text-primary">"Reader Registration"</p>
                <h1 class="mt-1 font-serif text-3xl font-bold text-foreground">"Create an account"</h1>
                <p class="mt-2 text-sm text-muted-foreground">
                    "Bookmark stories to read later and contribute thoughtful comments on published editions."
                </p>

                <form (signup_attrs) class="mt-6 space-y-4">
                    <input type="hidden" name="_csrf" value=(&csrf) />
                    <div>
                        <label for="signup-name" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                            "Full name"
                        </label>
                        <input
                            id="signup-name"
                            type="text"
                            name=(SignupForm::NAME)
                            value=(old_name)
                            required=(true)
                            maxlength="120"
                            class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm"
                        />
                        (flash_field_errors(cx, &flash, SignupForm::NAME))
                    </div>
                    <div>
                        <label for="signup-email" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                            "Email"
                        </label>
                        <input
                            id="signup-email"
                            type="email"
                            name=(SignupForm::EMAIL)
                            value=(old_email)
                            required=(true)
                            autocomplete="email"
                            class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm"
                        />
                        (flash_field_errors(cx, &flash, SignupForm::EMAIL))
                    </div>
                    <div>
                        <label for="signup-password" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                            "Password (at least 8 characters)"
                        </label>
                        <input
                            id="signup-password"
                            type="password"
                            name="password"
                            minlength="8"
                            required=(true)
                            autocomplete="new-password"
                            class="w-full h-9 rounded-md border border-border bg-background px-3 text-sm"
                        />
                        (flash_field_errors(cx, &flash, "password"))
                    </div>
                    <div>
                        <label for="signup-bio" class="block text-xs font-medium uppercase tracking-wider text-muted-foreground mb-1">
                            "Short bio (optional)"
                        </label>
                        <textarea
                            id="signup-bio"
                            name=(SignupForm::BIO)
                            rows="2"
                            maxlength="500"
                            class="w-full rounded-md border border-border bg-background px-3 py-2 text-sm"
                        >(old_bio)</textarea>
                        (flash_field_errors(cx, &flash, SignupForm::BIO))
                    </div>
                    <div class="pt-2">
                        button(
                            variant: ButtonVariant::Primary,
                            size: ButtonSize::Md,
                            attrs: attributes! { type="submit" class="w-full" },
                            "Create account"
                        )
                    </div>
                </form>

                <div class="mt-6 pt-5 border-t border-border flex items-center justify-between text-sm">
                    <span class="text-muted-foreground">"Already registered?"</span>
                    <a href=(login_href) class="font-medium text-primary hover:underline">"Sign in"</a>
                </div>
            </div>
        }
        .boxed();

        (page_shell(cx, &routes, PageHead::new("Create account"), None, flash.message(), content))
    }
    .boxed()
}

pub async fn signup_submit(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    form: cadre::forms::FlashForm<SignupForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(input) => input,
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.signup.url_static(), invalid).await;
        }
    };
    let input = input.into_inner();
    let user_agent = request_user_agent(cx);
    let email = input.email.trim().to_ascii_lowercase();
    let name = input.name.trim().to_owned();
    let bio = input.bio.trim().to_owned();

    let password_hash = cx
        .password_hasher()?
        .hash_password(&input.password)
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;

    let mut tx = db.begin().await?;
    let now = tx.now_utc();

    let base_slug = {
        let s = slugify(&name);
        if is_valid_slug(&s) {
            s
        } else {
            "reader".to_owned()
        }
    };
    let mut candidate_slug = base_slug.clone();
    let mut suffix = 2_u32;
    while User::filter(User::fields().slug().eq(candidate_slug.as_str()))
        .first()
        .exec(&mut tx)
        .await?
        .is_some()
    {
        candidate_slug = format!("{base_slug}-{suffix}");
        suffix += 1;
    }

    let user = match User::create()
        .email(email)
        .slug(candidate_slug)
        .name(name)
        .bio(bio)
        .role(UserRole::Reader)
        .password_hash(password_hash)
        .last_login_at(Some(now))
        .created_at(now)
        .exec(&mut tx)
        .await
    {
        Ok(u) => u,
        Err(err) if err.is_unique_violation() => return Err(GazetteError::EmailTaken.into()),
        Err(err) => return Err(err.into()),
    };

    let cookie = auth
        .login_in_tx_with(
            cx,
            &mut tx,
            &user,
            LoginOptions::with_meta(SessionMeta { user_agent }),
        )
        .await?;

    tx.commit_and(cookie).await?;

    Flash::put_redirect(
        cx,
        routes.home.url_static(),
        FlashPayload::message("Welcome to The Gazette. Your reader account is ready."),
    )
    .await
}

pub async fn login_submit(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
    form: cadre::forms::FlashForm<LoginForm>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(input) => input,
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.login.url_static(), invalid).await;
        }
    };
    let input = input.into_inner();
    let user_agent = request_user_agent(cx);
    let email = input.email.trim().to_ascii_lowercase();

    let user = User::filter(User::fields().email().eq(email.as_str()))
        .first()
        .exec(&mut db)
        .await?;

    let hasher = cx.password_hasher()?;
    let (outcome, upgraded_hash) = hasher
        .verify_and_upgrade(
            &input.password,
            user.as_ref().map(|u| u.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;

    let VerifyOutcome::Valid { .. } = outcome else {
        return Flash::redirect_field_error(
            cx,
            routes.login.url_static(),
            &input,
            LoginForm::EMAIL,
            "Check your email address and password.",
        )
        .await;
    };
    let verified = user.ok_or(GazetteError::InvalidCredentials)?;

    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let mut live_user = User::filter(User::fields().id().eq(verified.id))
        .filter(User::fields().password_hash().eq(verified.password_hash))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or(GazetteError::InvalidCredentials)?;

    let mut update = live_user.update().last_login_at(Some(now));
    if let Some(hash) = upgraded_hash {
        update = update.password_hash(hash);
    }
    update.exec(&mut tx).await?;

    let mut options = LoginOptions::with_meta(SessionMeta { user_agent });
    if input.remember_me {
        options = options.with_ttl(SignedDuration::from_hours(24 * 30));
    }
    let cookie = auth
        .login_in_tx_with(cx, &mut tx, &live_user, options)
        .await?;
    tx.commit_and(cookie).await?;

    let default_target = if live_user.role.can_access_desk() {
        routes.desk.url_static()
    } else {
        routes.home.url_static()
    };

    Ok(cx
        .safe_redirect(input.next.as_deref(), &default_target)
        .into_see_other())
}

pub async fn session_reset(
    cx: &Cx,
    routes: AppRoutes,
    auth: Auth<GazetteAuth>,
) -> Result<Response> {
    auth.clear_stale_session_response(cx, routes.login.url_static())
        .await
}

pub async fn logout(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<GazetteAuth>),
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let mut tx = db.begin().await?;
    let cookie = identity.logout_in(&mut tx).await?;
    tx.commit_and(cookie).await?;
    Ok(routes.home.url_static().see_other())
}
