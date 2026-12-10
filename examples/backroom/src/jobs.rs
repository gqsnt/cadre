//! Backroom outbox jobs, idempotent mail delivery, and delegated worker authorization.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use cadre::{ActorId, DelegatedAuthBackend, JobError, Secret, jobs::DelegatedGrant, prelude::*};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};

use crate::{
    auth::{ArchiveOrderAction, BackroomAuth},
    models::{Membership, Order, OrderId, OrderStatus, OrgId, Refund, RefundId, User, UserId},
};

/// Settings for the outbound mail service.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailConfig {
    pub from: String,
    pub api_key: Secret<String>,
}

impl ConfigSection for MailConfig {
    const PATH: &'static str = "services.mail";
}

/// Recorded idempotent outbound mail dispatch (deduplicated by `delivery.idempotency_key()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMail {
    pub idempotency_key: String,
    pub subject: String,
    pub body: String,
}

/// Injectable idempotent mail provider adapter enforcing the K24 pre-send deadline guard
/// (`delivery.ensure_before_deadline(cx)?`) at the exact dispatch boundary.
#[derive(Clone, Default)]
pub struct MailProvider {
    config: Option<MailConfig>,
    sent_by_key: Arc<Mutex<HashMap<String, SentMail>>>,
    dispatch_attempts: Arc<Mutex<usize>>,
}

impl MailProvider {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn from_config(config: MailConfig) -> Self {
        Self {
            config: Some(config),
            ..Self::default()
        }
    }

    /// Returns the settings supplied when the mail adapter was configured.
    #[must_use]
    pub fn config(&self) -> Option<&MailConfig> {
        self.config.as_ref()
    }

    /// Dispatches `subject`/`body` idempotently using `delivery.idempotency_key()`.
    ///
    /// Runs `delivery.ensure_before_deadline(cx)?` immediately before the irreversible external
    /// effect so an attempt crossing `deadline_utc` dead-letters with zero sends.
    pub async fn send_idempotent(
        &self,
        cx: &JobCx,
        delivery: &Delivery,
        subject: String,
        body: String,
    ) -> Result<()> {
        // Final pre-send deadline check right at the provider boundary (K24):
        delivery.ensure_before_deadline(cx)?;

        let key = delivery.idempotency_key();
        *self.dispatch_attempts.lock().expect("mail attempts mutex") += 1;
        let mut sent = self.sent_by_key.lock().expect("mail sent mutex");
        sent.entry(key.clone()).or_insert(SentMail {
            idempotency_key: key,
            subject,
            body,
        });
        Ok(())
    }

    /// Returns all unique deduplicated messages sent through this provider.
    #[must_use]
    pub fn sent_messages(&self) -> Vec<SentMail> {
        self.sent_by_key
            .lock()
            .expect("mail sent mutex")
            .values()
            .cloned()
            .collect()
    }

    /// Returns total calls that reached the provider dispatch boundary (including idempotent replays).
    #[must_use]
    pub fn dispatch_attempts(&self) -> usize {
        *self.dispatch_attempts.lock().expect("mail attempts mutex")
    }
}

/// Outbound email jobs run on their own workers.
pub struct MailQueue;

impl Queue for MailQueue {
    type Db = PrimaryDb;

    const NAME: &'static str = "mail";
}

/// Typed transactional outbox job enqueued atomically with every committed refund.
///
/// `MAX_AGE = 23h` stays strictly inside a 24-hour provider `Idempotency-Key` retention window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotifyRefund {
    pub refund_id: RefundId,
}

impl Job for NotifyRefund {
    type Queue = MailQueue;
    const NAME: &'static str = "backroom.notify_refund";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        let mut db = cx.db();
        let Some(refund) = Refund::filter(Refund::fields().id().eq(self.refund_id))
            .exec(&mut db)
            .await?
            .into_iter()
            .next()
        else {
            return Err(JobError::dead_letter("refund_not_found").into());
        };
        let Some(order) = Order::filter(Order::fields().org_id().eq(refund.org_id))
            .filter(Order::fields().id().eq(refund.order_id))
            .exec(&mut db)
            .await?
            .into_iter()
            .next()
        else {
            return Err(JobError::dead_letter("order_not_found").into());
        };

        let mail = cx.service::<MailProvider>()?;
        mail.send_idempotent(
            cx,
            &delivery,
            format!("Refund recorded for {}", order.reference),
            format!(
                "Refunded {} cents for order {} (reason: {})",
                refund.amount_cents, order.reference, refund.reason
            ),
        )
        .await
    }
}

/// Typed transactional outbox job enqueued atomically on signup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SendWelcomeEmail {
    pub user_id: UserId,
    pub org_id: OrgId,
}

impl Job for SendWelcomeEmail {
    type Queue = MailQueue;
    const NAME: &'static str = "backroom.send_welcome_email";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(48));

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        let mut db = cx.db();
        let Some(user) = User::filter(User::fields().id().eq(self.user_id))
            .exec(&mut db)
            .await?
            .into_iter()
            .next()
        else {
            return Err(JobError::dead_letter("user_not_found").into());
        };
        let mail = cx.service::<MailProvider>()?;
        mail.send_idempotent(
            cx,
            &delivery,
            format!("Welcome to Backroom, {}!", user.name),
            format!("Your organization #{} is ready.", self.org_id),
        )
        .await
    }
}

/// Archives an order under the live authority of the delegated actor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArchiveOrder {
    pub org_id: OrgId,
    pub order_id: OrderId,
}

impl Job for ArchiveOrder {
    type Queue = DefaultQueue;
    const NAME: &'static str = "backroom.archive_order";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 3;

    async fn run(self, cx: &JobCx, _delivery: Delivery) -> Result<()> {
        let mut db = cx.db();
        let order = Order::filter(Order::fields().org_id().eq(self.org_id))
            .filter(Order::fields().id().eq(self.order_id))
            .exec(&mut db)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| JobError::dead_letter("order_not_found"))?;
        let proof = cx
            .authorize_delegated::<BackroomAuth, Order, ArchiveOrderAction>(
                ArchiveOrderAction,
                &order,
            )
            .await?;

        let mut tx = cx.begin_immediate(&mut db).await?;
        // Check the order version and live role again at the write boundary.
        let next_version = order
            .version
            .checked_add(1)
            .ok_or_else(|| JobError::dead_letter("order_version_overflow"))?;
        let changed = toasty::sql::statement(
            "UPDATE orders SET status = ?1, version = ?2
             WHERE org_id = ?3 AND id = ?4 AND version = ?5 AND status = ?6
               AND EXISTS (
                   SELECT 1 FROM memberships JOIN users ON users.id = memberships.user_id
                   WHERE memberships.org_id = ?3 AND memberships.user_id = ?7
                     AND memberships.role = 'admin'
               )",
        )
        .bind(OrderStatus::Archived.label())
        .bind(next_version)
        .bind(order.org_id.as_i64()?)
        .bind(order.id.as_i64()?)
        .bind(order.version)
        .bind(order.status.label())
        .bind(proof.user().id.as_i64()?)
        .exec(&mut tx)
        .await?;
        if changed != 1 {
            return Err(JobError::retryable("order_or_authority_changed").into());
        }
        tx.commit().await?;
        Ok(())
    }
}

/// Toasty-backed [`DelegatedAuthBackend`] reloading fresh user + org membership grants for
/// `JobAuthKind::Delegated` background jobs in Backroom.
#[derive(Clone)]
pub struct BackroomDelegatedAuth {
    db: toasty::Db,
}

impl BackroomDelegatedAuth {
    #[must_use]
    pub fn new(db: toasty::Db) -> Self {
        Self { db }
    }
}

impl DelegatedAuthBackend<BackroomAuth> for BackroomDelegatedAuth {
    async fn load_delegated_actor(
        &self,
        actor_id: &ActorId,
    ) -> Result<Option<DelegatedGrant<BackroomAuth>>> {
        let Ok(raw_id) = actor_id.as_str().parse::<u64>() else {
            return Ok(None);
        };
        let mut db = self.db.clone();
        let user = User::filter(User::fields().id().eq(UserId(raw_id)))
            .exec(&mut db)
            .await?
            .into_iter()
            .next();
        Ok(user.map(|u| DelegatedGrant {
            user: u,
            grant: None,
        }))
    }

    async fn load_delegated_membership(
        &self,
        tenant_id: &OrgId,
        user: &User,
    ) -> Result<Option<Membership>> {
        let mut db = self.db.clone();
        let rows = Membership::filter(Membership::fields().org_id().eq(*tenant_id))
            .filter(Membership::fields().user_id().eq(user.id))
            .exec(&mut db)
            .await?;
        Ok(rows.into_iter().next())
    }
}
