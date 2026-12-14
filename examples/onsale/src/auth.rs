use crate::models::*;
use cadre::{
    Action, AuthUser, CredentialGrant, Decision, DelegatedAction, Read, Resource, Write,
    auth::TenantAction, prelude::*,
};
use serde::{Deserialize, Serialize};
use toasty::Executor;

pub type Backend = ManagedAuth<Directory>;
pub type Session = Auth<Backend>;
#[derive(Clone, Default)]
pub struct Directory;

#[derive(Clone, Serialize, Deserialize)]
pub struct Partner {
    pub read: bool,
    pub reserve: bool,
    pub client: String,
}

impl AuthUser for User {
    type Id = UserId;
    fn id(&self) -> UserId {
        self.id
    }
    fn session_auth_hash(&self) -> &[u8] {
        self.password_hash.as_bytes()
    }
}
impl IdentityLoader for Directory {
    type User = User;
    type TenantId = OrgId;
    type Membership = Membership;
    type BearerGrant = Partner;
    type SessionMeta = ();
    async fn load_user(&self, exec: &mut dyn Executor, id: UserId) -> Result<Option<User>> {
        Ok(User::filter(User::fields().id().eq(id))
            .first()
            .exec(exec)
            .await?)
    }
    async fn load_membership(
        &self,
        exec: &mut dyn Executor,
        org: &OrgId,
        u: &User,
    ) -> Result<Option<Membership>> {
        Ok(Membership::filter(Membership::fields().org_id().eq(*org))
            .filter(Membership::fields().user_id().eq(u.id))
            .first()
            .exec(exec)
            .await?)
    }
}
fn allow(ok: bool) -> Decision {
    if ok { Decision::Allow } else { Decision::Deny }
}
#[derive(Clone, Copy)]
pub struct Inspect;
impl TenantAction for Inspect {
    type Backend = Backend;
    type Kind = Read;
    fn decide(self, u: &User, m: &Membership, g: CredentialGrant<'_, Partner>) -> Decision {
        allow(
            u.id == m.user_id
                && m.role == "manager"
                && !matches!(g,CredentialGrant::Bearer(p) if !p.read),
        )
    }
}
#[derive(Clone, Copy)]
pub struct Manage;
impl TenantAction for Manage {
    type Backend = Backend;
    type Kind = Write;
    fn decide(self, u: &User, m: &Membership, g: CredentialGrant<'_, Partner>) -> Decision {
        allow(
            u.id == m.user_id
                && m.role == "manager"
                && !matches!(g,CredentialGrant::Bearer(p) if !p.reserve),
        )
    }
}
impl Resource for Event {
    type TenantId = OrgId;
    fn tenant_id(&self) -> Option<&OrgId> {
        Some(&self.org_id)
    }
}
impl Action for Manage {
    type Backend = Backend;
    type Resource = Event;
    type Kind = Write;
    fn decide(
        self,
        u: &User,
        m: Option<&Membership>,
        g: CredentialGrant<'_, Partner>,
        event: &Event,
    ) -> Decision {
        match m {
            Some(m) if m.org_id == event.org_id => TenantAction::decide(self, u, m, g),
            _ => Decision::Hide,
        }
    }
}
impl DelegatedAction for Manage {}

pub enum AccessTo {
    Account(UserId),
    Email(String),
    Operator,
}
impl Resource for AccessTo {
    type TenantId = OrgId;
    fn tenant_id(&self) -> Option<&OrgId> {
        None
    }
}
#[derive(Clone, Copy)]
pub struct Personal;
impl Action for Personal {
    type Backend = Backend;
    type Resource = AccessTo;
    type Kind = Write;
    fn decide(
        self,
        u: &User,
        _: Option<&Membership>,
        g: CredentialGrant<'_, Partner>,
        target: &Self::Resource,
    ) -> Decision {
        allow(
            matches!(g, CredentialGrant::Session)
                && match target {
                    AccessTo::Account(id) => u.id == *id,
                    AccessTo::Email(email) => u.email == *email,
                    AccessTo::Operator => u.operator,
                },
        )
    }
}
