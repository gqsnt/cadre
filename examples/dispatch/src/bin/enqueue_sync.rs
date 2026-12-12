mod common;

use cadre::Result;
use dispatch::ShipmentId;

fn main() -> Result<()> {
    let Some(options) =
        common::options("dispatch-enqueue-sync --shipment-id ID", &["--shipment-id"])?
    else {
        return Ok(());
    };
    let shipment_id: ShipmentId = common::value(&options, "--shipment-id", None)?;
    dispatch::app().runtime().jobs().run(async move |runtime| {
        dispatch::enqueue_sync(runtime.db()?, runtime.jobs()?, shipment_id).await
    })
}
