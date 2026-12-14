use crate::models::*;
use cadre::{
    Action, AuthUser, CredentialGrant, Decision, IdentityLoader, ManagedAuth, Read, Resource,
    Result, Write, auth::TenantAction,
};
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
impl TenantAction for Browse {
    type Backend = Backend;
    type Kind = Read;
    fn decide(self, u: &Account, m: &Member, g: CredentialGrant<'_, Scopes>) -> Decision {
        if u.id == m.account && !matches!(g,CredentialGrant::Bearer(s) if !s.list) {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}
#[derive(Clone, Copy)]
pub enum Change {
    Declare,
    Manage,
}
impl TenantAction for Change {
    type Backend = Backend;
    type Kind = Write;
    fn decide(self, u: &Account, m: &Member, g: CredentialGrant<'_, Scopes>) -> Decision {
        let ok = match self {
            Self::Manage => m.manager && matches!(g, CredentialGrant::Session),
            Self::Declare => !matches!(g,CredentialGrant::Bearer(s) if !s.declare),
        };
        if ok && m.account == u.id {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}
impl Resource for Incident {
    type TenantId = i64;
    fn tenant_id(&self) -> Option<&i64> {
        Some(&self.workspace)
    }
}
#[derive(Clone, Copy)]
pub enum Respond {
    Acknowledge,
    Coordinate,
    Command,
}
impl Action for Respond {
    type Backend = Backend;
    type Resource = Incident;
    type Kind = Write;
    fn decide(
        self,
        u: &Account,
        m: Option<&Member>,
        g: CredentialGrant<'_, Scopes>,
        i: &Incident,
    ) -> Decision {
        let Some(m) = m.filter(|m| m.workspace == i.workspace && m.account == u.id) else {
            return Decision::Hide;
        };
        let ok = match self {
            Self::Acknowledge => !matches!(g,CredentialGrant::Bearer(s) if !s.acknowledge),
            Self::Coordinate => matches!(g, CredentialGrant::Session),
            Self::Command => {
                matches!(g, CredentialGrant::Session) && (m.manager || i.commander == Some(u.id))
            }
        };
        if ok { Decision::Allow } else { Decision::Deny }
    }
}
