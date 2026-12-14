//! Persistent operational records and the independently replayable reporting projection.
use cadre::{MigrationFile, MigrationSet, define};
use jiff::Timestamp;
use toasty::Model;

pub struct Analytics;
impl define::Database for Analytics {
    const NAME: &'static str = "analytics";
}

#[derive(Clone, Model)]
#[table = "workspaces"]
#[unique(slug)]
pub struct Workspace {
    #[key]
    #[auto]
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub internal: bool,
}

#[derive(Clone, Model)]
#[table = "accounts"]
#[unique(email)]
pub struct Account {
    #[key]
    #[auto]
    pub id: i64,
    pub name: String,
    pub email: String,
    pub password_hash: String,
}

#[derive(Clone, Model)]
#[table = "members"]
#[unique(workspace, account)]
pub struct Member {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub account: i64,
    pub manager: bool,
}

#[derive(Clone, Model)]
#[table = "teams"]
#[unique(workspace, name)]
pub struct Team {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub name: String,
    pub delay: i64,
}

#[derive(Clone, Model)]
#[table = "services"]
#[unique(integration)]
pub struct ServiceMap {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub name: String,
    pub team: i64,
    pub component: i64,
    pub integration: String,
}

#[derive(Clone, Model)]
#[table = "components"]
#[unique(workspace, name)]
pub struct Component {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub name: String,
}

#[derive(Clone, Model)]
#[table = "shifts"]
pub struct Shift {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub team: i64,
    pub secondary: bool,
    pub account: i64,
    pub starts: Timestamp,
    pub ends: Timestamp,
}

#[derive(Clone, Model)]
#[table = "overrides"]
pub struct Override {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub team: i64,
    pub secondary: bool,
    pub account: i64,
    pub starts: Timestamp,
    pub ends: Timestamp,
}

#[derive(Clone, Model)]
#[table = "destinations"]
#[unique(workspace)]
pub struct Destination {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub channel: String,
    pub online: bool,
}

#[derive(Clone, Model)]
#[table = "incidents"]
pub struct Incident {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub service: i64,
    pub component: i64,
    pub team: i64,
    pub fingerprint: String,
    pub title: String,
    pub phase: String,
    pub severity: i64,
    pub commander: Option<i64>,
    pub opened: Timestamp,
    pub due: Timestamp,
    pub resolved: Option<Timestamp>,
    pub revision: i64,
}

#[derive(Clone, Model)]
#[table = "signals"]
#[unique(integration, event)]
pub struct Signal {
    #[key]
    #[auto]
    pub id: i64,
    pub integration: String,
    pub event: String,
    pub fingerprint: String,
    pub sequence: i64,
    pub episode: Option<i64>,
    pub at: Timestamp,
}

#[derive(Clone, Model)]
#[table = "acknowledgements"]
#[unique(incident)]
pub struct Acknowledgement {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub incident: i64,
    pub account: i64,
    pub at: Timestamp,
}

#[derive(Clone, Model)]
#[table = "timeline"]
#[unique(incident, revision)]
pub struct Entry {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub incident: i64,
    pub actor: String,
    pub at: Timestamp,
    pub previous: String,
    pub phase: String,
    pub revision: i64,
    pub detail: String,
}

#[derive(Clone, Model)]
#[table = "publications"]
#[unique(incident, revision)]
pub struct Publication {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub component: i64,
    pub incident: i64,
    pub at: Timestamp,
    pub actor: String,
    pub summary: String,
    pub impact: i64,
    pub phase: String,
    pub revision: i64,
}

#[derive(Clone, Model)]
#[table = "maintenance"]
pub struct Maintenance {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub component: i64,
    pub starts: Timestamp,
    pub ends: Timestamp,
    pub summary: String,
    pub state: String,
}

#[derive(Clone, Model)]
#[table = "subscriptions"]
#[unique(token)]
pub struct Subscription {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub component: i64,
    pub email: String,
    pub token: String,
    pub confirmed: bool,
    pub expires: Timestamp,
    pub active: bool,
}

#[derive(Clone, Model)]
#[table = "deliveries"]
#[unique(operation)]
pub struct Dispatch {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub incident: i64,
    pub kind: String,
    pub recipient: String,
    pub payload: String,
    pub due: Timestamp,
    pub state: String,
    pub attempts: i64,
    pub subscription: Option<i64>,
    pub operation: String,
}

#[derive(Clone, Model)]
#[table = "attempts"]
pub struct Attempt {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub dispatch: i64,
    pub at: Timestamp,
    pub outcome: String,
    pub recipient: String,
}

#[derive(Clone, Model)]
#[table = "acceptances"]
#[unique(dispatch)]
pub struct Acceptance {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub dispatch: i64,
    pub at: Timestamp,
    pub payload: String,
}

#[derive(Clone, Model)]
#[table = "report_events"]
#[unique(incident, revision)]
pub struct ReportEvent {
    #[key]
    #[auto]
    pub id: i64,
    pub workspace: i64,
    pub component: i64,
    pub incident: i64,
    pub starts: Timestamp,
    pub ends: Option<Timestamp>,
    pub projected: bool,
    pub revision: i64,
}

fn main_models() -> toasty::ModelSet {
    toasty::models!(
        Workspace,
        Account,
        Member,
        Team,
        ServiceMap,
        Component,
        Shift,
        Override,
        Destination,
        Incident,
        Signal,
        Acknowledgement,
        Entry,
        Publication,
        Maintenance,
        Subscription,
        Dispatch,
        Attempt,
        Acceptance,
        ReportEvent
    )
}
pub const MAIN: cadre::Schema = cadre::Schema::postgres(
    main_models,
    MigrationSet::new(&[MigrationFile::new(
        1,
        "initial",
        include_str!("../migrations/main/0001_initial.sql"),
    )]),
);

#[derive(Clone, Model)]
#[table = "projections"]
pub struct Projection {
    #[key]
    pub id: i64,
    pub workspace: i64,
    pub component: i64,
    pub incident: i64,
    pub starts: Timestamp,
    pub ends: Option<Timestamp>,
    pub revision: i64,
}

fn analytics_models() -> toasty::ModelSet {
    toasty::models!(Projection)
}
pub const ANALYTICS: cadre::Schema = cadre::Schema::postgres(
    analytics_models,
    MigrationSet::new(&[MigrationFile::new(
        1,
        "initial",
        include_str!("../migrations/analytics/0001_initial.sql"),
    )]),
);
