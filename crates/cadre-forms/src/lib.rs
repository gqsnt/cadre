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

mod error_layer;
mod format;
mod problem;
mod validated;

pub use cadre_core::{Format, Profile};
pub use error_layer::{ErrorLayer, ErrorMapper, ErrorObserver, HtmlErrorRenderer};
pub use format::{BindingFormatExt, resolve_format};
pub use problem::{FieldError, Problem, ProblemBody, escape_html};
pub use validated::{Validated, ValidationError};
