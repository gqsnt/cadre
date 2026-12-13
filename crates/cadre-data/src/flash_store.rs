//! Toasty-backed server-side consume-once [`FlashStore`] (`cadre_flash` table, Module 4.1).
//!
//! Uses a single atomic `DELETE ... RETURNING payload_json` statement matching
//! `(nonce_hash, recipient_hash, destination, expires_at > now)` so:
//! - two concurrent `GET` requests presenting the same flash cookie disclose **at most once**,
//! - wrong recipient or wrong destination returns `Ok(None)` **without** deleting the entry,
//! - expired entries disclose nothing (using fixed 9-digit subsecond RFC 3339 format matching Toasty SQLite).

use std::fmt;

use cadre_forms::{FlashStore, NewFlashEntry};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use toasty::{Embed, Model};
use toasty_core::{driver::SqlPlaceholder, stmt::Value};
use topcoat::{Error, Result};

/// Typed identifier for rows in the `cadre_flash` table.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Embed,
)]
pub struct FlashId(pub u64);

impl fmt::Display for FlashId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Framework Toasty model storing server-side consume-once PRG flash payloads (`cadre_flash`).
#[derive(Debug, Clone, Model)]
#[table = "cadre_flash"]
pub struct FlashEntry {
    #[key]
    #[auto]
    pub id: FlashId,
    #[unique]
    pub nonce_hash: String,
    pub recipient_hash: String,
    pub destination: String,
    pub payload_json: String,
    #[index]
    pub expires_at: Timestamp,
    pub created_at: Timestamp,
}

/// Toasty-backed [`FlashStore`] implementation performing atomic read-and-delete on `cadre_flash`.
#[derive(Clone)]
pub struct ToastyFlashStore {
    db: toasty::Db,
}

impl fmt::Debug for ToastyFlashStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToastyFlashStore").finish()
    }
}

use crate::models::FLASH_TABLE_NAME;

impl ToastyFlashStore {
    /// Creates a new [`ToastyFlashStore`] backed by `db` (must include `FlashEntry` via
    /// [`with_framework_models`](crate::with_framework_models)).
    #[must_use]
    pub fn new(db: toasty::Db) -> Self {
        Self { db }
    }

    /// Deletes all expired rows (`expires_at <= now`) from `cadre_flash`, returning the deleted
    /// row count. Safe to call both opportunistically and from a periodic cleanup job.
    pub async fn purge_expired(&self, now: Timestamp) -> Result<u64> {
        Self::purge_expired_in(&mut self.db.clone(), now).await
    }

    /// Run housekeeping on a scoped handle without extracting the raw pool.
    #[doc(hidden)]
    pub async fn purge_expired_in(db: &mut dyn toasty::Executor, now: Timestamp) -> Result<u64> {
        let cap = db.capability();
        let sql = match cap.sql_placeholder {
            Some(SqlPlaceholder::NumberedQuestionMark) => {
                format!("DELETE FROM {FLASH_TABLE_NAME} WHERE expires_at <= ?1")
            }
            Some(SqlPlaceholder::DollarNumber) => {
                format!("DELETE FROM {FLASH_TABLE_NAME} WHERE expires_at <= $1")
            }
            Some(SqlPlaceholder::QuestionMark) => {
                format!("DELETE FROM {FLASH_TABLE_NAME} WHERE expires_at <= ?")
            }
            None => {
                return Err(Error::msg(
                    "ToastyFlashStore::purge_expired requires a SQL driver with placeholder support",
                ));
            }
        };
        let now_val = timestamp_bind_value(cap.native_timestamp, now);
        let deleted = toasty::sql::statement(sql).bind(now_val).exec(db).await?;
        Ok(deleted)
    }
}

/// Formats `ts` for raw SQL binding according to the active Toasty driver's storage convention:
/// - Native timestamp drivers (e.g. PostgreSQL `TIMESTAMPTZ`) bind `Value::Timestamp(ts)`.
/// - Text-timestamp drivers (SQLite, matching `toasty_core::stmt::ty_jiff`) bind fixed 9-digit
///   nanosecond UTC RFC 3339 text (`format!("{ts:.9}")`) so lexicographical comparison is exact.
#[must_use]
pub fn timestamp_bind_value(native_timestamp: bool, ts: Timestamp) -> Value {
    if native_timestamp {
        Value::Timestamp(ts)
    } else {
        Value::String(format!("{ts:.9}"))
    }
}

impl FlashStore for ToastyFlashStore {
    async fn put(&self, entry: NewFlashEntry) -> Result<()> {
        // Opportunistically clean up expired rows (indexed on `expires_at`) so guest-driven
        // flash writes cannot grow `cadre_flash` without bound.
        let _ = self.purge_expired(entry.created_at).await;

        let mut db = self.db.clone();
        FlashEntry::create()
            .nonce_hash(entry.nonce_hash)
            .recipient_hash(entry.recipient_hash)
            .destination(entry.destination)
            .payload_json(entry.payload_json)
            .expires_at(entry.expires_at)
            .created_at(entry.created_at)
            .exec(&mut db)
            .await?;
        Ok(())
    }

    async fn consume(
        &self,
        nonce_hash: &str,
        recipient_hash: &str,
        destination: &str,
        now: Timestamp,
    ) -> Result<Option<String>> {
        let mut db = self.db.clone();
        let cap = db.capability();
        let native_ts = cap.native_timestamp;
        let sql = match cap.sql_placeholder {
            Some(SqlPlaceholder::NumberedQuestionMark) => format!(
                "DELETE FROM {FLASH_TABLE_NAME} \
                 WHERE nonce_hash = ?1 AND recipient_hash = ?2 AND destination = ?3 AND expires_at > ?4 \
                 RETURNING payload_json"
            ),
            Some(SqlPlaceholder::DollarNumber) => format!(
                "DELETE FROM {FLASH_TABLE_NAME} \
                 WHERE nonce_hash = $1 AND recipient_hash = $2 AND destination = $3 AND expires_at > $4 \
                 RETURNING payload_json"
            ),
            _ => {
                return Err(Error::msg(
                    "ToastyFlashStore::consume requires a SQL driver supporting DELETE ... RETURNING (SQLite/PostgreSQL)",
                ));
            }
        };

        let rows = toasty::sql::query(sql)
            .bind(nonce_hash.to_owned())
            .bind(recipient_hash.to_owned())
            .bind(destination.to_owned())
            .bind(timestamp_bind_value(native_ts, now))
            .exec(&mut db)
            .await?;

        if rows.is_empty() {
            return Ok(None);
        }
        if rows.len() > 1 {
            return Err(Error::msg(
                "cadre_flash nonce_hash matched multiple rows (expected unique key)",
            ));
        }

        match rows.into_iter().next() {
            Some(Value::Record(mut rec)) => match rec.fields.pop() {
                Some(Value::String(payload)) => Ok(Some(payload)),
                other => Err(Error::msg(format!(
                    "unexpected cadre_flash RETURNING value: {other:?}"
                ))),
            },
            Some(Value::String(payload)) => Ok(Some(payload)),
            other => Err(Error::msg(format!(
                "unexpected cadre_flash RETURNING row: {other:?}"
            ))),
        }
    }
}
