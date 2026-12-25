//! `ostrakon-index` — the derived SQLite index over an ostrakon repository.
//!
//! Every record (sealed or staged) is ingested here with its full envelope
//! line, and projected into query tables for the UI. **Derived** tables can
//! always be rebuilt from `bundles/` + `staging/` ([`Index::clear_derived`] +
//! re-ingest). **State** tables (fetch cursors, user selections, budget) are
//! working state and survive a rebuild.

mod ingest;
mod jobs;
mod query;

use std::path::Path;

pub use ingest::Ingested;
pub use jobs::*;
pub use query::*;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;

/// Index schema version (bump to force a rebuild).
pub const SCHEMA_VERSION: &str = "6";

/// Derived tables, dropped when the schema version changes.
const DERIVED_TABLES: [&str; 15] = [
    "records",
    "users",
    "guilds",
    "channels",
    "messages",
    "messages_fts",
    "message_blobs",
    "blobs",
    "members",
    "relationships",
    "profiles",
    "notes",
    "absences",
    "gaps",
    "deletions",
];

/// Errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// SQLite failure.
    #[error("index: {0}")]
    Sql(#[from] rusqlite::Error),
    /// JSON failure.
    #[error("index JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Format failure.
    #[error(transparent)]
    Format(#[from] ostrakon_format::Error),
    /// A read-only open found an index that needs a rebuild.
    #[error("index needs a rebuild")]
    Stale,
}

/// Result alias.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The index database.
pub struct Index {
    conn: Connection,
}

/// Snowflake ids are stored as SQLite INTEGER (i64). Discord ids fit until ~2084;
/// the index is a rebuildable cache, so this can change without touching archives.
pub(crate) fn sid(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

impl Index {
    /// Open (or create) the index at `path`. Returns `(index, needs_rebuild)`.
    pub fn open(path: &Path) -> Result<(Self, bool)> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    /// Open the index read-only (while another process writes it; WAL mode
    /// lets readers proceed). Fails if the index needs a rebuild.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(60))?;
        let idx = Self { conn };
        if idx.meta("schema_version")?.as_deref() != Some(SCHEMA_VERSION) {
            return Err(Error::Stale);
        }
        Ok(idx)
    }

    /// An in-memory index (tests).
    pub fn in_memory() -> Result<Self> {
        Ok(Self::init(Connection::open_in_memory()?)?.0)
    }

    fn init(conn: Connection) -> Result<(Self, bool)> {
        conn.busy_timeout(std::time::Duration::from_secs(60))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);",
        )?;
        let old: Option<String> = conn
            .query_row("SELECT v FROM meta WHERE k = 'schema_version'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if old.is_some() && old.as_deref() != Some(SCHEMA_VERSION) {
            // Derived tables may have changed shape; state tables are kept.
            for t in DERIVED_TABLES {
                conn.execute_batch(&format!("DROP TABLE IF EXISTS {t};"))?;
            }
        }
        conn.execute_batch(include_str!("schema.sql"))?;
        let idx = Self { conn };
        let v = idx.meta("schema_version")?;
        let rebuild = v.as_deref() != Some(SCHEMA_VERSION);
        if rebuild {
            idx.set_meta("schema_version", SCHEMA_VERSION)?;
        }
        Ok((idx, rebuild))
    }

    /// Raw connection (advanced queries).
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Run `f` in a transaction.
    pub fn tx<T>(&mut self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN")?;
        match f(self) {
            Ok(v) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(v)
            },
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            },
        }
    }

    /// Read a meta value.
    pub fn meta(&self, k: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT v FROM meta WHERE k = ?1", [k], |r| r.get(0))
            .optional()?)
    }

    /// Write a meta value.
    pub fn set_meta(&self, k: &str, v: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta (k, v) VALUES (?1, ?2) ON CONFLICT (k) DO UPDATE SET v = excluded.v",
            params![k, v],
        )?;
        Ok(())
    }

    /// Drop all derived data (keeps state tables).
    pub fn clear_derived(&self) -> Result<()> {
        self.conn.execute_batch(
            "DELETE FROM records; DELETE FROM users; DELETE FROM guilds; DELETE FROM channels; DELETE FROM messages;
             INSERT INTO messages_fts (messages_fts) VALUES ('delete-all');
             DELETE FROM message_blobs; DELETE FROM blobs; DELETE FROM members; DELETE FROM relationships;
             DELETE FROM profiles; DELETE FROM notes;
             DELETE FROM absences; DELETE FROM gaps; DELETE FROM deletions;",
        )?;
        Ok(())
    }

    /// Add `n` requests to today's (UTC) budget counter; returns the new total.
    pub fn add_requests(&self, day: &str, n: u64) -> Result<u64> {
        self.conn.execute(
            "INSERT INTO budget (day, requests) VALUES (?1, ?2) ON CONFLICT (day) DO UPDATE SET requests = requests + ?2",
            params![day, i64::try_from(n).unwrap_or(i64::MAX)],
        )?;
        self.requests_on(day)
    }

    /// Requests counted on `day`.
    pub fn requests_on(&self, day: &str) -> Result<u64> {
        let n: Option<i64> = self
            .conn
            .query_row("SELECT requests FROM budget WHERE day = ?1", [day], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(n.and_then(|n| u64::try_from(n).ok()).unwrap_or(0))
    }
}
