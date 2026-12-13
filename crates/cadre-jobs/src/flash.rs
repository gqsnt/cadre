use cadre_data::ToastyFlashStore;
use serde::{Deserialize, Serialize};
use topcoat::Result;

use crate::{Delivery, Job, JobCx};

/// Deletes expired flash entries using the worker's database and clock.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PurgeExpiredFlash;

impl Job for PurgeExpiredFlash {
    type Inputs = ();

    const NAME: &'static str = "cadre.purge_expired_flash";

    async fn run(self, cx: &JobCx, _delivery: Delivery, _: ()) -> Result<()> {
        ToastyFlashStore::new(cx.db().raw()?)
            .purge_expired(cx.now_utc())
            .await?;
        Ok(())
    }
}

impl crate::Routine for PurgeExpiredFlash {
    type Inputs = ();
    const NAME: &'static str = <Self as Job>::NAME;
    const LEASE: crate::Lease = crate::Lease::Exclusive;

    fn cadence() -> crate::Cadence {
        crate::Cadence::every_hours(1)
    }
    fn boot(_: ()) -> Result<Self> {
        Ok(Self)
    }

    async fn tick(&self, cx: &crate::RoutineCx, _tick: &mut crate::Tick<'_>) -> Result<()> {
        ToastyFlashStore::new(cx.db().raw()?)
            .purge_expired(cx.now_utc())
            .await?;
        Ok(())
    }
}
