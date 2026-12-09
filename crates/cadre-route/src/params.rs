//! Flat-ergonomics parameter encoding & decoding (0..=6 captures, zero macros).
//!
//! Type-level parameter lists use Rust's built-in tuple arities (`()`, `(A,)`,
//! `(A, B)`, …, `(A, B, C, D, E, F)`) so every arity is disjoint under Rust
//! coherence, while the user-facing [`Params::Value`] associated type unwraps
//! the single-capture case to bare `A`:
//!
//! - 0 captures: `P = ()`, `Value = ()` (omitted from handler signatures)
//! - 1 capture:  `P = (A,)`, `Value = A` (bare `OrgId`, not `(OrgId,)`)
//! - 2 captures: `P = (A, B)`, `Value = (A, B)`
//! - 3..=6 captures: `(A, B, C)` .. `(A, B, C, D, E, F)`
//!
//! Every single-segment capture uses standard `Display + FromStr + Clone`, so
//! domain ID newtypes (`OrgId`, `OrderId`, …) work without any framework codec trait.

use std::{fmt::Display, str::FromStr};

use topcoat::{Result, router::error::bad_request};

use crate::codec::{UrlError, decode_segment, encode_segment};

mod sealed {
    pub trait Sealed {}
}

/// A single path-segment capture type.
pub trait ParamSegment: Display + FromStr + Clone + Send + Sync + 'static {}

impl<T> ParamSegment for T where T: Display + FromStr + Clone + Send + Sync + 'static {}

/// An ordered sequence of typed path parameters carried by a `Scope<P>` or `Endpoint<M, P>`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a valid `cadre-route` parameter tuple",
    label = "expected `()`, a 1-tuple `(T,)`, or a flat tuple `(A, B, ...)` of up to 6 `ParamSegment` types",
    note = "for a single path parameter, write the 1-tuple `(OrgId,)` in type position (call sites still pass bare `org_id`)"
)]
pub trait Params: sealed::Sealed + Send + Sync + 'static {
    /// The ergonomic value type accepted by [`Endpoint::url`](crate::Endpoint::url)
    /// and returned by [`Endpoint::extract`](crate::Endpoint::extract).
    type Value: Clone + Send + Sync + 'static;

    const ARITY: usize;

    /// Encodes all parameter values in declaration order.
    fn encode(
        value: &Self::Value,
        names: &[&'static str],
        out: &mut Vec<String>,
    ) -> std::result::Result<(), UrlError>;

    /// Decodes all raw wire segments in declaration order.
    fn decode(names: &[&'static str], raw_segments: &[&str]) -> Result<Self::Value>;
}

/// Appends one typed capture `T` to a parameter list `Self`.
#[diagnostic::on_unimplemented(
    message = "cannot append path parameter `{T}` to `{Self}`",
    label = "`cadre-route` supports at most 6 typed path captures per route",
    note = "check that `{T}` implements `Display + FromStr + Clone + Send + Sync + 'static` and that this scope has fewer than 6 captures"
)]
pub trait PushParam<T: ParamSegment>: Params {
    type Output: Params;
}

fn encode_one<T: ParamSegment>(
    name: &'static str,
    value: &T,
) -> std::result::Result<String, UrlError> {
    let formatted = value.to_string();
    let encoded = encode_segment(name, &formatted)?;
    // Verify canonical round-trip against `T::from_str` + `Display` so invalid or non-canonical
    // values (e.g. `OrgId(0)` or leading-zero strings) cannot mint ambiguous or broken URLs.
    let Ok(parsed) = formatted.parse::<T>() else {
        return Err(UrlError::InvalidValue {
            name,
            value: formatted,
        });
    };
    if parsed.to_string() != formatted {
        return Err(UrlError::InvalidValue {
            name,
            value: formatted,
        });
    }
    Ok(encoded)
}

fn decode_one<T: ParamSegment>(name: &'static str, raw: &str) -> Result<T> {
    let decoded = decode_segment(name, raw)?;
    decoded
        .parse::<T>()
        .map_err(|_| bad_request(format!("invalid path parameter `{name}`")).into())
}

// --- 0 captures: () ---

impl sealed::Sealed for () {}

impl Params for () {
    type Value = ();
    const ARITY: usize = 0;

    fn encode(
        _value: &Self::Value,
        _names: &[&'static str],
        _out: &mut Vec<String>,
    ) -> std::result::Result<(), UrlError> {
        Ok(())
    }

    fn decode(_names: &[&'static str], _raw_segments: &[&str]) -> Result<Self::Value> {
        Ok(())
    }
}

impl<T: ParamSegment> PushParam<T> for () {
    type Output = (T,);
}

// --- 1 capture: (A,), Value = bare A ---

impl<A: ParamSegment> sealed::Sealed for (A,) {}

impl<A: ParamSegment> Params for (A,) {
    type Value = A;
    const ARITY: usize = 1;

    fn encode(
        value: &Self::Value,
        names: &[&'static str],
        out: &mut Vec<String>,
    ) -> std::result::Result<(), UrlError> {
        out.push(encode_one(names[0], value)?);
        Ok(())
    }

    fn decode(names: &[&'static str], raw_segments: &[&str]) -> Result<Self::Value> {
        decode_one(names[0], raw_segments[0])
    }
}

impl<A: ParamSegment, B: ParamSegment> PushParam<B> for (A,) {
    type Output = (A, B);
}

// --- 2 captures: (A, B) ---

impl<A: ParamSegment, B: ParamSegment> sealed::Sealed for (A, B) {}

impl<A: ParamSegment, B: ParamSegment> Params for (A, B) {
    type Value = (A, B);
    const ARITY: usize = 2;

    fn encode(
        value: &Self::Value,
        names: &[&'static str],
        out: &mut Vec<String>,
    ) -> std::result::Result<(), UrlError> {
        out.push(encode_one(names[0], &value.0)?);
        out.push(encode_one(names[1], &value.1)?);
        Ok(())
    }

    fn decode(names: &[&'static str], raw_segments: &[&str]) -> Result<Self::Value> {
        Ok((
            decode_one(names[0], raw_segments[0])?,
            decode_one(names[1], raw_segments[1])?,
        ))
    }
}

impl<A: ParamSegment, B: ParamSegment, C: ParamSegment> PushParam<C> for (A, B) {
    type Output = (A, B, C);
}

// --- 3 captures: (A, B, C) ---

impl<A: ParamSegment, B: ParamSegment, C: ParamSegment> sealed::Sealed for (A, B, C) {}

impl<A: ParamSegment, B: ParamSegment, C: ParamSegment> Params for (A, B, C) {
    type Value = (A, B, C);
    const ARITY: usize = 3;

    fn encode(
        value: &Self::Value,
        names: &[&'static str],
        out: &mut Vec<String>,
    ) -> std::result::Result<(), UrlError> {
        out.push(encode_one(names[0], &value.0)?);
        out.push(encode_one(names[1], &value.1)?);
        out.push(encode_one(names[2], &value.2)?);
        Ok(())
    }

    fn decode(names: &[&'static str], raw_segments: &[&str]) -> Result<Self::Value> {
        Ok((
            decode_one(names[0], raw_segments[0])?,
            decode_one(names[1], raw_segments[1])?,
            decode_one(names[2], raw_segments[2])?,
        ))
    }
}

impl<A: ParamSegment, B: ParamSegment, C: ParamSegment, D: ParamSegment> PushParam<D>
    for (A, B, C)
{
    type Output = (A, B, C, D);
}

// --- 4 captures: (A, B, C, D) ---

impl<A: ParamSegment, B: ParamSegment, C: ParamSegment, D: ParamSegment> sealed::Sealed
    for (A, B, C, D)
{
}

impl<A: ParamSegment, B: ParamSegment, C: ParamSegment, D: ParamSegment> Params for (A, B, C, D) {
    type Value = (A, B, C, D);
    const ARITY: usize = 4;

    fn encode(
        value: &Self::Value,
        names: &[&'static str],
        out: &mut Vec<String>,
    ) -> std::result::Result<(), UrlError> {
        out.push(encode_one(names[0], &value.0)?);
        out.push(encode_one(names[1], &value.1)?);
        out.push(encode_one(names[2], &value.2)?);
        out.push(encode_one(names[3], &value.3)?);
        Ok(())
    }

    fn decode(names: &[&'static str], raw_segments: &[&str]) -> Result<Self::Value> {
        Ok((
            decode_one(names[0], raw_segments[0])?,
            decode_one(names[1], raw_segments[1])?,
            decode_one(names[2], raw_segments[2])?,
            decode_one(names[3], raw_segments[3])?,
        ))
    }
}

impl<A: ParamSegment, B: ParamSegment, C: ParamSegment, D: ParamSegment, E: ParamSegment>
    PushParam<E> for (A, B, C, D)
{
    type Output = (A, B, C, D, E);
}

// --- 5 captures: (A, B, C, D, E) ---

impl<A: ParamSegment, B: ParamSegment, C: ParamSegment, D: ParamSegment, E: ParamSegment>
    sealed::Sealed for (A, B, C, D, E)
{
}

impl<A: ParamSegment, B: ParamSegment, C: ParamSegment, D: ParamSegment, E: ParamSegment> Params
    for (A, B, C, D, E)
{
    type Value = (A, B, C, D, E);
    const ARITY: usize = 5;

    fn encode(
        value: &Self::Value,
        names: &[&'static str],
        out: &mut Vec<String>,
    ) -> std::result::Result<(), UrlError> {
        out.push(encode_one(names[0], &value.0)?);
        out.push(encode_one(names[1], &value.1)?);
        out.push(encode_one(names[2], &value.2)?);
        out.push(encode_one(names[3], &value.3)?);
        out.push(encode_one(names[4], &value.4)?);
        Ok(())
    }

    fn decode(names: &[&'static str], raw_segments: &[&str]) -> Result<Self::Value> {
        Ok((
            decode_one(names[0], raw_segments[0])?,
            decode_one(names[1], raw_segments[1])?,
            decode_one(names[2], raw_segments[2])?,
            decode_one(names[3], raw_segments[3])?,
            decode_one(names[4], raw_segments[4])?,
        ))
    }
}

impl<
    A: ParamSegment,
    B: ParamSegment,
    C: ParamSegment,
    D: ParamSegment,
    E: ParamSegment,
    F: ParamSegment,
> PushParam<F> for (A, B, C, D, E)
{
    type Output = (A, B, C, D, E, F);
}

// --- 6 captures: (A, B, C, D, E, F) ---

impl<
    A: ParamSegment,
    B: ParamSegment,
    C: ParamSegment,
    D: ParamSegment,
    E: ParamSegment,
    F: ParamSegment,
> sealed::Sealed for (A, B, C, D, E, F)
{
}

impl<
    A: ParamSegment,
    B: ParamSegment,
    C: ParamSegment,
    D: ParamSegment,
    E: ParamSegment,
    F: ParamSegment,
> Params for (A, B, C, D, E, F)
{
    type Value = (A, B, C, D, E, F);
    const ARITY: usize = 6;

    fn encode(
        value: &Self::Value,
        names: &[&'static str],
        out: &mut Vec<String>,
    ) -> std::result::Result<(), UrlError> {
        out.push(encode_one(names[0], &value.0)?);
        out.push(encode_one(names[1], &value.1)?);
        out.push(encode_one(names[2], &value.2)?);
        out.push(encode_one(names[3], &value.3)?);
        out.push(encode_one(names[4], &value.4)?);
        out.push(encode_one(names[5], &value.5)?);
        Ok(())
    }

    fn decode(names: &[&'static str], raw_segments: &[&str]) -> Result<Self::Value> {
        Ok((
            decode_one(names[0], raw_segments[0])?,
            decode_one(names[1], raw_segments[1])?,
            decode_one(names[2], raw_segments[2])?,
            decode_one(names[3], raw_segments[3])?,
            decode_one(names[4], raw_segments[4])?,
            decode_one(names[5], raw_segments[5])?,
        ))
    }
}
