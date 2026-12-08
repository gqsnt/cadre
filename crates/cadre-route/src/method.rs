//! Sealed HTTP method markers so `RouteUrl<Get>` is distinct from `RouteUrl<Post>` at compile time,
//! and safe methods (`GET`/`HEAD`/`OPTIONS`) omit unused `Body` parameters while unsafe methods
//! (`POST`/`PUT`/`PATCH`/`DELETE`) receive `Body` and expose `IS_SAFE = false` for Module #2 CSRF.

use topcoat::router::Method;

mod sealed {
    pub trait Sealed {}
    pub trait BodyModeSealed {}
}

/// Marker indicating whether routes for a method omit (`NoBody`) or accept (`WithBody`) a request body.
pub trait BodyMode: sealed::BodyModeSealed + Copy + Send + Sync + 'static {}

/// Safe HTTP methods (`GET`, `HEAD`, `OPTIONS`) do not pass a `Body` argument to route handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NoBody;

/// Unsafe HTTP methods (`POST`, `PUT`, `PATCH`, `DELETE`) pass `Body` as the last argument to route handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WithBody;

impl sealed::BodyModeSealed for NoBody {}
impl sealed::BodyModeSealed for WithBody {}
impl BodyMode for NoBody {}
impl BodyMode for WithBody {}

/// Sealed type-level HTTP method marker.
pub trait MethodMarker: sealed::Sealed + Copy + Send + Sync + 'static {
    const METHOD: Method;
    /// RFC 9110 safe-method classification (`true` for `GET`/`HEAD`/`OPTIONS`; `false` for mutating methods).
    const IS_SAFE: bool;
    /// Whether route handlers for this method take a `Body` argument.
    type BodyMode: BodyMode;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Get;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Post;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Put;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Patch;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Delete;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Head;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Options;

impl sealed::Sealed for Get {}
impl sealed::Sealed for Post {}
impl sealed::Sealed for Put {}
impl sealed::Sealed for Patch {}
impl sealed::Sealed for Delete {}
impl sealed::Sealed for Head {}
impl sealed::Sealed for Options {}

impl MethodMarker for Get {
    const METHOD: Method = Method::GET;
    const IS_SAFE: bool = true;
    type BodyMode = NoBody;
}
impl MethodMarker for Post {
    const METHOD: Method = Method::POST;
    const IS_SAFE: bool = false;
    type BodyMode = WithBody;
}
impl MethodMarker for Put {
    const METHOD: Method = Method::PUT;
    const IS_SAFE: bool = false;
    type BodyMode = WithBody;
}
impl MethodMarker for Patch {
    const METHOD: Method = Method::PATCH;
    const IS_SAFE: bool = false;
    type BodyMode = WithBody;
}
impl MethodMarker for Delete {
    const METHOD: Method = Method::DELETE;
    const IS_SAFE: bool = false;
    type BodyMode = WithBody;
}
impl MethodMarker for Head {
    const METHOD: Method = Method::HEAD;
    const IS_SAFE: bool = true;
    type BodyMode = NoBody;
}
impl MethodMarker for Options {
    const METHOD: Method = Method::OPTIONS;
    const IS_SAFE: bool = true;
    type BodyMode = NoBody;
}
