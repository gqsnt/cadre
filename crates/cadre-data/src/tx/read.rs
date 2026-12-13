//! Read-only access through Toasty's executor, including on SQLite.

use super::{
    Arc, Capability, Database, ExecResponse, Executor, PrimaryDb, RawSql, Schema, Timestamp,
    Transaction, Tx, stmt,
};
use futures_util::future::BoxFuture;
use stmt::Visit;

/// A read-only transaction returned by [`crate::Db::begin_read`].
///
/// Run model queries with `.exec(&mut read)`. Mutations, arbitrary SQL and raw
/// transactions fail with [`toasty::Error::is_read_only_transaction`]. Isolation
/// is selected by the database. Queries may see different commits at READ COMMITTED.
///
/// A read handle cannot be passed to an API that requires a write transaction.
///
/// ```compile_fail,E0308
/// use cadre_data::{Db, Tx};
/// fn write(_: &mut Tx<'_>) {}
/// async fn example(db: &mut Db) -> topcoat::Result<()> {
///     let mut read = db.begin_read().await?;
///     write(&mut read);
///     Ok(())
/// }
/// ```
pub struct ReadTx<'a, D: Database = PrimaryDb>(pub(super) Tx<'a, D>);

impl<D: Database> std::fmt::Debug for ReadTx<'_, D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ReadTx").field(&self.0).finish()
    }
}

impl<D: Database> ReadTx<'_, D> {
    /// Read the injected clock.
    #[must_use]
    pub fn now_utc(&self) -> Timestamp {
        self.0.now_utc()
    }

    /// Nested work retains the same read-only restrictions.
    pub async fn savepoint(&mut self) -> toasty::Result<ReadTx<'_, D>> {
        self.0.savepoint().await.map(ReadTx)
    }

    /// Finish the read transaction or release this savepoint.
    pub async fn commit(self) -> toasty::Result<()> {
        self.0.commit().await
    }

    /// Roll back the read transaction or savepoint.
    pub async fn rollback(self) -> toasty::Result<()> {
        self.0.rollback().await
    }
}

// Toasty 0.11 dispatches both Statement and ExprSet mutations to these
// callbacks. A top-level Query can itself contain a batch of writes.
#[derive(Default)]
struct CheckReads {
    mutation: Option<&'static str>,
}

impl Visit for CheckReads {
    fn visit_stmt_insert(&mut self, _: &stmt::Insert) {
        self.mutation = Some("insert");
    }
    fn visit_stmt_update(&mut self, _: &stmt::Update) {
        self.mutation = Some("update");
    }
    fn visit_stmt_delete(&mut self, _: &stmt::Delete) {
        self.mutation = Some("delete");
    }
}

fn rejected(operation: &str) -> toasty::Error {
    toasty::Error::read_only_transaction(format!(
        "ReadTx does not allow {operation}. Use db.begin() for writes or raw SQL"
    ))
}

impl<D: Database> Executor for ReadTx<'_, D> {
    fn transaction<'a, 'f>(&'a mut self) -> BoxFuture<'f, toasty::Result<Transaction<'a>>>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(async {
            Err(toasty::Error::read_only_transaction(
                "ReadTx requires read.savepoint() for nested reads",
            ))
        })
    }

    fn exec_untyped<'a, 'f>(
        &'a mut self,
        statement: stmt::Statement,
    ) -> BoxFuture<'f, toasty::Result<ExecResponse>>
    where
        'a: 'f,
        Self: 'f,
    {
        let mut check = CheckReads::default();
        check.visit_stmt(&statement);
        if let Some(operation) = check.mutation {
            return Box::pin(async move { Err(rejected(operation)) });
        }
        self.0.exec_untyped(statement)
    }

    fn exec_raw_sql<'a, 'f>(&'a mut self, _: RawSql) -> BoxFuture<'f, toasty::Result<ExecResponse>>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(async { Err(rejected("raw SQL")) })
    }

    fn capability(&mut self) -> &Capability {
        self.0.capability()
    }

    fn schema(&mut self) -> &Arc<Schema> {
        self.0.schema()
    }
}
