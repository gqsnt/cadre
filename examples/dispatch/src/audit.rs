//! Audit supplies the shared sink and maintains its retention policy.

use crate::{AuditSink, PruneAuditTrail};
use cadre::{Routine, Service, define};

pub(crate) struct Audit;

impl define::Module for Audit {
    type Registrations = (Service<AuditSink>, Routine<PruneAuditTrail>);
}
