//! Backroom identity lookups and authorization rules.

use crate::models::{Membership, Order, OrderStatus, OrgId, Role, User, UserId};
use cadre::{
    Action, CredentialGrant, Decision, DelegatedAction, IdentityLoader, Resource, Result, Write,
};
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

impl Resource for Order {
    type TenantId = OrgId;

    fn tenant_id(&self) -> Option<&OrgId> {
        Some(&self.org_id)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RefundAccess;

impl Action for RefundAccess {
    type Backend = BackroomAuth;
    type Resource = Order;
    type Kind = Write;

    fn decide(
        self,
        _user: &User,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, BearerScopes>,
        _order: &Order,
    ) -> Decision {
        if matches!(grant, CredentialGrant::Bearer(scopes) if !scopes.can_refund) {
            return Decision::Deny;
        }
        match membership.map(|member| member.role) {
            None => Decision::Hide,
            Some(Role::Admin) => Decision::Allow,
            Some(_) => Decision::Deny,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RefundOrder;

impl Action for RefundOrder {
    type Backend = BackroomAuth;
    type Resource = Order;
    type Kind = Write;

    fn decide(
        self,
        user: &User,
        membership: Option<&Membership>,
        grant: CredentialGrant<'_, BearerScopes>,
        order: &Order,
    ) -> Decision {
        match RefundAccess.decide(user, membership, grant, order) {
            Decision::Allow if order.status != OrderStatus::Paid => Decision::Deny,
            decision => decision,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ArchiveOrderAction;

impl Action for ArchiveOrderAction {
    type Backend = BackroomAuth;
    type Resource = Order;
    type Kind = Write;

    fn decide(
        self,
        _user: &User,
        membership: Option<&Membership>,
        _grant: CredentialGrant<'_, BearerScopes>,
        order: &Order,
    ) -> Decision {
        match membership.map(|member| member.role) {
            None => Decision::Hide,
            Some(Role::Admin) if order.status != OrderStatus::Archived => Decision::Allow,
            Some(_) => Decision::Deny,
        }
    }
}

impl DelegatedAction for ArchiveOrderAction {}
