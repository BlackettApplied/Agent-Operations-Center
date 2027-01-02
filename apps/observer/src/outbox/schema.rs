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
pub const SCHEMA_VERSION: u32 = 4;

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
pub const META_LAST_EVENT_AT_GROK: &str = "last_event_at_grok";
pub const META_LAST_EVENT_AT_CODEX: &str = "last_event_at_codex";
/// Server URL that owns the local token usage state (cursors, dedupe ledger, buckets, backfill).
/// Cleared only when the configured server URL changes, not on same-server re-enrollment.
pub const META_TOKEN_STATE_SERVER: &str = "token_state_server_url";
/// Persisted initial backfill cutoff (first-run start minus 8 days) held until the backlog finishes.
pub const META_TOKEN_BACKFILL_CUTOFF_MS: &str = "token_backfill_cutoff_ms";
/// Set to `"1"` once the initial 8-day token backfill has fully caught up.
pub const META_TOKEN_BACKFILL_DONE: &str = "token_backfill_done";
/// Path of the file deferred when a scan pass exhausted its byte budget, so the next pass starts
/// with it first and large lines can never be starved by active newer files.
pub const META_TOKEN_DEFERRED_FILE: &str = "token_deferred_file";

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

/// V3 additive migration: incremental token usage cursors, dedupe ledger, and per-minute buckets.
pub const MIGRATION_V3: &str = r#"
CREATE TABLE IF NOT EXISTS token_file_cursors (
    path TEXT PRIMARY KEY NOT NULL,
    provider TEXT NOT NULL,
    byte_offset INTEGER NOT NULL,
    file_size INTEGER NOT NULL,
    mtime_ms INTEGER NOT NULL,
    head_hash TEXT,
    head_len INTEGER NOT NULL DEFAULT 0,
    tail_hash TEXT,
    tail_len INTEGER NOT NULL DEFAULT 0,
    caught_up INTEGER NOT NULL DEFAULT 0,
    skipping_line INTEGER NOT NULL DEFAULT 0,
    state_json TEXT,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS token_dedupe_keys (
    dedupe_key TEXT PRIMARY KEY NOT NULL,
    bucket_at_ms INTEGER NOT NULL,
    provider TEXT NOT NULL,
    account TEXT NOT NULL,
    model TEXT NOT NULL,
    speed TEXT NOT NULL,
    uncached_input INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_creation_total INTEGER NOT NULL,
    cache_creation_1h INTEGER NOT NULL,
    output INTEGER NOT NULL,
    reasoning INTEGER NOT NULL,
    seen_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_token_dedupe_keys_bucket_at
    ON token_dedupe_keys (bucket_at_ms);

CREATE INDEX IF NOT EXISTS idx_token_dedupe_keys_seen_at
    ON token_dedupe_keys (seen_at_ms);

CREATE TABLE IF NOT EXISTS token_usage_buckets (
    bucket_at_ms INTEGER NOT NULL,
    provider TEXT NOT NULL,
    account TEXT NOT NULL,
    model TEXT NOT NULL,
    speed TEXT NOT NULL,
    uncached_input INTEGER NOT NULL DEFAULT 0,
    cache_read INTEGER NOT NULL DEFAULT 0,
    cache_write_5m INTEGER NOT NULL DEFAULT 0,
    cache_write_1h INTEGER NOT NULL DEFAULT 0,
    output INTEGER NOT NULL DEFAULT 0,
    reasoning INTEGER NOT NULL DEFAULT 0,
    requests INTEGER NOT NULL DEFAULT 0,
    dirty INTEGER NOT NULL DEFAULT 1,
    revision INTEGER NOT NULL DEFAULT 1,
    in_flight_event_id TEXT,
    in_flight_revision INTEGER NOT NULL DEFAULT 0,
    next_retry_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (bucket_at_ms, provider, account, model, speed)
);

CREATE INDEX IF NOT EXISTS idx_token_usage_buckets_dirty
    ON token_usage_buckets (dirty) WHERE dirty = 1;

CREATE INDEX IF NOT EXISTS idx_token_usage_buckets_in_flight
    ON token_usage_buckets (in_flight_event_id) WHERE in_flight_event_id IS NOT NULL;

PRAGMA user_version = 3;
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

    let mut conn = Connection::open(path)?;
    conn.busy_timeout(busy_timeout)?;

    let user_version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if user_version < SCHEMA_VERSION {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // Concurrent hooks may have migrated the database while we waited for the writer.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user_version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if user_version < 1 {
            tx.execute_batch(MIGRATION_V1)?;
        }
        if user_version < 2 {
            tx.execute_batch(MIGRATION_V2)?;
        }
        if user_version < 3 {
            tx.execute_batch(MIGRATION_V3)?;
        }
        if user_version < 4 {
            tx.execute_batch("ALTER TABLE token_dedupe_keys ADD COLUMN requests INTEGER NOT NULL DEFAULT 1;
                              PRAGMA user_version = 4;")?;
        }
        tx.commit()?;
    } else {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
    }

    Ok(conn)
}
