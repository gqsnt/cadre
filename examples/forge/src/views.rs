use crate::{
    Routes,
    auth::*,
    button::{ButtonVariant, button},
    domain::*,
    models::*,
};
use cadre::{guest_csrf_token, prelude::*};
use jiff::Timestamp;
use topcoat::{
    router::error::{forbidden, not_found},
    view::{BoxView, ViewExt, view},
};

fn time(t: Timestamp) -> String {
    t.strftime("%d %b %Y · %H:%M UTC").to_string()
}

fn shell<'a>(
    cx: &'a Cx,
    r: Routes,
    session: Option<(Auth<Backend>, OrgId)>,
    title: &'static str,
    content: BoxView<'a>,
) -> BoxView<'a> {
    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>
                    (title)
                    " · Forge"
                </title>
                <link rel="stylesheet" href=(r.css.url_static())>
            </head>
            <body>
                <header>
                    <nav aria-label="Main">
                        <a class="brand" href=(r.home.url_static())>
                            <span class="mark" aria-hidden="true"></span>
                            "Forge"
                        </a>
                        if let Some((auth, org)) = session {
                            <a href=(r.projects.url(org)?)>"Projects"</a>
                            <a href=(r.reviews.url_static())>"Reviews"</a>
                            <a href=(r.operations.url_static())>"Operations"</a>
                            <form class="push" (r.logout.url_static().form_attrs())>
                                (auth.csrf_field(cx)?)
                                <span class="who">(auth.user(cx)?.name.as_str())</span>
                                <button type="submit" class="link">"Sign out"</button>
                            </form>
                        } else {
                            <a class="push" href=(r.login.url_static())>
                                "Team sign in ↗"
                            </a>
                        }
                    </nav>
                </header>
                <main>
                    if let Some(message) = cx.flash().message() {
                        <p class="banner" role="status">(message)</p>
                    }
                    if let Some(flash) = cadre::forms::flash_payload(cx) {
                        for e in &flash.errors {
                            <p class="banner" role="alert">
                                (e.field.as_str())
                                " · "
                                (e.message.as_str())
                            </p>
                        }
                    }
                    (content)
                </main>
                <footer>"Forge  /  Release desk"</footer>
            </body>
        </html>
    }
    .boxed()
}

pub fn home(cx: &Cx, r: Routes, db: Db) -> BoxView<'_> {
    public(cx, None, r, db)
}
pub fn changelog(cx: &Cx, id: ProjectId, r: Routes, db: Db) -> BoxView<'_> {
    public(cx, Some(id), r, db)
}
fn public(cx: &Cx, id: Option<ProjectId>, r: Routes, mut db: Db) -> BoxView<'_> {
    shell(cx,r.clone(),None,"Release notes",view!{
        let visible = publications(&mut db, id).await?;
        <section class="hero">
            <div>
                <p class="eyebrow">"Public changelog"</p>
                <h1>"Release notes"</h1>
            </div>
            <svg
                class="graph"
                aria-hidden="true"
                viewBox="0 0 320 106"
                fill="none"
                stroke="currentColor"
                stroke-width="3"
            >
                <path
                    d="M0 56H320 M34 56C60 56 50 17 84 17H143C181 17 166 56 199 56 M122 56C155 56 139 90 170 90H235C267 90 252 56 286 56"
                ></path>
                <g fill="currentColor">
                    <circle cx="34" cy="56" r="6"></circle>
                    <circle cx="121" cy="56" r="6"></circle>
                    <circle cx="143" cy="17" r="6"></circle>
                    <circle cx="199" cy="56" r="6"></circle>
                    <circle cx="235" cy="90" r="6"></circle>
                    <circle cx="286" cy="56" r="7"></circle>
                </g>
                <circle cx="286" cy="56" r="14"></circle>
            </svg>
        </section>
        if id.is_some() {
            <a href=(r.home.url_static())>"← All projects"</a>
        }
        if visible.is_empty() {
            <p>"No public releases yet."</p>
        }
        for (p, list) in visible {
            <div class="log">
                <aside>
                    <h2>
                        <a href=(r.changelog.url(p.id)?)>
                            (p.name)
                            " ↗"
                        </a>
                    </h2>
                    <p>(p.description)</p>
                    <nav aria-label="Versions" class="versions">
                        for publication in &list {
                            <a href=(format!("#v{}", publication.id))>
                                "v"
                                (&publication.version)
                            </a>
                        }
                    </nav>
                </aside>
                <section class="timeline">
                    if list.is_empty() {
                        <p>"No versions have been released yet."</p>
                    }
                    for (index, item) in list.iter().enumerate() {
                        <article id=(format!("v{}", item.id))>
                            <div class="line">
                                <h2>
                                    "v"
                                    (&item.version)
                                </h2>
                                if index == 0 {
                                    <span class="badge" data-state="published">"Latest"</span>
                                }
                                <time class="push">
                                    (item.published_at.strftime("%d %b %Y").to_string())
                                </time>
                            </div>
                            let (heading, text) = item
                                .notes
                                .split_once("\n\n")
                                .unwrap_or(("", &item.notes));
                            if !heading.is_empty() {
                                <h3>(heading)</h3>
                            }
                            <p class="notes">(text)</p>
                        </article>
                    }
                </section>
            </div>
        }
    }.boxed())
}

pub fn login(cx: &Cx, r: Routes) -> BoxView<'_> {
    shell(
        cx,
        r.clone(),
        None,
        "Sign in",
        view! {
            <section class="login panel">
                <p class="eyebrow">"Release desk"</p>
                <h1>"Team sign in"</h1>
                <form class="stack" (r.signin.url_static().form_attrs())>
                    <input type="hidden" name="_csrf" value=(guest_csrf_token(cx)?)>
                    <label>
                        "Email"
                        <input
                            type="email"
                            name="email"
                            autocomplete="username"
                            value=(cx.flash().old("email").unwrap_or_default())
                            required=(true)
                        >
                    </label>
                    <label>
                        "Password"
                        <input
                            type="password"
                            name="password"
                            autocomplete="current-password"
                            required=(true)
                        >
                    </label>
                    button("Sign in")
                    <a href=(r.home.url_static())>"← Public changelog"</a>
                </form>
            </section>
        }
        .boxed(),
    )
}
// A fresh editor may start from the head. Restored data needs its own base.
fn editor_base(cx: &Cx, head: i64) -> Option<i64> {
    match cadre::forms::flash_payload(cx) {
        Some(p) if !p.old.is_empty() => p.old.get(Edit::REVISION)?.parse().ok(),
        _ => Some(head),
    }
}
fn editor(
    cx: &Cx,
    auth: Auth<Backend>,
    action: RouteUrl<Post>,
    v: Option<Revision>,
) -> BoxView<'_> {
    view! {
        let flash = cx.flash();
        let base = v.as_ref().and_then(|head| editor_base(cx,head.number));
        let changed = v.as_ref().is_some_and(|head| base != Some(head.number));
        let target = flash
            .old("target")
            .or_else(|| v.as_ref().map(|v| v.target.as_str()))
            .unwrap_or("production");
        <form class="stack" (action.form_attrs())>
            (auth.csrf_field(cx)?)
            if changed {
                <p role="alert">"The release changed. Compare your draft with the current revision before saving."</p>
            }
            if let Some(number) = base {
                <input type="hidden" name="revision" value=(number)>
            }
            <div class="fields">
                <label>
                    "Version"
                    <input
                        name="version"
                        placeholder="2.4.0"
                        maxlength="40"
                        required=(true)
                        value=(flash
                            .old("version")
                            .or_else(|| v.as_ref().map(|v| v.version.as_str()))
                            .unwrap_or_default())
                    >
                </label>
                <label>
                    "Target"
                    <select name="target">
                        for name in ["production", "staging"] {
                            <option selected=(name == target) value=(name)>
                                (name)
                            </option>
                        }
                    </select>
                </label>
                <label>
                    "Commit digest"
                    <input
                        name="commit"
                        required=(true)
                        minlength="7"
                        maxlength="64"
                        placeholder="b2ce704"
                        value=(flash
                            .old("commit")
                            .or_else(|| v.as_ref().map(|v| v.digest.as_str()))
                            .unwrap_or_default())
                    >
                </label>
            </div>
            <label>
                "Release notes"
                <textarea
                    name="notes"
                    rows="5"
                    maxlength="4000"
                    required=(true)
                    placeholder="What changed for readers?"
                >
                    (flash
                        .old("notes")
                        .or_else(|| v.as_ref().map(|v| v.notes.as_str()))
                        .unwrap_or_default())
                </textarea>
            </label>
            <div>
                if changed {
                    <p>"Copy any edits you want to keep. Reload for the latest draft."</p>
                } else if v.is_some() {
                    button("Save new revision")
                } else {
                    button("Create draft")
                }
            </div>
        </form>
    }
    .boxed()
}
fn row(cx: &Cx, link: RouteUrl<Get>, release: Release, v: Revision) -> BoxView<'_> {
    view! {
        <a class="release" href=(link)>
            <strong>
                "v"
                (v.version)
            </strong>
            <code>(v.digest)</code>
            <span>(v.target)</span>
            <span class="badge" data-state=(&release.status)>(&release.status)</span>
            <span aria-hidden="true">"→"</span>
        </a>
    }
    .boxed()
}
pub fn projects(cx: &Cx, org: OrgId, r: Routes, (mut db, auth): Session) -> BoxView<'_> {
    shell(
        cx,
        r.clone(),
        Some((auth, org)),
        "Projects",
        view! {
            let name = Organization::filter_by_id(org)
                .first()
                .exec(&mut db)
                .await?
                .ok_or_else(not_found)?
                .name;
            <p class="eyebrow">(name)</p>
            <h1>"Projects"</h1>
            let seats = trains(&mut db, auth.user(cx)?.id, org).await?;
            if seats.is_empty() {
                <p>"No repositories available. Ask a project admin to grant access."</p>
            }
            for (record, releases) in seats {
                let proof = auth.read(cx, Browse.on(&record))?;
                let p = &proof.resource().project;
                let role = &record.seat.role;
                <section class="panel">
                    <div class="line">
                        <h2>(&p.name)</h2>
                        <span class="badge">(role)</span>
                        if role == "admin" {
                            <a class="push" href=(r.settings.url((org, p.id))?)>
                                "Project settings →"
                            </a>
                        }
                    </div>
                    <p class="muted">
                        (&p.description)
                        " · "
                        if p.public {
                            "Public production notes"
                        } else {
                            "Private project"
                        }
                    </p>
                    if role == "author" {
                        <details
                            open=(cx.flash().has_errors()
                                || cx.flash().old("notes").is_some())
                        >
                            <summary>"＋ New release"</summary>
                            (editor(cx, auth, r.new.url((org, p.id))?, None))
                        </details>
                    }
                    <h3>"Release train"</h3>
                    if releases.is_empty() {
                        <p>"No drafts or published versions yet."</p>
                    }
                    for (item, rev) in releases {
                        (row(cx, r.release.url(item.id)?, item, rev))
                    }
                </section>
            }
        }
        .boxed(),
    )
}

async fn visible(db: &mut Db, user: i64) -> Result<Vec<AccessRecord>> {
    let mut rows = vec![];
    for seat in Assignment::filter(Assignment::fields().user().eq(user))
        .order_by(Assignment::fields().id().asc())
        .exec(db)
        .await?
    {
        if seat.role == "revoked" {
            continue;
        }
        let p = Project::filter_by_id(seat.project)
            .first()
            .exec(db)
            .await?
            .ok_or_else(not_found)?;
        if Membership::filter_by_org_and_user(p.org, user)
            .first()
            .exec(db)
            .await?
            .is_some()
        {
            rows.push(AccessRecord { project: p, seat });
        }
    }
    Ok(rows)
}
async fn publications(
    db: &mut Db,
    id: Option<ProjectId>,
) -> Result<Vec<(Project, Vec<Publication>)>> {
    let mut rows = vec![];
    for p in Project::filter(Project::fields().public().eq(true))
        .order_by(Project::fields().name().asc())
        .exec(db)
        .await?
    {
        if id.is_some_and(|id| p.id != id) {
            continue;
        }
        let list = Publication::filter(Publication::fields().project().eq(p.id))
            .filter(Publication::fields().target().eq("production"))
            .order_by(Publication::fields().published_at().desc())
            .exec(db)
            .await?;
        rows.push((p, list));
    }
    if id.is_some() && rows.is_empty() {
        return Err(not_found().into());
    }
    Ok(rows)
}
type Train = (AccessRecord, Vec<(Release, Revision)>);
async fn trains(db: &mut Db, user: i64, org: OrgId) -> Result<Vec<Train>> {
    let mut trains = vec![];
    for record in visible(db, user).await? {
        if record.project.org != org {
            continue;
        }
        let mut train = vec![];
        for r in Release::filter(Release::fields().project().eq(record.project.id))
            .order_by(Release::fields().id().desc())
            .exec(db)
            .await?
        {
            let rev = head(db, &r).await?;
            train.push((r, rev));
        }
        trains.push((record, train));
    }
    Ok(trains)
}
async fn roster(db: &mut Db, p: &Project) -> Result<Vec<(Assignment, String)>> {
    let mut people = vec![];
    for seat in Assignment::filter(Assignment::fields().project().eq(p.id))
        .order_by(Assignment::fields().id().asc())
        .exec(db)
        .await?
    {
        if Membership::filter_by_org_and_user(p.org, seat.user)
            .first()
            .exec(db)
            .await?
            .is_some()
        {
            let person = Account::filter_by_id(seat.user)
                .first()
                .exec(db)
                .await?
                .ok_or_else(not_found)?;
            people.push((seat, person.name));
        }
    }
    Ok(people)
}
fn person(people: &[(Assignment, String)], id: i64) -> &str {
    people
        .iter()
        .find(|(seat, _)| seat.user == id)
        .map_or("Former member", |(_, name)| name)
}
async fn detail(db: &mut Db, user: i64, id: ReleaseId) -> Result<(AccessRecord, Release)> {
    let r = Release::filter_by_id(id)
        .first()
        .exec(db)
        .await?
        .ok_or_else(not_found)?;
    let p = Project::filter_by_id(r.project)
        .first()
        .exec(db)
        .await?
        .ok_or_else(not_found)?;
    Membership::filter_by_org_and_user(p.org, user)
        .first()
        .exec(db)
        .await?
        .ok_or_else(not_found)?;
    Ok((AccessRecord::load(db, p, user).await?, r))
}
pub fn release(cx: &Cx, id: ReleaseId, r: Routes, (mut db, auth): Session) -> BoxView<'_> {
    view! {
        let (record, item) = detail(&mut db, auth.user(cx)?.id, id).await?;
        (shell(
            cx,
            r.clone(),
            Some((auth, record.project.org)),
            "Release",
            release_body(cx, r, (db, auth), record, item),
        ))
    }
    .boxed()
}
fn release_body(
    cx: &Cx,
    r: Routes,
    (mut db, auth): Session,
    record: AccessRecord,
    item: Release,
) -> BoxView<'_> {
    view! {
        let p = &record.project;
        let user = auth.user(cx)?.id;
        let role = record.seat.role.as_str();
        let path = (p.org, p.id, item.id);
        let people = roster(&mut db, p).await?;
        let v = head(&mut db, &item).await?;
        let old = Revision::filter_by_release_and_number(item.id, v.number - 1)
            .first()
            .exec(&mut db)
            .await?;
        let checks = gates(&mut db, p, &item, &v).await?;
        let open = !matches!(item.status.as_str(), "cancelled" | "published");
        let plan = Intent::filter(Intent::fields().release().eq(item.id))
            .filter(Intent::fields().revision().eq(v.id))
            .order_by(Intent::fields().id().desc())
            .first()
            .exec(&mut db)
            .await?;
        let log = Audit::filter(Audit::fields().release().eq(item.id))
            .order_by(Audit::fields().id().asc())
            .exec(&mut db)
            .await?;
        <a class="crumb" href=(r.projects.url(p.org)?)>
            "← "
            (&p.name)
            " / Releases"
        </a>
        <div class="line">
            <h1>
                "v"
                (&v.version)
            </h1>
            <span class="badge" data-state=(&item.status)>(&item.status)</span>
        </div>
        <p class="muted">
            "r"
            (v.number)
            " · "
            (person(&people, item.author))
            " · "
            (time(v.created_at))
        </p>
        <div class="desk">
            <section>
                <div class="panel">
                    <p class="eyebrow">(&v.target)</p>
                    <code>(&v.digest)</code>
                    <h2>"Release notes"</h2>
                    <p class="notes">(&v.notes)</p>
                    if let Some(prev) = old {
                        <details open=(true)>
                            <summary>
                                "Changes from r"
                                (prev.number)
                                " to r"
                                (v.number)
                            </summary>
                            for (key, before, after) in [
                                ("Version", &prev.version, &v.version),
                                ("Target", &prev.target, &v.target),
                                ("Commit", &prev.digest, &v.digest),
                                ("Notes", &prev.notes, &v.notes),
                            ] {
                                if before != after {
                                    <h3>(key)</h3>
                                    <div class="diff">
                                        <del>
                                            "− "
                                            (before)
                                        </del>
                                        <ins>
                                            "+ "
                                            (after)
                                        </ins>
                                    </div>
                                }
                            }
                        </details>
                    }
                    if open && role == "author" && item.author == user {
                        <details open=(cx.flash().old("notes").is_some())>
                            <summary>"Edit release"</summary>
                            <p>
                                "A new revision clears approvals and the current schedule."
                            </p>
                            (editor(cx, auth, r.edit.url(path)?, Some(v.clone())))
                        </details>
                        if item.status == "draft" {
                            <form (r.request.url(path)?.form_attrs())>
                                (auth.csrf_field(cx)?)
                                <input type="hidden" name="revision" value=(v.number)>
                                button("Request review")
                            </form>
                        }
                    }
                </div>
                <section class="panel">
                    <h2>"Reviews"</h2>
                    if checks.reviews.is_empty() {
                        <p class="muted">"No votes on this revision."</p>
                    }
                    for (vote, live) in &checks.reviews {
                        <div class="entry">
                            <strong>(person(&people, vote.reviewer))</strong>
                            if vote.verdict == "changes" {
                                " requested changes"
                            } else {
                                " approved"
                            }
                            if !*live {
                                <span class="warn">" · grant expired"</span>
                            }
                            <p>(&vote.reason)</p>
                        </div>
                    }
                    if open
                        && role == "reviewer"
                        && user != item.author
                        && item.status != "draft"
                        && !checks
                            .reviews
                            .iter()
                            .any(|(review, live)| *live && review.reviewer == user) {
                        <form class="stack" (r.review.url(path)?.form_attrs())>
                            (auth.csrf_field(cx)?)
                            <input type="hidden" name="revision" value=(v.number)>
                            <label>
                                "Review note · required for changes"
                                <textarea rows="3" name="reason" maxlength="500">
                                    (cx.flash().old("reason").unwrap_or_default())
                                </textarea>
                            </label>
                            <div class="line">
                                <button class="solid" name="verdict" value="approve">
                                    "Approve r"
                                    (v.number)
                                </button>
                                <button class="plain" name="verdict" value="changes">
                                    "Request changes"
                                </button>
                            </div>
                        </form>
                    }
                </section>
            </section>
            <aside>
                <section class="panel">
                    <h2>"Publication"</h2>
                    if let Some(i) = plan {
                        <div class="entry">
                            <strong>(&i.state)</strong>
                            <p>
                                (time(i.due))
                                " · "
                                (person(&people, i.manager))
                            </p>
                            if !i.reason.is_empty() {
                                <p class="warn">
                                    "Last attempt · "
                                    (&i.reason)
                                </p>
                            }
                        </div>
                    }
                    if open {
                        <h3>"Approval gate"</h3>
                        <p>
                            (checks.approved)
                            " of "
                            (checks.needed)
                            " current approvals"
                        </p>
                        <meter
                            min="0"
                            max=(checks.needed)
                            value=(checks.approved.min(checks.needed))
                            aria-label="Approvals"
                        ></meter>
                        <h3>"Build gate"</h3>
                        if let Some(b) = &checks.latest {
                            <span class="badge" data-state=(&b.result)>
                                (&b.result)
                            </span>
                            <p class="muted">
                                "Run "
                                (b.run_id)
                                " · attempt "
                                (b.attempt)
                                " · seq "
                                (b.sequence)
                            </p>
                        } else {
                            <p>"No matching run"</p>
                        }
                        if checks.blockers.is_empty() {
                            <p class="ok">"All checks passed"</p>
                        } else {
                            <ul class="blockers">
                                for message in checks.blockers {
                                    <li>(message)</li>
                                }
                            </ul>
                        }
                        if role == "manager" {
                            <form class="stack" (r.manage.url(path)?.form_attrs())>
                                (auth.csrf_field(cx)?)
                                <input type="hidden" name="revision" value=(v.number)>
                                if item.status != "draft" {
                                    <label>
                                        "Publish at (UTC)"
                                        <input
                                            type="datetime-local"
                                            name="due"
                                            value=(cx.flash().old("due").unwrap_or_default())
                                        >
                                    </label>
                                    <button class="solid" name="action" value="schedule">
                                        if item.status == "review" {
                                            "Schedule release"
                                        } else {
                                            "Reschedule"
                                        }
                                    </button>
                                    <button class="plain" name="action" value="publish">
                                        "Publish now"
                                    </button>
                                }
                                <button class="link danger" name="action" value="cancel">
                                    "Cancel release"
                                </button>
                            </form>
                        }
                    }
                </section>
                <section class="panel">
                    <h2>"Audit history"</h2>
                    <ol>
                        for entry in log {
                            <li class="entry">
                                <time>(time(entry.occurred_at))</time>
                                <p>
                                    <strong>(person(&people, entry.actor))</strong>
                                    " · "
                                    (entry.event)
                                </p>
                            </li>
                        }
                    </ol>
                </section>
            </aside>
        </div>
    }
    .boxed()
}
pub fn settings(
    cx: &Cx,
    (org, id): (OrgId, ProjectId),
    r: Routes,
    (mut db, auth): Session,
) -> BoxView<'_> {
    shell(cx,r.clone(),Some((auth,org)),"Settings",view!{
        let p = Project::filter_by_id(id)
            .first()
            .exec(&mut db)
            .await?
            .filter(|p| p.org == org)
            .ok_or_else(not_found)?;
        let record = AccessRecord::load(&mut db, p, auth.user(cx)?.id).await?;
        let proof = auth.read(cx, Browse.on(&record))?;
        let proof = if record.seat.role != "admin" {
            Err(forbidden())
        } else {
            Ok(proof)
        }?;
        let people = roster(&mut db, &record.project).await?;
        let envs = Environment::filter(Environment::fields().project().eq(id))
            .order_by(Environment::fields().id().asc())
            .exec(&mut db)
            .await?;
        let options = envs
            .into_iter()
            .map(|e| (e.name.clone(), format!("{} releases", e.name), e.enabled))
            .chain(
                [
                    (
                        "integration".into(),
                        "Signed build integration".into(),
                        record.project.connected,
                    ),
                    (
                        "failure".into(),
                        "Simulate notification failure".into(),
                        record.project.simulate_failure,
                    ),
                ],
            )
            .collect::<Vec<_>>();
        <a class="crumb" href=(r.projects.url(org)?)>
            "← "
            (&record.project.name)
            " / Projects"
        </a>
        <h1>"Project settings"</h1>
        <section class="panel">
            <h2>"Environments & delivery"</h2>
            <p class="muted">
                "Production needs two approvals. Staging needs one. Only public production notes appear on the changelog."
            </p>
            for (key, label, enabled) in options {
                <form class="line entry" (r.configure.url((org, id))?.form_attrs())>
                    (auth.csrf_field(cx)?)
                    <input type="hidden" name="setting" value=(key)>
                    <input type="hidden" name="enabled" value=((!enabled).to_string())>
                    <strong>(label)</strong>
                    <span class="badge">
                        if enabled {
                            "On"
                        } else {
                            "Off"
                        }
                    </span>
                    <button class="push plain">
                        if enabled {
                            "Disable"
                        } else {
                            "Enable"
                        }
                    </button>
                </form>
            }
        </section>
        <section class="panel">
            <h2>"Project membership"</h2>
            <p class="muted">
                "Changing a role invalidates prior votes and scheduled authority."
            </p>
            for (seat, name) in people {
                <form
                    class="line entry"
                    (r.assign.url((org, id, seat.user))?.form_attrs())
                >
                    (auth.csrf_field(cx)?)
                    <strong>(&name)</strong>
                    if seat.user == proof.user().id {
                        <span class="push">"You · admin"</span>
                    } else {
                        <select
                            class="push"
                            aria-label=(format!("Role for {name}"))
                            name="role"
                        >
                            for role in [
                                "author",
                                "reviewer",
                                "manager",
                                "admin",
                                "revoked",
                            ] {
                                <option value=(role) selected=(role == seat.role)>
                                    (role)
                                </option>
                            }
                        </select>
                        button(variant: ButtonVariant::Outline, "Save")
                    }
                </form>
            }
        </section>
    }.boxed())
}

async fn queue(db: &mut Db, user: i64) -> Result<Vec<(String, Release, Revision)>> {
    let mut queue = vec![];
    for record in visible(db, user).await? {
        if record.seat.role != "reviewer" {
            continue;
        }
        for r in Release::filter(Release::fields().project().eq(record.project.id))
            .order_by(Release::fields().id().desc())
            .exec(db)
            .await?
        {
            if r.author == user || !matches!(r.status.as_str(), "review" | "scheduled" | "blocked")
            {
                continue;
            }
            let v = head(db, &r).await?;
            let votes = Review::filter(Review::fields().revision().eq(v.id))
                .exec(db)
                .await?;
            if !votes.iter().any(|vote| {
                vote.verdict == "changes"
                    || (vote.reviewer == user && vote.generation == record.seat.generation)
            }) {
                queue.push((record.project.name.clone(), r, v));
            }
        }
    }
    Ok(queue)
}
async fn first_org(db: &mut Db, user: i64) -> Result<OrgId> {
    Ok(Membership::filter(Membership::fields().user().eq(user))
        .order_by(Membership::fields().id().asc())
        .first()
        .exec(db)
        .await?
        .ok_or_else(not_found)?
        .org)
}
pub fn reviews(cx: &Cx, r: Routes, (mut db, auth): Session) -> BoxView<'_> {
    view! {
        let user = auth.user(cx)?.id;
        let org = first_org(&mut db, user).await?;
        let items = queue(&mut db, user).await?;
        (shell(
            cx,
            r.clone(),
            Some((auth, org)),
            "Review queue",
            view! {
                <p class="eyebrow">"Assigned to me"</p>
                <h1>"Review queue"</h1>
                if items.is_empty() {
                    <p class="panel">"No outstanding review requests for you."</p>
                }
                for (project, item, v) in items {
                    <section class="panel">
                        <div class="line">
                            <h2>(project)</h2>
                            <span>
                                "r"
                                (v.number)
                            </span>
                        </div>
                        <p class="notes">(&v.notes)</p>
                        (row(cx, r.release.url(item.id)?, item, v.clone()))
                    </section>
                }
            }.boxed(

            ),
        ))
    }
    .boxed()
}
struct Activity {
    record: AccessRecord,
    intents: Vec<Intent>,
    notices: Vec<Notice>,
}
async fn activity(db: &mut Db, user: i64) -> Result<Vec<Activity>> {
    let mut events = vec![];
    for record in visible(db, user).await? {
        let id = record.project.id;
        let intents = Intent::filter(Intent::fields().project().eq(id))
            .order_by(Intent::fields().id().desc())
            .exec(db)
            .await?;
        let notices = Notice::filter(Notice::fields().project().eq(id))
            .order_by(Notice::fields().id().desc())
            .exec(db)
            .await?;
        events.push(Activity {
            record,
            intents,
            notices,
        });
    }
    Ok(events)
}
pub fn operations(cx: &Cx, r: Routes, (mut db, auth): Session) -> BoxView<'_> {
    view! {
        let user = auth.user(cx)?.id;
        let org = first_org(&mut db, user).await?;
        let rows = activity(&mut db, user).await?;
        (shell(
            cx,
            r.clone(),
            Some((auth, org)),
            "Operations",
            view! {
                <p class="eyebrow">"Publication & local delivery"</p>
                <h1>"Operations"</h1>
                if rows.is_empty() {
                    <p>"No projects available."</p>
                }
                for activity in rows {
                    let p = &activity.record.project;
                    <section class="panel">
                        <h2>(&p.name)</h2>
                        <h3>"Publication attempts"</h3>
                        if activity.intents.is_empty() {
                            <p class="muted">"No attempts yet."</p>
                        }
                        for i in activity.intents {
                            <div class="entry">
                                <div class="line">
                                    <a href=(r.release.url(i.release)?)>
                                        "Release #"
                                        (i.release.get())
                                    </a>
                                    <span class="badge" data-state=(&i.state)>(&i.state)</span>
                                    <time>(time(i.due))</time>
                                    if i.state == "pending" && i.due <= now_utc(cx)? {
                                        <span class="warn">"Due · check worker"</span>
                                    }
                                </div>
                                <p>(i.reason)</p>
                            </div>
                        }
                        <h3>"Local notification log"</h3>
                        if activity.notices.is_empty() {
                            <p class="muted">"No notifications yet."</p>
                        }
                        for n in activity.notices {
                            <div class="entry">
                                <div class="line">
                                    <code>
                                        "#"
                                        (n.id)
                                    </code>
                                    <span class="badge" data-state=(&n.state)>(&n.state)</span>
                                    <span>
                                        "Attempts · "
                                        (n.attempts)
                                    </span>
                                    if n.state == "failed"
                                        && activity.record.seat.role == "manager" {
                                        <form
                                            class="push"
                                            (r.retry.url((p.org, p.id, n.id))?.form_attrs())
                                        >
                                            (auth.csrf_field(cx)?)
                                            button("Retry notice")
                                        </form>
                                    }
                                </div>
                                <p>(n.message)</p>
                                if n.state == "failed" {
                                    <p class="warn">
                                        "Ask an admin to disable simulated failure, then retry."
                                    </p>
                                }
                            </div>
                        }
                    </section>
                }
            }.boxed(

            ),
        ))
    }
    .boxed()
}
