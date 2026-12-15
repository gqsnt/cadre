use crate::{ReleasePath, models::*};
use cadre::{
    AuthUser, Decision,
    prelude::*,
    {Action, AllowJobs, ByKey, Check, Read, ScopedResource, Write},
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
    pub project: ProjectId,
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
impl cadre::MemberOf<Account, OrgId> for Membership {
    fn tenant_for(&self, user: &Account) -> Option<&OrgId> {
        (self.user == user.id).then_some(&self.org)
    }
}
impl IdentityLoader for Loader {
    type User = Account;
    type Membership = Membership;
    type TenantId = OrgId;
    type BearerGrant = ScopeGrant;
    type SessionMeta = ();
    async fn load_user(&self, exec: &mut dyn Executor, id: i64) -> Result<Option<Account>> {
        Ok(Account::filter_by_id(id).first().exec(exec).await?)
    }
    async fn load_membership(
        &self,
        exec: &mut dyn Executor,
        org: &OrgId,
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
impl ScopedResource for AccessRecord {
    type Backend = Backend;
    fn tenant(&self) -> &OrgId {
        &self.project.org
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
    fn manage(&self, user: &Account, authorized_origin: bool) -> Decision {
        self.permit(user, authorized_origin && self.seat.role == "manager")
    }
    fn permit(&self, user: &Account, condition: bool) -> Decision {
        if self.seat.user != user.id || self.seat.project != self.project.id {
            return Decision::Hide;
        }
        Decision::allow_if(condition)
    }
}

#[derive(Clone, Copy, Default)]
pub struct Browse;
impl Action for Browse {
    type On = Read<AccessRecord>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        let project = &cx.target.project;
        cx.target
            .permit(cx.user, cx.allows(|key| key.project == project.id))
    }
}

#[derive(Clone, Copy, Default)]
pub struct CreateDraft;
impl Action for CreateDraft {
    type On = Write<AccessRecord>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        let access = cx.target;
        access.permit(
            cx.user,
            access.seat.role == "author"
                && cx.allows(|key| key.write && key.project == access.project.id),
        )
    }
}

pub struct DraftTarget {
    access: AccessRecord,
    release: Release,
}
impl DraftTarget {
    async fn lookup(
        tx: &mut Tx<'_>,
        actor: &Account,
        (org, project, id): ReleasePath,
    ) -> Result<Self> {
        let access = crate::domain::writer(tx, org, project, actor.id).await?;
        let release = Release::filter_by_id(id)
            .filter(Release::fields().project().eq(project))
            .first()
            .exec(tx)
            .await?
            .ok_or_else(not_found)?;
        Ok(DraftTarget { access, release })
    }
    pub fn generation(&self) -> i64 {
        self.access.seat.generation
    }
}
// These commands all authorize the same locked aggregate.
type DraftWrite = Write<DraftTarget, ByKey<ReleasePath>>;
impl<A: Action<On = DraftWrite>> Load<A> for DraftTarget {
    async fn load(tx: &mut Tx<'_>, actor: &Account, _: A, path: ReleasePath) -> Result<Self> {
        Self::lookup(tx, actor, path).await
    }
}
impl DraftTarget {
    pub(crate) fn into_release(self) -> (AccessRecord, Release) {
        (self.access, self.release)
    }
    pub fn release(&self) -> &Release {
        &self.release
    }
}
impl ScopedResource for DraftTarget {
    type Backend = Backend;
    fn tenant(&self) -> &OrgId {
        self.access.tenant()
    }
}

#[derive(Clone, Copy, Default)]
pub struct EditDraft;
impl Action for EditDraft {
    type On = DraftWrite;

    fn decide(self, cx: &Check<Self>) -> Decision {
        let DraftTarget { access, release } = cx.target;
        access.permit(
            cx.user,
            cx.is_session()
                && access.seat.role == "author"
                && release.author == cx.user.id
                && release.project == access.project.id,
        )
    }
}

#[derive(Clone, Copy, Default)]
pub struct CastReview;
impl Action for CastReview {
    type On = DraftWrite;

    fn decide(self, cx: &Check<Self>) -> Decision {
        let DraftTarget { access, release } = cx.target;
        access.permit(
            cx.user,
            cx.is_session()
                && access.seat.role == "reviewer"
                && release.author != cx.user.id
                && release.project == access.project.id,
        )
    }
}

#[derive(Clone, Copy, Default)]
pub struct Administer;
impl Load<Administer> for AccessRecord {
    async fn load(
        tx: &mut Tx<'_>,
        actor: &Account,
        _: Administer,
        (org, project): (OrgId, ProjectId),
    ) -> Result<Self> {
        crate::domain::writer(tx, org, project, actor.id).await
    }
}
impl Action for Administer {
    type On = Write<AccessRecord, ByKey<(OrgId, ProjectId)>>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        cx.target
            .permit(cx.user, cx.is_session() && cx.target.seat.role == "admin")
    }
}

#[derive(Clone, Copy)]
pub struct ManageRelease;
impl Action for ManageRelease {
    type On = Write<AccessRecord, AllowJobs>;

    fn decide(self, cx: &Check<Self>) -> Decision {
        cx.target
            .manage(cx.user, cx.is_session() || cx.is_delegated_user())
    }
}

/// Only an interactive manager may create or cancel a publication intent.
#[derive(Clone, Copy, Default)]
pub struct PlanRelease;
impl Action for PlanRelease {
    type On = DraftWrite;
    fn decide(self, cx: &Check<Self>) -> Decision {
        cx.target.access.manage(cx.user, cx.is_session())
    }
}

#[cfg(test)]
#[path = "decision_cases.rs"]
mod decision_cases;
