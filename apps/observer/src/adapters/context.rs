//! What each agent thread is about: its title, the latest ask, and what it last said.
//!
//! The owner's wall is personal (owner decision, 2026-11-28), so short context goes to it:
//! - **title**: Claude's own session title (`ai-title` / `custom-title` records in the
//!   transcript) or the Codex thread title (`~/.codex/state_*.sqlite`, `threads.name|title`).
//! - **prompt**: the latest user prompt, one line.
//! - **last message**: the first paragraph of the agent's last reply (`Stop`).
//!
//! Text is collapsed to one line, capped, and scrubbed of secret-looking tokens here, on the
//! machine. Full prompts, replies and transcripts never leave it.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const TITLE_MAX: usize = 120;
pub const PROMPT_MAX: usize = 200;
pub const MESSAGE_MAX: usize = 240;

/// Bytes read from the end of a Claude transcript when looking for its title.
const TRANSCRIPT_TAIL: u64 = 512 * 1024;
/// Transcripts up to this size are scanned whole when the tail has no title.
const TRANSCRIPT_FULL_MAX: u64 = 32 * 1024 * 1024;

/// Latest user prompt as one capped line. Claude's wake-up prompts for finished background
/// tasks (`<task-notification>…`) are not asks and return `None`.
pub fn prompt_preview(prompt: &str) -> Option<String> {
    let t = prompt.trim_start();
    if t.is_empty() || t.starts_with("<task-notification>") {
        return None;
    }
    one_line(t, PROMPT_MAX)
}

/// First paragraph of the agent's last reply as one capped line (markdown markers dropped,
/// code blocks skipped).
pub fn message_preview(message: &str) -> Option<String> {
    let mut in_fence = false;
    let mut para: Vec<&str> = Vec::new();
    for line in message.lines() {
        let l = line.trim();
        if l.starts_with("```") {
            in_fence = !in_fence;
            if !para.is_empty() {
                break;
            }
            continue;
        }
        if in_fence {
            continue;
        }
        if l.is_empty() {
            if !para.is_empty() {
                break;
            }
            continue;
        }
        // A table or a rule says nothing on its own.
        if l.starts_with('|') || l.chars().all(|c| c == '-' || c == '=' || c == '*') {
            if !para.is_empty() {
                break;
            }
            continue;
        }
        para.push(l);
    }
    let joined = para
        .iter()
        .map(|l| l.trim_start_matches(['#', '>', '-', '*', '+', ' ']).trim())
        .collect::<Vec<_>>()
        .join(" ");
    let cleaned: String = joined.replace("**", "").replace('`', "");
    one_line(&cleaned, MESSAGE_MAX)
}

/// A title as one capped line.
pub fn title_line(title: &str) -> Option<String> {
    one_line(title, TITLE_MAX)
}

/// Collapse whitespace, scrub secret-looking tokens, cap at `max` chars.
fn one_line(text: &str, max: usize) -> Option<String> {
    let words: Vec<String> = text.split_whitespace().map(scrub).collect();
    let line = words.join(" ");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() <= max {
        return Some(line);
    }
    let cut: String = line.chars().take(max.saturating_sub(1)).collect();
    // Prefer to cut at a word boundary when one is near.
    let cut = match cut.rfind(' ') {
        Some(i) if i > max * 3 / 4 => cut[..i].to_string(),
        _ => cut,
    };
    Some(format!("{}…", cut.trim_end()))
}

/// Replace a token that looks like a credential with `[redacted]`.
fn scrub(word: &str) -> String {
    let core = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let lower = core.to_ascii_lowercase();
    let prefixed = ["sk-", "sk_", "ghp_", "gho_", "ghs_", "github_pat_", "xox", "akia", "eyj", "glpat-", "npm_"]
        .iter()
        .any(|p| lower.starts_with(p) && core.len() >= 16);
    // `password=hunter2`, `token: abc…`
    let assignment = ["password=", "passwd=", "secret=", "token=", "apikey=", "api_key="]
        .iter()
        .any(|p| word.to_ascii_lowercase().contains(p));
    let long_random = core.len() >= 32
        && core.chars().all(|c| c.is_ascii_alphanumeric() || "-_+/=".contains(c))
        && core.chars().any(|c| c.is_ascii_digit())
        && core.chars().any(|c| c.is_ascii_alphabetic());
    if prefixed || assignment || long_random {
        "[redacted]".to_string()
    } else {
        word.to_string()
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|_| cfg!(windows))
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// `~/.claude/projects/<slug>/<session id>.jsonl`, when the hook path isn't known yet.
pub fn find_claude_transcript(session_id: &str) -> Option<PathBuf> {
    if session_id.is_empty() || session_id.contains(['/', '\\', '.']) {
        return None;
    }
    let projects = home()?.join(".claude").join("projects");
    let file = format!("{session_id}.jsonl");
    std::fs::read_dir(projects)
        .ok()?
        .flatten()
        .map(|d| d.path().join(&file))
        .find(|p| p.is_file())
}

/// Claude's current session title from its transcript: the last `custom-title` (a rename)
/// or `ai-title` record.
pub fn claude_title(transcript: &Path) -> Option<String> {
    let mut f = std::fs::File::open(transcript).ok()?;
    let len = f.metadata().ok()?.len();
    let mut buf = Vec::new();
    let start = len.saturating_sub(TRANSCRIPT_TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    f.read_to_end(&mut buf).ok()?;
    if let Some(t) = last_title_in(&buf) {
        return Some(t);
    }
    if start == 0 || len > TRANSCRIPT_FULL_MAX {
        return None;
    }
    let all = std::fs::read(transcript).ok()?;
    last_title_in(&all)
}

fn last_title_in(buf: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(buf);
    let mut ai: Option<String> = None;
    let mut custom: Option<String> = None;
    for line in text.lines() {
        if !line.contains("-title\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("custom-title") => {
                if let Some(t) = v.get("customTitle").and_then(|t| t.as_str()) {
                    custom = Some(t.to_string());
                }
            }
            Some("ai-title") => {
                if let Some(t) = v.get("aiTitle").and_then(|t| t.as_str()) {
                    ai = Some(t.to_string());
                }
            }
            _ => {}
        }
    }
    custom.or(ai).and_then(|t| title_line(&t))
}

/// The Codex thread title (`name` when renamed, else `title`), read-only from Codex's state DB.
pub fn codex_title(thread_id: &str) -> Option<String> {
    let dir = std::env::var_os("CODEX_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".codex")))?;
    // Newest schema version first (`state_5.sqlite`, ...).
    let mut dbs: Vec<(u32, PathBuf)> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let n = name.strip_prefix("state_")?.strip_suffix(".sqlite")?.parse().ok()?;
            Some((n, e.path()))
        })
        .collect();
    dbs.sort_by_key(|a| std::cmp::Reverse(a.0));
    let (_, path) = dbs.into_iter().next()?;
    let conn = rusqlite::Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(100));
    let title: String = conn
        .query_row(
            "SELECT COALESCE(NULLIF(name, ''), title) FROM threads WHERE id = ?1",
            [thread_id],
            |r| r.get(0),
        )
        .ok()?;
    title_line(&title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_are_one_capped_line() {
        assert_eq!(prompt_preview("  pull the crash\n reports and file tickets "), Some("pull the crash reports and file tickets".into()));
        assert_eq!(prompt_preview("<task-notification><task-id>x</task-id></task-notification>"), None);
        let long = "word ".repeat(100);
        let p = prompt_preview(&long).unwrap();
        assert!(p.chars().count() <= PROMPT_MAX && p.ends_with('…'), "{p}");
    }

    #[test]
    fn message_preview_takes_the_first_paragraph() {
        let m = "## Status\n\nThe **final** quality check and `e2e` suite are running.\nI'll report back.\n\n| a | b |\n|---|---|\n\nMore.";
        assert_eq!(message_preview(m), Some("Status".into()));
        let m = "```\ncode\n```\n\nThe final quality check and `e2e` suite are running.\nI'll report back.\n\nMore.";
        assert_eq!(message_preview(m), Some("The final quality check and e2e suite are running. I'll report back.".into()));
        assert_eq!(message_preview("- one\n- two"), Some("one two".into()));
    }

    #[test]
    fn secrets_are_scrubbed() {
        let p = prompt_preview("use sk-ant-REDACTEDkeyvalue12345 and password=hunter2 for a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6 ok").unwrap();
        assert_eq!(p, "use [redacted] and [redacted] for [redacted] ok");
        assert_eq!(prompt_preview("fix the 2026-11-28 build"), Some("fix the 2026-11-28 build".into()));
    }

    #[test]
    fn transcript_title_prefers_a_rename() {
        let buf = br#"{"type":"user","message":"x"}
{"type":"ai-title","aiTitle":"Crash report triage","sessionId":"s"}
{"type":"custom-title","customTitle":"game crash tickets","sessionId":"s"}
{"type":"ai-title","aiTitle":"Crash report triage v2","sessionId":"s"}
"#;
        assert_eq!(last_title_in(buf), Some("game crash tickets".into()));
        assert_eq!(last_title_in(br#"{"type":"ai-title","aiTitle":"Build fixes"}"#), Some("Build fixes".into()));
        assert_eq!(last_title_in(b"{}"), None);
    }
}
