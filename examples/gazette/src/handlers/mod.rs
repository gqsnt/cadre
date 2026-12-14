//! Modular HTTP handlers and validated form/query DTOs for Gazette.

pub mod auth;
pub mod desk;
pub mod public;
pub mod reader;

use cadre::prelude::*;
use garde::Validate;
use http::header;
use serde::{Deserialize, Serialize};
use topcoat::router::request::headers;

use crate::{auth::GazetteAuth, jobs::EditorialService, views::Viewer};

/// Extracts the signed-in viewer (if any) plus their session CSRF token on `Guard::Session` routes.
pub fn try_viewer(cx: &Cx, auth: &Auth<GazetteAuth>) -> Result<Option<Viewer>> {
    match auth.try_identity(cx)? {
        Some(identity) => Ok(Some(Viewer {
            user: identity.user().clone(),
            csrf_token: identity.csrf_token()?.to_owned(),
        })),
        None => Ok(None),
    }
}

/// Extracts the required signed-in viewer on `Access::Authenticated` routes.
pub fn require_viewer(cx: &Cx, auth: &Auth<GazetteAuth>) -> Result<Viewer> {
    let identity = auth.identity(cx)?;
    Ok(Viewer {
        user: identity.user().clone(),
        csrf_token: identity.csrf_token()?.to_owned(),
    })
}

/// Builds a stable absolute canonical URL from the configured public origin and a typed `RouteUrl<Get>`.
#[must_use]
pub fn canonical_url(cx: &Cx, editorial: &EditorialService, url: &RouteUrl<Get>) -> String {
    let origin = cadre::data::public_origin(cx)
        .map(|o| o.as_str().trim_end_matches('/').to_owned())
        .unwrap_or_else(|| editorial.public_origin().to_owned());
    format!("{origin}{}", url.as_str())
}

/// Truncated User-Agent string stored in session metadata.
pub fn request_user_agent(cx: &Cx) -> String {
    headers(cx)
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
        .chars()
        .take(200)
        .collect()
}

// --- Shared validated form & query DTOs ---

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SignupForm {
    #[garde(length(min = 2, max = 120))]
    pub name: String,
    #[garde(email)]
    pub email: String,
    #[garde(length(min = 8, max = 200))]
    pub password: String,
    #[serde(default)]
    #[garde(length(max = 500))]
    pub bio: String,
}

flash_fields!(SignupForm {
    name => NAME,
    email => EMAIL,
    bio => BIO,
} skip {
    password,
});

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct LoginForm {
    #[garde(email)]
    pub email: String,
    #[garde(length(min = 1, max = 200))]
    pub password: String,
    #[serde(default)]
    #[garde(skip)]
    pub remember_me: bool,
    #[serde(default)]
    #[garde(skip)]
    pub next: Option<String>,
}

flash_fields!(LoginForm {
    email => EMAIL,
} skip {
    password,
    remember_me,
    next,
});

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct NewsletterSubscribeForm {
    #[garde(email)]
    pub email: String,
}

flash_fields!(NewsletterSubscribeForm {
    email => EMAIL,
});

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct EmptyConfirmForm {}

#[derive(Debug, Default, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct SearchQuery {
    #[serde(default)]
    #[garde(length(max = 120))]
    pub q: String,
    #[serde(default)]
    #[garde(length(max = 80))]
    pub topic: String,
    #[serde(default = "default_page")]
    #[garde(range(min = 1, max = 500))]
    pub page: usize,
}

fn default_page() -> usize {
    1
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CommentForm {
    #[garde(length(min = 2, max = 2000))]
    pub body: String,
}

flash_fields!(CommentForm {
    body => BODY,
});

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ReportCommentForm {
    #[garde(length(min = 3, max = 300))]
    pub reason: String,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ModerateCommentForm {
    #[garde(length(min = 1, max = 32))]
    pub decision: String,
    #[serde(default)]
    #[garde(length(max = 300))]
    pub note: String,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct StoryCreateForm {
    #[garde(length(min = 3, max = 180))]
    pub title: String,
    #[serde(default)]
    #[garde(length(max = 80))]
    pub slug: String,
    #[garde(length(min = 10, max = 500))]
    pub summary: String,
    #[serde(default)]
    #[garde(length(max = 240))]
    pub topics_csv: String,
    #[serde(default)]
    #[garde(length(max = 40))]
    pub cover_motif: String,
    #[garde(length(min = 20, max = 40000))]
    pub sections_text: String,
}

flash_fields!(StoryCreateForm {
    title => TITLE,
    slug => SLUG,
    summary => SUMMARY,
    topics_csv => TOPICS_CSV,
    cover_motif => COVER_MOTIF,
    sections_text => SECTIONS_TEXT,
});

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct StoryEditForm {
    #[garde(range(min = 1))]
    pub expected_version: i64,
    #[garde(length(min = 3, max = 180))]
    pub title: String,
    #[garde(length(min = 10, max = 500))]
    pub summary: String,
    #[serde(default)]
    #[garde(length(max = 240))]
    pub topics_csv: String,
    #[serde(default)]
    #[garde(length(max = 40))]
    pub cover_motif: String,
    #[garde(length(min = 20, max = 40000))]
    pub sections_text: String,
    #[serde(default)]
    #[garde(length(max = 300))]
    pub edit_note: String,
}

flash_fields!(StoryEditForm {
    title => TITLE,
    summary => SUMMARY,
    topics_csv => TOPICS_CSV,
    cover_motif => COVER_MOTIF,
    sections_text => SECTIONS_TEXT,
    edit_note => EDIT_NOTE,
} skip {
    expected_version,
});

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RevisionActionForm {
    #[garde(range(min = 1))]
    pub expected_version: i64,
    #[garde(range(min = 1))]
    pub revision_id: i64,
    #[serde(default)]
    #[garde(length(max = 500))]
    pub note: String,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RequestChangesForm {
    #[garde(range(min = 1))]
    pub expected_version: i64,
    #[garde(range(min = 1))]
    pub revision_id: i64,
    #[garde(length(min = 5, max = 1000))]
    pub feedback: String,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ScheduleStoryForm {
    #[garde(range(min = 1))]
    pub expected_version: i64,
    #[garde(range(min = 1))]
    pub revision_id: i64,
    #[garde(length(min = 10, max = 32))]
    pub scheduled_local: String,
    #[garde(length(min = 3, max = 64))]
    pub timezone: String,
    #[serde(default)]
    #[garde(length(max = 300))]
    pub note: String,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct StoryVersionForm {
    #[garde(range(min = 1))]
    pub expected_version: i64,
    #[serde(default)]
    #[garde(length(max = 300))]
    pub note: String,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CreatePreviewForm {
    #[garde(range(min = 1))]
    pub revision_id: i64,
}

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CollectionCreateForm {
    #[garde(length(min = 2, max = 120))]
    pub title: String,
    #[serde(default)]
    #[garde(length(max = 80))]
    pub slug: String,
    #[garde(length(min = 5, max = 500))]
    pub description: String,
    #[serde(default)]
    #[garde(skip)]
    pub is_featured: bool,
}

flash_fields!(CollectionCreateForm {
    title => TITLE,
    slug => SLUG,
    description => DESCRIPTION,
} skip {
    is_featured,
});

#[derive(Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CollectionAddItemForm {
    #[garde(range(min = 1))]
    pub story_id: i64,
    #[serde(default = "default_position")]
    #[garde(range(min = 1, max = 1000))]
    pub position: i64,
}

fn default_position() -> i64 {
    1
}
