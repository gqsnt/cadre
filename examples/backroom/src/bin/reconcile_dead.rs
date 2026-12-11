use cadre::PrimaryDb;
use cadre::{Error, Result};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let limit = match (args.next().as_deref(), args.next(), args.next()) {
        (None, None, None) => 50,
        (Some("--help" | "-h"), None, None) => {
            println!(
                "Usage: backroom-reconcile-dead [--limit N]\n\nMaximum jobs to requeue (default: 50)."
            );
            return Ok(());
        }
        (Some("--limit"), Some(limit), None) => limit
            .parse::<usize>()
            .map_err(|error| Error::msg(format!("invalid --limit: {error}")))?,
        _ => return Err(Error::msg("usage: backroom-reconcile-dead [--limit N]")),
    };

    backroom::app()
        .runtime()
        .database::<PrimaryDb>()
        .run(async move |runtime| {
            if let Some(limit) = std::num::NonZeroUsize::new(limit) {
                runtime
                    .requeue_dead(cadre::DeadFilter { queue: None, limit })
                    .await?;
            }
            Ok(())
        })
}
