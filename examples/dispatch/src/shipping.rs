//! Shipping owns the carrier limit and its members as a unit.

use crate::{
    CancelShipment, Carrier, CarrierClient, CreateShippingLabel, FraudScorer, SyncShipment,
    TrackingSweep,
};
use cadre::{
    Job, Routine, Service,
    blueprint::modules::{Capped, Concurrency, High, Low},
    define,
};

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
