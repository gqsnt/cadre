//! Authoritative response wire format (`Html` vs. `Json`).

/// Wire format used by error rendering and response formatting on a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    /// Browser HTML (`text/html; charset=utf-8`).
    Html,
    /// Structured JSON / RFC 9457 Problem Details (`application/problem+json` for errors).
    Json,
}

/// Framework-supplied default format stamped onto route context (e.g. by `cadre-auth`'s
/// `.protected(...)`: `Guard::Bearer` -> `Json`, `Guard::Session`/`Guard::None` -> `Html`).
///
/// Kept distinct from explicit [`Format`] so calling `.format(...)` always takes precedence
/// regardless of whether `.format(...)` is called before or after `.protected(...)`, while
/// calling `.format(...)` twice still fails loudly.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DefaultFormat(pub Format);
