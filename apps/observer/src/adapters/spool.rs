//! Overflow for hook events that cannot get the SQLite write lock in time.
//!
//! `aoc emit` has a tight latency budget, so it waits only briefly for the database. When
//! the lock is busy (many agents firing hooks at once, or antivirus holding the file on
//! Windows) the event is written as a small JSON file under `<data dir>/spool/` instead of
//! being dropped. While any spooled file is waiting, later events are spooled too, so the
//! daemon replays them in order: it moves spooled files into `hook_inbox` (oldest first)
//! before every inbox pass.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::outbox::api::InboxRecord;

/// Files drained per inbox pass (the rest wait for the next one).
const DRAIN_LIMIT: usize = 500;
/// A spooled event normally waits a fraction of a second; one older than this is stuck.
const BACKLOG_AFTER_MS: i64 = 60_000;

#[derive(Serialize, Deserialize)]
struct SpoolRecord {
    provider: String,
    event: String,
    fields_json: String,
    corr_hash: Option<String>,
    received_at_ms: i64,
}

fn spool_dir(db_path: &Path) -> PathBuf {
    db_path.parent().unwrap_or_else(|| Path::new(".")).join("spool")
}

fn pending_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    files
}

/// Whether events are already waiting in the spool (then new ones must queue behind them).
pub fn has_pending(db_path: &Path) -> bool {
    let Ok(mut read) = fs::read_dir(spool_dir(db_path)) else { return false };
    read.any(|e| {
        e.ok()
            .is_some_and(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
    })
}

/// Write one event to the spool. The file appears atomically (written, then renamed).
pub fn write(db_path: &Path, rec: &InboxRecord) -> Result<(), String> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let dir = spool_dir(db_path);
    fs::create_dir_all(&dir).map_err(|e| format!("create spool dir: {e}"))?;
    let body = serde_json::to_vec(&SpoolRecord {
        provider: rec.provider.clone(),
        event: rec.event.clone(),
        fields_json: rec.fields_json.clone(),
        corr_hash: rec.corr_hash.clone(),
        received_at_ms: rec.received_at_ms,
    })
    .map_err(|e| format!("serialize spool record: {e}"))?;
    // Names sort by time, then process and sequence, which is replay order. The provider
    // goes last so the backlog can be reported per provider without reading the files.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let stem = format!(
        "{:014}-{:09}-{:08}-{:04}-{}",
        rec.received_at_ms.max(0),
        nanos,
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
        match rec.provider.as_str() {
            "claude" | "claude_code" => "claude_code",
            "codex" => "codex",
            "grok" => "grok",
            _ => "other",
        }
    );
    let tmp = dir.join(format!("{stem}.tmp"));
    let dst = dir.join(format!("{stem}.json"));
    fs::write(&tmp, body).map_err(|e| format!("write spool file: {e}"))?;
    fs::rename(&tmp, &dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("publish spool file: {e}")
    })
}

/// Spooled events older than a minute, per provider `(claude_code, codex, grok)`: the daemon is
/// not draining the spool. Zero when healthy, and back to zero as soon as it drains.
pub fn backlog(db_path: &Path) -> (u64, u64, u64) {
    let cutoff = crate::outbox::time::now_ms().saturating_sub(BACKLOG_AFTER_MS);
    let (mut claude, mut codex, mut grok) = (0, 0, 0);
    for path in pending_files(&spool_dir(db_path)) {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        let mut parts = stem.split('-');
        let at = parts.next().and_then(|t| t.parse::<i64>().ok()).unwrap_or(0);
        if at > cutoff {
            continue;
        }
        match parts.nth(3) {
            Some("codex") => codex += 1,
            Some("grok") => grok += 1,
            Some("claude_code") => claude += 1,
            _ => {}
        }
    }
    (claude, codex, grok)
}

/// Move spooled events into `hook_inbox`, oldest first. Returns how many were moved.
pub fn drain(conn: &Connection, db_path: &Path) -> Result<usize, String> {
    let files = pending_files(&spool_dir(db_path));
    if files.is_empty() {
        return Ok(0);
    }
    let mut moved = 0;
    for path in files.into_iter().take(DRAIN_LIMIT) {
        let Ok(bytes) = fs::read(&path) else { continue };
        let Ok(rec) = serde_json::from_slice::<SpoolRecord>(&bytes) else {
            tracing::warn!(file = %path.display(), "discarding unreadable spooled hook event");
            let _ = fs::remove_file(&path);
            continue;
        };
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
        .map_err(|e| format!("insert spooled event: {e}"))?;
        // Inserted: remove it. If removal fails the event would replay, so stop here.
        fs::remove_file(&path).map_err(|e| format!("remove spooled file: {e}"))?;
        moved += 1;
    }
    if moved > 0 {
        tracing::info!(moved, "moved spooled hook events into the inbox");
    }
    Ok(moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(at: i64, event: &str) -> InboxRecord {
        InboxRecord {
            provider: "codex".into(),
            event: event.into(),
            fields_json: "{}".into(),
            corr_hash: None,
            received_at_ms: at,
        }
    }

    #[test]
    fn spooled_events_replay_in_order() {
        let dir = std::env::temp_dir().join(format!("aoc-spool-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("aoc.db");
        let conn = crate::outbox::schema::open_db(&db_path).unwrap();

        assert!(!has_pending(&db_path));
        write(&db_path, &rec(1_000, "UserPromptSubmit")).unwrap();
        write(&db_path, &rec(2_000, "PreToolUse")).unwrap();
        write(&db_path, &rec(3_000, "Stop")).unwrap();
        assert!(has_pending(&db_path));

        assert_eq!(drain(&conn, &db_path).unwrap(), 3);
        assert!(!has_pending(&db_path));
        let events: Vec<String> = conn
            .prepare("SELECT event FROM hook_inbox ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(events, ["UserPromptSubmit", "PreToolUse", "Stop"]);

        // Only events waiting for over a minute count as backlog, per provider.
        let now = crate::outbox::time::now_ms();
        write(&db_path, &rec(now - 120_000, "Stop")).unwrap();
        write(&db_path, &rec(now, "Stop")).unwrap();
        let mut claude = rec(now - 90_000, "Stop");
        claude.provider = "claude_code".into();
        write(&db_path, &claude).unwrap();
        claude.provider = "grok".into();
        write(&db_path, &claude).unwrap();
        assert_eq!(backlog(&db_path), (1, 1, 1));
        drain(&conn, &db_path).unwrap();
        assert_eq!(backlog(&db_path), (0, 0, 0));
        let _ = fs::remove_dir_all(&dir);
    }
}
