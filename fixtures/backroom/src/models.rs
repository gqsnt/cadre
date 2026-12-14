//! Backroom's Toasty models, typed IDs, and domain enums.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};

cadre::id_types!(OrgId, UserId, MembershipId, OrderId, RefundId, AuditEventId);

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

impl cadre::AuthUser for User {
    type Id = UserId;

    fn id(&self) -> UserId {
        self.id
    }

    fn session_auth_hash(&self) -> &[u8] {
        self.password_hash.as_bytes()
    }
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

impl cadre::TenantOwned for Order {
    type Id = OrderId;
    type Tenant = OrgId;

    fn in_tenant(
        tenant: Self::Tenant,
        id: Self::Id,
    ) -> toasty::stmt::Query<toasty::stmt::List<Self>> {
        toasty::stmt::Query::all()
            .filter(Self::fields().org_id().eq(tenant))
            .filter(Self::fields().id().eq(id))
    }
}
