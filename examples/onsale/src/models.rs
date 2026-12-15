use cadre::{MigrationFile, MigrationSet, define};
use jiff::Timestamp;
use toasty::Model;
cadre::id_types!(UserId, OrgId, EventId, TicketId, TransferId);

#[derive(Clone, Model)]
#[table = "users"]
pub struct User {
    #[key]
    #[auto]
    pub id: UserId,
    #[unique]
    pub email: String,
    pub password_hash: String,
    pub operator: bool,
}

#[derive(Clone, Model)]
#[table = "orgs"]
pub struct Org {
    #[key]
    #[auto]
    pub id: OrgId,
    #[unique]
    pub name: String,
}

#[derive(Clone, Model)]
#[table = "memberships"]
#[unique(org_id, user_id)]
pub struct Membership {
    #[key]
    #[auto]
    pub id: i64,
    pub org_id: OrgId,
    pub user_id: UserId,
    pub role: String,
}

#[derive(Clone, Model)]
#[table = "events"]
pub struct Event {
    #[key]
    #[auto]
    pub id: EventId,
    pub org_id: OrgId,
    #[unique]
    pub slug: String,
    pub title: String,
    pub venue: String,
    pub terms: String,
    pub starts: Timestamp,
    pub opens: Timestamp,
    pub closes: Timestamp,
    pub state: String,
}

#[derive(Clone, Model)]
#[table = "categories"]
#[unique(event_id, name)]
pub struct Category {
    #[key]
    #[auto]
    pub id: i64,
    pub event_id: EventId,
    pub name: String,
    pub amount: i64,
    pub capacity: i64,
    pub sold: i64,
}

#[derive(Clone, Model)]
#[table = "holds"]
pub struct Hold {
    #[key]
    #[auto]
    pub id: i64,
    pub event_id: EventId,
    pub payer: UserId,
    pub until: Timestamp,
    pub state: String,
    pub amount: i64,
    pub caller: String,
    #[unique]
    pub request_key: String,
    pub fingerprint: String,
}

#[derive(Clone, Model)]
#[table = "lines"]
#[unique(hold_id, category_id)]
pub struct Line {
    #[key]
    #[auto]
    pub id: i64,
    pub hold_id: i64,
    pub category_id: i64,
    pub quantity: i64,
    pub amount: i64,
}

#[derive(Clone, Model)]
#[table = "orders"]
pub struct Order {
    #[key]
    #[auto]
    pub id: i64,
    #[unique]
    pub hold_id: i64,
    #[unique]
    pub payment_id: i64,
    pub issued: bool,
}

#[derive(Clone, Model)]
#[table = "callbacks"]
pub struct ProviderEvent {
    #[key]
    #[auto]
    pub id: i64,
    #[unique]
    pub reference: String,
    pub payload: String,
    pub due: Timestamp,
    pub result: String,
    pub attempts: i64,
}

#[derive(Clone, Model)]
#[table = "payments"]
pub struct Payment {
    #[key]
    #[auto]
    pub id: i64,
    #[unique]
    pub reference: String,
    pub hold_id: i64,
    pub amount: i64,
    pub currency: String,
    pub matched: bool,
}

#[derive(Clone, Model)]
#[table = "tickets"]
pub struct Ticket {
    #[key]
    #[auto]
    pub id: TicketId,
    pub event_id: EventId,
    pub order_id: i64,
    pub category_id: i64,
    pub owner: UserId,
    #[unique]
    pub token: String,
    pub state: String,
    pub amount: i64,
}

#[derive(Clone, Model)]
#[table = "transfers"]
pub struct Transfer {
    #[key]
    #[auto]
    pub id: TransferId,
    pub ticket_id: TicketId,
    pub sender: UserId,
    pub recipient: String,
    pub state: String,
}

#[derive(Clone, Model)]
#[table = "admissions"]
pub struct Admission {
    #[key]
    #[auto]
    pub id: i64,
    #[unique]
    pub ticket_id: TicketId,
    pub staff: UserId,
    pub scanned: Timestamp,
}

#[derive(Clone, Model)]
#[table = "refunds"]
pub struct Refund {
    #[key]
    #[auto]
    pub id: i64,
    #[unique]
    pub operation: String,
    pub payment_id: i64,
    pub ticket_id: Option<TicketId>,
    pub amount: i64,
    pub currency: String,
    pub confirmed: bool,
}

#[derive(Clone, Model)]
#[table = "ledger"]
pub struct Ledger {
    #[key]
    #[auto]
    pub id: i64,
    pub org_id: OrgId,
    pub event_id: EventId,
    #[unique]
    pub operation: String,
    pub amount: i64,
    pub recorded: Timestamp,
}

#[derive(Clone, Model)]
#[table = "acknowledgements"]
pub struct Acknowledgement {
    #[key]
    #[auto]
    pub id: i64,
    #[unique]
    pub ledger_id: i64,
}

#[derive(Clone, Model)]
#[table = "notices"]
pub struct Notice {
    #[key]
    #[auto]
    pub id: i64,
    pub recipient: String,
    pub body: String,
    pub delivered: bool,
}

#[derive(Clone, Model)]
#[table = "broadcasts"]
pub struct Sent {
    #[key]
    #[auto]
    pub id: i64,
    #[unique]
    pub operation: String,
}
#[derive(Clone, Model)]
#[table = "assignments"]
#[unique(event_id, user_id)]
pub struct Assignment {
    #[key]
    #[auto]
    pub id: i64,
    pub event_id: EventId,
    pub user_id: UserId,
}

pub const MAIN: cadre::Schema = cadre::Schema::postgres(
    || {
        toasty::models!(
            User,
            Org,
            Membership,
            Event,
            Category,
            Hold,
            Line,
            Order,
            ProviderEvent,
            Payment,
            Ticket,
            Transfer,
            Admission,
            Refund,
            Ledger,
            Acknowledgement,
            Notice,
            Sent,
            Assignment
        )
    },
    MigrationSet::new(&[
        MigrationFile::new(
            1,
            "initial",
            include_str!("../migrations/main/0001_initial.sql"),
        ),
        MigrationFile::new(2, "gate", include_str!("../migrations/main/0002_gate.sql")),
    ]),
);
#[derive(Clone, Model)]
#[table = "entries"]
pub struct Entry {
    #[key]
    pub id: i64,
    pub org_id: OrgId,
    pub event_id: EventId,
    #[unique]
    pub operation: String,
    pub amount: i64,
    pub recorded: Timestamp,
}

pub const ANALYTICS: cadre::Schema = cadre::Schema::postgres(
    || toasty::models!(Entry),
    MigrationSet::new(&[MigrationFile::new(
        1,
        "initial",
        include_str!("../migrations/analytics/0001_initial.sql"),
    )]),
);

pub struct Reports;
impl define::Database for Reports {
    const NAME: &'static str = "analytics";
}
