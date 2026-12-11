//! Assemble a typed Toasty handle without contacting the configured database.

use std::{
    borrow::Cow,
    sync::{Arc, Mutex, OnceLock},
};

use async_trait::async_trait;
use toasty_core::{
    Error, Result, Schema,
    driver::{Capability, ConnectContext, Connection, Driver, ExecResponse, Operation},
    schema::{
        db::{AppliedMigration, Migration},
        diff,
    },
};

#[derive(Debug)]
struct DriverState {
    driver: Box<dyn Driver>,
    initial: OnceLock<ConnectContext>,
    connection: OnceLock<Mutex<Option<Box<dyn Connection>>>>,
}

/// Opens the physical connection for an assembled Toasty handle.
pub struct DatabaseActivation(Arc<DriverState>);

impl DatabaseActivation {
    /// Compiles the model schema and prepares a handle for service and router assembly.
    pub async fn prepare(
        builder: &mut toasty::db::Builder,
        driver: impl Driver,
    ) -> Result<(toasty::Db, Self)> {
        let state = Arc::new(DriverState {
            driver: Box::new(driver),
            initial: OnceLock::new(),
            connection: OnceLock::new(),
        });
        let db = builder.build(DeferredDriver(state.clone())).await?;
        Ok((db, Self(state)))
    }

    /// Opens the initial connection after the complete router has passed validation.
    pub async fn activate(self) -> Result<()> {
        let context = self.0.initial.get().ok_or_else(unavailable)?;
        let connection = self.0.driver.connect(context).await?;
        self.0
            .connection
            .set(Mutex::new(Some(connection)))
            .expect("activation owns the only writer");
        Ok(())
    }
}

#[derive(Debug)]
struct DeferredDriver(Arc<DriverState>);

fn unavailable() -> Error {
    Error::unsupported_feature(
        "database I/O is unavailable during application declaration validation",
    )
}

#[async_trait]
impl Driver for DeferredDriver {
    fn url(&self) -> Cow<'_, str> {
        self.0.driver.url()
    }
    fn capability(&self) -> &'static Capability {
        self.0.driver.capability()
    }
    fn max_connections(&self) -> Option<usize> {
        self.0.driver.max_connections()
    }
    fn generate_migration(&self, schema: &diff::Schema<'_>) -> Migration {
        self.0.driver.generate_migration(schema)
    }
    async fn reset_db(&self) -> Result<()> {
        self.0.connection.get().ok_or_else(unavailable)?;
        self.0.driver.reset_db().await
    }
    async fn connect(&self, context: &ConnectContext) -> Result<Box<dyn Connection>> {
        // Toasty acquires one connection while compiling its typed Db. Hand it
        // a slot that activation fills, then delegate subsequent pool growth.
        if self.0.initial.get().is_none() && self.0.initial.set(context.clone()).is_ok() {
            return Ok(Box::new(InitialConnection {
                state: self.0.clone(),
                live: None,
            }));
        }
        self.0.connection.get().ok_or_else(unavailable)?;
        self.0.driver.connect(context).await
    }
}

#[derive(Debug)]
struct InitialConnection {
    state: Arc<DriverState>,
    live: Option<Box<dyn Connection>>,
}

impl InitialConnection {
    fn live(&mut self) -> Result<&mut Box<dyn Connection>> {
        if self.live.is_none() {
            self.live = self
                .state
                .connection
                .get()
                .ok_or_else(unavailable)?
                .lock()
                .expect("initial connection mutex poisoned")
                .take();
        }
        self.live.as_mut().ok_or_else(unavailable)
    }
}

#[async_trait]
impl Connection for InitialConnection {
    async fn exec(&mut self, schema: &Arc<Schema>, operation: Operation) -> Result<ExecResponse> {
        self.live()?.exec(schema, operation).await
    }
    async fn push_schema(&mut self, schema: &Schema) -> Result<()> {
        self.live()?.push_schema(schema).await
    }
    async fn applied_migrations(&mut self) -> Result<Vec<AppliedMigration>> {
        self.live()?.applied_migrations().await
    }
    async fn apply_migration(&mut self, id: u64, name: &str, migration: &Migration) -> Result<()> {
        self.live()?.apply_migration(id, name, migration).await
    }
    fn is_valid(&self) -> bool {
        self.live
            .as_ref()
            .is_none_or(|connection| connection.is_valid())
    }
    async fn ping(&mut self) -> Result<()> {
        if self.state.connection.get().is_none() {
            return Ok(());
        }
        self.live()?.ping().await
    }
}
