//! Sealed HTTP method markers so `RouteUrl<Get>` is distinct from `RouteUrl<Post>` at compile time.

use topcoat::router::Method;

mod sealed {
    pub trait Sealed {}
}

/// Sealed type-level HTTP method marker.
pub trait MethodMarker: sealed::Sealed + Copy + Send + Sync + 'static {
    const METHOD: Method;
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
}
impl MethodMarker for Post {
    const METHOD: Method = Method::POST;
}
impl MethodMarker for Put {
    const METHOD: Method = Method::PUT;
}
impl MethodMarker for Patch {
    const METHOD: Method = Method::PATCH;
}
impl MethodMarker for Delete {
    const METHOD: Method = Method::DELETE;
}
impl MethodMarker for Head {
    const METHOD: Method = Method::HEAD;
}
impl MethodMarker for Options {
    const METHOD: Method = Method::OPTIONS;
}
