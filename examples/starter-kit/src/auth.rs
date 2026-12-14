//! Managed authentication loader, session metadata, and account authorization actions.

use cadre::{Action, CredentialGrant, Decision, IdentityLoader, Read, Resource, Result, Write};
use serde::{Deserialize, Serialize};
use toasty::Executor;

use crate::models::{Account, AccountId, InertTenantId, OwnedSession};

pub const SESSION_COOKIE_BASE: &str = "starter_kit_session";
pub type StarterAuth = cadre::ManagedAuth<StarterIdentity>;

/// Metadata stored alongside each managed session row for listing and revoking sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub user_agent: String,
    pub device_label: String,
}

impl SessionMeta {
    #[must_use]
    pub fn from_user_agent(raw: Option<&str>) -> Self {
        let user_agent: String = raw
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown client")
            .chars()
            .take(200)
            .collect();
        let device_label = derive_device_label(&user_agent);
        Self {
            user_agent,
            device_label,
        }
    }
}

/// Derives a concise, human-readable browser/platform label from a `User-Agent` header.
#[must_use]
pub fn derive_device_label(ua: &str) -> String {
    let lower = ua.to_ascii_lowercase();
    let browser = if lower.contains("edg/") || lower.contains("edge/") {
        Some("Edge")
    } else if lower.contains("firefox/") {
        Some("Firefox")
    } else if lower.contains("chrome/") || lower.contains("chromium/") {
        Some("Chrome")
    } else if lower.contains("safari/") && !lower.contains("chrome/") {
        Some("Safari")
    } else if lower.contains("curl/") {
        Some("curl")
    } else {
        None
    };

    let os = if lower.contains("iphone") || lower.contains("ipad") || lower.contains("ios") {
        Some("iOS")
    } else if lower.contains("android") {
        Some("Android")
    } else if lower.contains("mac os x") || lower.contains("macintosh") {
        Some("macOS")
    } else if lower.contains("windows") {
        Some("Windows")
    } else if lower.contains("linux") {
        Some("Linux")
    } else {
        None
    };

    match (browser, os) {
        (Some(b), Some(o)) => format!("{b} on {o}"),
        (Some(b), None) => b.to_owned(),
        (None, Some(o)) => format!("Browser on {o}"),
        (None, None) => {
            let trimmed = ua.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown client") {
                "Web browser".to_owned()
            } else {
                trimmed.chars().take(48).collect()
            }
        }
    }
}

/// Single-site identity loader: no organizations, inert tenant ID, unit membership/grant.
#[derive(Clone, Default)]
pub struct StarterIdentity;

impl IdentityLoader for StarterIdentity {
    type User = Account;
    type TenantId = InertTenantId;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = SessionMeta;

    fn is_active(&self, user: &Account) -> bool {
        user.is_active()
    }

    async fn load_user(&self, exec: &mut dyn Executor, id: AccountId) -> Result<Option<Account>> {
        let account = Account::filter(Account::fields().id().eq(id))
            .first()
            .exec(exec)
            .await?;
        Ok(account)
    }

    async fn load_membership(
        &self,
        _exec: &mut dyn Executor,
        _tenant_id: &InertTenantId,
        _user: &Account,
    ) -> Result<Option<()>> {
        Ok(None)
    }
}

impl Resource for Account {
    type TenantId = InertTenantId;

    fn tenant_id(&self) -> Option<&InertTenantId> {
        None
    }
}

impl Resource for OwnedSession {
    type TenantId = InertTenantId;

    fn tenant_id(&self) -> Option<&InertTenantId> {
        None
    }
}

/// Write permission to mutate the signed-in user's own active account.
#[derive(Debug, Clone, Copy)]
pub struct ManageOwnAccount;

impl Action for ManageOwnAccount {
    type Backend = StarterAuth;
    type Resource = Account;
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        target: &Account,
    ) -> Decision {
        if user.is_active() && target.is_active() && user.id == target.id {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Read permission for the verified-only dashboard.
#[derive(Debug, Clone, Copy)]
pub struct AccessVerifiedDashboard;

impl Action for AccessVerifiedDashboard {
    type Backend = StarterAuth;
    type Resource = Account;
    type Kind = Read;

    fn decide(
        self,
        user: &Account,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        target: &Account,
    ) -> Decision {
        if user.is_active() && target.is_active() && user.id == target.id && target.is_verified() {
            Decision::Allow
        } else {
            Decision::Deny
        }
    }
}

/// Write permission to revoke a session row owned by the signed-in account.
///
/// Foreign sessions return `Decision::Hide` (`404 Not Found`) so session IDs cannot be enumerated
/// across accounts.
#[derive(Debug, Clone, Copy)]
pub struct RevokeSessionAction;

impl Action for RevokeSessionAction {
    type Backend = StarterAuth;
    type Resource = OwnedSession;
    type Kind = Write;

    fn decide(
        self,
        user: &Account,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        target: &OwnedSession,
    ) -> Decision {
        if !user.is_active() {
            return Decision::Deny;
        }
        if target.session.user_id == user.id.to_string() {
            Decision::Allow
        } else {
            Decision::Hide
        }
    }
}
