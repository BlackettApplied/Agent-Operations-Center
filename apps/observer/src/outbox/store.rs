//! Daemon-facing SQLite outbox, quarantine, and metadata operations.

use std::env;

use aoc_protocol::wire::{ObserverGapReason, WireEvent};
use aoc_protocol::Provider;
use rusqlite::{params, Connection, OptionalExtension};

use crate::outbox::schema::{
    META_ENROLLMENT_CODE, META_ENROLLMENT_EXPIRES_AT, META_ENROLLMENT_FINGERPRINT,
    META_ENROLLMENT_REQUEST_ID, META_ENROLLMENT_STATE, META_INBOX_DROPPED,
    META_INBOX_DROPPED_REPORTED, META_INBOX_DROPPED_SINCE, META_INSTALLATION_ID,
    META_LAST_EVENT_AT_CLAUDE, META_LAST_EVENT_AT_CODEX, META_LAST_SEND_AT,
    META_LAST_SNAPSHOT_AT, META_MACHINE_ID, META_NEXT_SEQ, META_OUTBOX_DROPPED,
    META_OUTBOX_DROPPED_REPORTED, META_OUTBOX_DROPPED_SINCE, META_RECONCILED_THROUGH_SEQ,
    META_REGISTRATION_ID, META_STREAM_ID,
};
use crate::outbox::time::{new_uuid_v4, new_uuid_v7, now_rfc3339_utc};

/// Default hard row cap for the local outbox (50k rows).
pub const DEFAULT_OUTBOX_MAX_ROWS: usize = 50_000;
/// Default hard serialized-body cap for the local outbox (50 MB).
pub const DEFAULT_OUTBOX_MAX_BYTES: usize = 50 * 1024 * 1024;
/// Hard row cap for the quarantine table so rejected events never fill disk either.
pub const MAX_QUARANTINE_ROWS: usize = 1_000;

pub fn outbox_max_rows() -> usize {
    env::var("AOC_OUTBOX_MAX_ROWS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_OUTBOX_MAX_ROWS)
}

pub fn outbox_max_bytes() -> usize {
    env::var("AOC_OUTBOX_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_OUTBOX_MAX_BYTES)
}

pub fn wire_event_type_name(event: &WireEvent) -> &'static str {
    match event {
        WireEvent::ObserverStarted(_) => "observer.started",
        WireEvent::ObserverGap(_) => "observer.gap",
        WireEvent::SessionStarted(_) => "session.started",
        WireEvent::SessionEnded(_) => "session.ended",
        WireEvent::TurnStarted(_) => "turn.started",
        WireEvent::TurnCompleted(_) => "turn.completed",
        WireEvent::TurnFailed(_) => "turn.failed",
        WireEvent::TurnInterrupted(_) => "turn.interrupted",
        WireEvent::ToolStarted(_) => "tool.started",
        WireEvent::ToolCompleted(_) => "tool.completed",
        WireEvent::ToolFailed(_) => "tool.failed",
        WireEvent::ToolBatchCompleted(_) => "tool.batch_completed",
        WireEvent::PermissionRequested(_) => "permission.requested",
        WireEvent::SubagentStarted(_) => "subagent.started",
        WireEvent::SubagentCompleted(_) => "subagent.completed",
        WireEvent::SignalRaised(_) => "signal.raised",
        WireEvent::SignalCleared(_) => "signal.cleared",
        WireEvent::SessionBackground(_) => "session.background",
        WireEvent::SessionContext(_) => "session.context",
    }
}

/// Durable lifecycle/attention events are preserved ahead of high-volume tool/subagent chatter
/// when the bounded outbox reaches capacity.
pub fn wire_event_is_durable(event: &WireEvent) -> bool {
    !matches!(
        event,
        WireEvent::ToolStarted(_)
            | WireEvent::ToolCompleted(_)
            | WireEvent::ToolFailed(_)
            | WireEvent::ToolBatchCompleted(_)
            | WireEvent::SubagentStarted(_)
            | WireEvent::SubagentCompleted(_)
    )
}

pub fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    conn.query_row("SELECT v FROM meta WHERE k = ?1", [key], |row| row.get(0))
        .optional()
        .map_err(|e| format!("meta_get({key}) failed: {e}"))
}

pub fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO meta (k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![key, value],
    )
    .map_err(|e| format!("meta_set({key}) failed: {e}"))?;
    Ok(())
}

pub fn meta_delete(conn: &Connection, key: &str) -> Result<(), String> {
    conn.execute("DELETE FROM meta WHERE k = ?1", [key])
        .map_err(|e| format!("meta_delete({key}) failed: {e}"))?;
    Ok(())
}

pub fn meta_get_u64(conn: &Connection, key: &str) -> Result<u64, String> {
    match meta_get(conn, key)? {
        Some(v) => Ok(v.parse::<u64>().unwrap_or(0)),
        None => Ok(0),
    }
}

pub fn meta_set_u64(conn: &Connection, key: &str, value: u64) -> Result<(), String> {
    meta_set(conn, key, &value.to_string())
}

pub fn meta_increment(conn: &Connection, key: &str, delta: u64) -> Result<(), String> {
    if delta == 0 {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO meta (k, v) VALUES (?1, CAST(?2 AS TEXT)) \
         ON CONFLICT(k) DO UPDATE SET v = CAST(CAST(v AS INTEGER) + ?2 AS TEXT)",
        params![key, delta as i64],
    )
    .map_err(|e| format!("meta_increment({key}) failed: {e}"))?;
    Ok(())
}

pub fn meta_set_if_absent(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT OR IGNORE INTO meta (k, v) VALUES (?1, ?2)",
        params![key, value],
    )
    .map_err(|e| format!("meta_set_if_absent({key}) failed: {e}"))?;
    Ok(())
}

/// Return the persisted installation UUID, generating and saving one on first run.
pub fn ensure_installation_id(conn: &Connection) -> Result<String, String> {
    if let Some(existing) = meta_get(conn, META_INSTALLATION_ID)? {
        if !existing.trim().is_empty() {
            return Ok(existing);
        }
    }
    let id = new_uuid_v4();
    meta_set(conn, META_INSTALLATION_ID, &id)?;
    Ok(id)
}

/// Return the active stream UUID, generating and saving one on first run.
pub fn ensure_stream_id(conn: &Connection) -> Result<String, String> {
    if let Some(existing) = meta_get(conn, META_STREAM_ID)? {
        if !existing.trim().is_empty() {
            return Ok(existing);
        }
    }
    let id = new_uuid_v7();
    meta_set(conn, META_STREAM_ID, &id)?;
    Ok(id)
}

/// Allocate the next monotonic sequence number for the current stream (1-based).
pub fn allocate_next_seq(conn: &Connection) -> Result<u64, String> {
    let next = meta_get_u64(conn, META_NEXT_SEQ)?.max(1);
    meta_set_u64(conn, META_NEXT_SEQ, next.saturating_add(1))?;
    Ok(next)
}

/// Reset enrollment & stream state (used when switching servers or explicitly re-enrolling).
pub fn reset_enrollment_and_stream(conn: &Connection) -> Result<(), String> {
    for key in [
        META_REGISTRATION_ID,
        crate::outbox::schema::META_REGISTERED_SERVER,
        META_MACHINE_ID,
        META_ENROLLMENT_STATE,
        META_ENROLLMENT_REQUEST_ID,
        META_ENROLLMENT_CODE,
        META_ENROLLMENT_FINGERPRINT,
        META_ENROLLMENT_EXPIRES_AT,
        META_LAST_SEND_AT,
        META_LAST_SNAPSHOT_AT,
    ] {
        meta_delete(conn, key)?;
    }
    // A new registration starts with an empty queue: never deliver a previous
    // collector's/registration's backlog or correlation state under the new identity.
    conn.execute_batch(
        "DELETE FROM outbox; DELETE FROM outbox_quarantine; DELETE FROM hook_inbox; DELETE FROM adapter_state;",
    )
    .map_err(|e| format!("failed to clear queues on enrollment reset: {e}"))?;
    let fresh_stream = new_uuid_v7();
    meta_set(conn, META_STREAM_ID, &fresh_stream)?;
    meta_set_u64(conn, META_NEXT_SEQ, 1)?;
    meta_set_u64(conn, META_RECONCILED_THROUGH_SEQ, 0)?;
    Ok(())
}

/// Enforce the bounded outbox cap before inserting a row of size `incoming_bytes`.
///
/// Drops oldest non-durable rows first (`durable ASC, created_at ASC, seq ASC`). If still over cap,
/// drops oldest durable rows so the observer never fills the disk.
/// Returns the number of dropped rows.
pub fn enforce_outbox_bounds(conn: &Connection, incoming_bytes: usize) -> Result<u64, String> {
    let max_rows = outbox_max_rows();
    let max_bytes = outbox_max_bytes();

    let (mut current_rows, mut current_bytes): (usize, usize) = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(body AS BLOB))), 0) FROM outbox",
            [],
            |row| {
                let c: i64 = row.get(0)?;
                let b: i64 = row.get(1)?;
                Ok((c.max(0) as usize, b.max(0) as usize))
            },
        )
        .map_err(|e| format!("failed to measure outbox size: {e}"))?;

    if current_rows < max_rows && current_bytes.saturating_add(incoming_bytes) <= max_bytes {
        return Ok(0);
    }

    let mut dropped_total: u64 = 0;
    let mut oldest_dropped_at: Option<String> = None;

    while current_rows >= max_rows || current_bytes.saturating_add(incoming_bytes) > max_bytes {
        let mut stmt = conn
            .prepare(
                "SELECT event_id, LENGTH(CAST(body AS BLOB)), created_at \
                 FROM outbox \
                 ORDER BY durable ASC, created_at ASC, seq ASC \
                 LIMIT 256",
            )
            .map_err(|e| format!("failed to prepare eviction query: {e}"))?;

        let candidates: Vec<(String, usize, String)> = stmt
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let sz: i64 = row.get(1)?;
                let created_at: String = row.get(2)?;
                Ok((id, sz.max(0) as usize, created_at))
            })
            .map_err(|e| format!("failed to query eviction candidates: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("failed to read eviction candidate: {e}"))?;

        if candidates.is_empty() {
            break;
        }

        let mut to_delete = Vec::new();
        for (id, sz, created_at) in candidates {
            if current_rows < max_rows && current_bytes.saturating_add(incoming_bytes) <= max_bytes
            {
                break;
            }
            if oldest_dropped_at.is_none() {
                oldest_dropped_at = Some(created_at);
            }
            to_delete.push(id);
            current_rows = current_rows.saturating_sub(1);
            current_bytes = current_bytes.saturating_sub(sz);
        }

        if to_delete.is_empty() {
            break;
        }

        for id in &to_delete {
            conn.execute("DELETE FROM outbox WHERE event_id = ?1", [id])
                .map_err(|e| format!("failed to evict outbox row {id}: {e}"))?;
        }
        dropped_total += to_delete.len() as u64;
    }

    if dropped_total > 0 {
        meta_increment(conn, META_OUTBOX_DROPPED, dropped_total)?;
        let since = oldest_dropped_at.unwrap_or_else(now_rfc3339_utc);
        meta_set_if_absent(conn, META_OUTBOX_DROPPED_SINCE, &since)?;
    }

    Ok(dropped_total)
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct OutboxRow {
    pub event_id: String,
    pub stream_id: String,
    pub seq: u64,
    pub event_type: String,
    pub body: String,
    pub attempts: u32,
    pub next_attempt_at: String,
}

/// Peek up to `limit` outbox rows in strict `seq` order for the earliest stream.
///
/// If the head-of-line row is still in backoff (`next_attempt_at > now_rfc3339`), returns an empty
/// vector so newer events never jump ahead of an unacknowledged earlier `seq`.
pub fn outbox_peek_batch(
    conn: &Connection,
    limit: usize,
    now_rfc3339: &str,
) -> Result<Vec<OutboxRow>, String> {
    let head: Option<(String, String)> = conn
        .query_row(
            "SELECT stream_id, next_attempt_at FROM outbox ORDER BY seq ASC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("failed to peek outbox head: {e}"))?;

    let Some((head_stream_id, head_next_attempt)) = head else {
        return Ok(Vec::new());
    };

    if head_next_attempt.as_str() > now_rfc3339 {
        return Ok(Vec::new());
    }

    let mut stmt = conn
        .prepare(
            "SELECT event_id, stream_id, seq, type, body, attempts, next_attempt_at \
             FROM outbox \
             WHERE stream_id = ?1 \
             ORDER BY seq ASC \
             LIMIT ?2",
        )
        .map_err(|e| format!("failed to prepare outbox batch query: {e}"))?;

    let rows = stmt
        .query_map(params![head_stream_id, limit as i64], |row| {
            let seq: i64 = row.get(2)?;
            let attempts: i64 = row.get(5)?;
            Ok(OutboxRow {
                event_id: row.get(0)?,
                stream_id: row.get(1)?,
                seq: seq.max(0) as u64,
                event_type: row.get(3)?,
                body: row.get(4)?,
                attempts: attempts.max(0) as u32,
                next_attempt_at: row.get(6)?,
            })
        })
        .map_err(|e| format!("failed to query outbox batch: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to read outbox row: {e}"))?;

    Ok(rows)
}

/// Remove accepted/duplicate rows from `outbox` and update `reconciled_through_seq`.
pub fn outbox_remove_acknowledged(
    conn: &Connection,
    stream_id: &str,
    acked: &[(String, u64)],
) -> Result<(), String> {
    if acked.is_empty() {
        return Ok(());
    }
    let mut max_seq = 0u64;
    for (event_id, seq) in acked {
        conn.execute("DELETE FROM outbox WHERE event_id = ?1", [event_id])
            .map_err(|e| format!("failed to delete acknowledged event {event_id}: {e}"))?;
        max_seq = max_seq.max(*seq);
    }
    advance_reconciled_seq(conn, stream_id, max_seq)
}

/// Move a permanently rejected event from `outbox` into `outbox_quarantine`.
pub fn outbox_quarantine_row(
    conn: &Connection,
    row: &OutboxRow,
    reason: Option<&str>,
) -> Result<(), String> {
    let now = now_rfc3339_utc();
    conn.execute(
        "INSERT OR REPLACE INTO outbox_quarantine \
         (event_id, stream_id, seq, type, body, reason, quarantined_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            row.event_id,
            row.stream_id,
            row.seq as i64,
            row.event_type,
            row.body,
            reason,
            now
        ],
    )
    .map_err(|e| format!("failed to insert quarantined event {}: {e}", row.event_id))?;

    conn.execute("DELETE FROM outbox WHERE event_id = ?1", [&row.event_id])
        .map_err(|e| format!("failed to remove quarantined event {} from outbox: {e}", row.event_id))?;

    // Keep quarantine bounded so it can never fill disk.
    conn.execute(
        "DELETE FROM outbox_quarantine WHERE event_id IN (\
            SELECT event_id FROM outbox_quarantine \
            ORDER BY quarantined_at DESC \
            LIMIT -1 OFFSET ?1\
         )",
        params![MAX_QUARANTINE_ROWS as i64],
    )
    .map_err(|e| format!("failed to trim outbox_quarantine: {e}"))?;

    advance_reconciled_seq(conn, &row.stream_id, row.seq)
}

fn advance_reconciled_seq(
    conn: &Connection,
    stream_id: &str,
    completed_max_seq: u64,
) -> Result<(), String> {
    let active_stream = meta_get(conn, META_STREAM_ID)?;
    if active_stream.as_deref() != Some(stream_id) {
        return Ok(());
    }

    let current = meta_get_u64(conn, META_RECONCILED_THROUGH_SEQ)?;
    let min_remaining: Option<i64> = conn
        .query_row(
            "SELECT MIN(seq) FROM outbox WHERE stream_id = ?1",
            [stream_id],
            |row| row.get(0),
        )
        .map_err(|e| format!("failed to query min remaining seq: {e}"))?;

    let candidate = match min_remaining {
        Some(min_seq) if min_seq > 0 => ((min_seq as u64).saturating_sub(1)).min(completed_max_seq),
        Some(_) => 0,
        None => completed_max_seq,
    };

    if candidate > current {
        meta_set_u64(conn, META_RECONCILED_THROUGH_SEQ, candidate)?;
    }
    Ok(())
}

/// Mark a batch of outbox rows for retry after `next_attempt_at`.
pub fn outbox_mark_retry(
    conn: &Connection,
    event_ids: &[String],
    next_attempt_at: &str,
) -> Result<(), String> {
    for event_id in event_ids {
        conn.execute(
            "UPDATE outbox SET attempts = attempts + 1, next_attempt_at = ?2 WHERE event_id = ?1",
            params![event_id, next_attempt_at],
        )
        .map_err(|e| format!("failed to schedule retry for {event_id}: {e}"))?;
    }
    Ok(())
}

/// Check for unreported inbox/outbox drops and return `(reason, delta, since)` entries,
/// advancing the reported high-water marks atomically.
pub fn consume_unreported_gaps(
    conn: &Connection,
) -> Result<Vec<(ObserverGapReason, u64, String)>, String> {
    let mut gaps = Vec::new();

    let inbox_total = meta_get_u64(conn, META_INBOX_DROPPED)?;
    let inbox_reported = meta_get_u64(conn, META_INBOX_DROPPED_REPORTED)?;
    if inbox_total > inbox_reported {
        let delta = inbox_total - inbox_reported;
        let since = meta_get(conn, META_INBOX_DROPPED_SINCE)?.unwrap_or_else(now_rfc3339_utc);
        meta_set_u64(conn, META_INBOX_DROPPED_REPORTED, inbox_total)?;
        meta_delete(conn, META_INBOX_DROPPED_SINCE)?;
        gaps.push((ObserverGapReason::InboxBusy, delta, since));
    }

    let outbox_total = meta_get_u64(conn, META_OUTBOX_DROPPED)?;
    let outbox_reported = meta_get_u64(conn, META_OUTBOX_DROPPED_REPORTED)?;
    if outbox_total > outbox_reported {
        let delta = outbox_total - outbox_reported;
        let since = meta_get(conn, META_OUTBOX_DROPPED_SINCE)?.unwrap_or_else(now_rfc3339_utc);
        meta_set_u64(conn, META_OUTBOX_DROPPED_REPORTED, outbox_total)?;
        meta_delete(conn, META_OUTBOX_DROPPED_SINCE)?;
        gaps.push((ObserverGapReason::OutboxFull, delta, since));
    }

    Ok(gaps)
}

pub fn record_provider_last_event_at(
    conn: &Connection,
    provider: Provider,
    rfc3339: &str,
) -> Result<(), String> {
    let key = match provider {
        Provider::ClaudeCode => META_LAST_EVENT_AT_CLAUDE,
        Provider::Codex => META_LAST_EVENT_AT_CODEX,
    };
    meta_set(conn, key, rfc3339)
}

pub fn provider_last_event_at(
    conn: &Connection,
    provider: Provider,
) -> Result<Option<String>, String> {
    let key = match provider {
        Provider::ClaudeCode => META_LAST_EVENT_AT_CLAUDE,
        Provider::Codex => META_LAST_EVENT_AT_CODEX,
    };
    meta_get(conn, key)
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct OutboxStats {
    pub depth: u32,
    pub quarantined: u32,
    pub inbox_dropped: u64,
    pub outbox_dropped: u64,
    pub reconciled_through_seq: u64,
    pub last_send_at: Option<String>,
    pub last_snapshot_at: Option<String>,
}

impl OutboxStats {
    pub fn dropped_total(&self) -> u64 {
        self.inbox_dropped.saturating_add(self.outbox_dropped)
    }
}

pub fn outbox_stats(conn: &Connection) -> Result<OutboxStats, String> {
    let depth: i64 = conn
        .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
        .map_err(|e| format!("failed to count outbox: {e}"))?;
    let quarantined: i64 = conn
        .query_row("SELECT COUNT(*) FROM outbox_quarantine", [], |row| {
            row.get(0)
        })
        .unwrap_or(0);

    Ok(OutboxStats {
        depth: depth.max(0) as u32,
        quarantined: quarantined.max(0) as u32,
        inbox_dropped: meta_get_u64(conn, META_INBOX_DROPPED)?,
        outbox_dropped: meta_get_u64(conn, META_OUTBOX_DROPPED)?,
        reconciled_through_seq: meta_get_u64(conn, META_RECONCILED_THROUGH_SEQ)?,
        last_send_at: meta_get(conn, META_LAST_SEND_AT)?,
        last_snapshot_at: meta_get(conn, META_LAST_SNAPSHOT_AT)?,
    })
}
