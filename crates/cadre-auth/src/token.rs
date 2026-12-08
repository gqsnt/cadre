//! Cryptographic token hashing, fallible CSPRNG generation, and constant-time comparison.
//!
//! Raw session and bearer secrets are never persisted or stored in request frames;
//! only their 32-byte SHA-256 hashes travel through `AuthBackend` and `AuthFrame`.

use std::fmt;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use topcoat::{
    Error, Result,
    session::{Token, TokenHash},
};

/// SHA-256 hash of a raw Bearer token, safe to persist and hold in request frames.
///
/// `Debug` is redacted so token hashes cannot leak into logs.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BearerHash([u8; 32]);

impl BearerHash {
    /// Wraps a raw 32-byte SHA-256 digest.
    #[must_use]
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Computes the SHA-256 [`BearerHash`] of a raw Bearer token string.
    #[must_use]
    pub fn from_raw(raw_token: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(raw_token.as_bytes());
        let digest = hasher.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        Self(out)
    }

    /// Returns the underlying 32-byte digest.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Encodes the hash as 64 lowercase hexadecimal characters (for DB storage/lookup).
    #[must_use]
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
}

impl fmt::Debug for BearerHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BearerHash([REDACTED])")
    }
}

/// Encodes a Topcoat [`TokenHash`] as 64 lowercase hexadecimal characters.
#[must_use]
pub fn token_hash_hex(hash: &TokenHash) -> String {
    hex::encode(**hash)
}

/// Generates a fresh 256-bit Topcoat session [`Token`] using fallible OS randomness.
pub fn generate_token() -> Result<Token> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|err| Error::msg(format!("CSPRNG failed while generating token: {err}")))?;
    Ok(Token::new(bytes))
}

/// Generates a fresh 256-bit URL-safe base64 CSRF token using fallible OS randomness.
pub fn generate_csrf_token() -> Result<String> {
    Ok(generate_token()?.encode())
}

/// Constant-time comparison of two secret strings (e.g. CSRF tokens).
#[must_use]
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}
