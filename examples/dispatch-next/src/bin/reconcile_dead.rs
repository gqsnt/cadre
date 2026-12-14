mod common;

use cadre::PrimaryDb;
use cadre::Result;

fn main() -> Result<()> {
    let Some(mut options) = common::options(
        "dispatch-next-reconcile-dead [--job JOB] [--limit N]",
        &["--job", "--limit"],
    )?
    else {
        return Ok(());
    };
    let job_name = options.remove("--job");
    let limit = common::value(&options, "--limit", Some(50))?;
    dispatch_next::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async move |runtime| {
            if let Some(limit) = std::num::NonZeroUsize::new(limit) {
                runtime
                    .requeue_dead(cadre::DeadFilter { job_name, limit })
                    .await?;
            }
            Ok(())
        })
}
