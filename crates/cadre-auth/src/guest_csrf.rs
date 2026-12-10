use cadre_core::Profile;
use topcoat::{
    Error, Result,
    context::Cx,
    cookie::{Cookie, Cookies, SameSite, try_cookies},
    router::error::forbidden,
    session::Token,
};

use crate::{constant_time_eq, generate_csrf_token, layer::raw_request_cookie};

fn cookie_name(profile: Profile) -> &'static str {
    match profile {
        Profile::Production | Profile::Test => "__Host-cadre_guest_csrf",
        Profile::Development => "cadre_dev_guest_csrf",
    }
}

/// Issues or reuses the guest CSRF token for a form on a route with no credential guard.
/// The request must run through Topcoat's cookie layer.
pub fn guest_csrf_token(cx: &Cx, profile: Profile) -> Result<String> {
    let jar = try_cookies(cx).ok_or_else(|| Error::msg("guest CSRF requires CookieLayer"))?;
    let name = cookie_name(profile);
    if let Some(cookie) = jar.get(name)
        && Token::decode(cookie.value()).is_ok()
    {
        return Ok(cookie.value().to_owned());
    }

    let token = generate_csrf_token()?;
    jar.add(
        Cookie::build((name, token.clone()))
            .path("/")
            .http_only(true)
            .secure(profile.secure_cookies())
            .same_site(SameSite::Lax)
            .build(),
    );
    Ok(token)
}

/// Checks a submitted guest CSRF token against the incoming cookie.
/// A missing, malformed, or mismatched token returns `403 Forbidden`.
pub fn verify_guest_csrf(cx: &Cx, profile: Profile, submitted: &str) -> Result<()> {
    let cookie = raw_request_cookie(cx, cookie_name(profile))
        .map_err(|_| forbidden())?
        .ok_or_else(forbidden)?;
    if Token::decode(cookie.value()).is_ok() && constant_time_eq(cookie.value(), submitted) {
        return Ok(());
    }
    Err(forbidden().into())
}
