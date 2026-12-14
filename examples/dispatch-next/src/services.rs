//! HTTP verifier keys and non-durable diagnostics. Business events live in PostgreSQL.
use crate::TenantId;
use cadre::{Config, Result, Secret, WebhookVerifier, define};
use jiff::Timestamp;
use serde::Deserialize;
use std::sync::{Arc, Mutex};

#[derive(Deserialize)]
pub struct Keys {
    payments_secret: Secret<String>,
    carrier_secret: Secret<String>,
}
impl define::Config for Keys {
    const PATH: &'static str = "services.provider";
}
#[derive(Clone)]
pub struct Provider {
    payments: WebhookVerifier,
    carrier: WebhookVerifier,
}
impl define::Service for Provider {
    type Inputs = Config<Keys>;
    fn boot(Config(keys): Self::Inputs) -> Result<Self> {
        Ok(Self {
            payments: WebhookVerifier::new(keys.payments_secret.into_inner().into_bytes())?,
            carrier: WebhookVerifier::new(keys.carrier_secret.into_inner().into_bytes())?,
        })
    }
}
impl Provider {
    pub fn payments(&self) -> WebhookVerifier {
        self.payments.clone()
    }
    pub fn carrier(&self) -> WebhookVerifier {
        self.carrier.clone()
    }
}
#[derive(Debug, Clone, Deserialize)]
pub struct FraudConfig {
    pub max_risk_score: u32,
    pub strict_mode: bool,
}

impl define::Config for FraudConfig {
    const PATH: &'static str = "services.fraud";
}

#[derive(Clone)]
pub struct FraudScorer {
    max_risk_score: u32,
    strict_mode: bool,
}

impl define::Service for FraudScorer {
    type Inputs = Config<FraudConfig>;

    fn boot(config: Self::Inputs) -> Result<Self> {
        Ok(Self {
            max_risk_score: config.max_risk_score,
            strict_mode: config.strict_mode,
        })
    }
}

impl FraudScorer {
    /// Strict mode also declines requests whose risk score is unavailable.
    pub fn allows(&self, risk_score: Option<u32>) -> bool {
        risk_score.map_or(!self.strict_mode, |score| score <= self.max_risk_score)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditConfig {
    pub retention_days: u32,
    pub environment: String,
}

impl define::Config for AuditConfig {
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
    retention_days: u32,
    environment: String,
    events: Arc<Mutex<Vec<AuditEvent>>>,
}

impl define::Service for AuditSink {
    type Inputs = Config<AuditConfig>;

    fn boot(Config(config): Self::Inputs) -> Result<Self> {
        Ok(Self {
            retention_days: config.retention_days,
            environment: config.environment,
            events: Arc::default(),
        })
    }
}

impl AuditSink {
    pub fn retention_days(&self) -> u32 {
        self.retention_days
    }

    pub fn environment(&self) -> &str {
        &self.environment
    }

    pub fn record(&self, event: AuditEvent) {
        let mut events = self.events.lock().expect("audit state mutex");
        if events.len() >= 1024 {
            events.drain(..512);
        }
        events.push(event);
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
