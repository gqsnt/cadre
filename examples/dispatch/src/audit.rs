//! Audit supplies the shared sink and maintains its retention policy.

use crate::{AuditSink, PruneAuditTrail};
use cadre::blueprint::modules::{Module, RoutineOf, ServiceOf};

pub(crate) struct Audit;

impl Module for Audit {
    type Registrations = (ServiceOf<AuditSink>, RoutineOf<PruneAuditTrail>);
}
