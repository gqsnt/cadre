use cadre::PrimaryDb;
use cadre::{Error, Result};

fn main() -> Result<()> {
    const USAGE: &str = "backroom-reconcile-dead [--job JOB] [--limit N]";
    let mut args = std::env::args().skip(1).peekable();
    let mut job_name = None;
    let mut limit = None;
    while let Some(flag) = args.next() {
        if matches!(flag.as_str(), "--help" | "-h") {
            println!("Usage: {USAGE}\n\nMaximum jobs to requeue (default: 50).");
            return Ok(());
        }
        let value = args
            .next_if(|arg| !arg.starts_with("--"))
            .ok_or_else(|| Error::msg(format!("missing value for {flag}")))?;
        match flag.as_str() {
            "--job" if job_name.is_none() => job_name = Some(value),
            "--limit" if limit.is_none() => {
                limit = Some(
                    value
                        .parse::<usize>()
                        .map_err(|error| Error::msg(format!("invalid --limit: {error}")))?,
                );
            }
            _ => return Err(Error::msg(format!("usage: {USAGE}"))),
        }
    }
    let limit = limit.unwrap_or(50);

    backroom::app()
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
