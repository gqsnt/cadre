//! Signup, login and logout with managed sessions.

use cadre::{
    FlashPayload, Result, auth::PasswordHashError, auth::VerifyOutcome, data::ToastyErrorExt,
    forms::FlashForm, guest_csrf_token, prelude::*,
};
use garde::Validate;
use serde::Deserialize;
use topcoat::{
    router::error::SeeOther,
    view::{BoxView, ViewExt, view},
};

use crate::{
    auth::BorrowAuth,
    domain,
    models::{Role, User},
    routes::AppRoutes,
    ui::{self, INPUT, LABEL, LINK, Nav, PRIMARY},
};

#[derive(Deserialize, Validate)]
pub struct SignupForm {
    #[serde(default)]
    #[garde(length(min = 1, max = 80))]
    pub name: String,
    #[serde(default)]
    #[garde(email, length(max = 120))]
    pub email: String,
    #[serde(default)]
    #[garde(length(min = 10, max = 128))]
    pub password: String,
}

flash_fields!(SignupForm { name => NAME, email => EMAIL } skip { password });

#[derive(Deserialize, Validate)]
pub struct LoginForm {
    #[serde(default)]
    #[garde(length(min = 3, max = 120))]
    pub email: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 128))]
    pub password: String,
    #[serde(default)]
    #[garde(length(max = 200))]
    pub next: String,
}

flash_fields!(LoginForm { email => EMAIL, next => NEXT } skip { password });

#[derive(Deserialize, Validate, Default)]
pub struct NextQuery {
    #[serde(default)]
    #[garde(inner(length(max = 200)))]
    pub next: Option<String>,
}

pub fn login_page(cx: &Cx, routes: AppRoutes) -> BoxView<'_> {
    view! {
        let csrf = guest_csrf_token(cx)?;
        let query: Validated<NextQuery> = Validated::from_query(cx)?;
        let next = query.into_inner().next;
        let flash = cx.flash();
        let email = flash.old(LoginForm::EMAIL).unwrap_or_default().to_owned();
        let next = flash.old(LoginForm::NEXT).map(str::to_owned).or(next).unwrap_or_default();
        let action = routes.login_submit.url_static();
        let signup = routes.signup_page.url_static().to_string();
        let body = view! {
            (ui::heading(cx, "Members & staff", "Log in", "Use the email you joined with. Staff accounts open their desk after login.").await?)
            <form (action.form_attrs()) class="max-w-md space-y-4 rounded-xl border border-border bg-card p-5">
                <input type="hidden" name="_csrf" value=(csrf.as_str())>
                <input type="hidden" name="next" value=(next)>
                <div>
                    <label for="email" class=(LABEL)>"Email"</label>
                    <input id="email" type="email" name="email" autocomplete="email" required=(true) value=(email) class=(INPUT)>
                    (ui::field_errors(cx, "email", flash.errors(LoginForm::EMAIL)).await?)
                </div>
                <div>
                    <label for="password" class=(LABEL)>"Password"</label>
                    <input id="password" type="password" name="password" autocomplete="current-password" required=(true) class=(INPUT)>
                    (ui::field_errors(cx, "password", flash.errors("password")).await?)
                </div>
                <button type="submit" class=(PRIMARY)>"Log in"</button>
                <p class="text-sm text-muted-foreground">"New here? " <a href=(signup) class=(LINK)>"Create a member account"</a></p>
            </form>
        }
        .first()
        .await?;
        (ui::shell(cx, &routes, None, Nav::Account, "Log in", body).await?)
    }
    .boxed()
}

pub fn signup_page(cx: &Cx, routes: AppRoutes) -> BoxView<'_> {
    view! {
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let name = flash.old(SignupForm::NAME).unwrap_or_default().to_owned();
        let email = flash.old(SignupForm::EMAIL).unwrap_or_default().to_owned();
        let action = routes.signup.url_static();
        let login = routes.login.url_static().to_string();
        let body = view! {
            (ui::heading(cx, "Membership is free", "Join Borrow", "Reserve cameras, instruments and camping kit at East or West Desk. You get a member reference to show at pickup.").await?)
            <form (action.form_attrs()) class="max-w-md space-y-4 rounded-xl border border-border bg-card p-5">
                <input type="hidden" name="_csrf" value=(csrf.as_str())>
                <div>
                    <label for="name" class=(LABEL)>"Name"</label>
                    <input id="name" name="name" autocomplete="name" required=(true) maxlength="80" value=(name) class=(INPUT)>
                    (ui::field_errors(cx, "name", flash.errors(SignupForm::NAME)).await?)
                </div>
                <div>
                    <label for="email" class=(LABEL)>"Email"</label>
                    <input id="email" type="email" name="email" autocomplete="email" required=(true) value=(email) class=(INPUT)>
                    (ui::field_errors(cx, "email", flash.errors(SignupForm::EMAIL)).await?)
                </div>
                <div>
                    <label for="password" class=(LABEL)>"Password"</label>
                    <input id="password" type="password" name="password" autocomplete="new-password" minlength="10" required=(true) class=(INPUT) aria-describedby="password-hint">
                    <p id="password-hint" class="mt-1 text-xs text-muted-foreground">"At least 10 characters."</p>
                    (ui::field_errors(cx, "password", flash.errors("password")).await?)
                </div>
                <button type="submit" class=(PRIMARY)>"Create account"</button>
                <p class="text-sm text-muted-foreground">"Already a member? " <a href=(login) class=(LINK)>"Log in"</a></p>
            </form>
        }
        .first()
        .await?;
        (ui::shell(cx, &routes, None, Nav::Account, "Join", body).await?)
    }
    .boxed()
}

pub async fn signup(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
    form: FlashForm<SignupForm>,
) -> Result<SeeOther> {
    let target = routes.signup_page.url_static();
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => return Flash::redirect_invalid(cx, target, invalid).await,
    };
    let email = input.email.trim().to_lowercase();
    let password_hash = cx
        .password_hasher()?
        .hash_password(&input.password)
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let mut tx = db.begin().await?;
    let taken = User::filter(User::fields().email().eq(email.clone()))
        .first()
        .exec(&mut tx)
        .await?
        .is_some();
    if taken {
        tx.rollback().await?;
        return Flash::redirect_field_error(
            cx,
            target,
            &input,
            SignupForm::EMAIL,
            "That email already has an account. Log in instead.",
        )
        .await;
    }
    let now = tx.now_utc();
    let user = match User::create()
        .email(email)
        .name(input.name.trim())
        .password_hash(password_hash)
        .role(Role::Member)
        .desk_id(None)
        .member_ref(domain::member_ref()?)
        .created_at(now)
        .exec(&mut tx)
        .await
    {
        Ok(user) => user,
        Err(err) if err.is_unique_violation() => {
            tx.rollback().await?;
            return Flash::redirect_field_error(
                cx,
                target,
                &input,
                SignupForm::EMAIL,
                "Could not create the account right now. Try again.",
            )
            .await;
        }
        Err(err) => return Err(err.into()),
    };
    let cookie = auth.login_in_tx(cx, &mut tx, &user).await?;
    tx.commit_and(cookie).await?;
    Flash::put_redirect(
        cx,
        routes.catalog.url_static(),
        FlashPayload::message(format!(
            "Welcome, {}. Your member reference is {}.",
            user.name, user.member_ref
        )),
    )
    .await
}

pub async fn login(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
    form: FlashForm<LoginForm>,
) -> Result<SeeOther> {
    let target = routes.login.url_static();
    let input = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => return Flash::redirect_invalid(cx, target, invalid).await,
    };
    let email = input.email.trim().to_lowercase();
    let user = User::filter(User::fields().email().eq(email))
        .first()
        .exec(&mut db)
        .await?;
    let outcome = cx
        .password_hasher()?
        .verify_password(
            &input.password,
            user.as_ref().map(|u| u.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let (Some(user), VerifyOutcome::Valid { .. }) = (user, outcome) else {
        return Flash::redirect_field_error(
            cx,
            target,
            &input,
            LoginForm::EMAIL,
            "Email or password is wrong.",
        )
        .await;
    };
    let mut tx = db.begin().await?;
    // The password may have changed since verification; recheck under the write lock.
    let Some(current) = User::filter(User::fields().id().eq(user.id))
        .filter(User::fields().password_hash().eq(user.password_hash))
        .first()
        .exec(&mut tx)
        .await?
    else {
        tx.rollback().await?;
        return Flash::redirect_field_error(
            cx,
            target,
            &input,
            LoginForm::EMAIL,
            "Email or password is wrong.",
        )
        .await;
    };
    let cookie = auth.login_in_tx(cx, &mut tx, &current).await?;
    tx.commit_and(cookie).await?;
    let default = if current.role == Role::Staff {
        routes.desk.url_static()
    } else {
        routes.loans.url_static()
    };
    Ok(cx
        .safe_redirect(
            Some(input.next.as_str()).filter(|n| !n.is_empty()),
            &default,
        )
        .into_see_other())
}

pub async fn logout(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<BorrowAuth>),
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let mut tx = db.begin().await?;
    let cookie = identity.logout_in(&mut tx).await?;
    tx.commit_and(cookie).await?;
    Ok(routes.home.url_static().see_other())
}
