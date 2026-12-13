use std::fmt;

use cadre_auth::{
    Access, Action, Auth, AuthBackend, AuthRecheck, AuthSessionTx, BearerHash, BearerRecord,
    BindingPolicyExt, CredentialGrant, Decision, Guard, NewSession, Profile, Read, Resource,
    RotateOutcome, SessionRecord, Write,
};
use cadre_core::{Clock, Format, TestClock};
use cadre_data::__internal_outbox::{enqueue, enqueue_with};
use cadre_data::{
    Data, Database, DatabaseHandle, EnqueueOptions, ModelMergeError, OutboxEntry, OutboxId,
    OutboxJob, OutboxState, Paged, PerPage, PrimaryDb, SharedClock, TenantKey, ToastyErrorExt,
    ToastyFlashStore, Tx, db, db_for, is_busy_or_locked, is_foreign_key_violation,
    is_unique_violation, next_cursor, now_utc, open_cursor, sql, sql_query, with_framework_models,
};
use cadre_forms::{
    BindingFormatExt, ErrorLayer, Flash, FlashForm, FlashOldInput, FlashPayload, Flashable,
    ValidatedQuery, flash_field_errors, flash_message, flash_old,
};
use cadre_route::{RouterBuilderExt, Scope};
use garde::Validate;
use http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};
use toasty_core::stmt::Value;
use topcoat::{
    Result,
    context::Cx,
    router::{Body, Router, response::Response},
    session::TokenHash,
};

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Embed,
)]
struct TenantId(u64);

impl fmt::Display for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for TenantId {
    type Err = std::num::ParseIntError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Ok(Self(s.parse()?))
    }
}

impl TenantKey for TenantId {
    fn to_sql_value(&self) -> Result<Value> {
        let signed =
            i64::try_from(self.0).map_err(|_| topcoat::Error::msg("tenant id out of i64 range"))?;
        Ok(Value::from(signed))
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Embed,
)]
struct ItemId(u64);

#[derive(Debug, Clone, Model)]
#[table = "test_items"]
struct Item {
    #[key]
    #[auto]
    id: ItemId,
    #[index]
    tenant_id: TenantId,
    #[unique]
    sku: String,
    version: i64,
    label: String,
}

impl Resource for Item {
    type TenantId = TenantId;

    fn tenant_id(&self) -> Option<&TenantId> {
        Some(&self.tenant_id)
    }
}

#[derive(Debug, Clone, Model)]
#[table = "cadre_outbox"]
struct CollidingOutboxTable {
    #[key]
    #[auto]
    id: ItemId,
}

#[derive(Debug)]
struct CasConflict;

impl fmt::Display for CasConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cas conflict")
    }
}

impl std::error::Error for CasConflict {}

#[derive(Clone, Copy)]
struct UpdateItem;

impl Action for UpdateItem {
    type Backend = FakeAuthBackend;
    type Resource = Item;
    type Kind = Write;

    fn decide(
        self,
        _user: &u64,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        _resource: &Item,
    ) -> Decision {
        Decision::Allow
    }
}

#[derive(Clone, Copy)]
struct ReadItem;

impl Action for ReadItem {
    type Backend = FakeAuthBackend;
    type Resource = Item;
    type Kind = Read;

    fn decide(
        self,
        _user: &u64,
        _membership: Option<&()>,
        _grant: CredentialGrant<'_, ()>,
        _resource: &Item,
    ) -> Decision {
        Decision::Allow
    }
}

#[derive(Clone)]
struct FakeAuthBackend;

impl AuthBackend for FakeAuthBackend {
    type User = u64;
    type TenantId = TenantId;
    type Membership = ();
    type BearerGrant = ();
    type SessionMeta = ();

    async fn load_session(&self, _token_hash: &TokenHash) -> Result<Option<SessionRecord<u64>>> {
        Ok(None)
    }

    async fn load_bearer(
        &self,
        _token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<u64, (), TenantId>>> {
        Ok(Some(BearerRecord {
            binding: Default::default(),
            user: 1,
            grant: (),
            expires_at: None,
            revoked_at: None,
        }))
    }

    async fn load_membership(&self, _tenant: &TenantId, _user: &u64) -> Result<Option<()>> {
        Ok(Some(()))
    }

    async fn create_session(&self, _session: NewSession<'_, u64>) -> Result<()> {
        Ok(())
    }

    async fn rotate_session(
        &self,
        _old_hash: &TokenHash,
        _new_session: NewSession<'_, u64>,
        _now: Timestamp,
    ) -> Result<RotateOutcome> {
        Ok(RotateOutcome::StaleOrRevoked)
    }

    async fn revoke_session(&self, _token_hash: &TokenHash, _now: Timestamp) -> Result<bool> {
        Ok(true)
    }
}

impl AuthRecheck<Tx<'_>> for FakeAuthBackend {
    async fn recheck_session_in_tx(
        &self,
        _tx: &mut Tx<'_>,
        _token_hash: &TokenHash,
    ) -> Result<Option<SessionRecord<u64>>> {
        Ok(None)
    }

    async fn recheck_bearer_in_tx(
        &self,
        _tx: &mut Tx<'_>,
        _token_hash: &BearerHash,
    ) -> Result<Option<BearerRecord<u64, (), TenantId>>> {
        Ok(Some(BearerRecord {
            binding: Default::default(),
            user: 1,
            grant: (),
            expires_at: None,
            revoked_at: None,
        }))
    }

    async fn load_membership_in_tx(
        &self,
        _tx: &mut Tx<'_>,
        _tenant: &TenantId,
        _user: &u64,
    ) -> Result<Option<()>> {
        Ok(Some(()))
    }
}

impl AuthSessionTx<Tx<'_>> for FakeAuthBackend {
    async fn create_session_in_tx(
        &self,
        _tx: &mut Tx<'_>,
        _new_session: NewSession<'_, u64, ()>,
    ) -> Result<()> {
        Ok(())
    }

    async fn rotate_session_in_tx(
        &self,
        _tx: &mut Tx<'_>,
        _old_hash: &TokenHash,
        _replacement: NewSession<'_, u64, ()>,
        _now: Timestamp,
    ) -> Result<RotateOutcome> {
        Ok(RotateOutcome::Rotated)
    }

    async fn revoke_session_in_tx(
        &self,
        _tx: &mut Tx<'_>,
        _token_hash: &TokenHash,
        _now: Timestamp,
    ) -> Result<bool> {
        Ok(true)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct NotifyItemJob {
    item_id: ItemId,
    note: String,
}

impl OutboxJob for NotifyItemJob {
    const NAME: &'static str = "test.notify_item";
    const VERSION: u32 = 2;
    const MAX_ATTEMPTS: u32 = 3;
    const MAX_AGE: Option<SignedDuration> = Some(SignedDuration::from_hours(12));
    const MAX_PAYLOAD_BYTES: usize = 256;
}

async fn body_string(res: Response) -> String {
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf8")
}

async fn connect_memory() -> toasty::Db {
    let models = with_framework_models(toasty::models!(Item)).expect("merge framework models");
    let db = toasty::Db::builder()
        .models(models)
        .connect("sqlite::memory:")
        .await
        .expect("connect sqlite memory");
    db.push_schema().await.expect("push schema");
    db
}

async fn connect_temp_file(label: &str) -> (toasty::Db, std::path::PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "cadre_data_{label}_{}_{nanos}.sqlite",
        std::process::id()
    ));
    let url = format!("sqlite://{}", path.display());
    let models = with_framework_models(toasty::models!(Item)).expect("merge framework models");
    let db = toasty::Db::builder()
        .models(models)
        .connect(&url)
        .await
        .expect("connect sqlite file");
    db.push_schema().await.expect("push schema");
    (db, path)
}

struct AnalyticsDb;

impl Database for AnalyticsDb {
    const NAME: &'static str = "analytics";
}

struct UnregisteredDb;

impl Database for UnregisteredDb {
    const NAME: &'static str = "unregistered";
}

#[tokio::test]
async fn read_transaction_rejects_mutations() -> Result<()> {
    use toasty::{Executor, stmt::IntoStatement};

    fn assert_read_only<T>(result: toasty::Result<T>) {
        let Err(error) = result else {
            panic!("ReadTx accepted a forbidden operation");
        };
        assert!(error.is_read_only_transaction(), "{error}");
    }

    let mut db = DatabaseHandle::<PrimaryDb>::new(
        connect_memory().await,
        SharedClock(std::sync::Arc::new(TestClock::new(Timestamp::UNIX_EPOCH))),
    );
    let mut tx = db.begin_read().await?;
    let insert = Item::create()
        .tenant_id(TenantId(1))
        .sku("READ".to_owned())
        .version(1)
        .label("must not persist".to_owned())
        .exec(&mut tx)
        .await;
    assert_read_only(insert);
    assert_eq!(tx.now_utc(), Timestamp::UNIX_EPOCH);
    assert_read_only(Item::all().update().version(2).exec(&mut tx).await);
    assert_read_only(
        toasty::sql::statement("DELETE FROM test_items")
            .exec(&mut tx)
            .await,
    );
    assert_read_only(toasty::sql::query("SELECT 1").exec(&mut tx).await);
    assert_read_only(tx.transaction().await);
    let batch = (Item::all().count(), Item::all().delete()).into_statement();
    assert_read_only(batch.exec(&mut tx).await);

    // A mutation can also be the body of a Query without an inner Statement.
    let delete = Item::all()
        .delete()
        .into_statement()
        .into_untyped()
        .into_delete_unwrap();
    let query = toasty_core::stmt::Query::new(delete);
    assert_read_only(tx.exec_untyped(query.into()).await);

    let mut nested = tx.savepoint().await?;
    assert_read_only(Item::all().delete().exec(&mut nested).await);
    assert_eq!(Item::all().count().exec(&mut nested).await?, 0);
    nested.commit().await?;
    assert!(Item::all().exec(&mut tx).await?.is_empty());
    tx.commit().await?;
    assert_eq!(Item::all().count().exec(&mut db).await?, 0);
    Ok(())
}

#[tokio::test]
async fn untracked_db_raw_returns_a_usable_clone() -> Result<()> {
    let mut handle = DatabaseHandle::<PrimaryDb>::new(
        connect_memory().await,
        SharedClock(std::sync::Arc::new(TestClock::new(Timestamp::UNIX_EPOCH))),
    );
    let mut raw: toasty::Db = handle.raw()?;
    assert_eq!(
        toasty::sql::query("SELECT 1").exec(&mut raw).await?.len(),
        1
    );
    handle.begin().await?.rollback().await?;
    Ok(())
}

#[tokio::test]
async fn database_markers_select_registered_handles() {
    async fn handler(cx: &Cx) -> Result<&'static str> {
        let missing = db_for::<UnregisteredDb>(cx).expect_err("unregistered database must fail");
        assert!(missing.to_string().contains(UnregisteredDb::NAME));

        let mut typed = db_for::<AnalyticsDb>(cx)?;
        let mut other = db(cx)?;
        use toasty::Executor;
        let mut peer = db_for::<AnalyticsDb>(cx)?;
        let error = typed
            .raw()
            .expect_err("request raw access before begin")
            .to_string();
        assert!(error.contains("request-scoped") && error.contains("analytics"));
        assert!(error.contains("&mut db") && error.contains("&mut tx"));
        assert!(other.raw().is_err());
        let err = peer
            .transaction()
            .await
            .err()
            .expect("raw transaction as first operation");
        assert!(err.to_string().contains("db.begin()"));
        let mut tx: Tx<'_, AnalyticsDb> = typed.begin().await?;
        assert!(peer.raw().is_err());
        assert!(other.raw().is_err());
        assert_eq!(tx.now_utc(), now_utc(cx)?);
        assert!(peer.begin_read().await.is_err());
        assert!(db_for::<AnalyticsDb>(cx).is_err());
        let err = tx.transaction().await.err().expect("raw savepoint");
        assert!(err.to_string().contains("tx.savepoint()"));
        assert!(
            toasty::sql::query("SELECT 1")
                .exec(&mut peer)
                .await
                .is_err()
        );
        assert!(
            toasty::sql::statement("DELETE FROM test_items")
                .exec(&mut peer)
                .await
                .is_err()
        );
        assert_eq!(toasty::sql::query("SELECT 1").exec(&mut tx).await?.len(), 1);
        let mut fresh = db(cx)?;
        assert_eq!(
            toasty::sql::query("SELECT 1").exec(&mut fresh).await?.len(),
            1
        );
        let primary = other.begin_read().await?;
        assert!(db(cx).is_err());
        assert!(fresh.begin().await.is_err());
        tx.rollback().await?;
        assert!(db(cx).is_err());

        let mut read = db_for::<AnalyticsDb>(cx)?;
        let mut read = read.begin_read().await?;
        assert!(typed.begin().await.is_err());
        primary.commit().await?;
        other.begin().await?.rollback().await?;
        assert!(
            Item::filter(Item::fields().version().eq(1))
                .exec(&mut read)
                .await?
                .is_empty()
        );
        read.commit().await?;
        assert!(typed.raw().is_err());
        assert!(
            Item::filter(Item::fields().version().eq(1))
                .exec(&mut typed)
                .await?
                .is_empty()
        );

        let mut analytics = db_for::<AnalyticsDb>(cx)?;
        let mut tx: Tx<'_, AnalyticsDb> = analytics.begin().await?;
        let mut primary = db_for::<PrimaryDb>(cx)?;
        let primary_tx = primary.begin().await?;
        let mut savepoint: Tx<'_, AnalyticsDb> = tx.savepoint().await?;
        Item::create()
            .tenant_id(TenantId(1))
            .sku("ANALYTICS".to_owned())
            .version(1)
            .label("secondary database".to_owned())
            .exec(&mut savepoint)
            .await?;
        savepoint.commit().await?;
        assert!(typed.begin().await.is_err());
        primary_tx.rollback().await?;
        tx.commit().await?;

        let mut analytics = db_for::<AnalyticsDb>(cx)?;
        let mut tx: cadre_data::ReadTx<'_, AnalyticsDb> = analytics.begin_read().await?;
        let items = Item::filter(Item::fields().sku().eq("ANALYTICS".to_owned()));
        assert_eq!(items.clone().exec(&mut tx).await?.len(), 1);
        tx.rollback().await?;

        assert!(
            items
                .clone()
                .exec(&mut db_for::<PrimaryDb>(cx)?)
                .await?
                .is_empty()
        );
        assert!(items.exec(&mut db(cx)?).await?.is_empty());
        Ok("ok")
    }

    let data = Data::new(connect_memory().await)
        .with_clock(TestClock::new(Timestamp::UNIX_EPOCH))
        .with_database::<AnalyticsDb>(connect_memory().await);
    let endpoint = Scope::root().lit("databases").get();
    let router = Router::builder()
        .mount(&data)
        .mount(endpoint.route(handler))
        .build();
    let response = router
        .handle(
            endpoint
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_string(response).await, "ok");
}

#[tokio::test]
async fn request_queries_overlap_and_exclude_transactions_until_cancelled() {
    async fn handler(cx: &Cx) -> Result<&'static str> {
        use futures_util::FutureExt;

        let mut first = db(cx)?;
        let mut second = db(cx)?;
        let mut third = db(cx)?;
        let mut raw = Box::pin(toasty::sql::query("SELECT 1").exec(&mut first));
        assert!(raw.as_mut().now_or_never().is_none());
        let mut typed = Box::pin(Item::filter(Item::fields().version().eq(1)).exec(&mut second));
        assert!(typed.as_mut().now_or_never().is_none());
        assert!(matches!(third.begin().now_or_never(), Some(Err(_))));
        db_for::<AnalyticsDb>(cx)?.begin().await?.commit().await?;
        drop(raw);
        assert!(matches!(third.begin_read().now_or_never(), Some(Err(_))));
        drop(typed);

        // A pending begin already owns the marker, even before pool checkout.
        let mut begin = Box::pin(third.begin_read());
        assert!(begin.as_mut().now_or_never().is_none());
        assert!(db(cx).is_err());
        assert!(matches!(
            toasty::sql::query("SELECT 1")
                .exec(&mut first)
                .now_or_never(),
            Some(Err(_))
        ));
        drop(begin);
        assert!(db(cx).is_ok());
        assert!(third.begin().now_or_never().is_none());
        assert!(db(cx).is_ok());
        Ok("ok")
    }

    // In-memory SQLite has one connection. Hold it outside the request to
    // deterministically suspend both query and transaction futures.
    let mut conn = connect_memory().await;
    let data = Data::new(conn.clone()).with_database::<AnalyticsDb>(connect_memory().await);
    let held = conn.transaction().await.unwrap();
    let endpoint = Scope::root().lit("overlap").get();
    let router = Router::builder()
        .mount(&data)
        .mount(endpoint.route(handler))
        .build();
    let response = router
        .handle(
            endpoint
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    held.rollback().await.unwrap();
}

#[tokio::test]
async fn begin_write_acquires_sqlite_write_lock_before_any_statements() {
    async fn handler(mut db: DatabaseHandle, pool: toasty::Db) -> Result<&'static str> {
        let mut contender = pool.connection().await?;
        toasty::sql::query("PRAGMA busy_timeout = 0")
            .exec(&mut contender)
            .await
            .expect("disable the competing connection's busy timeout");

        let tx = db.begin().await?;
        let err = contender
            .transaction_builder()
            .mode(toasty_core::driver::operation::TransactionMode::Immediate)
            .begin()
            .await
            .err()
            .expect("begin_write must acquire the SQLite write lock before any statements run");
        assert!(is_busy_or_locked(&err), "unexpected error: {err:?}");
        tx.rollback().await?;
        Ok("ok")
    }

    let (db, path) = connect_temp_file("begin_write").await;
    let endpoint = Scope::root().lit("begin-write").get();
    let router = Router::builder()
        .mount(Data::new(db.clone()))
        .mount(
            endpoint.route_deps(move |_: &Cx, handle: DatabaseHandle| handler(handle, db.clone())),
        )
        .build();
    let response = router
        .handle(
            endpoint
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    drop(router);
    std::fs::remove_file(path).unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires a PostgreSQL connection via CADRE_TEST_POSTGRES_URL"]
async fn begin_write_uses_a_standard_postgresql_transaction() {
    async fn handler(cx: &Cx) -> Result<&'static str> {
        let mut db = db(cx)?;
        let mut tx = db.begin().await?;
        let rows = toasty::sql::query("SELECT 1").exec(&mut tx).await?;
        assert_eq!(rows.len(), 1);
        tx.commit().await?;
        Ok("ok")
    }

    let url = std::env::var("CADRE_TEST_POSTGRES_URL").unwrap();
    let db = toasty::Db::builder().connect(&url).await.unwrap();
    assert_eq!(
        db.capability().sql,
        Some(toasty_core::driver::Dialect::Postgresql)
    );
    let endpoint = Scope::root().lit("begin-write").get();
    let router = Router::builder()
        .mount(Data::new(db))
        .mount(endpoint.route(handler))
        .build();
    let response = router
        .handle(
            endpoint
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn framework_model_merge_catches_duplicate_id_table_collision_and_unregistered_db() {
    let merged = with_framework_models(toasty::models!(Item)).expect("first merge succeeds");

    // Merging twice reports DuplicateModelId.
    let dup = with_framework_models(merged).expect_err("second merge must fail");
    assert!(
        matches!(dup, ModelMergeError::DuplicateModelId { .. }),
        "unexpected error: {dup:?}"
    );

    // Colliding physical table name `cadre_outbox` reports TableNameCollision.
    let col = with_framework_models(toasty::models!(CollidingOutboxTable))
        .expect_err("colliding table name must fail");
    assert!(
        matches!(
            col,
            ModelMergeError::TableNameCollision { ref table_name, .. } if table_name == "cadre_outbox"
        ),
        "unexpected error: {col:?}"
    );

    // Connecting without with_framework_models fails Data::verify_models().
    let raw_db = toasty::Db::builder()
        .models(toasty::models!(Item))
        .connect("sqlite::memory:")
        .await
        .expect("connect raw");
    let data = Data::new(raw_db);
    let err = data
        .verify_models()
        .expect_err("unregistered framework model must be caught at startup");
    assert_eq!(
        err.missing_tables(),
        &[
            "cadre_outbox",
            "cadre_flash",
            "cadre_cron_cursors",
            "cadre_cron_ticks",
            "cadre_sessions",
            "cadre_bearer_tokens",
            "cadre_idempotency",
        ]
    );
}

#[tokio::test]
async fn active_tx_guard_catches_db_escape_nested_begin_clears_on_drop_and_supports_savepoints() {
    let conn = connect_memory().await;
    let clock = TestClock::new(Timestamp::new(1_750_000_000, 0).unwrap());
    let data = Data::new(conn).with_clock(clock.clone());
    data.assert_models_registered();
    let errors = ErrorLayer::new(Profile::Development);

    let root = Scope::root();
    let ep_escape = root.lit("escape").post();
    let ep_nested = root.lit("nested").post();
    let ep_drop_recover = root.lit("drop-recover").post();
    let ep_savepoint = root.lit("savepoint").post();

    async fn handle_escape(cx: &Cx) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let _tx = handle.begin().await?;
        // Accidentally calling `db(cx)` while `_tx` is active must fail 500 naming both sites!
        let _leaked = db(cx)?;
        Ok("unreachable")
    }

    async fn handle_nested(cx: &Cx) -> Result<&'static str> {
        let mut h1 = db(cx)?;
        let mut h2 = db(cx)?;
        let _tx1 = h1.begin().await?;
        let _tx2 = h2.begin().await?;
        Ok("unreachable")
    }

    async fn handle_drop_recover(cx: &Cx) -> Result<String> {
        let mut h1 = db(cx)?;
        {
            let mut tx = h1.begin().await?;
            Item::create()
                .tenant_id(TenantId(1))
                .sku("WILL-ROLLBACK".to_owned())
                .version(1)
                .label("transient".to_owned())
                .exec(&mut tx)
                .await?;
            // Drop `tx` without commit -> must rollback AND clear active_tx guard!
        }
        let mut h2 = db(cx)?;
        let items = Item::filter(Item::fields().sku().eq("WILL-ROLLBACK".to_owned()))
            .exec(&mut h2)
            .await?;
        Ok(format!("count={}:ts={}", items.len(), now_utc(cx)?))
    }

    async fn handle_savepoint(cx: &Cx) -> Result<String> {
        let mut handle = db(cx)?;
        let mut tx = handle.begin().await?;
        Item::create()
            .tenant_id(TenantId(1))
            .sku("OUTER-OK".to_owned())
            .version(1)
            .label("outer".to_owned())
            .exec(&mut tx)
            .await?;
        {
            let mut sp = tx.savepoint().await?;
            Item::create()
                .tenant_id(TenantId(1))
                .sku("INNER-ROLLED-BACK".to_owned())
                .version(1)
                .label("inner".to_owned())
                .exec(&mut sp)
                .await?;
            sp.rollback().await?;
        }
        // Outer guard MUST still be active after savepoint dropped/rolled back!
        assert!(
            db(cx).is_err(),
            "outer active-tx guard must remain active after savepoint ends"
        );
        tx.commit().await?;
        Ok("committed".to_owned())
    }

    let router = Router::builder()
        .mount(&data)
        .mount(&errors)
        .mount(ep_escape.route(handle_escape).format(Format::Json))
        .mount(ep_nested.route(handle_nested).format(Format::Json))
        .mount(
            ep_drop_recover
                .route(handle_drop_recover)
                .format(Format::Json),
        )
        .mount(ep_savepoint.route(handle_savepoint).format(Format::Json))
        .build();
    root.assert_all_mounted(&router);
    errors.assert_formats_valid(&router);

    // 1. db(cx) during active tx -> 500 naming both call sites.
    let res_escape = router
        .handle(
            ep_escape
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_escape.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = body_string(res_escape).await;
    assert!(
        body.contains("cannot call `cadre_data::db(cx)`"),
        "got: {body}"
    );
    assert!(body.contains("data.rs:"), "must name call sites: {body}");

    // 2. nested begin during active tx -> 500 naming both call sites.
    let res_nested = router
        .handle(
            ep_nested
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_nested.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = body_string(res_nested).await;
    assert!(body.contains("nested `cadre_data::begin*`"), "got: {body}");

    // 3. Dropped uncommitted Tx rolls back and releases guard, and now_utc reads TestClock.
    let res_recover = router
        .handle(
            ep_drop_recover
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_recover.status(), StatusCode::OK);
    assert_eq!(
        body_string(res_recover).await,
        format!("count=0:ts={}", clock.now_utc())
    );

    // 4. Savepoint rollback keeps outer row, discards inner row, preserves outer guard.
    let res_sp = router
        .handle(
            ep_savepoint
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_sp.status(), StatusCode::OK);
    let mut verify_db = data.db();
    let outer = Item::filter(Item::fields().sku().eq("OUTER-OK".to_owned()))
        .exec(&mut verify_db)
        .await
        .unwrap();
    let inner = Item::filter(Item::fields().sku().eq("INNER-ROLLED-BACK".to_owned()))
        .exec(&mut verify_db)
        .await
        .unwrap();
    assert_eq!(outer.len(), 1);
    assert_eq!(inner.len(), 0);
}

#[tokio::test]
async fn real_sqlite_unique_violation_two_conn_busy_and_outbox_fenced_claim_spike() {
    let (mut db_a, path) = connect_temp_file("concurrency").await;
    let url = format!("sqlite://{}", path.display());
    let models = with_framework_models(toasty::models!(Item)).unwrap();
    let mut db_b = toasty::Db::builder()
        .models(models)
        .connect(&url)
        .await
        .expect("connect second sqlite handle");

    // 1. Real UNIQUE constraint violation is classified via typed rusqlite downcast!
    Item::create()
        .tenant_id(TenantId(1))
        .sku("DUP-SKU".to_owned())
        .version(1)
        .label("first".to_owned())
        .exec(&mut db_a)
        .await
        .unwrap();
    let err = Item::create()
        .tenant_id(TenantId(1))
        .sku("DUP-SKU".to_owned())
        .version(1)
        .label("second".to_owned())
        .exec(&mut db_b)
        .await
        .expect_err("duplicate UNIQUE sku must fail");
    assert!(
        is_unique_violation(&err) && err.is_unique_violation(),
        "expected typed SQLITE_CONSTRAINT_UNIQUE classification, got: {err:?}"
    );
    assert!(!is_busy_or_locked(&err));

    // 2. Real 2-connection BEGIN IMMEDIATE contention classifies as is_busy_or_locked!
    let clock = TestClock::new(Timestamp::new(1_750_000_000, 0).unwrap());
    let mut conn_b = db_b.connection().await.unwrap();
    let _ = toasty::sql::statement("PRAGMA busy_timeout = 0")
        .exec(&mut conn_b)
        .await;

    let mut handle = DatabaseHandle::<PrimaryDb>::new(
        db_a.clone(),
        SharedClock(std::sync::Arc::new(clock.clone())),
    );
    let tx_a = handle.begin().await.unwrap();
    let busy_err = conn_b
        .transaction_builder()
        .mode(toasty_core::driver::operation::TransactionMode::Immediate)
        .begin()
        .await
        .err()
        .expect("second IMMEDIATE writer must hit SQLITE_BUSY with busy_timeout=0");
    assert!(
        is_busy_or_locked(&busy_err) && busy_err.is_busy_or_locked(),
        "expected typed SQLITE_BUSY classification, got: {busy_err:?}"
    );
    tx_a.rollback().await.unwrap();

    // 3. Transactional outbox rollback vs commit + EnqueueOptions validation.
    {
        let mut tx = handle.begin().await.unwrap();
        // Lengthening MAX_AGE is rejected!
        assert!(
            enqueue_with(
                &mut tx,
                &NotifyItemJob {
                    item_id: ItemId(1),
                    note: "too long".into(),
                },
                EnqueueOptions::default().max_age(SignedDuration::from_hours(24)),
            )
            .await
            .is_err()
        );
        // Oversized payload is rejected!
        assert!(
            enqueue(
                &mut tx,
                &NotifyItemJob {
                    item_id: ItemId(1),
                    note: "x".repeat(512),
                },
            )
            .await
            .is_err()
        );
        // Valid enqueue inside rolled-back tx leaves zero rows!
        let _ = enqueue(
            &mut tx,
            &NotifyItemJob {
                item_id: ItemId(1),
                note: "rolled back".into(),
            },
        )
        .await
        .unwrap();
        tx.rollback().await.unwrap();
    }
    let rows_after_rb = OutboxEntry::filter(OutboxEntry::fields().state().eq(OutboxState::Ready))
        .exec(&mut db_b)
        .await
        .unwrap();
    assert_eq!(rows_after_rb.len(), 0);

    // Commit one outbox row with shortened max_age (2h < 12h) and verify M5 fenced transitions!
    let job_id: OutboxId = {
        let mut tx = handle.begin().await.unwrap();
        let id = enqueue_with(
            &mut tx,
            &NotifyItemJob {
                item_id: ItemId(42),
                note: "committed".into(),
            },
            EnqueueOptions::default().max_age(SignedDuration::from_hours(2)),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    };

    let row = OutboxEntry::filter(OutboxEntry::fields().id().eq(job_id))
        .exec(&mut db_b)
        .await
        .unwrap()
        .into_iter()
        .next()
        .expect("committed outbox entry");
    assert_eq!(row.state, OutboxState::Ready);
    assert_eq!(row.generation, 0);
    assert_eq!(row.attempt, 1);
    assert_eq!(row.max_attempts, 3);
    assert_eq!(row.created_at, clock.now_utc());
    assert_eq!(
        row.deadline_utc,
        Some(
            clock
                .now_utc()
                .checked_add(SignedDuration::from_hours(2))
                .unwrap()
        )
    );

    // M5 Fenced-Claim Spike on shipped `cadre_outbox` schema (zero schema changes needed!):
    let now_s = clock.now_utc().to_string();
    let lease_s = clock
        .now_utc()
        .checked_add(SignedDuration::from_secs(30))
        .unwrap()
        .to_string();
    let id_i64 = job_id.get();

    // Claim (ready -> running, generation 0 -> 1) on connection A:
    let claimed = toasty::sql::statement(
        "UPDATE cadre_outbox SET state = ?1, generation = generation + 1, lease_until = ?2 \
         WHERE id = ?3 AND state = ?4 AND generation = ?5 AND run_at <= ?6 \
         AND (deadline_utc IS NULL OR ?6 < deadline_utc)",
    )
    .bind(OutboxState::Running.label())
    .bind(lease_s.clone())
    .bind(id_i64)
    .bind(OutboxState::Ready.label())
    .bind(0_i64)
    .bind(now_s.clone())
    .exec(&mut db_a)
    .await
    .unwrap();
    assert_eq!(claimed, 1);

    // Second claimer racing with stale generation=0 gets 0 rows!
    let raced_claim = toasty::sql::statement(
        "UPDATE cadre_outbox SET state = ?1, generation = generation + 1, lease_until = ?2 \
         WHERE id = ?3 AND state = ?4 AND generation = ?5",
    )
    .bind(OutboxState::Running.label())
    .bind(lease_s)
    .bind(id_i64)
    .bind(OutboxState::Ready.label())
    .bind(0_i64)
    .exec(&mut db_b)
    .await
    .unwrap();
    assert_eq!(raced_claim, 0);

    // Ack after lease expiry fails fence (0 rows)!
    let expired_now = clock
        .now_utc()
        .checked_add(SignedDuration::from_secs(60))
        .unwrap()
        .to_string();
    let stale_ack = toasty::sql::statement(
        "UPDATE cadre_outbox SET state = ?1 \
         WHERE id = ?2 AND generation = ?3 AND state = ?4 AND lease_until > ?5",
    )
    .bind(OutboxState::Done.label())
    .bind(id_i64)
    .bind(1_i64)
    .bind(OutboxState::Running.label())
    .bind(expired_now)
    .exec(&mut db_a)
    .await
    .unwrap();
    assert_eq!(stale_ack, 0);

    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn tx_tracker_blocks_non_tx_login_inside_tx_and_blocks_stage_before_commit() {
    let conn = connect_memory().await;
    let clock = TestClock::new(Timestamp::new(1_750_000_000, 0).unwrap());
    let data = Data::new(conn)
        .with_clock(clock.clone())
        .with_database::<AnalyticsDb>(connect_memory().await);
    let errors = ErrorLayer::new(Profile::Development);
    let auth = Auth::new(FakeAuthBackend, Profile::Test, "test_session").with_clock(clock);

    let root = Scope::root();
    let ep_non_tx_login = root.lit("non-tx-login-inside-tx").post();
    let ep_wrong_db = root.lit("wrong-database").post();
    let ep_stage_early = root.lit("stage-before-commit").post();

    async fn handle_non_tx_login(cx: &Cx) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let _tx = handle.begin().await?;
        // Calling 1-line `Auth::login` inside an open `Tx` MUST fail fast 500!
        Auth::<FakeAuthBackend>::login(cx, &1).await?;
        Ok("unreachable")
    }

    async fn handle_wrong_db(cx: &Cx) -> Result<&'static str> {
        let mut primary = db(cx)?;
        let mut tx = primary.begin().await?;
        let cookie = Auth::<FakeAuthBackend>::login_in_tx(cx, &mut tx, &1).await?;
        tx.rollback().await?;
        let mut analytics = db_for::<AnalyticsDb>(cx)?;
        analytics.begin().await?.commit_and(cookie).await?;
        Ok("unreachable")
    }

    async fn handle_stage_early(cx: &Cx) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let mut tx = handle.begin().await?;
        let cookie = Auth::<FakeAuthBackend>::login_in_tx(cx, &mut tx, &1).await?;
        // Trying to bypass `tx.commit_and(cookie)` with an external witness MUST fail fast 500
        // and stage ZERO cookies!
        cookie.stage_after_external_commit(cadre_data::CommitWitness::for_external_commit())?;
        tx.commit().await?;
        Ok("unreachable")
    }

    let router = Router::builder()
        .mount(&data)
        .mount(&errors)
        .mount(&auth)
        .mount(
            ep_non_tx_login
                .route(handle_non_tx_login)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .mount(
            ep_wrong_db
                .route(handle_wrong_db)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .mount(
            ep_stage_early
                .route(handle_stage_early)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .build();

    let res1 = router
        .handle(
            ep_non_tx_login
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res1.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(res1.headers().get_all(header::SET_COOKIE).iter().count() == 0);
    let body1 = body_string(res1).await;
    assert!(body1.contains("Auth::login_in_tx"), "got: {body1}");

    let wrong_db = router
        .handle(
            ep_wrong_db
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(wrong_db.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!wrong_db.headers().contains_key(header::SET_COOKIE));
    let body = body_string(wrong_db).await;
    assert!(body.contains("commit witness mismatch"), "got: {body}");

    let res2 = router
        .handle(
            ep_stage_early
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res2.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(res2.headers().get_all(header::SET_COOKIE).iter().count() == 0);
    let body2 = body_string(res2).await;
    assert!(body2.contains("tx.commit_and"), "got: {body2}");
}

#[tokio::test]
async fn prism_review_regressions_readonly_sql_fk_outbox_options_exec_one_gt1_and_u64_overflow() {
    let mut conn = connect_memory().await;
    let clock = TestClock::new(Timestamp::new(1_750_000_000, 0).unwrap());

    let item1 = Item::create()
        .tenant_id(TenantId(1))
        .sku("R-01".to_owned())
        .version(1)
        .label("one".to_owned())
        .exec(&mut conn)
        .await
        .unwrap();
    Item::create()
        .tenant_id(TenantId(1))
        .sku("R-02".to_owned())
        .version(1)
        .label("two".to_owned())
        .exec(&mut conn)
        .await
        .unwrap();

    // 1. Real SQLite FOREIGN KEY violation classifies cleanly via typed rusqlite downcast!
    let _ = toasty::sql::statement("PRAGMA foreign_keys = ON")
        .exec(&mut conn)
        .await
        .unwrap();
    let _ = toasty::sql::statement("CREATE TABLE fk_parent (id INTEGER PRIMARY KEY)")
        .exec(&mut conn)
        .await
        .unwrap();
    let _ = toasty::sql::statement(
        "CREATE TABLE fk_child (id INTEGER PRIMARY KEY, parent_id INTEGER NOT NULL REFERENCES fk_parent(id))",
    )
    .exec(&mut conn)
    .await
    .unwrap();
    let fk_err = toasty::sql::statement("INSERT INTO fk_child (id, parent_id) VALUES (1, 999)")
        .exec(&mut conn)
        .await
        .expect_err("missing parent must trigger FOREIGN KEY violation");
    assert!(
        is_foreign_key_violation(&fk_err) && fk_err.is_foreign_key_violation(),
        "expected typed SQLITE_CONSTRAINT_FOREIGNKEY classification, got: {fk_err:?}"
    );
    assert!(!is_unique_violation(&fk_err));

    // 2. Outbox EnqueueOptions::run_at & max_attempts validation (including run_at >= deadline_utc and max_attempts == 0).
    {
        let mut handle = DatabaseHandle::<PrimaryDb>::new(
            conn.clone(),
            SharedClock(std::sync::Arc::new(clock.clone())),
        );
        let mut tx = handle.begin().await.unwrap();
        // run_at >= deadline_utc (12h) must fail closed before insert!
        let bad_run_at = clock
            .now_utc()
            .checked_add(SignedDuration::from_hours(12))
            .unwrap();
        assert!(
            enqueue_with(
                &mut tx,
                &NotifyItemJob {
                    item_id: item1.id,
                    note: "past-deadline".into(),
                },
                EnqueueOptions::default().run_at(bad_run_at),
            )
            .await
            .is_err()
        );
        // max_attempts == 0 must fail closed!
        assert!(
            enqueue_with(
                &mut tx,
                &NotifyItemJob {
                    item_id: item1.id,
                    note: "zero-attempts".into(),
                },
                EnqueueOptions::default().max_attempts(0),
            )
            .await
            .is_err()
        );
        // Valid delayed run_at (< deadline_utc) + custom max_attempts persists exact values!
        let valid_run_at = clock
            .now_utc()
            .checked_add(SignedDuration::from_hours(1))
            .unwrap();
        let id = enqueue_with(
            &mut tx,
            &NotifyItemJob {
                item_id: item1.id,
                note: "scheduled".into(),
            },
            EnqueueOptions::default()
                .run_at(valid_run_at)
                .max_attempts(7),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let saved = OutboxEntry::filter(OutboxEntry::fields().id().eq(id))
            .exec(&mut conn)
            .await
            .unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].run_at, valid_run_at);
        assert_eq!(saved[0].max_attempts, 7);
    }

    // 3. Runtime router checks for:
    //    (a) sql_query(&read_proof, "UPDATE ... RETURNING ...") rejected with zero writes!
    //    (b) exec_one_or fails with 500 when >1 rows match and rolls back!
    //    (c) out-of-range u64::MAX bind rejected before touching SQLite!
    //    (d) duplicate cursor query param returns 400!
    let data = Data::new(conn.clone())
        .with_clock(clock.clone())
        .with_cursor_key([55u8; 32]);
    let errors = ErrorLayer::new(Profile::Development);
    let auth = Auth::new(FakeAuthBackend, Profile::Test, "test_session").with_clock(clock);

    let root = Scope::root();
    let t_scope = root.lit("t").param::<TenantId>("tenant_id");
    let t_policy = cadre_auth::TenantScope::new(&t_scope);
    let ep_mutating_read = t_scope.lit("mutating-read").get();
    let ep_multi_row_cas = t_scope.lit("multi-cas").post();
    let ep_u64_overflow = t_scope.lit("u64-overflow").post();

    async fn handle_mutating_read(cx: &Cx, _tid: TenantId) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let item = Item::filter(Item::fields().tenant_id().eq(TenantId(1)))
            .exec(&mut handle)
            .await?
            .into_iter()
            .next()
            .unwrap();
        let read_proof = Auth::<FakeAuthBackend>::authorize_read(cx, ReadItem, &item)?;
        let _ = sql_query(
            &read_proof,
            "UPDATE test_items SET version = 99 WHERE tenant_id = {tenant} RETURNING id",
        )
        .exec(&mut handle)
        .await?;
        Ok("unreachable")
    }

    async fn handle_multi_row_cas(cx: &Cx, _tid: TenantId) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let mut tx = handle.begin().await?;
        let item = Item::filter(Item::fields().tenant_id().eq(TenantId(1)))
            .exec(&mut tx)
            .await?
            .into_iter()
            .next()
            .unwrap();
        let proof =
            Auth::<FakeAuthBackend>::authorize_in_tx(cx, &mut tx, UpdateItem, &item).await?;
        // Matches BOTH rows (R-01 and R-02) -> exec_one_or MUST error 500 and drop/rollback tx!
        sql(
            &proof,
            "UPDATE test_items SET version = {1} WHERE tenant_id = {tenant}",
        )
        .bind(77_i64)
        .exec_one_or(&mut tx, || CasConflict)
        .await?;
        tx.commit().await?;
        Ok("unreachable")
    }

    async fn handle_u64_overflow(cx: &Cx, _tid: TenantId) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let mut tx = handle.begin().await?;
        let item = Item::filter(Item::fields().tenant_id().eq(TenantId(1)))
            .exec(&mut tx)
            .await?
            .into_iter()
            .next()
            .unwrap();
        let proof =
            Auth::<FakeAuthBackend>::authorize_in_tx(cx, &mut tx, UpdateItem, &item).await?;
        sql(
            &proof,
            "UPDATE test_items SET version = {1} WHERE tenant_id = {tenant} AND id = {2}",
        )
        .bind(u64::MAX)
        .bind(i64::try_from(item.id.0).unwrap())
        .exec_one_or(&mut tx, || CasConflict)
        .await?;
        tx.commit().await?;
        Ok("unreachable")
    }

    let router = Router::builder()
        .mount(&data)
        .mount(&errors)
        .mount(&auth)
        .mount(
            ep_mutating_read
                .route(handle_mutating_read)
                .protected(Guard::Bearer, Access::tenant(&t_policy))
                .format(Format::Json),
        )
        .mount(
            ep_multi_row_cas
                .route(handle_multi_row_cas)
                .protected(Guard::Bearer, Access::tenant(&t_policy))
                .format(Format::Json),
        )
        .mount(
            ep_u64_overflow
                .route(handle_u64_overflow)
                .protected(Guard::Bearer, Access::tenant(&t_policy))
                .format(Format::Json),
        )
        .build();

    let res_mut_read = router
        .handle(
            ep_mutating_read
                .url(TenantId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_mut_read.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let mut_read_body = body_string(res_mut_read).await;
    assert!(mut_read_body.contains("read-only"), "got: {mut_read_body}");

    let res_multi = router
        .handle(
            ep_multi_row_cas
                .url(TenantId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_multi.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let multi_body = body_string(res_multi).await;
    assert!(multi_body.contains("updated 2 rows"), "got: {multi_body}");

    let res_u64 = router
        .handle(
            ep_u64_overflow
                .url(TenantId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(res_u64.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let u64_body = body_string(res_u64).await;
    assert!(u64_body.contains("i64::MAX"), "got: {u64_body}");

    // Verify ZERO rows were mutated by any of the three rejected calls!
    let live_items = Item::filter(Item::fields().tenant_id().eq(TenantId(1)))
        .exec(&mut conn)
        .await
        .unwrap();
    assert!(live_items.iter().all(|i| i.version == 1));
}

#[tokio::test]
async fn proof_bound_tenant_sql_cas_race_and_bound_cursor_pagination() {
    let (mut conn, path) = connect_temp_file("sql_and_cursor").await;
    let clock = TestClock::new(Timestamp::new(1_750_000_000, 0).unwrap());

    // Seed 5 items for tenant 1 and 2 items for tenant 2.
    let mut item1_id = ItemId(1);
    for i in 1..=5_u64 {
        let created = Item::create()
            .tenant_id(TenantId(1))
            .sku(format!("T1-{i:02}"))
            .version(1)
            .label(format!("item-{i}"))
            .exec(&mut conn)
            .await
            .unwrap();
        if i == 1 {
            item1_id = created.id;
        }
    }
    for i in 1..=2_u64 {
        Item::create()
            .tenant_id(TenantId(2))
            .sku(format!("T2-{i:02}"))
            .version(1)
            .label(format!("other-{i}"))
            .exec(&mut conn)
            .await
            .unwrap();
    }

    let data = Data::new(conn.clone())
        .with_clock(clock.clone())
        .with_cursor_key([9u8; 32]);
    let errors = ErrorLayer::new(Profile::Test);
    let auth = Auth::new(FakeAuthBackend, Profile::Test, "test_session").with_clock(clock);

    #[derive(Debug, Deserialize, Serialize, Validate)]
    #[serde(deny_unknown_fields)]
    struct ItemFilter {
        #[serde(default)]
        #[garde(dive)]
        per_page: PerPage<10, 2>,
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct PageDto {
        skus: Vec<String>,
        next_cursor: Option<String>,
    }

    let root = Scope::root();
    let tenant_scope = root.lit("t").param::<TenantId>("tenant_id");
    let ep_list = tenant_scope.lit("items").get();
    let ep_read_sql = tenant_scope.lit("items").param::<u64>("item_id").get();
    let ep_cas = tenant_scope
        .lit("items")
        .param::<u64>("item_id")
        .lit("bump")
        .post();

    async fn handle_list(
        cx: &Cx,
        tenant: TenantId,
        ValidatedQuery(q): ValidatedQuery<Paged<ItemFilter>>,
    ) -> Result<topcoat::router::content::Json<PageDto>> {
        let q = q.into_inner();
        let binding = (tenant, "items-v1", &q.filter, "id", "asc");
        let mut handle = db(cx)?;
        let mut query = Item::filter(Item::fields().tenant_id().eq(tenant))
            .order_by(Item::fields().id().asc())
            .paginate(q.filter.per_page.as_usize());
        if let Some(token) = q.cursor.as_deref() {
            let after = open_cursor(cx, &binding, token)?;
            query = query.after(after);
        }
        let page = query.exec(&mut handle).await?;
        let next = next_cursor(cx, &binding, &page)?;
        Ok(topcoat::router::content::Json(PageDto {
            skus: page.items.into_iter().map(|i| i.sku).collect(),
            next_cursor: next,
        }))
    }

    async fn handle_read_sql(cx: &Cx, (tenant_id, item_id): (TenantId, u64)) -> Result<String> {
        let mut handle = db(cx)?;
        let item = Item::filter(Item::fields().tenant_id().eq(tenant_id))
            .filter(Item::fields().id().eq(ItemId(item_id)))
            .exec(&mut handle)
            .await?
            .into_iter()
            .next()
            .unwrap();
        let read_proof = Auth::<FakeAuthBackend>::authorize_read(cx, ReadItem, &item)?;
        let rows = sql_query(
            &read_proof,
            "SELECT sku FROM test_items WHERE tenant_id = {tenant} AND id = {1}",
        )
        .bind(i64::try_from(item_id).unwrap())
        .exec(&mut handle)
        .await?;
        Ok(format!("rows={}", rows.len()))
    }

    async fn handle_cas(
        cx: &Cx,
        (tenant_id, item_id): (TenantId, u64),
        body: Body,
    ) -> Result<&'static str> {
        let expected_ver: i64 =
            String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec())
                .unwrap()
                .trim()
                .parse()
                .unwrap();
        let mut handle = db(cx)?;
        let mut tx = handle.begin().await?;
        let item = Item::filter(Item::fields().tenant_id().eq(tenant_id))
            .filter(Item::fields().id().eq(ItemId(item_id)))
            .exec(&mut tx)
            .await?
            .into_iter()
            .next()
            .unwrap();
        let proof =
            Auth::<FakeAuthBackend>::authorize_in_tx(cx, &mut tx, UpdateItem, &item).await?;
        sql(
            &proof,
            "UPDATE test_items SET version = {1} WHERE tenant_id = {tenant} AND id = {2} AND version = {3}",
        )
        .bind(expected_ver + 1)
        .bind(i64::try_from(item_id).unwrap())
        .bind(expected_ver)
        .exec_one_or(&mut tx, || CasConflict)
        .await?;
        tx.commit().await?;
        Ok("bumped")
    }

    let tenant_policy = cadre_auth::TenantScope::new(&tenant_scope);
    let router = Router::builder()
        .mount(&data)
        .mount(&errors)
        .mount(&auth)
        .mount(
            ep_list
                .route(handle_list)
                .protected(Guard::Bearer, Access::tenant(&tenant_policy))
                .format(Format::Json),
        )
        .mount(
            ep_read_sql
                .route(handle_read_sql)
                .protected(Guard::Bearer, Access::tenant(&tenant_policy))
                .format(Format::Json),
        )
        .mount(
            ep_cas
                .route(handle_cas)
                .protected(Guard::Bearer, Access::tenant(&tenant_policy))
                .format(Format::Json),
        )
        .build();
    root.assert_all_mounted(&router);
    auth.assert_policies_valid(&router);
    errors.assert_formats_valid(&router);

    // 1. Page through all 5 items in tenant 1 (per_page=2 -> 2, 2, 1):
    let mut collected = Vec::new();
    let mut cursor: Option<String> = None;
    let mut saved_t1_cursor = String::new();
    loop {
        let uri = match &cursor {
            Some(c) => format!("https://app.test/t/1/items?per_page=2&cursor={c}"),
            None => "https://app.test/t/1/items?per_page=2".to_owned(),
        };
        let res = router
            .handle(
                Request::builder()
                    .method(Method::GET)
                    .uri(&uri)
                    .header(header::HOST, "app.test")
                    .header(header::AUTHORIZATION, "Bearer tok")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status(), StatusCode::OK);
        let page: PageDto = serde_json::from_str(&body_string(res).await).unwrap();
        collected.extend(page.skus);
        if saved_t1_cursor.is_empty()
            && let Some(c) = &page.next_cursor
        {
            saved_t1_cursor = c.clone();
        }
        if page.next_cursor.is_none() {
            break;
        }
        cursor = page.next_cursor;
    }
    assert_eq!(collected, vec!["T1-01", "T1-02", "T1-03", "T1-04", "T1-05"]);

    // 2. Replaying tenant 1's cursor on tenant 2 -> 400 Bad Request!
    let cross_tenant = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "https://app.test/t/2/items?per_page=2&cursor={saved_t1_cursor}"
                ))
                .header(header::HOST, "app.test")
                .header(header::AUTHORIZATION, "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(cross_tenant.status(), StatusCode::BAD_REQUEST);

    // 3. Replaying cursor with different per_page -> 400 Bad Request!
    let diff_per_page = router
        .handle(
            Request::builder()
                .method(Method::GET)
                .uri(format!(
                    "https://app.test/t/1/items?per_page=3&cursor={saved_t1_cursor}"
                ))
                .header(header::HOST, "app.test")
                .header(header::AUTHORIZATION, "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(diff_per_page.status(), StatusCode::BAD_REQUEST);

    // 4. Out-of-bounds per_page=0 or per_page=11 -> 400 Bad Request!
    for bad_pp in ["0", "11"] {
        let res = router
            .handle(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("https://app.test/t/1/items?per_page={bad_pp}"))
                    .header(header::HOST, "app.test")
                    .header(header::AUTHORIZATION, "Bearer tok")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "per_page={bad_pp}");
    }

    // 5. A read action may bind the tenant in a query.
    let read_res = router
        .handle(
            ep_read_sql
                .url((TenantId(1), item1_id.0))
                .unwrap()
                .request("https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(read_res.status(), StatusCode::OK);
    assert_eq!(body_string(read_res).await, "rows=1");

    // 6. Proof-bound CAS succeeds on version=1, and stale version=1 fails cleanly!
    let cas_ok = router
        .handle(
            ep_cas
                .url((TenantId(1), item1_id.0))
                .unwrap()
                .request("https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::from("1"))
                .unwrap(),
        )
        .await;
    assert_eq!(cas_ok.status(), StatusCode::OK);

    let cas_stale = router
        .handle(
            ep_cas
                .url((TenantId(1), item1_id.0))
                .unwrap()
                .request("https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::from("1"))
                .unwrap(),
        )
        .await;
    assert_eq!(cas_stale.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn prg_flash_two_connection_sqlite_atomic_consume_once_recipient_destination_expiry_and_sensitive_strip()
 {
    fn extract_cookie_pair(res: &Response, name: &str) -> Option<String> {
        for val in res.headers().get_all(header::SET_COOKIE) {
            let s = val.to_str().ok()?;
            let pair = s.split(';').next()?.trim();
            if pair.starts_with(&format!("{name}=")) {
                return Some(pair.to_owned());
            }
        }
        None
    }

    #[derive(Deserialize, Validate)]
    struct ContactForm {
        #[garde(email)]
        email: String,
        #[garde(length(min = 5))]
        note: String,
        #[garde(length(min = 8))]
        password: String,
    }

    impl Flashable for ContactForm {
        fn write_flash_old_input(&self, out: &mut FlashOldInput) {
            out.insert("email", &self.email);
            out.insert("note", &self.note);
            // Deliberately try to leak sensitive fields -> FlashOldInput MUST strip all of them!
            out.insert("password", &self.password);
            out.insert("api_token", "sk_live_secret");
            out.insert("_csrf", "csrf_secret");
        }
    }

    let (db_a, path) = connect_temp_file("prg_flash").await;
    let url = format!("sqlite://{}", path.display());
    let models = with_framework_models(toasty::models!(Item)).unwrap();
    let db_b = toasty::Db::builder()
        .models(models)
        .connect(&url)
        .await
        .expect("connect second sqlite handle");

    let clock = TestClock::new(Timestamp::new(1_750_000_000, 0).unwrap());
    let key = [77u8; 32];

    let build_router = |conn: toasty::Db, clk: TestClock| {
        let data = Data::new(conn.clone()).with_clock(clk.clone());
        let flash = Flash::new(ToastyFlashStore::new(conn), Profile::Test)
            .with_clock(clk.clone())
            .with_key(key)
            .with_ttl(SignedDuration::from_secs(120));
        let auth = Auth::new(FakeAuthBackend, Profile::Test, "test_session").with_clock(clk);
        let errors = ErrorLayer::new(Profile::Development);

        let root = Scope::root();
        let ep_form = root.lit("contact").get();
        let ep_other = root.lit("other").get();
        let ep_submit = root.lit("contact").post();
        let ep_flash_in_tx = root.lit("flash-in-tx").post();

        async fn show_form(cx: &Cx) -> Result<String> {
            let msg = flash_message(cx).unwrap_or("");
            let email = flash_old(cx, "email");
            let note = flash_old(cx, "note");
            let pwd = flash_old(cx, "password");
            let tok = flash_old(cx, "api_token");
            let csrf = flash_old(cx, "_csrf");
            let email_errs = flash_field_errors(cx, "email").len();
            let note_errs = flash_field_errors(cx, "note").len();
            Ok(format!(
                "msg={msg}|email={email}|note={note}|pwd={pwd}|tok={tok}|csrf={csrf}|errs={email_errs},{note_errs}"
            ))
        }

        async fn show_other(cx: &Cx) -> Result<String> {
            Ok(format!("other_email={}", flash_old(cx, "email")))
        }

        async fn submit_form(
            cx: &Cx,
            target: cadre_route::Endpoint<cadre_route::Get>,
            form: FlashForm<ContactForm>,
        ) -> Result<topcoat::router::error::SeeOther> {
            match form.validate() {
                Ok(_valid) => {
                    Flash::put_redirect(cx, target.url_static(), FlashPayload::message("Saved!"))
                        .await
                }
                Err(invalid) => Flash::redirect_invalid(cx, target.url_static(), invalid).await,
            }
        }

        async fn flash_inside_tx(
            cx: &Cx,
            target: cadre_route::Endpoint<cadre_route::Get>,
        ) -> Result<topcoat::router::error::SeeOther> {
            let mut handle = db(cx)?;
            let _tx = handle.begin().await?;
            Flash::put_redirect(cx, target.url_static(), FlashPayload::message("bad")).await
        }

        let router = Router::builder()
            .mount(&data)
            .mount(&errors)
            .mount(&flash)
            .mount(&auth)
            .mount(
                ep_form
                    .route(show_form)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                ep_other
                    .route(show_other)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                ep_submit
                    .route_with(ep_form.clone(), submit_form)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .mount(
                ep_flash_in_tx
                    .route_with(ep_form.clone(), flash_inside_tx)
                    .protected(Guard::None, Access::Public)
                    .format(Format::Html),
            )
            .build();
        (router, ep_form, ep_other, ep_submit, ep_flash_in_tx)
    };

    let (router_a, ep_form, ep_other, ep_submit, ep_flash_in_tx) =
        build_router(db_a.clone(), clock.clone());
    let (router_b, _, _, _, _) = build_router(db_b.clone(), clock.clone());

    // 1. Invalid guest form POST -> 303 See Other with __Host-cadre_guest + __Host-cadre_flash cookies.
    let post_res = router_a
        .handle(
            ep_submit
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "email=not-an-email&note=hi&password=super-secret-password",
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(post_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(post_res.headers()[header::LOCATION], "/contact");
    let guest_cookie =
        extract_cookie_pair(&post_res, "__Host-cadre_guest").expect("signed guest cookie");
    let flash_cookie =
        extract_cookie_pair(&post_res, "__Host-cadre_flash").expect("sealed flash nonce cookie");
    // Sensitive payload MUST NOT be inside the cookie itself!
    assert!(!flash_cookie.contains("not-an-email"));
    assert!(!flash_cookie.contains("super-secret-password"));
    let cookie_hdr = format!("{guest_cookie}; {flash_cookie}");

    // 2. Wrong destination GET /other discloses NOTHING and does NOT delete the DB entry!
    let other_res = router_a
        .handle(
            ep_other
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &cookie_hdr)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(other_res.status(), StatusCode::OK);
    assert_eq!(body_string(other_res).await, "other_email=");

    // 3. Wrong recipient (missing guest cookie) on GET /contact discloses NOTHING and preserves the entry!
    let wrong_recipient = router_a
        .handle(
            ep_form
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, &flash_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(wrong_recipient.status(), StatusCode::OK);
    assert_eq!(
        body_string(wrong_recipient).await,
        "msg=|email=|note=|pwd=|tok=|csrf=|errs=0,0"
    );

    // 4. Two concurrent GET /contact requests across TWO independent SQLite connections:
    //    EXACTLY ONE wins disclosure, the other gets empty (at-most-once K18)!
    let req1 = ep_form
        .url_static()
        .request("https://app.test")
        .header(header::COOKIE, &cookie_hdr)
        .body(Body::empty())
        .unwrap();
    let req2 = ep_form
        .url_static()
        .request("https://app.test")
        .header(header::COOKIE, &cookie_hdr)
        .body(Body::empty())
        .unwrap();
    let (r1, r2) = tokio::join!(router_a.handle(req1), router_b.handle(req2));
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r2.status(), StatusCode::OK);
    let b1 = body_string(r1).await;
    let b2 = body_string(r2).await;

    let expected_disclosed = "msg=|email=not-an-email|note=hi|pwd=|tok=|csrf=|errs=1,1";
    let expected_empty = "msg=|email=|note=|pwd=|tok=|csrf=|errs=0,0";
    assert!(
        (b1 == expected_disclosed && b2 == expected_empty)
            || (b2 == expected_disclosed && b1 == expected_empty),
        "expected exactly ONE concurrent disclosure with sensitive fields stripped; b1={b1}, b2={b2}"
    );

    // 5. Expiry via TestClock: a flash entry expired past TTL (120s) discloses nothing!
    let post2 = router_a
        .handle(
            ep_submit
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::COOKIE, &guest_cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "email=good%40test.dev&note=valid+note&password=long-enough-pw",
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(post2.status(), StatusCode::SEE_OTHER);
    let flash2 = extract_cookie_pair(&post2, "__Host-cadre_flash").unwrap();
    clock.advance(SignedDuration::from_secs(120));
    let expired_get = router_a
        .handle(
            ep_form
                .url_static()
                .request("https://app.test")
                .header(header::COOKIE, format!("{guest_cookie}; {flash2}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(body_string(expired_get).await, expected_empty);

    // 6. Calling Flash::put_redirect while a Tx is open fails closed 500!
    let in_tx_res = router_a
        .handle(
            ep_flash_in_tx
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(in_tx_res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body_string(in_tx_res).await.contains("Flash::put_redirect"));

    // 7. Mounting Flash AFTER Auth (outside CookieLayer) fails closed 500 naming exact fix!
    let bad_flash = Flash::new(ToastyFlashStore::new(db_a.clone()), Profile::Test).with_key(key);
    let bad_auth = Auth::new(FakeAuthBackend, Profile::Test, "test_session");
    let bad_errors = ErrorLayer::new(Profile::Development);
    let bad_ep = Scope::root().lit("misordered").get();
    async fn noop(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    let bad_router = Router::builder()
        .mount(&bad_errors)
        .mount(&bad_auth)
        .mount(&bad_flash)
        .mount(
            bad_ep
                .route(noop)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .build();
    let misordered = bad_router
        .handle(
            bad_ep
                .url_static()
                .request("https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(misordered.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        body_string(misordered)
            .await
            .contains("mount `.mount(&flash)` BEFORE `.mount(&auth)`")
    );

    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn deep_audit_commit_coupled_session_tx_bound_proof_flash_purge_sql_guard_and_cadre_app() {
    use cadre_data::{CadreApp, ConstraintKind, FlashEntry, classify_constraint};

    let mut conn = connect_memory().await;
    let clock = TestClock::new(Timestamp::new(1_760_000_000, 0).unwrap());

    let item = Item::create()
        .tenant_id(TenantId(1))
        .sku("SKU-A-1".to_owned())
        .version(1)
        .label("alpha".to_owned())
        .exec(&mut conn)
        .await
        .unwrap();

    // 1. ConstraintKind tri-state classification on real SQLite unique violation!
    let dup_err = Item::create()
        .tenant_id(TenantId(1))
        .sku("SKU-A-1".to_owned())
        .version(1)
        .label("dup".to_owned())
        .exec(&mut conn)
        .await
        .unwrap_err();
    assert_eq!(classify_constraint(&dup_err), ConstraintKind::Unique);

    // 2. Bounded ToastyFlashStore: expired rows purged opportunistically on put() + purge_expired!
    let fstore = ToastyFlashStore::new(conn.clone());
    let t0 = clock.now_utc();
    for i in 0..5_u32 {
        cadre_forms::FlashStore::put(
            &fstore,
            cadre_forms::NewFlashEntry {
                nonce_hash: format!("old-{i}"),
                recipient_hash: "guest".to_owned(),
                destination: "/".to_owned(),
                payload_json: "{}".to_owned(),
                expires_at: t0.checked_add(SignedDuration::from_secs(60)).unwrap(),
                created_at: t0,
            },
        )
        .await
        .unwrap();
    }
    clock.advance(SignedDuration::from_secs(120));
    let t1 = clock.now_utc();
    // Next put() opportunistically cleans all 5 expired rows, keeping row count bounded to 1!
    cadre_forms::FlashStore::put(
        &fstore,
        cadre_forms::NewFlashEntry {
            nonce_hash: "fresh-1".to_owned(),
            recipient_hash: "guest".to_owned(),
            destination: "/".to_owned(),
            payload_json: "{}".to_owned(),
            expires_at: t1.checked_add(SignedDuration::from_secs(60)).unwrap(),
            created_at: t1,
        },
    )
    .await
    .unwrap();
    let remaining = FlashEntry::all().exec(&mut conn).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].nonce_hash, "fresh-1");
    let purged = fstore
        .purge_expired(t1.checked_add(SignedDuration::from_secs(60)).unwrap())
        .await
        .unwrap();
    assert_eq!(purged, 1);

    // 3. CadreApp in Profile::Production without explicit keys fails build() naming BOTH missing keys!
    async fn handle_pong(_cx: &Cx) -> Result<&'static str> {
        Ok("pong")
    }
    let prod_root = Scope::root();
    let prod_ep = prod_root.lit("ping").get();
    let prod_err = match CadreApp::new(conn.clone(), Profile::Production)
        .with_public_origin(cadre_core::PublicOrigin::parse("https://app.test").unwrap())
        .with_auth(|_| FakeAuthBackend, "test_session")
        .mount(
            prod_ep
                .route(handle_pong)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .verify_scope(&prod_root)
        .build()
    {
        Ok(_) => panic!("Production without cursor/flash keys must fail build"),
        Err(err) => err,
    };
    let prod_msg = prod_err.to_string();
    assert!(
        prod_msg.contains("Data::with_cursor_key"),
        "got: {prod_msg}"
    );
    assert!(prod_msg.contains("Flash::with_key"), "got: {prod_msg}");

    // 4. CadreApp with `.with_clock` called AFTER `.with_auth` still shares the clock and wires
    //    DataErrorMapper + canonical layer order + commit-coupled SessionCookie + tx-bound Proof!
    let root = Scope::root();
    let t_scope = root.lit("t").param::<TenantId>("tenant_id");
    let t_policy = cadre_auth::TenantScope::new(&t_scope);
    let ep_flash_before_commit = root.lit("flash-before-commit").post();
    let ep_cross_tx_cookie = root.lit("cross-tx-cookie").post();
    let ep_savepoint_cookie = root.lit("savepoint-cookie").post();
    let ep_stale_proof = t_scope.lit("stale-proof").post();
    let ep_replace_fn = t_scope.lit("replace-fn").get();
    let ep_select_into = t_scope.lit("select-into").get();
    let ep_for_update = t_scope.lit("for-update").get();
    let ep_uncaught_unique = root.lit("uncaught-unique").post();
    let ep_landing = root.lit("landing").get();

    async fn handle_landing(_cx: &Cx) -> Result<&'static str> {
        Ok("ok")
    }
    async fn handle_flash_before_commit(
        cx: &Cx,
        target: cadre_route::RouteUrl<cadre_route::Get>,
    ) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let mut tx = handle.begin().await?;
        let cookie = Auth::<FakeAuthBackend>::login_in_tx(cx, &mut tx, &1).await?;
        tx.commit().await?; // committed without staging cookie (pending_transition STILL true!)
        // Flash BEFORE cookie is staged MUST fail fast!
        let _ = Flash::put_redirect(cx, target, FlashPayload::message("lost")).await?;
        drop(cookie);
        Ok("unreachable")
    }
    async fn handle_cross_tx_cookie(cx: &Cx) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let mut tx1 = handle.begin().await?;
        let cookie_from_tx1 = Auth::<FakeAuthBackend>::login_in_tx(cx, &mut tx1, &1).await?;
        tx1.rollback().await?;
        let tx2 = handle.begin().await?;
        // Passing cookie from rolled-back tx1 into tx2.commit_and MUST fail closed!
        tx2.commit_and(cookie_from_tx1).await?;
        Ok("unreachable")
    }
    async fn handle_savepoint_cookie(cx: &Cx) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let mut tx = handle.begin().await?;
        let mut sp = tx.savepoint().await?;
        // Minting SessionCookie inside a savepoint MUST fail closed!
        let _c = Auth::<FakeAuthBackend>::login_in_tx(cx, &mut sp, &1).await?;
        Ok("unreachable")
    }
    async fn handle_stale_proof(cx: &Cx, _tid: TenantId, item: Item) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let mut tx1 = handle.begin().await?;
        let proof =
            Auth::<FakeAuthBackend>::authorize_in_tx(cx, &mut tx1, UpdateItem, &item).await?;
        tx1.commit().await?;
        // Reusing proof from committed tx1 inside tx2 MUST fail closed!
        let mut tx2 = handle.begin().await?;
        sql(
            &proof,
            "UPDATE test_items SET version = 99 WHERE tenant_id = {tenant}",
        )
        .exec(&mut tx2)
        .await?;
        tx2.commit().await?;
        Ok("unreachable")
    }
    async fn handle_replace_fn(cx: &Cx, tid: TenantId) -> Result<String> {
        let mut handle = db(cx)?;
        let it = Item::filter(Item::fields().tenant_id().eq(tid))
            .exec(&mut handle)
            .await?
            .into_iter()
            .next()
            .unwrap();
        let rp = Auth::<FakeAuthBackend>::authorize_read(cx, ReadItem, &it)?;
        // SQLite read-only string function `replace(...)` MUST be allowed!
        let rows = sql_query(
            &rp,
            "SELECT replace(sku, '-', '_') FROM test_items WHERE tenant_id = {tenant}",
        )
        .exec(&mut handle)
        .await?;
        Ok(format!("rows={}", rows.len()))
    }
    async fn handle_select_into(cx: &Cx, tid: TenantId) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let it = Item::filter(Item::fields().tenant_id().eq(tid))
            .exec(&mut handle)
            .await?
            .into_iter()
            .next()
            .unwrap();
        let rp = Auth::<FakeAuthBackend>::authorize_read(cx, ReadItem, &it)?;
        let _ = sql_query(
            &rp,
            "SELECT sku INTO evil_copy FROM test_items WHERE tenant_id = {tenant}",
        )
        .exec(&mut handle)
        .await?;
        Ok("unreachable")
    }
    async fn handle_for_update(cx: &Cx, tid: TenantId) -> Result<&'static str> {
        let mut handle = db(cx)?;
        let it = Item::filter(Item::fields().tenant_id().eq(tid))
            .exec(&mut handle)
            .await?
            .into_iter()
            .next()
            .unwrap();
        let rp = Auth::<FakeAuthBackend>::authorize_read(cx, ReadItem, &it)?;
        let _ = sql_query(
            &rp,
            "SELECT sku FROM test_items WHERE tenant_id = {tenant} FOR UPDATE",
        )
        .exec(&mut handle)
        .await?;
        Ok("unreachable")
    }
    async fn handle_uncaught_unique(cx: &Cx) -> Result<&'static str> {
        let mut handle = db(cx)?;
        Item::create()
            .tenant_id(TenantId(1))
            .sku("SKU-A-1".to_owned())
            .version(1)
            .label("dup".to_owned())
            .exec(&mut handle)
            .await?;
        Ok("unreachable")
    }

    let router = CadreApp::new(conn.clone(), Profile::Test)
        .with_auth(|_| FakeAuthBackend, "test_session")
        .with_clock(clock.clone())
        .mount(
            ep_landing
                .route(handle_landing)
                .protected(Guard::None, Access::Public)
                .format(Format::Html),
        )
        .mount(
            ep_flash_before_commit
                .route_with(ep_landing.url_static(), handle_flash_before_commit)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .mount(
            ep_cross_tx_cookie
                .route(handle_cross_tx_cookie)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .mount(
            ep_savepoint_cookie
                .route(handle_savepoint_cookie)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .mount(
            ep_stale_proof
                .route_with(item.clone(), handle_stale_proof)
                .protected(Guard::Bearer, Access::tenant(&t_policy))
                .format(Format::Json),
        )
        .mount(
            ep_replace_fn
                .route(handle_replace_fn)
                .protected(Guard::Bearer, Access::tenant(&t_policy))
                .format(Format::Json),
        )
        .mount(
            ep_select_into
                .route(handle_select_into)
                .protected(Guard::Bearer, Access::tenant(&t_policy))
                .format(Format::Json),
        )
        .mount(
            ep_for_update
                .route(handle_for_update)
                .protected(Guard::Bearer, Access::tenant(&t_policy))
                .format(Format::Json),
        )
        .mount(
            ep_uncaught_unique
                .route(handle_uncaught_unique)
                .protected(Guard::None, Access::Public)
                .format(Format::Json),
        )
        .verify_scope(&root)
        .build_or_panic();

    // Flash before SessionCookie commit fails closed (500)!
    let r_flash_early = router
        .handle(
            ep_flash_before_commit
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r_flash_early.status(), StatusCode::INTERNAL_SERVER_ERROR);

    // Cross-tx rolled-back cookie fails closed (500) with ZERO Set-Cookie!
    let r_cross_tx = router
        .handle(
            ep_cross_tx_cookie
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r_cross_tx.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        r_cross_tx
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .count(),
        0
    );

    // Savepoint SessionCookie fails closed (500)!
    let r_sp = router
        .handle(
            ep_savepoint_cookie
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r_sp.status(), StatusCode::INTERNAL_SERVER_ERROR);

    // Stale Proof from tx1 reused in tx2 fails closed (500) with ZERO writes!
    let r_stale = router
        .handle(
            ep_stale_proof
                .url(TenantId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r_stale.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let check_item = Item::filter(Item::fields().id().eq(item.id))
        .exec(&mut conn)
        .await
        .unwrap();
    assert_eq!(check_item[0].version, 1, "stale proof must never mutate DB");

    // SQL read-only lexer allows `SELECT replace(...)` and rejects `INTO` and `FOR UPDATE`!
    let r_rep = router
        .handle(
            ep_replace_fn
                .url(TenantId(1))
                .unwrap()
                .request("https://app.test")
                .header(header::AUTHORIZATION, "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r_rep.status(), StatusCode::OK);
    assert_eq!(body_string(r_rep).await, "rows=1");

    for bad_ep in [&ep_select_into, &ep_for_update] {
        let r = router
            .handle(
                bad_ep
                    .url(TenantId(1))
                    .unwrap()
                    .request("https://app.test")
                    .header(header::AUTHORIZATION, "Bearer tok")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    // Built-in DataErrorMapper turns uncaught SQLite unique violation into 409 Conflict!
    let r_uniq = router
        .handle(
            ep_uncaught_unique
                .url_static()
                .request("https://app.test")
                .header(header::ORIGIN, "https://app.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r_uniq.status(), StatusCode::CONFLICT);
}

fn boundary_signing_config() -> cadre_data::SignedUrlConfig {
    use cadre_auth::SignedUrlKeyRing;
    use cadre_core::Secret;

    cadre_data::SignedUrlConfig::new(
        "data-tests",
        SignedUrlKeyRing::new("active", Secret::new([7; 32])).unwrap(),
        SignedDuration::from_mins(5),
    )
    .unwrap()
}

#[tokio::test]
async fn production_requires_public_origin_without_signed_urls() {
    use cadre_data::{CadreApp, StartupErrors};

    let conn = connect_memory().await;
    let errors: StartupErrors = CadreApp::new(conn, Profile::Production)
        .without_flash()
        .with_cursor_key([1; 32])
        .build()
        .err()
        .expect("production requires an origin even without signed URLs");
    assert!(
        matches!(errors.errors(), [error] if error.contains("HTTPS public origin") && error.contains("CadreApp::with_public_origin"))
    );
}

#[tokio::test]
async fn app_validates_public_origin_and_signed_url_dependencies() {
    use cadre_data::{CadreApp, HstsPolicy, PublicOrigin};

    let conn = connect_memory().await;
    let app = || {
        CadreApp::new(conn.clone(), Profile::Production)
            .without_flash()
            .with_cursor_key([1; 32])
    };
    let auth = || app().with_auth(|_| FakeAuthBackend, "boundary_session");
    let signing = boundary_signing_config();

    let origin = PublicOrigin::parse("https://app.test").unwrap();
    assert!(auth().with_public_origin(origin.clone()).build().is_ok());
    let errors = auth()
        .with_public_origin(PublicOrigin::parse("http://app.test").unwrap())
        .with_signed_urls(signing.clone())
        .build()
        .err()
        .expect("production rejects an HTTP origin");
    assert!(errors.to_string().contains("public origin"));
    assert!(errors.to_string().contains("HTTPS"));

    assert!(
        auth()
            .with_signed_urls(signing.clone())
            .build()
            .err()
            .expect("production signing requires an origin")
            .to_string()
            .contains("HTTPS public origin")
    );
    assert!(
        app()
            .with_signed_urls(signing.clone())
            .with_public_origin(origin.clone())
            .build()
            .err()
            .expect("signing requires auth")
            .to_string()
            .contains("with_auth")
    );

    async fn ok(_: &Cx) -> Result<&'static str> {
        Ok("ok")
    }

    let router = auth()
        .with_public_origin(origin)
        .with_signed_urls(signing)
        .with_hsts_policy(HstsPolicy::Enabled {
            max_age_secs: 86400,
            include_subdomains: true,
        })
        .mount(
            Scope::root()
                .lit("public")
                .get()
                .route(ok)
                .protected(Guard::None, Access::Public)
                .format(Format::Html),
        )
        .build_or_panic();
    let response = router
        .handle(
            Request::get("https://app.test/public")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::STRICT_TRANSPORT_SECURITY],
        "max-age=86400; includeSubDomains"
    );
}

#[tokio::test]
async fn app_applies_signed_headers_to_successes_and_rendered_errors_in_either_builder_order() {
    use cadre_auth::{PasswordHasherConfig, sign_url};
    use cadre_data::{
        CadreApp, LocalRateLimiter, PasswordHasher, PublicOrigin, RateLimiter, password_hasher,
        public_origin, rate_limiter,
    };
    use std::sync::Arc;

    async fn signed(
        cx: &Cx,
        (origin, limiter): (PublicOrigin, Arc<dyn RateLimiter>),
    ) -> Result<Response> {
        assert_eq!(public_origin(cx), Some(&origin));
        assert!(Arc::ptr_eq(rate_limiter(cx).unwrap(), &limiter));
        let hash = password_hasher(cx).unwrap().hash_password("test").await?;
        assert!(hash.starts_with("$argon2id$"));
        Ok(Response::builder()
            .header(header::REFERRER_POLICY, "unsafe-url")
            .header(header::CACHE_CONTROL, "public")
            .body(Body::from("signed download"))?)
    }

    let conn = connect_memory().await;
    let clock = TestClock::new("2026-01-01T00:00:00Z".parse().unwrap());
    let signing = boundary_signing_config();
    let origin = PublicOrigin::parse("https://app.test").unwrap();
    let limiter: Arc<dyn RateLimiter> = Arc::new(LocalRateLimiter::new(Arc::new(clock.clone())));
    let hasher = PasswordHasher::new(PasswordHasherConfig::fast_for_test()).unwrap();

    for auth_first in [true, false] {
        let app = CadreApp::new(conn.clone(), Profile::Test)
            .without_flash()
            .with_public_origin(origin.clone())
            .with_password_hasher(hasher.clone())
            .with_rate_limiter(limiter.clone());
        let app = if auth_first {
            app.with_auth(|_| FakeAuthBackend, "boundary_session")
                .with_signed_urls(signing.clone())
        } else {
            app.with_signed_urls(signing.clone())
                .with_auth(|_| FakeAuthBackend, "boundary_session")
        };
        let router = app
            .with_clock(clock.clone())
            .mount(
                Scope::root()
                    .lit("download")
                    .get()
                    .route_with((origin.clone(), limiter.clone()), signed)
                    .protected(Guard::None, Access::signed_url("download"))
                    .format(Format::Json),
            )
            .build_or_panic();

        let href = sign_url(
            &signing,
            &clock,
            Method::GET,
            "download",
            "/download",
            SignedDuration::from_secs(30),
        )
        .unwrap();
        for (target, status) in [
            (href.to_string(), StatusCode::OK),
            ("/download".into(), StatusCode::FORBIDDEN),
        ] {
            let response = router
                .handle(
                    Request::get(format!("{origin}{target}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            assert_eq!(response.status(), status);
            for (name, value) in [
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::REFERRER_POLICY, "no-referrer"),
                (header::CACHE_CONTROL, "private, no-store"),
            ] {
                assert_eq!(
                    response.headers().get_all(name).iter().collect::<Vec<_>>(),
                    [value]
                );
            }
        }
    }
}

#[tokio::test]
async fn app_guards_runtime_before_raw_layers_and_limits_on_both_sides_of_auth() {
    use cadre_data::{CadreApp, LimitKey, PublicOrigin, RateLimit, RouteLimitExt};
    use std::{
        num::NonZeroU32,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };
    use topcoat::router::{LayerFn, RemoteAddr, TrustedProxies, request::client_ip};

    async fn limited(cx: &Cx) -> Result<&'static str> {
        assert_eq!(client_ip(cx).unwrap().to_string(), "198.51.100.9");
        Ok("admitted")
    }

    let clock = TestClock::new("2026-01-01T00:00:00Z".parse().unwrap());
    let raw_calls = Arc::new(AtomicUsize::new(0));
    let router = CadreApp::new(connect_memory().await, Profile::Test)
        .without_flash()
        .with_auth(|_| FakeAuthBackend, "boundary_session")
        .with_clock(clock.clone())
        .with_public_origin(PublicOrigin::parse("https://app.test").unwrap())
        .with_trusted_proxies(TrustedProxies::new().networks(["192.0.2.0/24"]))
        .mount(
            Scope::root()
                .lit("limited")
                .get()
                .route(limited)
                .protected(Guard::Bearer, Access::Authenticated)
                .format(Format::Json)
                .pre_auth_rate_limited("boundary", RateLimit::per_min(NonZeroU32::new(2).unwrap()))
                .rate_limited(
                    "boundary",
                    RateLimit::per_min(NonZeroU32::MIN).by(LimitKey::ApiToken),
                ),
        )
        .mount_raw({
            let raw_calls = raw_calls.clone();
            move |builder| {
                builder.layer(
                    LayerFn::new(None::<&str>, |cx, body, next| {
                        topcoat::context::context::<Arc<AtomicUsize>>(cx)
                            .fetch_add(1, Ordering::SeqCst);
                        next.run(cx, body)
                    })
                    .with(raw_calls),
                )
            }
        })
        .build_or_panic();

    let request = || {
        Request::get("https://app.test/limited")
            .extension(RemoteAddr("192.0.2.1:1234".parse().unwrap()))
            .header("x-forwarded-for", "198.51.100.9")
    };
    let denied = router
        .handle(
            request()
                .header(header::SEC_WEBSOCKET_PROTOCOL, "topcoat-runtime")
                .header(header::ORIGIN, "https://foreign.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert!(
        body_string(denied)
            .await
            .contains("runtime_upgrade_origin_denied")
    );
    assert_eq!(raw_calls.load(Ordering::SeqCst), 0);

    for (advance, token, status, retry_after) in [
        (0, true, StatusCode::OK, None),
        (30, true, StatusCode::TOO_MANY_REQUESTS, Some("30")),
        (0, false, StatusCode::TOO_MANY_REQUESTS, Some("30")),
        (30, false, StatusCode::UNAUTHORIZED, None),
        (30, true, StatusCode::OK, None),
    ] {
        clock.advance_monotonic(Duration::from_secs(advance));
        let mut req = request();
        if token {
            req = req.header(header::AUTHORIZATION, "Bearer tok");
        }
        let response = router.handle(req.body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
        if let Some(retry_after) = retry_after {
            assert_eq!(response.headers()[header::RETRY_AFTER], retry_after);
        }
    }
    assert_eq!(raw_calls.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn idempotency_replays_by_matched_route_and_rejects_changed_payload() {
    use cadre_data::{DataErrorMapper, IdempotencyEntry, idempotency_key, try_idempotency_key};

    async fn handle(cx: &Cx, _name: String, body: Body) -> Result<String> {
        let key = idempotency_key(cx)?;
        assert_eq!(try_idempotency_key(cx)?, Some(key.clone()));
        let body = body
            .collect()
            .await
            .expect("collect test request")
            .to_bytes();
        let input: serde_json::Value = serde_json::from_slice(&body)?;
        let mut handle = db(cx)?;
        let mut tx = handle.begin().await?;
        let response = tx
            .idempotent(cx, key, &input, async move |tx| {
                let item = Item::create()
                    .tenant_id(TenantId(1))
                    .sku(topcoat::router::request::uri(cx).path().to_owned())
                    .version(1)
                    .label("created once".to_owned())
                    .exec(tx)
                    .await?;
                Ok(item.sku)
            })
            .await?;
        tx.commit().await?;
        Ok(response)
    }

    let mut conn = connect_memory().await;
    let data = Data::new(conn.clone());
    let root = Scope::root();
    let create = root.lit("orders").param::<String>("name").post();
    let other = root.lit("refunds").param::<String>("name").post();
    let router = Router::builder()
        .mount(&data)
        .mount(ErrorLayer::new(Profile::Development).with_mapper(DataErrorMapper))
        .mount(create.route(handle).format(Format::Json))
        .mount(other.route(handle).format(Format::Json))
        .build();
    let send = |path, key: Option<&str>, body: &'static str| {
        let mut request = Request::post(path);
        if let Some(key) = key {
            request = request.header(
                "Idempotency-Key",
                header::HeaderValue::from_bytes(key.as_bytes()).unwrap(),
            );
        }
        router.handle(request.body(Body::from(body)).unwrap())
    };

    let first = send(
        "/orders/first",
        Some("create:1"),
        r#"{"b":2,"a":{"z":0,"x":1}}"#,
    )
    .await;
    assert_eq!(first.status(), StatusCode::OK);
    let response = body_string(first).await;
    let replay = send(
        "/orders/second",
        Some("create:1"),
        r#"{"a":{"x":1,"z":0},"b":2}"#,
    )
    .await;
    assert_eq!(replay.status(), StatusCode::OK);
    assert_eq!(body_string(replay).await, response);

    let conflict = send("/orders/second", Some("create:1"), r#"{"b":3}"#).await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert!(body_string(conflict).await.contains("idempotency_conflict"));

    let separate_route = send("/refunds/first", Some("create:1"), r#"{"b":3}"#).await;
    assert_eq!(separate_route.status(), StatusCode::OK);
    assert_ne!(body_string(separate_route).await, response);
    for key in [None, Some(""), Some("a\tb"), Some("é")] {
        assert_eq!(
            send("/orders/first", key, "{}").await.status(),
            StatusCode::BAD_REQUEST
        );
    }

    assert_eq!(Item::all().exec(&mut conn).await.unwrap().len(), 2);
    assert_eq!(
        IdempotencyEntry::all().exec(&mut conn).await.unwrap().len(),
        2
    );
}

#[tokio::test]
async fn idempotency_failure_stays_retryable_even_if_caller_commits() {
    use cadre_data::{IdempotencyEntry, IdempotencyKey, IdempotencyScope};

    struct Orders;
    impl IdempotencyScope for Orders {
        const NAME: &'static str = "orders";
    }

    let mut conn = connect_memory().await;
    let clock = TestClock::new("2026-06-01T12:00:00Z".parse().unwrap());
    let key = IdempotencyKey::new("retry").unwrap();
    let mut handle = DatabaseHandle::<PrimaryDb>::new(
        conn.clone(),
        SharedClock(std::sync::Arc::new(clock.clone())),
    );
    let mut tx = handle.begin().await.unwrap();
    let result: Result<()> = tx
        .idempotent_scoped::<Orders, _>(&key, &"retry", async |tx| {
            Item::create()
                .tenant_id(TenantId(1))
                .sku("retry".to_owned())
                .version(1)
                .label("rolled back".to_owned())
                .exec(tx)
                .await?;
            Err(topcoat::Error::msg("business failure"))
        })
        .await;
    assert!(result.unwrap_err().to_string().contains("business failure"));
    tx.commit().await.unwrap();

    assert!(Item::all().exec(&mut conn).await.unwrap().is_empty());
    assert!(
        IdempotencyEntry::all()
            .exec(&mut conn)
            .await
            .unwrap()
            .is_empty()
    );
    let mut tx = handle.begin().await.unwrap();
    let response = tx
        .idempotent_scoped::<Orders, _>(&key, &"retry", async |_| Ok(42))
        .await
        .unwrap();
    assert_eq!(response, 42);
    tx.commit().await.unwrap();
    assert_eq!(
        IdempotencyEntry::all().exec(&mut conn).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn idempotency_expiry_allows_reuse_and_purge_is_inclusive() {
    use cadre_data::{IdempotencyEntry, idempotency_key, purge_expired_idempotency};

    async fn handle(cx: &Cx, body: Body) -> Result<String> {
        let key = idempotency_key(cx)?;
        let body = body
            .collect()
            .await
            .expect("collect test request")
            .to_bytes();
        let input: i32 = serde_json::from_slice(&body)?;
        let mut handle = db(cx)?;
        let mut tx = handle.begin().await?;
        let response = tx
            .idempotent_with_ttl(
                cx,
                key,
                SignedDuration::from_secs(60),
                &input,
                async move |_| Ok(input),
            )
            .await?;
        tx.commit().await?;
        Ok(response.to_string())
    }

    let mut conn = connect_memory().await;
    let clock = TestClock::new("2026-06-01T12:00:00Z".parse().unwrap());
    let root = Scope::root();
    let router = Router::builder()
        .mount(Data::new(conn.clone()).with_clock(clock.clone()))
        .mount(root.lit("orders").post().route(handle).format(Format::Json))
        .build();
    let send = |key, input| {
        router.handle(
            Request::post("/orders")
                .header("Idempotency-Key", key)
                .body(Body::from(input))
                .unwrap(),
        )
    };
    assert_eq!(send("reuse", "1").await.status(), StatusCode::OK);
    assert_eq!(send("purge", "1").await.status(), StatusCode::OK);
    clock.advance(SignedDuration::from_secs(60));
    let reused = send("reuse", "2").await;
    assert_eq!(reused.status(), StatusCode::OK);
    assert_eq!(body_string(reused).await, "2");

    assert_eq!(
        purge_expired_idempotency(&conn, clock.now_utc())
            .await
            .unwrap(),
        1
    );
    let remaining = IdempotencyEntry::all().exec(&mut conn).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].response_json, "2");
    assert_eq!(
        purge_expired_idempotency(&conn, clock.now_utc())
            .await
            .unwrap(),
        0
    );
}
