//! Seam between Lane C (core/outbox owner) and Lane D (adapters). FROZEN for M1.
//!
//! Lane C implements these bodies. Lane D calls them and must not touch SQLite directly.
//! Signatures may gain optional parameters only via new functions; do not change existing ones.

use aoc_protocol::wire::{EventEnvelope, WireEvent};
use rusqlite::Connection;

/// One allowlisted hook record written by `aoc emit` (protocol-v0 §1, §9 `hook_inbox`).
#[derive(Debug, Clone)]
pub struct InboxRecord {
    /// "claude_code" | "codex"
    pub provider: String,
    /// Raw hook event name, e.g. "PreToolUse".
    pub event: String,
    /// Allowlisted fields only (ids, tool_name, permission_mode, derived repo/branch, host_app, timestamps).
    /// Never prompt, tool_input, tool_response, or last_assistant_message.
    pub fields_json: String,
    /// Local-only sha256(tool_name + "\0" + command_or_input) as hex, when the event carries tool input.
    pub corr_hash: Option<String>,
    /// Observer-clock epoch ms when the hook fired.
    pub received_at_ms: i64,
}

/// A row read back from the inbox by the daemon's adapter loop.
#[derive(Debug, Clone)]
pub struct InboxRow {
    pub id: i64,
    pub record: InboxRecord,
}

/// Fast path for `aoc emit`: open (WAL, short busy timeout), insert one row, return.
/// On failure the caller bumps the dropped counter via [`record_dropped`] and still exits 0.
pub fn inbox_insert(db_path: &std::path::Path, busy_timeout_ms: u64, rec: &InboxRecord) -> Result<(), String> {
    let _ = (db_path, busy_timeout_ms, rec);
    todo!("Lane C")
}

/// Best-effort dropped-event counter (separate tiny write; reported later as `observer.gap`).
pub fn record_dropped(db_path: &std::path::Path, reason: &str) {
    let _ = (db_path, reason);
    todo!("Lane C")
}

/// Daemon: read up to `limit` unprocessed inbox rows in id order.
pub fn inbox_take(conn: &Connection, limit: usize) -> Result<Vec<InboxRow>, String> {
    let _ = (conn, limit);
    todo!("Lane C")
}

/// Daemon: mark inbox rows processed (delete) after their events are enqueued, in the same transaction.
pub fn inbox_ack(conn: &Connection, ids: &[i64]) -> Result<(), String> {
    let _ = (conn, ids);
    todo!("Lane C")
}

/// Daemon: wrap a normalized event in an envelope (event_id uuidv7, stream_id, next seq, occurred_at)
/// and append it to the bounded outbox. Returns the envelope as enqueued.
pub fn outbox_enqueue(conn: &Connection, event: WireEvent, meta: EnqueueMeta) -> Result<EventEnvelope, String> {
    let _ = (conn, event, meta);
    todo!("Lane C")
}

/// Envelope fields the adapter knows; the outbox fills ids, stream, seq.
#[derive(Debug, Clone)]
pub struct EnqueueMeta {
    pub source_kind: String,              // "agent_hook" | "observer" | "signal" | "system"
    pub provider: Option<String>,         // "claude_code" | "codex"
    pub provider_version: Option<String>,
    pub session_id: Option<String>,       // provider session id
    pub turn_id: Option<String>,
    pub occurred_at_ms: i64,
}

/// Adapter correlation state, keyed by (provider, session_id). Opaque JSON owned by Lane D.
pub fn adapter_state_get(conn: &Connection, provider: &str, session_id: &str) -> Result<Option<String>, String> {
    let _ = (conn, provider, session_id);
    todo!("Lane C")
}

pub fn adapter_state_put(conn: &Connection, provider: &str, session_id: &str, json: &str) -> Result<(), String> {
    let _ = (conn, provider, session_id, json);
    todo!("Lane C")
}

/// Default local data dir: `~/.aoc/` (Windows: `%USERPROFILE%\.aoc\`). DB at `<dir>/aoc.db`, key at `<dir>/key`.
pub fn default_data_dir() -> std::path::PathBuf {
    todo!("Lane C")
}
