//! Codex inbox normalization (M2 placeholder).
//!
//! Structured as a peer module to `claude.rs` so M2 Codex native hook normalization
//! slots directly into `adapters::process_inbox`.

use rusqlite::Connection;

use super::store::InboxRow;

/// Normalize one Codex inbox row (TODO in M2).
pub fn normalize_and_enqueue(_conn: &Connection, row: &InboxRow) -> Result<usize, String> {
    tracing::debug!(
        row_id = row.id,
        event = %row.record.event,
        "codex inbox normalization deferred to M2; acknowledging row"
    );
    Ok(0)
}
