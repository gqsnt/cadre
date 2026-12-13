//! Shipping owns the carrier limit and its members as a unit.

mod carrier;
pub(crate) mod handlers;
mod jobs;
pub(crate) mod routes;

use cadre::{Capped, Concurrency, High, Job, Low, Service};
use carrier::CarrierClient;
use jobs::Carrier;
pub(crate) use jobs::TrackingSweep;
pub use jobs::{CancelShipment, CreateShippingLabel, SyncShipment};

pub(crate) type Registrations = (
    Service<CarrierClient>,
    Concurrency<Carrier, 4, (High<CreateShippingLabel>, Capped<Low<SyncShipment>, 2>)>,
    Job<CancelShipment>,
);

#[cfg(test)]
mod composition {
    use cadre::define::Service as _;
    include!("../tests/support/composition.rs");
}

#[cfg(test)]
mod tests {
    include!("../tests/support/shipping.rs");
}
