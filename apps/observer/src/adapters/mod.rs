//! Agent adapters: hooks install/remove, emit, signal, doctor, and inbox processing (Lane D).

pub mod cli;

use rusqlite::Connection;

/// Pluggable daemon hook called every ~250 ms to normalize `hook_inbox` rows into outbox events.
/// Stubbed by Lane C; Lane D replaces this body.
pub fn process_inbox(_conn: &Connection) -> Result<usize, String> {
    Ok(0)
}
