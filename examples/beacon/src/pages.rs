use crate::{Routes, auth::*, button::button, incidents::*, models::*, work::on_call};
use cadre::{
    FlashPayload,
    auth::{PasswordHashError, VerifyOutcome},
    forms::FlashForm,
    guest_csrf_token,
    prelude::*,
};
use garde::Validate;
use jiff::Timestamp;
use serde::Deserialize;
use topcoat::{
    router::error::{SeeOther, not_found},
    view::{BoxView, ViewExt, view},
};

pub type Session = (Db, Auth<Backend>);
pub fn stamp(t: Timestamp) -> String {
    t.strftime("%d %b %Y · %H:%M UTC").to_string()
}
pub fn head<'a>(cx: &'a Cx, r: &Routes, title: &str) -> BoxView<'a> {
    let css = r.css.url_static();
    let title = title.to_string();
    view!{
        <head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
        <meta name="referrer" content="no-referrer">
        <title>(title)" · Beacon"</title><link rel="stylesheet" href=(css)></head>
    }.boxed()
}
pub fn nav<'a>(
    cx: &'a Cx,
    r: &Routes,
    auth: Auth<Backend>,
    workspace: Option<&Workspace>,
) -> BoxView<'a> {
    let r = r.clone();
    let workspace = workspace.cloned();
    view!{
        <header><nav>
            <a class="brand" href=(r.home.url_static())><span aria-hidden="true" class="mark"></span>"Beacon"</a>
            if let Some(w)=workspace{
                <a href=(r.queue.url(w.id)?)>"Triage"</a>
                <a href=(r.status.url(w.slug)?)>"Status"</a>
                <a href=(r.ops.url(w.id)?)>"Operations"</a>
                if auth.membership(cx)?.manager {<a href=(r.config.url(w.id)?)>"Settings"</a>}
            }
            if let Some(user)=auth.try_user(cx){
                <form class="session-actions" (r.logout.url_static().form_attrs())>
                    (auth.csrf_field(cx)?) <span>(user.name.as_str())</span><button class="link">"Sign out"</button>
                </form>
            }else{<a class="push" href=(r.home.url_static())>"Operator sign in"</a>}
        </nav></header>
        (banner(cx))
    }.boxed()
}
pub fn banner(cx: &Cx) -> BoxView<'_> {
    view! {if let Some(message)=cx.flash().message(){<p role="status" class="banner">(message)</p>}}
        .boxed()
}
pub async fn workspace(db: &mut dyn toasty::Executor, w: i64) -> Result<Workspace> {
    Workspace::filter(Workspace::fields().id().eq(w))
        .first()
        .exec(db)
        .await?
        .ok_or_else(|| not_found().into())
}
pub async fn accounts(db: &mut dyn toasty::Executor, w: i64) -> Result<Vec<Account>> {
    let ids = Member::filter(Member::fields().workspace().eq(w))
        .select(Member::fields().account())
        .exec(db)
        .await?;
    if ids.is_empty() {
        return Ok(vec![]);
    }
    Ok(
        Account::filter(toasty::stmt::Expr::in_list(Account::fields().id(), ids))
            .order_by(Account::fields().name().asc())
            .exec(db)
            .await?,
    )
}

pub fn home(cx: &Cx, r: Routes, (mut db, auth): Session) -> BoxView<'_> {
    view!{
        let sites=Workspace::all().order_by(Workspace::fields().id().asc()).exec(&mut db).await?;
        <html lang="en">(head(cx,&r,"Service directory"))
        <body>(nav(cx,&r,auth,None))
        <main class="landing">
            <section>
                <div class="seascape" aria-hidden="true"><div class="light"></div><div class="tower"></div><div class="shore"></div></div>
                <p class="eyebrow">"Service directory"</p>
                <h1>"Service health"</h1>
                if sites.is_empty(){<p>"No services yet. Run the Beacon demo seed to open the directory."</p>}
                for s in &sites{
                    if !s.internal{
                        <a class="directory" href=(r.status.url(s.slug.clone())?)><strong>(&s.name)</strong><span>"View status ↗"</span></a>
                    }
                }
            </section>
            <aside class="card">
            if let Some(user)=auth.try_identity(cx)?{
                <p class="eyebrow">"Signed in as "(&user.user().name)</p>
                <h2>"Your workspaces"</h2>
                let memberships=Member::filter(Member::fields().account().eq(user.user().id)).exec(&mut db).await?;
                if memberships.is_empty(){<p>"You have no workspace memberships. Contact a manager."</p>}
                for s in &sites{
                    if let Some(m)=memberships.iter().find(|m|m.workspace==s.id){
                        <h3>(&s.name)</h3><p>(if m.manager{"Manager"}else{"Responder"})</p>
                        <div class="row"><a href=(r.queue.url(s.id)?)>"Triage"</a>
                        <a href=(r.ops.url(s.id)?)>"Operations"</a>
                        <a href=(r.status.url(s.slug.clone())?)>"Status"</a></div>
                    }
                }
            }else{
                <p class="eyebrow">"Response team"</p>
                <h2>"Operator sign in"</h2>
                if cx.flash().has_errors(){<p role="alert">"Enter a valid email address and password."</p>}
                <form (r.login.url_static().form_attrs())>
                    <input type="hidden" name="_csrf" value=(guest_csrf_token(cx)?)>
                    <label>"Email"<input name="email" type="email" autocomplete="username" required=(true) maxlength="200" value=(cx.flash().old(Login::EMAIL).unwrap_or_default())></label>
                    <label>"Password"<input name="password" type="password" autocomplete="current-password" maxlength="200" required=(true)></label>
                    button("Sign in")
                </form>
            }
            </aside>
        </main></body></html>
    }.boxed()
}

#[derive(Validate, Deserialize)]
pub struct Login {
    #[garde(email, length(max = 200))]
    email: String,
    #[garde(length(min = 1, max = 200))]
    password: String,
}
flash_fields!(Login{email=>EMAIL} skip {password});
pub async fn login(
    cx: &Cx,
    r: Routes,
    (mut db, auth): Session,
    form: FlashForm<Login>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(input) => input,
        Err(invalid) => return Flash::redirect_invalid(cx, r.home.url_static(), invalid).await,
    };
    let u = Account::filter(Account::fields().email().eq(input.email.to_lowercase()))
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
    let Some(user) = u.filter(|_| matches!(outcome, VerifyOutcome::Valid { .. })) else {
        let mut flash = FlashPayload::message("Check your email and password.");
        flash.old.insert(Login::EMAIL.into(), input.email.clone());
        return Flash::put_redirect(cx, r.home.url_static(), flash).await;
    };
    let mut tx = db.begin().await?;
    let live = Account::filter(Account::fields().id().eq(user.id))
        .filter(Account::fields().password_hash().eq(&user.password_hash))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let m = Member::filter(Member::fields().account().eq(live.id))
        .order_by(Member::fields().id().asc())
        .first()
        .exec(&mut tx)
        .await?;
    let target = match m {
        Some(m) => r.queue.url(m.workspace)?,
        None => r.home.url_static(),
    };
    let cookie = auth.login_in_tx(cx, &mut tx, &live).await?;
    tx.commit_and(cookie).await?;
    Ok(target.see_other())
}
pub async fn logout(cx: &Cx, r: Routes, (mut db, auth): Session) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let cookie = auth.logout_in_tx(cx, &mut tx).await?;
    tx.commit_and(cookie).await?;
    Ok(r.home.url_static().see_other())
}

pub fn triage(cx: &Cx, w: i64, r: Routes, (mut db, auth): Session) -> BoxView<'_> {
    view!{
        let site=workspace(&mut db,w).await?;
        let services=ServiceMap::filter(ServiceMap::fields().workspace().eq(w)).order_by(ServiceMap::fields().id().asc()).exec(&mut db).await?;
        let people=accounts(&mut db,w).await?;
        let cases=Incident::filter(Incident::fields().workspace().eq(w)).order_by(Incident::fields().opened().desc()).exec(&mut db).await?;
        let acks=Acknowledgement::filter(Acknowledgement::fields().workspace().eq(w)).exec(&mut db).await?;
        let teams=Team::filter(Team::fields().workspace().eq(w)).exec(&mut db).await?;
        let now=now_utc(cx)?;
        let coverage=coverage(&mut db,w,&teams,now).await?;
        let flash=cx.flash();
        <html lang="en">(head(cx,&r,"Triage"))<body>(nav(cx,&r,auth,Some(&site)))
        <main><p class="eyebrow">(&site.name)" / Response"</p><h1>"Incident queue"</h1>
            <div class="split"><section>
                for closed in [false,true]{
                    <h2>(if closed{"Resolved"}else{"Active"})</h2>
                    if cases.iter().all(|i|i.resolved.is_some()!=closed){
                        <p class="empty">(if closed{"No resolved incidents."}else{"No incidents need attention."})</p>
                    }
                    for i in cases.iter().filter(|i|i.resolved.is_some()==closed){
                        <article class="case">
                            <div class="row"><span class="severity">"SEV "(i.severity)</span><span>(&i.phase)</span>
                            <time class="push">(format!("{} min",i.resolved.unwrap_or(now).duration_since(i.opened).as_secs()/60))</time></div>
                            <h3><a href=(r.detail.url((w,i.id))?)>"#" (i.id)" · "(&i.title)</a></h3>
                            <p>"Commander · "(people.iter().find(|p|Some(p.id)==i.commander).map_or("Unassigned",|p|p.name.as_str()))</p>
                            if let Some(end)=i.resolved{<p>"Resolved "(stamp(end))</p>}
                            else if acks.iter().any(|a|a.incident==i.id){<p>"Acknowledged · paging stopped"</p>}
                            else if now<i.due{<p>"Secondary due "(stamp(i.due))</p>}
                            else{<p>"Escalation due · "<a href=(r.ops.url(w)?)>"Check delivery"</a></p>}
                        </article>
                    }
                }
            </section><aside><section class="card">
                <h2>"Declare incident"</h2>
                if flash.has_errors(){
                    <div class="impact" role="alert">
                    for field in ["title","fingerprint","service","severity","_form"]{
                        for error in flash.errors(field){<p>(field)" · "(error)</p>}
                    }
                    </div>
                }
                <form (r.create.url(w)?.form_attrs())>
                    (auth.csrf_field(cx)?)
                    <label>"Service"<select name="service">
                        for s in &services{<option value=(s.id) selected=(flash.old("service")==Some(s.id.to_string().as_str()))>(&s.name)</option>}
                    </select></label>
                    <label>"Internal title"<input name="title" maxlength="120" required=(true) value=(flash.old("title").unwrap_or_default())></label>
                    <label>"Fingerprint"<input name="fingerprint" maxlength="96" required=(true) value=(flash.old("fingerprint").unwrap_or_default()) placeholder="mail-delay"></label>
                    <small>"Matching fingerprints join the same open incident on this service."</small>
                    <label>"Severity"<select name="severity">(severity_options(cx,flash.old("severity").and_then(|v|v.parse().ok()).unwrap_or(2)))</select></label>
                    button("Declare & page")
                </form>
            </section>
            <section><h2>"On call now"</h2>
            for t in teams{
                <h3>(t.name)</h3>
                for secondary in [false,true]{
                    let person=coverage.get(&(t.id,secondary));
                    <p>(if secondary{"Secondary"}else{"Primary"})" · "(person.map_or("No coverage",|p|p.as_str()))</p>
                }
            }
            </section></aside></div>
        </main></body></html>
    }.boxed()
}
fn severity_options(cx: &Cx, n: i64) -> BoxView<'_> {
    view!{for (v,label) in [(1,"1 · Outage"),(2,"2 · Degraded"),(3,"3 · Minor impact")]{<option value=(v) selected=(n==v)>(label)</option>}}.boxed()
}
pub async fn create(
    cx: &Cx,
    w: i64,
    r: Routes,
    (mut db, auth, jobs, reports): CommandInputs,
    form: FlashForm<Declaration>,
) -> Result<SeeOther> {
    let d = match form.validate() {
        Ok(input) => input.into_inner(),
        Err(invalid) => return Flash::redirect_invalid(cx, r.queue.url(w)?, invalid).await,
    };
    if d.title.trim().is_empty() || d.fingerprint.trim().is_empty() {
        return Flash::redirect_field_error(
            cx,
            r.queue.url(w)?,
            &d,
            Declaration::TITLE,
            "Enter a title and a fingerprint",
        )
        .await;
    }
    let mut tx = db.begin().await?;
    lock(&mut tx, w).await?;
    let proof = auth.write(cx, &mut tx, TenantScope).await?;
    let id = declare(proof, &d, &jobs, &reports).await?;
    tx.commit().await?;
    Ok(r.detail.url((w, id))?.see_other())
}
fn fields<'a>(cx: &'a Cx, token: &'a str, revision: i64) -> BoxView<'a> {
    view!{<input type="hidden" name="_csrf" value=(token)><input type="hidden" name="revision" value=(revision)>}.boxed()
}
pub fn detail(cx: &Cx, (w, id): (i64, i64), r: Routes, (mut db, auth): Session) -> BoxView<'_> {
    view!{
        let site=workspace(&mut db,w).await?;
        let i=incident(&mut db,w,id).await?;
        let members=accounts(&mut db,w).await?;
        let c=Component::filter(Component::fields().workspace().eq(w)).filter(Component::fields().id().eq(i.component)).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let ack=Acknowledgement::filter(Acknowledgement::fields().incident().eq(id)).first().exec(&mut db).await?;
        let entries=Entry::filter(Entry::fields().workspace().eq(w)).filter(Entry::fields().incident().eq(id)).order_by(Entry::fields().revision().desc()).exec(&mut db).await?;
        let posts=Publication::filter(Publication::fields().workspace().eq(w)).filter(Publication::fields().incident().eq(id)).exec(&mut db).await?;
        let url=r.update.url((w,id))?;
        let token=auth.csrf_token(cx)?;
        let preview=cx.flash().old("preview").unwrap_or_default();
        <html lang="en">(head(cx,&r,&i.title))<body>(nav(cx,&r,auth,Some(&site)))
        <main>
            <p class="eyebrow"><a href=(r.queue.url(w)?)>"← All incidents"</a>" / #"(id)" / SEV "(i.severity)</p>
            <h1>(&i.title)</h1>
            <p class="row"><strong>(&i.phase)</strong><span>"Opened "(stamp(i.opened))</span><span>"Commander · "(members.iter().find(|a|Some(a.id)==i.commander).map_or("Unassigned",|a|a.name.as_str()))</span></p>
            <div class="split">
            <section><h2>"Response timeline"</h2>
                if i.resolved.is_none(){
                    <form class="private card" (url.form_attrs())>
                        (fields(cx,token,i.revision))
                        <label>"Private diagnostic"<textarea name="text" required=(true) maxlength="800" placeholder="Findings for responders only"></textarea></label>
                        <button name="event" value="note">"Add internal note"</button>
                    </form>
                }
                <ol class="timeline">
                for entry in entries{
                    let published=posts.iter().find(|p|p.revision==entry.revision);
                    <li class=(if published.is_some(){"public"}else{"private"})>
                        <div class="row"><strong>(entry.actor)</strong><time>(stamp(entry.at))</time><small>"v"(entry.revision)</small></div>
                        if entry.previous!=entry.phase{<p>(entry.previous)" → "(entry.phase)</p>}
                        if let Some(p)=published{
                            <span class="eyebrow">"Published · "(&c.name)</span>
                            <p>(&p.summary)</p>
                        }else{
                            <span class="eyebrow">"Internal"</span><p>(entry.detail)</p>
                        }
                    </li>
                }
                </ol>
            </section>
            <aside>
                <section class="card">
                    <h2>"Response"</h2>
                    if let Some(a)=ack{<p>"Acknowledged "(stamp(a.at))</p>}
                    else if i.resolved.is_none(){
                        <p>"Secondary due "(stamp(i.due))</p>
                        <form (url.form_attrs())>(fields(cx,token,i.revision))<button name="event" value="acknowledge">"Acknowledge"</button></form>
                    }
                    <small>"Acknowledgement stops future pages. Sent pages cannot be recalled."</small>
                    if i.resolved.is_none(){
                        <form (url.form_attrs())>(fields(cx,token,i.revision))
                            <label>"Commander"<select name="value">for a in &members{<option value=(a.id) selected=(Some(a.id)==i.commander)>(&a.name)</option>}</select></label>
                            <button name="event" value="assign">"Assign commander"</button>
                        </form>
                        if i.phase!="Monitoring"{
                            <form (url.form_attrs())>(fields(cx,token,i.revision))
                                <label>"Private phase note"<input name="text" maxlength="800"></label>
                                if i.phase=="Investigating"{<button name="event" value="identify">"Mark identified"</button>}
                                else{<button name="event" value="monitor">"Monitor recovery"</button>}
                            </form>
                        }
                        if auth.can(cx,Internal::Severity,&i)?{
                            <form (url.form_attrs())>(fields(cx,token,i.revision))
                                <label>"Severity"<select name="value">(severity_options(cx,i.severity))</select></label>
                                <button name="event" value="severity">"Update severity"</button>
                            </form>
                        }
                    }
                </section>
                <section class="public card">
                    <h2>"Customer updates"</h2>
                    <p>"Destination · "<a href=(r.status.url(site.slug.clone())?)>(&site.name)" / "(&c.name)</a></p>
                    if i.resolved.is_none(){
                        if auth.can(cx,CustomerUpdate::Publish,&i)?{
                            if !preview.is_empty(){<blockquote><strong>"Preview · "(&i.phase)</strong><p>(preview)</p></blockquote>}
                            <form (url.form_attrs())>
                                (fields(cx,token,i.revision))
                                <label>"Message for customers"<textarea name="text" maxlength="800" required=(true)>(preview)</textarea></label>
                                <div class="row"><button class="secondary" name="event" value="preview">"Preview"</button><button name="event" value="publish">"Publish"</button></div>
                                <button name="event" value="resolve">"Resolve & publish"</button>
                            </form>
                            if posts.is_empty(){<form (url.form_attrs())>(fields(cx,token,i.revision))<button class="secondary" name="event" value="resolve">"Resolve privately"</button></form>}
                        }else{<p>"Only the commander or a manager can publish, change severity or resolve."</p>}
                    }else{<p>"Resolved · "(posts.len())" published updates"</p>}
                </section>
            </aside></div>
        </main></body></html>
    }.boxed()
}
pub async fn update(
    cx: &Cx,
    (w, id): (i64, i64),
    r: Routes,
    (mut db, auth, jobs, reports): CommandInputs,
    ValidatedForm(input): ValidatedForm<Update>,
) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    lock(&mut tx, w).await?;
    let i = incident(&mut tx, w, id).await?;
    let (event, fields) = input.into_inner().split();
    let target = r.detail.url((w, id))?;
    match event {
        Event::Customer(op) => {
            let proof = auth.write(cx, &mut tx, op.on(i)).await?;
            communicate(proof, fields, &jobs, &reports).await?;
        }
        Event::Internal(op) => {
            let proof = auth.write(cx, &mut tx, op.on(i)).await?;
            if let Internal::Preview = proof.action() {
                let i = proof.resource();
                if i.revision != fields.revision || i.resolved.is_some() {
                    return Err(
                        Conflict("Reload this incident to preview the current phase.").into(),
                    );
                }
                tx.rollback().await?;
                let mut flash = FlashPayload::message(
                    "Preview only. Review the customer update before publishing.",
                );
                flash.old.insert("preview".into(), fields.text);
                return Flash::put_redirect(cx, target, flash).await;
            }
            respond(proof, fields, &reports).await?;
        }
    }
    tx.commit().await?;
    Ok(target.see_other())
}

async fn coverage(
    db: &mut Db,
    w: i64,
    teams: &[Team],
    now: Timestamp,
) -> Result<std::collections::BTreeMap<(i64, bool), String>> {
    let mut people = std::collections::BTreeMap::new();
    for team in teams {
        for secondary in [false, true] {
            if let Some((a, s)) = on_call(db, w, team.id, secondary, now).await? {
                people.insert((team.id, secondary), format!("{} ({s})", a.name));
            }
        }
    }
    Ok(people)
}
