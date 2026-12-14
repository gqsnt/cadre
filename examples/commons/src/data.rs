//! Visibility-aware loaders shared by pages, actions and tests.
//!
//! Every list here applies membership visibility *before* slicing or counting, so
//! titles, excerpts and aggregate numbers from private groups never reach outsiders.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use cadre::Result;
use toasty::Executor;

use crate::{
    auth::{CommonsError, GroupCtx, InviteCtx, PostCtx, ThreadCtx, can_view},
    models::{
        Group, GroupId, Invite, InviteId, InviteStatus, Member, MemberStatus, Notification, Post,
        PostId, PostState, ReadMark, Thread, ThreadId, User, UserId, Visibility, member_key,
        pair_key,
    },
};

pub async fn membership(
    exec: &mut dyn Executor,
    group: GroupId,
    user: UserId,
) -> Result<Option<Member>> {
    Ok(
        Member::filter(Member::fields().key().eq(member_key(group, user)))
            .first()
            .exec(exec)
            .await?,
    )
}

async fn member_for(
    exec: &mut dyn Executor,
    group: GroupId,
    viewer: Option<UserId>,
) -> Result<Option<Member>> {
    match viewer {
        Some(user) => membership(exec, group, user).await,
        None => Ok(None),
    }
}

pub async fn group_by_id(exec: &mut dyn Executor, id: GroupId) -> Result<Group> {
    Group::filter(Group::fields().id().eq(id))
        .first()
        .exec(exec)
        .await?
        .ok_or_else(|| CommonsError::NotFound.into())
}

/// Loads a group by slug with the viewer's membership. Missing groups are `NotFound`;
/// visibility is decided by the caller (pages) or the action rule (writes).
pub async fn group_ctx(
    exec: &mut dyn Executor,
    slug: &str,
    viewer: Option<UserId>,
) -> Result<GroupCtx> {
    let group = Group::filter(Group::fields().slug().eq(slug))
        .first()
        .exec(exec)
        .await?
        .ok_or(CommonsError::NotFound)?;
    let member = member_for(exec, group.id, viewer).await?;
    Ok(GroupCtx { group, member })
}

pub async fn thread_ctx(
    exec: &mut dyn Executor,
    id: ThreadId,
    viewer: Option<UserId>,
) -> Result<ThreadCtx> {
    let thread = Thread::filter(Thread::fields().id().eq(id))
        .first()
        .exec(exec)
        .await?
        .ok_or(CommonsError::NotFound)?;
    let group = group_by_id(exec, thread.group_id).await?;
    let member = member_for(exec, group.id, viewer).await?;
    Ok(ThreadCtx {
        group,
        member,
        thread,
    })
}

pub async fn post_ctx(
    exec: &mut dyn Executor,
    id: PostId,
    viewer: Option<UserId>,
) -> Result<PostCtx> {
    let post = Post::filter(Post::fields().id().eq(id))
        .first()
        .exec(exec)
        .await?
        .ok_or(CommonsError::NotFound)?;
    let ThreadCtx {
        group,
        member,
        thread,
    } = thread_ctx(exec, post.thread_id, viewer).await?;
    if thread.group_id != post.group_id {
        return Err(CommonsError::NotFound.into());
    }
    Ok(PostCtx {
        group,
        member,
        thread,
        post,
    })
}

pub async fn invite_ctx(
    exec: &mut dyn Executor,
    id: InviteId,
    viewer: UserId,
    now: jiff::Timestamp,
) -> Result<InviteCtx> {
    let invite = Invite::filter(Invite::fields().id().eq(id))
        .first()
        .exec(exec)
        .await?
        .ok_or(CommonsError::NotFound)?;
    let group = group_by_id(exec, invite.group_id).await?;
    let member = membership(exec, group.id, viewer).await?;
    Ok(InviteCtx {
        invite,
        group,
        member,
        now,
    })
}

/// Fails with `NotFound` unless the viewer may see the group.
pub fn ensure_visible(group: &Group, member: Option<&Member>) -> Result<(), CommonsError> {
    if can_view(group, member) {
        Ok(())
    } else {
        Err(CommonsError::NotFound)
    }
}

/// Every group the viewer may read: all public groups plus private groups with an
/// active membership.
pub async fn visible_groups(exec: &mut dyn Executor, viewer: Option<UserId>) -> Result<Vec<Group>> {
    let mut groups = Group::filter(Group::fields().visibility().eq(Visibility::Public))
        .exec(exec)
        .await?;
    if let Some(user) = viewer {
        for m in active_memberships(exec, user).await? {
            let group = group_by_id(exec, m.group_id).await?;
            if group.visibility == Visibility::Private {
                groups.push(group);
            }
        }
    }
    groups.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(groups)
}

pub async fn active_memberships(exec: &mut dyn Executor, user: UserId) -> Result<Vec<Member>> {
    Ok(Member::filter(Member::fields().user_id().eq(user))
        .filter(Member::fields().status().eq(MemberStatus::Active))
        .exec(exec)
        .await?)
}

pub async fn active_member_count(exec: &mut dyn Executor, group: GroupId) -> Result<usize> {
    Ok(Member::filter(Member::fields().group_id().eq(group))
        .filter(Member::fields().status().eq(MemberStatus::Active))
        .exec(exec)
        .await?
        .len())
}

pub async fn active_moderator_count(exec: &mut dyn Executor, group: GroupId) -> Result<usize> {
    Ok(Member::filter(Member::fields().group_id().eq(group))
        .filter(Member::fields().status().eq(MemberStatus::Active))
        .exec(exec)
        .await?
        .into_iter()
        .filter(Member::moderates)
        .count())
}

pub async fn users_by_id(
    exec: &mut dyn Executor,
    ids: impl IntoIterator<Item = UserId>,
) -> Result<HashMap<UserId, User>> {
    // Toasty 0.11 offers no `in_list` on `id_types!` newtypes; the sets here are small.
    let mut users = HashMap::new();
    for id in ids.into_iter().collect::<BTreeSet<_>>() {
        if let Some(user) = User::filter(User::fields().id().eq(id))
            .first()
            .exec(exec)
            .await?
        {
            users.insert(id, user);
        }
    }
    Ok(users)
}

/// Visible-post counts per thread (opening post included).
pub async fn visible_post_counts(
    exec: &mut dyn Executor,
    threads: &[ThreadId],
) -> Result<BTreeMap<ThreadId, usize>> {
    let mut counts = BTreeMap::new();
    for thread in threads {
        let posts = Post::filter(Post::fields().thread_id().eq(*thread))
            .filter(Post::fields().state().eq(PostState::Visible))
            .exec(exec)
            .await?;
        counts.insert(*thread, posts.len());
    }
    Ok(counts)
}

/// The viewer's read marks for the given threads.
pub async fn read_marks(
    exec: &mut dyn Executor,
    user: UserId,
) -> Result<HashMap<ThreadId, jiff::Timestamp>> {
    Ok(ReadMark::filter(ReadMark::fields().user_id().eq(user))
        .exec(exec)
        .await?
        .into_iter()
        .map(|m| (m.thread_id, m.read_at))
        .collect())
}

/// Records that `user` has read `thread` up to `now`.
pub async fn mark_thread_read(
    tx: &mut cadre::Tx<'_>,
    user: UserId,
    thread: ThreadId,
    now: jiff::Timestamp,
) -> Result<()> {
    let key = pair_key(thread, user);
    let existing = ReadMark::filter(ReadMark::fields().key().eq(key.clone()))
        .first()
        .exec(tx)
        .await?;
    match existing {
        Some(mut mark) => mark.update().read_at(now).exec(tx).await?,
        None => {
            ReadMark::create()
                .key(key)
                .user_id(user)
                .thread_id(thread)
                .read_at(now)
                .exec(tx)
                .await?;
        }
    }
    Ok(())
}

/// One inbox row after the display-time access recheck.
#[derive(Debug, Clone)]
pub struct InboxItem {
    pub notification: Notification,
    pub group: Group,
    pub thread: Thread,
    pub post: Post,
    pub actor: Option<User>,
}

/// Notifications whose group, thread and post the recipient may still see. Anything
/// from a group they left or were removed from, or a post since hidden or retracted,
/// is dropped here, so neither the list nor the unread badge leaks it.
pub async fn inbox(exec: &mut dyn Executor, user: UserId) -> Result<Vec<InboxItem>> {
    let notes = Notification::filter(Notification::fields().recipient_id().eq(user))
        .order_by(Notification::fields().id().desc())
        .limit(200)
        .exec(exec)
        .await?;
    let mut groups: HashMap<GroupId, (Group, bool)> = HashMap::new();
    let mut items = Vec::new();
    for note in notes {
        if !groups.contains_key(&note.group_id) {
            let group = group_by_id(exec, note.group_id).await?;
            let member = membership(exec, group.id, user).await?;
            let removed = member
                .as_ref()
                .is_some_and(|m| m.status == MemberStatus::Removed);
            let ok = !removed && can_view(&group, member.as_ref());
            groups.insert(group.id, (group, ok));
        }
        let (group, ok) = &groups[&note.group_id];
        if !ok {
            continue;
        }
        let Some(post) = Post::filter(Post::fields().id().eq(note.post_id))
            .first()
            .exec(exec)
            .await?
        else {
            continue;
        };
        if !post.is_visible() || post.group_id != group.id {
            continue;
        }
        let Some(thread) = Thread::filter(Thread::fields().id().eq(note.thread_id))
            .first()
            .exec(exec)
            .await?
        else {
            continue;
        };
        let actor = User::filter(User::fields().id().eq(note.actor_id))
            .first()
            .exec(exec)
            .await?;
        items.push(InboxItem {
            notification: note,
            group: group.clone(),
            thread,
            post,
            actor,
        });
    }
    Ok(items)
}

pub async fn unread_count(exec: &mut dyn Executor, user: UserId) -> Result<usize> {
    Ok(inbox(exec, user)
        .await?
        .iter()
        .filter(|item| item.notification.read_at.is_none())
        .count())
}

/// Pending, unexpired invitations addressed to `email`.
pub async fn pending_invites_for(
    exec: &mut dyn Executor,
    email: &str,
    now: jiff::Timestamp,
) -> Result<Vec<(Invite, Group)>> {
    let invites = Invite::filter(Invite::fields().email().eq(email.to_ascii_lowercase()))
        .filter(Invite::fields().status().eq(InviteStatus::Pending))
        .exec(exec)
        .await?;
    let mut out = Vec::new();
    for invite in invites.into_iter().filter(|i| i.expires_at > now) {
        let group = group_by_id(exec, invite.group_id).await?;
        out.push((invite, group));
    }
    Ok(out)
}
