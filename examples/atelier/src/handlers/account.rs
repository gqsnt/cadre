//! Guest signup and login (guest CSRF), and session logout.

use cadre::{
    FlashPayload, auth::PasswordHashError, data::ToastyErrorExt, forms::FlashForm,
    guest_csrf_token, prelude::*,
};
use garde::Validate;
use serde::Deserialize;
use topcoat::{
    router::error::SeeOther,
    view::{BoxView, ViewExt, view},
};

use crate::{
    auth::AtelierAuth,
    button::{ButtonSize, ButtonVariant, button_variants},
    error::AtelierError,
    handlers::public::AuthNext,
    models::{Role, SessionId, User},
    routes::AppRoutes,
    views::{Field, input_field, layout},
};

#[derive(Deserialize, Validate)]
pub struct SignupForm {
    #[serde(default)]
    #[garde(length(min = 1, max = 80))]
    pub name: String,
    #[serde(default)]
    #[garde(email, length(max = 200))]
    pub email: String,
    #[serde(default)]
    #[garde(length(min = 10, max = 200))]
    pub password: String,
    #[serde(default)]
    #[garde(inner(length(max = 80)))]
    pub workshop: Option<String>,
    #[serde(default)]
    #[garde(skip)]
    pub selected: Option<SessionId>,
}

flash_fields!(SignupForm {
    name => NAME,
    email => EMAIL,
} skip { password, workshop, selected });

#[derive(Deserialize, Validate)]
pub struct LoginForm {
    #[serde(default)]
    #[garde(email, length(max = 200))]
    pub email: String,
    #[serde(default)]
    #[garde(length(min = 1, max = 200))]
    pub password: String,
    #[serde(default)]
    #[garde(inner(length(max = 80)))]
    pub workshop: Option<String>,
    #[serde(default)]
    #[garde(skip)]
    pub selected: Option<SessionId>,
}

flash_fields!(LoginForm {
    email => EMAIL,
} skip { password, workshop, selected });

/// After authenticating, go back to the workshop (and date) the guest picked, else `fallback`.
fn return_to(
    routes: &AppRoutes,
    next: &AuthNext,
    fallback: RouteUrl<Get>,
) -> Result<RouteUrl<Get>> {
    match &next.workshop {
        Some(slug) if !slug.is_empty() => {
            let url = routes.workshop.url(slug.clone())?;
            Ok(match next.selected {
                Some(id) => {
                    url.with_query(&crate::handlers::public::SelectedQuery { selected: Some(id) })?
                }
                None => url,
            })
        }
        _ => Ok(fallback),
    }
}

fn next_query(cx: &Cx) -> Result<AuthNext> {
    let next: Validated<AuthNext> = Validated::from_query(cx)?;
    Ok(next.into_inner())
}

pub fn login_page(cx: &Cx, routes: AppRoutes, auth: Auth<AtelierAuth>) -> BoxView<'_> {
    let r = routes.clone();
    let a = auth;
    let body = view! {
        let next = next_query(cx)?;
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let identity = a.try_identity(cx)?;
        let signup = r.signup.url_static().with_query(&next)?;
        let email = input_field(cx, Field::new("Email", LoginForm::EMAIL).kind("email").autocomplete("username").from_flash(&flash, ""));
        let password = input_field(cx, Field::new("Password", "password").kind("password").autocomplete("current-password"));
        let workshop = next.workshop.clone();
        let selected = next.selected;
        <div class="mx-auto flex max-w-md flex-col gap-6">
            <h1 class="text-3xl font-semibold">"Sign in"</h1>
            if let Some(identity) = identity {
                <p class="notice">"You are already signed in as " (identity.user().name.clone()) "."</p>
            }
            if next.workshop.is_some() {
                <p class="text-muted-foreground">"Sign in to finish booking. We'll take you straight back to the date you picked."</p>
            }
            <form (r.login_submit.url_static().form_attrs()) class="panel flex flex-col gap-4" novalidate=(true)>
                <input type="hidden" name="_csrf" value=(csrf)>
                if let Some(slug) = workshop {
                    <input type="hidden" name="workshop" value=(slug)>
                }
                if let Some(id) = selected {
                    <input type="hidden" name="selected" value=(id.to_string())>
                }
                (email)
                (password)
                <button type="submit" class=(button_variants(ButtonVariant::Primary, ButtonSize::Lg))>"Sign in"</button>
            </form>
            <p class="text-sm">"New here? " <a href=(signup) class="font-semibold underline">"Create a free account"</a></p>
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Sign in", body)
}

pub fn signup_page(cx: &Cx, routes: AppRoutes, auth: Auth<AtelierAuth>) -> BoxView<'_> {
    let r = routes.clone();
    let body = view! {
        let next = next_query(cx)?;
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let login = r.login.url_static().with_query(&next)?;
        let name = input_field(cx, Field::new("Your name", SignupForm::NAME).autocomplete("name").from_flash(&flash, ""));
        let email = input_field(cx, Field::new("Email", SignupForm::EMAIL).kind("email").autocomplete("email").from_flash(&flash, "").hint("Booking confirmations land in your Atelier mailbox."));
        let password = input_field(cx, Field::new("Password", "password").kind("password").autocomplete("new-password").hint("At least 10 characters.").from_flash(&flash, ""));
        let workshop = next.workshop.clone();
        let selected = next.selected;
        <div class="mx-auto flex max-w-md flex-col gap-6">
            <h1 class="text-3xl font-semibold">"Join Atelier"</h1>
            <p class="text-muted-foreground">"Classes are free. An account lets you reserve seats, join waiting lists and receive reminders."</p>
            <form (r.signup_submit.url_static().form_attrs()) class="panel flex flex-col gap-4" novalidate=(true)>
                <input type="hidden" name="_csrf" value=(csrf)>
                if let Some(slug) = workshop {
                    <input type="hidden" name="workshop" value=(slug)>
                }
                if let Some(id) = selected {
                    <input type="hidden" name="selected" value=(id.to_string())>
                }
                (name)
                (email)
                (password)
                <button type="submit" class=(button_variants(ButtonVariant::Primary, ButtonSize::Lg))>"Create account"</button>
            </form>
            <p class="text-sm">"Already a member? " <a href=(login) class="font-semibold underline">"Sign in"</a></p>
        </div>
    }
    .boxed();
    layout(cx, &routes, &auth, "Join", body)
}

pub async fn signup(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<AtelierAuth>),
    form: FlashForm<SignupForm>,
) -> Result<SeeOther> {
    let form = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.signup.url_static(), invalid).await;
        }
    };
    let next = AuthNext {
        workshop: form.workshop.clone(),
        selected: form.selected,
    };
    let back = routes.signup.url_static().with_query(&next)?;
    let password_hash = cx
        .password_hasher()?
        .hash_password(&form.password)
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let created = User::create()
        .email(form.email.trim().to_lowercase())
        .name(form.name.trim())
        .password_hash(password_hash)
        .role(Role::Member)
        .created_at(now)
        .exec(&mut tx)
        .await;
    let user = match created {
        Ok(user) => user,
        Err(err) if err.is_unique_violation() => {
            drop(tx);
            return Flash::redirect_field_error(
                cx,
                back,
                &form,
                SignupForm::EMAIL,
                AtelierError::EmailTaken.message(),
            )
            .await;
        }
        Err(err) => return Err(err.into()),
    };
    let cookie = auth.login_in_tx(cx, &mut tx, &user).await?;
    tx.commit_and(cookie).await?;
    let target = return_to(&routes, &next, routes.workshops.url_static())?;
    Flash::put_redirect(
        cx,
        target,
        FlashPayload::message(format!("Welcome, {}! You can book now.", user.name)),
    )
    .await
}

pub async fn login(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<AtelierAuth>),
    form: FlashForm<LoginForm>,
) -> Result<SeeOther> {
    let form = match form.validate() {
        Ok(valid) => valid.into_inner(),
        Err(invalid) => {
            return Flash::redirect_invalid(cx, routes.login.url_static(), invalid).await;
        }
    };
    let next = AuthNext {
        workshop: form.workshop.clone(),
        selected: form.selected,
    };
    let back = routes.login.url_static().with_query(&next)?;
    let email = form.email.trim().to_lowercase();
    let user = User::filter(User::fields().email().eq(email))
        .first()
        .exec(&mut db)
        .await?;
    let (outcome, upgraded) = cx
        .password_hasher()?
        .verify_and_upgrade(
            &form.password,
            user.as_ref().map(|u| u.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let (cadre::auth::VerifyOutcome::Valid { .. }, Some(verified)) = (outcome, user) else {
        return Flash::redirect_field_error(
            cx,
            back,
            &form,
            LoginForm::EMAIL,
            AtelierError::InvalidCredentials.message(),
        )
        .await;
    };
    let mut tx = db.begin().await?;
    // Recheck the hash under the writer lock in case the password changed meanwhile.
    let Some(mut user) = User::filter(User::fields().id().eq(verified.id))
        .filter(User::fields().password_hash().eq(verified.password_hash))
        .first()
        .exec(&mut tx)
        .await?
    else {
        drop(tx);
        return Flash::redirect_field_error(
            cx,
            back,
            &form,
            LoginForm::EMAIL,
            AtelierError::InvalidCredentials.message(),
        )
        .await;
    };
    if let Some(hash) = upgraded {
        user.update().password_hash(hash).exec(&mut tx).await?;
    }
    let cookie = auth.login_in_tx(cx, &mut tx, &user).await?;
    tx.commit_and(cookie).await?;
    let fallback = match user.role {
        Role::Member => routes.bookings.url_static(),
        Role::Instructor => routes.teach.url_static(),
        Role::Manager => routes.manage.url_static(),
    };
    let target = return_to(&routes, &next, fallback)?;
    Flash::put_redirect(
        cx,
        target,
        FlashPayload::message(format!("Signed in as {}.", user.name)),
    )
    .await
}

pub async fn logout(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<AtelierAuth>),
) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let mut tx = db.begin().await?;
    let cookie = identity.logout_in(&mut tx).await?;
    tx.commit_and(cookie).await?;
    Ok(routes.home.url_static().see_other())
}
