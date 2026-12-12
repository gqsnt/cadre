//! Audit supplies the shared sink and maintains its retention policy.

use crate::{AuditSink, PruneAuditTrail};
use cadre::{
    blueprint::modules::{RoutineOf, ServiceOf},
    define,
};

pub(crate) struct Audit;

impl define::Module for Audit {
    type Registrations = (ServiceOf<AuditSink>, RoutineOf<PruneAuditTrail>);
}
