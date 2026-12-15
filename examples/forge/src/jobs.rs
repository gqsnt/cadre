use crate::{auth::*, domain::*, models::*};
use cadre::{ActorId, JobError, MissedTickPolicy, prelude::*};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};

pub struct Due(Job<Publish>);
impl define::Routine for Due {
    type Inputs = Job<Publish>;
    const NAME: &'static str = "forge.due";
    const LEASE: Lease = Lease::Exclusive;
    const CURSOR: Cursor = Cursor::Durable(MissedTickPolicy::RunLatest);
    fn boot(jobs: Self::Inputs) -> Result<Self> {
        Ok(Self(jobs))
    }
    async fn tick(&self, _: &RoutineCx, tick: &mut Tick<'_>) -> Result<()> {
        tick.atomic(async |tx| {
            let f = Intent::fields();
            let now = tx.now_utc();
            for i in Intent::filter(f.state().eq("pending"))
                .filter(f.wake().le(now))
                .order_by(f.wake().asc())
                .limit(100)
                .exec(tx)
                .await?
            {
                // A delayed recheck recovers even if a worker exhausts retries.
                let claim = Intent::filter_by_id(i.id)
                    .filter(f.state().eq("pending"))
                    .filter(f.wake().le(now))
                    .update()
                    .wake(now + SignedDuration::from_mins(5));
                if cadre::update_one(tx, claim).await? {
                    self.0
                        .delegated(ActorId::from_display(i.manager))
                        .enqueue(
                            tx,
                            Publish {
                                project: i.project,
                                intent: i.id,
                            },
                        )
                        .await?;
                }
            }
            Ok(())
        })
        .await
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Publish {
    project: ProjectId,
    intent: i64,
}
impl define::Job for Publish {
    type Inputs = (Delegated<Backend>, Job<Notify>);
    const NAME: &'static str = "forge.publish";
    async fn run(self, cx: &JobCx, _: Delivery, (auth, notify): Self::Inputs) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let project = lock(&mut tx, self.project).await?;
        let Some(mut i) = Intent::filter_by_id(self.intent)
            .first()
            .exec(&mut tx)
            .await?
            .filter(|i| i.project == project.id && i.state == "pending" && i.due <= tx.now_utc())
        else {
            return Ok(());
        };
        let Some(mut r) = Release::filter_by_id(i.release)
            .first()
            .exec(&mut tx)
            .await?
            .filter(|r| r.project == project.id && r.status == "scheduled")
        else {
            return Ok(());
        };
        let seat = Assignment::filter_by_project_and_user(project.id, i.manager)
            .first()
            .exec(&mut tx)
            .await?;
        let allowed = if let Some(seat) = seat.filter(|s| s.generation == i.generation) {
            let record = AccessRecord {
                project: project.clone(),
                seat,
            };
            match auth
                .authorize_action_in(&mut tx, ManageRelease, &record)
                .await
            {
                Ok(()) => true,
                Err(e) if JobError::is_dead_letter_error(&e) => false,
                Err(e) => return Err(e),
            }
        } else {
            false
        };
        if allowed {
            publish(&mut tx, &project, &mut r, &mut i, notify).await?;
        } else {
            block(
                &mut tx,
                &mut r,
                &mut i,
                "Initiating manager lost access. A current manager must reschedule.",
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Notify {
    pub project: ProjectId,
    pub notice: i64,
    pub attempt: i64,
}
impl define::Job for Notify {
    type Inputs = ();
    const NAME: &'static str = "forge.notify";
    async fn run(self, cx: &JobCx, _: Delivery, (): ()) -> Result<()> {
        let mut db = cx.db();
        let mut tx = db.begin().await?;
        let p = lock(&mut tx, self.project).await?;
        let Some(mut n) = Notice::filter_by_id(self.notice)
            .first()
            .exec(&mut tx)
            .await?
            .filter(|n| n.project == p.id && n.state == "queued" && n.attempts + 1 == self.attempt)
        else {
            return Ok(());
        };
        let state = if p.simulate_failure {
            "failed"
        } else {
            "delivered"
        };
        n.update()
            .state(state)
            .attempts(self.attempt)
            .exec(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
