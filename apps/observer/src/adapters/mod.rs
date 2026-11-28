//! Agent adapters: `aoc emit`, Claude/Codex normalization, hooks installer, `aoc signal`,
//! and `aoc doctor` (Lane D).
//!
//! Public entry points for Lane C's daemon & CLI:
//! - `adapters::cli::{emit, hooks, signal, doctor}` (+ clap `Args` structs)
//! - `adapters::process_inbox(conn: &rusqlite::Connection) -> Result<usize, String>`

#![allow(dead_code)]

pub mod claude;
pub mod cli;
pub mod codex;
pub mod doctor;
pub mod emit;
pub mod git_info;
pub mod hooks;
pub mod signal;
pub mod store;

use rusqlite::Connection;

const INBOX_BATCH_LIMIT: usize = 128;

/// Daemon loop entry point: drain up to one batch of rows from `hook_inbox`, normalize each
/// row into v0 wire event(s), enqueue via `outbox_enqueue`, and acknowledge processed rows
/// via `inbox_ack`.
///
/// Returns the number of inbox rows processed and acknowledged in this batch.
pub fn process_inbox(conn: &Connection) -> Result<usize, String> {
    let rows = store::inbox_take(conn, INBOX_BATCH_LIMIT)?;
    if rows.is_empty() {
        return Ok(0);
    }

    let mut acked_ids: Vec<i64> = Vec::with_capacity(rows.len());

    for row in &rows {
        let res = match row.record.provider.as_str() {
            "claude_code" | "claude" => claude::normalize_and_enqueue(conn, row),
            "codex" => codex::normalize_and_enqueue(conn, row),
            signal::SIGNAL_PROVIDER_TAG => signal::normalize_and_enqueue(conn, row),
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
            Ok(_) => acked_ids.push(row.id),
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
// M0 scaffold stubs kept compiling until Lane C's main.rs merges
// ---------------------------------------------------------------------------

pub fn doctor_stub() {
    let args = cli::DoctorArgs {
        data_dir: None,
        claude_settings: None,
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
