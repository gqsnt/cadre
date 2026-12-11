//! Configured in-memory provider adapters for the Dispatch example.

use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{Arc, Mutex},
};

use cadre::{
    ConfigSection, Delivery, Error, JobCx, Result, Secret, Section, Service, WebhookVerifier,
};
use jiff::Timestamp;
use serde::Deserialize;

use crate::models::{InvoiceId, ShipmentId, TenantId};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailerConfig {
    pub from: String,
    pub api_key: Secret<String>,
}

impl ConfigSection for MailerConfig {
    const PATH: &'static str = "services.mailer";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMail {
    pub idempotency_key: String,
    pub to: String,
    pub subject: String,
    pub body: String,
}

#[derive(Clone)]
pub struct MailerService {
    config: MailerConfig,
    sent: Arc<Mutex<HashMap<String, SentMail>>>,
}

impl Service for MailerService {
    type Inputs = Section<MailerConfig>;

    fn boot(config: MailerConfig) -> Result<Self> {
        Ok(Self::new(config))
    }
}

impl MailerService {
    pub fn new(config: MailerConfig) -> Self {
        Self {
            config,
            sent: Arc::default(),
        }
    }

    pub fn config(&self) -> &MailerConfig {
        &self.config
    }

    pub async fn send_idempotent(
        &self,
        cx: &JobCx,
        delivery: &Delivery,
        to: String,
        subject: String,
        body: String,
    ) -> Result<()> {
        let key = delivery.idempotency_key();
        let message = SentMail {
            idempotency_key: key.clone(),
            to,
            subject,
            body,
        };
        let mut sent = self.sent.lock().expect("mailer state mutex");
        delivery.ensure_before_deadline(cx)?;
        sent.entry(key).or_insert(message);
        Ok(())
    }

    pub fn sent_messages(&self) -> Vec<SentMail> {
        self.sent
            .lock()
            .expect("mailer state mutex")
            .values()
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaymentsConfig {
    pub endpoint: String,
    pub api_key: Secret<String>,
    pub webhook_secret: Secret<String>,
}

impl ConfigSection for PaymentsConfig {
    const PATH: &'static str = "services.payments";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaymentOperation {
    Charge,
    Refund,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentReceipt {
    pub idempotency_key: String,
    pub operation: PaymentOperation,
    pub invoice_id: InvoiceId,
    pub amount_cents: i64,
}

#[derive(Clone)]
pub struct PaymentGateway {
    verifier: WebhookVerifier,
    config: PaymentsConfig,
    #[cfg(test)]
    on_refund: Option<Arc<dyn Fn() + Send + Sync>>,
    receipts: Arc<Mutex<HashMap<(PaymentOperation, String), PaymentReceipt>>>,
}

impl Service for PaymentGateway {
    type Inputs = Section<PaymentsConfig>;

    fn boot(config: PaymentsConfig) -> Result<Self> {
        Self::new(config)
    }
}

impl PaymentGateway {
    pub fn new(config: PaymentsConfig) -> Result<Self> {
        Ok(Self {
            verifier: WebhookVerifier::new(config.webhook_secret.expose().as_bytes().to_vec())?,
            config,
            #[cfg(test)]
            on_refund: None,
            receipts: Arc::default(),
        })
    }

    pub fn config(&self) -> &PaymentsConfig {
        &self.config
    }

    pub fn webhook_verifier(&self) -> WebhookVerifier {
        self.verifier.clone()
    }

    pub fn charge_idempotent(
        &self,
        key: &str,
        invoice_id: InvoiceId,
        amount_cents: i64,
    ) -> Result<PaymentReceipt> {
        self.record_payment(PaymentOperation::Charge, key, invoice_id, amount_cents)
    }

    pub fn refund_idempotent(
        &self,
        key: &str,
        invoice_id: InvoiceId,
        amount_cents: i64,
    ) -> Result<PaymentReceipt> {
        #[cfg(test)]
        if let Some(probe) = &self.on_refund {
            probe();
        }
        self.record_payment(PaymentOperation::Refund, key, invoice_id, amount_cents)
    }

    fn record_payment(
        &self,
        operation: PaymentOperation,
        key: &str,
        invoice_id: InvoiceId,
        amount_cents: i64,
    ) -> Result<PaymentReceipt> {
        if key.is_empty() || amount_cents <= 0 {
            return Err(Error::msg("payment requires a key and positive amount"));
        }
        let receipt = PaymentReceipt {
            idempotency_key: key.to_owned(),
            operation,
            invoice_id,
            amount_cents,
        };
        let mut receipts = self.receipts.lock().expect("payments state mutex");
        match receipts.entry((operation, key.to_owned())) {
            Entry::Occupied(prior) if prior.get() == &receipt => Ok(prior.get().clone()),
            Entry::Occupied(_) => Err(Error::msg("payment idempotency key already used")),
            Entry::Vacant(slot) => Ok(slot.insert(receipt).clone()),
        }
    }

    pub fn receipts(&self) -> Vec<PaymentReceipt> {
        self.receipts
            .lock()
            .expect("payments state mutex")
            .values()
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CarrierConfig {
    pub base_url: String,
    pub token: Secret<String>,
}

impl ConfigSection for CarrierConfig {
    const PATH: &'static str = "services.carrier";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarrierLabel {
    pub shipment_id: ShipmentId,
    pub tracking_number: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackingStatus {
    LabelCreated,
    InTransit,
    Delivered,
}

#[derive(Default)]
struct CarrierState {
    labels: HashMap<String, CarrierLabel>,
    tracking: HashMap<String, TrackingStatus>,
}

#[derive(Clone)]
pub struct CarrierClient {
    config: CarrierConfig,
    state: Arc<Mutex<CarrierState>>,
}

impl Service for CarrierClient {
    type Inputs = Section<CarrierConfig>;

    fn boot(config: CarrierConfig) -> Result<Self> {
        Ok(Self::new(config))
    }
}

impl CarrierClient {
    pub fn new(config: CarrierConfig) -> Self {
        Self {
            config,
            state: Arc::default(),
        }
    }

    pub fn config(&self) -> &CarrierConfig {
        &self.config
    }

    pub fn create_label_idempotent(
        &self,
        key: &str,
        shipment_id: ShipmentId,
    ) -> Result<CarrierLabel> {
        if key.is_empty() {
            return Err(Error::msg("carrier label requires an idempotency key"));
        }
        let mut state = self.state.lock().expect("carrier state mutex");
        if let Some(label) = state.labels.get(key) {
            if label.shipment_id != shipment_id {
                return Err(Error::msg("carrier idempotency key already used"));
            }
            return Ok(label.clone());
        }
        let label = CarrierLabel {
            shipment_id,
            tracking_number: format!("DSP-{}-{}", shipment_id, state.labels.len() + 1),
        };
        state
            .tracking
            .insert(label.tracking_number.clone(), TrackingStatus::LabelCreated);
        state.labels.insert(key.to_owned(), label.clone());
        Ok(label)
    }

    pub fn sync_tracking(&self, tracking_number: &str) -> Option<TrackingStatus> {
        self.state
            .lock()
            .expect("carrier state mutex")
            .tracking
            .get(tracking_number)
            .copied()
    }

    /// Sets the simulated provider's tracking status for a known label.
    pub fn set_tracking_status(&self, tracking_number: &str, status: TrackingStatus) -> Result<()> {
        let mut state = self.state.lock().expect("carrier state mutex");
        let current = state
            .tracking
            .get_mut(tracking_number)
            .ok_or_else(|| Error::msg("unknown tracking number"))?;
        *current = status;
        Ok(())
    }

    pub fn labels(&self) -> Vec<CarrierLabel> {
        self.state
            .lock()
            .expect("carrier state mutex")
            .labels
            .values()
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FraudConfig {
    pub max_risk_score: u32,
    pub strict_mode: bool,
}

impl ConfigSection for FraudConfig {
    const PATH: &'static str = "services.fraud";
}

#[derive(Clone)]
pub struct FraudScorer {
    config: FraudConfig,
}

impl Service for FraudScorer {
    type Inputs = Section<FraudConfig>;

    fn boot(config: FraudConfig) -> Result<Self> {
        Ok(Self::new(config))
    }
}

impl FraudScorer {
    pub fn new(config: FraudConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &FraudConfig {
        &self.config
    }

    /// Strict mode also declines requests whose risk score is unavailable.
    pub fn allows(&self, risk_score: Option<u32>) -> bool {
        risk_score.map_or(!self.config.strict_mode, |score| {
            score <= self.config.max_risk_score
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditConfig {
    pub retention_days: u32,
    pub environment: String,
}

impl ConfigSection for AuditConfig {
    const PATH: &'static str = "services.audit";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEvent {
    pub tenant_id: Option<TenantId>,
    pub action: String,
    pub detail: serde_json::Value,
    pub occurred_at: Timestamp,
    pub is_error: bool,
}

#[derive(Clone)]
pub struct AuditSink {
    config: AuditConfig,
    events: Arc<Mutex<Vec<AuditEvent>>>,
}

impl Service for AuditSink {
    type Inputs = Section<AuditConfig>;

    fn boot(config: AuditConfig) -> Result<Self> {
        Ok(Self::new(config))
    }
}

impl AuditSink {
    pub fn new(config: AuditConfig) -> Self {
        Self {
            config,
            events: Arc::default(),
        }
    }

    pub fn config(&self) -> &AuditConfig {
        &self.config
    }

    pub fn record(&self, event: AuditEvent) {
        self.events.lock().expect("audit state mutex").push(event);
    }

    pub fn events(&self) -> Vec<AuditEvent> {
        self.events.lock().expect("audit state mutex").clone()
    }

    pub fn error_count(&self) -> usize {
        self.events
            .lock()
            .expect("audit state mutex")
            .iter()
            .filter(|event| event.is_error)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Account, CriticalQueue, Invoice, InvoiceStatus, IssueRefund, Membership, Role, Tenant,
    };
    use cadre::{
        ActorId, CancellationToken, ConfigDocument, JobEnqueueOptions, jobs::ProcessOutcome,
    };

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refund_provider_runs_without_a_write_transaction() -> Result<()> {
        let config =
            ConfigDocument::from_toml_str_with_env(include_str!("../cadre.toml"), None, |_| None)?;
        let Some(pg) = crate::test_postgres::Postgres::start()? else {
            return Ok(());
        };
        let probe_db = Arc::new(std::sync::OnceLock::<toasty::Db>::new());
        let probe = probe_db.clone();
        let handle = tokio::runtime::Handle::current();
        let mut gateway = PaymentGateway::new(config.require()?)?;
        gateway.on_refund = Some(Arc::new(move || {
            // Any still-open transaction that read invoices would conflict with this lock.
            tokio::task::block_in_place(|| {
                handle.block_on(async {
                    let mut db = probe.get().unwrap().clone();
                    let mut tx = db.transaction().await.unwrap();
                    toasty::sql::statement("LOCK TABLE invoices IN ACCESS EXCLUSIVE MODE NOWAIT")
                        .exec(&mut tx)
                        .await
                        .expect("refund provider blocked by an invoice transaction");
                    tx.rollback().await.unwrap();
                })
            });
        }));
        let app = crate::app()
            .test()
            .config_document(config)
            .postgres(&pg.url)
            .replace(gateway.clone())
            .open()
            .await?;
        probe_db.set(app.db().db()).ok().unwrap();
        let mut db = app.db();
        let mut tx = db.begin().await?;
        let tenant = Tenant::create().name("test").exec(&mut tx).await?;
        let owner = Account::create()
            .name("owner")
            .email("owner@test")
            .password_hash("test")
            .exec(&mut tx)
            .await?;
        Membership::create()
            .tenant_id(tenant.id)
            .account_id(owner.id)
            .role(Role::Owner)
            .exec(&mut tx)
            .await?;
        let invoice = Invoice::create()
            .tenant_id(tenant.id)
            .reference("refund")
            .status(InvoiceStatus::Paid)
            .total_cents(100)
            .created_at(tx.now_utc())
            .exec(&mut tx)
            .await?;
        let id = app
            .jobs()
            .jobs_for::<crate::DispatchWork>()?
            .enqueue_in(
                &mut tx,
                IssueRefund {
                    tenant_id: Some(tenant.id),
                    invoice_id: invoice.id,
                },
                JobEnqueueOptions::default().delegated(ActorId::from_display(owner.id)),
            )
            .await?;
        tx.commit().await?;
        let result = app
            .worker_pool_for::<CriticalQueue>()
            .unwrap()
            .process_one(CancellationToken::new())
            .await?;
        assert_eq!(result, ProcessOutcome::Acked { id });
        assert_eq!(gateway.receipts().len(), 1);
        Ok(())
    }
}
