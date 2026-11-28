//! Local SQLite WAL schema for the observer (`plans/protocol-v0.md` §9).
//!
//! Single SQLite file with five tables:
//! - `hook_inbox`: raw allowlisted hook events written by `aoc emit`
//! - `adapter_state`: per-session correlation state maintained by the daemon adapter
//! - `outbox`: bounded delivery queue of normalized wire envelopes
//! - `outbox_quarantine`: permanently rejected events removed from retry loop
//! - `meta`: key-value store for installation_id, stream_id, next_seq, registration_id,
//!   enrollment state, and drop counters
//!
//! Ed25519 private keys are never stored in SQLite; they live in a separate 0600 / user-ACL file.

#![allow(dead_code)]

use std::fs;
use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;

/// Current local SQLite schema version.
pub const SCHEMA_VERSION: u32 = 2;

/// Default SQLite busy timeout in milliseconds.
/// Callers with stricter latency budgets (such as `aoc emit`) can use `open_db_with_timeout`.
pub const DEFAULT_BUSY_TIMEOUT_MS: u64 = 1_500;

/// Well-known keys stored in the `meta` table.
pub const META_INSTALLATION_ID: &str = "installation_id";
pub const META_STREAM_ID: &str = "stream_id";
pub const META_NEXT_SEQ: &str = "next_seq";
pub const META_REGISTRATION_ID: &str = "registration_id";
pub const META_MACHINE_ID: &str = "machine_id";
/// Server URL that issued the current registration; a different configured server forces re-enrollment.
pub const META_REGISTERED_SERVER: &str = "registered_server_url";
pub const META_INBOX_DROPPED: &str = "inbox_dropped";
pub const META_INBOX_DROPPED_REPORTED: &str = "inbox_dropped_reported";
pub const META_INBOX_DROPPED_SINCE: &str = "inbox_dropped_since";
pub const META_OUTBOX_DROPPED: &str = "outbox_dropped";
pub const META_OUTBOX_DROPPED_REPORTED: &str = "outbox_dropped_reported";
pub const META_OUTBOX_DROPPED_SINCE: &str = "outbox_dropped_since";
pub const META_RECONCILED_THROUGH_SEQ: &str = "reconciled_through_seq";
pub const META_LAST_SEND_AT: &str = "last_send_at";
pub const META_LAST_SNAPSHOT_AT: &str = "last_snapshot_at";
pub const META_ENROLLMENT_STATE: &str = "enrollment_state";
pub const META_ENROLLMENT_REQUEST_ID: &str = "enrollment_request_id";
pub const META_ENROLLMENT_CODE: &str = "enrollment_verification_code";
pub const META_ENROLLMENT_FINGERPRINT: &str = "enrollment_key_fingerprint";
pub const META_ENROLLMENT_EXPIRES_AT: &str = "enrollment_expires_at";
pub const META_LAST_EVENT_AT_CLAUDE: &str = "last_event_at_claude_code";
pub const META_LAST_EVENT_AT_CODEX: &str = "last_event_at_codex";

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

/// V2 additive migration: quarantine table for server-rejected events.
pub const MIGRATION_V2: &str = r#"
CREATE TABLE IF NOT EXISTS outbox_quarantine (
    event_id TEXT PRIMARY KEY NOT NULL,
    stream_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    type TEXT NOT NULL,
    body TEXT NOT NULL,
    reason TEXT,
    quarantined_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_outbox_quarantine_time
    ON outbox_quarantine (quarantined_at);

PRAGMA user_version = 2;
"#;

/// Open (or create) the observer SQLite database at `path`, enable WAL mode and the default
/// busy timeout, and apply schema migrations idempotently.
pub fn open_db(path: impl AsRef<Path>) -> rusqlite::Result<Connection> {
    open_db_with_timeout(path, Duration::from_millis(DEFAULT_BUSY_TIMEOUT_MS))
}

/// Open (or create) the observer SQLite database at `path` with an explicit `busy_timeout`.
///
/// Fast-paths schema checks using `PRAGMA user_version` so latency-sensitive callers like
/// `aoc emit` avoid taking unnecessary DDL write locks once the DB is initialized.
pub fn open_db_with_timeout(
    path: impl AsRef<Path>,
    busy_timeout: Duration,
) -> rusqlite::Result<Connection> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }

    let conn = Connection::open(path)?;
    conn.busy_timeout(busy_timeout)?;

    let user_version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if user_version < SCHEMA_VERSION {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        if user_version < 1 {
            conn.execute_batch(MIGRATION_V1)?;
        }
        if user_version < 2 {
            conn.execute_batch(MIGRATION_V2)?;
        }
    } else {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
    }

    Ok(conn)
}
