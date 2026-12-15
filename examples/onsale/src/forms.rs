use crate::{
    Routes,
    auth::*,
    models::*,
    payments::*,
    sales::*,
    work::{self, Broadcast, Project, Work},
};
use cadre::{
    ActorId, FlashPayload,
    auth::{PasswordHashError, VerifyOutcome},
    data::ToastyErrorExt,
    forms::FlashForm,
    prelude::*,
};
use garde::Validate;
use jiff::Timestamp;
use serde::Deserialize;
use topcoat::router::error::SeeOther;

pub type Inputs = (Db, Session);
type WithWork = (Db, Session, Job<Work>);
async fn done(cx: &Cx, url: RouteUrl<Get>, message: &str) -> Result<SeeOther> {
    Flash::put_redirect(cx, url, FlashPayload::message(message)).await
}

#[derive(Deserialize, Validate)]
pub struct Credentials {
    #[garde(email, length(max = 200))]
    email: String,
    #[garde(length(min = 8, max = 150))]
    password: String,
}
flash_fields!(Credentials{email=>EMAIL} skip {password});

pub async fn sign_in(
    cx: &Cx,
    r: Routes,
    (mut db, auth): Inputs,
    form: FlashForm<Credentials>,
) -> Result<SeeOther> {
    let target = r.login.url_static();
    let input = match form.validate() {
        Ok(x) => x.into_inner(),
        Err(e) => return Flash::redirect_invalid(cx, target, e).await,
    };
    let u = User::filter(User::fields().email().eq(input.email.to_lowercase()))
        .first()
        .exec(&mut db)
        .await?;
    let outcome = cx
        .password_hasher()?
        .verify_password(
            &input.password,
            u.as_ref().map(|u| u.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let (Some(u), VerifyOutcome::Valid { .. }) = (u, outcome) else {
        return Flash::redirect_field_error(
            cx,
            target,
            &input,
            "email",
            "Check your email and password.",
        )
        .await;
    };
    let mut tx = db.begin().await?;
    let current = User::filter(User::fields().id().eq(u.id))
        .filter(User::fields().password_hash().eq(u.password_hash))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(refused)?;
    let cookie = auth.login_in_tx(cx, &mut tx, &current).await?;
    tx.commit_and(cookie).await?;
    Ok(r.events.url_static().see_other())
}
pub async fn signup(
    cx: &Cx,
    r: Routes,
    (mut db, auth): Inputs,
    form: FlashForm<Credentials>,
) -> Result<SeeOther> {
    let target = r.login.url_static();
    let input = match form.validate() {
        Ok(x) => x.into_inner(),
        Err(e) => return Flash::redirect_invalid(cx, target, e).await,
    };
    let hash = cx.password_hasher()?.hash_password(&input.password).await?;
    let mut tx = db.begin().await?;
    let u = match User::create()
        .email(input.email.to_lowercase())
        .password_hash(hash)
        .operator(false)
        .exec(&mut tx)
        .await
    {
        Ok(u) => u,
        Err(e) if e.is_unique_violation() => {
            tx.rollback().await?;
            return Flash::redirect_field_error(
                cx,
                target,
                &input,
                "email",
                "Account exists. Sign in instead.",
            )
            .await;
        }
        Err(e) => return Err(e.into()),
    };
    let cookie = auth.login_in_tx(cx, &mut tx, &u).await?;
    tx.commit_and(cookie).await?;
    Ok(r.events.url_static().see_other())
}
pub async fn logout(cx: &Cx, r: Routes, (mut db, auth): Inputs) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let cookie = auth.logout_in_tx(cx, &mut tx).await?;
    tx.commit_and(cookie).await?;
    Ok(r.events.url_static().see_other())
}

#[derive(Deserialize, Validate)]
pub struct Selection {
    #[garde(range(min = 0, max = 8))]
    floor: i64,
    #[garde(range(min = 0, max = 8))]
    balcony: i64,
    #[garde(length(min = 1, max = 64))]
    key: String,
}
flash_fields!(Selection{floor=>FLOOR=Some(floor.to_string()),balcony=>BALCONY=Some(balcony.to_string())} skip{key});

pub async fn buy(
    cx: &Cx,
    slug: String,
    r: Routes,
    (mut db, auth): Inputs,
    form: FlashForm<Selection>,
) -> Result<SeeOther> {
    let target = r.detail.url(slug.clone())?;
    let input = match form.validate() {
        Ok(x) => x.into_inner(),
        Err(e) => return Flash::redirect_invalid(cx, target, e).await,
    };
    let id = Event::filter(Event::fields().slug().eq(slug))
        .select(Event::fields().id())
        .first()
        .exec(&mut db)
        .await?
        .ok_or_else(missing)?;
    let mut tx = db.begin().await?;
    let show = lock_event(&mut tx, id).await?;
    let uid = auth.user(cx)?.id;
    auth.authorize_in_tx(cx, &mut tx, Personal, &AccessTo::Account(uid))
        .await?;
    let cart = Cart {
        floor: input.floor,
        balcony: input.balcony,
    };
    let h = match reserve(
        &mut tx,
        &show,
        uid,
        &format!("buyer/{uid}"),
        &input.key,
        &cart,
    )
    .await
    {
        Ok(h) => h,
        Err(e) if e.downcast_ref::<Problem>().is_some() => {
            tx.rollback().await?;
            return Flash::redirect_field_error(cx, target, &input, "floor", e.to_string()).await;
        }
        Err(e) => return Err(e),
    };
    tx.commit().await?;
    Ok(r.checkout.url(h.id)?.see_other())
}

#[derive(Deserialize, Validate)]
pub struct Simulator {
    #[garde(length(max = 12))]
    mode: String,
}
pub async fn pay(
    cx: &Cx,
    id: i64,
    r: Routes,
    (mut db, auth, jobs): WithWork,
    form: ValidatedForm<Simulator>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let h = hold(&mut tx, id).await?;
    auth.authorize_in_tx(cx, &mut tx, Personal, &AccessTo::Account(h.payer))
        .await?;
    let mode = form.into_inner().mode;
    let now = tx.now_utc();
    let due = match mode.as_str() {
        "success" | "duplicate" | "failure" => now,
        "delay" => h.until,
        _ => return Err(Problem::bad_request("simulation", "Choose a payment outcome.").into()),
    };
    let success = mode != "failure";
    let input = Capture {
        reference: format!("local/{id}/{}", if success { "charge" } else { "decline" }),
        hold: id,
        amount: h.amount,
        currency: "EUR".into(),
        success,
    };
    let result = receive(&mut tx, &jobs, &input, due).await?;
    if mode == "duplicate" {
        receive(&mut tx, &jobs, &input, due).await?;
    }
    tx.commit().await?;
    let message = match result.as_str() {
        "confirmed" => "Payment confirmed. Tickets are being issued.",
        "scheduled" => {
            "Payment scheduled for the hold deadline. It will be returned automatically."
        }
        "declined" => "Payment declined. Try again before the deadline.",
        _ => "Payment arrived too late. A refund was queued.",
    };
    done(cx, r.checkout.url(id)?, message).await
}

#[derive(Deserialize, Validate)]
pub struct Recipient {
    #[garde(email, length(max = 200))]
    recipient: String,
}
flash_fields!(Recipient{recipient=>RECIPIENT});
pub async fn transfer(
    cx: &Cx,
    id: i64,
    r: Routes,
    (mut db, auth, jobs): WithWork,
    form: FlashForm<Recipient>,
) -> Result<SeeOther> {
    let target = r.tickets.url_static();
    let input = match form.validate() {
        Ok(x) => x.into_inner(),
        Err(e) => return Flash::redirect_invalid(cx, target, e).await,
    };
    let email = input.recipient.to_lowercase();
    let mut tx = db.begin().await?;
    let ticket = lock_ticket(&mut tx, id).await?;
    let account = AccessTo::Account(ticket.owner);
    let proof = auth
        .authorize_in_tx(cx, &mut tx, Personal, &account)
        .await?;
    if ticket.state != "valid" {
        return Err(conflict("Only unused tickets can transfer."));
    }
    if proof.user().email == email {
        tx.rollback().await?;
        return Flash::redirect_field_error(
            cx,
            target,
            &input,
            "recipient",
            "Enter another person's address.",
        )
        .await;
    }
    invalidate_invitations(&mut tx, id).await?;
    Transfer::create()
        .ticket_id(id)
        .sender(ticket.owner)
        .recipient(&email)
        .state("offered")
        .exec(&mut tx)
        .await?;
    work::notify(
        &mut tx,
        &jobs,
        &email,
        "A ticket is waiting. Accept it in My tickets.",
    )
    .await?;
    tx.commit().await?;
    done(
        cx,
        target,
        "Invitation sent. You retain access until acceptance.",
    )
    .await
}
async fn invalidate_invitations(tx: &mut Tx<'_>, id: i64) -> Result<()> {
    Transfer::filter(Transfer::fields().ticket_id().eq(id))
        .filter(Transfer::fields().state().eq("offered"))
        .update()
        .state("cancelled")
        .exec(tx)
        .await?;
    Ok(())
}
pub async fn accept(cx: &Cx, id: i64, r: Routes, (mut db, auth): Inputs) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let tid = Transfer::filter(Transfer::fields().id().eq(id))
        .select(Transfer::fields().ticket_id())
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(missing)?;
    let ticket = lock_ticket(&mut tx, tid).await?;
    let invitation = Transfer::filter(Transfer::fields().id().eq(id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(missing)?;
    let email = AccessTo::Email(invitation.recipient);
    let proof = auth.authorize_in_tx(cx, &mut tx, Personal, &email).await?;
    if ticket.owner != invitation.sender || ticket.state != "valid" || invitation.state != "offered"
    {
        return Err(conflict("This invitation is no longer available."));
    }
    Ticket::filter(Ticket::fields().id().eq(tid))
        .update()
        .owner(proof.user().id)
        .token(token()?)
        .exec(&mut tx)
        .await?;
    Transfer::filter(Transfer::fields().id().eq(id))
        .update()
        .state("accepted")
        .exec(&mut tx)
        .await?;
    tx.commit().await?;
    done(
        cx,
        r.tickets.url_static(),
        "Transfer accepted. The previous token is void.",
    )
    .await
}

#[derive(Deserialize, Validate)]
pub struct NewEvent {
    #[serde(default)]
    #[garde(length(max = 200))]
    staff: String,
    #[garde(length(min = 1, max = 80))]
    title: String,
    #[garde(length(min = 1, max = 100))]
    venue: String,
    #[garde(length(min = 1, max = 500))]
    terms: String,
    #[garde(length(max = 20))]
    opens: String,
    #[garde(length(max = 20))]
    closes: String,
    #[garde(length(max = 20))]
    starts: String,
    #[garde(range(min = 1, max = 1000000))]
    floor_price: i64,
    #[garde(range(min = 1, max = 1000000))]
    balcony_price: i64,
    #[garde(range(min = 1, max = 10000))]
    floor_count: i64,
    #[garde(range(min = 1, max = 10000))]
    balcony_count: i64,
}
flash_fields!(NewEvent{staff=>STAFF,title=>TITLE,venue=>VENUE,terms=>TERMS,opens=>OPENS,closes=>CLOSES,starts=>STARTS,
floor_price=>FLOOR_PRICE=Some(floor_price.to_string()),balcony_price=>BALCONY_PRICE=Some(balcony_price.to_string()),floor_count=>FLOOR_COUNT=Some(floor_count.to_string()),balcony_count=>BALCONY_COUNT=Some(balcony_count.to_string())});
pub async fn create(
    cx: &Cx,
    org: OrgId,
    r: Routes,
    (mut db, auth): Inputs,
    form: FlashForm<NewEvent>,
) -> Result<SeeOther> {
    let target = r.office.url(org)?;
    let f = match form.validate() {
        Ok(x) => x.into_inner(),
        Err(e) => return Flash::redirect_invalid(cx, target, e).await,
    };
    let utc = |s: &str| format!("{s}:00Z").parse::<Timestamp>().ok();
    let now = now_utc(cx)?;
    let times = utc(&f.opens).zip(utc(&f.closes)).zip(utc(&f.starts));
    let Some(((opens, closes), starts)) = times.filter(|((a, b), c)| a < b && b <= c && *b > now)
    else {
        return Flash::redirect_field_error(
            cx,
            target,
            &f,
            "opens",
            "Use UTC minutes. Open before closing, close in the future by showtime.",
        )
        .await;
    };
    let mut tx = db.begin().await?;
    let proof = auth.authorize_tenant_in_tx(cx, &mut tx, Manage).await?;
    let slug = format!("show-{}", token()?);
    let e = Event::create()
        .org_id(*proof.tenant_id())
        .title(&f.title)
        .slug(slug)
        .venue(&f.venue)
        .terms(&f.terms)
        .starts(starts)
        .opens(opens)
        .closes(closes)
        .state("draft")
        .exec(&mut tx)
        .await?;
    if assign_staff(&mut tx, &e, &f.staff.to_lowercase()).await? == 0 && !f.staff.is_empty() {
        tx.rollback().await?;
        return Flash::redirect_field_error(
            cx,
            target,
            &f,
            "staff",
            "Choose a gate member of this organizer or leave blank for the whole crew.",
        )
        .await;
    }
    create_categories(
        &mut tx,
        e.id,
        [
            (f.floor_count, f.floor_price),
            (f.balcony_count, f.balcony_price),
        ],
    )
    .await?;
    tx.commit().await?;
    done(cx, target, "Draft saved. Publish to list this show.").await
}
pub async fn publish(cx: &Cx, ids: (OrgId, i64), r: Routes, inputs: Inputs) -> Result<SeeOther> {
    change(cx, ids, r, inputs, "draft", "published").await
}
pub async fn close(cx: &Cx, ids: (OrgId, i64), r: Routes, inputs: Inputs) -> Result<SeeOther> {
    change(cx, ids, r, inputs, "published", "closed").await
}
async fn change(
    cx: &Cx,
    (org, id): (OrgId, i64),
    r: Routes,
    (mut db, auth): Inputs,
    from: &str,
    to: &str,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let show = lock_event(&mut tx, id).await?;
    auth.authorize_in_tx(cx, &mut tx, ManageEvent, &show)
        .await?;
    if show.state != from {
        return Err(conflict("Show changed. Reload the organizer page."));
    }
    Event::filter(Event::fields().id().eq(id))
        .update()
        .state(to)
        .exec(&mut tx)
        .await?;
    if to == "closed" {
        Hold::filter(Hold::fields().event_id().eq(id))
            .filter(Hold::fields().state().eq("held"))
            .update()
            .state("expired")
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    done(cx, r.office.url(org)?, &format!("Show {to}.")).await
}
#[derive(Deserialize, Validate)]
pub struct Announcement {
    #[garde(length(min = 1, max = 500))]
    message: String,
}
pub async fn notify(
    cx: &Cx,
    (org, id): (OrgId, i64),
    r: Routes,
    (mut db, auth, jobs): (Db, Session, Job<Broadcast>),
    form: ValidatedForm<Announcement>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let e = event(&mut tx, id).await?;
    let proof = auth.authorize_in_tx(cx, &mut tx, ManageEvent, &e).await?;
    jobs.delegated(ActorId::from_display(proof.user().id))
        .enqueue(
            &mut tx,
            Broadcast {
                event_id: id,
                message: form.into_inner().message,
            },
        )
        .await?;
    tx.commit().await?;
    done(cx, r.office.url(org)?, "Buyer announcement queued.").await
}
// A refund is authorized on a ticket in its event. Only the loader builds
// this pair and it holds the ticket lock through the payment request.
struct RefundTarget {
    event: Event,
    ticket: Ticket,
}

impl ScopedResource for RefundTarget {
    type Backend = Backend;
    fn tenant(&self) -> &OrgId {
        &self.event.org_id
    }
}

#[derive(Clone, Copy, Default)]
struct RefundTicket;

impl Action for RefundTicket {
    type On = Write<ByKey<RefundTarget>>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        cx.check_tenant(Manage)
    }
}

impl Load<RefundTicket> for RefundTarget {
    type Input = (i64, i64);
    async fn load(
        tx: &mut Tx<'_>,
        _: &User,
        _: RefundTicket,
        (event_id, ticket_id): Self::Input,
    ) -> Result<Self> {
        let ticket = lock_ticket(tx, ticket_id).await?;
        let event = event(tx, event_id).await?;
        if ticket.event_id != event.id {
            return Err(missing());
        }
        Ok(Self { event, ticket })
    }
}

pub async fn refund(
    cx: &Cx,
    (org, id, tid): (OrgId, i64, i64),
    r: Routes,
    (mut db, auth, jobs): WithWork,
) -> Result<SeeOther> {
    auth.execute(cx, &mut db, (id, tid), refund_ticket, &jobs)
        .await?;
    done(
        cx,
        r.office.url(org)?,
        "Refund queued for the original payer.",
    )
    .await
}

async fn refund_ticket(grant: Proof<'_, '_, RefundTicket>, jobs: &Job<Work>) -> Result<()> {
    let (tx, target, _) = grant.into_parts();
    let t = target.ticket;
    if t.state != "valid" {
        return Err(conflict("Only unused tickets qualify for a refund."));
    }
    let order = Order::filter(Order::fields().id().eq(t.order_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(missing)?;
    let p = Payment::filter(Payment::fields().id().eq(order.payment_id))
        .first()
        .exec(tx)
        .await?
        .ok_or_else(missing)?;
    Ticket::filter(Ticket::fields().id().eq(t.id))
        .update()
        .state("refund pending")
        .exec(tx)
        .await?;
    invalidate_invitations(tx, t.id).await?;
    request_refund(tx, jobs, &p, Some(&t)).await?;
    Ok(())
}

pub async fn gate_access(db: &mut dyn toasty::Executor, user: UserId, id: i64) -> Result<Event> {
    let e = event(db, id).await?;
    if e.state == "draft"
        || Assignment::filter(Assignment::fields().event_id().eq(id))
            .filter(Assignment::fields().user_id().eq(user))
            .first()
            .exec(db)
            .await?
            .is_none()
        || Membership::filter(Membership::fields().org_id().eq(e.org_id))
            .filter(Membership::fields().user_id().eq(user))
            .filter(Membership::fields().role().eq("gate"))
            .first()
            .exec(db)
            .await?
            .is_none()
    {
        return Err(refused());
    }
    Ok(e)
}
#[derive(Deserialize, Validate)]
pub struct Scan {
    #[garde(length(min = 1, max = 64))]
    token: String,
}
pub async fn scan(
    cx: &Cx,
    id: i64,
    r: Routes,
    (mut db, auth): Inputs,
    form: ValidatedForm<Scan>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let uid = auth.user(cx)?.id;
    auth.authorize_in_tx(cx, &mut tx, Personal, &AccessTo::Account(uid))
        .await?;
    gate_access(&mut tx, uid, id).await?;
    let code = form.into_inner().token.trim().to_ascii_lowercase();
    let result = if let Some(row) = Ticket::filter(Ticket::fields().token().eq(&code))
        .first()
        .exec(&mut tx)
        .await?
    {
        let t = lock_ticket(&mut tx, row.id).await?;
        if t.token != code {
            "Void"
        } else if t.event_id != id {
            "Wrong event"
        } else if t.state == "used" {
            "Already used"
        } else if t.state != "valid" {
            "Void"
        } else {
            Ticket::filter(Ticket::fields().id().eq(t.id))
                .update()
                .state("used")
                .exec(&mut tx)
                .await?;
            invalidate_invitations(&mut tx, t.id).await?;
            Admission::create()
                .staff(uid)
                .ticket_id(t.id)
                .scanned(tx.now_utc())
                .exec(&mut tx)
                .await?;
            "Accepted"
        }
    } else {
        "Void"
    };
    tx.commit().await?;
    done(cx, r.gate.url(id)?, result).await
}

pub async fn sync(
    cx: &Cx,
    r: Routes,
    (mut db, auth, jobs, project): (Db, Session, Job<Work>, Job<Project>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    auth.authorize_in_tx(cx, &mut tx, Personal, &AccessTo::Operator)
        .await?;
    work::reconcile(&mut tx, &jobs).await?;
    project.enqueue(&mut tx, Project { rebuild: false }).await?;
    tx.commit().await?;
    done(
        cx,
        r.ops.url_static(),
        "Due payments processed. Pending work and reporting catch-up queued.",
    )
    .await
}
pub async fn rebuild(
    cx: &Cx,
    r: Routes,
    (mut db, auth, project): (Db, Session, Job<Project>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    auth.authorize_in_tx(cx, &mut tx, Personal, &AccessTo::Operator)
        .await?;
    project.enqueue(&mut tx, Project { rebuild: true }).await?;
    tx.commit().await?;
    done(cx, r.ops.url_static(), "Report rebuild queued.").await
}
pub async fn replay(
    cx: &Cx,
    id: i64,
    r: Routes,
    (mut db, auth, jobs): WithWork,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    auth.authorize_in_tx(cx, &mut tx, Personal, &AccessTo::Operator)
        .await?;
    let row = ProviderEvent::filter(ProviderEvent::fields().id().eq(id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(missing)?;
    if row.result == "refunded" {
        return Err(conflict("Refund already confirmed."));
    }
    let result = receive(
        &mut tx,
        &jobs,
        &serde_json::from_str(&row.payload)?,
        row.due,
    )
    .await?;
    tx.commit().await?;
    done(
        cx,
        r.ops.url_static(),
        &format!("Callback replayed • {result}"),
    )
    .await
}
