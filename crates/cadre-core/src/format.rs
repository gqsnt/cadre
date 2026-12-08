//! Authoritative response wire format (`Html` vs. `Json`).

/// Wire format used by error rendering and response formatting on a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    /// Browser HTML (`text/html; charset=utf-8`).
    Html,
    /// Structured JSON / RFC 9457 Problem Details (`application/problem+json` for errors).
    Json,
}
