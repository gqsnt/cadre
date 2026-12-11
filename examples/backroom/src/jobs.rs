//! Backroom outbox jobs, idempotent mail delivery, and delegated worker authorization.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use cadre::{JobError, Secret, Section, Service, prelude::*};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};

use crate::{
    BrandService,
    auth::ArchiveOrderAction,
    models::{Order, OrderId, OrderStatus, OrgId, Refund, RefundId, User, UserId},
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

impl Service for MailProvider {
    type Inputs = Section<MailConfig>;

    fn boot(config: MailConfig) -> Result<Self> {
        Ok(Self::from_config(config))
    }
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

    fn needs(needs: &mut cadre::JobNeeds) {
        needs.service::<MailProvider>();
    }

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        let mut db = cx.db();
        let Some(refund) = Refund::filter(Refund::fields().id().eq(self.refund_id))
            .first()
            .exec(&mut db)
            .await?
        else {
            return Err(JobError::dead_letter("refund_not_found").into());
        };
        let Some(order) = Order::filter(Order::fields().org_id().eq(refund.org_id))
            .filter(Order::fields().id().eq(refund.order_id))
            .first()
            .exec(&mut db)
            .await?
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

    fn needs(needs: &mut cadre::JobNeeds) {
        needs.service::<BrandService>().service::<MailProvider>();
    }

    async fn run(self, cx: &JobCx, delivery: Delivery) -> Result<()> {
        let mut db = cx.db();
        let Some(user) = User::filter(User::fields().id().eq(self.user_id))
            .first()
            .exec(&mut db)
            .await?
        else {
            return Err(JobError::dead_letter("user_not_found").into());
        };
        let branding = cx.service::<BrandService>()?;
        let mail = cx.service::<MailProvider>()?;
        mail.send_idempotent(
            cx,
            &delivery,
            format!("Welcome to {}, {}!", branding.company_name(), user.name),
            format!(
                "Your organization #{} is ready. For help, contact {}.",
                self.org_id,
                branding.support_email()
            ),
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

    fn needs(needs: &mut cadre::JobNeeds) {
        needs.delegated_auth();
    }

    async fn run(self, cx: &JobCx, _delivery: Delivery) -> Result<()> {
        let mut db = cx.db();
        let order = Order::filter(Order::fields().org_id().eq(self.org_id))
            .filter(Order::fields().id().eq(self.order_id))
            .first()
            .exec(&mut db)
            .await?
            .ok_or_else(|| JobError::dead_letter("order_not_found"))?;
        let proof = cx.authorize_action(ArchiveOrderAction, &order).await?;

        let mut tx = db.begin().await?;
        let next_version = order
            .version
            .checked_add(1)
            .ok_or_else(|| JobError::dead_letter("order_version_overflow"))?;
        // Check the order snapshot and the actor's current role in the same statement.
        cadre::sql(
            &proof,
            "UPDATE orders SET status = {1}, version = {2}
             WHERE org_id = {tenant} AND id = {3} AND version = {4} AND status = {5}
               AND EXISTS (
                   SELECT 1 FROM memberships JOIN users ON users.id = memberships.user_id
                   WHERE memberships.org_id = {tenant} AND memberships.user_id = {6}
                     AND memberships.role = 'admin'
               )",
        )
        .bind(OrderStatus::Archived.label())
        .bind(next_version)
        .bind(order.id.as_i64()?)
        .bind(order.version)
        .bind(order.status.label())
        .bind(proof.user().id.as_i64()?)
        .exec_one_or(&mut tx, || {
            JobError::retryable("order_or_authority_changed")
        })
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
