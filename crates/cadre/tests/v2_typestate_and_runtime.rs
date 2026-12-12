use cadre::{MigrationSet, prelude::*, toasty::ModelSet, topcoat::router::RouterBuilder};
use serde::{Deserialize, Serialize};

const SCHEMA: Schema = Schema::sqlite(ModelSet::new, MigrationSet::new(&[]));

struct Routes(Scope);
impl Default for Routes {
    fn default() -> Self {
        Self(Scope::root())
    }
}
impl RouteTree for Routes {
    fn root_scope(&self) -> &Scope {
        &self.0
    }
}
impl Mountable for Routes {
    fn mount_into(self, builder: RouterBuilder) -> RouterBuilder {
        builder
    }
}

#[derive(Clone)]
struct Client(String);
impl Service for Client {
    type Inputs = (Shared<String>, (DatabaseInput<PrimaryDb>,));
    fn boot((value, _): (String, (DatabaseHandle<PrimaryDb>,))) -> Result<Self> {
        Ok(Self(value))
    }
}
struct Budget;
impl Limit for Budget {
    const NAME: &'static str = "budget";
}

#[derive(Serialize, Deserialize)]
struct Message;
impl Job for Message {
    type Inputs = Shared<Client>;
    const NAME: &'static str = "message";
    async fn run(self, _: &JobCx, _: Delivery, _: Client) -> Result<()> {
        Ok(())
    }
}

struct Refresh;
impl Routine for Refresh {
    type Inputs = Shared<Client>;
    const NAME: &'static str = "refresh";
    fn cadence() -> Cadence {
        Cadence::every_hours(1)
    }
    fn boot(client: Client) -> Result<Self> {
        assert_eq!(client.0, "fake");
        Ok(Self)
    }
    async fn tick(&self, _: &RoutineCx, _: &mut Tick<'_>) -> Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn reverse_wiring_and_group_inputs() {
    let runtime = cadre::app!()
        .share::<Budget>(2, |g| {
            g.job::<Message>(Priority::High)
                .job_max::<cadre::PurgeExpiredFlash>(Priority::Low, 1)
        })
        .routine::<Refresh>()
        .service::<Client>()
        .provide::<String>("fake".into())
        .database::<PrimaryDb>(SCHEMA)
        .routes::<Routes>()
        .test()
        .open()
        .await
        .unwrap();
    assert!(runtime.admission().is_some());
    assert_eq!(runtime.jobs().registered_jobs().len(), 2);
    assert!(runtime.routine_runner().is_some());
}

#[tokio::test]
async fn automatic_housekeeping_and_opt_out() {
    let clock = cadre::TestClock::new("2026-07-01T10:00:00Z".parse().unwrap());
    let runtime = cadre::app!()
        .database::<PrimaryDb>(SCHEMA)
        .routes::<Routes>()
        .test()
        .clock(clock.clone())
        .open()
        .await
        .unwrap();
    let runner = runtime.routine_runner().unwrap();
    assert_eq!(runner.tick_once().await.unwrap(), 0);
    clock.advance(cadre::jiff::SignedDuration::from_secs(3600));
    assert_eq!(runner.tick_once().await.unwrap(), 2);
    let runtime = cadre::app!()
        .job_max::<Message>(1)
        .provide(Client("fake".into()))
        .database::<PrimaryDb>(SCHEMA)
        .housekeeping(Housekeeping::Disabled)
        .routes_with(|boot| {
            assert_eq!(boot.service::<Client>()?.0, "fake");
            Ok(Routes::default())
        })
        .test()
        .open()
        .await
        .unwrap();
    assert!(runtime.routine_runner().is_none());
    assert!(runtime.admission().is_some());
}

#[tokio::test]
async fn standalone_and_catalog_jobs_share_the_default_queue() {
    type CatalogWork = (On<DefaultQueue, (cadre::PurgeExpiredFlash,)>,);
    let runtime = cadre::app!()
        .job::<Message>()
        .work::<CatalogWork>(Housekeeping::Disabled)
        .provide(Client("fake".into()))
        .database::<PrimaryDb>(SCHEMA)
        .routes::<Routes>()
        .test()
        .open()
        .await
        .unwrap();
    assert_eq!(runtime.queue_names(), [DefaultQueue::NAME]);
    assert_eq!(runtime.jobs().registered_jobs().len(), 2);
    assert!(runtime.admission().is_some());
}
