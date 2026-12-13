use cadre_data::purge_expired_idempotency_in;
use serde::{Deserialize, Serialize};
use topcoat::Result;

use crate::{Delivery, Job, JobCx};

/// Deletes expired idempotency receipts using the worker's database and clock.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PurgeExpiredIdempotency;

impl Job for PurgeExpiredIdempotency {
    type Inputs = ();

    const NAME: &'static str = "cadre.purge_expired_idempotency_in";

    async fn run(self, cx: &JobCx, _delivery: Delivery, _: ()) -> Result<()> {
        purge_expired_idempotency_in(&mut cx.db(), cx.now_utc()).await?;
        Ok(())
    }
}

impl crate::Routine for PurgeExpiredIdempotency {
    type Inputs = ();
    const NAME: &'static str = <Self as Job>::NAME;
    const LEASE: crate::Lease = crate::Lease::Exclusive;

    fn boot(_: ()) -> Result<Self> {
        Ok(Self)
    }

    async fn tick(&self, cx: &crate::RoutineCx, _tick: &mut crate::Tick<'_>) -> Result<()> {
        purge_expired_idempotency_in(&mut cx.db(), cx.now_utc()).await?;
        Ok(())
    }
}
