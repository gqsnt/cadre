//! Backroom outbox jobs, idempotent mail delivery, and delegated worker authorization.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use cadre::{JobError, Secret, prelude::*};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};

use crate::{
    BrandService,
    auth::{ArchiveOrderAction, BackroomAuth},
    models::{Order, OrderId, OrderStatus, OrgId, Refund, RefundId, User, UserId},
};

/// Settings for the outbound mail service.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailConfig {
    pub from: String,
    pub api_key: Secret<String>,
}

impl define::Config for MailConfig {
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
    sender: Option<String>,
    sent_by_key: Arc<Mutex<HashMap<String, SentMail>>>,
    dispatch_attempts: Arc<Mutex<usize>>,
}

impl define::Service for MailProvider {
    type Inputs = Config<MailConfig>;

    fn boot(config: Self::Inputs) -> Result<Self> {
        Ok(Self {
            sender: Some(config.into_inner().from),
            ..Self::default()
        })
    }
}

impl MailProvider {
    /// The unconfigured test fake has no sender.
    #[must_use]
    pub fn sender(&self) -> Option<&str> {
        self.sender.as_deref()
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

/// Concurrency limit shared by outbound email jobs.
pub struct Mailer;

impl define::Limit for Mailer {
    const NAME: &'static str = "mailer";
}

/// Typed transactional outbox job enqueued atomically with every committed refund.
///
/// `MAX_AGE = 23h` stays strictly inside a 24-hour provider `Idempotency-Key` retention window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotifyRefund {
    pub refund_id: RefundId,
}

impl define::Job for NotifyRefund {
    type Inputs = Service<MailProvider>;
    const NAME: &'static str = "backroom.notify_refund";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(23));

    async fn run(self, cx: &JobCx, delivery: Delivery, mail: Self::Inputs) -> Result<()> {
        let mut db = cx.db();
        let Some(refund) = Refund::filter(Refund::fields().id().eq(self.refund_id))
            .first()
            .exec(&mut db)
            .await?
        else {
            return Err(JobError::dead_letter("refund_not_found").into());
        };
        let Some(order) = Order::in_tenant(refund.org_id, refund.order_id)
            .first()
            .exec(&mut db)
            .await?
        else {
            return Err(JobError::dead_letter("order_not_found").into());
        };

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

impl define::Job for SendWelcomeEmail {
    type Inputs = (Service<BrandService>, Service<MailProvider>);
    const NAME: &'static str = "backroom.send_welcome_email";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 5;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(48));

    async fn run(
        self,
        cx: &JobCx,
        delivery: Delivery,
        (branding, mail): Self::Inputs,
    ) -> Result<()> {
        let mut db = cx.db();
        let Some(user) = User::filter(User::fields().id().eq(self.user_id))
            .first()
            .exec(&mut db)
            .await?
        else {
            return Err(JobError::dead_letter("user_not_found").into());
        };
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

impl define::Job for ArchiveOrder {
    type Inputs = Delegated<BackroomAuth>;
    const NAME: &'static str = "backroom.archive_order";
    const VERSION: u32 = 1;
    const MAX_ATTEMPTS: u32 = 3;

    async fn run(
        self,
        cx: &JobCx,
        _delivery: Delivery,
        auth: DelegatedFor<BackroomAuth>,
    ) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let order = Order::in_tenant(self.org_id, self.order_id)
            .first()
            .exec(&mut tx)
            .await?
            .ok_or_else(|| JobError::dead_letter("order_not_found"))?;
        auth.authorize_action_in(&mut tx, ArchiveOrderAction, &order)
            .await?;
        let next_version = order
            .version
            .checked_add(1)
            .ok_or_else(|| JobError::dead_letter("order_version_overflow"))?;
        let fields = Order::fields();
        let update = Order::filter(fields.org_id().eq(order.org_id))
            .filter(fields.id().eq(order.id))
            .filter(fields.version().eq(order.version))
            .filter(fields.status().eq(order.status))
            .update()
            .status(OrderStatus::Archived)
            .version(next_version);
        if !cadre::update_one(&mut tx, update).await? {
            return Err(JobError::retryable("order_or_authority_changed").into());
        }
        tx.commit().await?;
        Ok(())
    }
}
