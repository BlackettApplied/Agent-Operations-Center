//! Seam between Lane C (core/outbox owner) and Lane D (adapters). FROZEN for M1.
//!
//! Lane C implements these bodies. Lane D calls them and must not touch SQLite directly.
//! Signatures may gain optional parameters only via new functions; do not change existing ones.

#![allow(dead_code)]

use std::env;
use std::path::PathBuf;
use std::time::Duration;

use aoc_protocol::wire::{
    EventEnvelope, EventSource, EventSourceKind, SessionRef, WireEvent, WIRE_VERSION,
};
use aoc_protocol::Provider;
use rusqlite::{params, Connection, OptionalExtension};

use crate::outbox::schema::{
    open_db_with_timeout, META_INBOX_DROPPED, META_INBOX_DROPPED_SINCE, META_OUTBOX_DROPPED,
    META_OUTBOX_DROPPED_SINCE,
};
use crate::outbox::store::{
    allocate_next_seq, enforce_outbox_bounds, ensure_stream_id, meta_increment, meta_set_if_absent,
    outbox_max_bytes, record_provider_last_event_at, wire_event_is_durable, wire_event_type_name,
};
use crate::outbox::time::{ms_to_rfc3339_utc, new_uuid_v7, now_ms, now_rfc3339_utc};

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
pub fn inbox_insert(
    db_path: &std::path::Path,
    busy_timeout_ms: u64,
    rec: &InboxRecord,
) -> Result<(), String> {
    let conn = open_db_with_timeout(db_path, Duration::from_millis(busy_timeout_ms))
        .map_err(|e| format!("open_db_with_timeout failed: {e}"))?;

    conn.execute(
        "INSERT INTO hook_inbox (received_at, provider, event, fields_json, corr_hash) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            rec.received_at_ms.to_string(),
            rec.provider,
            rec.event,
            rec.fields_json,
            rec.corr_hash
        ],
    )
    .map_err(|e| format!("hook_inbox insert failed: {e}"))?;

    Ok(())
}

/// Best-effort dropped-event counter (separate tiny write; reported later as `observer.gap`).
pub fn record_dropped(db_path: &std::path::Path, reason: &str) {
    let Ok(conn) = open_db_with_timeout(db_path, Duration::from_millis(50)) else {
        return;
    };
    let (count_key, since_key) = match reason {
        "outbox_full" => (META_OUTBOX_DROPPED, META_OUTBOX_DROPPED_SINCE),
        _ => (META_INBOX_DROPPED, META_INBOX_DROPPED_SINCE),
    };
    let _ = meta_increment(&conn, count_key, 1);
    let _ = meta_set_if_absent(&conn, since_key, &now_rfc3339_utc());
    // Per provider, with the time of the latest drop, so the wall shows a drop once, under
    // the provider that lost it, and lets it age out.
    if let Some(provider) = reason
        .strip_prefix("inbox_busy:")
        .filter(|p| matches!(*p, "claude_code" | "codex"))
    {
        let _ = meta_increment(&conn, &format!("inbox_dropped_{provider}"), 1);
        let _ = crate::outbox::store::meta_set(
            &conn,
            &format!("inbox_dropped_last_at_{provider}"),
            &now_rfc3339_utc(),
        );
    }
}

/// Daemon: read up to `limit` unprocessed inbox rows in id order.
pub fn inbox_take(conn: &Connection, limit: usize) -> Result<Vec<InboxRow>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, received_at, provider, event, fields_json, corr_hash \
             FROM hook_inbox \
             ORDER BY id ASC \
             LIMIT ?1",
        )
        .map_err(|e| format!("inbox_take prepare failed: {e}"))?;

    let rows = stmt
        .query_map(params![limit as i64], |row| {
            let id: i64 = row.get(0)?;
            let received_raw: String = row.get(1)?;
            let provider: String = row.get(2)?;
            let event: String = row.get(3)?;
            let fields_json: String = row.get(4)?;
            let corr_hash: Option<String> = row.get(5)?;
            let received_at_ms = received_raw.parse::<i64>().unwrap_or_else(|_| now_ms());
            Ok(InboxRow {
                id,
                record: InboxRecord {
                    provider,
                    event,
                    fields_json,
                    corr_hash,
                    received_at_ms,
                },
            })
        })
        .map_err(|e| format!("inbox_take query failed: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("inbox_take row read failed: {e}"))?;

    Ok(rows)
}

/// Daemon: mark inbox rows processed (delete) after their events are enqueued, in the same transaction.
pub fn inbox_ack(conn: &Connection, ids: &[i64]) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    for chunk in ids.chunks(500) {
        let placeholders = std::iter::repeat("?")
            .take(chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("DELETE FROM hook_inbox WHERE id IN ({placeholders})");
        let params: Vec<&dyn rusqlite::ToSql> =
            chunk.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
        conn.execute(&sql, params.as_slice())
            .map_err(|e| format!("inbox_ack delete failed: {e}"))?;
    }
    Ok(())
}

/// Daemon: wrap a normalized event in an envelope (event_id uuidv7, stream_id, next seq, occurred_at)
/// and append it to the bounded outbox. Returns the envelope as enqueued.
pub fn outbox_enqueue(
    conn: &Connection,
    event: WireEvent,
    meta: EnqueueMeta,
) -> Result<EventEnvelope, String> {
    let source_kind = parse_source_kind(&meta.source_kind)?;
    let provider = parse_provider(meta.provider.as_deref())?;
    let session = match (&meta.session_id, provider) {
        (Some(id), Some(prov)) if !id.is_empty() => Some(SessionRef {
            provider: prov,
            id: id.clone(),
        }),
        _ => None,
    };

    let occurred_at = ms_to_rfc3339_utc(meta.occurred_at_ms);
    let event_type = wire_event_type_name(&event);
    let durable = wire_event_is_durable(&event);

    // Use a SAVEPOINT so this is atomic both standalone and inside a caller-managed transaction.
    conn.execute_batch("SAVEPOINT aoc_outbox_enqueue")
        .map_err(|e| format!("outbox_enqueue savepoint failed: {e}"))?;

    let result = (|| -> Result<EventEnvelope, String> {
        let stream_id = ensure_stream_id(conn)?;
        let seq = allocate_next_seq(conn)?;
        let event_id = new_uuid_v7();

        let envelope = EventEnvelope {
            v: WIRE_VERSION,
            event_id: event_id.clone(),
            stream_id: stream_id.clone(),
            seq,
            occurred_at: occurred_at.clone(),
            source: EventSource {
                kind: source_kind,
                provider,
                provider_version: meta.provider_version,
                adapter_version: env!("CARGO_PKG_VERSION").to_string(),
            },
            session,
            turn_id: meta.turn_id,
            event,
        };

        let body = serde_json::to_string(&envelope)
            .map_err(|e| format!("outbox_enqueue serialize failed: {e}"))?;

        if body.len() > outbox_max_bytes() {
            return Err(format!(
                "OVERSIZED: event body ({} bytes) exceeds outbox max size ({} bytes)",
                body.len(),
                outbox_max_bytes()
            ));
        }

        enforce_outbox_bounds(conn, body.len())?;

        let now = now_rfc3339_utc();
        conn.execute(
            "INSERT INTO outbox \
             (event_id, stream_id, seq, type, body, durable, created_at, attempts, next_attempt_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?7)",
            params![
                event_id,
                stream_id,
                seq as i64,
                event_type,
                body,
                if durable { 1i64 } else { 0i64 },
                now,
            ],
        )
        .map_err(|e| format!("outbox insert failed: {e}"))?;

        if let Some(prov) = provider {
            let _ = record_provider_last_event_at(conn, prov, &occurred_at);
        }

        Ok(envelope)
    })();

    match result {
        Ok(env) => {
            conn.execute_batch("RELEASE SAVEPOINT aoc_outbox_enqueue")
                .map_err(|e| format!("outbox_enqueue release savepoint failed: {e}"))?;
            Ok(env)
        }
        Err(err) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT aoc_outbox_enqueue; RELEASE SAVEPOINT aoc_outbox_enqueue;",
            );
            if err.starts_with("OVERSIZED:") {
                let _ = meta_increment(conn, META_OUTBOX_DROPPED, 1);
                let _ = meta_set_if_absent(conn, META_OUTBOX_DROPPED_SINCE, &now_rfc3339_utc());
            }
            Err(err)
        }
    }
}

/// Envelope fields the adapter knows; the outbox fills ids, stream, seq.
#[derive(Debug, Clone)]
pub struct EnqueueMeta {
    pub source_kind: String, // "agent_hook" | "observer" | "signal" | "system"
    pub provider: Option<String>, // "claude_code" | "codex"
    pub provider_version: Option<String>,
    pub session_id: Option<String>, // provider session id
    pub turn_id: Option<String>,
    pub occurred_at_ms: i64,
}

/// Adapter correlation state, keyed by (provider, session_id). Opaque JSON owned by Lane D.
pub fn adapter_state_get(
    conn: &Connection,
    provider: &str,
    session_id: &str,
) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT json FROM adapter_state WHERE provider = ?1 AND session_id = ?2",
        params![provider, session_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(|e| format!("adapter_state_get failed: {e}"))
}

pub fn adapter_state_put(
    conn: &Connection,
    provider: &str,
    session_id: &str,
    json: &str,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO adapter_state (provider, session_id, json) VALUES (?1, ?2, ?3) \
         ON CONFLICT(provider, session_id) DO UPDATE SET json = excluded.json",
        params![provider, session_id, json],
    )
    .map_err(|e| format!("adapter_state_put failed: {e}"))?;
    Ok(())
}

/// Default local data dir: `~/.aoc/` (Windows: `%USERPROFILE%\.aoc\`). DB at `<dir>/aoc.db`, key at `<dir>/key`.
pub fn default_data_dir() -> PathBuf {
    if let Ok(override_dir) = env::var("AOC_DATA_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    #[cfg(windows)]
    {
        if let Ok(profile) = env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                return PathBuf::from(profile).join(".aoc");
            }
        }
    }

    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".aoc");
        }
    }

    PathBuf::from(".aoc")
}

fn parse_source_kind(raw: &str) -> Result<EventSourceKind, String> {
    match raw {
        "agent_hook" => Ok(EventSourceKind::AgentHook),
        "observer" => Ok(EventSourceKind::Observer),
        "signal" => Ok(EventSourceKind::Signal),
        "system" => Ok(EventSourceKind::System),
        other => Err(format!("unknown source_kind: {other}")),
    }
}

fn parse_provider(raw: Option<&str>) -> Result<Option<Provider>, String> {
    match raw {
        None | Some("") => Ok(None),
        Some("claude_code") | Some("claude") => Ok(Some(Provider::ClaudeCode)),
        Some("codex") => Ok(Some(Provider::Codex)),
        Some(other) => Err(format!("unknown provider: {other}")),
    }
}
