//! Single-site managed identity and pure domain authorization rules for Gazette.

use cadre::{
    Action, ByKey, Check, Decision, Global, IdentityLoader, Load, Read, Resource, Result, Tx, Write,
};
use serde::{Deserialize, Serialize};
use toasty::Executor;

use crate::models::{
    Collection, Comment, CommentId, CommentStatus, PreviewLink, PreviewLinkId, SiteId, Story, User,
    UserId, UserRole,
};

pub const SESSION_COOKIE_BASE: &str = "gazette_session";
pub type GazetteAuth = cadre::ManagedAuth<GazetteIdentity>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub user_agent: String,
}

/// Single-site identity loader: uses an inert parseable `SiteId`, unit membership,
/// and membership lookup returning `None` (no artificial organizations).
#[derive(Clone, Default)]
pub struct GazetteIdentity;

impl IdentityLoader for GazetteIdentity {
    type User = User;
    type TenantId = SiteId;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = SessionMeta;

    async fn load_user(&self, exec: &mut dyn Executor, id: UserId) -> Result<Option<User>> {
        User::filter(User::fields().id().eq(id))
            .first()
            .exec(exec)
            .await
            .map_err(Into::into)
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

/// Marker resource for site-wide editorial desk operations (create story, manage collections,
/// inspect outbox).
#[derive(Debug, Clone, Copy, Default)]
pub struct EditorialDesk;

impl Resource for EditorialDesk {
    type TenantId = SiteId;
    fn tenant_id(&self) -> Option<&SiteId> {
        None
    }
}

impl Resource for Story {
    type TenantId = SiteId;
    fn tenant_id(&self) -> Option<&SiteId> {
        None
    }
}

impl Resource for Comment {
    type TenantId = SiteId;
    fn tenant_id(&self) -> Option<&SiteId> {
        None
    }
}

impl Resource for PreviewLink {
    type TenantId = SiteId;
    fn tenant_id(&self) -> Option<&SiteId> {
        None
    }
}

impl Resource for Collection {
    type TenantId = SiteId;
    fn tenant_id(&self) -> Option<&SiteId> {
        None
    }
}

// Each action keeps its own policy. Only the lookup is shared.
type StoryWrite = Write<Global<GazetteAuth, Story>, ByKey<String>>;
impl<A: Action<On = StoryWrite>> Load<A> for Story {
    async fn load(tx: &mut Tx<'_>, _: &User, _: A, slug: String) -> Result<Self> {
        Story::filter(Story::fields().slug().eq(slug))
            .first()
            .exec(tx)
            .await?
            .ok_or_else(|| topcoat::router::error::not_found().into())
    }
}

type CommentWrite = Write<Global<GazetteAuth, Comment>, ByKey<CommentId>>;
impl<A: Action<On = CommentWrite>> Load<A> for Comment {
    async fn load(tx: &mut Tx<'_>, _: &User, _: A, id: CommentId) -> Result<Self> {
        Comment::filter(Comment::fields().id().eq(id))
            .first()
            .exec(tx)
            .await?
            .ok_or_else(|| topcoat::router::error::not_found().into())
    }
}

impl Load<RevokePreview> for PreviewLink {
    async fn load(tx: &mut Tx<'_>, _: &User, _: RevokePreview, id: PreviewLinkId) -> Result<Self> {
        PreviewLink::filter(PreviewLink::fields().id().eq(id))
            .first()
            .exec(tx)
            .await?
            .ok_or_else(|| topcoat::router::error::not_found().into())
    }
}

/// Read access to `/desk` (writers and editors only; readers receive 403).
#[derive(Debug, Clone, Copy)]
pub struct AccessDesk;

impl Action for AccessDesk {
    type On = Read<Global<GazetteAuth, EditorialDesk>>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        if cx.user.role.can_access_desk() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Read access to editor-only views (collections management, outbox inspector).
#[derive(Debug, Clone, Copy)]
pub struct ViewEditorialAdmin;

impl Action for ViewEditorialAdmin {
    type On = Read<Global<GazetteAuth, EditorialDesk>>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        if cx.user.role.is_editor() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Creating a new story draft (writers and editors).
#[derive(Debug, Clone, Copy)]
pub struct CreateStory;

impl Action for CreateStory {
    type On = Write<Global<GazetteAuth, EditorialDesk>>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        if cx.user.role.can_access_desk() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Editor-only site mutations (collections, featured curation).
#[derive(Debug, Clone, Copy)]
pub struct ManageEditorial;

impl Action for ManageEditorial {
    type On = Write<Global<GazetteAuth, EditorialDesk>>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        if cx.user.role.is_editor() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Viewing a story's desk editor or revision history (author writer or any editor).
#[derive(Debug, Clone, Copy)]
pub struct ViewStoryDesk;

impl Action for ViewStoryDesk {
    type On = Read<Global<GazetteAuth, Story>>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        match cx.user.role {
            UserRole::Editor => Decision::Allow,
            UserRole::Writer if cx.target.author_id == cx.user.id => Decision::Allow,
            _ => Decision::Deny,
        }
    }
}

/// Saving a new revision, submitting for review, or creating a preview link (author writer or editor).
#[derive(Debug, Clone, Copy, Default)]
pub struct AuthorStory;

impl Action for AuthorStory {
    type On = StoryWrite;
    fn decide(self, cx: &Check<Self>) -> Decision {
        match cx.user.role {
            UserRole::Editor => Decision::Allow,
            UserRole::Writer if cx.target.author_id == cx.user.id => Decision::Allow,
            _ => Decision::Deny,
        }
    }
}

/// Editorial review actions: request changes, approve, schedule, unschedule, publish, withdraw, feature.
/// Strictly Editor-only; writers and readers receive 403 Forbidden.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReviewStory;

impl Action for ReviewStory {
    type On = StoryWrite;
    fn decide(self, cx: &Check<Self>) -> Decision {
        if cx.user.role.is_editor() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Revoking a private preview link (creator or any editor).
#[derive(Debug, Clone, Copy, Default)]
pub struct RevokePreview;

impl Action for RevokePreview {
    type On = Write<Global<GazetteAuth, PreviewLink>, ByKey<PreviewLinkId>>;
    fn decide(self, cx: &Check<Self>) -> Decision {
        match cx.user.role {
            UserRole::Editor => Decision::Allow,
            UserRole::Writer if cx.target.created_by == cx.user.id => Decision::Allow,
            _ => Decision::Deny,
        }
    }
}

/// Saving/bookmarking a published story (any signed-in user).
#[derive(Debug, Clone, Copy, Default)]
pub struct SaveStory;

impl Action for SaveStory {
    type On = StoryWrite;
    fn decide(self, cx: &Check<Self>) -> Decision {
        if cx.target.live_revision_id.is_some() && cx.target.withdrawn_at.is_none() {
            Decision::Allow
        } else {
            Decision::Hide
        }
    }
}

/// Posting a comment on a published story (any signed-in user).
#[derive(Debug, Clone, Copy, Default)]
pub struct PostComment;

impl Action for PostComment {
    type On = StoryWrite;
    fn decide(self, cx: &Check<Self>) -> Decision {
        if cx.target.live_revision_id.is_some() && cx.target.withdrawn_at.is_none() {
            Decision::Allow
        } else {
            Decision::Hide
        }
    }
}

/// Retracting a comment: ONLY the comment's own author can retract it (not even editors).
#[derive(Debug, Clone, Copy, Default)]
pub struct RetractComment;

impl Action for RetractComment {
    type On = CommentWrite;
    fn decide(self, cx: &Check<Self>) -> Decision {
        if cx.target.author_id == cx.user.id {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Reporting a visible comment for editorial review (any signed-in user).
#[derive(Debug, Clone, Copy, Default)]
pub struct ReportComment;

impl Action for ReportComment {
    type On = CommentWrite;
    fn decide(self, cx: &Check<Self>) -> Decision {
        if cx.target.status == CommentStatus::Visible {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Moderating a comment (hide or dismiss report): strictly Editor-only.
#[derive(Debug, Clone, Copy, Default)]
pub struct ModerateComment;

impl Action for ModerateComment {
    type On = CommentWrite;
    fn decide(self, cx: &Check<Self>) -> Decision {
        if cx.user.role.is_editor() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}
