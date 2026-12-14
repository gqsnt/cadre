use crate::models::*;
use cadre::{
    Action, AuthUser, CredentialGrant, Decision, DelegatedAction, Read, Resource, Write, prelude::*,
};
use serde::{Deserialize, Serialize};
use toasty::Executor;
use topcoat::router::error::not_found;

#[derive(Clone, Default)]
pub struct Loader;
pub type Backend = ManagedAuth<Loader>;
pub type Session = (Db, Auth<Backend>);

#[derive(Clone, Serialize, Deserialize)]
pub struct ScopeGrant {
    pub project: i64,
    pub write: bool,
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
impl IdentityLoader for Loader {
    type User = Account;
    type Membership = Membership;
    type TenantId = i64;
    type BearerGrant = ScopeGrant;
    type SessionMeta = ();
    async fn load_user(&self, exec: &mut dyn Executor, id: i64) -> Result<Option<Account>> {
        Ok(Account::filter_by_id(id).first().exec(exec).await?)
    }
    async fn load_membership(
        &self,
        exec: &mut dyn Executor,
        org: &i64,
        user: &Account,
    ) -> Result<Option<Membership>> {
        Ok(Membership::filter_by_org_and_user(*org, user.id)
            .first()
            .exec(exec)
            .await?)
    }
}

// A resource includes the actor's current project assignment. Org membership
// is independently verified by the managed backend for every write.
pub struct AccessRecord {
    pub project: Project,
    pub seat: Assignment,
}
impl Resource for AccessRecord {
    type TenantId = i64;
    fn tenant_id(&self) -> Option<&i64> {
        Some(&self.project.org)
    }
}
impl AccessRecord {
    pub async fn load(db: &mut dyn Executor, project: Project, user: i64) -> Result<Self> {
        let seat = Assignment::filter_by_project_and_user(project.id, user)
            .first()
            .exec(db)
            .await?
            .filter(|a| a.role != "revoked")
            .ok_or_else(not_found)?;
        Ok(Self { project, seat })
    }
    fn belongs(&self, user: &Account, member: Option<&Membership>) -> bool {
        member.is_some_and(|m| m.org == self.project.org && m.user == user.id)
            && self.seat.user == user.id
            && self.seat.project == self.project.id
    }
}

#[derive(Clone, Copy)]
pub struct Browse;
impl Action for Browse {
    type Backend = Backend;
    type Resource = AccessRecord;
    type Kind = Read;
    fn decide(
        self,
        user: &Account,
        m: Option<&Membership>,
        grant: CredentialGrant<'_, ScopeGrant>,
        r: &AccessRecord,
    ) -> Decision {
        if !r.belongs(user, m) {
            return Decision::Hide;
        }
        if matches!(grant, CredentialGrant::Bearer(g) if g.project != r.project.id) {
            return Decision::Deny;
        }
        Decision::Allow
    }
}

// Keep each write proof specific to its operation. Only draft creation
// accepts a scoped bearer grant, and only managers delegate publication.
fn decide_write(
    user: &Account,
    m: Option<&Membership>,
    grant: CredentialGrant<'_, ScopeGrant>,
    r: &AccessRecord,
    allowed: bool,
    accepts_draft_key: bool,
) -> Decision {
    if !r.belongs(user, m) {
        return Decision::Hide;
    }
    if let CredentialGrant::Bearer(g) = grant
        && (!accepts_draft_key || !g.write || g.project != r.project.id)
    {
        return Decision::Deny;
    }
    if allowed {
        Decision::Allow
    } else {
        Decision::Deny
    }
}

#[derive(Clone, Copy)]
pub struct CreateDraft;
impl Action for CreateDraft {
    type Backend = Backend;
    type Resource = AccessRecord;
    type Kind = Write;
    fn decide(
        self,
        user: &Account,
        m: Option<&Membership>,
        grant: CredentialGrant<'_, ScopeGrant>,
        r: &AccessRecord,
    ) -> Decision {
        decide_write(user, m, grant, r, r.seat.role == "author", true)
    }
}

#[derive(Clone, Copy)]
pub struct EditDraft(pub i64);
impl Action for EditDraft {
    type Backend = Backend;
    type Resource = AccessRecord;
    type Kind = Write;
    fn decide(
        self,
        user: &Account,
        m: Option<&Membership>,
        grant: CredentialGrant<'_, ScopeGrant>,
        r: &AccessRecord,
    ) -> Decision {
        decide_write(
            user,
            m,
            grant,
            r,
            r.seat.role == "author" && self.0 == user.id,
            false,
        )
    }
}

#[derive(Clone, Copy)]
pub struct CastReview(pub i64);
impl Action for CastReview {
    type Backend = Backend;
    type Resource = AccessRecord;
    type Kind = Write;
    fn decide(
        self,
        user: &Account,
        m: Option<&Membership>,
        grant: CredentialGrant<'_, ScopeGrant>,
        r: &AccessRecord,
    ) -> Decision {
        decide_write(
            user,
            m,
            grant,
            r,
            r.seat.role == "reviewer" && self.0 != user.id,
            false,
        )
    }
}

#[derive(Clone, Copy)]
pub struct Administer;
impl Action for Administer {
    type Backend = Backend;
    type Resource = AccessRecord;
    type Kind = Write;
    fn decide(
        self,
        user: &Account,
        m: Option<&Membership>,
        grant: CredentialGrant<'_, ScopeGrant>,
        r: &AccessRecord,
    ) -> Decision {
        decide_write(user, m, grant, r, r.seat.role == "admin", false)
    }
}

#[derive(Clone, Copy)]
pub struct ManageRelease;
impl Action for ManageRelease {
    type Backend = Backend;
    type Resource = AccessRecord;
    type Kind = Write;
    fn decide(
        self,
        user: &Account,
        m: Option<&Membership>,
        grant: CredentialGrant<'_, ScopeGrant>,
        r: &AccessRecord,
    ) -> Decision {
        decide_write(user, m, grant, r, r.seat.role == "manager", false)
    }
}
impl DelegatedAction for ManageRelease {}
