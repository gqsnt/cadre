use crate::{
    Routes,
    auth::*,
    button::button,
    incidents::Conflict,
    models::*,
    pages::{Session, accounts, head, nav, stamp, workspace},
    work::*,
};
use cadre::{FlashPayload, prelude::*};
use garde::Validate;
use jiff::{SignedDuration as D, Timestamp};
use serde::Deserialize;
use topcoat::{
    router::error::{SeeOther, bad_request, forbidden, not_found},
    view::{BoxView, ViewExt, view},
};

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Team,
    Mapping,
    Shift,
    Override,
    Maintenance,
    Destination,
    RemoveShift,
    RemoveOverride,
    RemoveMaintenance,
}

#[derive(Deserialize, Validate)]
pub struct Edit {
    #[garde(skip)]
    kind: Kind,
    #[garde(range(min = 1))]
    id: Option<i64>,
    #[garde(length(max = 140))]
    text: Option<String>,
    #[garde(range(min = 1, max = 120))]
    delay: Option<i64>,
    #[garde(range(min = 1))]
    component: Option<i64>,
    #[garde(range(min = 1))]
    team: Option<i64>,
    #[garde(range(min = 1))]
    account: Option<i64>,
    #[garde(skip)]
    secondary: Option<bool>,
    #[garde(skip)]
    online: Option<bool>,
    #[garde(length(max = 24))]
    starts: Option<String>,
    #[garde(length(max = 24))]
    ends: Option<String>,
}
fn required<T>(v: Option<T>) -> Result<T> {
    v.ok_or_else(|| bad_request("Complete all fields").into())
}
fn interval(e: &Edit) -> Result<(Timestamp, Timestamp)> {
    let parse = |s: &str| {
        jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M", s)
            .and_then(|dt| dt.in_tz("UTC"))
            .map(|z| z.timestamp())
            .map_err(|_| bad_request("Choose a UTC date and minute"))
    };
    let start = parse(required(e.starts.as_deref())?)?;
    let end = parse(required(e.ends.as_deref())?)?;
    if end <= start {
        return Err(Conflict("End time must be after start time.").into());
    }
    Ok((start, end))
}

async fn apply(tx: &mut Tx<'_>, proof: TenantProof<'_, Change>, e: &Edit) -> Result<()> {
    let w = *proof.tenant_id();
    if let Some(t) = e.team {
        Team::filter(Team::fields().workspace().eq(w))
            .filter(Team::fields().id().eq(t))
            .first()
            .exec(tx)
            .await?
            .ok_or_else(not_found)?;
    }
    if let Some(c) = e.component {
        Component::filter(Component::fields().workspace().eq(w))
            .filter(Component::fields().id().eq(c))
            .first()
            .exec(tx)
            .await?
            .ok_or_else(not_found)?;
    }
    let text = || required(e.text.as_deref().map(str::trim).filter(|s| !s.is_empty()));
    match e.kind {
        Kind::Team => {
            let id = required(e.team)?;
            let name = text()?;
            if Team::filter(Team::fields().workspace().eq(w))
                .filter(Team::fields().name().eq(name))
                .first()
                .exec(tx)
                .await?
                .is_some_and(|t| t.id != id)
            {
                return Err(Conflict("A team already uses this name. Choose another.").into());
            }
            Team::filter(Team::fields().id().eq(id))
                .update()
                .name(name)
                .delay(required(e.delay)?)
                .exec(tx)
                .await?;
        }
        Kind::Mapping => {
            let id = required(e.id)?;
            ServiceMap::filter(ServiceMap::fields().workspace().eq(w))
                .filter(ServiceMap::fields().id().eq(id))
                .first()
                .exec(tx)
                .await?
                .ok_or_else(not_found)?;
            ServiceMap::filter(ServiceMap::fields().id().eq(id))
                .update()
                .team(required(e.team)?)
                .component(required(e.component)?)
                .exec(tx)
                .await?;
        }
        Kind::Destination => {
            Destination::filter(Destination::fields().workspace().eq(w))
                .update()
                .channel(text()?)
                .online(required(e.online)?)
                .exec(tx)
                .await?;
        }
        Kind::Shift | Kind::Override => {
            let account = required(e.account)?;
            member(tx, w, account).await?.ok_or_else(not_found)?;
            let (start, end) = interval(e)?;
            if matches!(e.kind, Kind::Shift) {
                Shift::create()
                    .workspace(w)
                    .team(required(e.team)?)
                    .account(account)
                    .secondary(required(e.secondary)?)
                    .starts(start)
                    .ends(end)
                    .exec(tx)
                    .await?;
            } else {
                Override::create()
                    .workspace(w)
                    .team(required(e.team)?)
                    .account(account)
                    .secondary(required(e.secondary)?)
                    .starts(start)
                    .ends(end)
                    .exec(tx)
                    .await?;
            }
        }
        Kind::Maintenance => {
            let (start, end) = interval(e)?;
            if end <= tx.now_utc() {
                return Err(Conflict("Choose an end time in the future.").into());
            }
            Maintenance::create()
                .workspace(w)
                .component(required(e.component)?)
                .starts(start)
                .ends(end)
                .summary(text()?)
                .state(if start <= tx.now_utc() {
                    "in progress"
                } else {
                    "scheduled"
                })
                .exec(tx)
                .await?;
        }
        Kind::RemoveShift => {
            let id = required(e.id)?;
            let f = Shift::fields();
            Shift::filter(f.workspace().eq(w))
                .filter(f.id().eq(id))
                .first()
                .exec(tx)
                .await?
                .ok_or_else(not_found)?;
            Shift::filter(f.workspace().eq(w))
                .filter(f.id().eq(id))
                .delete()
                .exec(tx)
                .await?;
        }
        Kind::RemoveOverride => {
            let id = required(e.id)?;
            let f = Override::fields();
            Override::filter(f.workspace().eq(w))
                .filter(f.id().eq(id))
                .first()
                .exec(tx)
                .await?
                .ok_or_else(not_found)?;
            Override::filter(f.workspace().eq(w))
                .filter(f.id().eq(id))
                .delete()
                .exec(tx)
                .await?;
        }
        Kind::RemoveMaintenance => {
            let id = required(e.id)?;
            let f = Maintenance::fields();
            let m = Maintenance::filter(f.workspace().eq(w))
                .filter(f.id().eq(id))
                .first()
                .exec(tx)
                .await?
                .ok_or_else(not_found)?;
            if m.starts <= tx.now_utc() {
                return Err(Conflict("Only future work can be cancelled.").into());
            }
            Maintenance::filter(f.workspace().eq(w))
                .filter(f.id().eq(id))
                .delete()
                .exec(tx)
                .await?;
        }
    }
    Ok(())
}
pub async fn edit(
    cx: &Cx,
    w: i64,
    r: Routes,
    (mut db, auth): Session,
    ValidatedForm(e): ValidatedForm<Edit>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    lock(&mut tx, w).await?;
    let proof = auth
        .authorize_tenant_in_tx(cx, &mut tx, Change::Manage)
        .await?;
    apply(&mut tx, proof, &e).await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        r.config.url(w)?,
        FlashPayload::message("Settings saved."),
    )
    .await
}
fn window(cx: &Cx) -> BoxView<'_> {
    view! {
        <label>"Start · UTC"<input type="datetime-local" name="starts" required=(true)></label>
        <label>"End · UTC"<input type="datetime-local" name="ends" required=(true)></label>
    }
    .boxed()
}
pub fn config(cx: &Cx, w: i64, r: Routes, (mut db, auth): Session) -> BoxView<'_> {
    view!{
        let _manager=auth.membership(cx)?.manager.then_some(true).ok_or_else(forbidden)?;
        let site=workspace(&mut db,w).await?;
        let url=r.edit.url(w)?;
        let teams=Team::filter(Team::fields().workspace().eq(w)).exec(&mut db).await?;
        let components=Component::filter(Component::fields().workspace().eq(w)).exec(&mut db).await?;
        let services=ServiceMap::filter(ServiceMap::fields().workspace().eq(w)).exec(&mut db).await?;
        let dest=Destination::filter(Destination::fields().workspace().eq(w)).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let shifts=Shift::filter(Shift::fields().workspace().eq(w)).exec(&mut db).await?;
        let overrides=Override::filter(Override::fields().workspace().eq(w)).exec(&mut db).await?;
        let times=shifts.iter().map(|s|(s.id,s.team,s.secondary,s.account,s.starts,s.ends,false)).chain(overrides.iter().map(|s|(s.id,s.team,s.secondary,s.account,s.starts,s.ends,true))).collect::<Vec<_>>();
        let people=accounts(&mut db,w).await?;
        let maintenance=Maintenance::filter(Maintenance::fields().workspace().eq(w)).exec(&mut db).await?;
        let now=now_utc(cx)?;
        <html lang="en">(head(cx,&r,"Settings"))<body>(nav(cx,&r,auth,Some(&site)))
        <main><p class="eyebrow">(&site.name)" / Manager"</p><h1>"Response settings"</h1>
        <div class="columns"><section>
            <h2>"Teams & escalation"</h2><p>"Changes apply to new incidents."</p>
            for t in &teams{
                <form class="card" (url.form_attrs())>(auth.csrf_field(cx)?)
                    <input type="hidden" name="team" value=(t.id)>
                    <label>"Team name"<input name="text" value=(&t.name) maxlength="140" required=(true)></label>
                    <label>"Secondary delay · minutes"<input name="delay" type="number" min="1" max="120" value=(t.delay) required=(true)></label>
                    <button name="kind" value="team">"Save team"</button>
                </form>
            }
            <h2>"Service mappings"</h2>
            for s in services{
                <form class="card" (url.form_attrs())>(auth.csrf_field(cx)?)
                    <h3>(s.name)</h3><small>"Monitor ID · "(s.integration)</small>
                    <input type="hidden" name="id" value=(s.id)>
                    <label>"Team"<select name="team">for t in &teams{<option value=(t.id) selected=(t.id==s.team)>(&t.name)</option>}</select></label>
                    <label>"Component"<select name="component">for c in &components{<option value=(c.id) selected=(c.id==s.component)>(&c.name)</option>}</select></label>
                    <button name="kind" value="mapping">"Save mapping"</button>
                </form>
            }
            <h2>"Local outbound receiver"</h2>
            <form class="card" (url.form_attrs())>(auth.csrf_field(cx)?)
                <label>"Channel"<input name="text" value=(dest.channel) maxlength="140" required=(true)></label>
                <label>"Availability"<select name="online"><option value="true" selected=(dest.online)>"Online"</option><option value="false" selected=(!dest.online)>"Unavailable"</option></select></label>
                <button name="kind" value="destination">"Save destination"</button>
            </form>
        </section><section>
            <h2>"On-call schedule"</h2>
            <p>"End times are exclusive. Overrides take priority, then the newest shift. Managers cover gaps."</p>
            for (id,team,secondary,account,starts,ends,over) in times{
                <article class="case">
                    <strong>(teams.iter().find(|t|t.id==team).map_or("Team",|t|t.name.as_str()))" · "(if over{"Override"}else{"Shift"})</strong>
                    <p>(if secondary{"Secondary"}else{"Primary"})" · "(people.iter().find(|p|p.id==account).map_or("Former member",|p|p.name.as_str()))</p>
                    <time>(stamp(starts))" — "(stamp(ends))</time>
                    <form (url.form_attrs())>(auth.csrf_field(cx)?)<input type="hidden" name="id" value=(id)><button class="link" name="kind" value=(if over{"remove_override"}else{"remove_shift"})>"Remove"</button></form>
                </article>
            }
            <form class="card" (url.form_attrs())>(auth.csrf_field(cx)?)
                <label>"Team"<select name="team">for t in &teams{<option value=(t.id)>(&t.name)</option>}</select></label>
                <label>"Responder"<select name="account">for p in &people{<option value=(p.id)>(&p.name)</option>}</select></label>
                <label>"Rotation"<select name="secondary"><option value="false">"Primary"</option><option value="true">"Secondary"</option></select></label>
                (window(cx))
                <div class="row"><button name="kind" value="shift">"Add shift"</button><button name="kind" value="override">"Add override"</button></div>
            </form>
            <h2>"Maintenance"</h2>
            for m in maintenance{
                <article class="case"><p>(m.summary)" · "(m.state)</p><time>(stamp(m.starts))" — "(stamp(m.ends))</time>
                if m.starts>now{<form (url.form_attrs())>(auth.csrf_field(cx)?)<input type="hidden" name="id" value=(m.id)><button class="link" name="kind" value="remove_maintenance">"Cancel maintenance"</button></form>}</article>
            }
            <form class="card" (url.form_attrs())>(auth.csrf_field(cx)?)
                <label>"Component"<select name="component">for c in &components{<option value=(c.id)>(&c.name)</option>}</select></label>
                <label>"Customer summary"<input name="text" required=(true) maxlength="140"></label>
                (window(cx))
                <button name="kind" value="maintenance">"Schedule maintenance"</button>
            </form>
        </section></div></main></body></html>
    }.boxed()
}

async fn report_minutes(db: &mut Db<Analytics>, w: i64, now: Timestamp) -> Result<i64> {
    let mut latest = std::collections::BTreeMap::new();
    for p in Projection::filter(Projection::fields().workspace().eq(w))
        .order_by(Projection::fields().revision().asc())
        .exec(db)
        .await?
    {
        latest.insert((p.incident, p.starts), (p.starts, p.ends.unwrap_or(now)));
    }
    Ok(union_minutes(
        latest.into_values(),
        now - D::from_hours(720),
        now,
    ))
}
pub async fn ops_index(cx: &Cx, r: Routes, (mut db, auth): Session) -> Result<SeeOther> {
    let member = Member::filter(Member::fields().account().eq(auth.user(cx)?.id))
        .order_by(Member::fields().id().asc())
        .first()
        .exec(&mut db)
        .await?
        .ok_or_else(forbidden)?;
    Ok(r.ops.url(member.workspace)?.see_other())
}
pub fn ops(
    cx: &Cx,
    w: i64,
    r: Routes,
    (mut db, auth, mut reports): (Db, Auth<Backend>, Db<Analytics>),
) -> BoxView<'_> {
    view!{
        let site=workspace(&mut db,w).await?;
        let manager=auth.membership(cx)?.manager;
        let now=now_utc(cx)?;
        let events=ReportEvent::filter(ReportEvent::fields().workspace().eq(w)).exec(&mut db).await?;
        let lag=events.iter().filter(|e|!e.projected).count();
        let minutes=report_minutes(&mut reports,w,now).await;
        let work=Maintenance::filter(Maintenance::fields().workspace().eq(w)).exec(&mut db).await?;
        let planned=union_minutes(work.iter().map(|m|(m.starts,m.ends)),now-D::from_hours(720),now);
        let deliveries=Dispatch::filter(Dispatch::fields().workspace().eq(w)).order_by(Dispatch::fields().id().desc()).exec(&mut db).await?;
        let attempts=Attempt::filter(Attempt::fields().workspace().eq(w)).order_by(Attempt::fields().id().desc()).exec(&mut db).await?;
        <html lang="en">(head(cx,&r,"Operations"))<body>(nav(cx,&r,auth,Some(&site)))
        <main>
            <p class="eyebrow">(&site.name)" / Operations"</p><h1>"Delivery log"</h1>
            <div class="split">
            <section><h2>"Delivery attempts"</h2>
                if deliveries.is_empty(){<p class="empty">"No pages or updates queued yet."</p>}
                for d in deliveries{
                    <article class="case">
                    <div class="row"><a href=(r.detail.url((w,d.incident))?)>"#"(d.incident)</a><strong>(&d.kind)</strong><span class="push badge">(&d.state)</span></div>
                    <p>(d.operation)" · "(d.attempts)" attempts"</p>
                    if d.state=="queued"{<time>"Next eligible "(stamp(d.due))</time>}
                    for a in attempts.iter().filter(|a|a.dispatch==d.id){
                        <p><time>(stamp(a.at))</time>" · "(&a.outcome)" · "(if d.kind=="email"{"subscriber"}else{a.recipient.as_str()})</p>
                    }
                    if manager && d.kind=="webhook"{
                        <form (r.replay.url((w,d.id))?.form_attrs())>(auth.csrf_field(cx)?)<button class="secondary">"Replay signed update"</button></form>
                    }
                    </article>
                }
            </section>
            <aside>
                <section class="card"><p class="eyebrow">"Last 30 days · UTC"</p>
                <h2>"Service impact"</h2>
                if let Ok(n)=minutes{<h3>(n)" min unavailable"</h3>}else{<p role="alert">"Reporting unavailable. Check the analytics connection and replay events."</p>}
                <p>(planned)" min planned maintenance"</p>
                <small>"SEV 1 outages count once even when they overlap. Maintenance is tracked separately."</small>
                <h3>"Projection freshness"</h3><p>(lag)" of "(events.len())" events pending"</p>
                if manager{<form (r.rebuild.url(w)?.form_attrs())>(auth.csrf_field(cx)?)button("Rebuild report")</form>}
                </section>
                <section><h2>"Delivery policy"</h2>
                <p>"Pages handed off cannot be recalled. The receiver deduplicates replayed updates by event. Failed attempts retry twice at one-minute intervals."</p>
                if manager{<a href=(r.config.url(w)?)>"Configure receiver →"</a>}
                </section>
            </aside></div>
        </main></body></html>
    }.boxed()
}
pub async fn replay(
    cx: &Cx,
    (w, id): (i64, i64),
    r: Routes,
    (mut db, auth, jobs): (Db, Auth<Backend>, Job<SendMessage>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    lock(&mut tx, w).await?;
    auth.authorize_tenant_in_tx(cx, &mut tx, Change::Manage)
        .await?;
    let f = Dispatch::fields();
    let d = Dispatch::filter(f.workspace().eq(w))
        .filter(f.id().eq(id))
        .filter(f.kind().eq("webhook"))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    Dispatch::filter(f.id().eq(d.id))
        .update()
        .state("queued")
        .due(tx.now_utc())
        .exec(&mut tx)
        .await?;
    jobs.enqueue(&mut tx, SendMessage { workspace: w, id })
        .await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        r.ops.url(w)?,
        FlashPayload::message("Replay queued with the original operation ID."),
    )
    .await
}
pub async fn rebuild(
    cx: &Cx,
    w: i64,
    r: Routes,
    (mut db, auth, jobs): (Db, Auth<Backend>, Job<Project>),
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    lock(&mut tx, w).await?;
    auth.authorize_tenant_in_tx(cx, &mut tx, Change::Manage)
        .await?;
    jobs.enqueue(
        &mut tx,
        Project {
            workspace: w,
            rebuild: true,
        },
    )
    .await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        r.ops.url(w)?,
        FlashPayload::message("Report rebuild queued."),
    )
    .await
}
