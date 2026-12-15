//! Backroom identity lookups and authorization rules.

use crate::models::{Membership, Order, OrderStatus, OrgId, Role, User, UserId};
use cadre::{Action, AllowJobs, Check, Decision, IdentityLoader, Result, ScopedResource, Write};
use serde::{Deserialize, Serialize};
use toasty::Executor;

pub const SESSION_COOKIE_BASE: &str = "backroom_session";
pub type BackroomAuth = cadre::ManagedAuth<BackroomIdentity>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BearerScopes {
    pub can_refund: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub user_agent: String,
}

#[derive(Clone, Default)]
pub struct BackroomIdentity;

impl cadre::MemberOf<User, OrgId> for Membership {
    fn tenant_for(&self, user: &User) -> Option<&OrgId> {
        (self.user_id == user.id).then_some(&self.org_id)
    }
}
impl IdentityLoader for BackroomIdentity {
    type User = User;
    type TenantId = OrgId;
    type Membership = Membership;
    type BearerGrant = BearerScopes;
    type SessionMeta = SessionMeta;

    async fn load_user(&self, exec: &mut dyn Executor, id: UserId) -> Result<Option<User>> {
        let user = User::filter(User::fields().id().eq(id)).first();
        Ok(user.exec(exec).await?)
    }

    async fn load_membership(
        &self,
        exec: &mut dyn Executor,
        tenant_id: &OrgId,
        user: &User,
    ) -> Result<Option<Membership>> {
        Membership::filter(Membership::fields().org_id().eq(*tenant_id))
            .filter(Membership::fields().user_id().eq(user.id))
            .first()
            .exec(exec)
            .await
            .map_err(Into::into)
    }
}

impl ScopedResource for Order {
    type Backend = BackroomAuth;
    fn tenant(&self) -> &OrgId {
        &self.org_id
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RefundAccess;
impl Action for RefundAccess {
    type On = Write<Order>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.member.role == Role::Admin && cx.allows(|s| s.can_refund))
    }
}
#[derive(Debug, Clone, Copy)]
pub struct RefundOrder;
impl Action for RefundOrder {
    type On = Write<Order>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        RefundAccess
            .decide(cx)
            .require(cx.target.status == OrderStatus::Paid)
    }
}
#[derive(Debug, Clone, Copy)]
pub struct ArchiveOrderAction;
impl Action for ArchiveOrderAction {
    type On = Write<Order, AllowJobs>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(
            cx.member.role == Role::Admin && cx.target.status != OrderStatus::Archived,
        )
    }
}
