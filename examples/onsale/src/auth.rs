use crate::models::*;
use cadre::{AuthUser, Resource, prelude::*};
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
impl cadre::MemberOf<User, OrgId> for Membership {
    fn tenant_for(&self, user: &User) -> Option<&OrgId> {
        (self.user_id == user.id).then_some(&self.org_id)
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
type Organization = Within<Backend>;

#[derive(Clone, Copy)]
pub struct Inspect;
impl Action for Inspect {
    type On = Read<Organization>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.member.role == "manager" && cx.allows(|p| p.read))
    }
}
#[derive(Clone, Copy)]
pub struct Manage;
impl Action for Manage {
    type On = Write<Organization>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.member.role == "manager" && cx.allows(|p| p.reserve))
    }
}
impl ScopedResource for Event {
    type Backend = Backend;
    fn tenant(&self) -> &OrgId {
        &self.org_id
    }
}
#[derive(Clone, Copy)]
pub struct ManageEvent;
impl Action for ManageEvent {
    type On = Write<Event, AllowJobs>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        cx.check_tenant(Manage)
    }
}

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
    type On = Write<Global<Backend, AccessTo>>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        let u = cx.user;
        Decision::allow_if(
            cx.is_session()
                && match cx.target {
                    AccessTo::Account(id) => u.id == *id,
                    AccessTo::Email(email) => u.email == *email,
                    AccessTo::Operator => u.operator,
                },
        )
    }
}
