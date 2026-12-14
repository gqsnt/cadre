//! Single-site managed identity and pure domain authorization rules for Gazette.

use cadre::{Action, CredentialGrant, Decision, IdentityLoader, Read, Resource, Result, Write};
use serde::{Deserialize, Serialize};
use toasty::Executor;

use crate::models::{
    Collection, Comment, CommentStatus, PreviewLink, SiteId, Story, User, UserId, UserRole,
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

/// Read access to `/desk` (writers and editors only; readers receive 403).
#[derive(Debug, Clone, Copy)]
pub struct AccessDesk;

impl Action for AccessDesk {
    type Backend = GazetteAuth;
    type Resource = EditorialDesk;
    type Kind = Read;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        _resource: &EditorialDesk,
    ) -> Decision {
        if user.role.can_access_desk() {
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
    type Backend = GazetteAuth;
    type Resource = EditorialDesk;
    type Kind = Read;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        _resource: &EditorialDesk,
    ) -> Decision {
        if user.role.is_editor() {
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
    type Backend = GazetteAuth;
    type Resource = EditorialDesk;
    type Kind = Write;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        _resource: &EditorialDesk,
    ) -> Decision {
        if user.role.can_access_desk() {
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
    type Backend = GazetteAuth;
    type Resource = EditorialDesk;
    type Kind = Write;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        _resource: &EditorialDesk,
    ) -> Decision {
        if user.role.is_editor() {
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
    type Backend = GazetteAuth;
    type Resource = Story;
    type Kind = Read;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        story: &Story,
    ) -> Decision {
        match user.role {
            UserRole::Editor => Decision::Allow,
            UserRole::Writer if story.author_id == user.id => Decision::Allow,
            _ => Decision::Deny,
        }
    }
}

/// Saving a new revision, submitting for review, or creating a preview link (author writer or editor).
#[derive(Debug, Clone, Copy)]
pub struct AuthorStory;

impl Action for AuthorStory {
    type Backend = GazetteAuth;
    type Resource = Story;
    type Kind = Write;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        story: &Story,
    ) -> Decision {
        match user.role {
            UserRole::Editor => Decision::Allow,
            UserRole::Writer if story.author_id == user.id => Decision::Allow,
            _ => Decision::Deny,
        }
    }
}

/// Editorial review actions: request changes, approve, schedule, unschedule, publish, withdraw, feature.
/// Strictly Editor-only; writers and readers receive 403 Forbidden.
#[derive(Debug, Clone, Copy)]
pub struct ReviewStory;

impl Action for ReviewStory {
    type Backend = GazetteAuth;
    type Resource = Story;
    type Kind = Write;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        _story: &Story,
    ) -> Decision {
        if user.role.is_editor() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Revoking a private preview link (creator or any editor).
#[derive(Debug, Clone, Copy)]
pub struct RevokePreview;

impl Action for RevokePreview {
    type Backend = GazetteAuth;
    type Resource = PreviewLink;
    type Kind = Write;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        preview: &PreviewLink,
    ) -> Decision {
        match user.role {
            UserRole::Editor => Decision::Allow,
            UserRole::Writer if preview.created_by == user.id => Decision::Allow,
            _ => Decision::Deny,
        }
    }
}

/// Saving/bookmarking a published story (any signed-in user).
#[derive(Debug, Clone, Copy)]
pub struct SaveStory;

impl Action for SaveStory {
    type Backend = GazetteAuth;
    type Resource = Story;
    type Kind = Write;

    fn decide(
        self,
        _user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        story: &Story,
    ) -> Decision {
        if story.live_revision_id.is_some() && story.withdrawn_at.is_none() {
            Decision::Allow
        } else {
            Decision::Hide
        }
    }
}

/// Posting a comment on a published story (any signed-in user).
#[derive(Debug, Clone, Copy)]
pub struct PostComment;

impl Action for PostComment {
    type Backend = GazetteAuth;
    type Resource = Story;
    type Kind = Write;

    fn decide(
        self,
        _user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        story: &Story,
    ) -> Decision {
        if story.live_revision_id.is_some() && story.withdrawn_at.is_none() {
            Decision::Allow
        } else {
            Decision::Hide
        }
    }
}

/// Retracting a comment: ONLY the comment's own author can retract it (not even editors).
#[derive(Debug, Clone, Copy)]
pub struct RetractComment;

impl Action for RetractComment {
    type Backend = GazetteAuth;
    type Resource = Comment;
    type Kind = Write;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        comment: &Comment,
    ) -> Decision {
        if comment.author_id == user.id {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Reporting a visible comment for editorial review (any signed-in user).
#[derive(Debug, Clone, Copy)]
pub struct ReportComment;

impl Action for ReportComment {
    type Backend = GazetteAuth;
    type Resource = Comment;
    type Kind = Write;

    fn decide(
        self,
        _user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        comment: &Comment,
    ) -> Decision {
        if comment.status == CommentStatus::Visible {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Moderating a comment (hide or dismiss report): strictly Editor-only.
#[derive(Debug, Clone, Copy)]
pub struct ModerateComment;

impl Action for ModerateComment {
    type Backend = GazetteAuth;
    type Resource = Comment;
    type Kind = Write;

    fn decide(
        self,
        user: &User,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        _comment: &Comment,
    ) -> Decision {
        if user.role.is_editor() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}
