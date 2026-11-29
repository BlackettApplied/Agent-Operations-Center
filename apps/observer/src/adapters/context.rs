//! What each agent thread is about: its title, the latest ask, and what it last said.
//!
//! The owner's wall is personal (owner decision, 2026-11-28), so short context goes to it:
//! - **title**: Claude's own session title (`ai-title` / `custom-title` records in the
//!   transcript) or the Codex thread title (`~/.codex/state_*.sqlite`, `threads.name|title`).
//! - **prompt**: the latest user prompt, one line.
//! - **last message**: the opening of the agent's latest message, mid-turn included: the last
//!   assistant text in the Claude transcript / Codex rollout, re-read with the title, or the
//!   final reply from `Stop`.
//!
//! Text is collapsed to one line, capped, and scrubbed of secret-looking tokens here, on the
//! machine. Full prompts, replies and transcripts never leave it.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const TITLE_MAX: usize = 120;
pub const PROMPT_MAX: usize = 200;
pub const MESSAGE_MAX: usize = 400;
/// A first paragraph shorter than this ("Done.", a heading) takes the next one along.
const MESSAGE_LEAD_MIN: usize = 60;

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

/// Opening of an agent message as one capped line: the first paragraph, plus the following
/// ones while it is still short. Markdown markers are dropped; code blocks, tables and rules
/// are skipped.
pub fn message_preview(message: &str) -> Option<String> {
    let mut in_fence = false;
    let mut paras: Vec<Vec<&str>> = vec![Vec::new()];
    for line in message.lines() {
        let l = line.trim();
        if l.starts_with("```") {
            in_fence = !in_fence;
            paras.push(Vec::new());
            continue;
        }
        // A table or a rule says nothing on its own; a blank line ends a paragraph.
        if in_fence
            || l.is_empty()
            || l.starts_with('|')
            || l.chars().all(|c| c == '-' || c == '=' || c == '*')
        {
            paras.push(Vec::new());
            continue;
        }
        paras.last_mut().expect("non-empty").push(l);
    }
    let mut out = String::new();
    for para in paras.iter().filter(|p| !p.is_empty()) {
        let text = para
            .iter()
            .map(|l| l.trim_start_matches(['#', '>', '-', '*', '+', ' ']).trim())
            .collect::<Vec<_>>()
            .join(" ")
            .replace("**", "")
            .replace('`', "");
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if !out.is_empty() {
            // A heading or label runs into what follows it.
            out.push_str(if out.ends_with(['.', '!', '?', ':', ';']) { " " } else { ": " });
        }
        out.push_str(text);
        if out.chars().count() >= MESSAGE_LEAD_MIN {
            break;
        }
    }
    one_line(&out, MESSAGE_MAX)
}

/// An agent's latest message and when it was written (epoch ms).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestMessage {
    pub text: String,
    pub at_ms: Option<i64>,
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
    claude_context(transcript, "", true).0
}

/// Title and the session's latest main-thread message from one read of a Claude transcript's
/// tail. Records stamped with another session id are not this session's (`session_id` empty:
/// no check). The whole file is scanned for a title only when `full_title` and the tail has none.
pub fn claude_context(
    transcript: &Path,
    session_id: &str,
    full_title: bool,
) -> (Option<String>, Option<LatestMessage>) {
    let Some((buf, whole)) = read_tail(transcript) else { return (None, None) };
    let message = last_claude_message_in(&buf, session_id);
    let mut title = last_title_in(&buf);
    if title.is_none() && full_title && !whole {
        if let Ok(meta) = std::fs::metadata(transcript) {
            if meta.len() <= TRANSCRIPT_FULL_MAX {
                title = std::fs::read(transcript).ok().and_then(|all| last_title_in(&all));
            }
        }
    }
    (title, message)
}

/// The last `TRANSCRIPT_TAIL` bytes of a file, and whether that is the whole file.
fn read_tail(path: &Path) -> Option<(Vec<u8>, bool)> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TRANSCRIPT_TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    Some((buf, start == 0))
}

/// Last text the main agent wrote: an `assistant` record with a text part, not from a
/// subagent (sidechain) and not a synthetic API error.
fn last_claude_message_in(buf: &[u8], session_id: &str) -> Option<LatestMessage> {
    let text = String::from_utf8_lossy(buf);
    for line in text.lines().rev() {
        if !line.contains("\"assistant\"") || !line.contains("\"text\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if v.get("type").and_then(|t| t.as_str()) != Some("assistant")
            || v.get("isSidechain").and_then(|b| b.as_bool()) == Some(true)
            || v.get("isApiErrorMessage").and_then(|b| b.as_bool()) == Some(true)
            || v.get("agentId").is_some_and(|a| !a.is_null())
            || (!session_id.is_empty()
                && v.get("sessionId").and_then(|s| s.as_str()) != Some(session_id))
        {
            continue;
        }
        let Some(parts) = v.pointer("/message/content").and_then(|c| c.as_array()) else { continue };
        let joined = parts
            .iter()
            .filter(|p| p.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n\n");
        if let Some(preview) = message_preview(&joined) {
            let at_ms = v
                .get("timestamp")
                .and_then(|t| t.as_str())
                .and_then(crate::outbox::time::rfc3339_to_ms);
            return Some(LatestMessage { text: preview, at_ms });
        }
    }
    None
}

/// Last assistant message in a Codex rollout (`response_item` / `message` / `assistant`).
pub fn codex_latest_message(rollout: &Path) -> Option<LatestMessage> {
    let (buf, _) = read_tail(rollout)?;
    let text = String::from_utf8_lossy(&buf);
    for line in text.lines().rev() {
        if !line.contains("\"assistant\"") || !line.contains("output_text") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let p = v.get("payload")?;
        if v.get("type").and_then(|t| t.as_str()) != Some("response_item")
            || p.get("type").and_then(|t| t.as_str()) != Some("message")
            || p.get("role").and_then(|t| t.as_str()) != Some("assistant")
        {
            continue;
        }
        let Some(parts) = p.get("content").and_then(|c| c.as_array()) else { continue };
        let joined = parts
            .iter()
            .filter(|p| p.get("type").and_then(|t| t.as_str()) == Some("output_text"))
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n\n");
        if let Some(preview) = message_preview(&joined) {
            let at_ms = v
                .get("timestamp")
                .and_then(|t| t.as_str())
                .and_then(crate::outbox::time::rfc3339_to_ms);
            return Some(LatestMessage { text: preview, at_ms });
        }
    }
    None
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

/// The Codex thread title (`name` when renamed, else `title`).
pub fn codex_title(thread_id: &str) -> Option<String> {
    codex_thread(thread_id)?.0
}

/// A Codex thread's title and rollout file, read-only from Codex's state DB.
pub fn codex_thread(thread_id: &str) -> Option<(Option<String>, Option<PathBuf>)> {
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
    let (title, rollout): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT COALESCE(NULLIF(name, ''), title), rollout_path FROM threads WHERE id = ?1",
            [thread_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    Some((
        title.as_deref().and_then(title_line),
        rollout.filter(|p| !p.is_empty()).map(PathBuf::from),
    ))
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
    fn message_preview_takes_the_opening() {
        // A heading runs into the paragraph after it.
        let m = "## Status\n\nThe **final** quality check and `e2e` suite are running.\nI'll report back.\n\n| a | b |\n|---|---|\n\nMore.";
        assert_eq!(
            message_preview(m),
            Some("Status: The final quality check and e2e suite are running. I'll report back.".into())
        );
        let m = "```\ncode\n```\n\nThe final quality check and `e2e` suite are running, all four shards, about 20 minutes left.\n\nMore.";
        assert_eq!(
            message_preview(m),
            Some("The final quality check and e2e suite are running, all four shards, about 20 minutes left.".into())
        );
        assert_eq!(message_preview("- one\n- two"), Some("one two".into()));
        let m = "Done.\n\nPR #5067 is ready to playtest on workstation. Meanwhile I'm moving on to the fog pass.\n\nDetails below.";
        assert_eq!(
            message_preview(m),
            Some("Done. PR #5067 is ready to playtest on workstation. Meanwhile I'm moving on to the fog pass.".into())
        );
        assert!(message_preview(&"word ".repeat(200)).unwrap().chars().count() <= MESSAGE_MAX);
    }

    #[test]
    fn latest_claude_message_is_main_thread_text() {
        let buf = br#"{"type":"assistant","isSidechain":false,"sessionId":"s1","timestamp":"2026-11-29T10:00:00.000Z","message":{"content":[{"type":"text","text":"Launching 4 subagents for the full regression run; I'll report back when they finish."}]}}
{"type":"assistant","isSidechain":false,"sessionId":"s1","timestamp":"2026-11-29T10:00:01.000Z","message":{"content":[{"type":"tool_use","name":"Agent","input":{}}]}}
{"type":"assistant","isSidechain":true,"sessionId":"s1","timestamp":"2026-11-29T10:00:05.000Z","message":{"content":[{"type":"text","text":"subagent chatter"}]}}
{"type":"assistant","isApiErrorMessage":true,"sessionId":"s1","timestamp":"2026-11-29T10:00:06.000Z","message":{"content":[{"type":"text","text":"API Error: overloaded"}]}}
{"type":"user","timestamp":"2026-11-29T10:00:07.000Z","message":{"content":[{"type":"tool_result","content":"\"assistant\" \"text\""}]}}
"#;
        let m = last_claude_message_in(buf, "s1").unwrap();
        assert!(m.text.starts_with("Launching 4 subagents"), "{}", m.text);
        assert_eq!(m.at_ms, crate::outbox::time::rfc3339_to_ms("2026-11-29T10:00:00.000Z"));
        assert_eq!(last_claude_message_in(b"{}", ""), None);
        // Another session's newer text in the same file is never this session's.
        let other = br#"{"type":"assistant","sessionId":"s1","timestamp":"2026-11-29T10:00:00.000Z","message":{"content":[{"type":"text","text":"Mine: running the full suite on build1 now, results in about ten minutes."}]}}
{"type":"assistant","sessionId":"s2","timestamp":"2026-11-29T10:05:00.000Z","message":{"content":[{"type":"text","text":"Not mine: a different session's newer message that must not leak."}]}}
"#;
        assert!(last_claude_message_in(other, "s1").unwrap().text.starts_with("Mine"));
    }

    #[test]
    fn latest_codex_message_from_rollout() {
        let dir = std::env::temp_dir().join(format!("aoc-ctx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout.jsonl");
        std::fs::write(&path, r#"{"timestamp":"2026-11-29T10:00:00.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Reviewing the diff against L1 and L2 now; the findings go to review.md when I'm done."}]}}
{"timestamp":"2026-11-29T10:00:02.000Z","type":"response_item","payload":{"type":"custom_tool_call","name":"exec"}}
{"timestamp":"2026-11-29T10:00:03.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}}
"#).unwrap();
        let m = codex_latest_message(&path).unwrap();
        assert!(m.text.starts_with("Reviewing the diff"), "{}", m.text);
        assert_eq!(m.at_ms, crate::outbox::time::rfc3339_to_ms("2026-11-29T10:00:00.000Z"));
        let _ = std::fs::remove_dir_all(&dir);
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
