use std::{future::Future, time::Duration};

use jiff::SignedDuration;
use topcoat::{
    Error,
    cookie::{Cookie, Cookies, try_cookies},
    router::{
        StatusCode,
        error::forbidden,
        header,
        request::headers,
        response::{IntoResponse, Response},
    },
    session::Token,
};

use crate::{
    ClearStaleDecision, Cx, Get, Identity, IdentityLoader, ManagedAuth, PublicOrigin, Result,
    RouteUrl, auth::Auth as StaticAuth, db, now_utc, public_origin,
};

/// Clears a stale managed session cookie on an explicit same-origin recovery route.
///
/// Mount the recovery route with `Guard::None` so it receives stale credentials.
/// A live session anywhere in the presented cookie's rotation lineage yields `409 Conflict`.
pub async fn clear_stale_session_response<L: IdentityLoader>(
    cx: &Cx,
    redirect_to: RouteUrl<Get>,
) -> Result<Response> {
    let mut origins = headers(cx).get_all(header::ORIGIN).iter();
    let origin = origins
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| PublicOrigin::parse(value).ok())
        .ok_or_else(forbidden)?;
    if origins.next().is_some() || public_origin(cx) != Some(&origin) {
        return Err(forbidden().into());
    }

    let backend = StaticAuth::<ManagedAuth<L>>::backend(cx)?;
    let mut cookies = StaticAuth::<ManagedAuth<L>>::raw_session_cookies(cx)?.peekable();
    if cookies.peek().is_none() {
        return redirect_to.see_other().into_response(cx);
    }

    // Apply the transaction guard before using the managed backend's pool.
    db(cx)?;
    let now = now_utc(cx)?;
    for token in cookies
        .filter_map(|raw| std::str::from_utf8(raw).ok())
        .filter_map(|raw| Cookie::parse_encoded(raw).ok())
        .filter_map(|cookie| Token::decode(cookie.value()).ok())
    {
        if backend
            .check_clear_stale_lineage(&token.hash(), now)
            .await?
            == ClearStaleDecision::ActiveOrSuperseded
        {
            return StatusCode::CONFLICT.into_response(cx);
        }
    }

    let response = redirect_to.see_other().into_response(cx)?;
    let jar = try_cookies(cx).ok_or_else(|| Error::msg("session recovery requires CookieLayer"))?;
    jar.add(StaticAuth::<ManagedAuth<L>>::expired_session_cookie(cx)?);
    Ok(response)
}

/// Recent-authentication check for managed identities.
pub trait IdentityRecentAuth {
    /// Returns whether reauthentication occurred less than `max_age` ago.
    fn recent_auth(&self, max_age: Duration) -> impl Future<Output = Result<bool>> + Send;
}

impl<L: IdentityLoader> IdentityRecentAuth for Identity<'_, ManagedAuth<L>> {
    async fn recent_auth(&self, max_age: Duration) -> Result<bool> {
        let Some(hash) = self.session_token_hash() else {
            return Ok(false);
        };
        let cx = self.context();
        db(cx)?;
        let backend = StaticAuth::<ManagedAuth<L>>::backend(cx)?;
        let reauth_at = backend.load_reauth_at(hash).await?;
        let now = now_utc(cx)?;
        let max_age = SignedDuration::try_from(max_age)?;
        Ok(reauth_at.is_some_and(|at| at <= now && now.duration_since(at) < max_age))
    }
}
