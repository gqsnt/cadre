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

impl ToastyFlashStore {
    /// Creates a new [`ToastyFlashStore`] backed by `db` (must include `FlashEntry` via
    /// [`with_framework_models`](crate::with_framework_models)).
    #[must_use]
    pub fn new(db: toasty::Db) -> Self {
        Self { db }
    }
}

fn format_sqlite_timestamp(ts: Timestamp) -> String {
    format!("{ts:.9}")
}

impl FlashStore for ToastyFlashStore {
    async fn put(&self, entry: NewFlashEntry) -> Result<()> {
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
        let sql = match db.capability().sql_placeholder {
            Some(SqlPlaceholder::NumberedQuestionMark) => {
                "DELETE FROM cadre_flash \
                 WHERE nonce_hash = ?1 AND recipient_hash = ?2 AND destination = ?3 AND expires_at > ?4 \
                 RETURNING payload_json"
            }
            Some(SqlPlaceholder::DollarNumber) => {
                "DELETE FROM cadre_flash \
                 WHERE nonce_hash = $1 AND recipient_hash = $2 AND destination = $3 AND expires_at > $4 \
                 RETURNING payload_json"
            }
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
            .bind(format_sqlite_timestamp(now))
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
