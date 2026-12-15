use cadre::{MigrationFile, MigrationSet, Schema};
use jiff::Timestamp;
use toasty::Model;

cadre::id_types!(OrgId, ProjectId, ReleaseId);
#[derive(Clone, Model)]
#[table = "organizations"]
pub struct Organization {
    #[key]
    #[auto]
    pub id: OrgId,
    #[unique]
    pub name: String,
}
#[derive(Clone, Model)]
#[table = "accounts"]
pub struct Account {
    #[key]
    #[auto]
    pub id: i64,
    pub name: String,
    #[unique]
    pub email: String,
    pub password_hash: String,
}
#[derive(Clone, Model)]
#[table = "memberships"]
#[unique(org, user)]
pub struct Membership {
    #[key]
    #[auto]
    pub id: i64,
    pub org: OrgId,
    pub user: i64,
}
#[derive(Clone, Model)]
#[table = "projects"]
#[unique(org, name)]
pub struct Project {
    #[key]
    #[auto]
    pub id: ProjectId,
    pub org: OrgId,
    pub name: String,
    pub description: String,
    pub public: bool,
    pub connected: bool,
    pub simulate_failure: bool,
}
#[derive(Clone, Model)]
#[table = "assignments"]
#[unique(project, user)]
pub struct Assignment {
    #[key]
    #[auto]
    pub id: i64,
    pub project: ProjectId,
    pub user: i64,
    pub role: String,
    pub generation: i64,
}
#[derive(Clone, Model)]
#[table = "environments"]
#[unique(project, name)]
pub struct Environment {
    #[key]
    #[auto]
    pub id: i64,
    pub project: ProjectId,
    pub name: String,
    pub enabled: bool,
}
#[derive(Clone, Model)]
#[table = "releases"]
pub struct Release {
    #[key]
    #[auto]
    pub id: ReleaseId,
    pub project: ProjectId,
    pub author: i64,
    pub revision: i64,
    pub status: String,
}
#[derive(Clone, Model)]
#[table = "revisions"]
#[unique(release, number)]
pub struct Revision {
    #[key]
    #[auto]
    pub id: i64,
    pub release: ReleaseId,
    pub number: i64,
    pub notes: String,
    pub digest: String,
    pub target: String,
    pub version: String,
    pub created_at: Timestamp,
}
#[derive(Clone, Model)]
#[table = "reviews"]
#[unique(revision, reviewer, generation)]
pub struct Review {
    #[key]
    #[auto]
    pub id: i64,
    pub revision: i64,
    pub reviewer: i64,
    pub generation: i64,
    pub verdict: String,
    pub reason: String,
}
#[derive(Clone, Model)]
#[table = "observations"]
#[unique(project, run_id, attempt, sequence)]
pub struct Observation {
    #[key]
    #[auto]
    pub id: i64,
    pub project: ProjectId,
    pub run_id: i64,
    pub attempt: i64,
    pub sequence: i64,
    pub digest: String,
    pub result: String,
    pub received_at: Timestamp,
}
#[derive(Clone, Model)]
#[table = "intents"]
pub struct Intent {
    #[key]
    #[auto]
    pub id: i64,
    pub project: ProjectId,
    pub release: ReleaseId,
    pub revision: i64,
    pub manager: i64,
    pub generation: i64,
    pub due: Timestamp,
    pub wake: Timestamp,
    pub state: String,
    pub reason: String,
}
#[derive(Clone, Model)]
#[table = "publications"]
#[unique(project, target, version)]
pub struct Publication {
    #[key]
    #[auto]
    pub id: i64,
    pub project: ProjectId,
    #[unique]
    pub release: ReleaseId,
    pub revision: i64,
    pub target: String,
    pub version: String,
    pub notes: String,
    pub digest: String,
    pub published_at: Timestamp,
}
#[derive(Clone, Model)]
#[table = "notices"]
pub struct Notice {
    #[key]
    #[auto]
    pub id: i64,
    pub project: ProjectId,
    #[unique]
    pub publication: i64,
    pub state: String,
    pub attempts: i64,
    pub message: String,
}
#[derive(Clone, Model)]
#[table = "audits"]
pub struct Audit {
    #[key]
    #[auto]
    pub id: i64,
    pub release: ReleaseId,
    pub actor: i64,
    pub event: String,
    pub occurred_at: Timestamp,
}
fn models() -> toasty::ModelSet {
    toasty::models!(
        Organization,
        Account,
        Membership,
        Project,
        Assignment,
        Environment,
        Release,
        Revision,
        Review,
        Observation,
        Intent,
        Publication,
        Notice,
        Audit
    )
}
pub const SCHEMA: Schema = Schema::postgres(
    models,
    MigrationSet::new(&[
        MigrationFile::new(1, "initial", include_str!("../migrations/0001_initial.sql")),
        MigrationFile::new(
            2,
            "integrity",
            include_str!("../migrations/0002_integrity.sql"),
        ),
    ]),
);
