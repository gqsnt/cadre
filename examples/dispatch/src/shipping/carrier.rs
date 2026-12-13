use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use cadre::{Config, Error, Result, Secret, define};
use serde::Deserialize;

use crate::ShipmentId;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CarrierConfig {
    #[serde(rename = "base_url")]
    _base_url: String,
    #[serde(rename = "token")]
    _token: Secret<String>,
}

impl define::Config for CarrierConfig {
    const PATH: &'static str = "services.carrier";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CarrierLabel {
    shipment_id: ShipmentId,
    pub(super) tracking_number: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TrackingStatus {
    LabelCreated,
    #[cfg(test)]
    InTransit,
    #[cfg(test)]
    Delivered,
}

#[derive(Default)]
struct CarrierState {
    labels: HashMap<String, CarrierLabel>,
    tracking: HashMap<String, TrackingStatus>,
}

#[derive(Clone)]
pub struct CarrierClient {
    state: Arc<Mutex<CarrierState>>,
}

impl define::Service for CarrierClient {
    type Inputs = Config<CarrierConfig>;

    fn boot(_: Self::Inputs) -> Result<Self> {
        Ok(Self {
            state: Arc::default(),
        })
    }
}

impl CarrierClient {
    pub(super) fn create_label_idempotent(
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

    pub(super) fn sync_tracking(&self, tracking_number: &str) -> Option<TrackingStatus> {
        self.state
            .lock()
            .expect("carrier state mutex")
            .tracking
            .get(tracking_number)
            .copied()
    }

    #[cfg(test)]
    /// Sets the simulated provider's tracking status for a known label.
    pub(super) fn set_tracking_status(
        &self,
        tracking_number: &str,
        status: TrackingStatus,
    ) -> Result<()> {
        let mut state = self.state.lock().expect("carrier state mutex");
        let current = state
            .tracking
            .get_mut(tracking_number)
            .ok_or_else(|| Error::msg("unknown tracking number"))?;
        *current = status;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn labels(&self) -> Vec<CarrierLabel> {
        self.state
            .lock()
            .expect("carrier state mutex")
            .labels
            .values()
            .cloned()
            .collect()
    }
}
