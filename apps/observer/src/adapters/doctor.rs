//! Minimal `aoc doctor` diagnostic command (M1).
//!
//! Strictly read-only inspection of:
//! - Claude Code hook installation (`~/.claude/settings.json` or `--claude-settings`)
//! - Local data dir and key presence
//! - SQLite `hook_inbox` depth, `outbox` depth, dropped counters, and registration state (`meta`)

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::outbox::schema::{
    META_INBOX_DROPPED, META_INSTALLATION_ID, META_NEXT_SEQ, META_OUTBOX_DROPPED,
    META_REGISTRATION_ID, META_STREAM_ID,
};

use super::cli::DoctorArgs;
use super::hooks::check_claude_hooks_status;
use super::store;

/// Entry point for `aoc doctor`.
pub fn run_doctor(args: DoctorArgs) -> Result<(), String> {
    let data_dir = store::resolve_data_dir(args.data_dir);
    let db_path = data_dir.join("aoc.db");
    let key_path = data_dir.join("key");

    let claude_status = check_claude_hooks_status(args.claude_settings.as_deref());

    println!("AOC Observer Doctor");
    println!("-------------------");

    // 1. Hooks status (read-only)
    if let Some(err) = &claude_status.parse_error {
        println!(
            "claude_code hooks : ERROR ({err}) [{}]",
            claude_status.settings_path.display()
        );
    } else if !claude_status.settings_exists {
        println!(
            "claude_code hooks : not installed (settings file not found: {})",
            claude_status.settings_path.display()
        );
    } else if claude_status.installed_events == claude_status.total_events {
        println!(
            "claude_code hooks : installed ({}/{}) [{}]",
            claude_status.installed_events,
            claude_status.total_events,
            claude_status.settings_path.display()
        );
    } else if claude_status.installed_events == 0 {
        println!(
            "claude_code hooks : not installed (0/{}) [{}]",
            claude_status.total_events,
            claude_status.settings_path.display()
        );
    } else {
        println!(
            "claude_code hooks : partial ({}/{}; missing: {}) [{}]",
            claude_status.installed_events,
            claude_status.total_events,
            claude_status.missing_events.join(", "),
            claude_status.settings_path.display()
        );
    }

    // 2. Data dir & key file
    println!(
        "data dir          : {} ({})",
        data_dir.display(),
        if data_dir.exists() { "exists" } else { "missing" }
    );
    println!(
        "identity key      : {}",
        if key_path.exists() {
            "present"
        } else {
            "missing (run `aoc run` to generate)"
        }
    );

    // 3. SQLite DB (read-only)
    if !db_path.exists() {
        println!("database          : not initialized ({})", db_path.display());
        println!("registration      : not enrolled");
        println!("inbox depth       : 0");
        println!("outbox depth      : 0");
        println!("dropped events    : inbox=0 outbox=0");
        return Ok(());
    }

    let stats = read_db_stats_readonly(&db_path)?;
    let reg_state = match stats.meta.get(META_REGISTRATION_ID).filter(|s| !s.is_empty()) {
        Some(reg_id) => format!("registered ({reg_id})"),
        None => match stats.meta.get(META_INSTALLATION_ID).filter(|s| !s.is_empty()) {
            Some(inst_id) => format!("pending / not approved (installation={inst_id})"),
            None => "not enrolled".to_string(),
        },
    };
    let inbox_dropped: u64 = stats
        .meta
        .get(META_INBOX_DROPPED)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let outbox_dropped: u64 = stats
        .meta
        .get(META_OUTBOX_DROPPED)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let stream_id = stats
        .meta
        .get(META_STREAM_ID)
        .map(String::as_str)
        .unwrap_or("-");
    let next_seq = stats
        .meta
        .get(META_NEXT_SEQ)
        .map(String::as_str)
        .unwrap_or("-");

    println!("database          : {}", db_path.display());
    println!("registration      : {reg_state}");
    println!("stream / next_seq : {stream_id} / {next_seq}");
    println!("inbox depth       : {}", stats.inbox_depth);
    println!("outbox depth      : {}", stats.outbox_depth);
    println!("dropped events    : inbox={inbox_dropped} outbox={outbox_dropped}");

    Ok(())
}

struct DbStats {
    inbox_depth: u64,
    outbox_depth: u64,
    meta: HashMap<String, String>,
}

fn read_db_stats_readonly(db_path: &Path) -> Result<DbStats, String> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open {} read-only: {e}", db_path.display()))?;

    let inbox_depth: u64 = conn
        .query_row("SELECT COUNT(*) FROM hook_inbox", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64;

    let outbox_depth: u64 = conn
        .query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64;

    let mut meta = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT k, v FROM meta") {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) {
            for r in rows.flatten() {
                meta.insert(r.0, r.1);
            }
        }
    }

    Ok(DbStats {
        inbox_depth,
        outbox_depth,
        meta,
    })
}
