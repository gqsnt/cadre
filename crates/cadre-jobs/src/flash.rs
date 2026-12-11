use cadre_data::ToastyFlashStore;
use serde::{Deserialize, Serialize};
use topcoat::Result;

use crate::{DefaultQueue, Delivery, Job, JobCx};

/// Deletes expired flash entries using the worker's database and clock.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PurgeExpiredFlash;

impl Job for PurgeExpiredFlash {
    type Queue = DefaultQueue;

    const NAME: &'static str = "cadre.purge_expired_flash";

    async fn run(self, cx: &JobCx, _delivery: Delivery) -> Result<()> {
        ToastyFlashStore::new(cx.db().db())
            .purge_expired(cx.now_utc())
            .await?;
        Ok(())
    }
}
