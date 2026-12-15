//! Identity loading, refusals and the group-level authorization rules.
//!
//! Commons is a single site: one account works across independent groups. Cadre's
//! tenant slot is therefore inert (`SiteId`, never route-bound, membership lookup returns
//! `None`). Group membership is ordinary application data, loaded *inside the write
//! transaction* into a context (`GroupCtx`, `ThreadCtx`, `PostCtx`, `InviteCtx`) that each
//! `Action` decides over. `authorize_in_tx` additionally reloads the live session, so a
//! proof reflects the account, membership, role and thread at the time of the check.

use std::fmt;

use cadre::{
    Action, Check, Decision, Global, IdentityLoader, IntoProblem, Problem, Resource, Result, Write,
};
use jiff::Timestamp;
use toasty::Executor;

use crate::models::{
    Group, Invite, InviteStatus, Member, MemberStatus, Post, Thread, User, UserId,
};

/// Inert tenant identifier: Commons has no organizations.
pub type SiteId = i64;

pub type CommonsAuth = cadre::ManagedAuth<CommonsIdentity>;

#[derive(Clone, Default)]
pub struct CommonsIdentity;

impl IdentityLoader for CommonsIdentity {
    type User = User;
    type TenantId = SiteId;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_user(&self, exec: &mut dyn Executor, id: UserId) -> Result<Option<User>> {
        Ok(User::filter(User::fields().id().eq(id))
            .first()
            .exec(exec)
            .await?)
    }

    async fn load_membership(
        &self,
        _exec: &mut dyn Executor,
        _tenant_id: &SiteId,
        _user: &User,
    ) -> Result<Option<()>> {
        Ok(None)
    }
}

/// Stable, user-facing refusals and conflicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommonsError {
    /// The target does not exist or is hidden from this caller.
    NotFound,
    NotMember,
    Removed,
    Locked,
    NotAuthor,
    NotModerator,
    LastModerator,
    OwnerProtected,
    AlreadyMember,
    PostUnavailable,
    BadParent,
    OwnPost,
    AlreadyReported,
    ReportClosed,
    InviteWrongEmail,
    InviteUsed,
    InviteExpired,
    PrivateGroup,
    EmailTaken,
    HandleTaken,
    InvalidCredentials,
}

impl fmt::Display for CommonsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (_, _, detail) = self.parts();
        f.write_str(detail)
    }
}

impl std::error::Error for CommonsError {}

impl CommonsError {
    fn parts(self) -> (u16, &'static str, &'static str) {
        match self {
            Self::NotFound => (
                404,
                "not_found",
                "There is nothing here, or it is not visible to you.",
            ),
            Self::NotMember => (
                403,
                "not_member",
                "Join this group before posting, reacting or reporting.",
            ),
            Self::Removed => (
                403,
                "removed",
                "A moderator removed you from this group, so you can no longer take part.",
            ),
            Self::Locked => (
                409,
                "thread_locked",
                "A moderator locked this thread. New replies and edits are closed.",
            ),
            Self::NotAuthor => (403, "not_author", "Only the author can change this post."),
            Self::NotModerator => (
                403,
                "not_moderator",
                "Only this group's moderators can do that.",
            ),
            Self::LastModerator => (
                409,
                "last_moderator",
                "Every group needs at least one moderator. Appoint another moderator first.",
            ),
            Self::OwnerProtected => (
                403,
                "owner_protected",
                "The group owner cannot be removed or demoted by a moderator.",
            ),
            Self::AlreadyMember => (
                409,
                "already_member",
                "You are already a member of this group.",
            ),
            Self::PostUnavailable => (
                409,
                "post_unavailable",
                "This post was retracted or hidden and can no longer change.",
            ),
            Self::BadParent => (
                422,
                "bad_parent",
                "The quoted post is not part of this thread.",
            ),
            Self::OwnPost => (
                422,
                "own_post",
                "You cannot report your own post. Retract or edit it instead.",
            ),
            Self::AlreadyReported => (
                409,
                "already_reported",
                "You already reported this post. Moderators will review it.",
            ),
            Self::ReportClosed => (
                409,
                "report_closed",
                "Another moderator already handled this report.",
            ),
            Self::InviteWrongEmail => (
                403,
                "invite_wrong_email",
                "This invitation was sent to a different email address. Sign in with that address to accept it.",
            ),
            Self::InviteUsed => (409, "invite_used", "This invitation was already accepted."),
            Self::InviteExpired => (
                410,
                "invite_expired",
                "This invitation has expired. Ask a moderator for a new one.",
            ),
            Self::PrivateGroup => (
                403,
                "private_group",
                "This group is private. You need an invitation to join.",
            ),
            Self::EmailTaken => (422, "email_taken", "This email is already registered."),
            Self::HandleTaken => (422, "handle_taken", "This handle is taken."),
            Self::InvalidCredentials => (422, "invalid_credentials", "Email or password is wrong."),
        }
    }

    #[must_use]
    pub fn code(self) -> &'static str {
        self.parts().1
    }

    #[must_use]
    pub fn detail(self) -> &'static str {
        self.parts().2
    }
}

impl IntoProblem for CommonsError {
    fn into_problem(&self) -> Problem {
        let (status, code, detail) = self.parts();
        match (self, status) {
            (Self::EmailTaken, _) => {
                Problem::unprocessable(code, "Validation failed").with_field_error("email", detail)
            }
            (Self::HandleTaken, _) => {
                Problem::unprocessable(code, "Validation failed").with_field_error("handle", detail)
            }
            (_, 404) => Problem::not_found(code, detail),
            (_, 403) => Problem::forbidden(code, detail),
            (_, 409) => Problem::conflict(code, detail),
            (_, 410) => Problem::new(http::StatusCode::GONE, code, "Gone").with_detail(detail),
            _ => Problem::unprocessable(code, detail),
        }
    }
}

/// Who may see a group, its threads and anything derived from them.
#[must_use]
pub fn can_view(group: &Group, member: Option<&Member>) -> bool {
    group.is_public() || member.is_some_and(Member::is_active)
}

fn require_active(group: &Group, member: Option<&Member>) -> Result<(), CommonsError> {
    match member {
        Some(m) if m.is_active() => Ok(()),
        Some(m) if m.status == MemberStatus::Removed => Err(if group.is_public() {
            CommonsError::Removed
        } else {
            CommonsError::NotFound
        }),
        _ if group.is_public() => Err(CommonsError::NotMember),
        _ => Err(CommonsError::NotFound),
    }
}

fn require_moderator(group: &Group, member: Option<&Member>) -> Result<(), CommonsError> {
    require_active(group, member)?;
    if member.is_some_and(Member::moderates) {
        Ok(())
    } else {
        Err(CommonsError::NotModerator)
    }
}

/// A group and the caller's membership, both read in the current transaction.
#[derive(Debug, Clone)]
pub struct GroupCtx {
    pub group: Group,
    pub member: Option<Member>,
}

/// A thread with its group and the caller's membership.
#[derive(Debug, Clone)]
pub struct ThreadCtx {
    pub group: Group,
    pub member: Option<Member>,
    pub thread: Thread,
}

/// A post with its thread, group and the caller's membership.
#[derive(Debug, Clone)]
pub struct PostCtx {
    pub group: Group,
    pub member: Option<Member>,
    pub thread: Thread,
    pub post: Post,
}

/// An invitation, its group, any existing membership and the transaction clock.
#[derive(Debug, Clone)]
pub struct InviteCtx {
    pub invite: Invite,
    pub group: Group,
    pub member: Option<Member>,
    pub now: Timestamp,
}

macro_rules! global_resource {
    ($($ty:ty),*) => {$(
        impl Resource for $ty {
            type TenantId = SiteId;
            fn tenant_id(&self) -> Option<&SiteId> {
                None
            }
        }
    )*};
}
global_resource!(GroupCtx, ThreadCtx, PostCtx, InviteCtx);

/// A write rule with a specific refusal. `Action::decide` delegates to it, so the
/// refusal shown to people and the proof minted for the write never disagree.
pub trait Rule: Copy {
    type Ctx;
    fn check(self, user: &User, ctx: &Self::Ctx) -> Result<(), CommonsError>;

    // Only explain a policy refusal. Never translate a failed credential
    // recheck or storage error into a membership or content conflict.
    fn explain(self, user: &User, ctx: &Self::Ctx, error: cadre::Error) -> cadre::Error {
        use topcoat::router::error::{ForbiddenError, NotFoundError};
        if error.is::<ForbiddenError>() || error.is::<NotFoundError>() {
            match self.check(user, ctx) {
                Err(CommonsError::NotFound) if error.is::<NotFoundError>() => {
                    return CommonsError::NotFound.into();
                }
                Err(reason) if error.is::<ForbiddenError>() => return reason.into(),
                _ => {}
            }
        }
        error
    }
}

macro_rules! write_actions {
    ($($action:ident on $ctx:ty => |$user:ident, $c:ident| $body:expr;)*) => {$(
        #[derive(Debug, Clone, Copy)]
        pub struct $action;

        impl Rule for $action {
            type Ctx = $ctx;
            fn check(self, $user: &User, $c: &$ctx) -> Result<(), CommonsError> {
                $body
            }
        }

        impl Action for $action {
            type On=Write<Global<CommonsAuth,$ctx>>;
            fn decide(self, cx:&Check<Self>) -> Decision {
                match self.check(cx.user,cx.target) {
                    Ok(()) => Decision::Allow,
                    Err(CommonsError::NotFound) => Decision::Hide,
                    Err(_) => Decision::Deny,
                }
            }
        }
    )*};
}

write_actions! {
    JoinGroup on GroupCtx => |_user, c| {
        match &c.member {
            Some(m) if m.is_active() => Ok(()),
            Some(_) => Err(if c.group.is_public() { CommonsError::Removed } else { CommonsError::NotFound }),
            None if c.group.is_public() => Ok(()),
            None => Err(CommonsError::NotFound),
        }
    };
    LeaveGroup on GroupCtx => |_user, c| require_active(&c.group, c.member.as_ref());
    StartThread on GroupCtx => |_user, c| require_active(&c.group, c.member.as_ref());
    SetPreference on GroupCtx => |_user, c| require_active(&c.group, c.member.as_ref());
    ModerateGroup on GroupCtx => |_user, c| require_moderator(&c.group, c.member.as_ref());
    ReplyToThread on ThreadCtx => |_user, c| {
        require_active(&c.group, c.member.as_ref())?;
        if c.thread.locked { Err(CommonsError::Locked) } else { Ok(()) }
    };
    LockThread on ThreadCtx => |_user, c| require_moderator(&c.group, c.member.as_ref());
    MuteThread on ThreadCtx => |_user, c| {
        if can_view(&c.group, c.member.as_ref()) { Ok(()) } else { Err(CommonsError::NotFound) }
    };
    MarkThreadRead on ThreadCtx => |_user, c| {
        if can_view(&c.group, c.member.as_ref()) { Ok(()) } else { Err(CommonsError::NotFound) }
    };
    EditPost on PostCtx => |user, c| {
        require_active(&c.group, c.member.as_ref())?;
        if c.post.author_id != user.id { return Err(CommonsError::NotAuthor); }
        if !c.post.is_visible() { return Err(CommonsError::PostUnavailable); }
        if c.thread.locked { return Err(CommonsError::Locked); }
        Ok(())
    };
    RetractPost on PostCtx => |user, c| {
        require_active(&c.group, c.member.as_ref())?;
        if c.post.author_id != user.id { return Err(CommonsError::NotAuthor); }
        if !c.post.is_visible() { return Err(CommonsError::PostUnavailable); }
        Ok(())
    };
    ReactToPost on PostCtx => |_user, c| {
        require_active(&c.group, c.member.as_ref())?;
        if !c.post.is_visible() { return Err(CommonsError::PostUnavailable); }
        Ok(())
    };
    ReportPost on PostCtx => |user, c| {
        require_active(&c.group, c.member.as_ref())?;
        if c.post.author_id == user.id { return Err(CommonsError::OwnPost); }
        if !c.post.is_visible() { return Err(CommonsError::PostUnavailable); }
        Ok(())
    };
    AcceptInvite on InviteCtx => |user, c| {
        if !c.invite.email.eq_ignore_ascii_case(&user.email) {
            return Err(CommonsError::InviteWrongEmail);
        }
        match c.invite.status {
            InviteStatus::Accepted => return Err(CommonsError::InviteUsed),
            InviteStatus::Expired => return Err(CommonsError::InviteExpired),
            InviteStatus::Pending if c.invite.expires_at <= c.now => return Err(CommonsError::InviteExpired),
            InviteStatus::Pending => {}
        }
        if c.member.as_ref().is_some_and(Member::is_active) {
            return Err(CommonsError::AlreadyMember);
        }
        Ok(())
    };
}

impl GroupCtx {
    // An existing member can see the group, but a second join is a conflict.
    pub fn ensure_new_member(&self) -> Result<(), CommonsError> {
        if self.member.as_ref().is_some_and(Member::is_active) {
            return Err(CommonsError::AlreadyMember);
        }
        Ok(())
    }
}

/// Authorize once on success. Reconstruct the detailed refusal only on denial.
pub async fn authorize<'r, A>(
    cx: &'r cadre::Cx,
    auth: &cadre::Auth<CommonsAuth>,
    tx: &mut cadre::Tx<'_>,
    action: A,
    ctx: &'r A::Resource,
) -> Result<cadre::auth::Proof<'r, A>>
where
    A: cadre::auth::Action<Backend = CommonsAuth, Kind = cadre::auth::Write>
        + Rule<Ctx = A::Resource>,
{
    let user = auth.user(cx)?;
    auth.authorize_in_tx(cx, tx, action, ctx)
        .await
        .map_err(|error| action.explain(user, ctx, error))
}
