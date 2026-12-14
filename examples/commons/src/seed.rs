//! Repeatable, non-production demo content: a public gardening group, a private
//! building committee, owners, moderators, members, an outsider, a pending and an
//! expired invitation, a locked thread and an open report.

use cadre::{
    PasswordHasher, Result, auth::PasswordHasherConfig, begin_write_raw, toasty::Db as RawDb,
};
use jiff::{SignedDuration, Timestamp};

use crate::models::{
    Emblem, Group, GroupId, Invite, InviteStatus, Member, MemberStatus, NoticeKind, Notification,
    NotifyPref, Post, PostId, PostState, Reaction, ReactionKind, Report, ReportStatus, Role,
    Thread, ThreadId, User, UserId, Visibility, member_key, pair_key, reaction_key,
};

/// The shared password of every synthetic demo account. Development and tests only.
pub const DEMO_PASSWORD: &str = "commons-demo";

pub const GARDEN_SLUG: &str = "riverside-seed-exchange";
pub const COMMITTEE_SLUG: &str = "elm-court-committee";

/// Demo accounts: (handle, display name). Email is `{handle}@commons.test`.
pub const PEOPLE: [(&str, &str); 6] = [
    ("rosa", "Rosa Delgado"),
    ("sam", "Sam Okafor"),
    ("li_wei", "Li Wei"),
    ("priya", "Priya Nair"),
    ("tom", "Tom Becker"),
    ("olu", "Olu Adeyemi"),
];

/// Installs the demo neighbourhood once. Returns `false` if it was already present.
pub async fn seed_demo(mut db: RawDb, now: Timestamp) -> Result<bool> {
    let hasher = PasswordHasher::new(PasswordHasherConfig::default())?;
    let hash = hasher.hash_password(DEMO_PASSWORD).await?;

    let mut tx = begin_write_raw(&mut db).await?;
    if Group::filter(Group::fields().slug().eq(GARDEN_SLUG))
        .first()
        .exec(&mut tx)
        .await?
        .is_some()
    {
        tx.rollback().await?;
        return Ok(false);
    }
    let ago = |hours: i64| now - SignedDuration::from_hours(hours);

    let mut ids = std::collections::HashMap::new();
    // One hash for every synthetic account keeps seeding fast in debug builds.
    for (handle, name) in PEOPLE.iter().chain([("mara", "Mara Lind")].iter()) {
        let user = User::create()
            .email(format!("{handle}@commons.test"))
            .handle((*handle).to_owned())
            .display_name((*name).to_owned())
            .password_hash(hash.clone())
            .created_at(ago(24 * 30))
            .exec(&mut tx)
            .await?;
        ids.insert(*handle, user.id);
    }
    let u = |h: &str| ids[h];

    let garden = Group::create()
        .slug(GARDEN_SLUG)
        .name("Riverside Seed Exchange")
        .about("Swap seeds, seedlings and growing tips along the river path. Everyone welcome.")
        .visibility(Visibility::Public)
        .emblem(Emblem::Sprout)
        .created_at(ago(24 * 60))
        .exec(&mut tx)
        .await?;
    let committee = Group::create()
        .slug(COMMITTEE_SLUG)
        .name("Elm Court Building Committee")
        .about("Residents of Elm Court planning repairs, budgets and the shared courtyard.")
        .visibility(Visibility::Private)
        .emblem(Emblem::Keystone)
        .created_at(ago(24 * 60))
        .exec(&mut tx)
        .await?;

    for (group, handle, role) in [
        (garden.id, "rosa", Role::Owner),
        (garden.id, "sam", Role::Moderator),
        (garden.id, "li_wei", Role::Member),
        (garden.id, "priya", Role::Member),
        (committee.id, "priya", Role::Owner),
        (committee.id, "tom", Role::Member),
        (committee.id, "sam", Role::Member),
    ] {
        member(&mut tx, group, u(handle), role, ago(24 * 20)).await?;
    }

    // Seed exchange threads.
    let swap = thread(
        &mut tx,
        garden.id,
        u("rosa"),
        "Tomato seed swap: Saturday at the community hall",
        ago(50),
    )
    .await?;
    let opener = post(&mut tx, swap, garden.id, u("rosa"), None, "Bring labelled envelopes! I'll have Gardener's Delight and San Marzano. Tables from 10:00.", ago(50)).await?;
    let li_reply = post(
        &mut tx,
        swap,
        garden.id,
        u("li_wei"),
        Some(opener),
        "I can bring yellow pear tomatoes and some spare compost bags.",
        ago(30),
    )
    .await?;
    post(
        &mut tx,
        swap,
        garden.id,
        u("priya"),
        Some(li_reply),
        "Yellow pear! Please save me a packet, I'll swap basil seedlings.",
        ago(28),
    )
    .await?;
    let sam_post = post(
        &mut tx,
        swap,
        garden.id,
        u("sam"),
        None,
        "Hall is booked 10–13. @rosa I'll bring the folding tables.",
        ago(6),
    )
    .await?;
    touch(&mut tx, swap, ago(6)).await?;

    let beans = thread(
        &mut tx,
        garden.id,
        u("priya"),
        "Who has spare runner bean seeds?",
        ago(20),
    )
    .await?;
    post(
        &mut tx,
        beans,
        garden.id,
        u("priya"),
        None,
        "Looking for a dozen runner bean seeds for the balcony trellis.",
        ago(20),
    )
    .await?;
    let mention = post(
        &mut tx,
        beans,
        garden.id,
        u("rosa"),
        None,
        "@li_wei grew a great crop last year, maybe she has some left?",
        ago(19),
    )
    .await?;
    touch(&mut tx, beans, ago(19)).await?;

    let hours = thread(
        &mut tx,
        garden.id,
        u("sam"),
        "Seed library opening hours",
        ago(24 * 9),
    )
    .await?;
    post(
        &mut tx,
        hours,
        garden.id,
        u("sam"),
        None,
        "The seed library box by the bridge is open dawn to dusk. Take a packet, leave a packet.",
        ago(24 * 9),
    )
    .await?;
    Thread::filter(Thread::fields().id().eq(hours))
        .update()
        .locked(true)
        .lock_note(Some(
            "Answered. Ask new questions in a new topic.".to_owned(),
        ))
        .exec(&mut tx)
        .await?;

    let slugs = thread(
        &mut tx,
        garden.id,
        u("li_wei"),
        "Slugs ate all my lettuce",
        ago(12),
    )
    .await?;
    post(
        &mut tx,
        slugs,
        garden.id,
        u("li_wei"),
        None,
        "First year growing. Any gentle ways to keep slugs off?",
        ago(12),
    )
    .await?;
    let rude = post(
        &mut tx,
        slugs,
        garden.id,
        u("priya"),
        None,
        "Honestly, if you can't keep slugs off you shouldn't be gardening.",
        ago(11),
    )
    .await?;
    post(
        &mut tx,
        slugs,
        garden.id,
        u("sam"),
        None,
        "Copper tape around the beds and beer traps work well for me.",
        ago(10),
    )
    .await?;
    touch(&mut tx, slugs, ago(10)).await?;
    Report::create()
        .key(pair_key(rude, u("li_wei")))
        .group_id(garden.id)
        .thread_id(slugs)
        .post_id(rude)
        .reporter_id(u("li_wei"))
        .reason("Unkind to a beginner asking for help.")
        .status(ReportStatus::Open)
        .created_at(ago(9))
        .resolved_by(None::<UserId>)
        .resolution(None::<String>)
        .resolved_at(None::<Timestamp>)
        .exec(&mut tx)
        .await?;

    for (post_id, user, kind) in [
        (opener, "li_wei", ReactionKind::Thanks),
        (opener, "priya", ReactionKind::Thanks),
        (li_reply, "rosa", ReactionKind::Helpful),
        (sam_post, "rosa", ReactionKind::Thanks),
    ] {
        Reaction::create()
            .key(reaction_key(post_id, u(user), kind))
            .post_id(post_id)
            .user_id(u(user))
            .kind(kind)
            .created_at(ago(5))
            .exec(&mut tx)
            .await?;
    }

    // Private committee threads.
    let boiler = thread(
        &mut tx,
        committee.id,
        u("priya"),
        "Boiler replacement quotes",
        ago(40),
    )
    .await?;
    let quotes = post(
        &mut tx,
        boiler,
        committee.id,
        u("priya"),
        None,
        "Three quotes in: 14k, 16.5k and 18k. The middle one includes ten years of servicing.",
        ago(40),
    )
    .await?;
    post(
        &mut tx,
        boiler,
        committee.id,
        u("tom"),
        Some(quotes),
        "The 16.5k one sounds best value. Can we vote at the March meeting?",
        ago(36),
    )
    .await?;
    touch(&mut tx, boiler, ago(36)).await?;
    let bikes = thread(
        &mut tx,
        committee.id,
        u("tom"),
        "Bike storage in the courtyard",
        ago(15),
    )
    .await?;
    post(
        &mut tx,
        bikes,
        committee.id,
        u("tom"),
        None,
        "Could we put a covered rack by the bins? @priya do we have budget left?",
        ago(15),
    )
    .await?;

    // Notifications that the delivery job would have produced for the seeded posts.
    for (recipient, thread_id, post_id, actor, kind, at) in [
        (
            u("li_wei"),
            beans,
            mention,
            u("rosa"),
            NoticeKind::Mention,
            ago(19),
        ),
        (
            u("rosa"),
            swap,
            sam_post,
            u("sam"),
            NoticeKind::Mention,
            ago(6),
        ),
        (
            u("li_wei"),
            slugs,
            rude,
            u("priya"),
            NoticeKind::Reply,
            ago(11),
        ),
    ] {
        let group = if thread_id == boiler || thread_id == bikes {
            committee.id
        } else {
            garden.id
        };
        Notification::create()
            .key(pair_key(recipient, post_id))
            .recipient_id(recipient)
            .group_id(group)
            .thread_id(thread_id)
            .post_id(post_id)
            .actor_id(actor)
            .kind(kind)
            .created_at(at)
            .read_at(None::<Timestamp>)
            .exec(&mut tx)
            .await?;
    }

    // Olu has a live committee invitation; Mara's lapsed yesterday (left pending so the
    // acceptance path, not the sweep, is what refuses it).
    Invite::create()
        .group_id(committee.id)
        .email("olu@commons.test")
        .invited_by(u("priya"))
        .status(InviteStatus::Pending)
        .created_at(ago(2))
        .expires_at(now + SignedDuration::from_hours(46))
        .accepted_at(None::<Timestamp>)
        .exec(&mut tx)
        .await?;
    Invite::create()
        .group_id(committee.id)
        .email("mara@commons.test")
        .invited_by(u("priya"))
        .status(InviteStatus::Pending)
        .created_at(ago(72))
        .expires_at(ago(24))
        .accepted_at(None::<Timestamp>)
        .exec(&mut tx)
        .await?;

    tx.commit().await?;
    Ok(true)
}

async fn member(
    tx: &mut toasty::Transaction<'_>,
    group: GroupId,
    user: UserId,
    role: Role,
    at: Timestamp,
) -> Result<()> {
    Member::create()
        .key(member_key(group, user))
        .group_id(group)
        .user_id(user)
        .role(role)
        .status(MemberStatus::Active)
        .notify(NotifyPref::All)
        .joined_at(at)
        .exec(tx)
        .await?;
    Ok(())
}

async fn thread(
    tx: &mut toasty::Transaction<'_>,
    group: GroupId,
    author: UserId,
    title: &str,
    at: Timestamp,
) -> Result<ThreadId> {
    Ok(Thread::create()
        .group_id(group)
        .author_id(author)
        .title(title.to_owned())
        .locked(false)
        .lock_note(None::<String>)
        .created_at(at)
        .last_activity_at(at)
        .exec(tx)
        .await?
        .id)
}

async fn touch(tx: &mut toasty::Transaction<'_>, thread: ThreadId, at: Timestamp) -> Result<()> {
    Thread::filter(Thread::fields().id().eq(thread))
        .update()
        .last_activity_at(at)
        .exec(tx)
        .await?;
    Ok(())
}

async fn post(
    tx: &mut toasty::Transaction<'_>,
    thread: ThreadId,
    group: GroupId,
    author: UserId,
    parent: Option<PostId>,
    body: &str,
    at: Timestamp,
) -> Result<PostId> {
    Ok(Post::create()
        .thread_id(thread)
        .group_id(group)
        .author_id(author)
        .parent_id(parent)
        .body(body.to_owned())
        .state(PostState::Visible)
        .created_at(at)
        .edited_at(None::<Timestamp>)
        .exec(tx)
        .await?
        .id)
}
