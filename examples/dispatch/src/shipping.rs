//! Shipping owns the carrier limit and its members as a unit.

macro_rules! install {
    ($app:expr) => {
        ($app).domain("Shipping", |app| {
            app.service::<$crate::CarrierClient>()
                .concurrency::<$crate::Carrier>(4, |group| {
                    group
                        .job::<$crate::CreateShippingLabel>(::cadre::Priority::High)
                        .job::<$crate::SyncShipment>(::cadre::Priority::Low)
                        .max_concurrent(2)
                })
                .job::<$crate::CancelShipment>()
                .routine::<$crate::TrackingSweep>()
        })
    };
}

pub(crate) use install;
