//! Starter Kit's Toasty models, typed route identifiers, and challenge helpers.

use std::{fmt, str::FromStr};

use cadre::{
    Error, Result,
    data::{CadreSession, SessionEntryId},
};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use toasty::{Embed, Model};

cadre::id_types!(AccountId, ChallengeId, InertTenantId);

/// Canonical positive integer parameter referencing a managed `CadreSession` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionParam(pub u64);

impl SessionParam {
    #[must_use]
    pub const fn entry_id(self) -> SessionEntryId {
        SessionEntryId(self.0)
    }
}

impl From<SessionEntryId> for SessionParam {
    fn from(id: SessionEntryId) -> Self {
        Self(id.0)
    }
}

impl fmt::Display for SessionParam {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for SessionParam {
    type Err = cadre::InvalidId;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        if !matches!(s.as_bytes().first(), Some(b'1'..=b'9')) {
            return Err(cadre::InvalidId);
        }
        let value: u64 = s.parse().map_err(|_| cadre::InvalidId)?;
        if value == 0 {
            return Err(cadre::InvalidId);
        }
        Ok(Self(value))
    }
}

/// URL-safe opaque single-use challenge token captured in `/verify/{token}` and
/// `/reset-password/{token}`.
///
/// Redacted in `Debug` so challenge secrets are never written to logs.
#[derive(Clone, PartialEq, Eq)]
pub struct ChallengeToken(String);

impl ChallengeToken {
    /// Creates a validated challenge token.
    pub fn parse(raw: impl Into<String>) -> Result<Self> {
        let raw = raw.into();
        if raw.is_empty()
            || raw.len() > 128
            || !raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::msg("invalid challenge token format"));
        }
        Ok(Self(raw))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Computes the SHA-256 hex digest stored in `auth_challenges.token_hash`.
    #[must_use]
    pub fn hash_hex(&self) -> String {
        hash_challenge_token(&self.0)
    }
}

impl fmt::Debug for ChallengeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ChallengeToken([REDACTED])")
    }
}

impl fmt::Display for ChallengeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ChallengeToken {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

/// Persisted appearance preference for an account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Embed)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::System => "Match your operating system appearance automatically.",
            Self::Light => "Warm paper surfaces with crisp dark ink.",
            Self::Dark => "Low-glare slate surfaces tuned for dark environments.",
        }
    }

    #[must_use]
    pub const fn html_class(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::System | Self::Light => "",
        }
    }
}

impl FromStr for Theme {
    type Err = &'static str;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" => Ok(Self::System),
            "light" => Ok(Self::Light),
            "dark" => Ok(Self::Dark),
            _ => Err("theme must be system, light, or dark"),
        }
    }
}

/// Purpose of a single-use opaque account challenge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum ChallengePurpose {
    VerifyEmail,
    PasswordReset,
}

impl ChallengePurpose {
    /// SQL text value matching Toasty's `Embed` enum representation.
    #[must_use]
    pub const fn sql_value(self) -> &'static str {
        match self {
            Self::VerifyEmail => "verify_email",
            Self::PasswordReset => "password_reset",
        }
    }

    /// Challenge lifetime: 24 hours for verification, 30 minutes for password recovery.
    #[must_use]
    pub const fn ttl(self) -> SignedDuration {
        match self {
            Self::VerifyEmail => SignedDuration::from_hours(24),
            Self::PasswordReset => SignedDuration::from_mins(30),
        }
    }
}

/// Personal account record.
#[derive(Clone, Model)]
#[table = "accounts"]
pub struct Account {
    #[key]
    #[auto]
    pub id: AccountId,
    #[unique]
    pub email: String,
    pub display_name: String,
    pub password_hash: String,
    pub verified_at: Option<Timestamp>,
    pub theme: Theme,
    pub deleted_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Account {
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.deleted_at.is_none()
    }

    #[must_use]
    pub fn is_verified(&self) -> bool {
        self.verified_at.is_some()
    }
}

impl cadre::AuthUser for Account {
    type Id = AccountId;

    fn id(&self) -> AccountId {
        self.id
    }

    fn session_auth_hash(&self) -> &[u8] {
        self.password_hash.as_bytes()
    }
}

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("display_name", &self.display_name)
            .field("verified_at", &self.verified_at)
            .field("theme", &self.theme)
            .field("deleted_at", &self.deleted_at)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("password_hash", &"[REDACTED]")
            .finish()
    }
}

/// Hashed single-use challenge tied to an account, normalized email address, and purpose.
#[derive(Clone, Model)]
#[table = "auth_challenges"]
pub struct AuthChallenge {
    #[key]
    #[auto]
    pub id: ChallengeId,
    #[index]
    pub account_id: AccountId,
    pub email: String,
    pub purpose: ChallengePurpose,
    #[unique]
    pub token_hash: String,
    pub expires_at: Timestamp,
    pub consumed_at: Option<Timestamp>,
    pub invalidated_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

impl AuthChallenge {
    /// Checks whether this challenge is still valid for `expected_purpose` and `account` at `now`.
    #[must_use]
    pub fn is_usable_for(
        &self,
        expected_purpose: ChallengePurpose,
        account: &Account,
        now: Timestamp,
    ) -> bool {
        self.purpose == expected_purpose
            && self.account_id == account.id
            && account.is_active()
            && self.email == account.email
            && self.consumed_at.is_none()
            && self.invalidated_at.is_none()
            && now < self.expires_at
    }
}

impl fmt::Debug for AuthChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthChallenge")
            .field("id", &self.id)
            .field("account_id", &self.account_id)
            .field("email", &self.email)
            .field("purpose", &self.purpose)
            .field("token_hash", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .field("consumed_at", &self.consumed_at)
            .field("invalidated_at", &self.invalidated_at)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Wrapper around a framework `CadreSession` row so authorization actions can own a `Resource`.
#[derive(Clone)]
pub struct OwnedSession {
    pub session: CadreSession,
}

/// Normalizes an email address for case-insensitive uniqueness and lookup.
#[must_use]
pub fn normalize_email(raw: &str) -> String {
    raw.trim().to_lowercase()
}

/// Generates a 256-bit random opaque challenge token encoded as 64 lowercase hex characters.
pub fn generate_challenge_token() -> Result<ChallengeToken> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| Error::msg(format!("OS CSPRNG failed: {err}")))?;
    ChallengeToken::parse(hex::encode(bytes))
}

/// Hashes an opaque challenge token with SHA-256 for persistence in `auth_challenges`.
#[must_use]
pub fn hash_challenge_token(raw: &str) -> String {
    format!("{:x}", Sha256::digest(raw.as_bytes()))
}
