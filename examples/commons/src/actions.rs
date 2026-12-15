//! State-changing handlers. Each one opens a write transaction, reloads the group,
//! membership and thread state inside it, authorizes the action against that live state,
//! writes with conditional updates, enqueues follow-up work in the same transaction, and
//! commits before any session cookie or flash is emitted.

use cadre::{
    FlashPayload, auth::PasswordHashError, data::ToastyErrorExt, forms::FlashForm, prelude::*,
};

/// Validates a PRG form, or flashes its errors and allowlisted values back to `$back`.
macro_rules! valid_or_back {
    ($cx:expr, $form:expr, $back:expr) => {
        match $form.validate() {
            Ok(valid) => valid.into_inner(),
            Err(invalid) => return Flash::redirect_invalid($cx, $back, invalid).await,
        }
    };
}
use garde::Validate;
use jiff::SignedDuration;
use serde::Deserialize;
use topcoat::router::error::SeeOther;

use crate::{
    auth::{
        AcceptInvite, CommonsAuth, CommonsError, EditPost, JoinGroup, LeaveGroup, LockThread,
        MarkThreadRead, ModerateGroup, MuteThread, ReactToPost, ReplyToThread, ReportPost,
        RetractPost, Rule, SetPreference, StartThread, authorize,
    },
    data,
    jobs::DeliverNotifications,
    models::{
        Group, Invite, InviteStatus, Member, MemberStatus, ModAction, Mute, Notification,
        NotificationId, NotifyPref, Post, PostId, PostState, Reaction, ReactionKind, Report,
        ReportId, ReportStatus, Role, Thread, ThreadId, User, UserId, member_key, pair_key,
        reaction_key,
    },
    routes::AppRoutes,
};

/// How long an invitation stays acceptable.
pub const INVITE_TTL: SignedDuration = SignedDuration::from_hours(48);

type Deps = (Db, Auth<CommonsAuth>);
type JobDeps = (Db, Auth<CommonsAuth>, Job<DeliverNotifications>);

fn uid(cx: &Cx, auth: &Auth<CommonsAuth>) -> Result<UserId> {
    Ok(auth.identity(cx)?.user().id)
}

async fn log(
    tx: &mut cadre::Tx<'_>,
    group: &Group,
    actor: UserId,
    action: &str,
    target: String,
    reason: &str,
) -> Result<()> {
    ModAction::create()
        .group_id(group.id)
        .actor_id(actor)
        .action(action.to_owned())
        .target(target)
        .reason(reason.to_owned())
        .created_at(tx.now_utc())
        .exec(tx)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------- accounts

fn valid_handle(handle: &str, (): &()) -> garde::Result {
    if handle
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        Ok(())
    } else {
        Err(garde::Error::new("use letters, digits, _ or -"))
    }
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SignupForm {
    #[garde(length(min = 1, max = 60))]
    pub display_name: String,
    #[garde(length(min = 2, max = 24), custom(valid_handle))]
    pub handle: String,
    #[garde(email, length(max = 200))]
    pub email: String,
    #[garde(length(min = 8, max = 200))]
    pub password: String,
}

flash_fields!(SignupForm {
    display_name => DISPLAY_NAME,
    handle => HANDLE,
    email => EMAIL,
} skip { password });

pub async fn signup(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): Deps,
    form: FlashForm<SignupForm>,
) -> Result<SeeOther> {
    let back = routes.signup_page.url_static();
    let input = valid_or_back!(cx, form, back);
    let hash = cx
        .password_hasher()?
        .hash_password(&input.password)
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let handle = input.handle.to_ascii_lowercase();
    let email = input.email.trim().to_ascii_lowercase();
    let mut tx = db.begin().await?;
    if User::filter(User::fields().handle().eq(handle.clone()))
        .first()
        .exec(&mut tx)
        .await?
        .is_some()
    {
        drop(tx);
        return Flash::redirect_field_error(
            cx,
            back,
            &input,
            "handle",
            CommonsError::HandleTaken.detail(),
        )
        .await;
    }
    let user = match User::create()
        .email(email)
        .handle(handle)
        .display_name(input.display_name.trim().to_owned())
        .password_hash(hash)
        .created_at(tx.now_utc())
        .exec(&mut tx)
        .await
    {
        Ok(user) => user,
        Err(err) if err.is_unique_violation() => {
            drop(tx);
            return Flash::redirect_field_error(
                cx,
                back,
                &input,
                "email",
                CommonsError::EmailTaken.detail(),
            )
            .await;
        }
        Err(err) => return Err(err.into()),
    };
    let cookie = auth.login_in_tx(cx, &mut tx, &user).await?;
    tx.commit_and(cookie).await?;
    Flash::put_redirect(
        cx,
        routes.home.url_static(),
        FlashPayload::message(format!("Welcome to Commons, {}.", user.display_name)),
    )
    .await
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct LoginForm {
    #[garde(length(min = 3, max = 200))]
    pub email: String,
    #[garde(length(min = 1, max = 200))]
    pub password: String,
    #[serde(default)]
    #[garde(length(max = 300))]
    pub next: Option<String>,
}

flash_fields!(LoginForm {
    email => EMAIL,
} skip { password, next });

pub async fn login(
    cx: &Cx,
    routes: AppRoutes,
    (mut db, auth): Deps,
    form: FlashForm<LoginForm>,
) -> Result<SeeOther> {
    let back = routes.login_page.url_static();
    let input = valid_or_back!(cx, form, back);
    let email = input.email.trim().to_ascii_lowercase();
    let user = User::filter(User::fields().email().eq(email))
        .first()
        .exec(&mut db)
        .await?;
    let (outcome, upgraded) = cx
        .password_hasher()?
        .verify_and_upgrade(
            &input.password,
            user.as_ref().map(|u| u.password_hash.as_str()),
        )
        .await
        .map_err(PasswordHashError::into_topcoat_error)?;
    let (cadre::auth::VerifyOutcome::Valid { .. }, Some(verified)) = (outcome, user) else {
        return Flash::redirect_field_error(
            cx,
            back,
            &input,
            "email",
            CommonsError::InvalidCredentials.detail(),
        )
        .await;
    };
    let mut tx = db.begin().await?;
    let mut user = User::filter(User::fields().id().eq(verified.id))
        .filter(User::fields().password_hash().eq(verified.password_hash))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or(CommonsError::InvalidCredentials)?;
    if let Some(hash) = upgraded {
        user.update().password_hash(hash).exec(&mut tx).await?;
    }
    let cookie = auth.login_in_tx(cx, &mut tx, &user).await?;
    tx.commit_and(cookie).await?;
    Ok(cx
        .safe_redirect(
            input.next.as_deref().filter(|n| !n.is_empty()),
            &routes.home.url_static(),
        )
        .into_see_other())
}

pub async fn logout(cx: &Cx, routes: AppRoutes, (mut db, auth): Deps) -> Result<SeeOther> {
    let identity = auth.identity(cx)?;
    let mut tx = db.begin().await?;
    let cookie = identity.logout_in(&mut tx).await?;
    tx.commit_and(cookie).await?;
    Ok(routes.home.url_static().see_other())
}

// ---------------------------------------------------------------- membership

pub async fn join(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): Deps,
) -> Result<SeeOther> {
    let user = auth.user(cx)?;
    let mut tx = db.begin().await?;
    let ctx = data::group_ctx(&mut tx, &slug, Some(user.id)).await?;
    let proof = auth
        .write(cx, &mut tx, JoinGroup.on(ctx.clone()))
        .await
        .map_err(|error| JoinGroup.explain(user, &ctx, error))?;
    let name = join_group(proof).await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.group.url(slug)?,
        FlashPayload::message(format!("You joined {name}. Say hello!")),
    )
    .await
}

async fn join_group(proof: Proof<'_, '_, JoinGroup>) -> Result<String> {
    let (tx, ctx, actor) = proof.into_parts();
    let me = actor.id;
    ctx.ensure_new_member()?;
    let group = ctx.group;
    let created = Member::create()
        .key(member_key(group.id, me))
        .group_id(group.id)
        .user_id(me)
        .role(Role::Member)
        .status(MemberStatus::Active)
        .notify(NotifyPref::All)
        .joined_at(tx.now_utc())
        .exec(tx)
        .await;
    match created {
        Ok(_) => {}
        Err(err) if err.is_unique_violation() => return Err(CommonsError::AlreadyMember.into()),
        Err(err) => return Err(err.into()),
    }
    Ok(group.name)
}

pub async fn leave(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): Deps,
) -> Result<SeeOther> {
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let ctx = data::group_ctx(&mut tx, &slug, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, LeaveGroup, &ctx).await?;
    let group = proof.resource().group.clone();
    let member = proof
        .resource()
        .member
        .clone()
        .ok_or(CommonsError::NotMember)?;
    if member.moderates() && data::active_moderator_count(&mut tx, group.id).await? <= 1 {
        return Err(CommonsError::LastModerator.into());
    }
    let deleted = Member::filter(Member::fields().id().eq(member.id))
        .filter(Member::fields().status().eq(MemberStatus::Active))
        .delete();
    deleted.exec(&mut tx).await?;
    tx.commit().await?;
    let target = if group.is_public() {
        routes.group.url(slug)?
    } else {
        routes.home.url_static()
    };
    Flash::put_redirect(
        cx,
        target,
        FlashPayload::message(format!("You left {}.", group.name)),
    )
    .await
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Back {
    Group,
    Inbox,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PreferenceForm {
    #[garde(skip)]
    pub notify: NotifyChoice,
    #[garde(skip)]
    pub back: Back,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyChoice {
    All,
    Mentions,
    Off,
}

impl From<NotifyChoice> for NotifyPref {
    fn from(choice: NotifyChoice) -> Self {
        match choice {
            NotifyChoice::All => Self::All,
            NotifyChoice::Mentions => Self::Mentions,
            NotifyChoice::Off => Self::Off,
        }
    }
}

pub async fn preferences(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): Deps,
    ValidatedForm(input): ValidatedForm<PreferenceForm>,
) -> Result<SeeOther> {
    let input = input.into_inner();
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let ctx = data::group_ctx(&mut tx, &slug, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, SetPreference, &ctx).await?;
    let member = proof
        .resource()
        .member
        .clone()
        .ok_or(CommonsError::NotMember)?;
    let pref = NotifyPref::from(input.notify);
    let update = Member::filter(Member::fields().id().eq(member.id))
        .filter(Member::fields().status().eq(MemberStatus::Active))
        .update()
        .notify(pref);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(CommonsError::NotMember.into());
    }
    tx.commit().await?;
    let target = match input.back {
        Back::Group => routes.group.url(slug)?,
        Back::Inbox => routes.inbox.url_static(),
    };
    Flash::put_redirect(
        cx,
        target,
        FlashPayload::message(format!(
            "Notifications for {}: {}.",
            ctx.group.name,
            pref.label().to_lowercase()
        )),
    )
    .await
}

// ---------------------------------------------------------------- topics and replies

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct NewThreadForm {
    #[garde(length(min = 3, max = 120))]
    pub title: String,
    #[garde(length(min = 1, max = 5000))]
    pub body: String,
}

flash_fields!(NewThreadForm {
    title => TITLE,
    body => BODY,
});

pub async fn new_thread(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth, deliver): JobDeps,
    form: FlashForm<NewThreadForm>,
) -> Result<SeeOther> {
    let input = valid_or_back!(cx, form, routes.group.url(slug.clone())?);
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let ctx = data::group_ctx(&mut tx, &slug, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, StartThread, &ctx).await?;
    let group = &proof.resource().group;
    let thread = Thread::create()
        .group_id(group.id)
        .author_id(me)
        .title(input.title.trim().to_owned())
        .locked(false)
        .lock_note(None::<String>)
        .created_at(now)
        .last_activity_at(now)
        .exec(&mut tx)
        .await?;
    let post = Post::create()
        .thread_id(thread.id)
        .group_id(group.id)
        .author_id(me)
        .parent_id(None::<PostId>)
        .body(input.body.trim().to_owned())
        .state(PostState::Visible)
        .created_at(now)
        .edited_at(None::<jiff::Timestamp>)
        .exec(&mut tx)
        .await?;
    data::mark_thread_read(&mut tx, me, thread.id, now).await?;
    deliver
        .enqueue(&mut tx, DeliverNotifications { post_id: post.id })
        .await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.thread.url(thread.id)?,
        FlashPayload::message("Topic posted."),
    )
    .await
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ReplyForm {
    #[garde(length(min = 1, max = 5000))]
    pub body: String,
    #[serde(default)]
    #[garde(skip)]
    pub parent_id: Option<PostId>,
}

flash_fields!(ReplyForm {
    body => BODY,
} skip { parent_id });

pub async fn reply(
    cx: &Cx,
    thread_id: ThreadId,
    routes: AppRoutes,
    (mut db, auth, deliver): JobDeps,
    form: FlashForm<ReplyForm>,
) -> Result<SeeOther> {
    let input = valid_or_back!(cx, form, routes.thread.url(thread_id)?);
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let ctx = data::thread_ctx(&mut tx, thread_id, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, ReplyToThread, &ctx).await?;
    let thread = &proof.resource().thread;
    if let Some(parent_id) = input.parent_id {
        let parent = Post::filter(Post::fields().id().eq(parent_id))
            .filter(Post::fields().thread_id().eq(thread.id))
            .filter(Post::fields().group_id().eq(thread.group_id))
            .first()
            .exec(&mut tx)
            .await?;
        if parent.is_none() {
            return Err(CommonsError::BadParent.into());
        }
    }
    // Guarded touch: a lock committed by a moderator wins over this reply.
    let touch = Thread::filter(Thread::fields().id().eq(thread.id))
        .filter(Thread::fields().locked().eq(false))
        .update()
        .last_activity_at(now);
    if !cadre::update_one(&mut tx, touch).await? {
        return Err(CommonsError::Locked.into());
    }
    let post = Post::create()
        .thread_id(thread.id)
        .group_id(thread.group_id)
        .author_id(me)
        .parent_id(input.parent_id)
        .body(input.body.trim().to_owned())
        .state(PostState::Visible)
        .created_at(now)
        .edited_at(None::<jiff::Timestamp>)
        .exec(&mut tx)
        .await?;
    data::mark_thread_read(&mut tx, me, thread.id, now).await?;
    deliver
        .enqueue(&mut tx, DeliverNotifications { post_id: post.id })
        .await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.thread.url(thread_id)?,
        FlashPayload::message("Reply posted."),
    )
    .await
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct EditForm {
    #[garde(length(min = 1, max = 5000))]
    pub body: String,
}

flash_fields!(EditForm { body => BODY });

pub async fn edit(
    cx: &Cx,
    post_id: PostId,
    routes: AppRoutes,
    (mut db, auth, deliver): JobDeps,
    form: FlashForm<EditForm>,
) -> Result<SeeOther> {
    let input = valid_or_back!(cx, form, routes.edit_page.url(post_id)?);
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let ctx = data::post_ctx(&mut tx, post_id, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, EditPost, &ctx).await?;
    let post = &proof.resource().post;
    let update = Post::filter(Post::fields().id().eq(post.id))
        .filter(Post::fields().author_id().eq(me))
        .filter(Post::fields().state().eq(PostState::Visible))
        .update()
        .body(input.body.trim().to_owned())
        .edited_at(Some(tx.now_utc()));
    if !cadre::update_one(&mut tx, update).await? {
        return Err(CommonsError::PostUnavailable.into());
    }
    // Newly added mentions are delivered; existing recipients are deduplicated.
    deliver
        .enqueue(&mut tx, DeliverNotifications { post_id: post.id })
        .await?;
    let thread_id = post.thread_id;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.thread.url(thread_id)?,
        FlashPayload::message("Post updated."),
    )
    .await
}

pub async fn retract(
    cx: &Cx,
    post_id: PostId,
    routes: AppRoutes,
    (mut db, auth): Deps,
) -> Result<SeeOther> {
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let ctx = data::post_ctx(&mut tx, post_id, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, RetractPost, &ctx).await?;
    let post = &proof.resource().post;
    // The row stays as a tombstone so replies keep their place and context.
    let update = Post::filter(Post::fields().id().eq(post.id))
        .filter(Post::fields().state().eq(PostState::Visible))
        .update()
        .state(PostState::Retracted)
        .body(String::new());
    if !cadre::update_one(&mut tx, update).await? {
        return Err(CommonsError::PostUnavailable.into());
    }
    let thread_id = post.thread_id;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.thread.url(thread_id)?,
        FlashPayload::message("Your post was retracted."),
    )
    .await
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ReactForm {
    #[garde(skip)]
    pub kind: ReactionChoice,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReactionChoice {
    Thanks,
    Agree,
    Helpful,
}

impl From<ReactionChoice> for ReactionKind {
    fn from(choice: ReactionChoice) -> Self {
        match choice {
            ReactionChoice::Thanks => Self::Thanks,
            ReactionChoice::Agree => Self::Agree,
            ReactionChoice::Helpful => Self::Helpful,
        }
    }
}

pub async fn react(
    cx: &Cx,
    post_id: PostId,
    routes: AppRoutes,
    (mut db, auth): Deps,
    ValidatedForm(input): ValidatedForm<ReactForm>,
) -> Result<SeeOther> {
    let kind = ReactionKind::from(input.into_inner().kind);
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let ctx = data::post_ctx(&mut tx, post_id, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, ReactToPost, &ctx).await?;
    let thread_id = proof.resource().thread.id;
    toggle_reaction(&mut tx, post_id, me, kind).await?;
    tx.commit().await?;
    Ok(routes.thread.url(thread_id)?.see_other())
}

/// Toggles one reaction. The unique `post:user:kind` key keeps at most one row even if
/// two toggles race; the loser of a create race sees the row and leaves it.
pub async fn toggle_reaction(
    tx: &mut cadre::Tx<'_>,
    post: PostId,
    user: UserId,
    kind: ReactionKind,
) -> Result<bool> {
    let key = reaction_key(post, user, kind);
    let removed = Reaction::filter(Reaction::fields().key().eq(key.clone())).delete();
    let existing = Reaction::filter(Reaction::fields().key().eq(key.clone()))
        .first()
        .exec(tx)
        .await?;
    if existing.is_some() {
        removed.exec(tx).await?;
        return Ok(false);
    }
    match Reaction::create()
        .key(key)
        .post_id(post)
        .user_id(user)
        .kind(kind)
        .created_at(tx.now_utc())
        .exec(tx)
        .await
    {
        Ok(_) => Ok(true),
        Err(err) if err.is_unique_violation() => Ok(true),
        Err(err) => Err(err.into()),
    }
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ReportForm {
    #[garde(length(min = 3, max = 300))]
    pub reason: String,
}

flash_fields!(ReportForm { reason => REASON });

pub async fn report(
    cx: &Cx,
    post_id: PostId,
    routes: AppRoutes,
    (mut db, auth): Deps,
    ValidatedForm(input): ValidatedForm<ReportForm>,
) -> Result<SeeOther> {
    let reason = input.into_inner().reason;
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let ctx = data::post_ctx(&mut tx, post_id, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, ReportPost, &ctx).await?;
    let PostCtx {
        group,
        thread,
        post,
        ..
    } = proof.resource().clone();
    let created = Report::create()
        .key(pair_key(post.id, me))
        .group_id(group.id)
        .thread_id(thread.id)
        .post_id(post.id)
        .reporter_id(me)
        .reason(reason.trim().to_owned())
        .status(ReportStatus::Open)
        .created_at(tx.now_utc())
        .resolved_by(None::<UserId>)
        .resolution(None::<String>)
        .resolved_at(None::<jiff::Timestamp>)
        .exec(&mut tx)
        .await;
    match created {
        Ok(_) => {}
        Err(err) if err.is_unique_violation() => return Err(CommonsError::AlreadyReported.into()),
        Err(err) => return Err(err.into()),
    }
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.thread.url(thread.id)?,
        FlashPayload::message(format!(
            "Thanks. The moderators of {} will review your report.",
            group.name
        )),
    )
    .await
}

use crate::auth::PostCtx;

pub async fn mute(
    cx: &Cx,
    thread_id: ThreadId,
    routes: AppRoutes,
    (mut db, auth): Deps,
) -> Result<SeeOther> {
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let ctx = data::thread_ctx(&mut tx, thread_id, Some(me)).await?;
    authorize(cx, &auth, &mut tx, MuteThread, &ctx).await?;
    let key = pair_key(thread_id, me);
    let existing = Mute::filter(Mute::fields().key().eq(key.clone()))
        .first()
        .exec(&mut tx)
        .await?;
    let message = if existing.is_some() {
        Mute::filter(Mute::fields().key().eq(key))
            .delete()
            .exec(&mut tx)
            .await?;
        "Thread unmuted. You'll be notified again."
    } else {
        Mute::create()
            .key(key)
            .user_id(me)
            .thread_id(thread_id)
            .created_at(tx.now_utc())
            .exec(&mut tx)
            .await?;
        "Thread muted. You won't be notified about it."
    };
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.thread.url(thread_id)?,
        FlashPayload::message(message),
    )
    .await
}

pub async fn mark_read(
    cx: &Cx,
    thread_id: ThreadId,
    routes: AppRoutes,
    (mut db, auth): Deps,
) -> Result<SeeOther> {
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let ctx = data::thread_ctx(&mut tx, thread_id, Some(me)).await?;
    authorize(cx, &auth, &mut tx, MarkThreadRead, &ctx).await?;
    data::mark_thread_read(&mut tx, me, thread_id, now).await?;
    tx.commit().await?;
    Ok(routes.thread.url(thread_id)?.see_other())
}

// ---------------------------------------------------------------- moderation

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct LockForm {
    #[garde(skip)]
    pub lock: bool,
    #[serde(default)]
    #[garde(length(max = 200))]
    pub note: String,
}

pub async fn lock(
    cx: &Cx,
    thread_id: ThreadId,
    routes: AppRoutes,
    (mut db, auth): Deps,
    ValidatedForm(input): ValidatedForm<LockForm>,
) -> Result<SeeOther> {
    let LockForm { lock, note } = input.into_inner();
    let note = note.trim().to_owned();
    let user = auth.user(cx)?;
    let mut tx = db.begin().await?;
    let ctx = data::thread_ctx(&mut tx, thread_id, Some(user.id)).await?;
    let proof = auth
        .write(cx, &mut tx, LockThread.on(ctx.clone()))
        .await
        .map_err(|error| LockThread.explain(user, &ctx, error))?;
    let changed = set_thread_lock(proof, lock, note).await?;
    tx.commit().await?;
    let message = match (changed, lock) {
        (true, true) => "Thread locked. Members can read it but not reply.",
        (true, false) => "Thread unlocked. Replies are open again.",
        (false, true) => "This thread was already locked.",
        (false, false) => "This thread was already unlocked.",
    };
    Flash::put_redirect(
        cx,
        routes.thread.url(thread_id)?,
        FlashPayload::message(message),
    )
    .await
}

async fn set_thread_lock(
    proof: Proof<'_, '_, LockThread>,
    lock: bool,
    note: String,
) -> Result<bool> {
    let (tx, ctx, actor) = proof.into_parts();
    let me = actor.id;
    let crate::auth::ThreadCtx { group, thread, .. } = ctx;
    let update = Thread::filter(Thread::fields().id().eq(thread.id))
        .filter(Thread::fields().locked().eq(!lock))
        .update()
        .locked(lock)
        .lock_note((lock && !note.is_empty()).then(|| note.clone()));
    let changed = cadre::update_one(tx, update).await?;
    if changed {
        let reason = if note.is_empty() {
            "no note"
        } else {
            note.as_str()
        };
        log(
            tx,
            &group,
            me,
            if lock { "locked" } else { "unlocked" },
            format!("“{}”", thread.title),
            reason,
        )
        .await?;
    }
    Ok(changed)
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct InviteForm {
    #[garde(email, length(max = 200))]
    pub email: String,
}

flash_fields!(InviteForm { email => EMAIL });

pub async fn invite(
    cx: &Cx,
    slug: String,
    routes: AppRoutes,
    (mut db, auth): Deps,
    form: FlashForm<InviteForm>,
) -> Result<SeeOther> {
    let email = valid_or_back!(cx, form, routes.manage.url(slug.clone())?)
        .email
        .trim()
        .to_ascii_lowercase();
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let ctx = data::group_ctx(&mut tx, &slug, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, ModerateGroup, &ctx).await?;
    let group = proof.resource().group.clone();
    if let Some(user) = User::filter(User::fields().email().eq(email.clone()))
        .first()
        .exec(&mut tx)
        .await?
        && data::membership(&mut tx, group.id, user.id)
            .await?
            .is_some_and(|m| m.is_active())
    {
        return Err(CommonsError::AlreadyMember.into());
    }
    let invite = Invite::create()
        .group_id(group.id)
        .email(email.clone())
        .invited_by(me)
        .status(InviteStatus::Pending)
        .created_at(now)
        .expires_at(now + INVITE_TTL)
        .accepted_at(None::<jiff::Timestamp>)
        .exec(&mut tx)
        .await?;
    log(&mut tx, &group, me, "invited", email.clone(), "invitation").await?;
    tx.commit().await?;
    let link = routes.invitation.url(invite.id)?;
    Flash::put_redirect(
        cx,
        routes.manage.url(slug)?,
        FlashPayload::message(format!("Invitation for {email} is waiting in their inbox (link: {link}). It expires in 48 hours.")),
    )
    .await
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RemoveForm {
    #[garde(length(min = 3, max = 200))]
    pub reason: String,
}

async fn target_member(tx: &mut cadre::Tx<'_>, group: &Group, user: UserId) -> Result<Member> {
    let member = data::membership(tx, group.id, user)
        .await?
        .ok_or(CommonsError::NotFound)?;
    if !member.is_active() {
        return Err(CommonsError::NotFound.into());
    }
    Ok(member)
}

pub async fn remove_member(
    cx: &Cx,
    (slug, target): (String, UserId),
    routes: AppRoutes,
    (mut db, auth): Deps,
    ValidatedForm(input): ValidatedForm<RemoveForm>,
) -> Result<SeeOther> {
    let reason = input.into_inner().reason.trim().to_owned();
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let ctx = data::group_ctx(&mut tx, &slug, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, ModerateGroup, &ctx).await?;
    let group = proof.resource().group.clone();
    let actor = proof
        .resource()
        .member
        .clone()
        .ok_or(CommonsError::NotModerator)?;
    let member = target_member(&mut tx, &group, target).await?;
    if member.role == Role::Owner && actor.role != Role::Owner {
        return Err(CommonsError::OwnerProtected.into());
    }
    if member.moderates() && data::active_moderator_count(&mut tx, group.id).await? <= 1 {
        return Err(CommonsError::LastModerator.into());
    }
    let update = Member::filter(Member::fields().id().eq(member.id))
        .filter(Member::fields().status().eq(MemberStatus::Active))
        .update()
        .status(MemberStatus::Removed)
        .role(Role::Member);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(CommonsError::NotFound.into());
    }
    let name = User::filter(User::fields().id().eq(target))
        .first()
        .exec(&mut tx)
        .await?
        .map_or_else(|| target.to_string(), |u| u.display_name);
    log(&mut tx, &group, me, "removed", name.clone(), &reason).await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.manage.url(slug)?,
        FlashPayload::message(format!("{name} was removed from {}.", group.name)),
    )
    .await
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RoleForm {
    #[garde(skip)]
    pub role: RoleChoice,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RoleChoice {
    Member,
    Moderator,
}

pub async fn set_role(
    cx: &Cx,
    (slug, target): (String, UserId),
    routes: AppRoutes,
    (mut db, auth): Deps,
    ValidatedForm(input): ValidatedForm<RoleForm>,
) -> Result<SeeOther> {
    let choice = input.into_inner().role;
    let role = match choice {
        RoleChoice::Member => Role::Member,
        RoleChoice::Moderator => Role::Moderator,
    };
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let ctx = data::group_ctx(&mut tx, &slug, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, ModerateGroup, &ctx).await?;
    let group = proof.resource().group.clone();
    let member = target_member(&mut tx, &group, target).await?;
    if member.role == Role::Owner {
        return Err(CommonsError::OwnerProtected.into());
    }
    if member.moderates()
        && role == Role::Member
        && data::active_moderator_count(&mut tx, group.id).await? <= 1
    {
        return Err(CommonsError::LastModerator.into());
    }
    let update = Member::filter(Member::fields().id().eq(member.id))
        .filter(Member::fields().status().eq(MemberStatus::Active))
        .update()
        .role(role);
    if !cadre::update_one(&mut tx, update).await? {
        return Err(CommonsError::NotFound.into());
    }
    let name = User::filter(User::fields().id().eq(target))
        .first()
        .exec(&mut tx)
        .await?
        .map_or_else(|| target.to_string(), |u| u.display_name);
    log(
        &mut tx,
        &group,
        me,
        "set role",
        format!("{name} → {}", role.label()),
        "role change",
    )
    .await?;
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.manage.url(slug)?,
        FlashPayload::message(format!("{name} is now a {}.", role.label())),
    )
    .await
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Hide,
    Dismiss,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ResolveForm {
    #[garde(skip)]
    pub decision: Decision,
    #[garde(length(min = 3, max = 300))]
    pub reason: String,
}

pub async fn resolve_report(
    cx: &Cx,
    (slug, report_id): (String, ReportId),
    routes: AppRoutes,
    (mut db, auth): Deps,
    ValidatedForm(input): ValidatedForm<ResolveForm>,
) -> Result<SeeOther> {
    let ResolveForm { decision, reason } = input.into_inner();
    let reason = reason.trim().to_owned();
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let ctx = data::group_ctx(&mut tx, &slug, Some(me)).await?;
    let proof = authorize(cx, &auth, &mut tx, ModerateGroup, &ctx).await?;
    let group = proof.resource().group.clone();
    // The report must belong to the group in the URL: a moderator of one group cannot
    // act on another group's report by swapping IDs.
    let report = Report::filter(Report::fields().id().eq(report_id))
        .filter(Report::fields().group_id().eq(group.id))
        .first()
        .exec(&mut tx)
        .await?
        .ok_or(CommonsError::NotFound)?;
    let status = match decision {
        Decision::Hide => ReportStatus::Actioned,
        Decision::Dismiss => ReportStatus::Dismissed,
    };
    let close = Report::filter(Report::fields().id().eq(report.id))
        .filter(Report::fields().status().eq(ReportStatus::Open))
        .update()
        .status(status)
        .resolved_by(Some(me))
        .resolution(Some(reason.clone()))
        .resolved_at(Some(now));
    if !cadre::update_one(&mut tx, close).await? {
        return Err(CommonsError::ReportClosed.into());
    }
    let message = if decision == Decision::Hide {
        let hide = Post::filter(Post::fields().id().eq(report.post_id))
            .filter(Post::fields().group_id().eq(group.id))
            .filter(Post::fields().state().eq(PostState::Visible))
            .update()
            .state(PostState::Hidden);
        cadre::update_one(&mut tx, hide).await?;
        // Other open reports about the same post are settled by this decision.
        let others = Report::filter(Report::fields().post_id().eq(report.post_id))
            .filter(Report::fields().status().eq(ReportStatus::Open))
            .exec(&mut tx)
            .await?;
        for other in others {
            Report::filter(Report::fields().id().eq(other.id))
                .filter(Report::fields().status().eq(ReportStatus::Open))
                .update()
                .status(ReportStatus::Actioned)
                .resolved_by(Some(me))
                .resolution(Some(reason.clone()))
                .resolved_at(Some(now))
                .exec(&mut tx)
                .await?;
        }
        log(
            &mut tx,
            &group,
            me,
            "hid post",
            format!("#{}", report.post_id),
            &reason,
        )
        .await?;
        "Post hidden. Members now see a tombstone in its place."
    } else {
        log(
            &mut tx,
            &group,
            me,
            "dismissed report on",
            format!("post #{}", report.post_id),
            &reason,
        )
        .await?;
        "Report dismissed."
    };
    tx.commit().await?;
    Flash::put_redirect(cx, routes.manage.url(slug)?, FlashPayload::message(message)).await
}

// ---------------------------------------------------------------- inbox and invitations

pub async fn inbox_read(
    cx: &Cx,
    id: NotificationId,
    routes: AppRoutes,
    (mut db, auth): Deps,
) -> Result<SeeOther> {
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    auth.identity(cx)?;
    // Scoped by recipient: another person's notification ID is simply not found.
    let update = Notification::filter(Notification::fields().id().eq(id))
        .filter(Notification::fields().recipient_id().eq(me))
        .update()
        .read_at(Some(tx.now_utc()));
    let exists = Notification::filter(Notification::fields().id().eq(id))
        .filter(Notification::fields().recipient_id().eq(me))
        .first()
        .exec(&mut tx)
        .await?
        .is_some();
    if !exists {
        return Err(CommonsError::NotFound.into());
    }
    update.exec(&mut tx).await?;
    tx.commit().await?;
    Ok(routes.inbox.url_static().see_other())
}

pub async fn inbox_read_all(cx: &Cx, routes: AppRoutes, (mut db, auth): Deps) -> Result<SeeOther> {
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let unread = Notification::filter(Notification::fields().recipient_id().eq(me))
        .exec(&mut tx)
        .await?
        .into_iter()
        .filter(|n| n.read_at.is_none());
    for note in unread {
        Notification::filter(Notification::fields().id().eq(note.id))
            .update()
            .read_at(Some(now))
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.inbox.url_static(),
        FlashPayload::message("All caught up."),
    )
    .await
}

pub async fn accept_invitation(
    cx: &Cx,
    invite_id: crate::models::InviteId,
    routes: AppRoutes,
    (mut db, auth): Deps,
) -> Result<SeeOther> {
    let me = uid(cx, &auth)?;
    let mut tx = db.begin().await?;
    let now = tx.now_utc();
    let ctx = data::invite_ctx(&mut tx, invite_id, me, now).await?;
    let proof = authorize(cx, &auth, &mut tx, AcceptInvite, &ctx).await?;
    let group = proof.resource().group.clone();
    let existing = proof.resource().member.clone();
    // Accept once: the conditional update is the single point of truth for replay.
    let accept = Invite::filter(Invite::fields().id().eq(invite_id))
        .filter(Invite::fields().status().eq(InviteStatus::Pending))
        .update()
        .status(InviteStatus::Accepted)
        .accepted_at(Some(now));
    if !cadre::update_one(&mut tx, accept).await? {
        return Err(CommonsError::InviteUsed.into());
    }
    match existing {
        // A moderator explicitly re-invited someone they had removed.
        Some(member) => {
            Member::filter(Member::fields().id().eq(member.id))
                .update()
                .status(MemberStatus::Active)
                .role(Role::Member)
                .joined_at(now)
                .exec(&mut tx)
                .await?;
        }
        None => {
            Member::create()
                .key(member_key(group.id, me))
                .group_id(group.id)
                .user_id(me)
                .role(Role::Member)
                .status(MemberStatus::Active)
                .notify(NotifyPref::All)
                .joined_at(now)
                .exec(&mut tx)
                .await?;
        }
    }
    tx.commit().await?;
    Flash::put_redirect(
        cx,
        routes.group.url(group.slug.clone())?,
        FlashPayload::message(format!("Welcome to {}.", group.name)),
    )
    .await
}
