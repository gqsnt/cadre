//! Shipping owns the carrier limit and its members as a unit.

use crate::{
    CancelShipment, Carrier, CarrierClient, CreateShippingLabel, FraudScorer, SyncShipment,
    TrackingSweep,
};
use cadre::{
    blueprint::modules::{Capped, Concurrency, High, JobOf, Low, RoutineOf, ServiceOf},
    define,
};

pub(crate) struct Shipping;

impl define::Module for Shipping {
    type Registrations = (
        ServiceOf<FraudScorer>,
        ServiceOf<CarrierClient>,
        Concurrency<Carrier, 4, (High<CreateShippingLabel>, Capped<Low<SyncShipment>, 2>)>,
        JobOf<CancelShipment>,
        RoutineOf<TrackingSweep>,
    );
}
