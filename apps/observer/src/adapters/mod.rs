//! Agent adapters: `aoc emit`, Claude/Codex normalization, hooks installer, `aoc signal`,
//! `aoc doctor`, and snapshot provider coverage (Lane D).
//!
//! Public entry points for Lane C's daemon & CLI:
//! - `adapters::cli::{emit, hooks, signal, doctor}` (+ clap `Args` structs)
//! - `adapters::process_inbox(conn: &rusqlite::Connection) -> Result<usize, String>`
//! - `adapters::provider_coverage(data_dir: &Path) -> Vec<aoc_protocol::wire::ProviderCoverage>`

#![allow(dead_code)]

pub mod background;
pub mod context;
pub mod claude;
pub mod cli;
pub mod codex;
pub mod doctor;
pub mod emit;
pub mod git_info;
pub mod hooks;
pub mod inbox_address;
pub mod signal;
pub mod spool;
pub mod store;

use std::path::Path;

use aoc_protocol::wire::ProviderCoverage;
use aoc_protocol::Provider;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::outbox::schema::{META_LAST_EVENT_AT_CLAUDE, META_LAST_EVENT_AT_CODEX};

const INBOX_BATCH_LIMIT: usize = 128;

/// Compute per-provider hook coverage for periodic `TelemetrySnapshot.coverage[]`.
///
/// Strictly read-only: checks Claude Code (`~/.claude/settings.json`) and Codex
/// (`$CODEX_HOME/hooks.json` / `~/.codex/hooks.json`) against `data_dir` (so hooks
/// pointing at a different inbox are never reported as wired for this observer), and
/// reads `last_event_at_*` and `inbox_dropped` from `<data_dir>/aoc.db` if present.
pub fn provider_coverage(data_dir: &Path) -> Vec<ProviderCoverage> {
    let claude_status = hooks::check_claude_hooks_status(None, data_dir);
    let codex_status = hooks::check_codex_hooks_status(None, data_dir);

    let (claude_last, codex_last, claude_dropped, codex_dropped) = read_coverage_meta_readonly(data_dir);
    let (claude_backlog, codex_backlog) = spool::backlog(&data_dir.join("aoc.db"));

    vec![
        ProviderCoverage {
            provider: Provider::ClaudeCode,
            hooks_installed: claude_status.is_fully_wired(),
            last_event_at: claude_last,
            inbox_dropped: claude_dropped,
            spool_backlog: claude_backlog,
        },
        ProviderCoverage {
            provider: Provider::Codex,
            hooks_installed: codex_status.is_fully_wired(),
            last_event_at: codex_last,
            inbox_dropped: codex_dropped,
            spool_backlog: codex_backlog,
        },
    ]
}

/// Hook events a provider lost to a busy inbox, shown on the wall only while recent.
const DROP_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

fn read_coverage_meta_readonly(data_dir: &Path) -> (Option<String>, Option<String>, u64, u64) {
    let db_path = data_dir.join("aoc.db");
    if !db_path.exists() {
        return (None, None, 0, 0);
    }

    let Ok(conn) = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return (None, None, 0, 0);
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(100));

    let read_key = |key: &str| -> Option<String> {
        conn.query_row("SELECT v FROM meta WHERE k = ?1", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    };

    let claude_last = read_key(META_LAST_EVENT_AT_CLAUDE);
    let codex_last = read_key(META_LAST_EVENT_AT_CODEX);
    // Per provider (`inbox_dropped_<provider>`), counted only if the latest drop is within
    // the window. Older machine-wide drops (`inbox_dropped`) aren't attributed and age out.
    let cutoff = crate::outbox::time::ms_to_rfc3339_utc(
        crate::outbox::time::now_ms().saturating_sub(DROP_WINDOW_MS),
    );
    let recent_drops = |provider: &str| -> u64 {
        let recent = read_key(&format!("inbox_dropped_last_at_{provider}"))
            .is_some_and(|at| at >= cutoff);
        if !recent {
            return 0;
        }
        read_key(&format!("inbox_dropped_{provider}"))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let claude_dropped = recent_drops("claude_code");
    let codex_dropped = recent_drops("codex");

    (claude_last, codex_last, claude_dropped, codex_dropped)
}

/// Daemon loop entry point: drain up to one batch of rows from `hook_inbox`, normalize each
/// row into v0 wire event(s), enqueue via `outbox_enqueue`, and acknowledge processed rows
/// via `inbox_ack`.
///
/// Returns the number of inbox rows processed and acknowledged in this batch.
pub fn process_inbox(conn: &Connection) -> Result<usize, String> {
    process_inbox_with_limits(conn, |_, _| {})
}

pub(crate) fn process_inbox_with_limits(
    conn: &Connection,
    mut stopped: impl FnMut(i64, crate::core::accounts::Limit),
) -> Result<usize, String> {
    // Events that missed the lock wait in the spool; they go ahead of anything newer.
    if let Some(db_path) = conn.path().filter(|p| !p.is_empty()) {
        if let Err(err) = spool::drain(conn, std::path::Path::new(db_path)) {
            tracing::warn!(error = %err, "draining spooled hook events failed");
        }
    }
    let rows = store::inbox_take(conn, INBOX_BATCH_LIMIT)?;
    if rows.is_empty() {
        return Ok(0);
    }

    let mut acked_ids: Vec<i64> = Vec::with_capacity(rows.len());

    for row in &rows {
        if let Err(err) = background::observe_row(conn, row) {
            tracing::debug!(row_id = row.id, error = %err, "background bookkeeping failed");
        }
        let res = match row.record.provider.as_str() {
            "claude_code" | "claude" => claude::normalize_and_enqueue(conn, row),
            "codex" => codex::normalize_and_enqueue(conn, row),
            signal::SIGNAL_PROVIDER_TAG => signal::normalize_and_enqueue(conn, row),
            background::CONTEXT_PROVIDER_TAG => background::normalize_context(conn, row),
            other => {
                tracing::debug!(
                    row_id = row.id,
                    provider = other,
                    event = %row.record.event,
                    "ignoring inbox row with unknown provider"
                );
                Ok(0)
            }
        };

        match res {
            Ok(_) => {
                if row.record.event == "StopFailure" && row.record.provider == "claude_code" {
                    if let Some(limit) =
                        serde_json::from_str::<emit::AllowlistedHookFields>(&row.record.fields_json)
                            .ok()
                            .and_then(|f| f.limit)
                    {
                        stopped(row.record.received_at_ms, limit);
                    }
                }
                acked_ids.push(row.id);
            }
            Err(err) => {
                // Acknowledge rows already enqueued before returning error to avoid duplicate outbox rows.
                if !acked_ids.is_empty() {
                    let _ = store::inbox_ack(conn, &acked_ids);
                }
                return Err(err);
            }
        }
    }

    if !acked_ids.is_empty() {
        store::inbox_ack(conn, &acked_ids)?;
    }

    Ok(acked_ids.len())
}

// ---------------------------------------------------------------------------
// M0 scaffold stubs kept compiling for compatibility
// ---------------------------------------------------------------------------

pub fn doctor_stub() {
    let args = cli::DoctorArgs {
        data_dir: None,
        claude_settings: None,
        codex_hooks: None,
        server: None,
    };
    if let Err(err) = cli::doctor(args) {
        eprintln!("aoc doctor error: {err}");
    }
}

pub fn hooks_install_stub() {
    println!("aoc hooks install: wire main.rs to adapters::cli::hooks");
}

pub fn hooks_remove_stub() {
    println!("aoc hooks remove: wire main.rs to adapters::cli::hooks");
}

pub fn signal_stub(needs: Option<&str>, clear: bool, message: Option<&str>) {
    let args = cli::SignalArgs {
        needs: needs.map(String::from),
        clear,
        data_dir: None,
        message: message.map(|m| vec![m.to_string()]).unwrap_or_default(),
    };
    if let Err(err) = cli::signal(args) {
        eprintln!("aoc signal error: {err}");
    }
}

#[cfg(test)]
mod context_ordering_tests {
    use super::*;
    use crate::adapters::emit::AllowlistedHookFields;
    use crate::outbox::schema::open_db;

    fn hook(conn: &Connection, event: &str, f: AllowlistedHookFields) {
        conn.execute(
            "INSERT INTO hook_inbox (received_at, provider, event, fields_json, corr_hash) VALUES ('1795900000000', 'claude_code', ?1, ?2, NULL)",
            rusqlite::params![event, serde_json::to_string(&f).unwrap()],
        )
        .unwrap();
    }

    /// A turn an agent woke (task notification, another session's message, a subagent's note)
    /// is marked `by_agent` so the server leaves the owner's signals up; a typed prompt is not.
    #[test]
    fn agent_woken_turns_are_marked() {
        let dir = std::env::temp_dir().join(format!("aoc-agent-wake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_db(dir.join("aoc.db")).unwrap();
        let fields = |prompt: &str, prompt_id: &str| -> AllowlistedHookFields {
            let obj = serde_json::json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "11111111-2222-4333-8444-666666666666",
                "prompt_id": prompt_id,
                "prompt": prompt,
            });
            let rec = crate::adapters::emit::build_inbox_record(
                "claude_code",
                "UserPromptSubmit",
                obj.as_object().unwrap(),
                1_795_900_000_000,
            );
            serde_json::from_str(&rec.fields_json).unwrap()
        };
        let woke = fields("<cross-session-message from=\"bridge:s\">done</cross-session-message>", "t-agent");
        assert!(woke.agent_wake);
        assert!(!fields("ship it", "t-x").agent_wake);
        hook(&conn, "UserPromptSubmit", woke);
        hook(&conn, "UserPromptSubmit", fields("ship it", "t-owner"));
        while process_inbox(&conn).unwrap() > 0 {}

        let mut stmt = conn
            .prepare("SELECT body FROM outbox WHERE type = 'turn.started' ORDER BY seq")
            .unwrap();
        let bodies: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().flatten().collect();
        assert_eq!(bodies.len(), 2, "{bodies:?}");
        assert!(bodies[0].contains("\"by_agent\":true"), "{}", bodies[0]);
        assert!(!bodies[1].contains("by_agent"), "{}", bodies[1]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn final_reply_context_follows_start_and_end() {
        let dir = std::env::temp_dir().join(format!("aoc-ctx-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open_db(dir.join("aoc.db")).unwrap();
        let sid = "11111111-2222-4333-8444-555555555555";
        let base = AllowlistedHookFields {
            session_id: Some(sid.into()),
            agent_pid: Some(4242),
            agent_pid_start: Some(1),
            project: Some("p".into()),
            ..Default::default()
        };
        hook(&conn, "SessionStart", AllowlistedHookFields { hook_event_name: Some("SessionStart".into()), ..base.clone() });
        hook(&conn, "Stop", AllowlistedHookFields {
            hook_event_name: Some("Stop".into()),
            last_message: Some("All six PRs are up; the playtest list is in each PR body.".into()),
            ..base.clone()
        });
        hook(&conn, "SessionEnd", AllowlistedHookFields { hook_event_name: Some("SessionEnd".into()), ..base.clone() });
        while process_inbox(&conn).unwrap() > 0 {}

        let mut stmt = conn.prepare("SELECT type, body FROM outbox ORDER BY seq").unwrap();
        let rows: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .flatten()
            .collect();
        let types: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        let pos = |t: &str| types.iter().position(|x| *x == t).unwrap_or_else(|| panic!("{t} missing in {types:?}"));
        let ctx = pos("session.context");
        assert!(pos("session.started") < ctx && pos("session.ended") < ctx, "{types:?}");
        assert!(rows[ctx].1.contains("All six PRs are up"), "{}", rows[ctx].1);
        assert!(rows[ctx].1.contains("last_message_at"), "{}", rows[ctx].1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
