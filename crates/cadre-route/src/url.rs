//! A bound, origin-relative URL that remembers its HTTP method at compile time.

use std::{
    fmt,
    hash::{Hash, Hasher},
    marker::PhantomData,
};

use http::header;
use topcoat::{
    context::Cx,
    router::{
        Method, RouteId,
        error::{SeeOther, see_other},
    },
    view::{
        Attribute, AttributeKey, AttributeValue, AttributeValueViewParts, AttributeViewParts,
        Attributes, PartsWriter,
    },
};

use crate::method::{Get, MethodMarker, Post};

/// A concrete, percent-encoded origin-relative URL bound from an [`Endpoint`](crate::Endpoint).
///
/// Only `RouteUrl<Get>` implements [`see_other`](RouteUrl::see_other), `AsRef<str>`,
/// `Display`, and Topcoat's [`AttributeValueViewParts`] (for `<a href=(url)>`), so
/// redirecting or linking directly to a `POST` (or other non-GET) endpoint is a
/// compile error.
///
/// For HTML forms, use [`form_attrs`](RouteUrl::form_attrs) (`<form (url.form_attrs())>`)
/// to emit both `method` and `action` atomically, or [`action`](RouteUrl::action)
/// (`<form method="post" action=(url.action())>`).
#[derive(Debug)]
pub struct RouteUrl<M: MethodMarker> {
    path: String,
    route_id: Option<RouteId>,
    _method: PhantomData<fn() -> M>,
}

impl<M: MethodMarker + PartialEq> PartialEq for RouteUrl<M> {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

impl<M: MethodMarker + Eq> Eq for RouteUrl<M> {}

impl<M: MethodMarker + Hash> Hash for RouteUrl<M> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.path.hash(state);
    }
}

impl<M: MethodMarker> Clone for RouteUrl<M> {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            route_id: self.route_id,
            _method: PhantomData,
        }
    }
}

impl<M: MethodMarker> RouteUrl<M> {
    pub(crate) fn new(path: String) -> Self {
        Self {
            path,
            route_id: None,
            _method: PhantomData,
        }
    }

    pub(crate) fn with_route_id(mut self, route_id: RouteId) -> Self {
        self.route_id = Some(route_id);
        self
    }

    /// The endpoint that produced this URL, when known.
    #[must_use]
    pub fn route_id(&self) -> Option<RouteId> {
        self.route_id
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

/// An explicit `<form action=...>` attribute value produced by [`RouteUrl::action`].
///
/// Separating `FormAction` from `RouteUrl<Post>` ensures `<a href=(post_url)>` fails
/// to compile while keeping `<form method="post" action=(post_url.action())>` clear.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FormAction {
    path: String,
}

impl FormAction {
    /// The underlying percent-encoded action path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.path
    }
}

impl AttributeValueViewParts for FormAction {
    fn attribute_present(&self) -> bool {
        true
    }

    fn into_view_parts(self, cx: &Cx, parts: &mut PartsWriter<'_>) {
        self.path.into_view_parts(cx, parts);
    }
}

impl AttributeValueViewParts for &FormAction {
    fn attribute_present(&self) -> bool {
        true
    }

    fn into_view_parts(self, cx: &Cx, parts: &mut PartsWriter<'_>) {
        self.path.as_str().into_view_parts(cx, parts);
    }
}

/// Atomic `<form (url.form_attrs())>` attributes emitting both `method` and `action`
/// from one typed `RouteUrl<Get>` or `RouteUrl<Post>`.
///
/// Makes it impossible for a `<form>`'s `method` attribute to drift from its endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FormAttrs {
    method: &'static str,
    action: String,
}

impl FormAttrs {
    /// The HTML form method (`"get"` or `"post"`).
    #[must_use]
    pub fn method(&self) -> &'static str {
        self.method
    }

    /// The percent-encoded form action path.
    #[must_use]
    pub fn action(&self) -> &str {
        &self.action
    }
}

impl AttributeViewParts for FormAttrs {
    fn into_view_parts(self, cx: &Cx, parts: &mut PartsWriter<'_>) {
        Attribute::new("method", self.method).into_view_parts(cx, parts);
        Attribute::new("action", self.action).into_view_parts(cx, parts);
    }
}

impl AttributeViewParts for &FormAttrs {
    fn into_view_parts(self, cx: &Cx, parts: &mut PartsWriter<'_>) {
        Attribute::new("method", self.method).into_view_parts(cx, parts);
        Attribute::new("action", self.action.as_str()).into_view_parts(cx, parts);
    }
}

impl IntoIterator for FormAttrs {
    type Item = (AttributeKey, AttributeValue);
    type IntoIter = <Attributes as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        let cx = Cx::new();
        let mut attrs = Attributes::with_capacity(2);
        attrs.insert(&cx, "method", self.method);
        attrs.insert(&cx, "action", self.action);
        attrs.into_iter()
    }
}

impl IntoIterator for &FormAttrs {
    type Item = (AttributeKey, AttributeValue);
    type IntoIter = <Attributes as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        let cx = Cx::new();
        let mut attrs = Attributes::with_capacity(2);
        attrs.insert(&cx, "method", self.method);
        attrs.insert(&cx, "action", self.action.as_str());
        attrs.into_iter()
    }
}

impl RouteUrl<Get> {
    /// Appends a typed, percent-encoded query string serialized via `serde_urlencoded`
    /// (for pagination links, filters, and typed redirects without string concatenation).
    ///
    /// If `query` serializes to an empty string (e.g. all optional fields are `None`), returns
    /// `self` unchanged. If this URL already contains a query string, appends with `&`.
    pub fn with_query<Q: serde::Serialize>(&self, query: &Q) -> topcoat::Result<Self> {
        let encoded = serde_urlencoded::to_string(query).map_err(|err| {
            topcoat::Error::msg(format!("failed to serialize query string: {err}"))
        })?;
        if encoded.is_empty() {
            return Ok(self.clone());
        }
        let sep = if self.path.contains('?') { '&' } else { '?' };
        Ok(Self {
            path: format!("{}{sep}{encoded}", self.path),
            route_id: self.route_id,
            _method: PhantomData,
        })
    }

    /// Builds a `303 See Other` redirect to this GET endpoint.
    #[must_use]
    pub fn see_other(&self) -> SeeOther {
        see_other(&self.path)
    }

    /// Returns an explicit [`FormAction`] for `<form method="get" action=(url.action())>`.
    #[must_use]
    pub fn action(&self) -> FormAction {
        FormAction {
            path: self.path.clone(),
        }
    }

    /// Returns atomic `method="get" action="..."` attributes for `<form (url.form_attrs())>`.
    #[must_use]
    pub fn form_attrs(&self) -> FormAttrs {
        FormAttrs {
            method: "get",
            action: self.path.clone(),
        }
    }
}

impl RouteUrl<Post> {
    /// Returns an explicit [`FormAction`] for `<form method="post" action=(url.action())>`.
    #[must_use]
    pub fn action(&self) -> FormAction {
        FormAction {
            path: self.path.clone(),
        }
    }

    /// Returns atomic `method="post" action="..."` attributes for `<form (url.form_attrs())>`.
    #[must_use]
    pub fn form_attrs(&self) -> FormAttrs {
        FormAttrs {
            method: "post",
            action: self.path.clone(),
        }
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

impl AttributeValueViewParts for RouteUrl<Get> {
    fn attribute_present(&self) -> bool {
        true
    }

    fn into_view_parts(self, cx: &Cx, parts: &mut PartsWriter<'_>) {
        self.path.into_view_parts(cx, parts);
    }
}

impl AttributeValueViewParts for &RouteUrl<Get> {
    fn attribute_present(&self) -> bool {
        true
    }

    fn into_view_parts(self, cx: &Cx, parts: &mut PartsWriter<'_>) {
        self.path.as_str().into_view_parts(cx, parts);
    }
}
