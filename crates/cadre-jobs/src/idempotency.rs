use cadre_data::purge_expired_idempotency;
use serde::{Deserialize, Serialize};
use topcoat::Result;

use crate::{DefaultQueue, Delivery, Job, JobCx};

/// Deletes expired idempotency receipts using the worker's database and clock.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PurgeExpiredIdempotency;

impl Job for PurgeExpiredIdempotency {
    type Queue = DefaultQueue;

    const NAME: &'static str = "cadre.purge_expired_idempotency";

    async fn run(self, cx: &JobCx, _delivery: Delivery) -> Result<()> {
        purge_expired_idempotency(&cx.db().db(), cx.now_utc()).await?;
        Ok(())
    }
}
