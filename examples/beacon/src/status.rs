//! Customer rendering reads only explicitly public records.
use crate::{
    Routes,
    auth::{lock, member},
    button::button,
    incidents::Conflict,
    models::*,
    pages::{Session, banner, head, nav, stamp, workspace},
    work::maintenance_state,
};
use cadre::{FlashPayload, forms::FlashForm, guest_csrf_token, prelude::*};
use garde::Validate;
use jiff::{SignedDuration as D, Timestamp};
use serde::Deserialize;
use std::collections::BTreeMap;
use topcoat::{
    router::error::{SeeOther, not_found},
    view::{BoxView, ViewExt, view},
};

fn label(impact: i64) -> &'static str {
    match impact {
        1 => "Outage",
        2 => "Degraded",
        3 => "Minor impact",
        4 => "Maintenance",
        _ => "Operational",
    }
}

fn worst(
    posts: &[Publication],
    work: &[Maintenance],
    c: i64,
    from: Timestamp,
    to: Timestamp,
) -> i64 {
    // Include impact carried into a history bar even when recovery occurred within it.
    let mut impact = posts
        .iter()
        .filter(|p| p.component == c && p.at <= from)
        .map(|p| (p.incident, p.impact))
        .collect::<BTreeMap<_, _>>()
        .into_values()
        .filter(|v| *v > 0)
        .min()
        .unwrap_or(5);
    for p in posts.iter().filter(|p| p.component == c && p.at <= to) {
        if p.at > from && p.impact > 0 {
            impact = impact.min(p.impact)
        }
    }

    if work
        .iter()
        .any(|m| m.component == c && m.starts <= to && m.ends > from)
    {
        impact = impact.min(4)
    }
    impact
}

pub fn status(cx: &Cx, slug: String, r: Routes, (mut db, auth): Session) -> BoxView<'_> {
    view!{
        let site=Workspace::filter(Workspace::fields().slug().eq(&slug)).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let w=site.id;
        let _authorized=if site.internal{
            let u=auth.try_identity(cx)?.ok_or_else(not_found)?;
            Some(member(&mut db,w,u.user().id).await?.ok_or_else(not_found)?)
        }else{None};
        let now=now_utc(cx)?;
        let components=Component::filter(Component::fields().workspace().eq(w)).order_by(Component::fields().id().asc()).exec(&mut db).await?;
        let posts=Publication::filter(Publication::fields().workspace().eq(w)).order_by(Publication::fields().id().asc()).exec(&mut db).await?;
        let work=Maintenance::filter(Maintenance::fields().workspace().eq(w)).order_by(Maintenance::fields().starts().asc()).exec(&mut db).await?;
        let overall=components.iter().map(|c|worst(&posts,&work,c.id,now,now)).min().unwrap_or(5);
        let active=posts.iter().map(|p|(p.incident,p)).collect::<BTreeMap<_,_>>();
        let csrf=guest_csrf_token(cx)?;
        <html lang="en">(head(cx,&r,&site.name))<body>(nav(cx,&r,auth,None))
        <main class="status">
            <p class="eyebrow">(site.name)(if site.internal{" / Internal status"}else{" / Service status"})</p>
            <h1><span class="dot" data-impact=(overall)></span>(if overall==5{"All systems operational"}else{label(overall)})</h1>
            <p>"Checked "(stamp(now))</p>
            for p in active.values().filter(|p|p.impact!=0){
                <article class="impact"><h3>(components.iter().find(|c|c.id==p.component).map_or("Service",|c|c.name.as_str()))" · "(&p.phase)</h3><p>(&p.summary)</p><time>(stamp(p.at))</time></article>
            }
            <section><h2>"Service history"</h2>
            <div class="card">
                for c in &components{
                    let current=worst(&posts,&work,c.id,now,now);
                    <article>
                        <div class="row"><strong>(&c.name)</strong><span class="push"><span data-impact=(current) class="dot"></span>(label(current))</span></div>
                        <div class="bars">
                            for n in (0..30).rev(){
                                let end=now-D::from_hours(n*24);
                                let state=worst(&posts,&work,c.id,end-D::from_hours(24),end);
                                let caption=format!("24 hours to {} · {}",stamp(end),label(state));
                                <span role="img" aria-label=(&caption) title=(&caption) data-impact=(state)></span>
                            }
                        </div>
                    </article>
                }
                <div class="row"><small>"30 days ago"</small><small class="push">"Today"</small></div>
                <div class="row legend">for n in [5,4,3,2,1]{<small><span class="dot" data-impact=(n)></span>(label(n))</small>}</div>
            </div></section>
            if !site.internal{
                <details class="subscribe" open=(cx.flash().has_errors())><summary>"Subscribe to updates"</summary>
                    if cx.flash().has_errors(){<p role="alert">"Choose a component and enter a valid email address."</p>}
                    <p>"Choose one component. Confirm via your local demo inbox."</p>
                    <form (r.subscribe.url(slug.clone())?.form_attrs())>
                        <input type="hidden" name="_csrf" value=(&csrf)>
                        <label>"Component"<select name="component">for c in &components{<option value=(c.id) selected=(cx.flash().old(Signup::COMPONENT)==Some(c.id.to_string().as_str()))>(&c.name)</option>}</select></label>
                        <label>"Email"<input type="email" name=(Signup::EMAIL) value=(cx.flash().old(Signup::EMAIL).unwrap_or_default()) maxlength="200" required=(true)></label>
                        button("Send confirmation")
                    </form>
                </details>
            }
            <section><h2>"Planned maintenance"</h2>
                if work.iter().all(|m|m.ends<=now){<p>"No upcoming work."</p>}
                for m in work.iter().filter(|m|m.ends>now){
                    <article class="case"><h3>(components.iter().find(|c|c.id==m.component).map_or("Service",|c|c.name.as_str()))" · "(maintenance_state(m,now))</h3>
                    <p>(&m.summary)</p><time>(stamp(m.starts))" — "(stamp(m.ends))</time></article>
                }
            </section>
            <section><h2>"Published history"</h2>
                if posts.is_empty(){<p>"No published updates."</p>}
                <ol class="timeline">
                for p in &posts{
                    <li><time>(stamp(p.at))</time><h3>(components.iter().find(|c|c.id==p.component).map_or("Service",|c|c.name.as_str()))" · "(&p.phase)</h3><p>(&p.summary)</p></li>
                }
                </ol>
            </section>
        </main></body></html>
    }.boxed()
}

#[derive(Deserialize, Validate)]
pub struct Signup {
    #[garde(email, length(max = 200))]
    email: String,
    #[garde(range(min = 1))]
    component: i64,
}

flash_fields!(Signup { email=>EMAIL, component=>COMPONENT=Some(component.to_string()) });
pub async fn subscribe(
    cx: &Cx,
    slug: String,
    r: Routes,
    mut db: Db,
    form: FlashForm<Signup>,
) -> Result<SeeOther> {
    let input = match form.validate() {
        Ok(input) => input,
        Err(invalid) => return Flash::redirect_invalid(cx, r.status.url(slug)?, invalid).await,
    };
    let site = Workspace::filter(Workspace::fields().slug().eq(&slug))
        .filter(Workspace::fields().internal().eq(false))
        .first()
        .exec(&mut db)
        .await?
        .ok_or_else(not_found)?;
    let mut tx = db.begin().await?;
    lock(&mut tx, site.id).await?;
    Component::filter(Component::fields().workspace().eq(site.id))
        .filter(Component::fields().id().eq(input.component))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or_else(not_found)?;
    let email = input.email.to_lowercase();
    let f = Subscription::fields();
    let previous = Subscription::filter(f.component().eq(input.component))
        .filter(f.email().eq(&email))
        .filter(f.active().eq(true))
        .first()
        .exec(&mut tx)
        .await?;
    if previous
        .as_ref()
        .is_none_or(|s| !s.confirmed && s.expires <= tx.now_utc())
    {
        if let Some(s) = previous {
            Subscription::filter(f.id().eq(s.id))
                .update()
                .active(false)
                .exec(&mut tx)
                .await?;
        }
        let mut raw = [0_u8; 32];
        getrandom::fill(&mut raw).map_err(|_| Error::msg("Could not create confirmation token"))?;
        Subscription::create()
            .workspace(site.id)
            .component(input.component)
            .email(email)
            .token(hex::encode(raw))
            .confirmed(false)
            .active(true)
            .expires(tx.now_utc() + D::from_hours(24))
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        r.status.url(slug)?,
        FlashPayload::message(
            "Check your local demo inbox for the confirmation link. It expires in 24 hours.",
        ),
    )
    .await
}
async fn find(db: &mut dyn toasty::Executor, token: &str) -> Result<Subscription> {
    Subscription::filter(Subscription::fields().token().eq(token))
        .filter(Subscription::fields().active().eq(true))
        .first()
        .exec(db)
        .await?
        .ok_or_else(|| not_found().into())
}
pub fn subscription(cx: &Cx, token: String, r: Routes, mut db: Db) -> BoxView<'_> {
    view!{
        let sub=find(&mut db,&token).await?;
        let site=workspace(&mut db,sub.workspace).await?;
        let component=Component::filter(Component::fields().workspace().eq(site.id)).filter(Component::fields().id().eq(sub.component)).first().exec(&mut db).await?.ok_or_else(not_found)?;
        let csrf=guest_csrf_token(cx)?;
        <html lang="en">(head(cx,&r,"Subscription"))<body>(banner(cx))
        <main class="status">
            <a href=(r.status.url(site.slug)?)>"← "(site.name)" status"</a>
            <h1>(component.name)" updates"</h1>
            if !sub.confirmed{
                if now_utc(cx)?<sub.expires{
                    <form (r.confirm.url(token.clone())?.form_attrs())><input type="hidden" name="_csrf" value=(&csrf)>button("Confirm subscription")</form>
                }else{<p>"This link expired. Subscribe again on the status page."</p>}
            }else{<p>"Your subscription is active."</p>}
            <form (r.unsubscribe.url(token)?.form_attrs())><input type="hidden" name="_csrf" value=(&csrf)><button class="secondary">"Unsubscribe"</button></form>
        </main></body></html>
    }.boxed()
}
pub async fn confirm(cx: &Cx, token: String, r: Routes, db: Db) -> Result<SeeOther> {
    change(cx, token, r, db, true).await
}
pub async fn unsubscribe(cx: &Cx, token: String, r: Routes, db: Db) -> Result<SeeOther> {
    change(cx, token, r, db, false).await
}
async fn change(cx: &Cx, token: String, r: Routes, mut db: Db, confirm: bool) -> Result<SeeOther> {
    let mut tx = db.begin().await?;
    let w = find(&mut tx, &token).await?.workspace;
    lock(&mut tx, w).await?;
    let s = find(&mut tx, &token).await?;
    let site = workspace(&mut tx, w).await?;
    if confirm && !s.confirmed && s.expires <= tx.now_utc() {
        return Err(Conflict("This confirmation expired. Request a new link.").into());
    }
    Subscription::filter(Subscription::fields().id().eq(s.id))
        .update()
        .confirmed(confirm)
        .active(confirm)
        .exec(&mut tx)
        .await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        r.status.url(site.slug)?,
        FlashPayload::message(if confirm {
            "Subscription confirmed."
        } else {
            "Subscription cancelled."
        }),
    )
    .await
}
