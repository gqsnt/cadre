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
//! 5. Putting a `POST` `RouteUrl<Post>` into `<a href=(...)>` fails to compile:
//!
//! ```compile_fail
//! use cadre_route::Scope;
//! use topcoat::{context::Cx, view::{BoxView, ViewExt, view}};
//!
//! fn bad_link(cx: &Cx) -> BoxView<'_> {
//!     let refund = Scope::root().lit("refund").post().url_static();
//!     view! { <a href=(refund)>"Refund"</a> }.boxed()
//! }
//! ```
//!
//! 6. Wiring a handler with mismatched parameter types fails to compile:
//!
//! ```compile_fail
//! use cadre_route::Scope;
//! use topcoat::{Result, context::Cx};
//!
//! async fn wrong_handler(_cx: &Cx, _id: String) -> Result<&'static str> {
//!     Ok("ok")
//! }
//!
//! let endpoint = Scope::root().lit("orders").param::<u64>("order_id").get();
//! let _ = endpoint.route(wrong_handler);
//! ```
//!
//! 7. Passing `Body` to a safe (`GET`) route or a `Page` fails to compile:
//!
//! ```compile_fail
//! use cadre_route::Scope;
//! use topcoat::{Result, context::Cx, router::Body};
//!
//! async fn get_with_body(_cx: &Cx, _body: Body) -> Result<&'static str> {
//!     Ok("ok")
//! }
//!
//! let endpoint = Scope::root().lit("health").get();
//! let _ = endpoint.route(get_with_body);
//! ```
//!
//! 8. Forgetting the 1-tuple trailing comma in a struct field produces a guided error:
//!
//! ```compile_fail
//! use cadre_route::{Endpoint, Get};
//! struct Bad {
//!     index: Endpoint<Get, u64>,
//! }
//! ```
//!
//! 9. Chaining a 7th capture fails with a guided arity-cap diagnostic:
//!
//! ```compile_fail
//! use cadre_route::Scope;
//! let _ = Scope::root()
//!     .param::<u64>("a")
//!     .param::<u64>("b")
//!     .param::<u64>("c")
//!     .param::<u64>("d")
//!     .param::<u64>("e")
//!     .param::<u64>("f")
//!     .param::<u64>("g");
//! ```
//!
//! 10. Checked mounts require every key declared by the handler's [`FromCx`] argument.
//!     This route needs a service that is absent from [`cadre_core::Nil`]:
//!
//! ```compile_fail,E0277
//! use cadre_core::{Cons, Nil, SvcKey};
//! use cadre_route::{CheckedRouter, FromCx, Scope};
//! use topcoat::{Result, context::Cx, router::Router};
//!
//! struct Client;
//! impl FromCx for Client {
//!     type Needs = Cons<SvcKey<Client>, Nil>;
//!     fn from_cx(_: &Cx) -> Result<Self> { Ok(Self) }
//! }
//! async fn index(_: &Cx, _: Client) -> Result<&'static str> { Ok("ok") }
//! let route = Scope::root().get().route_deps(index);
//! let _ = CheckedRouter::<Nil>::new(Router::builder()).mount(route);
//! ```
//!
//! A service key cannot substitute for a database key, even within a tuple:
//!
//! ```compile_fail,E0277
//! use cadre_core::{Cons, DbKey, Nil, SvcKey};
//! use cadre_route::{CheckedRouter, FromCx, Scope};
//! use topcoat::{Result, context::Cx, router::Router, view::BoxView};
//!
//! struct Store;
//! impl FromCx for Store {
//!     type Needs = Cons<DbKey<Store>, Nil>;
//!     fn from_cx(_: &Cx) -> Result<Self> { Ok(Self) }
//! }
//! fn index(_: &Cx, _: ((), Store)) -> BoxView<'_> { unimplemented!() }
//! let page = Scope::root().get().page_deps(index);
//! let _ = CheckedRouter::<Cons<SvcKey<Store>, Nil>>::new(Router::builder()).mount(page);
//! ```

mod codec;
mod method;
mod params;
mod redirect;
mod scope;
mod url;

pub use codec::UrlError;
pub use method::{
    BodyMode, Delete, Get, Head, MethodMarker, NoBody, Options, Patch, Post, Put, WithBody,
};
pub use params::{ParamSegment, Params, PushParam};
pub use redirect::SafeRedirect;
pub use scope::{
    BodyExtract, CheckedRouter, CxExtract, Endpoint, FromCx, FromQuery, Mountable, NoExtract,
    PageBinding, PageHandler, PageHandlerWith, QueryExtract, RouteBinding, RouteConflict,
    RouteConflicts, RouteHandler, RouteHandlerWith, RouteNeeds, RouteTree, RouterBuilderExt, Scope,
    TypedMountable, TypedRouteTree, UnmountedEndpoint, UnmountedEndpoints, verify_route_conflicts,
};
pub use url::{FormAction, FormAttrs, RouteUrl};
