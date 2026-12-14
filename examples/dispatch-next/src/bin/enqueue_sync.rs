mod common;

use cadre::Result;
use dispatch_next::ShipmentId;

fn main() -> Result<()> {
    let Some(options) = common::options(
        "dispatch-next-enqueue-sync --shipment-id ID",
        &["--shipment-id"],
    )?
    else {
        return Ok(());
    };
    let shipment_id: ShipmentId = common::value(&options, "--shipment-id", None)?;
    dispatch_next::app()
        .runtime()
        .jobs()
        .run(async move |runtime| {
            dispatch_next::enqueue_sync(runtime.db()?, runtime.jobs()?, shipment_id).await
        })
}
