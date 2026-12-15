use crate::models::*;
use cadre::{
    AuthUser, Decision, IdentityLoader, ManagedAuth, Result,
    {Action, Check, Read, ScopedResource, Within, Write},
};
type WorkspaceScope = Within<Backend>;
use serde::{Deserialize, Serialize};
use toasty::Executor;
use topcoat::router::error::not_found;

#[derive(Default, Clone)]
pub struct Directory;
pub type Backend = ManagedAuth<Directory>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scopes {
    pub list: bool,
    pub declare: bool,
    pub acknowledge: bool,
}

impl AuthUser for Account {
    type Id = i64;
    fn id(&self) -> i64 {
        self.id
    }
    fn session_auth_hash(&self) -> &[u8] {
        self.password_hash.as_bytes()
    }
}
impl cadre::MemberOf<Account, i64> for Member {
    fn tenant_for(&self, user: &Account) -> Option<&i64> {
        (self.account == user.id).then_some(&self.workspace)
    }
}
impl IdentityLoader for Directory {
    type User = Account;
    type TenantId = i64;
    type Membership = Member;
    type SessionMeta = ();
    type BearerGrant = Scopes;
    async fn load_user(&self, exec: &mut dyn Executor, id: i64) -> Result<Option<Account>> {
        Ok(Account::filter(Account::fields().id().eq(id))
            .first()
            .exec(exec)
            .await?)
    }
    async fn load_membership(
        &self,
        exec: &mut dyn Executor,
        w: &i64,
        u: &Account,
    ) -> Result<Option<Member>> {
        member(exec, *w, u.id).await
    }
}
pub async fn member(exec: &mut dyn Executor, w: i64, user: i64) -> Result<Option<Member>> {
    Ok(Member::filter(Member::fields().workspace().eq(w))
        .filter(Member::fields().account().eq(user))
        .first()
        .exec(exec)
        .await?)
}

// Every application writer takes locks in this order before loading current privileges.
pub async fn lock(tx: &mut cadre::Tx<'_>, w: i64) -> Result<()> {
    if toasty::sql::query("SELECT id FROM workspaces WHERE id = $1 FOR UPDATE")
        .bind(w)
        .exec(tx)
        .await?
        .is_empty()
    {
        return Err(not_found().into());
    }
    toasty::sql::query("SELECT id FROM members WHERE workspace = $1 ORDER BY id FOR SHARE")
        .bind(w)
        .exec(tx)
        .await?;
    Ok(())
}

#[derive(Clone, Copy)]
pub struct Browse;
impl Action for Browse {
    type On = Read<WorkspaceScope>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.allows(|s| s.list))
    }
}
#[derive(Clone, Copy, Default)]
pub struct DeclareIncident;
impl Action for DeclareIncident {
    type On = Write<WorkspaceScope>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.allows(|s| s.declare))
    }
}
#[derive(Clone, Copy, Default)]
pub struct ManageSettings;
impl Action for ManageSettings {
    type On = Write<WorkspaceScope>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        Decision::allow_if(cx.is_session() && cx.member.manager)
    }
}
impl ScopedResource for Incident {
    type Backend = Backend;
    fn tenant(&self) -> &i64 {
        &self.workspace
    }
}
use crate::incidents::{CustomerUpdate, Internal};
fn commands(user: &Account, member: &Member, i: &Incident) -> bool {
    member.manager || i.commander == Some(user.id)
}
impl Action for Internal {
    type On = Write<Incident>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        use Internal::*;
        Decision::allow_if(match self {
            Acknowledge => cx.allows(|s| s.acknowledge),
            Assign | Identify | Monitor | Note => cx.is_session(),
            Preview | Severity => cx.is_session() && commands(cx.user, cx.member, cx.target),
        })
    }
}

impl Action for CustomerUpdate {
    type On = Write<Incident>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        match self {
            CustomerUpdate::Publish | CustomerUpdate::Resolve => {
                Decision::allow_if(cx.is_session() && commands(cx.user, cx.member, cx.target))
            }
        }
    }
}

#[cfg(test)]
#[path = "decision_cases.rs"]
mod decision_cases;
