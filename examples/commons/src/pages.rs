//! Read-only pages. GET handlers never write; every list is filtered by visibility
//! before it is sliced or counted.

use std::collections::HashMap;

use cadre::{Validated, guest_csrf_token, prelude::*};
use garde::Validate;
use serde::Deserialize;
use topcoat::view::{BoxView, ViewExt, attributes, class, view};

use crate::{
    auth::{CommonsAuth, CommonsError, ModerateGroup, Rule},
    button::{ButtonSize, ButtonVariant, button, button_variants},
    data,
    models::{
        Group, Invite, InviteStatus, Member, MemberStatus, ModAction, Mute, NotifyPref, Post,
        PostId, PostState, Reaction, ReactionKind, Report, ReportStatus, Role, Thread, ThreadId,
        User, UserId, pair_key,
    },
    routes::AppRoutes,
    views::{
        EYEBROW, HEADING, HINT, INPUT, LABEL, LINK, Nav, PANEL, SUBHEADING, emblem, empty_state,
        excerpt, field_errors, flash_banner, group_banner, post_button, shell, visibility_badge,
        when,
    },
};

pub const THREADS_PER_PAGE: usize = 15;

/// The signed-in account (if any), its CSRF token and inbox badge.
pub struct Viewer {
    pub user: Option<User>,
    pub csrf: String,
    pub nav: Nav,
}

impl Viewer {
    pub fn id(&self) -> Option<UserId> {
        self.user.as_ref().map(|u| u.id)
    }
}

pub async fn viewer(cx: &Cx, auth: &Auth<CommonsAuth>, db: &mut Db) -> Result<Viewer> {
    match auth.try_identity(cx)? {
        Some(identity) => {
            let user = identity.user().clone();
            let csrf = identity.csrf_token()?.to_owned();
            let unread = data::unread_count(db, user.id).await?;
            Ok(Viewer {
                nav: Nav {
                    handle: Some(user.handle.clone()),
                    csrf: Some(csrf.clone()),
                    unread,
                },
                user: Some(user),
                csrf,
            })
        }
        None => Ok(Viewer {
            user: None,
            csrf: String::new(),
            nav: Nav::default(),
        }),
    }
}

/// A public group as shown on the discovery page.
struct GroupCard {
    group: Group,
    members: usize,
    threads: usize,
    last_activity: Option<jiff::Timestamp>,
}

async fn group_cards(db: &mut Db, groups: Vec<Group>) -> Result<Vec<GroupCard>> {
    let mut cards = Vec::new();
    for group in groups {
        let threads = Thread::filter(Thread::fields().group_id().eq(group.id))
            .exec(&mut *db)
            .await?;
        cards.push(GroupCard {
            members: data::active_member_count(db, group.id).await?,
            threads: threads.len(),
            last_activity: threads.iter().map(|t| t.last_activity_at).max(),
            group,
        });
    }
    Ok(cards)
}

/// The viewer's active memberships with their groups, sorted by name.
async fn my_groups(db: &mut Db, user: UserId) -> Result<Vec<(Group, Member)>> {
    let mut mine = Vec::new();
    for m in data::active_memberships(db, user).await? {
        mine.push((data::group_by_id(db, m.group_id).await?, m));
    }
    mine.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    Ok(mine)
}

pub fn home(cx: &Cx, routes: AppRoutes, (mut db, auth): (Db, Auth<CommonsAuth>)) -> BoxView<'_> {
    view! {
        let v = viewer(cx, &auth, &mut db).await?;
        let now = cadre::data::now_utc(cx)?;
        let public = Group::filter(Group::fields().visibility().eq(crate::models::Visibility::Public))
            .order_by(Group::fields().name().asc())
            .exec(&mut db)
            .await?;
        let cards = group_cards(&mut db, public).await?;
        let mine = match &v.user { Some(user) => my_groups(&mut db, user.id).await?, None => Vec::new() };
        let invites = match &v.user { Some(user) => data::pending_invites_for(&mut db, &user.email, now).await?.len(), None => 0 };
        let signed_in = v.user.is_some();
        let signup = routes.signup_page.url_static();
        let inbox = routes.inbox.url_static();

        shell(title: "Discover", routes: routes.clone(), nav: v.nav.clone(),
            flash_banner()
            if signed_in {
                <h1 class="mb-6 font-display text-3xl tracking-tight">"Discover groups"</h1>
            } else {
                <section class="mb-10 grid items-center gap-8 md:grid-cols-[1.2fr_1fr]">
                    <div>
                        <p class=(EYEBROW)>"Neighbourhood groups"</p>
                        <h1 class="mt-2 font-display text-4xl leading-tight tracking-tight sm:text-5xl">"Talk it over with the people on your street."</h1>
                        <p class="mt-4 max-w-prose text-lg text-muted-foreground">"One account, many small groups: swap seeds, plan the building's repairs, lend a ladder. Public groups are open to read; private ones stay among their members."</p>
                        <p class="mt-6"><a href=(signup) class=(button_variants(ButtonVariant::Primary, ButtonSize::Lg)) data-cta="signup">"Create your account"</a></p>
                    </div>
                    street_drawing()
                </section>
            }
            if invites > 0 {
                <p class="mb-6 rounded-xl border border-accent/40 bg-accent/10 px-4 py-3 text-sm" data-pending-invites=(invites)>
                    "You have " (invites) " pending invitation(s). "
                    <a href=(inbox.clone()) class=(LINK)>"Review them in your inbox"</a>
                </p>
            }
            if !mine.is_empty() {
                <section aria-labelledby="mine-heading" class="mb-10">
                    <h2 id="mine-heading" class=(SUBHEADING)>"Your groups"</h2>
                    <ul class="mt-4 grid gap-3 sm:grid-cols-2">
                        for (group, member) in mine {
                            <li>
                                <a href=(routes.group.url(group.slug.clone())?) class="flex items-center gap-3 rounded-xl border border-border bg-card p-3 hover:border-primary/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
                                    emblem(kind: group.emblem)
                                    <span class="min-w-0 flex-1">
                                        <span class="block truncate font-medium">(group.name.clone())</span>
                                        <span class="text-xs text-muted-foreground">"You are a " (member.role.label())</span>
                                    </span>
                                    visibility_badge(visibility: group.visibility)
                                </a>
                            </li>
                        }
                    </ul>
                </section>
            }
            <section aria-labelledby="public-heading">
                <h2 id="public-heading" class=(SUBHEADING)>"Public groups"</h2>
                <p class="mt-1 text-sm text-muted-foreground">"Anyone can read these. Join to start topics and reply."</p>
                if cards.is_empty() {
                    <div class="mt-4">
                        empty_state(title: "No public groups yet",  "Run the seed command to add the demo neighbourhood." )
                    </div>
                }
                <ul class="mt-4 divide-y divide-border overflow-hidden rounded-2xl border border-border bg-card">
                    for card in cards {
                        <li class="flex gap-4 p-4 sm:p-5" data-group=(card.group.slug.clone())>
                            emblem(kind: card.group.emblem)
                            <div class="min-w-0 flex-1">
                                <a href=(routes.group.url(card.group.slug.clone())?) class="font-display text-lg text-foreground hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-sm">(card.group.name.clone())</a>
                                <p class="mt-0.5 text-sm text-muted-foreground">(card.group.about.clone())</p>
                                <p class="mt-2 text-xs text-muted-foreground">
                                    <span data-members=(card.members)>(card.members) " members"</span>
                                    " · " <span data-threads=(card.threads)>(card.threads) " topics"</span>
                                    if let Some(at) = card.last_activity {
                                        " · active " (when(at))
                                    }
                                </p>
                            </div>
                        </li>
                    }
                </ul>
            </section>
        )
    }
    .boxed()
}

/// Original line drawing of a terrace of houses with speech bubbles.
#[topcoat::view::component]
async fn street_drawing(cx: &Cx) -> Result<impl topcoat::view::View> {
    Ok(view! {
        <figure class="hidden rounded-3xl border border-border bg-card p-6 md:block">
            <svg viewBox="0 0 320 200" class="h-auto w-full" fill="none" role="img" aria-labelledby="street-title">
                <title id="street-title">"A terrace of three houses with speech bubbles above their roofs"</title>
                <path d="M10 180h300" class="stroke-border" stroke-width="2"></path>
                <g class="stroke-foreground" stroke-width="2" stroke-linejoin="round">
                    <path d="M30 180v-70l40-32 40 32v70z" class="fill-sprout/15"></path>
                    <path d="M110 180v-80l45-36 45 36v80z" class="fill-lantern/20"></path>
                    <path d="M200 180v-66l40-30 40 30v66z" class="fill-kettle/15"></path>
                    <rect x="58" y="140" width="22" height="40"></rect>
                    <rect x="142" y="136" width="26" height="44"></rect>
                    <rect x="228" y="142" width="22" height="38"></rect>
                    <rect x="124" y="104" width="18" height="16"></rect>
                    <rect x="168" y="104" width="18" height="16"></rect>
                </g>
                <g stroke-width="2" class="stroke-primary">
                    <path d="M40 52h52a8 8 0 0 1 8 8v14a8 8 0 0 1-8 8H62l-10 9v-9H40a8 8 0 0 1-8-8V60a8 8 0 0 1 8-8z" class="fill-card"></path>
                    <path d="M196 24h70a8 8 0 0 1 8 8v16a8 8 0 0 1-8 8h-50l-12 10V56h-8a8 8 0 0 1-8-8V32a8 8 0 0 1 8-8z" class="fill-card"></path>
                </g>
                <g class="fill-primary">
                    <circle cx="52" cy="67" r="3"></circle><circle cx="66" cy="67" r="3"></circle><circle cx="80" cy="67" r="3"></circle>
                </g>
                <path d="M206 40h50" class="stroke-accent" stroke-width="3" stroke-linecap="round"></path>
            </svg>
        </figure>
    })
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThreadFilter {
    #[default]
    All,
    Unread,
    Mine,
    Locked,
}

impl ThreadFilter {
    fn value(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Unread => "unread",
            Self::Mine => "mine",
            Self::Locked => "locked",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::All => "All topics",
            Self::Unread => "Unread",
            Self::Mine => "Started by me",
            Self::Locked => "Locked",
        }
    }
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct GroupQuery {
    #[serde(default)]
    #[garde(skip)]
    pub filter: ThreadFilter,
    #[serde(default = "first_page")]
    #[garde(range(min = 1, max = 10_000))]
    pub page: usize,
}

fn first_page() -> usize {
    1
}

pub struct ThreadRow {
    pub thread: Thread,
    pub author: String,
    pub replies: usize,
    pub unread: bool,
}

pub fn group_page(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let query: Validated<GroupQuery> = Validated::from_query(cx)?;
        let query = query.into_inner();
        let v = viewer(cx, &auth, &mut db).await?;
        let ctx = data::group_ctx(&mut db, &slug, v.id()).await?;
        let () = data::ensure_visible(&ctx.group, ctx.member.as_ref())?;
        let group = ctx.group.clone();
        let member = ctx.member.clone().filter(Member::is_active);
        let removed = ctx.member.as_ref().is_some_and(|m| m.status == MemberStatus::Removed);
        let marks = match v.id() { Some(id) => data::read_marks(&mut db, id).await?, None => HashMap::new() };

        // Visibility is settled above; filters run on the full list before paging.
        let threads: Vec<Thread> = Thread::filter(Thread::fields().group_id().eq(group.id))
            .order_by(Thread::fields().last_activity_at().desc())
            .exec(&mut db)
            .await?
            .into_iter()
            .filter(|t| match query.filter {
            ThreadFilter::All => true,
            ThreadFilter::Mine => Some(t.author_id) == v.id(),
            ThreadFilter::Locked => t.locked,
            ThreadFilter::Unread => v.user.is_some() && marks.get(&t.id).is_none_or(|r| *r < t.last_activity_at),
            })
            .collect();
        let total = threads.len();
        let pages = total.div_ceil(THREADS_PER_PAGE).max(1);
        let page = query.page.min(pages);
        let slice: Vec<Thread> = threads.into_iter().skip((page - 1) * THREADS_PER_PAGE).take(THREADS_PER_PAGE).collect();
        let ids: Vec<ThreadId> = slice.iter().map(|t| t.id).collect();
        let counts = data::visible_post_counts(&mut db, &ids).await?;
        let authors = data::users_by_id(&mut db, slice.iter().map(|t| t.author_id)).await?;
        let rows: Vec<ThreadRow> = slice.into_iter().map(|t| ThreadRow {
            author: authors.get(&t.author_id).map_or_else(|| "former neighbour".to_owned(), |u| u.display_name.clone()),
            replies: counts.get(&t.id).copied().unwrap_or(0).saturating_sub(1),
            unread: v.user.is_some() && marks.get(&t.id).is_none_or(|r| *r < t.last_activity_at),
            thread: t,
        }).collect();
        let members = data::active_member_count(&mut db, group.id).await?;
        let base = routes.group.url(group.slug.clone())?;
        let filter = query.filter;
        let filters: Vec<ThreadFilter> = if v.user.is_some() {
            vec![ThreadFilter::All, ThreadFilter::Unread, ThreadFilter::Mine, ThreadFilter::Locked]
        } else {
            vec![ThreadFilter::All, ThreadFilter::Locked]
        };
        let prev = (page > 1).then(|| format!("{base}?filter={}&page={}", filter.value(), page - 1));
        let next = (page < pages).then(|| format!("{base}?filter={}&page={}", filter.value(), page + 1));
        let flash = cx.flash();
        let old_title = flash.old(crate::actions::NewThreadForm::TITLE).unwrap_or_default().to_owned();
        let old_body = flash.old(crate::actions::NewThreadForm::BODY).unwrap_or_default().to_owned();
        let has_errors = !flash.errors(crate::actions::NewThreadForm::TITLE).is_empty() || !flash.errors(crate::actions::NewThreadForm::BODY).is_empty();
        let token = v.csrf.clone();
        let signed_in = v.user.is_some();
        let login = format!("{}?next={}", routes.login_page.url_static(), base);

        shell(title: &group.name, routes: routes.clone(), nav: v.nav.clone(),
            flash_banner()
            <div class="grid gap-8 lg:grid-cols-[1fr_18rem]">
                <div class="min-w-0">
                    group_banner(group: group.clone(), routes: routes.clone())
                    if let Some(_m) = &member {
                        <details class="mt-6 rounded-2xl border border-border bg-card p-4 open:pb-5" open=(has_errors)>
                            <summary class="cursor-pointer font-medium text-foreground">"Start a new topic"</summary>
                            <form (routes.new_thread.url(group.slug.clone())?.form_attrs()) class="mt-4 space-y-4">
                                <input type="hidden" name="_csrf" value=(token.clone())>
                                <div>
                                    <label for="topic-title" class=(LABEL)>"Title"</label>
                                    <input id="topic-title" name="title" class=(INPUT) required=(true) minlength="3" maxlength="120" value=(old_title)>
                                    field_errors(field: "title")
                                </div>
                                <div>
                                    <label for="topic-body" class=(LABEL)>"Opening post"</label>
                                    <textarea id="topic-body" name="body" rows="5" class=(INPUT) required=(true) maxlength="5000">(old_body)</textarea>
                                    <p class=(HINT)>"Mention a neighbour with @handle to let them know."</p>
                                    field_errors(field: "body")
                                </div>
                                button(attrs: attributes! { type="submit" }, "Post topic")
                            </form>
                        </details>
                    }
                    <nav aria-label="Topic filters" class="mt-6 flex flex-wrap gap-1 border-b border-border">
                        for f in filters {
                            if f == filter {
                                <a href=(format!("{base}?filter={}", f.value())) aria-current="page" class="-mb-px border-b-2 border-primary px-3 py-2 text-sm font-medium text-foreground">(f.label())</a>
                            } else {
                                <a href=(format!("{base}?filter={}", f.value())) class="-mb-px border-b-2 border-transparent px-3 py-2 text-sm text-muted-foreground hover:text-foreground">(f.label())</a>
                            }
                        }
                    </nav>
                    if rows.is_empty() {
                        <div class="mt-4">
                            empty_state(title: "No topics here",
                                if filter == ThreadFilter::All { "Be the first to start a conversation." } else { "Nothing matches this filter." }
                            )
                        </div>
                    } else {
                        <ol class="divide-y divide-border" data-thread-list="">
                            for row in rows {
                                <li class="flex items-start gap-3 py-3">
                                    if row.unread {
                                        <span class="mt-2 size-2.5 shrink-0 rounded-full bg-accent" data-unread-marker=""></span>
                                        <span class="sr-only">"Unread: "</span>
                                    } else {
                                        <span class="mt-2 size-2.5 shrink-0 rounded-full border border-border"></span>
                                    }
                                    <div class="min-w-0 flex-1">
                                        <a href=(routes.thread.url(row.thread.id)?) class="font-medium text-foreground hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-sm" data-thread-title="">(row.thread.title.clone())</a>
                                        if row.thread.locked {
                                            <span class="ml-2 rounded-full border border-border px-2 py-0.5 text-xs text-muted-foreground">"Locked"</span>
                                        }
                                        <p class="mt-0.5 text-xs text-muted-foreground">
                                            "by " (row.author) " · "
                                            <span data-replies=(row.replies)>(row.replies) if row.replies == 1 { " reply" } else { " replies" }</span>
                                            " · " (when(row.thread.last_activity_at))
                                        </p>
                                    </div>
                                </li>
                            }
                        </ol>
                    }
                    <nav aria-label="Pages" class="mt-4 flex items-center justify-between text-sm">
                        if let Some(prev) = prev { <a href=(prev) rel="prev" class=(LINK)>"← Newer"</a> } else { <span></span> }
                        <span class="text-muted-foreground">"Page " (page) " of " (pages)</span>
                        if let Some(next) = next { <a href=(next) rel="next" class=(LINK)>"Older →"</a> } else { <span></span> }
                    </nav>
                </div>
                <aside aria-label="Membership" class="space-y-4">
                    <div class=(PANEL)>
                        <p class=(EYEBROW)>"Membership"</p>
                        <p class="mt-2 text-sm"><span data-member-count=(members)>(members)</span> " active members"</p>
                        if let Some(m) = &member {
                            <p class="mt-1 text-sm text-muted-foreground">"You are a " (m.role.label()) "."</p>
                            <form (routes.preferences.url(group.slug.clone())?.form_attrs()) class="mt-4 space-y-2">
                                <input type="hidden" name="_csrf" value=(token.clone())>
                                <input type="hidden" name="back" value="group">
                                <label for="notify" class=(LABEL)>"Notify me about"</label>
                                <select id="notify" name="notify" class=(INPUT)>
                                    for pref in [NotifyPref::All, NotifyPref::Mentions, NotifyPref::Off] {
                                        <option value=(pref.value()) selected=(pref == m.notify)>(pref.label())</option>
                                    }
                                </select>
                                button(variant: ButtonVariant::Secondary, size: ButtonSize::Sm, attrs: attributes! { type="submit" }, "Save preference")
                            </form>
                            <div class="mt-4 flex flex-wrap gap-2 border-t border-border pt-4">
                                if m.moderates() {
                                    <a href=(routes.manage.url(group.slug.clone())?) class=(button_variants(ButtonVariant::Outline, ButtonSize::Sm))>"Manage group"</a>
                                }
                                post_button(action: routes.leave.url(group.slug.clone())?.form_attrs(), token: token.clone(), label: "Leave group".to_owned(), variant: ButtonVariant::Ghost)
                            </div>
                        } else if removed {
                            <p class="mt-2 text-sm text-destructive">"A moderator removed you from this group. You can still read it."</p>
                        } else if signed_in {
                            <p class="mt-4"><a href=(routes.join_page.url(group.slug.clone())?) class=(button_variants(ButtonVariant::Primary, ButtonSize::Md)) data-join-link="">"Join this group"</a></p>
                        } else {
                            <p class="mt-4"><a href=(login) class=(button_variants(ButtonVariant::Primary, ButtonSize::Md))>"Sign in to join"</a></p>
                        }
                    </div>
                </aside>
            </div>
        )
    }
    .boxed()
}

pub fn join_page(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let v = viewer(cx, &auth, &mut db).await?;
        let ctx = data::group_ctx(&mut db, &slug, v.id()).await?;
        let () = data::ensure_visible(&ctx.group, ctx.member.as_ref())?;
        let user = v.user.clone().ok_or(CommonsError::NotFound)?;
        let () = crate::auth::JoinGroup.check(&user, &ctx)?;
        let () = ctx.ensure_new_member()?;
        let group = ctx.group.clone();
        let members = data::active_member_count(&mut db, group.id).await?;
        shell(title: "Join", routes: routes.clone(), nav: v.nav.clone(),
            <section class="mx-auto max-w-xl space-y-6">
                group_banner(group: group.clone(), routes: routes.clone())
                <div class=(PANEL)>
                    <h2 class=(SUBHEADING)>"Join " (group.name.clone()) "?"</h2>
                    <ul class="mt-3 list-disc space-y-1 pl-5 text-sm text-muted-foreground">
                        <li>"Your display name and handle (@" (user.handle.clone()) ") appear next to your posts."</li>
                        <li>"You will join " (members) " neighbours already here."</li>
                        <li>"By default you are notified about replies and mentions. You can change this any time."</li>
                    </ul>
                    <div class="mt-5 flex flex-wrap gap-3">
                        post_button(action: routes.join.url(group.slug.clone())?.form_attrs(), token: v.csrf.clone(), label: format!("Join {}", group.name))
                        <a href=(routes.group.url(group.slug.clone())?) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Not now"</a>
                    </div>
                </div>
            </section>
        )
    }
    .boxed()
}

#[derive(Debug, Default, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ThreadQuery {
    #[serde(default)]
    #[garde(skip)]
    pub reply_to: Option<PostId>,
}

pub struct PostView {
    pub post: Post,
    pub author: Option<User>,
    pub author_role: Option<Role>,
    pub parent: Option<(Post, Option<User>)>,
    pub reactions: Vec<(ReactionKind, usize, bool)>,
    pub is_new: bool,
}

async fn reactions_for(db: &mut Db, posts: &[Post]) -> Result<Vec<Reaction>> {
    let mut all = Vec::new();
    for post in posts {
        all.extend(
            Reaction::filter(Reaction::fields().post_id().eq(post.id))
                .exec(&mut *db)
                .await?,
        );
    }
    Ok(all)
}

pub fn thread_page(
    cx: &Cx,
    thread_id: ThreadId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let query: Validated<ThreadQuery> = Validated::from_query(cx)?;
        let query = query.into_inner();
        let v = viewer(cx, &auth, &mut db).await?;
        let ctx = data::thread_ctx(&mut db, thread_id, v.id()).await?;
        let () = data::ensure_visible(&ctx.group, ctx.member.as_ref())?;
        let group = ctx.group.clone();
        let thread = ctx.thread.clone();
        let member = ctx.member.clone().filter(Member::is_active);
        let removed = ctx.member.as_ref().is_some_and(|m| m.status == MemberStatus::Removed);
        let posts = Post::filter(Post::fields().thread_id().eq(thread.id))
            .order_by(Post::fields().id().asc())
            .exec(&mut db)
            .await?;
        let by_id: HashMap<PostId, Post> = posts.iter().map(|p| (p.id, p.clone())).collect();
        let users = data::users_by_id(&mut db, posts.iter().map(|p| p.author_id)).await?;
        let roles: HashMap<UserId, Role> = Member::filter(Member::fields().group_id().eq(group.id))
            .filter(Member::fields().status().eq(MemberStatus::Active))
            .exec(&mut db).await?
            .into_iter().map(|m| (m.user_id, m.role)).collect();
        let reactions = reactions_for(&mut db, &posts).await?;
        let read_at = match v.id() {
            Some(id) => data::read_marks(&mut db, id).await?.get(&thread.id).copied(),
            None => None,
        };
        let muted = match v.id() {
            Some(id) => Mute::filter(Mute::fields().key().eq(pair_key(thread.id, id))).first().exec(&mut db).await?.is_some(),
            None => false,
        };
        let me = v.id();
        let views: Vec<PostView> = posts.iter().map(|p| PostView {
            author: users.get(&p.author_id).cloned(),
            author_role: roles.get(&p.author_id).copied(),
            parent: p.parent_id.and_then(|id| by_id.get(&id)).map(|parent| (parent.clone(), users.get(&parent.author_id).cloned())),
            reactions: ReactionKind::ALL.iter().map(|kind| {
                let of_kind = reactions.iter().filter(|r| r.post_id == p.id && r.kind == *kind);
                let mine = of_kind.clone().any(|r| Some(r.user_id) == me);
                (*kind, of_kind.count(), mine)
            }).collect(),
            is_new: me.is_some() && read_at.is_none_or(|at| p.created_at > at),
            post: p.clone(),
        }).collect();
        let reply_to = query.reply_to.and_then(|id| by_id.get(&id)).filter(|p| p.is_visible()).cloned();
        let reply_to_name = reply_to.as_ref().and_then(|p| users.get(&p.author_id)).map(|u| u.display_name.clone());
        let flash = cx.flash();
        let old_body = flash.old(crate::actions::ReplyForm::BODY).unwrap_or_default().to_owned();
        let token = v.csrf.clone();
        let can_reply = member.is_some() && !thread.locked;
        let moderates = member.as_ref().is_some_and(Member::moderates);
        let signed_in = v.user.is_some();
        let thread_url = routes.thread.url(thread.id)?;
        let unread_posts = views.iter().filter(|p| p.is_new).count();

        shell(title: &thread.title, routes: routes.clone(), nav: v.nav.clone(),
            flash_banner()
            <nav aria-label="Breadcrumb" class="mb-4 flex items-center gap-2 text-sm">
                emblem(kind: group.emblem)
                <a href=(routes.group.url(group.slug.clone())?) class=(LINK) data-back-to-group="">(group.name.clone())</a>
                visibility_badge(visibility: group.visibility)
            </nav>
            <article class="mx-auto max-w-3xl">
                <header class="border-b border-border pb-4">
                    <h1 class=(HEADING)>(thread.title.clone())</h1>
                    <p class="mt-2 text-sm text-muted-foreground">
                        (views.len()) " posts · started " (when(thread.created_at))
                        if unread_posts > 0 { " · " <span data-new-posts=(unread_posts)>(unread_posts) " new"</span> }
                    </p>
                    if thread.locked {
                        <p class="mt-3 rounded-xl border border-kettle/40 bg-kettle/10 px-4 py-3 text-sm" data-locked="" role="note">
                            <strong>"Locked. "</strong> "New replies are closed."
                            if let Some(note) = thread.lock_note.clone() { " Moderator note: " (note) }
                        </p>
                    }
                    if signed_in {
                        <div class="mt-3 flex flex-wrap gap-2">
                            post_button(action: routes.mute.url(thread.id)?.form_attrs(), token: token.clone(), label: if muted { "Unmute thread".to_owned() } else { "Mute thread".to_owned() }, variant: ButtonVariant::Outline, pressed: Some(muted))
                            if unread_posts > 0 {
                                post_button(action: routes.mark_read.url(thread.id)?.form_attrs(), token: token.clone(), label: "Mark as read".to_owned(), variant: ButtonVariant::Outline)
                            }
                            if moderates {
                                post_button(action: routes.lock.url(thread.id)?.form_attrs(), token: token.clone(), label: if thread.locked { "Unlock thread".to_owned() } else { "Lock thread".to_owned() }, variant: ButtonVariant::Secondary,
                                    <input type="hidden" name="lock" value=(if thread.locked { "false" } else { "true" })>
                                    <label class="sr-only" for="lock-note">"Moderator note"</label>
                                    <input id="lock-note" name="note" placeholder="Note (optional)" maxlength="200" class="mr-2 h-8 rounded-md border border-border bg-card px-2 text-sm">
                                )
                            }
                        </div>
                    }
                </header>
                <ol class="mt-2 divide-y divide-border">
                    for pv in views {
                        <li id=(format!("post-{}", pv.post.id)) class="py-5" data-post=(pv.post.id.to_string())>
                            post_block(pv: pv, routes: routes.clone(), token: token.clone(), me: me, member_active: member.is_some(), locked: thread.locked, thread_url: thread_url.to_string())
                        </li>
                    }
                </ol>
                <section id="reply" aria-labelledby="reply-heading" class="mt-6 border-t border-border pt-6">
                    <h2 id="reply-heading" class=(SUBHEADING)>"Reply"</h2>
                    if can_reply {
                        <form (routes.reply.url(thread.id)?.form_attrs()) class="mt-3 space-y-3">
                            <input type="hidden" name="_csrf" value=(token.clone())>
                            if let Some(parent) = &reply_to {
                                <input type="hidden" name="parent_id" value=(parent.id.to_string())>
                                <blockquote class="rounded-lg border-l-4 border-accent bg-accent/8 px-3 py-2 text-sm text-muted-foreground" data-reply-context="">
                                    "Replying to " (reply_to_name.clone().unwrap_or_default()) ": “" (excerpt(&parent.body, 140)) "” "
                                    <a href=(thread_url.clone()) class=(LINK)>"Cancel quote"</a>
                                </blockquote>
                            }
                            <label for="reply-body" class=(LABEL)>"Your reply"</label>
                            <textarea id="reply-body" name="body" rows="4" class=(INPUT) required=(true) maxlength="5000">(old_body)</textarea>
                            field_errors(field: "body")
                            <p class=(HINT)>"Use @handle to mention a neighbour."</p>
                            button(attrs: attributes! { type="submit" }, "Post reply")
                        </form>
                    } else if thread.locked {
                        <p class="mt-2 text-sm text-muted-foreground">"This thread is locked by a moderator."</p>
                    } else if removed {
                        <p class="mt-2 text-sm text-muted-foreground">"You were removed from this group and can no longer reply."</p>
                    } else if signed_in {
                        <p class="mt-2 text-sm"><a href=(routes.join_page.url(group.slug.clone())?) class=(LINK)>"Join " (group.name.clone())</a> " to reply."</p>
                    } else {
                        <p class="mt-2 text-sm"><a href=(format!("{}?next={}", routes.login_page.url_static(), thread_url)) class=(LINK)>"Sign in"</a> " to reply."</p>
                    }
                </section>
            </article>
        )
    }
    .boxed()
}

#[topcoat::view::component]
async fn post_block(
    cx: &Cx,
    pv: PostView,
    routes: AppRoutes,
    token: String,
    me: Option<UserId>,
    member_active: bool,
    locked: bool,
    thread_url: String,
) -> Result<impl topcoat::view::View> {
    let post = pv.post;
    let name = pv
        .author
        .as_ref()
        .map_or_else(|| "former neighbour".to_owned(), |u| u.display_name.clone());
    let profile = pv
        .author
        .as_ref()
        .map(|u| routes.person.url(u.handle.clone()))
        .transpose()?;
    let mine = Some(post.author_id) == me;
    let visible = post.is_visible();
    let state = post.state;
    Ok(view! {
        <div class="flex items-baseline justify-between gap-3">
            <p class="text-sm">
                if let Some(profile) = profile {
                    <a href=(profile) class="font-semibold text-foreground hover:underline">(name)</a>
                } else {
                    <span class="font-semibold">(name)</span>
                }
                if let Some(role) = pv.author_role.filter(|r| r.moderates()) {
                    <span class="ml-2 rounded-full bg-primary/10 px-2 py-0.5 text-xs text-primary">(role.label())</span>
                }
                if pv.is_new && visible {
                    <span class="ml-2 rounded-full bg-accent px-2 py-0.5 text-xs font-semibold text-accent-foreground">"New"</span>
                }
            </p>
            <p class="shrink-0 text-xs text-muted-foreground">
                <time datetime=(post.created_at.to_string())>(when(post.created_at))</time>
                if post.edited_at.is_some() && visible { " · edited" }
            </p>
        </div>
        if let Some((parent, parent_author)) = pv.parent {
            <blockquote class="mt-2 rounded-lg border-l-4 border-border bg-foreground/3 px-3 py-2 text-sm text-muted-foreground" data-quote=(parent.id.to_string())>
                if parent.is_visible() {
                    <a href=(format!("{thread_url}#post-{}", parent.id)) class="font-medium text-foreground hover:underline">(parent_author.map_or_else(|| "former neighbour".to_owned(), |u| u.display_name))</a>
                    ": “" (excerpt(&parent.body, 160)) "”"
                } else {
                    <em>"Replying to a post that is no longer available."</em>
                }
            </blockquote>
        }
        match state {
            PostState::Visible => {
                <div class="mt-2 whitespace-pre-line leading-relaxed text-foreground" data-body="">(post.body.clone())</div>
            }
            PostState::Retracted => {
                <p class="mt-2 text-sm italic text-muted-foreground" data-tombstone="retracted">"Retracted by its author."</p>
            }
            PostState::Hidden => {
                <p class="mt-2 text-sm italic text-muted-foreground" data-tombstone="hidden">"Hidden by a moderator."</p>
            }
        }
        if visible {
            <div class="mt-3 flex flex-wrap items-center gap-2">
                for (kind, count, pressed) in pv.reactions {
                    if member_active {
                        post_button(action: routes.react.url(post.id)?.form_attrs(), token: token.clone(), label: if count > 0 { format!("{} · {count}", kind.label()) } else { kind.label().to_owned() }, variant: if pressed { ButtonVariant::Secondary } else { ButtonVariant::Ghost }, pressed: Some(pressed),
                            <input type="hidden" name="kind" value=(kind.value())>
                        )
                    } else if count > 0 {
                        <span class="rounded-md px-2 py-1 text-xs text-muted-foreground">(kind.label()) " " (count)</span>
                    }
                }
                if member_active && !locked {
                    <a href=(format!("{thread_url}?reply_to={}#reply", post.id)) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Quote & reply"</a>
                }
                if member_active && mine {
                    if !locked {
                        <a href=(routes.edit_page.url(post.id)?) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Edit"</a>
                    }
                    <details>
                        <summary class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Retract"</summary>
                        <div class="mt-2 rounded-lg border border-border bg-card p-3 text-sm">
                            <p class="mb-2 text-muted-foreground">"Your words are removed for everyone. Replies stay, quoting a retracted post."</p>
                            post_button(action: routes.retract.url(post.id)?.form_attrs(), token: token.clone(), label: "Retract permanently".to_owned(), variant: ButtonVariant::Destructive)
                        </div>
                    </details>
                }
                if member_active && !mine {
                    <details class="relative">
                        <summary class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Report"</summary>
                        <form (routes.report.url(post.id)?.form_attrs()) class="mt-2 flex flex-wrap items-end gap-2 rounded-lg border border-border bg-card p-3">
                            <input type="hidden" name="_csrf" value=(token.clone())>
                            <label class="text-sm" for=(format!("reason-{}", post.id))>"What is wrong?"</label>
                            <input id=(format!("reason-{}", post.id)) name="reason" required=(true) minlength="3" maxlength="300" class=(INPUT)>
                            button(variant: ButtonVariant::Destructive, size: ButtonSize::Sm, attrs: attributes! { type="submit" }, "Send report")
                        </form>
                    </details>
                }
            </div>
        }
    })
}

pub fn edit_page(
    cx: &Cx,
    post_id: PostId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let v = viewer(cx, &auth, &mut db).await?;
        let user = v.user.clone().ok_or(CommonsError::NotFound)?;
        let ctx = data::post_ctx(&mut db, post_id, Some(user.id)).await?;
        let () = data::ensure_visible(&ctx.group, ctx.member.as_ref())?;
        let () = crate::auth::EditPost.check(&user, &ctx)?;
        let flash = cx.flash();
        let body = flash.old(crate::actions::EditForm::BODY).map_or_else(|| ctx.post.body.clone(), ToOwned::to_owned);
        let back = routes.thread.url(ctx.thread.id)?;
        shell(title: "Edit post", routes: routes.clone(), nav: v.nav.clone(),
            <section class="mx-auto max-w-2xl">
                <a href=(back.clone()) class=(LINK)>"← Back to " (ctx.thread.title.clone())</a>
                <h1 class=(class!(HEADING, "mt-4"))>"Edit your post"</h1>
                <form (routes.edit.url(post_id)?.form_attrs()) class="mt-4 space-y-3">
                    <input type="hidden" name="_csrf" value=(v.csrf.clone())>
                    <label for="edit-body" class=(LABEL)>"Post"</label>
                    <textarea id="edit-body" name="body" rows="8" class=(INPUT) required=(true) maxlength="5000">(body)</textarea>
                    field_errors(field: "body")
                    <div class="flex gap-3">
                        button(attrs: attributes! { type="submit" }, "Save changes")
                        <a href=(back) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Md))>"Cancel"</a>
                    </div>
                </form>
            </section>
        )
    }
    .boxed()
}

#[derive(Debug, Default, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SearchQuery {
    #[serde(default)]
    #[garde(length(max = 80))]
    pub q: String,
}

pub struct SearchHit {
    pub group: Group,
    pub thread: Thread,
    pub snippet: Option<String>,
}

/// Searches titles and post bodies in groups the viewer may read. Private groups are
/// removed from the candidate set in the query itself.
pub async fn search_visible(
    db: &mut Db,
    viewer: Option<UserId>,
    q: &str,
) -> Result<Vec<SearchHit>> {
    let q = q.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let groups: HashMap<_, Group> = data::visible_groups(db, viewer)
        .await?
        .into_iter()
        .map(|g| (g.id, g))
        .collect();
    let pattern = format!("%{}%", escape_like(q));
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut posts = Vec::new();
    // Candidates come only from visible groups; nothing from elsewhere is ever loaded.
    for group in groups.values() {
        let threads = Thread::filter(Thread::fields().group_id().eq(group.id))
            .filter(Thread::fields().title().like(pattern.clone()))
            .exec(&mut *db)
            .await?;
        for thread in threads {
            hits.push(SearchHit {
                group: group.clone(),
                thread,
                snippet: None,
            });
        }
        posts.extend(
            Post::filter(Post::fields().group_id().eq(group.id))
                .filter(Post::fields().state().eq(PostState::Visible))
                .filter(Post::fields().body().like(pattern.clone()))
                .exec(&mut *db)
                .await?,
        );
    }
    posts.sort_by_key(|p| std::cmp::Reverse(p.id));
    posts.truncate(30);
    for post in posts {
        if hits
            .iter()
            .any(|h| h.thread.id == post.thread_id && h.snippet.is_some())
        {
            continue;
        }
        let Some(thread) = Thread::filter(Thread::fields().id().eq(post.thread_id))
            .first()
            .exec(db)
            .await?
        else {
            continue;
        };
        hits.retain(|h| h.thread.id != thread.id);
        hits.push(SearchHit {
            group: groups[&thread.group_id].clone(),
            thread,
            snippet: Some(excerpt(&post.body, 180)),
        });
    }
    Ok(hits)
}

fn escape_like(q: &str) -> String {
    q.replace(['%', '_'], " ")
}

pub fn search_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let query: Validated<SearchQuery> = Validated::from_query(cx)?;
        let q = query.into_inner().q;
        let v = viewer(cx, &auth, &mut db).await?;
        let hits = search_visible(&mut db, v.id(), &q).await?;
        let searched = !q.trim().is_empty();
        shell(title: "Search", routes: routes.clone(), nav: v.nav.clone(),
            <section class="mx-auto max-w-3xl">
                <h1 class=(HEADING)>"Search"</h1>
                <form (routes.search.url_static().form_attrs()) role="search" class="mt-4 flex gap-2">
                    <label for="q" class="sr-only">"Search topics and posts"</label>
                    <input id="q" name="q" type="search" value=(q.clone()) maxlength="80" placeholder="seeds, boiler, ladder…" class=(INPUT)>
                    button(attrs: attributes! { type="submit" }, "Search")
                </form>
                <p class="mt-2 text-xs text-muted-foreground">"Results include public groups and private groups you belong to."</p>
                if searched && hits.is_empty() {
                    <div class="mt-6">empty_state(title: "Nothing found",  "Try a shorter word." )</div>
                }
                <ul class="mt-6 space-y-3" data-search-results="">
                    for hit in hits {
                        <li class=(PANEL)>
                            <div class="flex items-center gap-2 text-xs text-muted-foreground">
                                (hit.group.name.clone())
                            </div>
                            <a href=(routes.thread.url(hit.thread.id)?) class="mt-1 block font-medium hover:underline">(hit.thread.title.clone())</a>
                            if let Some(snippet) = hit.snippet {
                                <p class="mt-1 text-sm text-muted-foreground">(snippet)</p>
                            }
                        </li>
                    }
                </ul>
            </section>
        )
    }
    .boxed()
}

/// A person's groups and posts, limited to groups the viewer may see.
async fn person_activity(
    db: &mut Db,
    visible: &HashMap<crate::models::GroupId, Group>,
    person: UserId,
) -> Result<(Vec<(Group, Role)>, Vec<(Post, Thread)>)> {
    let mut groups: Vec<(Group, Role)> = data::active_memberships(db, person)
        .await?
        .into_iter()
        .filter_map(|m| visible.get(&m.group_id).map(|g| (g.clone(), m.role)))
        .collect();
    groups.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    // Filter to visible groups first, then take the most recent twenty.
    let posts: Vec<Post> = Post::filter(Post::fields().author_id().eq(person))
        .filter(Post::fields().state().eq(PostState::Visible))
        .order_by(Post::fields().id().desc())
        .exec(&mut *db)
        .await?
        .into_iter()
        .filter(|p| visible.contains_key(&p.group_id))
        .take(20)
        .collect();
    let mut recent = Vec::new();
    for post in posts {
        if let Some(thread) = Thread::filter(Thread::fields().id().eq(post.thread_id))
            .first()
            .exec(&mut *db)
            .await?
        {
            recent.push((post, thread));
        }
    }
    Ok((groups, recent))
}

pub fn person_page(
    cx: &Cx,
    handle: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let v = viewer(cx, &auth, &mut db).await?;
        let person = User::filter(User::fields().handle().eq(handle.to_ascii_lowercase()))
            .first().exec(&mut db).await?.ok_or(CommonsError::NotFound)?;
        let visible: HashMap<_, Group> = data::visible_groups(&mut db, v.id()).await?.into_iter().map(|g| (g.id, g)).collect();
        let (groups, recent) = person_activity(&mut db, &visible, person.id).await?;
        shell(title: &person.display_name, routes: routes.clone(), nav: v.nav.clone(),
            <section class="mx-auto max-w-3xl">
                <p class=(EYEBROW)>"Neighbour"</p>
                <h1 class=(HEADING)>(person.display_name.clone())</h1>
                <p class="text-muted-foreground">"@" (person.handle.clone()) " · joined " (when(person.created_at))</p>
                <h2 class=(class!(SUBHEADING, "mt-8"))>"Groups"</h2>
                if groups.is_empty() {
                    <p class="mt-2 text-sm text-muted-foreground">"No groups you can see."</p>
                }
                <ul class="mt-3 flex flex-wrap gap-2">
                    for (group, role) in groups {
                        <li>
                            <a href=(routes.group.url(group.slug.clone())?) class="inline-flex items-center gap-2 rounded-full border border-border bg-card py-1 pr-3 pl-1 text-sm hover:border-primary/40">
                                emblem(kind: group.emblem)
                                (group.name.clone())
                                if role.moderates() { <span class="text-xs text-muted-foreground">"· " (role.label())</span> }
                            </a>
                        </li>
                    }
                </ul>
                <h2 class=(class!(SUBHEADING, "mt-8"))>"Recent posts"</h2>
                if recent.is_empty() {
                    <p class="mt-2 text-sm text-muted-foreground">"Nothing visible to you yet."</p>
                }
                <ul class="mt-3 space-y-3" data-person-posts="">
                    for (post, thread) in recent {
                        <li class=(PANEL)>
                            <a href=(routes.thread.url(thread.id)?) class="font-medium hover:underline">(thread.title.clone())</a>
                            <p class="mt-1 text-sm text-muted-foreground">(excerpt(&post.body, 200))</p>
                            <p class="mt-1 text-xs text-muted-foreground">(when(post.created_at))</p>
                        </li>
                    }
                </ul>
            </section>
        )
    }
    .boxed()
}

pub fn inbox_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let v = viewer(cx, &auth, &mut db).await?;
        let user = v.user.clone().ok_or(CommonsError::NotFound)?;
        let now = cadre::data::now_utc(cx)?;
        let items = data::inbox(&mut db, user.id).await?;
        let invites = data::pending_invites_for(&mut db, &user.email, now).await?;
        let prefs = my_groups(&mut db, user.id).await?;
        let unread = items.iter().filter(|i| i.notification.read_at.is_none()).count();
        let token = v.csrf.clone();
        shell(title: "Inbox", routes: routes.clone(), nav: v.nav.clone(),
            flash_banner()
            <div class="grid gap-8 lg:grid-cols-[1fr_18rem]">
                <section aria-labelledby="inbox-heading" class="min-w-0">
                    <div class="flex flex-wrap items-center justify-between gap-3">
                        <h1 id="inbox-heading" class=(HEADING)>"Inbox"</h1>
                        if unread > 0 {
                            post_button(action: routes.inbox_read_all.url_static().form_attrs(), token: token.clone(), label: "Mark all read".to_owned(), variant: ButtonVariant::Outline)
                        }
                    </div>
                    <p class="mt-1 text-sm text-muted-foreground" data-inbox-unread=(unread)>(unread) " unread"</p>
                    if !invites.is_empty() {
                        <h2 class=(class!(SUBHEADING, "mt-6"))>"Invitations"</h2>
                        <ul class="mt-3 space-y-2">
                            for (invite, group) in invites {
                                <li class="flex items-center gap-3 rounded-xl border border-accent/40 bg-accent/8 p-3">
                                    emblem(kind: group.emblem)
                                    <div class="min-w-0 flex-1 text-sm">
                                        <p class="font-medium">(group.name.clone())</p>
                                        <p class="text-xs text-muted-foreground">"Expires " (when(invite.expires_at))</p>
                                    </div>
                                    <a href=(routes.invitation.url(invite.id)?) class=(button_variants(ButtonVariant::Primary, ButtonSize::Sm))>"Review"</a>
                                </li>
                            }
                        </ul>
                    }
                    if items.is_empty() {
                        <div class="mt-6">empty_state(title: "You're all caught up",  "Replies to your posts and @mentions will appear here." )</div>
                    }
                    <ul class="mt-6 divide-y divide-border" data-inbox="">
                        for item in items {
                            <li class="flex items-start gap-3 py-3" data-notification=(item.notification.id.to_string())>
                                if item.notification.read_at.is_none() {
                                    <span class="mt-2 size-2.5 shrink-0 rounded-full bg-accent" data-unread-marker=""></span>
                                    <span class="sr-only">"Unread: "</span>
                                } else {
                                    <span class="mt-2 size-2.5 shrink-0 rounded-full border border-border"></span>
                                }
                                <div class="min-w-0 flex-1 text-sm">
                                    <p>
                                        <strong>(item.actor.as_ref().map_or_else(|| "A neighbour".to_owned(), |u| u.display_name.clone()))</strong>
                                        match item.notification.kind {
                                            crate::models::NoticeKind::Mention => { " mentioned you in " }
                                            crate::models::NoticeKind::Reply => { " replied in " }
                                        }
                                        <a href=(format!("{}#post-{}", routes.thread.url(item.thread.id)?, item.post.id)) class=(LINK)>(item.thread.title.clone())</a>
                                    </p>
                                    <p class="mt-0.5 text-muted-foreground">"“" (excerpt(&item.post.body, 140)) "”"</p>
                                    <p class="mt-0.5 text-xs text-muted-foreground">(item.group.name.clone()) " · " (when(item.notification.created_at))</p>
                                </div>
                                if item.notification.read_at.is_none() {
                                    post_button(action: routes.inbox_read.url(item.notification.id)?.form_attrs(), token: token.clone(), label: "Mark read".to_owned(), variant: ButtonVariant::Ghost)
                                }
                            </li>
                        }
                    </ul>
                </section>
                <aside aria-labelledby="prefs-heading" class=(PANEL)>
                    <h2 id="prefs-heading" class=(SUBHEADING)>"Notifications"</h2>
                    <p class="mt-1 text-xs text-muted-foreground">"Choose per group. Muted threads never notify."</p>
                    if prefs.is_empty() {
                        <p class="mt-3 text-sm text-muted-foreground">"Join a group to set preferences."</p>
                    }
                    <ul class="mt-3 space-y-4">
                        for (group, member) in prefs {
                            <li>
                                <form (routes.preferences.url(group.slug.clone())?.form_attrs()) class="space-y-1">
                                    <input type="hidden" name="_csrf" value=(token.clone())>
                                    <input type="hidden" name="back" value="inbox">
                                    <label for=(format!("notify-{}", group.id)) class=(LABEL)>(group.name.clone())</label>
                                    <div class="flex gap-2">
                                        <select id=(format!("notify-{}", group.id)) name="notify" class=(INPUT)>
                                            for pref in [NotifyPref::All, NotifyPref::Mentions, NotifyPref::Off] {
                                                <option value=(pref.value()) selected=(pref == member.notify)>(pref.label())</option>
                                            }
                                        </select>
                                        button(variant: ButtonVariant::Secondary, size: ButtonSize::Md, attrs: attributes! { type="submit" }, "Save")
                                    </div>
                                </form>
                            </li>
                        }
                    </ul>
                </aside>
            </div>
        )
    }
    .boxed()
}

async fn sorted_members(db: &mut Db, group: crate::models::GroupId) -> Result<Vec<Member>> {
    let mut members = Member::filter(Member::fields().group_id().eq(group))
        .exec(db)
        .await?;
    members.sort_by_key(|m| (m.status != MemberStatus::Active, !m.role.moderates(), m.id));
    Ok(members)
}

/// Open reports for one group, with the reported post and its thread.
pub async fn open_reports(
    db: &mut Db,
    group: crate::models::GroupId,
) -> Result<Vec<(Report, Post, Thread)>> {
    let reports = Report::filter(Report::fields().group_id().eq(group))
        .filter(Report::fields().status().eq(ReportStatus::Open))
        .order_by(Report::fields().id().asc())
        .exec(&mut *db)
        .await?;
    let mut open = Vec::new();
    for report in reports {
        let post = Post::filter(Post::fields().id().eq(report.post_id))
            .first()
            .exec(&mut *db)
            .await?;
        let thread = Thread::filter(Thread::fields().id().eq(report.thread_id))
            .first()
            .exec(&mut *db)
            .await?;
        if let (Some(post), Some(thread)) = (post, thread) {
            open.push((report, post, thread));
        }
    }
    Ok(open)
}

pub fn manage_page(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let v = viewer(cx, &auth, &mut db).await?;
        let user = v.user.clone().ok_or(CommonsError::NotFound)?;
        let ctx = data::group_ctx(&mut db, &slug, Some(user.id)).await?;
        let () = ModerateGroup.check(&user, &ctx)?;
        let group = ctx.group.clone();
        let me = ctx.member.clone().ok_or(CommonsError::NotFound)?;
        let members = sorted_members(&mut db, group.id).await?;
        let users = data::users_by_id(&mut db, members.iter().map(|m| m.user_id)).await?;
        let invites = Invite::filter(Invite::fields().group_id().eq(group.id))
            .order_by(Invite::fields().id().desc()).limit(20).exec(&mut db).await?;
        let open = open_reports(&mut db, group.id).await?;
        let reporters = data::users_by_id(&mut db, open.iter().flat_map(|(r, p, _)| [r.reporter_id, p.author_id])).await?;
        let log = ModAction::filter(ModAction::fields().group_id().eq(group.id))
            .order_by(ModAction::fields().id().desc()).limit(15).exec(&mut db).await?;
        let actors = data::users_by_id(&mut db, log.iter().map(|a| a.actor_id)).await?;
        let locked = Thread::filter(Thread::fields().group_id().eq(group.id)).exec(&mut db).await?
            .into_iter().filter(|t| t.locked).collect::<Vec<_>>();
        let now = cadre::data::now_utc(cx)?;
        let token = v.csrf.clone();
        let flash = cx.flash();
        let old_email = flash.old("email").unwrap_or_default().to_owned();
        shell(title: "Manage", routes: routes.clone(), nav: v.nav.clone(),
            flash_banner()
            group_banner(group: group.clone(), routes: routes.clone())
            <p class="mt-2 text-sm text-muted-foreground">"Moderator tools. Every action is recorded with your name and reason."</p>
            <div class="mt-8 grid gap-6 lg:grid-cols-2">
                <section aria-labelledby="reports-heading" class=(class!(PANEL, "lg:col-span-2"))>
                    <h2 id="reports-heading" class=(SUBHEADING)>"Open reports"</h2>
                    if open.is_empty() {
                        <p class="mt-2 text-sm text-muted-foreground" data-open-reports="0">"No open reports."</p>
                    }
                    <ul class="mt-3 space-y-4">
                        for (report, post, thread) in open {
                            <li class="rounded-xl border border-border p-4" data-report=(report.id.to_string())>
                                <p class="text-sm"><strong>(reporters.get(&report.reporter_id).map_or("Someone".to_owned(), |u| u.display_name.clone()))</strong> " reported a post by " (reporters.get(&post.author_id).map_or("a neighbour".to_owned(), |u| u.display_name.clone())) " in " <a href=(format!("{}#post-{}", routes.thread.url(thread.id)?, post.id)) class=(LINK)>(thread.title.clone())</a></p>
                                <p class="mt-1 text-sm">"Reason: " (report.reason.clone())</p>
                                <blockquote class="mt-2 rounded-lg bg-foreground/4 px-3 py-2 text-sm text-muted-foreground">
                                    if post.is_visible() { (excerpt(&post.body, 240)) } else { <em>"Already retracted or hidden."</em> }
                                </blockquote>
                                <form (routes.resolve_report.url((group.slug.clone(), report.id))?.form_attrs()) class="mt-3 flex flex-wrap items-end gap-2">
                                    <input type="hidden" name="_csrf" value=(token.clone())>
                                    <div class="min-w-48 flex-1">
                                        <label for=(format!("note-{}", report.id)) class=(LABEL)>"Reason for your decision"</label>
                                        <input id=(format!("note-{}", report.id)) name="reason" required=(true) minlength="3" maxlength="300" class=(INPUT)>
                                    </div>
                                    <button type="submit" name="decision" value="hide" class=(button_variants(ButtonVariant::Destructive, ButtonSize::Md))>"Hide post"</button>
                                    <button type="submit" name="decision" value="dismiss" class=(button_variants(ButtonVariant::Outline, ButtonSize::Md))>"Dismiss"</button>
                                </form>
                            </li>
                        }
                    </ul>
                </section>
                <section aria-labelledby="members-heading" class=(PANEL)>
                    <h2 id="members-heading" class=(SUBHEADING)>"Members"</h2>
                    <ul class="mt-3 divide-y divide-border">
                        for m in members {
                            <li class="py-3" data-member=(m.user_id.to_string())>
                                <p class="text-sm">
                                    <strong>(users.get(&m.user_id).map_or("Unknown".to_owned(), |u| u.display_name.clone()))</strong>
                                    " · " (m.role.label())
                                    if !m.is_active() { <span class="ml-1 text-destructive">"· removed"</span> }
                                </p>
                                if m.is_active() && m.user_id != me.user_id && m.role != Role::Owner {
                                    <div class="mt-2 flex flex-wrap items-end gap-2">
                                        post_button(action: routes.set_role.url((group.slug.clone(), m.user_id))?.form_attrs(), token: token.clone(), label: if m.role == Role::Moderator { "Make member".to_owned() } else { "Make moderator".to_owned() }, variant: ButtonVariant::Outline,
                                            <input type="hidden" name="role" value=(if m.role == Role::Moderator { "member" } else { "moderator" })>
                                        )
                                        <form (routes.remove_member.url((group.slug.clone(), m.user_id))?.form_attrs()) class="flex items-end gap-2">
                                            <input type="hidden" name="_csrf" value=(token.clone())>
                                            <label class="sr-only" for=(format!("rm-{}", m.user_id))>"Reason for removal"</label>
                                            <input id=(format!("rm-{}", m.user_id)) name="reason" required=(true) minlength="3" maxlength="200" placeholder="Reason" class="h-8 w-36 rounded-md border border-border bg-card px-2 text-sm">
                                            button(variant: ButtonVariant::Destructive, size: ButtonSize::Sm, attrs: attributes! { type="submit" }, "Remove")
                                        </form>
                                    </div>
                                }
                            </li>
                        }
                    </ul>
                </section>
                <section aria-labelledby="invite-heading" class=(PANEL)>
                    <h2 id="invite-heading" class=(SUBHEADING)>"Invite by email"</h2>
                    <p class="mt-1 text-xs text-muted-foreground">"Invitations last 48 hours and can be accepted once, by someone signed in with that address. They appear in the invitee's Commons inbox; no email is sent."</p>
                    <form (routes.invite.url(group.slug.clone())?.form_attrs()) class="mt-3 flex flex-wrap items-end gap-2">
                        <input type="hidden" name="_csrf" value=(token.clone())>
                        <div class="min-w-48 flex-1">
                            <label for="invite-email" class=(LABEL)>"Email address"</label>
                            <input id="invite-email" name="email" type="email" required=(true) maxlength="200" class=(INPUT) value=(old_email)>
                            field_errors(field: "email")
                        </div>
                        button(attrs: attributes! { type="submit" }, "Send invitation")
                    </form>
                    <ul class="mt-4 space-y-1 text-sm">
                        for invite in invites {
                            <li class="flex justify-between gap-2" data-invite=(invite.id.to_string())>
                                <span class="truncate">(invite.email.clone())</span>
                                <span class="shrink-0 text-xs text-muted-foreground">
                                    match (invite.status, invite.expires_at <= now) {
                                        (InviteStatus::Accepted, _) => { "accepted" }
                                        (InviteStatus::Expired, _) | (InviteStatus::Pending, true) => { "expired" }
                                        (InviteStatus::Pending, false) => { "pending until " (when(invite.expires_at)) }
                                    }
                                </span>
                            </li>
                        }
                    </ul>
                </section>
                <section aria-labelledby="locked-heading" class=(PANEL)>
                    <h2 id="locked-heading" class=(SUBHEADING)>"Locked threads"</h2>
                    if locked.is_empty() { <p class="mt-2 text-sm text-muted-foreground">"None. Lock a thread from its page."</p> }
                    <ul class="mt-2 space-y-1 text-sm">
                        for t in locked { <li><a href=(routes.thread.url(t.id)?) class=(LINK)>(t.title.clone())</a></li> }
                    </ul>
                </section>
                <section aria-labelledby="log-heading" class=(PANEL)>
                    <h2 id="log-heading" class=(SUBHEADING)>"Moderation log"</h2>
                    if log.is_empty() { <p class="mt-2 text-sm text-muted-foreground">"No actions yet."</p> }
                    <ul class="mt-2 space-y-2 text-sm" data-mod-log="">
                        for entry in log {
                            <li>
                                <strong>(actors.get(&entry.actor_id).map_or("Moderator".to_owned(), |u| u.display_name.clone()))</strong>
                                " " (entry.action.clone()) " " (entry.target.clone())
                                <span class="block text-xs text-muted-foreground">"“" (entry.reason.clone()) "” · " (when(entry.created_at))</span>
                            </li>
                        }
                    </ul>
                </section>
            </div>
        )
    }
    .boxed()
}

pub fn invitation_page(
    cx: &Cx,
    invite_id: crate::models::InviteId,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let v = viewer(cx, &auth, &mut db).await?;
        let user = v.user.clone().ok_or(CommonsError::NotFound)?;
        let ctx = data::invite_ctx(&mut db, invite_id, user.id, cadre::data::now_utc(cx)?).await?;
        // Refuse before showing anything about the group to the wrong account.
        let () = crate::auth::AcceptInvite.check(&user, &ctx)?;
        let group = ctx.group.clone();
        shell(title: "Invitation", routes: routes.clone(), nav: v.nav.clone(),
            <section class="mx-auto max-w-xl space-y-6">
                <p class=(EYEBROW)>"Invitation"</p>
                group_banner(group: group.clone(), routes: routes.clone())
                <div class=(PANEL)>
                    <h2 class=(SUBHEADING)>"Join " (group.name.clone()) "?"</h2>
                    <p class="mt-2 text-sm text-muted-foreground">"This invitation was sent to " (ctx.invite.email.clone()) " and expires " (when(ctx.invite.expires_at)) ". Accepting makes you a member: you'll see the group's private discussions and other members will see your name."</p>
                    <div class="mt-5 flex flex-wrap gap-3">
                        post_button(action: routes.accept_invitation.url(invite_id)?.form_attrs(), token: v.csrf.clone(), label: "Accept and join".to_owned())
                        <a href=(routes.inbox.url_static()) class=(button_variants(ButtonVariant::Ghost, ButtonSize::Sm))>"Back to inbox"</a>
                    </div>
                </div>
            </section>
        )
    }
    .boxed()
}

#[derive(Debug, Default, Deserialize, Validate)]
pub struct NextQuery {
    #[serde(default)]
    #[garde(length(max = 300))]
    pub next: Option<String>,
}

pub fn login_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let query: Validated<NextQuery> = Validated::from_query(cx)?;
        let next = query.into_inner().next.unwrap_or_default();
        let v = viewer(cx, &auth, &mut db).await?;
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let email = flash.old("email").unwrap_or_default().to_owned();
        shell(title: "Sign in", routes: routes.clone(), nav: v.nav.clone(),
            <section class="mx-auto max-w-md">
                flash_banner()
                <h1 class=(HEADING)>"Welcome back"</h1>
                <form (routes.login.url_static().form_attrs()) class=(class!(PANEL, "mt-6 space-y-4"))>
                    <input type="hidden" name="_csrf" value=(&csrf)>
                    <input type="hidden" name="next" value=(next)>
                    <div>
                        <label for="email" class=(LABEL)>"Email"</label>
                        <input id="email" type="email" name="email" autocomplete="email" required=(true) class=(INPUT) value=(email)>
                        field_errors(field: "email")
                    </div>
                    <div>
                        <label for="password" class=(LABEL)>"Password"</label>
                        <input id="password" type="password" name="password" autocomplete="current-password" required=(true) class=(INPUT)>
                        field_errors(field: "password")
                    </div>
                    button(attrs: attributes! { type="submit" class="w-full" }, "Sign in")
                </form>
                <p class="mt-4 text-sm text-muted-foreground">"New here? " <a href=(routes.signup_page.url_static()) class=(LINK)>"Create an account"</a></p>
            </section>
        )
    }
    .boxed()
}

pub fn signup_page(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): (Db, Auth<CommonsAuth>),
) -> BoxView<'_> {
    view! {
        let v = viewer(cx, &auth, &mut db).await?;
        let csrf = guest_csrf_token(cx)?;
        let flash = cx.flash();
        let email = flash.old("email").unwrap_or_default().to_owned();
        let handle = flash.old("handle").unwrap_or_default().to_owned();
        let name = flash.old("display_name").unwrap_or_default().to_owned();
        shell(title: "Create account", routes: routes.clone(), nav: v.nav.clone(),
            <section class="mx-auto max-w-md">
                flash_banner()
                <h1 class=(HEADING)>"Join Commons"</h1>
                <p class="mt-2 text-muted-foreground">"One account for every group in the neighbourhood."</p>
                <form (routes.signup.url_static().form_attrs()) class=(class!(PANEL, "mt-6 space-y-4"))>
                    <input type="hidden" name="_csrf" value=(&csrf)>
                    <div>
                        <label for="display_name" class=(LABEL)>"Your name"</label>
                        <input id="display_name" name="display_name" autocomplete="name" required=(true) maxlength="60" class=(INPUT) value=(name)>
                        field_errors(field: "display_name")
                    </div>
                    <div>
                        <label for="handle" class=(LABEL)>"Handle"</label>
                        <input id="handle" name="handle" required=(true) minlength="2" maxlength="24" pattern="[A-Za-z0-9_\\-]+" aria-describedby="handle-hint" class=(INPUT) value=(handle)>
                        <p id="handle-hint" class=(HINT)>"Letters, digits, _ or -. Neighbours mention you as @handle."</p>
                        field_errors(field: "handle")
                    </div>
                    <div>
                        <label for="email" class=(LABEL)>"Email"</label>
                        <input id="email" type="email" name="email" autocomplete="email" required=(true) class=(INPUT) value=(email)>
                        field_errors(field: "email")
                    </div>
                    <div>
                        <label for="password" class=(LABEL)>"Password"</label>
                        <input id="password" type="password" name="password" autocomplete="new-password" minlength="8" required=(true) class=(INPUT)>
                        <p class=(HINT)>"At least 8 characters."</p>
                        field_errors(field: "password")
                    </div>
                    button(attrs: attributes! { type="submit" class="w-full" }, "Create account")
                </form>
                <p class="mt-4 text-sm text-muted-foreground">"Already have an account? " <a href=(routes.login_page.url_static()) class=(LINK)>"Sign in"</a></p>
            </section>
        )
    }
    .boxed()
}
