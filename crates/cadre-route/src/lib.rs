//! Plain-Rust typed routes, composable path prefixes, and safe URL handles over
//! Topcoat `0.12.1` — with zero proc macros.
//!
//! # Compile-time guarantees
//!
//! 1. Swapping two distinct parameter types fails to compile on the caller's line:
//!
//! ```compile_fail
//! use std::{fmt, str::FromStr};
//! use cadre_route::Scope;
//!
//! #[derive(Clone, Copy)]
//! struct OrgId(u64);
//! impl fmt::Display for OrgId {
//!     fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}", self.0) }
//! }
//! impl FromStr for OrgId {
//!     type Err = std::num::ParseIntError;
//!     fn from_str(s: &str) -> Result<Self, Self::Err> { Ok(Self(s.parse()?)) }
//! }
//!
//! #[derive(Clone, Copy)]
//! struct OrderId(u64);
//! impl fmt::Display for OrderId {
//!     fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}", self.0) }
//! }
//! impl FromStr for OrderId {
//!     type Err = std::num::ParseIntError;
//!     fn from_str(s: &str) -> Result<Self, Self::Err> { Ok(Self(s.parse()?)) }
//! }
//!
//! let show = Scope::root()
//!     .lit("orgs")
//!     .param::<OrgId>("org_id")
//!     .lit("orders")
//!     .param::<OrderId>("order_id")
//!     .get();
//!
//! // Swapped `(OrderId, OrgId)` must not compile:
//! let _ = show.url((OrderId(2), OrgId(1)));
//! ```
//!
//! 2. Wrong parameter arity fails to compile:
//!
//! ```compile_fail
//! use cadre_route::Scope;
//!
//! let show = Scope::root()
//!     .lit("orgs")
//!     .param::<u64>("org_id")
//!     .lit("orders")
//!     .param::<u64>("order_id")
//!     .get();
//!
//! let _ = show.url(1_u64);
//! ```
//!
//! 3. Redirecting (`see_other`) to a `POST` endpoint fails to compile:
//!
//! ```compile_fail
//! use cadre_route::Scope;
//!
//! let refund = Scope::root()
//!     .lit("orders")
//!     .param::<u64>("order_id")
//!     .lit("refund")
//!     .post();
//!
//! let url = refund.url(42).unwrap();
//! let _ = url.see_other();
//! ```
//!
//! 4. Passing a `POST` `RouteUrl<Post>` to raw `topcoat::router::error::see_other` also fails:
//!
//! ```compile_fail
//! use cadre_route::Scope;
//! use topcoat::router::error::see_other;
//!
//! let refund = Scope::root().lit("refund").post();
//! let url = refund.url_static();
//! let _ = see_other(&url);
//! ```
//!
//! 5. Wiring a handler with mismatched parameter types fails to compile:
//!
//! ```compile_fail
//! use cadre_route::Scope;
//! use topcoat::{Result, context::Cx, router::{Body, response::Response}};
//!
//! async fn wrong_handler(_cx: &Cx, _id: String, _body: Body) -> Result<Response> {
//!     unreachable!()
//! }
//!
//! let endpoint = Scope::root().lit("orders").param::<u64>("order_id").get();
//! let _ = endpoint.route(wrong_handler);
//! ```

mod codec;
mod method;
mod params;
mod scope;
mod url;

pub use codec::UrlError;
pub use method::{Delete, Get, Head, MethodMarker, Options, Patch, Post, Put};
pub use params::{ParamSegment, Params, PushParam};
pub use scope::{
    Endpoint, PageBinding, PageHandler, PageHandlerWith, RouteBinding, RouteHandler,
    RouteHandlerWith, Scope,
};
pub use url::RouteUrl;
