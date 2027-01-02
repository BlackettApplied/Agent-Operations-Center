//! Thin seam wrapper around `crate::outbox::api`.
//!
//! In default builds (production), every function forwards directly to the frozen
//! `crate::outbox::api` seam owned by Lane C.
//!
//! When compiled with `--features adapter-test-double`, a minimal local SQLite
//! implementation is used so Lane D can verify emit, normalization, signal, and
//! doctor end-to-end before Lane C's branch is merged.

use std::path::PathBuf;
#[cfg(not(feature = "adapter-test-double"))]
use std::path::Path;

#[cfg(not(feature = "adapter-test-double"))]
use aoc_protocol::wire::{EventEnvelope, WireEvent};
#[cfg(not(feature = "adapter-test-double"))]
use rusqlite::Connection;

pub use crate::outbox::api::{EnqueueMeta, InboxRecord, InboxRow};
pub(crate) use crate::outbox::store::begin_write;

/// Resolve the data dir from an explicit CLI flag, `AOC_DATA_DIR` env var, or `default_data_dir()`.
pub fn resolve_data_dir(cli_override: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = cli_override {
        return dir;
    }
    if let Some(env_dir) = std::env::var_os("AOC_DATA_DIR") {
        if !env_dir.is_empty() {
            return PathBuf::from(env_dir);
        }
    }
    default_data_dir()
}

#[cfg(not(feature = "adapter-test-double"))]
pub fn inbox_insert(db_path: &Path, busy_timeout_ms: u64, rec: &InboxRecord) -> Result<(), String> {
    crate::outbox::api::inbox_insert(db_path, busy_timeout_ms, rec)
}

#[cfg(not(feature = "adapter-test-double"))]
pub fn record_dropped(db_path: &Path, reason: &str) {
    crate::outbox::api::record_dropped(db_path, reason)
}

#[cfg(not(feature = "adapter-test-double"))]
pub fn inbox_take(conn: &Connection, limit: usize) -> Result<Vec<InboxRow>, String> {
    crate::outbox::api::inbox_take(conn, limit)
}

#[cfg(not(feature = "adapter-test-double"))]
pub fn inbox_ack(conn: &Connection, ids: &[i64]) -> Result<(), String> {
    crate::outbox::api::inbox_ack(conn, ids)
}

#[cfg(not(feature = "adapter-test-double"))]
pub fn outbox_enqueue(
    conn: &Connection,
    event: WireEvent,
    meta: EnqueueMeta,
) -> Result<EventEnvelope, String> {
    crate::outbox::api::outbox_enqueue(conn, event, meta)
}

#[cfg(not(feature = "adapter-test-double"))]
pub fn adapter_state_get(
    conn: &Connection,
    provider: &str,
    session_id: &str,
) -> Result<Option<String>, String> {
    crate::outbox::api::adapter_state_get(conn, provider, session_id)
}

#[cfg(not(feature = "adapter-test-double"))]
pub fn adapter_state_put(
    conn: &Connection,
    provider: &str,
    session_id: &str,
    json: &str,
) -> Result<(), String> {
    crate::outbox::api::adapter_state_put(conn, provider, session_id, json)
}

#[cfg(not(feature = "adapter-test-double"))]
pub fn default_data_dir() -> PathBuf {
    crate::outbox::api::default_data_dir()
}

// ---------------------------------------------------------------------------
// Minimal SQLite test-double (only compiled under `--features adapter-test-double`)
// ---------------------------------------------------------------------------

#[cfg(feature = "adapter-test-double")]
mod test_double {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use aoc_protocol::wire::{
        EventEnvelope, EventSource, EventSourceKind, Provider, SessionRef, WireEvent, WIRE_VERSION,
    };
    use rand::RngCore;
    use rusqlite::{params, Connection, OptionalExtension};

    use crate::outbox::api::{EnqueueMeta, InboxRecord, InboxRow};
    use crate::outbox::schema::{
        open_db_with_timeout, META_INBOX_DROPPED, META_NEXT_SEQ, META_STREAM_ID,
    };

    pub fn inbox_insert(
        db_path: &Path,
        busy_timeout_ms: u64,
        rec: &InboxRecord,
    ) -> Result<(), String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create db dir: {e}"))?;
        }
        let conn = open_db_with_timeout(db_path, Duration::from_millis(busy_timeout_ms))
            .map_err(|e| format!("open db: {e}"))?;
        conn.execute(
            "INSERT INTO hook_inbox (received_at, provider, event, fields_json, corr_hash)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                rec.received_at_ms.to_string(),
                rec.provider,
                rec.event,
                rec.fields_json,
                rec.corr_hash,
            ],
        )
        .map_err(|e| format!("insert hook_inbox: {e}"))?;
        Ok(())
    }

    pub fn record_dropped(db_path: &Path, _reason: &str) {
        let Ok(conn) = open_db_with_timeout(db_path, Duration::from_millis(100)) else {
            return;
        };
        let current: u64 = conn
            .query_row(
                "SELECT v FROM meta WHERE k = ?1",
                params![META_INBOX_DROPPED],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let _ = conn.execute(
            "INSERT INTO meta (k, v) VALUES (?1, ?2)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![META_INBOX_DROPPED, (current + 1).to_string()],
        );
    }

    pub fn inbox_take(conn: &Connection, limit: usize) -> Result<Vec<InboxRow>, String> {
        let mut stmt = conn
            .prepare(
                "SELECT id, received_at, provider, event, fields_json, corr_hash
                 FROM hook_inbox ORDER BY id ASC LIMIT ?1",
            )
            .map_err(|e| format!("prepare inbox_take: {e}"))?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                let received_raw: String = row.get(1)?;
                let received_at_ms = received_raw.parse::<i64>().unwrap_or(0);
                Ok(InboxRow {
                    id: row.get(0)?,
                    record: InboxRecord {
                        received_at_ms,
                        provider: row.get(2)?,
                        event: row.get(3)?,
                        fields_json: row.get(4)?,
                        corr_hash: row.get(5)?,
                    },
                })
            })
            .map_err(|e| format!("query inbox_take: {e}"))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| format!("row inbox_take: {e}"))?);
        }
        Ok(out)
    }

    pub fn inbox_ack(conn: &Connection, ids: &[i64]) -> Result<(), String> {
        let mut stmt = conn
            .prepare("DELETE FROM hook_inbox WHERE id = ?1")
            .map_err(|e| format!("prepare inbox_ack: {e}"))?;
        for id in ids {
            stmt.execute(params![id])
                .map_err(|e| format!("delete hook_inbox {id}: {e}"))?;
        }
        Ok(())
    }

    pub fn outbox_enqueue(
        conn: &Connection,
        event: WireEvent,
        meta: EnqueueMeta,
    ) -> Result<EventEnvelope, String> {
        let stream_id = match conn
            .query_row(
                "SELECT v FROM meta WHERE k = ?1",
                params![META_STREAM_ID],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| format!("read stream_id: {e}"))?
        {
            Some(s) => s,
            None => {
                let s = random_uuid_like("st");
                conn.execute(
                    "INSERT INTO meta (k, v) VALUES (?1, ?2)
                     ON CONFLICT(k) DO UPDATE SET v = excluded.v",
                    params![META_STREAM_ID, s],
                )
                .map_err(|e| format!("write stream_id: {e}"))?;
                s
            }
        };

        let seq: u64 = conn
            .query_row(
                "SELECT v FROM meta WHERE k = ?1",
                params![META_NEXT_SEQ],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| format!("read next_seq: {e}"))?
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);

        conn.execute(
            "INSERT INTO meta (k, v) VALUES (?1, ?2)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![META_NEXT_SEQ, (seq + 1).to_string()],
        )
        .map_err(|e| format!("bump next_seq: {e}"))?;

        let provider = meta.provider.as_deref().and_then(|p| match p {
            "claude_code" | "claude" => Some(Provider::ClaudeCode),
            "codex" => Some(Provider::Codex),
            "grok" => Some(Provider::Grok),
            _ => None,
        });
        let source_kind = match meta.source_kind.as_str() {
            "agent_hook" => EventSourceKind::AgentHook,
            "observer" => EventSourceKind::Observer,
            "signal" => EventSourceKind::Signal,
            _ => EventSourceKind::System,
        };
        let session = match (provider, meta.session_id) {
            (Some(p), Some(id)) => Some(SessionRef { provider: p, id }),
            _ => None,
        };

        let event_id = random_uuid_like("ev");
        let occurred_at = format_rfc3339_utc(meta.occurred_at_ms);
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

        let body = serde_json::to_string(&envelope).map_err(|e| format!("serialize env: {e}"))?;
        let event_type = serde_json::to_value(&envelope.event)
            .ok()
            .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(String::from))
            .unwrap_or_else(|| "unknown".to_string());

        conn.execute(
            "INSERT INTO outbox (event_id, stream_id, seq, type, body, durable, created_at, attempts, next_attempt_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, 0, ?6)",
            params![event_id, stream_id, seq as i64, event_type, body, occurred_at],
        )
        .map_err(|e| format!("insert outbox: {e}"))?;

        Ok(envelope)
    }

    pub fn adapter_state_get(
        conn: &Connection,
        provider: &str,
        session_id: &str,
    ) -> Result<Option<String>, String> {
        conn.query_row(
            "SELECT json FROM adapter_state WHERE provider = ?1 AND session_id = ?2",
            params![provider, session_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| format!("adapter_state_get: {e}"))
    }

    pub fn adapter_state_put(
        conn: &Connection,
        provider: &str,
        session_id: &str,
        json: &str,
    ) -> Result<(), String> {
        conn.execute(
            "INSERT INTO adapter_state (provider, session_id, json) VALUES (?1, ?2, ?3)
             ON CONFLICT(provider, session_id) DO UPDATE SET json = excluded.json",
            params![provider, session_id, json],
        )
        .map_err(|e| format!("adapter_state_put: {e}"))?;
        Ok(())
    }

    pub fn default_data_dir() -> PathBuf {
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            return PathBuf::from(home).join(".aoc");
        }
        PathBuf::from(".aoc")
    }

    fn random_uuid_like(prefix: &str) -> String {
        let mut bytes = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut bytes);
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut s = format!("{prefix}_{now_ms:012x}_");
        for b in bytes {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    fn format_rfc3339_utc(ms: i64) -> String {
        let secs = ms.div_euclid(1_000);
        let rem_ms = ms.rem_euclid(1_000);
        let days = secs.div_euclid(86_400);
        let day_secs = secs.rem_euclid(86_400);
        let hour = day_secs / 3_600;
        let min = (day_secs % 3_600) / 60;
        let sec = day_secs % 60;
        let (year, month, day) = civil_from_days(days);
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{rem_ms:03}Z")
    }

    fn civil_from_days(z: i64) -> (i64, u32, u32) {
        let z = z + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097) as u64;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = (yoe as i64) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = y + if m <= 2 { 1 } else { 0 };
        (y, m as u32, d as u32)
    }
}

#[cfg(feature = "adapter-test-double")]
pub use test_double::{
    adapter_state_get, adapter_state_put, default_data_dir, inbox_ack, inbox_insert, inbox_take,
    outbox_enqueue, record_dropped,
};
