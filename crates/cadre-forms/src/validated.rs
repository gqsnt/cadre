//! `Validated<T>` proof type and collected `ValidationError` over `garde` + Topcoat extractors.

use std::{fmt, ops::Deref};

use cadre_core::VerifiedSignedQuery;
use cadre_route::FromQuery;
use garde::{Report, Validate};
use http::StatusCode;
use serde::de::DeserializeOwned;
use topcoat::{
    Result,
    context::{Cx, try_context},
    router::{
        Body,
        content::{Form, Json},
        error::bad_request,
        request::{FromRequest, uri},
    },
};

use crate::problem::{FieldError, Problem};

/// Collected field validation error produced when `garde::Validate` fails.
///
/// Rendered by [`ErrorLayer`](crate::ErrorLayer) as `422 Unprocessable Entity` for form/JSON
/// bodies and `400 Bad Request` for query strings, preserving **every** failing field path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    status: StatusCode,
    errors: Vec<FieldError>,
}

impl ValidationError {
    /// Builds a `422 Unprocessable Entity` validation error from a `garde::Report`.
    #[must_use]
    pub fn from_body_report(report: Report) -> Self {
        Self::from_report(StatusCode::UNPROCESSABLE_ENTITY, report)
    }

    /// Builds a `400 Bad Request` validation error from a `garde::Report` (for query DTOs).
    #[must_use]
    pub fn from_query_report(report: Report) -> Self {
        Self::from_report(StatusCode::BAD_REQUEST, report)
    }

    fn from_report(status: StatusCode, report: Report) -> Self {
        let errors = report
            .iter()
            .map(|(path, err)| FieldError::new(path.to_string(), err.message()))
            .collect();
        Self { status, errors }
    }

    /// The HTTP status (`422` for body validation, `400` for query validation).
    #[must_use]
    pub const fn status(&self) -> StatusCode {
        self.status
    }

    /// All collected field errors.
    #[must_use]
    pub fn errors(&self) -> &[FieldError] {
        &self.errors
    }

    /// Converts this validation failure into a structured [`Problem`].
    #[must_use]
    pub fn to_problem(&self) -> Problem {
        let (code, title, detail) = if self.status == StatusCode::BAD_REQUEST {
            (
                "invalid_query",
                "Invalid query parameters",
                "One or more query parameters failed validation.",
            )
        } else {
            (
                "validation_failed",
                "Validation failed",
                "One or more submitted fields failed validation.",
            )
        };
        Problem::new(self.status, code, title)
            .with_detail(detail)
            .with_errors(self.errors.clone())
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "validation failed ({} error(s))", self.errors.len())
    }
}

impl std::error::Error for ValidationError {}

/// Unforgeable proof that `T` passed `garde::Validate` when constructed.
///
/// - Private inner field: cannot be constructed unchecked outside `cadre-forms`.
/// - Implements `Deref<Target = T>` and [`into_inner`](Self::into_inner) (consuming ownership ends the proof).
/// - Deliberately omits `DerefMut`, `Deserialize`, and `From<T>`.
/// - Note: like any Rust shared-reference wrapper, `Validated<T>` assumes `T` is plain data
///   without interior mutability (`Cell`/`RefCell`/`Mutex`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validated<T>(T);

impl<T> Deref for Validated<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> AsRef<T> for Validated<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

impl<T> Validated<T> {
    /// Consumes the proof and returns the validated inner value.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.0
    }

    /// Validates an already-constructed `T` synchronously via `garde::Validate` with default context.
    ///
    /// Useful in pure domain/unit tests without a router or Tokio runtime; returns
    /// `422` [`ValidationError`] on failure.
    pub fn check(value: T) -> Result<Self>
    where
        T: Validate,
        T::Context: Default,
    {
        Self::check_with(value, &T::Context::default())
    }

    /// Validates an already-constructed `T` synchronously with an explicit `garde` context
    /// (e.g., per-tenant limits or currency settings); returns `422` [`ValidationError`] on failure.
    pub fn check_with(value: T, ctx: &T::Context) -> Result<Self>
    where
        T: Validate,
    {
        value
            .validate_with(ctx)
            .map_err(ValidationError::from_body_report)?;
        Ok(Self(value))
    }

    /// Extracts an `application/x-www-form-urlencoded` body via Topcoat's [`Form`] extractor
    /// (honoring `BodyLimit` and `Content-Type`) and validates it via `garde`.
    ///
    /// - Malformed / wrong content-type -> `400 Bad Request` (from Topcoat).
    /// - Oversized body -> `413 Payload Too Large` (from Topcoat).
    /// - Validation failure -> `422 Unprocessable Entity` [`ValidationError`] with all field errors.
    pub async fn from_form(cx: &Cx, body: Body) -> Result<Self>
    where
        T: DeserializeOwned + Validate,
        T::Context: Default,
    {
        let Form(value) = Form::<T>::from_request(cx, body).await?;
        Self::check(value)
    }

    /// Extracts an `application/x-www-form-urlencoded` body and validates it with an explicit
    /// `garde` context `ctx`.
    pub async fn from_form_with(cx: &Cx, body: Body, ctx: &T::Context) -> Result<Self>
    where
        T: DeserializeOwned + Validate,
    {
        let Form(value) = Form::<T>::from_request(cx, body).await?;
        Self::check_with(value, ctx)
    }

    /// Extracts an `application/json` body via Topcoat's [`Json`] extractor
    /// (honoring `BodyLimit` and `Content-Type`) and validates it via `garde`.
    ///
    /// - Malformed / wrong content-type -> `400 Bad Request` (from Topcoat).
    /// - Oversized body -> `413 Payload Too Large` (from Topcoat).
    /// - Validation failure -> `422 Unprocessable Entity` [`ValidationError`] with all field errors.
    pub async fn from_json(cx: &Cx, body: Body) -> Result<Self>
    where
        T: DeserializeOwned + Validate,
        T::Context: Default,
    {
        let Json(value) = Json::<T>::from_request(cx, body).await?;
        Self::check(value)
    }

    /// Extracts an `application/json` body and validates it with an explicit `garde` context `ctx`.
    pub async fn from_json_with(cx: &Cx, body: Body, ctx: &T::Context) -> Result<Self>
    where
        T: DeserializeOwned + Validate,
    {
        let Json(value) = Json::<T>::from_request(cx, body).await?;
        Self::check_with(value, ctx)
    }

    /// Extracts and validates query parameters into `T`.
    /// Signed requests use their verified application parameters.
    ///
    /// - Strictly rejects malformed `%XX` escapes and invalid UTF-8 (`400 Bad Request`),
    ///   never silently substituting `U+FFFD` replacement characters.
    /// - Malformed query decoding -> `400 Bad Request`.
    /// - Validation failure -> **`400 Bad Request`** [`ValidationError`] with all collected field
    ///   errors (a `GET` query has no submitted form, so invalid query params are `400`, not `422`).
    pub fn from_query(cx: &Cx) -> Result<Self>
    where
        T: DeserializeOwned + Validate,
        T::Context: Default,
    {
        Self::from_query_with(cx, &T::Context::default())
    }

    /// Extracts and validates the URI query string into `T` with an explicit `garde` context `ctx`.
    pub fn from_query_with(cx: &Cx, ctx: &T::Context) -> Result<Self>
    where
        T: DeserializeOwned + Validate,
    {
        let value: T = if let Some(query) = try_context::<VerifiedSignedQuery>(cx) {
            query
                .deserialize()
                .map_err(|err| bad_request(err.to_string()))?
        } else {
            let raw_query = uri(cx).query().unwrap_or("");
            validate_query_percent_encoding(raw_query)?;
            serde_urlencoded::from_str(raw_query)
                .map_err(|err| bad_request(format!("invalid query parameters: {err}")))?
        };
        value
            .validate_with(ctx)
            .map_err(ValidationError::from_query_report)?;
        Ok(Self(value))
    }
}

/// Axum-style handler parameter extractor for validated `application/x-www-form-urlencoded` bodies.
///
/// Destructure directly in your route handler signature to receive an unforgeable [`Validated<T>`]:
///
/// ```ignore
/// pub async fn login(
///     cx: &Cx,
///     routes: AppRoutes,
///     ValidatedForm(input): ValidatedForm<LoginForm>,
/// ) -> Result<SeeOther>
/// ```
///
/// Because the inner field is [`Validated<T>`] (whose inner `T` is private), `ValidatedForm`
/// cannot be constructed without running `garde::Validate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedForm<T>(pub Validated<T>);

impl<T> Deref for ValidatedForm<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> ValidatedForm<T> {
    /// Unwraps the inner [`Validated<T>`] proof.
    #[must_use]
    pub fn into_validated(self) -> Validated<T> {
        self.0
    }

    /// Consumes the proof and returns the inner value `T`.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.0.into_inner()
    }
}

impl<T> FromRequest for ValidatedForm<T>
where
    T: DeserializeOwned + Validate + Send,
    T::Context: Default,
{
    async fn from_request(cx: &Cx, body: Body) -> Result<Self> {
        Validated::from_form(cx, body).await.map(Self)
    }
}

/// Axum-style handler parameter extractor for validated `application/json` bodies.
///
/// Destructure directly in your route handler signature to receive an unforgeable [`Validated<T>`]:
///
/// ```ignore
/// pub async fn api_refund_json(
///     cx: &Cx,
///     (org_id, order_id): (OrgId, OrderId),
///     ValidatedJson(input): ValidatedJson<ApiRefundInput>,
/// ) -> Result<Json<RefundDto>>
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedJson<T>(pub Validated<T>);

impl<T> Deref for ValidatedJson<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> ValidatedJson<T> {
    /// Unwraps the inner [`Validated<T>`] proof.
    #[must_use]
    pub fn into_validated(self) -> Validated<T> {
        self.0
    }

    /// Consumes the proof and returns the inner value `T`.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.0.into_inner()
    }
}

impl<T> FromRequest for ValidatedJson<T>
where
    T: DeserializeOwned + Validate + Send,
    T::Context: Default,
{
    async fn from_request(cx: &Cx, body: Body) -> Result<Self> {
        Validated::from_json(cx, body).await.map(Self)
    }
}

/// Axum-style handler parameter extractor for validated URI query strings on safe (`GET`/`HEAD`/`OPTIONS`) routes.
///
/// Destructure directly in your handler signature to receive an unforgeable [`Validated<T>`]:
///
/// ```ignore
/// pub async fn search(
///     cx: &Cx,
///     ValidatedQuery(q): ValidatedQuery<ListQuery>,
/// ) -> Result<String>
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedQuery<T>(pub Validated<T>);

impl<T> Deref for ValidatedQuery<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> ValidatedQuery<T> {
    /// Unwraps the inner [`Validated<T>`] proof.
    #[must_use]
    pub fn into_validated(self) -> Validated<T> {
        self.0
    }

    /// Consumes the proof and returns the inner value `T`.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.0.into_inner()
    }
}

impl<T> FromQuery for ValidatedQuery<T>
where
    T: DeserializeOwned + Validate + Send + 'static,
    T::Context: Default,
{
    fn from_query_cx(cx: &Cx) -> Result<Self> {
        Validated::from_query(cx).map(Self)
    }
}

fn validate_query_percent_encoding(raw: &str) -> Result<()> {
    for part in raw.split('&') {
        if part.is_empty() {
            continue;
        }
        match part.split_once('=') {
            Some((k, v)) => {
                validate_form_component_utf8(k)?;
                validate_form_component_utf8(v)?;
            }
            None => validate_form_component_utf8(part)?,
        }
    }
    Ok(())
}

fn validate_form_component_utf8(raw: &str) -> Result<()> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                decoded.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(bad_request("malformed percent-encoding in query string").into());
                }
                let hi = hex_nibble(bytes[i + 1])
                    .ok_or_else(|| bad_request("malformed percent-encoding in query string"))?;
                let lo = hex_nibble(bytes[i + 2])
                    .ok_or_else(|| bad_request("malformed percent-encoding in query string"))?;
                decoded.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                decoded.push(b);
                i += 1;
            }
        }
    }
    if std::str::from_utf8(&decoded).is_err() {
        return Err(bad_request("invalid UTF-8 in query string").into());
    }
    Ok(())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
