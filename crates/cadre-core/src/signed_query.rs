use std::fmt;

use serde::de::DeserializeOwned;

/// Decoded application query pairs from a verified request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSignedQuery(Vec<(String, String)>);

impl VerifiedSignedQuery {
    #[must_use]
    pub fn new(pairs: Vec<(String, String)>) -> Self {
        Self(pairs)
    }

    #[must_use]
    pub fn pairs(&self) -> &[(String, String)] {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Decodes the verified application query into a DTO.
    pub fn deserialize<T: DeserializeOwned>(&self) -> Result<T, SignedQueryDecodeError> {
        let query = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(&self.0)
            .finish();
        serde_urlencoded::from_str(&query).map_err(|_| SignedQueryDecodeError)
    }
}

/// The verified application query did not match the requested DTO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignedQueryDecodeError;

impl fmt::Display for SignedQueryDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid signed URL application query")
    }
}

impl std::error::Error for SignedQueryDecodeError {}
