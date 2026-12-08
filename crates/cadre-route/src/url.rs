//! A bound, origin-relative URL that remembers its HTTP method at compile time.

use std::{fmt, marker::PhantomData};

use http::header;
use topcoat::{
    context::Cx,
    router::{
        Method,
        error::{SeeOther, see_other},
    },
    view::{AttributeValueViewParts, PartsWriter},
};

use crate::method::{Get, MethodMarker};

/// A concrete, percent-encoded origin-relative URL bound from an [`Endpoint`](crate::Endpoint).
///
/// Only `RouteUrl<Get>` exposes [`see_other`](RouteUrl::see_other), `AsRef<str>`,
/// and `Display`, so redirecting to a `POST` (or other non-GET) endpoint is a
/// compile error.
///
/// Note: Topcoat's `view!` macro uses one unified [`AttributeValueViewParts`] trait
/// for both `<a href=(...)>` and `<form action=(...)>`, so `AttributeValueViewParts`
/// is implemented for all `RouteUrl<M>` to keep `<form action=(post_url)>` ergonomic.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct RouteUrl<M: MethodMarker> {
    path: String,
    _method: PhantomData<fn() -> M>,
}

impl<M: MethodMarker> Clone for RouteUrl<M> {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            _method: PhantomData,
        }
    }
}

impl<M: MethodMarker> RouteUrl<M> {
    pub(crate) fn new(path: String) -> Self {
        Self {
            path,
            _method: PhantomData,
        }
    }

    /// The percent-encoded origin-relative path (always starts with `/`).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.path
    }

    /// The HTTP method of the endpoint that produced this URL.
    #[must_use]
    pub fn method(&self) -> Method {
        M::METHOD
    }

    /// Starts an [`http::request::Builder`] targeting `origin + self.as_str()` with
    /// this endpoint's HTTP method (and `Host` header when `origin` carries an authority).
    #[must_use]
    pub fn request(&self, origin: &str) -> http::request::Builder {
        let origin = origin.trim_end_matches('/');
        let uri = format!("{origin}{}", self.path);
        let mut builder = http::Request::builder().method(M::METHOD).uri(&uri);
        if let Ok(parsed) = uri.parse::<http::Uri>()
            && let Some(authority) = parsed.authority()
        {
            builder = builder.header(header::HOST, authority.as_str());
        }
        builder
    }
}

impl RouteUrl<Get> {
    /// Builds a `303 See Other` redirect to this GET endpoint.
    #[must_use]
    pub fn see_other(&self) -> SeeOther {
        see_other(&self.path)
    }
}

impl AsRef<str> for RouteUrl<Get> {
    fn as_ref(&self) -> &str {
        &self.path
    }
}

impl fmt::Display for RouteUrl<Get> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path)
    }
}

impl<M: MethodMarker> AttributeValueViewParts for RouteUrl<M> {
    fn attribute_present(&self) -> bool {
        true
    }

    fn into_view_parts(self, cx: &Cx, parts: &mut PartsWriter<'_>) {
        self.path.into_view_parts(cx, parts);
    }
}

impl<M: MethodMarker> AttributeValueViewParts for &RouteUrl<M> {
    fn attribute_present(&self) -> bool {
        true
    }

    fn into_view_parts(self, cx: &Cx, parts: &mut PartsWriter<'_>) {
        self.path.as_str().into_view_parts(cx, parts);
    }
}
