//! Plain-Rust validated input proofs (`Validated<T>`), RFC 9457 `Problem` Details,
//! explicit route format metadata (`Format`), and format-aware, redaction-safe
//! `ErrorLayer` over `cadre-core` + `cadre-route` + Topcoat `0.12.1` + `garde` —
//! with zero proc macros and zero ORM dependency.
//!
//! # Compile-time guarantees
//!
//! 1. `Validated<T>` has a private field — application code cannot forge a validated proof:
//!
//! ```compile_fail
//! use cadre_forms::Validated;
//! struct Input { amount: i64 }
//! let _v = Validated(Input { amount: -10 });
//! ```
//!
//! 2. `Validated<T>` does not implement `DerefMut` — validated values cannot be mutated in place:
//!
//! ```compile_fail
//! use cadre_forms::Validated;
//! fn mutate(mut v: Validated<String>) {
//!     v.push_str("tampered");
//! }
//! ```
//!
//! 3. `Validated<T>` does not implement `serde::Deserialize` — you cannot deserialize unchecked input directly into `Validated<T>`:
//!
//! ```compile_fail
//! use cadre_forms::Validated;
//! fn decode(raw: &str) -> serde_json::Result<Validated<String>> {
//!     serde_json::from_str(raw)
//! }
//! ```
//!
//! 4. `Validated<T>` does not implement `From<T>` — raw structs cannot be silently wrapped as validated:
//!
//! ```compile_fail
//! use cadre_forms::Validated;
//! let _v: Validated<String> = Validated::from(String::new());
//! ```
//!
//! 5. Body extractors (`ValidatedForm<T>`, `ValidatedJson<T>`) cannot be used on safe (`GET`/`HEAD`) routes:
//!
//! ```compile_fail
//! use cadre_forms::ValidatedForm;
//! use cadre_route::Scope;
//! use garde::Validate;
//! use serde::Deserialize;
//! use topcoat::{Result, context::Cx};
//!
//! #[derive(Deserialize, Validate)]
//! struct Input {
//!     #[garde(length(min = 1))]
//!     name: String,
//! }
//!
//! async fn bad_get(_cx: &Cx, _form: ValidatedForm<Input>) -> Result<&'static str> {
//!     Ok("nope")
//! }
//!
//! let ep = Scope::root().lit("bad").get();
//! let _ = ep.route(bad_get);
//! ```
//!
//! 6. A DTO missing `#[derive(Validate)]` fails to compile in a handler signature (`ValidatedForm<T>`):
//!
//! ```compile_fail
//! use cadre_forms::ValidatedForm;
//! use cadre_route::Scope;
//! use serde::Deserialize;
//! use topcoat::{Result, context::Cx};
//!
//! #[derive(Deserialize)]
//! struct ForgotValidate {
//!     name: String,
//! }
//!
//! async fn handler(_cx: &Cx, _form: ValidatedForm<ForgotValidate>) -> Result<&'static str> {
//!     Ok("nope")
//! }
//!
//! let ep = Scope::root().lit("bad").post();
//! let _ = ep.route(handler);
//! ```
//!
//! 7. `Flash::put_redirect` requires `RouteUrl<Get>` — redirecting to a `POST` endpoint fails to compile:
//!
//! ```compile_fail
//! use cadre_forms::{Flash, FlashPayload};
//! use cadre_route::Scope;
//! use topcoat::context::Cx;
//!
//! async fn bad_redirect(cx: &Cx) {
//!     let post_ep = Scope::root().lit("submit").post();
//!     let _ = Flash::put_redirect(cx, post_ep.url_static(), FlashPayload::message("hi")).await;
//! }
//! ```

mod error_layer;
mod flash;
mod format;
mod problem;
mod validated;

pub use cadre_core::{Format, Profile};
pub use error_layer::{ErrorLayer, ErrorMapper, ErrorObserver, HtmlErrorRenderer, IntoProblem};
pub use flash::{
    Flash, FlashConfigError, FlashErrorObserver, FlashForm, FlashOldInput, FlashPayload,
    FlashStore, FlashView, Flashable, InvalidForm, NewFlashEntry, flash_field_errors,
    flash_message, flash_old, flash_payload,
};
pub use format::{BindingFormatExt, FormatErrors, MissingFormatError, resolve_format};
pub use problem::{FieldError, Problem, ProblemBody, escape_html};
pub use validated::{Validated, ValidatedForm, ValidatedJson, ValidatedQuery, ValidationError};
