//! Toasty 0.11.0 models and typed IDs for Backroom.
//!
//! Only crystal-clear standard Rust boundaries live here:
//! - Typed ID newtypes (`#[derive(toasty::Embed)]`) enforcing SQLite's signed `i64` range.
//! - Unit enums (`#[derive(toasty::Embed)]`) for role and order status.
//! - Custom `fmt::Debug` on `User`, `SessionRow`, and `BearerTokenRow` so secrets are never printed.

use std::{fmt, str::FromStr};

use cadre::data::TenantKey;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};
use toasty_core::stmt::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidId;

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("identifier must be a positive integer in SQLite signed range")
    }
}

impl std::error::Error for InvalidId {}

macro_rules! id_type {
    ($name:ident) => {
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Embed,
        )]
        pub struct $name(pub u64);

        impl $name {
            pub fn as_i64(self) -> Result<i64, InvalidId> {
                i64::try_from(self.0).map_err(|_| InvalidId)
            }
        }

        impl TryFrom<u64> for $name {
            type Error = InvalidId;

            fn try_from(value: u64) -> Result<Self, InvalidId> {
                if value == 0 || i64::try_from(value).is_err() {
                    return Err(InvalidId);
                }
                Ok(Self(value))
            }
        }

        impl FromStr for $name {
            type Err = InvalidId;

            fn from_str(s: &str) -> Result<Self, InvalidId> {
                let raw: u64 = s.parse().map_err(|_| InvalidId)?;
                Self::try_from(raw)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

id_type!(OrgId);
id_type!(UserId);
id_type!(MembershipId);
id_type!(SessionId);
id_type!(BearerTokenId);
id_type!(OrderId);
id_type!(RefundId);
id_type!(AuditEventId);

impl TenantKey for OrgId {
    fn to_sql_value(&self) -> topcoat::Result<Value> {
        Ok(Value::from(self.as_i64()?))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum Role {
    Admin,
    Staff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Embed)]
pub enum OrderStatus {
    Paid,
    Refunded,
    Archived,
}

impl OrderStatus {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Paid => "paid",
            Self::Refunded => "refunded",
            Self::Archived => "archived",
        }
    }
}

#[derive(Debug, Clone, Model)]
#[table = "orgs"]
pub struct Org {
    #[key]
    #[auto]
    pub id: OrgId,
    pub name: String,
}

#[derive(Clone, Model)]
#[table = "users"]
pub struct User {
    #[key]
    #[auto]
    pub id: UserId,
    #[unique]
    pub email: String,
    pub name: String,
    pub password_hash: String,
    pub last_login_at: Option<Timestamp>,
}

impl fmt::Debug for User {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("User")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("name", &self.name)
            .field("last_login_at", &self.last_login_at)
            .field("password_hash", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, Model)]
#[table = "memberships"]
pub struct Membership {
    #[key]
    #[auto]
    pub id: MembershipId,
    #[index]
    pub org_id: OrgId,
    #[index]
    pub user_id: UserId,
    pub role: Role,
}

#[derive(Clone, Model)]
#[table = "sessions"]
pub struct SessionRow {
    #[key]
    #[auto]
    pub id: SessionId,
    #[unique]
    pub token_hash: String,
    #[index]
    pub user_id: UserId,
    pub csrf_token: String,
    pub user_agent: String,
    pub expires_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
}

impl fmt::Debug for SessionRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRow")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("token_hash", &"[REDACTED]")
            .field("csrf_token", &"[REDACTED]")
            .field("user_agent", &self.user_agent)
            .field("expires_at", &self.expires_at)
            .field("revoked_at", &self.revoked_at)
            .finish()
    }
}

#[derive(Clone, Model)]
#[table = "bearer_tokens"]
pub struct BearerTokenRow {
    #[key]
    #[auto]
    pub id: BearerTokenId,
    #[unique]
    pub token_hash: String,
    #[index]
    pub user_id: UserId,
    pub can_refund: bool,
    pub revoked_at: Option<Timestamp>,
}

impl fmt::Debug for BearerTokenRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BearerTokenRow")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("token_hash", &"[REDACTED]")
            .field("can_refund", &self.can_refund)
            .field("revoked_at", &self.revoked_at)
            .finish()
    }
}

#[derive(Debug, Clone, Model)]
#[table = "orders"]
pub struct Order {
    #[key]
    #[auto]
    pub id: OrderId,
    #[index]
    pub org_id: OrgId,
    pub reference: String,
    pub status: OrderStatus,
    pub total_cents: i64,
    pub version: i64,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "refunds"]
pub struct Refund {
    #[key]
    #[auto]
    pub id: RefundId,
    #[index]
    pub org_id: OrgId,
    #[index]
    pub order_id: OrderId,
    pub actor_id: UserId,
    pub amount_cents: i64,
    pub reason: String,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Model)]
#[table = "audit_events"]
pub struct AuditEvent {
    #[key]
    #[auto]
    pub id: AuditEventId,
    #[index]
    pub user_id: UserId,
    pub org_id: Option<OrgId>,
    pub action: String,
    pub detail: String,
    pub created_at: Timestamp,
}
