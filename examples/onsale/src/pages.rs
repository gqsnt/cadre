use crate::{
    Routes,
    auth::*,
    button::{ButtonVariant, button},
    forms::{Inputs, gate_access},
    models::*,
    sales::*,
};
use cadre::{guest_csrf_token, prelude::*};
use jiff::Timestamp;
use topcoat::view::{BoxView, ViewExt, view};

fn money(cents: i64) -> String {
    let sign = if cents < 0 { "−" } else { "" };
    format!("{sign}€{}.{:02}", cents.abs() / 100, cents.abs() % 100)
}
fn date(t: Timestamp) -> String {
    t.strftime("%d %b %Y · %H:%M UTC").to_string()
}
fn deadline(t: Timestamp) -> String {
    t.strftime("%d %b %Y · %H:%M:%S UTC").to_string()
}
fn shell<'a>(
    cx: &'a Cx,
    r: Routes,
    session: Option<Session>,
    title: &'static str,
    content: BoxView<'a>,
) -> BoxView<'a> {
    view! {
        let flash = cx.flash();
        <html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>(title)" · Onsale"</title><link rel="stylesheet" href=(r.css.url_static())></head>
            <body>
                <header><nav>
                        <a class="brand" href=(r.events.url_static())>"ONSALE"<i>"✳"</i></a>
                        <a href=(r.events.url_static())>"Shows"</a>
                        if let Some(auth)=session {
                            if let Some(user)=auth.try_user(cx) {
                                <a href=(r.tickets.url_static())>"My tickets"</a>
                                if user.operator{<a href=(r.ops.url_static())>"Operations"</a>}
                                <form (r.logout.url_static().form_attrs())>(auth.csrf_field(cx)?)<button class="quiet" type="submit">"Sign out"</button></form>
                            } else {<a class="chip" href=(r.login.url_static())>"Sign in"</a>}
                        }
                </nav></header>
                <main>
                    if let Some(message)=flash.message() {
                        <p class="feedback" role="status" data-result=(message)>(message)</p>
                    }
                    if flash.has_errors() {
                        <section class="warning" role="alert">
                            <strong>"Check these details"</strong>
                            for key in ["","email","password","recipient","staff","floor","balcony","opens","closes","starts","title","venue","terms","floor_price","floor_count","balcony_price","balcony_count"] {
                                for error in flash.errors(key) {<p>(key)" "(error)</p>}
                            }
                        </section>
                    }
                    (content)
                </main>
                <footer><span>"Independent shows · EUR"</span><a href=(r.events.url_static())>"All events ↑"</a></footer>
        </body></html>
    }.boxed()
}
pub fn login(cx: &Cx, r: Routes) -> BoxView<'_> {
    shell(cx, r.clone(), None, "Account", view! {
        let csrf = guest_csrf_token(cx)?;
        <h1>"Your account"</h1>
        <div class="columns">
            for (label,target) in [("Sign in",r.sign_in.url_static()),("Create an account",r.signup.url_static())] {
                <form class="sheet" (target.form_attrs())>
                    <h2>(label)</h2>
                    <input type="hidden" name="_csrf" value=(&csrf)>
                    <label>"Email"<input name="email" type="email" autocomplete="email" value=(cx.flash().old("email").unwrap_or_default()) required=(true)></label>
                    <label>"Password · 8 characters or more"<input name="password" type="password" minlength="8" required=(true)></label>
                    button((label))
                </form>
            }
        </div>
    }.boxed())
}

async fn calendar(db: &mut Db, now: Timestamp) -> Result<Vec<(Event, Vec<(Category, i64)>)>> {
    let mut shows = vec![];
    for e in Event::filter(Event::fields().state().ne("draft"))
        .order_by(Event::fields().starts().asc())
        .exec(db)
        .await?
    {
        let cats = inventory(db, e.id, now).await?;
        shows.push((e, cats));
    }
    Ok(shows)
}
pub fn events(cx: &Cx, r: Routes, (mut db, auth): Inputs) -> BoxView<'_> {
    shell(cx, r.clone(), Some(auth), "Live calendar", view! {
        let now = now_utc(cx)?;
        let shows = calendar(&mut db,now).await?;
        if let Some(u)=auth.try_user(cx) {
            let assigned = Assignment::filter(Assignment::fields().user_id().eq(u.id)).select(Assignment::fields().event_id()).exec(&mut db).await?;
            <div class="bar"><span>(&u.email)</span>
                for m in Membership::filter(Membership::fields().user_id().eq(u.id)).exec(&mut db).await? {
                    if m.role == "manager"{<a class="chip" href=(r.office.url(m.org_id)?)>"Box office →"</a>}
                    if m.role == "gate" {
                        for (e,_) in shows.iter().filter(|(e,_)|e.org_id == m.org_id && assigned.contains(&e.id)) {<a class="chip" href=(r.gate.url(e.id)?)>"Gate · "(&e.title)</a>}
                    }
                }
            </div>
        }
        <div class="mast"><h1>"Live calendar"</h1><p>"General admission"<br>"All times in UTC"</p></div>
        if shows.is_empty() {<p>"No shows announced yet. Check back soon."</p>}
        <div class="lineup">
            for (e,categories) in &shows {
                let sold_out = categories.iter().all(|(_,left)|*left == 0);
                let status = if sold_out{"Sold out"} else {e.status(now)};
                <article class="listing">
                    <a href=(r.detail.url(e.slug.clone())?)>
                    <div class="poster" data-art=((e.id.get()%4).to_string())>
                        <div class="insignia" aria-hidden="true"></div>
                        <span class="stamp">(e.starts.strftime("%d %b").to_string())</span>
                    <h2>(&e.title)</h2></div>
                    <div class="bar"><b>(&e.venue)</b><span class="tag" data-status=(status)>(status)</span></div>
                    <p>(date(e.starts))</p>
                    <p class="sub">"Sale · "(date(e.opens))" – "(date(e.closes))</p>
                    <div class="bar">
                        for (c,left) in categories {<span>(&c.name)" "(money(c.amount))" · "(left)" left"</span>}
                    </div>
                    </a>
                    <details><summary>"Entry & terms"</summary><p>(&e.terms)</p></details>
                </article>
            }
        </div>
    }.boxed())
}
pub fn detail(cx: &Cx, slug: String, r: Routes, (mut db, auth): Inputs) -> BoxView<'_> {
    shell(cx, r.clone(), Some(auth), "Event", view! {
        let now = now_utc(cx)?;
        let e = Event::filter(Event::fields().slug().eq(&slug)).filter(Event::fields().state().ne("draft")).first().exec(&mut db).await?.ok_or_else(missing)?;
        let cats = inventory(&mut db,e.id,now).await?;
        let available = e.open(now) && cats.iter().any(|(_,left)|*left>0);
        <a href=(r.events.url_static())>"← Live calendar"</a>
        <div class="columns">
            <section>
                <div class="poster" data-art=((e.id.get()%4).to_string())><div class="insignia" aria-hidden="true"></div><span class="stamp">(e.starts.strftime("%d %b").to_string())</span><h1>(&e.title)</h1></div>
                <h2>(&e.venue)</h2><p>(date(e.starts))</p><p>(&e.terms)</p>
            </section>
            <section class="sheet">
                <h2>"General admission"</h2>
                <p>"Sale window"<br>(date(e.opens))" – "(date(e.closes))</p>
                if available  &&  auth.try_user(cx).is_some() {
                    <form (r.buy.url(slug)?.form_attrs())>
                        (auth.csrf_field(cx)?)
                        <input type="hidden" name="key" value=(token()?)>
                        for (c,left) in cats {
                            let key = c.name.to_lowercase();
                            <label class="bar"><span>(&c.name)" · "(money(c.amount))" · "(left)" left"</span>
                            <input class="qty" type="number" name=(&key) value=(cx.flash().old(&key).unwrap_or("0")) min="0" max=(left.min(8).to_string()) required=(true)></label>
                        }
                        <p class="sub">"Up to eight tickets. Held for ten minutes or until sales close."</p>
                        button("Reserve tickets →")
                    </form>
                } else {
                    for (c,left) in cats {<p>(&c.name)" · "(money(c.amount))" · "(left)" left"</p>}
                    if available{<a class="chip" href=(r.login.url_static())>"Sign in or join to reserve →"</a>}
                    else if e.open(now){<strong>"Sold out"</strong>}else{<strong>(e.status(now))</strong>}
                }
            </section>
        </div>
    }.boxed())
}

pub fn checkout(cx: &Cx, id: i64, r: Routes, (mut db, auth): Inputs) -> BoxView<'_> {
    shell(cx, r.clone(), Some(auth), "Checkout", view! {
        let h = hold(&mut db,id).await?;
        let _payer = auth.user(cx)?.id.eq(&h.payer).then_some(h.payer).ok_or_else(refused)?;
        let e = event(&mut db,h.event_id).await?;
        let now = now_utc(cx)?;
        <section class="sheet narrow">
            <a href=(r.detail.url(e.slug.clone())?)>"← "(&e.title)</a>
            <h1>"Checkout"</h1>
            <p>"Hold #"(id)" · "(&e.venue)</p>
            let cats = Category::filter(Category::fields().event_id().eq(e.id)).exec(&mut db).await?;
            for line in lines(&mut db,id).await? {
                let c = cats.iter().find(|c|c.id == line.category_id).ok_or_else(missing)?;
                <p class="bar"><span>(line.quantity)" × "(&c.name)" at "(money(line.amount))</span><span>(money(line.quantity*line.amount))</span></p>
            }
            <h2 class="bar"><span>"Total"</span><span>(money(h.amount))</span></h2>
            if h.state == "paid" {
                <strong>"Paid"</strong><p>"Issuance runs in the background."</p>
                <a class="chip" href=(r.tickets.url_static())>"Open my tickets →"</a>
            } else if h.state == "held"  &&  now<h.until  &&  e.open(now) {
                <p>"Pay before "<b>(deadline(h.until))</b></p>
                <form (r.pay.url(id)?.form_attrs())>
                    (auth.csrf_field(cx)?)
                    <label>"Local payment simulator"
                        <select name="mode">
                            <option value="success">"Successful payment"</option>
                            <option value="duplicate">"Duplicate delivery"</option>
                            <option value="failure">"Declined payment"</option>
                            <option value="delay">"Delayed until expiry"</option>
                    </select></label>
                    button("Simulate payment")
                </form>
            } else {<p>"Hold expired. Start a new reservation if tickets remain."</p>}
        </section>
    }.boxed())
}

struct Wallet {
    invitations: Vec<(Transfer, Event, Ticket)>,
    owned: Vec<(Ticket, Event, Category, Option<Transfer>)>,
    receipts: Vec<(Hold, Event, Option<Order>, Vec<Refund>)>,
}
async fn wallet(db: &mut Db, u: &User) -> Result<Wallet> {
    let mut invitations = vec![];
    for invite in Transfer::filter(Transfer::fields().recipient().eq(&u.email))
        .filter(Transfer::fields().state().eq("offered"))
        .exec(db)
        .await?
    {
        let t = Ticket::filter(Ticket::fields().id().eq(invite.ticket_id))
            .first()
            .exec(db)
            .await?
            .ok_or_else(missing)?;
        invitations.push((invite, event(db, t.event_id).await?, t));
    }
    let mut owned = vec![];
    for t in Ticket::filter(Ticket::fields().owner().eq(u.id))
        .order_by(Ticket::fields().id().asc())
        .exec(db)
        .await?
    {
        let e = event(db, t.event_id).await?;
        let c = Category::filter(Category::fields().id().eq(t.category_id))
            .first()
            .exec(db)
            .await?
            .ok_or_else(missing)?;
        let invite = Transfer::filter(Transfer::fields().ticket_id().eq(t.id))
            .filter(Transfer::fields().state().eq("offered"))
            .first()
            .exec(db)
            .await?;
        owned.push((t, e, c, invite));
    }
    let mut receipts = vec![];
    for h in Hold::filter(Hold::fields().payer().eq(u.id))
        .order_by(Hold::fields().id().desc())
        .exec(db)
        .await?
    {
        let e = event(db, h.event_id).await?;
        let order = Order::filter(Order::fields().hold_id().eq(h.id))
            .first()
            .exec(db)
            .await?;
        let refunds = if let Some(o) = &order {
            Refund::filter(Refund::fields().payment_id().eq(o.payment_id))
                .exec(db)
                .await?
        } else {
            vec![]
        };
        receipts.push((h, e, order, refunds));
    }
    Ok(Wallet {
        owned,
        receipts,
        invitations,
    })
}
pub fn tickets(cx: &Cx, r: Routes, (mut db, auth): Inputs) -> BoxView<'_> {
    shell(cx, r.clone(), Some(auth), "My tickets", view! {
        let u = auth.user(cx)?;
        let wallet = wallet(&mut db,u).await?;
        <h1>"My tickets"</h1>
        <p>(&u.email)</p>
        for n in Notice::filter(Notice::fields().recipient().eq(&u.email)).filter(Notice::fields().delivered().eq(true)).exec(&mut db).await? {
            <p class="notice">(n.body)</p>
        }
        for (invite,e,t) in wallet.invitations {
            <form class="sheet" (r.accept.url(invite.id)?.form_attrs())>
                (auth.csrf_field(cx)?)<h2>(&e.title)" · Ticket #"(t.id.get())</h2><p>(date(e.starts))</p>button("Accept transfer")
            </form>
        }
        if wallet.owned.is_empty() {<p>"No tickets in your wallet. After payment, refresh to check issuance."</p>}
        <div class="columns">
            for (t,e,c,invite) in wallet.owned {
                <article class="stub">
                    <div class="bar"><b>"#"(t.id.get())" · "(&c.name)</b><span>(t.state.clone())</span></div>
                    <h2>(&e.title)</h2><p>(&e.venue)" · "(date(e.starts))</p>
                    if t.state == "valid" {
                        <code class="token">(t.token)</code>
                        if let Some(invite)=invite {
                            <p>"Waiting for "(invite.recipient)". A new offer replaces this one."</p>
                        }
                        <form (r.transfer.url(t.id)?.form_attrs())>
                            (auth.csrf_field(cx)?)
                            <label>"Recipient email"<input name="recipient" type="email" value=(cx.flash().old("recipient").unwrap_or_default()) required=(true)></label>
                            button(variant:ButtonVariant::Outline,"Offer transfer")
                        </form>
                    }
                </article>
            }
        </div>
        for sent in Transfer::filter(Transfer::fields().sender().eq(u.id)).filter(Transfer::fields().state().eq("accepted")).exec(&mut db).await? {
            <p>"Ticket #"(sent.ticket_id.get())" transferred to "(sent.recipient)". Your old token is void."</p>
        }
        <h2>"Receipts & holds"</h2>
        if wallet.receipts.is_empty() {<p>"No reservations yet."</p>}
        for (h,e,order,refunds) in wallet.receipts {
            let state = if h.state == "held" && h.until<=now_utc(cx)?{"expired"} else {&h.state};
            <a class="receipt bar" href=(r.checkout.url(h.id)?)><span>"#"(h.id)" "(&e.title)</span><span>(state)" · "(money(h.amount))" →"</span></a>
            if let Some(o)=order {
                <p>"Order #"(o.id)" · " if o.issued{"Issued"}else{"Issuing"}</p>
                for refund in refunds {
                    <p>"Refund "(money(refund.amount))" · " if refund.confirmed{"Confirmed"}else{"Pending"}</p>
                }
            }
        }
    }.boxed())
}

struct Statement {
    show: Event,
    stock: Vec<(Category, i64)>,
    tickets: Vec<Ticket>,
    orders: Vec<(Order, User, i64)>,
    gross: i64,
    returns: i64,
    provider: i64,
}
async fn statements(db: &mut Db, org: OrgId, now: Timestamp) -> Result<Vec<Statement>> {
    let mut result = vec![];
    for show in Event::filter(Event::fields().org_id().eq(org))
        .order_by(Event::fields().id().asc())
        .exec(db)
        .await?
    {
        let stock = inventory(db, show.id, now).await?;
        let tickets = Ticket::filter(Ticket::fields().event_id().eq(show.id))
            .order_by(Ticket::fields().id().asc())
            .exec(db)
            .await?;
        let ledger = Ledger::filter(Ledger::fields().event_id().eq(show.id))
            .exec(db)
            .await?;
        let gross = ledger.iter().map(|l| l.amount.max(0)).sum();
        let returns = ledger.iter().map(|l| l.amount.min(0)).sum();
        let mut orders = vec![];
        let mut provider = 0;
        for h in Hold::filter(Hold::fields().event_id().eq(show.id))
            .exec(db)
            .await?
        {
            for p in Payment::filter(Payment::fields().hold_id().eq(h.id))
                .filter(Payment::fields().currency().eq("EUR"))
                .exec(db)
                .await?
            {
                provider += p.amount;
                for r in Refund::filter(Refund::fields().payment_id().eq(p.id))
                    .filter(Refund::fields().confirmed().eq(true))
                    .exec(db)
                    .await?
                {
                    provider -= r.amount;
                }
            }
            if let Some(o) = Order::filter(Order::fields().hold_id().eq(h.id))
                .first()
                .exec(db)
                .await?
            {
                let u = User::filter(User::fields().id().eq(h.payer))
                    .first()
                    .exec(db)
                    .await?
                    .ok_or_else(missing)?;
                orders.push((o, u, h.amount));
            }
        }
        result.push(Statement {
            show,
            stock,
            tickets,
            orders,
            gross,
            returns,
            provider,
        });
    }
    Ok(result)
}
pub fn office(
    cx: &Cx,
    org: OrgId,
    r: Routes,
    (mut db, auth, mut reports): (Db, Session, Db<Reports>),
) -> BoxView<'_> {
    shell(cx, r.clone(), Some(auth), "Box office", view! {
        let proof = auth.read(cx, Inspect)?;
        let now = now_utc(cx)?;
        let data = statements(&mut db,*proof.tenant_id(),now).await?;
        let projections = Entry::filter(Entry::fields().org_id().eq(org)).exec(&mut reports).await.ok();
        let name = Org::filter(Org::fields().id().eq(org)).first().exec(&mut db).await?.ok_or_else(missing)?;
        <p class="eyebrow">(name.name)" · Organizer #"(org.to_string())</p><h1>"Box office"</h1>
        <details class="sheet" open=(cx.flash().has_errors())>
            <summary>"Create a new show"</summary>
            <form (r.create.url(org)?.form_attrs())>
                (auth.csrf_field(cx)?)
                <div class="columns">
                    for (key,label) in [("title","Show name"),("venue","Venue"),("terms","Entry terms")] {
                        <label>(label)<input name=(key) required=(true) value=(cx.flash().old(key).unwrap_or_default())></label>
                    }
                    <label>"Gate member · blank assigns all staff"<input type="email" name="staff" value=(cx.flash().old("staff").unwrap_or_default())></label>
                    for (key,label) in [("opens","Sales open"),("closes","Sales close"),("starts","Show begins")] {
                        <label>(label)" · UTC"<input type="datetime-local" name=(key) required=(true) value=(cx.flash().old(key).unwrap_or_default())></label>
                    }
                    for (key,label,value) in [("floor_price","Floor · EUR cents","2400"),("floor_count","Floor capacity","100"),("balcony_price","Balcony · EUR cents","3600"),("balcony_count","Balcony capacity","50")] {
                        <label>(label)<input type="number" min="1" name=(key) required=(true) value=(cx.flash().old(key).unwrap_or(value))></label>
                    }
                </div>
                button("Save draft")
            </form>
        </details>
        if data.is_empty() {<p>"No shows yet. Create a draft to start."</p>}
        for s in data {
            let e = &s.show;
            <article class="sheet">
                <div class="bar"><span class="tag">(e.status(now))" · #"(e.id.get())</span>
                    if e.state == "draft" {
                        <form (r.publish.url((org,e.id))?.form_attrs())>(auth.csrf_field(cx)?)button("Publish sale")</form>
                    } else {
                        <a href=(r.detail.url(e.slug.clone())?)>"Public listing →"</a>
                        if e.state == "published" {
                            <form (r.close.url((org,e.id))?.form_attrs())>(auth.csrf_field(cx)?)button(variant: ButtonVariant::Outline, "Close sale")</form>
                        }
                    }
                </div>
                <h2>(&e.title)</h2><p>(&e.venue)" · "(date(e.starts))</p>
                <p class="sub">"Sale · "(date(e.opens))" – "(date(e.closes))</p>
                <div class="scroll"><table>
                        <caption>"Inventory"</caption>
                        <thead><tr><th>"Type"</th><th>"Price"</th><th>"Capacity"</th><th>"Allocated"</th><th>"Held"</th><th>"Free"</th></tr></thead>
                        <tbody>
                            for (c,left) in s.stock {
                                <tr><td>(c.name)</td><td>(money(c.amount))</td><td>(c.capacity)</td><td>(c.sold)</td><td>(c.capacity-c.sold-left)</td><td>(left)</td></tr>
                            }
                </tbody></table></div>
                <div class="scroll"><table>
                        <caption>"Settlement · EUR"</caption>
                        <thead><tr><th>"Sales"</th><th>"Refunds"</th><th>"Net"</th><th>"Provider"</th><th>"Difference"</th><th>"Report"</th></tr></thead>
                        <tbody><tr><td>(money(s.gross))</td><td>(money(s.returns))</td><td>(money(s.gross+s.returns))</td><td>(money(s.provider))</td><td>(money(s.provider-s.gross-s.returns))</td>
                                <td>
                                    if let Some(rows)=&projections{(money(rows.iter().filter(|x|x.event_id == e.id).map(|x|x.amount).sum()))} else {"Offline"}
                </td></tr></tbody></table></div>
                if s.orders.is_empty() {<p>"No orders yet."</p>} else {
                    <h3>"Orders"</h3>
                    for (o,u,amount) in s.orders{<p>"#"(o.id)" · "(u.email)" · "(money(amount))" · " (if o.issued{"Issued"} else {"Issuing"})</p>}
                    for t in s.tickets {
                        <div class="bar"><span>"Ticket #"(t.id.get())" / Order #"(t.order_id)" · "(&t.state)" · "(money(t.amount))</span>
                            if t.state == "valid" {
                                <form (r.refund.url((org,e.id,t.id))?.form_attrs())>(auth.csrf_field(cx)?)button(variant: ButtonVariant::Outline, "Refund ticket")</form>
                            }
                        </div>
                    }
                    <form (r.notify.url((org,e.id))?.form_attrs())>
                        (auth.csrf_field(cx)?)
                        <label>"Announcement to original buyers"<input name="message" maxlength="500" required=(true)></label>
                        button("Notify buyers")
                    </form>
                }
            </article>
        }
    }.boxed())
}

pub fn gate(cx: &Cx, id: EventId, r: Routes, (mut db, auth): Inputs) -> BoxView<'_> {
    shell(cx, r.clone(), Some(auth), "Scanner", view! {
        let e = gate_access(&mut db,auth.user(cx)?.id,id).await?;
        <section class="gate">
            <p class="eyebrow">"Door · "(e.venue)</p>
            <h1>(e.title)</h1>
            <p>(date(e.starts))</p>
            <form (r.scan.url(id)?.form_attrs())>
                (auth.csrf_field(cx)?)
                <label>"Admission token"<input name="token" autocomplete="off" required=(true) maxlength="64" spellcheck="false"></label>
                button("Check admission →")
        </form></section>
    }.boxed())
}

pub fn ops(
    cx: &Cx,
    r: Routes,
    (mut db, auth, mut reports): (Db, Session, Db<Reports>),
) -> BoxView<'_> {
    shell(cx, r.clone(), Some(auth), "Operations", view! {
        let _operator = auth.user(cx)?.operator.then_some(auth.user(cx)?.id).ok_or_else(refused)?;
        let total = Ledger::all().count().exec(&mut db).await?;
        let ack = Acknowledgement::all().count().exec(&mut db).await?;
        let rows = Entry::all().count().exec(&mut reports).await.ok();
        <h1>"Operations"</h1>
        <section class="sheet">
            <h2>"Reporting lag"</h2>
            <p>(total-ack)" awaiting acknowledgement · "(total)" ledger entries · " if let Some(n)=rows{(n)" projected"}else{"Reporting offline"}</p>
            <div class="bar">
                <form (r.sync.url_static().form_attrs())>(auth.csrf_field(cx)?)button("Reconcile & catch up")</form>
                <form (r.rebuild.url_static().form_attrs())>(auth.csrf_field(cx)?)button(variant: ButtonVariant::Outline, "Rebuild report")</form>
        </div></section>
        <h2>"Unmatched captures"</h2>
        let unmatched = Payment::filter(Payment::fields().matched().eq(false)).exec(&mut db).await?;
        if unmatched.is_empty() {<p>"No unmatched payments."</p>}
        for p in unmatched {
            <p>"#"(p.id)" · "(p.reference)" · Hold #"(p.hold_id)" · "(p.amount)" "(p.currency)" minor units"</p>
        }
        <h2>"Refunds"</h2>
        let refunds = Refund::all().order_by(Refund::fields().id().desc()).exec(&mut db).await?;
        if refunds.is_empty() {<p>"No refunds requested."</p>}
        for refund in refunds {
            <div class="bar"><span>(refund.operation)" · Payment #"(refund.payment_id)" · "(refund.amount)" "(refund.currency)" minor units"</span>
            <b>(if refund.confirmed{"Confirmed"}else{"Pending"})</b></div>
        }
        <h2>"Callback history"</h2>
        let rows = ProviderEvent::all().order_by(ProviderEvent::fields().id().desc()).exec(&mut db).await?;
        if rows.is_empty() {<p>"No callbacks received."</p>}
        for row in rows {
            <div class="bar">
                <span>(row.reference)" · "(&row.result)" × "(row.attempts)<br>(deadline(row.due))</span>
                if row.result != "refunded" {
                    <form (r.replay.url(row.id)?.form_attrs())>(auth.csrf_field(cx)?)button(variant: ButtonVariant::Outline, "Replay")</form>
                }
            </div>
        }
    }.boxed())
}
