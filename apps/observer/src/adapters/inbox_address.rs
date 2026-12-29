//! Where each Claude session on this machine takes messages: the socket (named pipe on Windows)
//! and token Claude Code exports to that session's hooks.
//!
//! Kept in one private file per session, never in the inbox table, the outbox or a log, and never
//! sent to the server. Only the daemon's delivery (`core::messages`) reads them.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const KEEP: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// Deliberately without `Debug`: the token must not end up in a log line.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxAddress {
    pub socket: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl InboxAddress {
    /// The address of the session that runs this hook.
    pub fn from_env() -> Option<Self> {
        let var = |name| std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        Some(Self { socket: var("CLAUDE_CODE_MESSAGING_SOCKET")?, token: var("CLAUDE_CODE_MESSAGING_TOKEN") })
    }
}

fn folder(data_dir: &Path) -> PathBuf {
    data_dir.join("inboxes")
}

/// None for an id that isn't safe as a file name.
fn file(data_dir: &Path, session_id: &str) -> Option<PathBuf> {
    let safe = (1..=64).contains(&session_id.len())
        && session_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    safe.then(|| folder(data_dir).join(format!("{session_id}.json")))
}

/// Called for every Claude hook. Fails quietly: the hook matters more than the address.
pub fn note(data_dir: &Path, event: &str, session_id: &str, address: Option<InboxAddress>) {
    let Some(path) = file(data_dir, session_id) else { return };
    if event == "SessionEnd" {
        let _ = fs::remove_file(path);
    } else if let Some(address) = address {
        // Rewritten once a day even when nothing changed, so a long session is never pruned.
        let fresh = fs::metadata(&path)
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < DAY));
        if !fresh || load(data_dir, session_id).as_ref() != Some(&address) {
            let _ = save(&path, &address);
        }
    }
}

pub fn load(data_dir: &Path, session_id: &str) -> Option<InboxAddress> {
    serde_json::from_slice(&fs::read(file(data_dir, session_id)?).ok()?).ok()
}

fn save(path: &Path, address: &InboxAddress) -> std::io::Result<()> {
    let folder = path.parent().unwrap_or(path);
    if !folder.exists() {
        fs::create_dir_all(folder)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
        }
    }
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options
        .open(&temp)
        .and_then(|mut f| f.write_all(&serde_json::to_vec(address)?))
        .and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// Drop the addresses of sessions that went away without a `SessionEnd`.
pub fn prune(data_dir: &Path) {
    let Ok(files) = fs::read_dir(folder(data_dir)) else { return };
    let now = SystemTime::now();
    for entry in files.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age > KEEP));
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_private_follows_changes_and_ends_with_its_session() {
        let dir = std::env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        let id = "11111111-2222-4333-8444-555555555555";
        let address = |socket: &str| InboxAddress { socket: socket.into(), token: Some("secret".into()) };

        note(&dir, "PreToolUse", id, None);
        assert!(!folder(&dir).exists());

        note(&dir, "SessionStart", id, Some(address("/tmp/a.sock")));
        assert!(load(&dir, id) == Some(address("/tmp/a.sock")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file(&dir, id).unwrap()), 0o600);
            assert_eq!(mode(&folder(&dir)), 0o700);
        }
        note(&dir, "PreToolUse", id, Some(address("/tmp/b.sock")));
        assert!(load(&dir, id) == Some(address("/tmp/b.sock")));
        assert_eq!(fs::read_dir(folder(&dir)).unwrap().count(), 1, "a temporary file was left behind");

        note(&dir, "SessionStart", "../escape", Some(address("/tmp/c.sock")));
        assert!(!dir.join("escape.json").exists());

        prune(&dir);
        assert!(load(&dir, id).is_some());
        let old = SystemTime::now() - KEEP - DAY;
        fs::File::options().write(true).open(file(&dir, id).unwrap()).unwrap().set_modified(old).unwrap();
        prune(&dir);
        assert!(load(&dir, id).is_none());

        note(&dir, "SessionStart", id, Some(address("/tmp/a.sock")));
        note(&dir, "SessionEnd", id, Some(address("/tmp/a.sock")));
        assert!(load(&dir, id).is_none());
        let _ = fs::remove_dir_all(dir);
    }
}
