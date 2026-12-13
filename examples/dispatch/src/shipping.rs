//! Shipping owns the carrier limit and its members as a unit.

mod carrier;
pub(crate) mod handlers;
mod jobs;
pub(crate) mod routes;

use crate::FraudScorer;
use cadre::{
    Job, Routine, Service,
    blueprint::modules::{Capped, Concurrency, High, Low},
    define,
};
use carrier::CarrierClient;
pub use jobs::{CancelShipment, CreateShippingLabel, SyncShipment};
use jobs::{Carrier, TrackingSweep};

pub(crate) struct Shipping;

impl define::Module for Shipping {
    type Registrations = (
        Service<FraudScorer>,
        Service<CarrierClient>,
        Concurrency<Carrier, 4, (High<CreateShippingLabel>, Capped<Low<SyncShipment>, 2>)>,
        Job<CancelShipment>,
        Routine<TrackingSweep>,
    );
}

#[cfg(test)]
mod composition {
    use cadre::define::Service as _;
    include!("../tests/support/composition.rs");
}

#[cfg(test)]
mod tests {
    include!("../tests/support/shipping.rs");
}
