//! Framework Toasty model registration and collision-checked `with_framework_models`.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};
use toasty_core::schema::app::{Model as SchemaModel, ModelId, ModelSet};

use crate::{
    auth_store::{BEARER_TOKENS_TABLE_NAME, CadreBearerToken, CadreSession, SESSIONS_TABLE_NAME},
    flash_store::FlashEntry,
    idempotency::{IDEMPOTENCY_TABLE_NAME, IdempotencyEntry},
    outbox::{OutboxEntry, OutboxId},
};

/// Physical table name owned by `cadre-data`'s transactional outbox model.
pub const OUTBOX_TABLE_NAME: &str = "cadre_outbox";

/// Physical table name owned by `cadre-data`'s server-side PRG flash model.
pub const FLASH_TABLE_NAME: &str = "cadre_flash";

/// Physical table name owned by Cadre's durable cron scheduling cursors (`K25`).
pub const CRON_CURSORS_TABLE_NAME: &str = "cadre_cron_cursors";

/// Physical table name owned by Cadre's durable unique cron tick log (`K25`).
pub const CRON_TICKS_TABLE_NAME: &str = "cadre_cron_ticks";

/// Typed identifier for rows in the `cadre_cron_ticks` table.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Embed,
)]
pub struct CronTickId(pub u64);

impl fmt::Display for CronTickId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Framework Toasty model storing the durable scheduling cursor and lease per cron schedule (`K25`).
#[derive(Debug, Clone, Model)]
#[table = "cadre_cron_cursors"]
pub struct CronCursor {
    #[key]
    pub schedule_id: String,
    pub last_scheduled_for_utc: Option<Timestamp>,
    pub lease_owner: Option<String>,
    pub lease_until: Option<Timestamp>,
    pub updated_at: Timestamp,
}

/// Framework Toasty model enforcing uniqueness of `(schedule_id, scheduled_for_utc)` ticks (`K25`).
///
/// `tick_key` is the canonical length-framed key `format!("{}:{schedule_id}:{scheduled_for_utc:.9}", schedule_id.len())`
/// with a database-level `UNIQUE` index so racing schedulers or post-commit cancellations can never
/// commit a duplicate tick for the same schedule and UTC instant.
#[derive(Debug, Clone, Model)]
#[table = "cadre_cron_ticks"]
pub struct CronTick {
    #[key]
    #[auto]
    pub id: CronTickId,
    #[unique]
    pub tick_key: String,
    #[index]
    pub schedule_id: String,
    pub scheduled_for_utc: Timestamp,
    pub outbox_id: OutboxId,
    pub created_at: Timestamp,
}

/// Error returned by [`with_framework_models`] when an application model set
/// collides with a `cadre-data` framework model or physical table name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelMergeError {
    /// An application model has the same [`ModelId`] as a framework model.
    DuplicateModelId {
        model_id: ModelId,
        model_name: String,
    },
    /// An application root model uses a physical table name reserved by Cadre.
    TableNameCollision {
        table_name: String,
        app_model: String,
        framework_model: String,
    },
}

impl fmt::Display for ModelMergeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateModelId {
                model_id,
                model_name,
            } => write!(
                f,
                "model set already contains framework model `{model_name}` ({model_id:?}); call `with_framework_models` once"
            ),
            Self::TableNameCollision {
                table_name,
                app_model,
                framework_model,
            } => write!(
                f,
                "application model `{app_model}` collides with framework model `{framework_model}` on physical table `{table_name}`"
            ),
        }
    }
}

impl std::error::Error for ModelMergeError {}

/// Startup verification error returned by [`Data::verify_models`](crate::Data::verify_models)
/// when the connected `toasty::Db` is missing one or more Cadre framework tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingFrameworkModelsError {
    missing_tables: Vec<&'static str>,
}

impl MissingFrameworkModelsError {
    /// Physical table names expected by `cadre-data` that were not registered on the `Db`.
    #[must_use]
    pub fn missing_tables(&self) -> &[&'static str] {
        &self.missing_tables
    }
}

impl fmt::Display for MissingFrameworkModelsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "connected Toasty Db is missing Cadre framework table(s): {} (merge your models with `cadre_data::with_framework_models(toasty::models!(crate::*))?`)",
            self.missing_tables.join(", ")
        )
    }
}

impl std::error::Error for MissingFrameworkModelsError {}

/// Returns the Toasty [`ModelSet`] containing all framework models owned by `cadre-data`.
#[must_use]
pub fn framework_models() -> ModelSet {
    toasty::models!(
        OutboxEntry,
        FlashEntry,
        CronCursor,
        CronTick,
        CadreSession,
        CadreBearerToken,
        IdempotencyEntry
    )
}

/// Merges `cadre-data`'s framework models into an application's [`ModelSet`], failing loudly
/// on either a duplicate [`ModelId`] or a physical table name collision (e.g. `cadre_outbox`).
///
/// Pass the resulting [`ModelSet`] once to `toasty::Db::builder().models(...)`.
pub fn with_framework_models(mut app_models: ModelSet) -> Result<ModelSet, ModelMergeError> {
    let fw_models = framework_models();

    // Collect existing app root table names before adding framework models.
    let app_tables: Vec<(String, String)> = (&app_models)
        .into_iter()
        .filter_map(|m| match m {
            SchemaModel::Root(root) => {
                Some((root.table_name.clone(), root.name.upper_camel_case()))
            }
            _ => None,
        })
        .collect();

    for fw in fw_models {
        if app_models.contains(fw.id()) {
            return Err(ModelMergeError::DuplicateModelId {
                model_id: fw.id(),
                model_name: fw.name().upper_camel_case(),
            });
        }
        if let SchemaModel::Root(fw_root) = &fw
            && let Some((_, app_model)) = app_tables
                .iter()
                .find(|(table, _)| table == &fw_root.table_name)
        {
            return Err(ModelMergeError::TableNameCollision {
                table_name: fw_root.table_name.clone(),
                app_model: app_model.clone(),
                framework_model: fw_root.name.upper_camel_case(),
            });
        }
        app_models.add(fw);
    }

    Ok(app_models)
}

pub(crate) fn verify_db_models(db: &toasty::Db) -> Result<(), MissingFrameworkModelsError> {
    let required = [
        OUTBOX_TABLE_NAME,
        FLASH_TABLE_NAME,
        CRON_CURSORS_TABLE_NAME,
        CRON_TICKS_TABLE_NAME,
        SESSIONS_TABLE_NAME,
        BEARER_TOKENS_TABLE_NAME,
        IDEMPOTENCY_TABLE_NAME,
    ];
    let schema = db.schema();
    let missing_tables: Vec<&'static str> = required
        .into_iter()
        .filter(|table| !schema.db.tables.iter().any(|t| t.name == *table))
        .collect();
    if missing_tables.is_empty() {
        Ok(())
    } else {
        Err(MissingFrameworkModelsError { missing_tables })
    }
}
