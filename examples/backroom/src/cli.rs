//! Backroom's application-specific operations.

use cadre::{
    App, CliCommands, Result, begin_write_raw,
    data::{OutboxEntry, OutboxState},
};

/// Commands available under `backroom cli`.
#[derive(Debug, clap::Subcommand)]
pub enum BackroomCli {
    /// Requeue dead outbox jobs, preserving their original delivery deadlines.
    ReconcileDead {
        /// Maximum number of dead jobs to requeue.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

impl CliCommands for BackroomCli {
    async fn run(self, app: &App) -> Result<()> {
        let Self::ReconcileDead { limit } = self;
        if limit == 0 {
            return Ok(());
        }

        let mut db = app.db();
        let mut tx = begin_write_raw(&mut db).await?;
        let now = app.clock().now_utc();
        let fields = OutboxEntry::fields();
        let rows = OutboxEntry::filter(fields.state().eq(OutboxState::Dead))
            .filter(
                fields
                    .deadline_utc()
                    .is_none()
                    .or(fields.deadline_utc().gt(Some(now))),
            )
            .order_by(fields.id().asc())
            .limit(limit.min(i64::MAX as usize))
            .exec(&mut tx)
            .await?;

        for mut row in rows {
            row.update()
                .state(OutboxState::Ready)
                .attempt(1)
                .run_at(now)
                .lease_until(None)
                .last_error(None)
                .exec(&mut tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
