//! Audit supplies the shared sink and maintains its retention policy.

macro_rules! install {
    ($app:expr) => {
        ($app).domain("Audit", |app| {
            app.service::<$crate::AuditSink>()
                .routine::<$crate::PruneAuditTrail>()
        })
    };
}

pub(crate) use install;
