//! Structured client-facing HTTP errors (`Problem`, `FieldError`, `ProblemBody`)
//! rendered cleanly as RFC 9457 `application/problem+json` or strictly HTML-escaped HTML.

use std::{borrow::Cow, fmt};

use http::StatusCode;
use serde::{Deserialize, Serialize};

/// One collected field-level validation error (path + human-readable message).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldError {
    /// Field path (e.g. `"reason"`, `"items[0].amount"`, or `""` for struct-level rules).
    pub field: String,
    /// Human-readable validation failure description.
    pub message: String,
}

impl FieldError {
    /// Creates a new field error entry.
    #[must_use]
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

/// Structured HTTP error carried inside `topcoat::Error` and rendered by [`ErrorLayer`](crate::ErrorLayer)
/// in either RFC 9457 `application/problem+json` or HTML according to the route's [`Format`](crate::Format).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    status: StatusCode,
    code: Cow<'static, str>,
    title: Cow<'static, str>,
    detail: Option<String>,
    errors: Vec<FieldError>,
    correlation_id: Option<String>,
}

impl Problem {
    /// Constructs a `Problem` with an explicit HTTP status, stable machine `code`, and short `title`.
    #[must_use]
    pub fn new(
        status: StatusCode,
        code: impl Into<Cow<'static, str>>,
        title: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            status,
            code: code.into(),
            title: title.into(),
            detail: None,
            errors: Vec::new(),
            correlation_id: None,
        }
    }

    /// `400 Bad Request` problem with machine `code` and client-safe `detail`.
    #[must_use]
    pub fn bad_request(code: impl Into<Cow<'static, str>>, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, "Bad Request").with_detail(detail)
    }

    /// `401 Unauthorized` problem with machine `code` and client-safe `detail`.
    #[must_use]
    pub fn unauthorized(code: impl Into<Cow<'static, str>>, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, code, "Unauthorized").with_detail(detail)
    }

    /// `403 Forbidden` problem with machine `code` and client-safe `detail`.
    #[must_use]
    pub fn forbidden(code: impl Into<Cow<'static, str>>, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, "Forbidden").with_detail(detail)
    }

    /// `404 Not Found` problem with machine `code` and client-safe `detail`.
    #[must_use]
    pub fn not_found(code: impl Into<Cow<'static, str>>, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, "Not Found").with_detail(detail)
    }

    /// `409 Conflict` problem with machine `code` and client-safe `detail`.
    #[must_use]
    pub fn conflict(code: impl Into<Cow<'static, str>>, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, "Conflict").with_detail(detail)
    }

    /// `422 Unprocessable Entity` problem with machine `code` and client-safe `detail`.
    #[must_use]
    pub fn unprocessable(code: impl Into<Cow<'static, str>>, detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            code,
            "Unprocessable Entity",
        )
        .with_detail(detail)
    }

    /// Attaches a client-safe human-readable detail message.
    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Appends one field-level validation error.
    #[must_use]
    pub fn with_field_error(
        mut self,
        field: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        self.errors.push(FieldError::new(field, message));
        self
    }

    /// Attaches a full list of collected field-level validation errors.
    #[must_use]
    pub fn with_errors(mut self, errors: Vec<FieldError>) -> Self {
        self.errors = errors;
        self
    }

    /// Attaches a correlation ID (set automatically on unhandled `500` responses).
    #[must_use]
    pub fn with_correlation_id(mut self, correlation_id: impl Into<String>) -> Self {
        self.correlation_id = Some(correlation_id.into());
        self
    }

    #[must_use]
    pub const fn status(&self) -> StatusCode {
        self.status
    }

    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    #[must_use]
    pub fn errors(&self) -> &[FieldError] {
        &self.errors
    }

    #[must_use]
    pub fn correlation_id(&self) -> Option<&str> {
        self.correlation_id.as_deref()
    }

    /// Builds the serializable RFC 9457 JSON body representation.
    #[must_use]
    pub fn to_body(&self) -> ProblemBody {
        ProblemBody {
            status: self.status.as_u16(),
            code: self.code.to_string(),
            title: self.title.to_string(),
            detail: self.detail.clone(),
            errors: self.errors.clone(),
            correlation_id: self.correlation_id.clone(),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.detail {
            Some(detail) => write!(f, "{} ({}): {detail}", self.status.as_u16(), self.code),
            None => write!(
                f,
                "{} ({}): {}",
                self.status.as_u16(),
                self.code,
                self.title
            ),
        }
    }
}

impl std::error::Error for Problem {}

/// Serializable RFC 9457 `application/problem+json` wire representation.
///
/// Exposed publicly so tests and API clients can deserialize error responses directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProblemBody {
    pub status: u16,
    pub code: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
}

/// Strictly escapes HTML text/attribute special characters (`&`, `<`, `>`, `"`, `'`)
/// so error details, field paths, and dev diagnostics can never cause reflected XSS.
///
/// Exported publicly so custom [`HtmlErrorRenderer`](crate::HtmlErrorRenderer) implementations
/// can safely escape untrusted `Problem` fields (such as decode descriptions and field names).
#[must_use]
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Default strictly escaped HTML renderer for [`Problem`].
pub(crate) fn render_default_html(problem: &Problem) -> String {
    let status = problem.status.as_u16();
    let title = escape_html(problem.title());
    let code = escape_html(problem.code());

    let mut html = String::with_capacity(256);
    html.push_str("<!doctype html><html><head><meta charset=\"utf-8\"><title>");
    html.push_str(&status.to_string());
    html.push(' ');
    html.push_str(&title);
    html.push_str("</title></head><body><main data-problem-code=\"");
    html.push_str(&code);
    html.push_str("\"><h1>");
    html.push_str(&status.to_string());
    html.push(' ');
    html.push_str(&title);
    html.push_str("</h1>");

    if let Some(detail) = problem.detail() {
        html.push_str("<p>");
        html.push_str(&escape_html(detail));
        html.push_str("</p>");
    }

    if !problem.errors().is_empty() {
        html.push_str("<ul data-validation-errors>");
        for err in problem.errors() {
            html.push_str("<li data-field=\"");
            html.push_str(&escape_html(&err.field));
            html.push_str("\">");
            if !err.field.is_empty() {
                html.push_str("<strong>");
                html.push_str(&escape_html(&err.field));
                html.push_str("</strong>: ");
            }
            html.push_str(&escape_html(&err.message));
            html.push_str("</li>");
        }
        html.push_str("</ul>");
    }

    if let Some(cid) = problem.correlation_id() {
        html.push_str("<p data-correlation-id=\"");
        html.push_str(&escape_html(cid));
        html.push_str("\">Reference: ");
        html.push_str(&escape_html(cid));
        html.push_str("</p>");
    }

    html.push_str("</main></body></html>");
    html
}
