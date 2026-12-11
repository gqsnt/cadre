mod common;

use cadre::PrimaryDb;
use cadre::Result;

fn main() -> Result<()> {
    let Some(mut options) = common::options(
        "dispatch-reconcile-dead [--queue QUEUE] [--limit N]",
        &["--queue", "--limit"],
    )?
    else {
        return Ok(());
    };
    let queue = options.remove("--queue");
    let limit = common::value(&options, "--limit", Some(50))?;
    dispatch::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async move |runtime| {
            if let Some(limit) = std::num::NonZeroUsize::new(limit) {
                runtime
                    .requeue_dead(cadre::DeadFilter { queue, limit })
                    .await?;
            }
            Ok(())
        })
}
