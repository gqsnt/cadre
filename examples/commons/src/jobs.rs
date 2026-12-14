//! Background work: inbox delivery for replies and mentions, and the invite expiry sweep.

use std::collections::BTreeMap;

use cadre::{Cursor, Delivery, JobCx, Lease, MissedTickPolicy, Result, RoutineCx, Tick, define};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};

use crate::{
    auth::can_view,
    models::{
        Group, Invite, InviteStatus, Member, MemberStatus, Mute, NoticeKind, Notification,
        NotifyPref, Post, PostId, Thread, User, UserId, member_key, pair_key,
    },
};

/// Extracts `@handle` mentions in order, without duplicates.
#[must_use]
pub fn mentioned_handles(body: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let boundary = i == 0 || !(chars[i - 1].is_alphanumeric() || chars[i - 1] == '_');
        if chars[i] == '@' && boundary {
            let handle: String = chars[i + 1..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || **c == '_' || **c == '-')
                .collect::<String>()
                .to_ascii_lowercase();
            i += 1 + handle.len();
            if (2..=24).contains(&handle.len()) && !found.contains(&handle) {
                found.push(handle);
            }
        } else {
            i += 1;
        }
    }
    found
}

/// Fans a new post out to the inboxes of the people it replies to or mentions.
///
/// Enqueued in the same transaction as the post. Delivery re-reads everything, so a
/// recipient who left, was removed, muted the thread or turned notifications off while
/// this job was pending gets nothing. A duplicate delivery finds the existing
/// `recipient:post` notification and writes nothing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeliverNotifications {
    pub post_id: PostId,
}

impl define::Job for DeliverNotifications {
    type Inputs = ();
    const NAME: &'static str = "commons.deliver_notifications";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(48));

    async fn run(self, cx: &JobCx, _delivery: Delivery, (): ()) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let now = tx.now_utc();
        let Some(post) = Post::filter(Post::fields().id().eq(self.post_id))
            .first()
            .exec(&mut tx)
            .await?
        else {
            return Ok(());
        };
        if !post.is_visible() {
            // Retracted or hidden before delivery: nothing to announce.
            return Ok(());
        }
        let Some(thread) = Thread::filter(Thread::fields().id().eq(post.thread_id))
            .first()
            .exec(&mut tx)
            .await?
        else {
            return Ok(());
        };
        let Some(group) = Group::filter(Group::fields().id().eq(thread.group_id))
            .first()
            .exec(&mut tx)
            .await?
        else {
            return Ok(());
        };

        let mut wanted: BTreeMap<UserId, NoticeKind> = BTreeMap::new();
        // Reply target: the quoted post's author, or the thread starter for a plain reply.
        let opener = Post::filter(Post::fields().thread_id().eq(thread.id))
            .order_by(Post::fields().id().asc())
            .first()
            .exec(&mut tx)
            .await?;
        let is_opener = opener.as_ref().is_some_and(|o| o.id == post.id);
        if let Some(parent_id) = post.parent_id {
            if let Some(parent) = Post::filter(Post::fields().id().eq(parent_id))
                .filter(Post::fields().thread_id().eq(thread.id))
                .first()
                .exec(&mut tx)
                .await?
            {
                wanted.insert(parent.author_id, NoticeKind::Reply);
            }
        } else if !is_opener {
            wanted.insert(thread.author_id, NoticeKind::Reply);
        }
        for handle in mentioned_handles(&post.body) {
            if let Some(user) = User::filter(User::fields().handle().eq(handle))
                .first()
                .exec(&mut tx)
                .await?
            {
                wanted.insert(user.id, NoticeKind::Mention);
            }
        }
        wanted.remove(&post.author_id);

        for (recipient, kind) in wanted {
            let member = Member::filter(Member::fields().key().eq(member_key(group.id, recipient)))
                .first()
                .exec(&mut tx)
                .await?;
            if member
                .as_ref()
                .is_some_and(|m| m.status == MemberStatus::Removed)
                || !can_view(&group, member.as_ref())
            {
                continue;
            }
            // Outsiders reading a public group hear only about direct mentions.
            let pref = member.as_ref().map_or(NotifyPref::Mentions, |m| m.notify);
            match (pref, kind) {
                (NotifyPref::Off, _) | (NotifyPref::Mentions, NoticeKind::Reply) => continue,
                _ => {}
            }
            let muted = Mute::filter(Mute::fields().key().eq(pair_key(thread.id, recipient)))
                .first()
                .exec(&mut tx)
                .await?
                .is_some();
            if muted {
                continue;
            }
            let key = pair_key(recipient, post.id);
            let exists = Notification::filter(Notification::fields().key().eq(key.clone()))
                .first()
                .exec(&mut tx)
                .await?
                .is_some();
            if exists {
                continue;
            }
            Notification::create()
                .key(key)
                .recipient_id(recipient)
                .group_id(group.id)
                .thread_id(thread.id)
                .post_id(post.id)
                .actor_id(post.author_id)
                .kind(kind)
                .created_at(now)
                .exec(&mut tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

/// Marks pending invitations past their 48-hour window as expired so moderators see
/// an accurate list. Acceptance checks `expires_at` itself, so a late sweep never lets an
/// old invitation through.
#[derive(Debug, Clone, Copy)]
pub struct ExpireInvites;

impl define::Routine for ExpireInvites {
    type Inputs = ();
    const NAME: &'static str = "commons.expire_invites";
    const LEASE: Lease = Lease::Exclusive;
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::RunLatest);

    fn boot((): ()) -> Result<Self> {
        Ok(Self)
    }

    async fn tick(&self, cx: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        let now = cx.now_utc();
        tick.atomic(async |tx| {
            expire_invites(tx, now).await?;
            Ok(())
        })
        .await
    }
}

/// Expires every pending invitation whose window closed at or before `now`.
pub async fn expire_invites(tx: &mut cadre::Tx<'_>, now: jiff::Timestamp) -> Result<usize> {
    let fields = Invite::fields();
    let due = Invite::filter(fields.status().eq(InviteStatus::Pending))
        .exec(tx)
        .await?
        .into_iter()
        .filter(|invite| invite.expires_at <= now)
        .collect::<Vec<_>>();
    let mut expired = 0;
    for invite in due {
        let update = Invite::filter(fields.id().eq(invite.id))
            .filter(fields.status().eq(InviteStatus::Pending))
            .update()
            .status(InviteStatus::Expired);
        if cadre::update_one(tx, update).await? {
            expired += 1;
        }
    }
    Ok(expired)
}

#[cfg(test)]
mod tests {
    use super::mentioned_handles;

    #[test]
    fn mentions_are_deduplicated_and_ignore_emails() {
        assert_eq!(
            mentioned_handles("Thanks @Rosa and @rosa! Mail me at sam@example.com, cc @li_wei."),
            vec!["rosa".to_owned(), "li_wei".to_owned()]
        );
        assert!(mentioned_handles("@ alone").is_empty());
    }
}
