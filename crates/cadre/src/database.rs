//! Database connections and Toasty migration lifecycle.

use std::collections::HashMap;

pub use toasty::migration::{MigrationFile, MigrationReport, MigrationSet};

use toasty::{Db, ModelSet, sql, stmt::Value};
use toasty_driver_sqlite::Sqlite;
use topcoat::{Error, Result};

use crate::{DatabaseConfig, DatabaseDriver, Profile};

/// Opens a database with the configured models, pool size, and table name prefix.
/// SQLite uses the URL first, then in-memory mode, then the configured file path.
pub async fn connect_database(cfg: &DatabaseConfig, models: ModelSet) -> Result<Db> {
    let mut builder = Db::builder();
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

    match cfg.driver {
        DatabaseDriver::Sqlite => {
            let driver = if let Some(url) = &cfg.url {
                Sqlite::new(url.expose()).map_err(|_| Error::msg("invalid SQLite database url"))?
            } else if cfg.memory {
                Sqlite::in_memory()
            } else if let Some(path) = &cfg.path {
                Sqlite::open(path)
            } else {
                return Err(Error::msg(
                    "SQLite database requires a url, memory, or path",
                ));
            };
            Ok(builder.build(driver).await?)
        }
        DatabaseDriver::Postgres => connect_postgres(&mut builder, postgres_url(cfg)?).await,
        DatabaseDriver::Mysql => Err(Error::msg("MySQL databases are unsupported")),
    }
}

fn postgres_url(cfg: &DatabaseConfig) -> Result<&str> {
    let url = cfg
        .url
        .as_ref()
        .ok_or_else(|| Error::msg("PostgreSQL database requires a url"))?
        .expose();
    if url.split_once(':').is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("postgres") || scheme.eq_ignore_ascii_case("postgresql")
    }) {
        Ok(url)
    } else {
        Err(Error::msg(
            "PostgreSQL database url requires a postgres or postgresql scheme",
        ))
    }
}

async fn connect_postgres(builder: &mut toasty::db::Builder, url: &str) -> Result<Db> {
    builder.connect(url).await.map_err(|error| {
        if error.is_invalid_connection_url() {
            Error::msg("invalid PostgreSQL database url")
        } else {
            Error::from(error)
        }
    })
}

/// Applies migrations using Toasty's public migration API.
pub async fn migrate_database(db: &Db, migrations: &MigrationSet) -> Result<MigrationReport> {
    Ok(migrations.apply(db).await?)
}

/// Applies migrations with a dedicated PostgreSQL advisory lock session.
/// SQLite uses Toasty's migration API directly.
pub async fn migrate_database_locked(
    cfg: &DatabaseConfig,
    db: &Db,
    migrations: &MigrationSet,
) -> Result<MigrationReport> {
    match cfg.driver {
        DatabaseDriver::Sqlite => migrate_database(db, migrations).await,
        DatabaseDriver::Postgres => {
            let url = postgres_url(cfg)?.to_owned();
            let db = db.clone();
            let migrations = *migrations;
            // Keep the lock and migration together even if the caller drops its future.
            tokio::spawn(async move {
                let lock_db = connect_postgres(Db::builder().max_pool_size(1), &url).await?;
                let mut lock = lock_db.connection().await?;
                sql::statement("SELECT pg_advisory_lock(7161114578198793577)")
                    .exec(&mut lock)
                    .await?;
                let result = migrations.apply(&db).await;
                let unlocked = sql::query("SELECT pg_advisory_unlock(7161114578198793577)")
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
        DatabaseDriver::Mysql => Err(Error::msg("MySQL databases are unsupported")),
    }
}

/// Verifies every declared migration ID and name against Toasty's migration history.
/// Missing or unreadable history fails verification for all declared migrations.
pub async fn verify_migrations_applied(db: &Db, migrations: &MigrationSet) -> Result<()> {
    let migrations = migrations.migrations();
    if migrations.is_empty() {
        return Ok(());
    }

    let mut db = db.clone();
    let rows = sql::query("SELECT id, name FROM __toasty_migrations")
        .exec(&mut db)
        .await;
    let mut applied = HashMap::new();
    if let Ok(rows) = &rows {
        for row in rows {
            if let Value::Record(row) = row
                && let [Value::I64(id), Value::String(name)] = &row[..]
            {
                // Both Toasty drivers store migration IDs as signed 64-bit integers.
                applied.insert(*id as u64, name.as_str());
            }
        }
    }

    for migration in migrations {
        if let Some(&name) = applied.get(&migration.id())
            && name != migration.name()
        {
            return Err(Error::msg(format!(
                "migration name mismatch for ID {}: expected `{}`, found `{name}` in migration history",
                migration.id(),
                migration.name()
            )));
        }
    }

    let missing: Vec<_> = migrations
        .iter()
        .filter(|migration| !applied.contains_key(&migration.id()))
        .map(|migration| format!("{} ({})", migration.id(), migration.name()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let missing = missing.join(", ");
    match rows {
        Ok(_) => Err(Error::msg(format!("unapplied migrations: {missing}"))),
        Err(error) => Err(Error::msg(format!(
            "unapplied migrations or unavailable migration history: {missing}; history query failed: {error}"
        ))),
    }
}

/// Applies or verifies the database schema according to its startup policy.
pub async fn prepare_database_schema(
    db: &Db,
    cfg: &DatabaseConfig,
    profile: Profile,
    migrations: &MigrationSet,
) -> Result<()> {
    if !cfg.auto_schema {
        return verify_migrations_applied(db, migrations).await;
    }
    if profile == Profile::Production {
        return Err(Error::msg(
            "database auto_schema must be false in Production",
        ));
    }
    if migrations.migrations().is_empty() {
        db.push_schema().await?;
    } else {
        migrate_database_locked(cfg, db, migrations).await?;
    }
    Ok(())
}
