//! Database connections and the migration lifecycle for Cadre and application schemas.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::{Path, PathBuf},
};

pub use toasty::migration::{MigrationFile, MigrationReport, MigrationSet};

use crate::toasty_core::driver::Dialect;
pub use cadre_data::{DatabaseMap, begin_write_raw, with_framework_models};
use toasty::{Db as RawDb, ModelSet, sql, stmt::Value};
use toasty_driver_sqlite::Sqlite;
use topcoat::{Error, Result};

use crate::{
    DatabaseConfig, Driver, Profile,
    toasty_core::schema::{
        db::{Migration, TableId},
        diff,
    },
};

const FRAMEWORK_V1_NAME: &str = "initial";
const BEARER_METADATA_MIGRATION: MigrationFile = MigrationFile::new(
    2,
    "bearer_metadata",
    include_str!("migrations/0002_bearer_metadata.sql"),
);
const FRAMEWORK_SQLITE: MigrationSet = MigrationSet::new(&[
    MigrationFile::new(
        1,
        FRAMEWORK_V1_NAME,
        include_str!("migrations/sqlite/0001_initial.sql"),
    ),
    BEARER_METADATA_MIGRATION,
]);
const FRAMEWORK_POSTGRES: MigrationSet = MigrationSet::new(&[
    MigrationFile::new(
        1,
        FRAMEWORK_V1_NAME,
        include_str!("migrations/postgres/0001_initial.sql"),
    ),
    BEARER_METADATA_MIGRATION,
]);
const FRAMEWORK_HISTORY: &str = "SELECT id, name FROM __cadre_migrations";
const APP_HISTORY: &str = "SELECT id, name FROM __toasty_migrations";

/// Opens a database with the configured models, pool size, and table name prefix.
/// SQLite accepts a file path or in-memory mode.
pub async fn connect_database(
    driver: Driver,
    cfg: &DatabaseConfig,
    models: ModelSet,
) -> Result<RawDb> {
    let (db, activation) = prepare_database_handle(driver, cfg, models, false).await?;
    activation.activate().await?;
    Ok(db)
}

pub(crate) async fn prepare_database_handle(
    driver: Driver,
    cfg: &DatabaseConfig,
    models: ModelSet,
    read_only: bool,
) -> Result<(RawDb, cadre_data::DatabaseActivation)> {
    let mut builder = RawDb::builder();
    builder.models(models);
    if let Some(size) = cfg.max_pool_size {
        if size == 0 {
            return Err(Error::msg("database max_pool_size must be positive"));
        }
        builder.max_pool_size(size);
    }
    if let Some(prefix) = &cfg.table_name_prefix {
        builder.table_name_prefix(prefix);
    }

    let prepared = match driver {
        Driver::Sqlite => {
            let driver = sqlite_driver(cfg)?;
            // SQLite enforces mode=ro on every pooled connection, including the first.
            let driver = match driver {
                Sqlite::File(path) if read_only => {
                    let path = path.canonicalize().map_err(|e| {
                        Error::msg(format!("cannot open existing SQLite database: {e}"))
                    })?;
                    let mut uri = String::from("file:");
                    use std::fmt::Write;
                    for &byte in path.as_os_str().as_encoded_bytes() {
                        if byte.is_ascii_alphanumeric()
                            || matches!(byte, b'/' | b':' | b'-' | b'.' | b'_')
                        {
                            uri.push(char::from(byte));
                        } else {
                            write!(uri, "%{byte:02X}").unwrap();
                        }
                    }
                    uri.push_str("?mode=ro");
                    Sqlite::open(uri)
                }
                driver => driver,
            };
            cadre_data::DatabaseActivation::prepare(&mut builder, driver).await
        }
        Driver::Postgres => {
            let driver = toasty::db::Connect::new(postgres_url(cfg)?)
                .await
                .map_err(|_| Error::msg("invalid PostgreSQL database url"))?;
            cadre_data::DatabaseActivation::prepare(&mut builder, driver).await
        }
    };
    Ok(prepared?)
}

fn sqlite_driver(cfg: &DatabaseConfig) -> Result<Sqlite> {
    if cfg.url.is_some() {
        return Err(Error::msg("SQLite rejects url; use path or memory"));
    }
    Ok(if cfg.memory {
        Sqlite::in_memory()
    } else if let Some(path) = cfg.sqlite_path() {
        Sqlite::open(path)
    } else {
        return Err(Error::msg("SQLite database requires path or memory"));
    })
}

pub(crate) fn validate_database_targets<'a>(
    databases: impl IntoIterator<Item = (&'a str, Driver, &'a DatabaseConfig)>,
) -> Result<()> {
    #[derive(Hash, Eq, PartialEq)]
    enum Target<'a> {
        File(PathBuf),
        Postgres(&'a str),
    }
    let mut seen = HashMap::new();
    for (name, driver, cfg) in databases {
        if name == "main" && cfg.table_name_prefix.is_some() {
            return Err(Error::msg(
                "table_name_prefix is unsupported on the primary database",
            ));
        }
        let target = match driver {
            Driver::Sqlite => match sqlite_driver(cfg)
                .map_err(|error| Error::msg(format!("database `{name}`: {error}")))?
            {
                Sqlite::InMemory => continue,
                Sqlite::File(path) if path.as_os_str() == ":memory:" => continue,
                Sqlite::File(path) => {
                    Target::File(canonical_sqlite_file(&std::path::absolute(path)?)?)
                }
            },
            Driver::Postgres => Target::Postgres(
                postgres_url(cfg)
                    .map_err(|error| Error::msg(format!("database `{name}`: {error}")))?
                    .split_once(':')
                    .unwrap()
                    .1,
            ),
        };
        if let Some(previous) = seen.insert(target, name) {
            return Err(Error::msg(format!(
                "databases `{previous}` and `{name}` resolve to the same database target"
            )));
        }
    }
    Ok(())
}

// SQLite can create the final component on first boot, including through a
// symlink. Resolve its existing parent before comparing two future files.
fn canonical_sqlite_file(path: &Path) -> std::io::Result<PathBuf> {
    match path.canonicalize() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let Some((parent, name)) = path.parent().zip(path.file_name()) else {
                return Err(err);
            };
            if let Ok(link) = path.read_link() {
                canonical_sqlite_file(&parent.join(link))
            } else {
                Ok(parent.canonicalize()?.join(name))
            }
        }
        result => result,
    }
}

fn postgres_url(cfg: &DatabaseConfig) -> Result<&str> {
    if cfg.path.is_some() || cfg.memory {
        return Err(Error::msg("PostgreSQL rejects path and memory; use url"));
    }
    let url = cfg
        .url
        .as_ref()
        .ok_or_else(|| Error::msg("PostgreSQL database requires a url"))?
        .expose();
    if url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("postgres") || scheme.eq_ignore_ascii_case("postgresql")
    }) {
        Ok(url)
    } else {
        Err(Error::msg(
            "PostgreSQL database url requires a postgres or postgresql scheme",
        ))
    }
}

async fn connect_postgres(builder: &mut toasty::db::Builder, url: &str) -> Result<RawDb> {
    builder.connect(url).await.map_err(|error| {
        if error.is_invalid_connection_url() {
            Error::msg("invalid PostgreSQL database url")
        } else {
            Error::from(error)
        }
    })
}

/// Applies migrations using Toasty's public migration API.
pub async fn migrate_database(db: &RawDb, migrations: &MigrationSet) -> Result<MigrationReport> {
    let rows = app_history(db).await?;
    validate_applied(migrations, &migration_history(&rows)?)?;
    if migrations.migrations().is_empty() {
        return Ok(MigrationReport::default());
    }
    Ok(migrations.apply(db).await?)
}

/// Applies migrations with a dedicated PostgreSQL advisory lock session.
/// Use a direct connection or PgBouncer session pooling for migrations. The
/// backend holding the lock must stay assigned until the explicit unlock.
/// SQLite uses Toasty's migration API directly.
pub async fn migrate_database_locked(
    driver: Driver,
    cfg: &DatabaseConfig,
    db: &RawDb,
    migrations: &MigrationSet,
) -> Result<MigrationReport> {
    let db = db.clone();
    let migrations = *migrations;
    with_migration_lock(driver, cfg, async move {
        migrate_database(&db, &migrations).await
    })
    .await
}

/// Applies the embedded migrations and records them atomically in `__cadre_migrations`.
pub async fn migrate_framework_migrations(db: &RawDb, driver: Driver) -> toasty::Result<()> {
    let migrations = match driver {
        Driver::Sqlite => FRAMEWORK_SQLITE,
        Driver::Postgres => FRAMEWORK_POSTGRES,
    };
    let mut db = db.clone();
    let mut tx = begin_write_raw(&mut db).await?;
    if driver == Driver::Postgres {
        // Also serialize standalone framework migrations. This key is distinct
        // from the session lock that wraps the combined deployment.
        sql::statement("SELECT pg_advisory_xact_lock(hashtext(current_database()), 2)")
            .exec(&mut tx)
            .await?;
    }
    sql::statement(
        "CREATE TABLE IF NOT EXISTS __cadre_migrations (id BIGINT PRIMARY KEY, name TEXT NOT NULL)",
    )
    .exec(&mut tx)
    .await?;
    let rows = sql::query(FRAMEWORK_HISTORY).exec(&mut tx).await?;
    let applied = migration_history(&rows)?;
    validate_applied(&migrations, &applied)?;
    for migration in migrations.migrations() {
        if applied.contains_key(&migration.id()) {
            continue;
        }
        if migration.id() == BEARER_METADATA_MIGRATION.id() {
            add_missing_bearer_columns(&mut tx, driver).await?;
        }
        let ddl = Migration::new_sql(migration.sql().to_owned());
        for statement in ddl.statements() {
            sql::statement(statement).exec(&mut tx).await?;
        }
        let insert = match driver {
            Driver::Postgres => "INSERT INTO __cadre_migrations (id, name) VALUES ($1, $2)",
            _ => "INSERT INTO __cadre_migrations (id, name) VALUES (?1, ?2)",
        };
        sql::statement(insert)
            .bind(migration.id() as i64)
            .bind(migration.name())
            .exec(&mut tx)
            .await?;
    }
    tx.commit().await
}

// Fresh v1 schemas already include these columns. Upgrade existing v1 schemas under
// the same lock as the migration history, including on SQLite where ADD COLUMN
// has no IF NOT EXISTS clause.
async fn add_missing_bearer_columns(
    exec: &mut dyn toasty::Executor,
    driver: Driver,
) -> toasty::Result<()> {
    let query = match driver {
        Driver::Postgres => {
            "SELECT attname::text FROM pg_attribute
             WHERE attrelid = 'cadre_bearer_tokens'::regclass AND attnum > 0 AND NOT attisdropped"
        }
        _ => "SELECT name FROM pragma_table_info('cadre_bearer_tokens')",
    };
    let columns = sql::query(query).exec(exec).await?;
    for (column, alter) in [
        (
            "label",
            "ALTER TABLE cadre_bearer_tokens ADD COLUMN label TEXT",
        ),
        (
            "tenant_id",
            "ALTER TABLE cadre_bearer_tokens ADD COLUMN tenant_id TEXT",
        ),
    ] {
        if !columns.iter().any(|row| {
            matches!(row, Value::Record(fields)
                if matches!(&fields[..], [Value::String(name)] if name == column))
        }) {
            sql::statement(alter).exec(exec).await?;
        }
    }
    Ok(())
}

/// Verifies that every embedded framework migration is recorded in `__cadre_migrations`.
pub async fn verify_framework_migrations_applied(db: &RawDb) -> Result<()> {
    // Both dialects share the same migration IDs and names.
    verify_migration_history(db, &FRAMEWORK_SQLITE, FRAMEWORK_HISTORY)
        .await
        .map_err(|error| {
            Error::msg(format!(
                "framework migration history (__cadre_migrations): {error}"
            ))
        })
}

/// Applies framework migrations first, followed by app migrations under the same PostgreSQL lock.
///
/// The returned report counts app migrations.
pub async fn migrate_primary_database_locked(
    driver: Driver,
    cfg: &DatabaseConfig,
    db: &RawDb,
    app_migrations: &MigrationSet,
) -> Result<MigrationReport> {
    let db = db.clone();
    let migrations = *app_migrations;
    with_migration_lock(driver, cfg, async move {
        migrate_framework_migrations(&db, driver).await?;
        migrate_database(&db, &migrations).await
    })
    .await
}

async fn with_migration_lock<T: Send + 'static>(
    driver: Driver,
    cfg: &DatabaseConfig,
    migrate: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    match driver {
        Driver::Sqlite => migrate.await,
        Driver::Postgres => {
            let url = postgres_url(cfg)?.to_owned();
            // Keep the lock and migration together even if the caller drops its future.
            tokio::spawn(async move {
                let lock_db = connect_postgres(RawDb::builder().max_pool_size(1), &url).await?;
                let mut lock = lock_db.connection().await?;
                sql::statement("SELECT pg_advisory_lock(hashtext(current_database()), 1)")
                    .exec(&mut lock)
                    .await?;
                let result = migrate.await;
                let unlocked =
                    sql::query("SELECT pg_advisory_unlock(hashtext(current_database()), 1)")
                        .exec(&mut lock)
                        .await;
                let report = result?;
                if !matches!(
                    unlocked?.as_slice(),
                    [Value::Record(row)] if row[..] == [Value::Bool(true)]
                ) {
                    return Err(Error::msg(
                        "PostgreSQL migration advisory lock was not held",
                    ));
                }
                Ok(report)
            })
            .await?
        }
    }
}

/// Verifies every declared migration ID and name against Toasty's migration history.
/// Missing or unreadable history fails verification for all declared migrations.
pub async fn verify_migrations_applied(db: &RawDb, migrations: &MigrationSet) -> Result<()> {
    verify_migration_history(db, migrations, APP_HISTORY).await
}

// Verification must work on a read-only connection and a fresh database.
async fn app_history(db: &RawDb) -> Result<Vec<Value>> {
    let query = match db.capability().sql {
        Some(Dialect::Postgresql) => {
            "SELECT 1::bigint WHERE to_regclass('__toasty_migrations') IS NOT NULL"
        }
        Some(Dialect::Sqlite) => "SELECT 1 FROM sqlite_schema WHERE name = '__toasty_migrations'",
        _ => return Err(Error::msg("unsupported migration history dialect")),
    };
    let mut db = db.clone();
    if sql::query(query).exec(&mut db).await?.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sql::query(APP_HISTORY).exec(&mut db).await?)
}

fn migration_history(rows: &[Value]) -> toasty::Result<HashMap<u64, &str>> {
    rows.iter()
        .map(|row| {
            if let Value::Record(fields) = row
                && let [Value::I64(id), Value::String(name)] = &fields[..]
            {
                return Ok((*id as u64, name.as_str()));
            }
            Err(toasty::Error::invalid_schema(
                "invalid migration history row",
            ))
        })
        .collect()
}

fn validate_applied(migrations: &MigrationSet, applied: &HashMap<u64, &str>) -> toasty::Result<()> {
    for (&id, &name) in applied {
        let migration = migrations
            .migrations()
            .iter()
            .find(|m| m.id() == id)
            .ok_or_else(|| {
                toasty::Error::invalid_schema(format!("unknown applied migration ID {id} ({name})"))
            })?;
        if migration.name() != name {
            return Err(toasty::Error::invalid_schema(migration_name_mismatch(
                migration, name,
            )));
        }
    }
    Ok(())
}

fn migration_name_mismatch(migration: &MigrationFile, name: &str) -> String {
    format!(
        "migration name mismatch for ID {}: expected `{}`, found `{name}` in migration history",
        migration.id(),
        migration.name()
    )
}

async fn verify_migration_history(
    db: &RawDb,
    migrations: &MigrationSet,
    query: &str,
) -> Result<()> {
    let rows = if query == APP_HISTORY {
        app_history(db).await
    } else {
        sql::query(query)
            .exec(&mut db.clone())
            .await
            .map_err(Error::from)
    };
    let applied = migration_history(rows.as_deref().unwrap_or_default())?;
    validate_applied(migrations, &applied)?;
    let missing: Vec<_> = migrations
        .migrations()
        .iter()
        .filter(|migration| !applied.contains_key(&migration.id()))
        .map(|migration| format!("{} ({})", migration.id(), migration.name()))
        .collect();
    if missing.is_empty() {
        return rows.map(|_| ());
    }
    let missing = missing.join(", ");
    match rows {
        Ok(_) => Err(Error::msg(format!("unapplied migrations: {missing}"))),
        Err(error) => Err(Error::msg(format!(
            "unapplied migrations or unavailable migration history: {missing}; history query failed: {error}"
        ))),
    }
}

/// Applies or verifies both framework and app migrations according to the primary startup policy.
pub async fn prepare_primary_database_schema(
    driver: Driver,
    db: &RawDb,
    cfg: &DatabaseConfig,
    profile: Profile,
    app_migrations: &MigrationSet,
) -> Result<()> {
    if !cfg.auto_schema {
        let framework = verify_framework_migrations_applied(db).await;
        let app = verify_migrations_applied(db, app_migrations).await;
        return match (framework, app) {
            (Err(framework), Err(app)) => {
                Err(Error::msg(format!("{framework}; app migrations: {app}")))
            }
            (framework, app) => framework.and(app),
        };
    }
    require_auto_schema_profile(profile)?;
    if app_migrations.migrations().is_empty() {
        let db = db.clone();
        with_migration_lock(driver, cfg, async move {
            migrate_framework_migrations(&db, driver).await?;
            push_missing_model_tables(&db, driver).await
        })
        .await
    } else {
        migrate_primary_database_locked(driver, cfg, db, app_migrations).await?;
        Ok(())
    }
}

async fn push_missing_model_tables(db: &RawDb, driver: Driver) -> Result<()> {
    // Toasty's push_schema unconditionally creates every registered table and
    // enum. Use its DDL generator to create only model tables still missing.
    verify_migrations_applied(db, &MigrationSet::default()).await?;
    let query = match driver {
        Driver::Sqlite => {
            "SELECT t.name, c.name FROM sqlite_schema t
            JOIN pragma_table_info(t.name) c WHERE t.type = 'table'"
        }
        Driver::Postgres => {
            "SELECT t.relname::text, c.attname::text FROM pg_class t
            LEFT JOIN pg_attribute c ON c.attrelid = t.oid AND c.attnum > 0 AND NOT c.attisdropped
            WHERE t.relkind IN ('r', 'p') AND pg_table_is_visible(t.oid)"
        }
    };
    let mut writer = db.clone();
    let mut tx = begin_write_raw(&mut writer).await?;
    let rows = sql::query(query).exec(&mut tx).await?;
    let columns = catalog_names(&rows)?;
    let mut existing = db.schema().db.clone();
    existing
        .tables
        .retain(|table| columns.contains_key(table.name.as_str()));
    for table in &existing.tables {
        let present = &columns[table.name.as_str()];
        for col in &table.columns {
            if !present.contains(col.name.as_str()) {
                return Err(drift("table", &table.name, &col.name));
            }
        }
    }
    let mut existing_types = HashSet::new();
    if driver == Driver::Postgres {
        let rows = sql::query(
            "SELECT t.typname::text, e.enumlabel::text FROM pg_type t
            LEFT JOIN pg_enum e ON e.enumtypid = t.oid
            WHERE t.typtype = 'e' AND pg_type_is_visible(t.oid)",
        )
        .exec(&mut tx)
        .await?;
        let labels = catalog_names(&rows)?;
        for table in &db.schema().db.tables {
            for col in &table.columns {
                let Some(ty) = col.storage_ty.named_enum() else {
                    continue;
                };
                let Some(name) = &ty.name else { continue };
                if let Some(present) = labels.get(name.as_str()) {
                    for variant in &ty.variants {
                        if !present.contains(variant.name.as_str()) {
                            return Err(drift("enum", name, &variant.name));
                        }
                    }
                    existing_types.insert(format!("CREATE TYPE \"{name}\" AS ENUM ("));
                } else if columns.contains_key(table.name.as_str()) {
                    return Err(drift("table", &table.name, name));
                }
            }
        }
    }
    // Toasty resolves IDs by position even when diffing a subset of the model schema.
    for (offset, table) in existing.tables.iter_mut().enumerate() {
        let id = TableId(offset);
        table.id = id;
        table.primary_key.index.table = id;
        for column in &mut table.primary_key.columns {
            column.table = id;
        }
        for column in &mut table.columns {
            column.id.table = id;
        }
        for index in &mut table.indices {
            index.id.table = id;
            index.on = id;
            for column in &mut index.columns {
                column.column.table = id;
            }
        }
    }
    let hints = diff::RenameHints::new();
    let changes = diff::Schema::from(&existing, &db.schema().db, &hints);
    if !changes.is_empty() {
        let ddl = db.driver().generate_migration(&changes);
        for batch in ddl.statements() {
            if driver == Driver::Postgres {
                // Toasty 0.11 joins PostgreSQL DDL with newlines instead of breakpoints.
                for statement in postgres_ddl(batch) {
                    if !existing_types
                        .iter()
                        .any(|prefix| statement.starts_with(prefix))
                    {
                        sql::statement(statement).exec(&mut tx).await?;
                    }
                }
            } else {
                sql::statement(batch).exec(&mut tx).await?;
            }
        }
    }
    Ok(tx.commit().await?)
}

fn catalog_names(rows: &[Value]) -> Result<HashMap<&str, HashSet<&str>>> {
    let mut names = HashMap::new();
    for row in rows {
        if let Value::Record(fields) = row
            && let [Value::String(name), member] = &fields[..]
        {
            let members = names.entry(name.as_str()).or_insert_with(HashSet::new);
            match member {
                Value::String(value) => {
                    members.insert(value.as_str());
                }
                Value::Null => {}
                _ => return Err(Error::msg("invalid database catalog member")),
            }
        } else {
            return Err(Error::msg("invalid database catalog row"));
        }
    }
    Ok(names)
}

fn drift(kind: &str, name: &str, missing: &str) -> Error {
    Error::msg(format!(
        "{kind} {name} drifted: missing {missing}; write a migration or delete the dev database"
    ))
}

// Only Toasty-generated CREATE statements reach here. Identifiers and enum
// literals can contain semicolons and SQL-style doubled quote characters.
fn postgres_ddl(batch: &str) -> impl Iterator<Item = &str> {
    let mut quote = None;
    batch
        .split(move |c| match quote {
            Some(end) if c == end => {
                quote = None;
                false
            }
            Some(_) => false,
            None if matches!(c, '\'' | '"') => {
                quote = Some(c);
                false
            }
            None => c == ';',
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn require_auto_schema_profile(profile: Profile) -> Result<()> {
    if profile == Profile::Production {
        return Err(Error::msg(
            "database auto_schema must be false in Production",
        ));
    }
    Ok(())
}

/// Applies or verifies the database schema according to its startup policy.
pub async fn prepare_database_schema(
    driver: Driver,
    db: &RawDb,
    cfg: &DatabaseConfig,
    profile: Profile,
    migrations: &MigrationSet,
) -> Result<()> {
    if !cfg.auto_schema {
        return verify_migrations_applied(db, migrations).await;
    }
    require_auto_schema_profile(profile)?;
    if migrations.migrations().is_empty() {
        let db = db.clone();
        with_migration_lock(driver, cfg, async move {
            push_missing_model_tables(&db, driver).await
        })
        .await?;
    } else {
        migrate_database_locked(driver, cfg, db, migrations).await?;
    }
    Ok(())
}

/// Replays migrations in isolation and compares model columns and PostgreSQL enums
/// against Toasty's DDL. SQLite uses private memory databases. PostgreSQL uses
/// temporary, separately owned schemas and requires CREATE on the configured database.
pub async fn verify_schema_matches_migrations(
    schema: &crate::Schema,
    cfg: &DatabaseConfig,
    include_framework: bool,
) -> Result<()> {
    let driver = schema.driver();
    let scratch = async || {
        let mut cfg = cfg.clone();
        let guard = match driver {
            Driver::Sqlite => {
                cfg.path = None;
                cfg.url = None;
                cfg.memory = true;
                cfg.max_pool_size = Some(1);
                None
            }
            Driver::Postgres => {
                let server = postgres_url(&cfg)?;
                let (name, url) = crate::runtime::TestSchema::target(server)?;
                let guard = crate::runtime::TestSchema::create(server, name).await?;
                cfg.url = Some(url.into());
                Some(guard)
            }
        };
        let models = if include_framework {
            with_framework_models(schema.models())?
        } else {
            schema.models()
        };
        Ok::<_, Error>((connect_database(driver, &cfg, models).await?, guard))
    };
    let (mut migrated, _migration_guard) = scratch().await?;
    if include_framework {
        migrate_framework_migrations(&migrated, driver).await?;
    }
    migrate_database(&migrated, &schema.migrations()).await?;

    let (mut expected, _model_guard) = scratch().await?;
    expected.push_schema().await?;
    let columns = match driver {
        Driver::Sqlite => "SELECT t.name, c.name,
            (CASE WHEN upper(c.type) LIKE '%INT%' THEN 'INTEGER' ELSE upper(c.type) END)
            || CASE WHEN c.[notnull] OR (c.pk AND upper(c.type) = 'INTEGER') THEN ' NOT NULL' ELSE '' END
            || CASE WHEN c.pk THEN ' PK ' || c.pk ELSE '' END
            FROM sqlite_schema t JOIN pragma_table_info(t.name) c
            WHERE t.type = 'table' AND t.name NOT GLOB 'sqlite_*'",
        Driver::Postgres => "SELECT t.relname::text, c.attname::text,
            format_type(c.atttypid, CASE WHEN c.atttypmod = -1 AND c.atttypid IN
                ('time'::regtype, 'timetz'::regtype, 'timestamp'::regtype, 'timestamptz'::regtype)
                THEN 6 ELSE c.atttypmod END) || CASE WHEN c.attnotnull THEN ' NOT NULL' ELSE '' END
            || CASE WHEN c.attidentity <> '' THEN ' IDENTITY ' || c.attidentity::text ELSE '' END
            || CASE WHEN c.attnum = ANY(pk.conkey) THEN ' PK ' || array_position(pk.conkey, c.attnum) ELSE '' END
            FROM pg_class t JOIN pg_attribute c ON c.attrelid = t.oid
            LEFT JOIN pg_constraint pk ON pk.conrelid = t.oid AND pk.contype = 'p'
            WHERE t.relnamespace = current_schema()::regnamespace AND t.relkind IN ('r', 'p')
            AND c.attnum > 0 AND NOT c.attisdropped",
    };
    if driver == Driver::Postgres {
        let variants = "SELECT t.typname::text, e.enumlabel::text,
            (row_number() OVER (PARTITION BY t.oid ORDER BY e.enumsortorder))::text
            FROM pg_type t JOIN pg_enum e ON e.enumtypid = t.oid
            WHERE t.typnamespace = current_schema()::regnamespace";
        compare_catalog(&mut expected, &mut migrated, variants, "enum", "variant").await?;
    }
    compare_catalog(&mut expected, &mut migrated, columns, "table", "column").await
}

type Catalog = std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>;

async fn read_catalog(db: &mut RawDb, query: &str) -> Result<Catalog> {
    let mut catalog = Catalog::new();
    for row in sql::query(query).exec(db).await? {
        if let Value::Record(fields) = row
            && let [
                Value::String(name),
                Value::String(member),
                Value::String(description),
            ] = &fields[..]
        {
            catalog
                .entry(name.clone())
                .or_default()
                .insert(member.clone(), description.clone());
        } else {
            return Err(Error::msg("invalid database catalog row"));
        }
    }
    Ok(catalog)
}

async fn compare_catalog(
    expected: &mut RawDb,
    migrated: &mut RawDb,
    query: &str,
    object: &str,
    member: &str,
) -> Result<()> {
    let actual = read_catalog(migrated, query).await?;
    for (name, members) in read_catalog(expected, query).await? {
        let found = actual
            .get(&name)
            .ok_or_else(|| Error::msg(format!("missing {object} {name}")))?;
        for key in members.keys() {
            if !found.contains_key(key) {
                return Err(Error::msg(format!(
                    "{object} {name}: missing {member} {key}"
                )));
            }
        }
        for (key, value) in found {
            let expected = members
                .get(key)
                .ok_or_else(|| Error::msg(format!("{object} {name}: unexpected {member} {key}")))?;
            if value != expected {
                return Err(Error::msg(format!(
                    "{object} {name}, {member} {key}: expected {expected}, found {value}"
                )));
            }
        }
    }
    Ok(())
}
