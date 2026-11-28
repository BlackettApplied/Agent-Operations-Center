//! Local SQLite WAL schema for the observer (`plans/protocol-v0.md` §9).
//!
//! Single SQLite file with four tables:
//! - `hook_inbox`: raw allowlisted hook events written by `aoc emit`
//! - `adapter_state`: per-session correlation state maintained by the daemon adapter
//! - `outbox`: bounded delivery queue of normalized wire envelopes
//! - `meta`: key-value store for installation_id, stream_id, next_seq, registration_id, and drop counters
//!
//! Ed25519 private keys are never stored in SQLite; they live in a separate 0600 / user-ACL file.

#![allow(dead_code)]

use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;

/// Current local SQLite schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// Default SQLite busy timeout in milliseconds.
/// Callers with stricter latency budgets (such as `aoc emit`) can use `open_db_with_timeout`.
pub const DEFAULT_BUSY_TIMEOUT_MS: u64 = 1_500;

/// Well-known keys stored in the `meta` table.
pub const META_INSTALLATION_ID: &str = "installation_id";
pub const META_STREAM_ID: &str = "stream_id";
pub const META_NEXT_SEQ: &str = "next_seq";
pub const META_REGISTRATION_ID: &str = "registration_id";
pub const META_INBOX_DROPPED: &str = "inbox_dropped";
pub const META_OUTBOX_DROPPED: &str = "outbox_dropped";

/// V1 DDL migration for the observer local SQLite database (`protocol-v0.md` §9).
pub const MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS hook_inbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    received_at TEXT NOT NULL,
    provider TEXT NOT NULL,
    event TEXT NOT NULL,
    fields_json TEXT NOT NULL,
    corr_hash TEXT
);

CREATE TABLE IF NOT EXISTS adapter_state (
    provider TEXT NOT NULL,
    session_id TEXT NOT NULL,
    json TEXT NOT NULL,
    PRIMARY KEY (provider, session_id)
);

CREATE TABLE IF NOT EXISTS outbox (
    event_id TEXT PRIMARY KEY NOT NULL,
    stream_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    type TEXT NOT NULL,
    body TEXT NOT NULL,
    durable INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_outbox_next_attempt
    ON outbox (next_attempt_at, seq);

CREATE INDEX IF NOT EXISTS idx_outbox_durable_created
    ON outbox (durable, created_at);

CREATE TABLE IF NOT EXISTS meta (
    k TEXT PRIMARY KEY NOT NULL,
    v TEXT NOT NULL
);

PRAGMA user_version = 1;
"#;

/// Open (or create) the observer SQLite database at `path`, enable WAL mode and the default
/// busy timeout, and apply the v1 schema migration idempotently.
pub fn open_db(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    open_db_with_timeout(path, Duration::from_millis(DEFAULT_BUSY_TIMEOUT_MS))
}

/// Open (or create) the observer SQLite database at `path` with an explicit `busy_timeout`.
pub fn open_db_with_timeout(
    path: impl AsRef<Path>,
    busy_timeout: Duration,
) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(busy_timeout)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.execute_batch(MIGRATION_V1)?;
    Ok(conn)
}
