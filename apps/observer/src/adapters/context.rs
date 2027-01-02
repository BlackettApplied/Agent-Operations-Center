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
//! Transcripts are read incrementally (`read_new`): a cursor per file remembers how far it has
//! been read, so an unchanged file costs one `stat`. New bytes are read forward, in order, up to
//! a byte budget, so nothing is skipped and the cursor only moves ahead; when far behind, the
//! newest bytes are searched first and a message there lets the read jump to the end. Claude
//! re-writes its title record every few dozen lines, so titles come from the bytes read anyway.
//!
//! Text is collapsed to one line and capped here, on the machine. Full prompts, replies and transcripts never leave it.

use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const TITLE_MAX: usize = 120;
pub const PROMPT_MAX: usize = 200;
pub const MESSAGE_MAX: usize = 400;
/// A first paragraph shorter than this ("Done.", a heading) takes the next one along.
const MESSAGE_LEAD_MIN: usize = 60;

/// Read size.
const CHUNK: u64 = 256 * 1024;
/// Longer lines are tool output, never a message or a title: skipped without being held whole.
const LINE_MAX: usize = 1024 * 1024;
/// Enough to finish any line a read starts or prove it over-long: the newest-bytes search reads
/// this much, and a forward read at least this much, so every read makes progress.
pub const MIN_SCAN: u64 = LINE_MAX as u64 + 2 * CHUNK;

/// Whether a "prompt" was written by an agent rather than typed by a person: Claude Code wakes
/// a session with one when a background task finishes (`<task-notification>`), another session
/// messages it (`<cross-session-message …>`), or a subagent writes to its lead (`<agent-message …>`).
/// So does AOC, whose messages arrive as plain text.
pub fn is_agent_wake(prompt: &str) -> bool {
    const AGENT_TAGS: [&str; 3] = ["<task-notification>", "<cross-session-message", "<agent-message"];
    let t = prompt.trim_start();
    AGENT_TAGS.iter().any(|tag| t.starts_with(tag)) || is_aoc_text(t)
}

/// A message, check-in, or low-disk or low-memory note from AOC. The wording is in
/// `apps/server/src/messages/text.ts`; change both together. A bare `AOC: ` isn't enough, because
/// the owner may type that.
fn is_aoc_text(prompt: &str) -> bool {
    prompt.starts_with("AOC message from ")
        || (prompt.starts_with("AOC: ")
            && (prompt.contains("since your last turn. Check in on your tasks")
                || prompt.contains("of free disk space")
                || prompt.contains("of free memory")))
}

/// Latest user prompt as one capped line. Claude's wake-up prompts for finished background
/// tasks (`<task-notification>…`) and AOC's own texts are not asks and return `None`.
pub fn prompt_preview(prompt: &str) -> Option<String> {
    let t = prompt.trim_start();
    if t.is_empty() || t.starts_with("<task-notification>") || is_aoc_text(t) {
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

pub(super) fn grok_title(home: &std::path::Path, id: &str, budget: u64) -> Option<(String, u64)> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
        return None;
    }
    let path = home.join("agent-host/sessions").join(id).join("meta.json");
    let file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size > budget.min(1024 * 1024) {
        return None;
    }
    let meta: serde_json::Value = serde_json::from_reader(std::io::Read::take(file, size)).ok()?;
    Some((title_line(meta.get("title")?.as_str()?)?, size))
}

/// A title as one capped line.
pub fn title_line(title: &str) -> Option<String> {
    one_line(title, TITLE_MAX)
}

/// Collapse whitespace and cap at `max` chars. Nothing is redacted: it goes to the owner's
/// own server.
fn one_line(text: &str, max: usize) -> Option<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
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

/// Which agent wrote the file, and so which records are its messages and titles.
#[derive(Debug, Clone, Copy)]
pub enum Format<'a> {
    /// A Claude transcript. Records stamped with another session id are not this session's
    /// (empty: no check).
    Claude { session_id: &'a str },
    /// A Codex rollout (its title comes from Codex's state DB, not the file).
    Codex,
}

/// How far one transcript has been read. Kept with the session's state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadCursor {
    #[serde(default)]
    pub path: String,
    /// Which file this is (dev:inode, or creation time on Windows) and a hash of its first
    /// bytes: a file replaced or rewritten at the same path is read afresh.
    #[serde(default)]
    pub file_id: Option<String>,
    #[serde(default)]
    pub head: Option<u64>,
    /// How many leading bytes `head` covers (up to 256).
    #[serde(default)]
    pub head_len: u64,
    /// Everything before this offset has been read, in order.
    #[serde(default)]
    pub end: u64,
    /// The bytes after `end`, up to the next newline, are the rest of an over-long line
    /// (tool output) and are skipped.
    #[serde(default)]
    pub skipping: bool,
    /// File size at the last read.
    #[serde(default)]
    pub seen: u64,
    /// A capped read left complete lines between `end` and `seen`.
    #[serde(default)]
    pub behind: bool,
    /// File size when its newest bytes were last searched and held no message.
    #[serde(default)]
    pub peeked: u64,
    /// Where the newest message, rename and AI title reported so far start: an older record of
    /// the same kind (met later by the in-order read, after a search of the newest bytes found a
    /// newer one) is not reported.
    #[serde(default)]
    pub message_at: Option<u64>,
    #[serde(default)]
    pub custom_at: Option<u64>,
    #[serde(default)]
    pub ai_at: Option<u64>,
    /// An in-order read has reached the end since this file was first seen, so a rename
    /// anywhere in the fresh window has been met. Until then a message in the newest bytes does
    /// not end the read.
    #[serde(default)]
    pub discovered: bool,
}

/// What one read found: the newest message, rename (`custom-title`) and Claude's own title
/// (`ai-title`) in the bytes it read. A rename outranks any `ai-title` (the caller keeps it).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub message: Option<LatestMessage>,
    pub custom_title: Option<String>,
    pub ai_title: Option<String>,
    pub bytes_read: u64,
    /// Where each record starts.
    message_at: u64,
    custom_at: u64,
    ai_at: u64,
}

/// Keep the later of two records of one kind (`at`: where each starts).
fn keep_later<T>(held: &mut Option<T>, held_at: &mut u64, other: Option<T>, other_at: u64) {
    if other.is_some() && (held.is_none() || other_at > *held_at) {
        (*held, *held_at) = (other, other_at);
    }
}

/// Drop a record that does not start after the newest of its kind already reported.
fn drop_reported<T>(record: &mut Option<T>, at: u64, reported: &mut Option<u64>) {
    if record.is_some() {
        if reported.is_some_and(|r| at <= r) {
            *record = None;
        } else {
            *reported = Some(at);
        }
    }
}

impl Found {
    fn has_title(&self) -> bool {
        self.custom_title.is_some() || self.ai_title.is_some()
    }

    /// Lines in file order (`at`: where the line starts): each record replaces the one before.
    fn take_newer(&mut self, line: &[u8], at: u64, format: Format) {
        let line = String::from_utf8_lossy(line);
        if let Some(m) = parse_message(&line, format) {
            (self.message, self.message_at) = (Some(m), at);
        }
        if let Format::Claude { session_id } = format {
            match claude_title_record(&line, session_id) {
                Some((t, true)) => (self.custom_title, self.custom_at) = (Some(t), at),
                Some((t, false)) => (self.ai_title, self.ai_at) = (Some(t), at),
                None => {}
            }
        }
    }

    /// Lines newest first: keep the first of each kind. True once a message and (for Claude) a
    /// title are found: every title newer than that message has then been seen.
    fn take_older(&mut self, line: &[u8], at: u64, format: Format) -> bool {
        let line = String::from_utf8_lossy(line);
        if self.message.is_none() {
            self.message = parse_message(&line, format);
            self.message_at = at;
        }
        if let Format::Claude { session_id } = format {
            match claude_title_record(&line, session_id) {
                Some((t, true)) if self.custom_title.is_none() => (self.custom_title, self.custom_at) = (Some(t), at),
                Some((t, false)) if self.ai_title.is_none() => (self.ai_title, self.ai_at) = (Some(t), at),
                _ => {}
            }
            self.message.is_some() && self.has_title()
        } else {
            self.message.is_some()
        }
    }

    /// Keep the later record of each kind from `other`.
    fn merge(&mut self, other: Found) {
        keep_later(&mut self.message, &mut self.message_at, other.message, other.message_at);
        keep_later(&mut self.custom_title, &mut self.custom_at, other.custom_title, other.custom_at);
        keep_later(&mut self.ai_title, &mut self.ai_at, other.ai_title, other.ai_at);
    }
}

fn parse_message(line: &str, format: Format) -> Option<LatestMessage> {
    match format {
        Format::Claude { session_id } => claude_message(line, session_id),
        Format::Codex => codex_message(line),
    }
}

/// Which file is at `path` now, from its metadata alone.
fn file_id(meta: &std::fs::Metadata) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(format!("{}:{}", meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        meta.created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos().to_string())
    }
}

/// Leading bytes fingerprinted to tell a rewritten file from a grown one.
const HEAD_LEN: u64 = 256;

/// FNV-1a of the file's first `len` bytes (stable across builds, so a persisted cursor survives
/// an upgrade).
fn head_hash(f: &mut std::fs::File, len: u64) -> Option<u64> {
    let mut buf = vec![0u8; len as usize];
    f.seek(SeekFrom::Start(0)).ok()?;
    f.read_exact(&mut buf).ok()?;
    Some(buf.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3)))
}

/// Whether the byte before `at` ends a line.
fn follows_newline(f: &mut std::fs::File, at: u64) -> bool {
    let mut b = [0u8; 1];
    f.seek(SeekFrom::Start(at - 1)).is_ok() && f.read_exact(&mut b).is_ok() && b[0] == b'\n'
}

/// A new cursor starts this far from the end of an existing file: a session first seen mid-way
/// (adopted, or after an upgrade) is not read from its beginning.
const FRESH_WINDOW: u64 = 16 * 1024 * 1024;

/// Read what is new in `path` since `cursor`, at most `budget` bytes (raised to `2 * MIN_SCAN`).
///
/// New bytes are read forward, in order, so the cursor only moves ahead and every line is
/// seen: the message written just before a burst of tool output is the first thing read after
/// it. When more is new than the budget covers, the newest bytes are searched first, and a
/// message there supersedes everything before it (the read jumps to the end). An unchanged file
/// reads nothing. Not detected: a same-file rewrite that keeps the first 256 bytes (transcripts
/// only grow). The first in-order read of a Claude transcript goes to the end (a rename can be
/// anywhere) before a message in the newest bytes may end a read.
pub fn read_new(path: &Path, cursor: &mut ReadCursor, format: Format, budget: u64) -> Found {
    let mut found = Found::default();
    let path_str = path.to_string_lossy();
    let Ok(mut f) = std::fs::File::open(path) else { return found };
    let Ok(meta) = f.metadata() else { return found };
    let size = meta.len();
    let id = file_id(&meta);
    if cursor.path == path_str && cursor.file_id == id && size == cursor.seen && !cursor.behind {
        return found;
    }
    // Transcripts only grow: a smaller file was rewritten.
    let same_file = cursor.path == path_str
        && cursor.file_id == id
        && size >= cursor.seen
        && size >= cursor.end
        && (cursor.head_len == 0 || head_hash(&mut f, cursor.head_len) == cursor.head);
    if !same_file {
        let start = size.saturating_sub(FRESH_WINDOW);
        *cursor = ReadCursor {
            path: path_str.to_string(),
            file_id: id,
            end: start,
            // Starting mid-line: the rest of that line is skipped.
            skipping: start > 0 && !follows_newline(&mut f, start),
            ..ReadCursor::default()
        };
    }
    let head_len = size.min(HEAD_LEN);
    if head_len > cursor.head_len {
        cursor.head = head_hash(&mut f, head_len);
        cursor.head_len = head_len;
    }
    let budget = budget.max(2 * MIN_SCAN);

    // Far behind: the newest bytes first.
    if size - cursor.end > budget && size != cursor.peeked {
        let mut newest = Found::default();
        let peek = scan_back(&mut f, cursor.end, cursor.skipping, size, MIN_SCAN, &mut |line, at| {
            newest.take_older(line, at, format)
        });
        found.bytes_read += peek.bytes;
        cursor.peeked = size;
        // A rename is not superseded by a message: until one may have been missed, read on.
        let jump = newest.message.is_some() && (cursor.discovered || matches!(format, Format::Codex));
        found.merge(newest);
        if jump {
            // The newest message supersedes everything before it.
            if let Some(e) = peek.complete_end {
                cursor.end = e;
                cursor.skipping = peek.end_mid_line;
            }
            cursor.seen = size;
            cursor.behind = false;
            cursor.peeked = 0;
            return report_newer(found, cursor);
        }
    }

    // Then in order from where the last read stopped. A message found by the search above is
    // newer than anything met here.
    let mut older = Found::default();
    let fwd = scan_forward(
        &mut f,
        cursor.end,
        cursor.skipping,
        size,
        budget - found.bytes_read,
        &mut |line, at| older.take_newer(line, at, format),
    );
    found.bytes_read += fwd.bytes;
    found.merge(older);
    cursor.end = fwd.end;
    cursor.skipping = fwd.skipping;
    cursor.seen = size;
    cursor.behind = fwd.capped;
    cursor.discovered |= !fwd.capped;
    report_newer(found, cursor)
}

/// Report a message or title only when it starts after the newest one already reported for this
/// file: the in-order read can meet records older than one found in the newest bytes.
fn report_newer(mut found: Found, cursor: &mut ReadCursor) -> Found {
    drop_reported(&mut found.message, found.message_at, &mut cursor.message_at);
    drop_reported(&mut found.custom_title, found.custom_at, &mut cursor.custom_at);
    drop_reported(&mut found.ai_title, found.ai_at, &mut cursor.ai_at);
    found
}

struct Forward {
    /// Read up to here: after the last complete line, or inside an over-long line (`skipping`).
    end: u64,
    skipping: bool,
    /// Stopped by the budget with more to read.
    capped: bool,
    bytes: u64,
}

/// Hand the complete lines from `lo` (with `skipping`, from the newline ending the over-long
/// line `lo` falls in) up to `hi` to `on_line`, in order, reading at most `budget` bytes. A line
/// longer than `LINE_MAX` is skipped without being held, and the read can stop inside it. A last
/// line with no newline yet is left for later unless it is already over-long.
fn scan_forward(
    f: &mut std::fs::File,
    lo: u64,
    skipping: bool,
    hi: u64,
    budget: u64,
    on_line: &mut dyn FnMut(&[u8], u64),
) -> Forward {
    let mut out = Forward { end: lo, skipping, capped: false, bytes: 0 };
    if f.seek(SeekFrom::Start(lo)).is_err() {
        return out;
    }
    let mut carry: Vec<u8> = Vec::new();
    let mut skip = skipping;
    let mut pos = lo;
    let mut line_start = lo;
    while pos < hi {
        if out.bytes >= budget {
            out.capped = true;
            break;
        }
        let n = CHUNK.min(hi - pos).min(budget - out.bytes);
        let mut chunk = vec![0u8; n as usize];
        if f.read_exact(&mut chunk).is_err() {
            break;
        }
        out.bytes += n;
        let mut seg_start = 0;
        for (i, b) in chunk.iter().enumerate() {
            if *b != b'\n' {
                continue;
            }
            let seg = &chunk[seg_start..i];
            seg_start = i + 1;
            let at = line_start;
            line_start = pos + i as u64 + 1;
            out.end = line_start;
            if std::mem::take(&mut skip) {
                carry.clear();
                continue;
            }
            if carry.len() + seg.len() <= LINE_MAX {
                carry.extend_from_slice(seg);
                if !carry.is_empty() {
                    on_line(&carry, at);
                }
            }
            carry.clear();
        }
        let rest = &chunk[seg_start..];
        pos += n;
        if skip {
            // Inside an over-long line: count it read.
            out.end = pos;
        } else {
            carry.extend_from_slice(rest);
            if carry.len() > LINE_MAX {
                carry.clear();
                skip = true;
                out.end = pos;
            }
        }
    }
    out.skipping = skip;
    out
}

struct BackScan {
    /// After the last complete line, or (`end_mid_line`) inside an over-long last line still
    /// being written. `None`: nothing complete seen.
    complete_end: Option<u64>,
    end_mid_line: bool,
    bytes: u64,
}

/// Hand the complete lines of `[lo, hi)` (`hi`: the end of the file) to `on_line`, last line
/// first, until it returns true or `budget` bytes have been read. With `lo_mid_line` the bytes
/// up to the first newline after `lo` are the rest of an over-long line and are skipped. A line
/// longer than `LINE_MAX` is skipped without being held.
fn scan_back(
    f: &mut std::fs::File,
    lo: u64,
    lo_mid_line: bool,
    hi: u64,
    budget: u64,
    on_line: &mut dyn FnMut(&[u8], u64) -> bool,
) -> BackScan {
    let mut out = BackScan { complete_end: None, end_mid_line: false, bytes: 0 };
    // The start of a line whose end is in a later chunk, and whether to drop that line (first
    // the last line, which may still be being written).
    let mut carry: Vec<u8> = Vec::new();
    let mut skip = true;
    let mut unfinished = 0usize;
    let mut pos = hi;
    let emit = |line: Vec<u8>, at: u64, on_line: &mut dyn FnMut(&[u8], u64) -> bool| -> bool {
        !line.is_empty() && line.len() <= LINE_MAX && on_line(&line, at)
    };
    while pos > lo && out.bytes < budget {
        let start = lo.max(pos.saturating_sub((budget - out.bytes).min(CHUNK)));
        let mut chunk = vec![0u8; (pos - start) as usize];
        if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut chunk).is_err() {
            break;
        }
        out.bytes += chunk.len() as u64;
        let mut seg_end = chunk.len();
        for i in (0..chunk.len()).rev() {
            if chunk[i] != b'\n' {
                continue;
            }
            if out.complete_end.is_none() {
                out.complete_end = Some(start + i as u64 + 1);
            }
            let head = &chunk[i + 1..seg_end];
            seg_end = i;
            if std::mem::take(&mut skip) {
                carry.clear();
                continue;
            }
            let mut line = head.to_vec();
            line.append(&mut carry);
            if emit(line, start + i as u64 + 1, on_line) {
                return out;
            }
        }
        let head = &chunk[..seg_end];
        if skip && out.complete_end.is_none() {
            unfinished += head.len();
            if unfinished > LINE_MAX {
                // An over-long last line still being written: tool output, never a message.
                out.complete_end = Some(hi);
                out.end_mid_line = true;
            }
        }
        if start == lo {
            if !skip && !lo_mid_line {
                let mut line = head.to_vec();
                line.append(&mut carry);
                if emit(line, lo, on_line) {
                    return out;
                }
            }
        } else if !skip {
            let mut line = head.to_vec();
            line.append(&mut carry);
            carry = line;
            if carry.len() > LINE_MAX {
                carry.clear();
                skip = true;
            }
        }
        pos = start;
    }
    out
}

/// The main agent's text from one Claude transcript record: an `assistant` record with a text
/// part, not from a subagent (sidechain), not a synthetic API error, and this session's.
fn claude_message(line: &str, session_id: &str) -> Option<LatestMessage> {
    if !line.contains("\"assistant\"") || !line.contains("\"text\"") {
        return None;
    }
    let v = serde_json::from_str::<serde_json::Value>(line).ok()?;
    if v.get("type").and_then(|t| t.as_str()) != Some("assistant")
        || v.get("isSidechain").and_then(|b| b.as_bool()) == Some(true)
        || v.get("isApiErrorMessage").and_then(|b| b.as_bool()) == Some(true)
        || v.get("agentId").is_some_and(|a| !a.is_null())
        || (!session_id.is_empty() && v.get("sessionId").and_then(|s| s.as_str()) != Some(session_id))
    {
        return None;
    }
    let parts = v.pointer("/message/content").and_then(|c| c.as_array())?;
    let joined = parts
        .iter()
        .filter(|p| p.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n\n");
    let text = message_preview(&joined)?;
    let at_ms = v.get("timestamp").and_then(|t| t.as_str()).and_then(crate::outbox::time::rfc3339_to_ms);
    Some(LatestMessage { text, at_ms })
}

/// An assistant message from one Codex rollout record (`response_item` / `message`).
fn codex_message(line: &str) -> Option<LatestMessage> {
    if !line.contains("\"assistant\"") || !line.contains("output_text") {
        return None;
    }
    let v = serde_json::from_str::<serde_json::Value>(line).ok()?;
    let p = v.get("payload")?;
    if v.get("type").and_then(|t| t.as_str()) != Some("response_item")
        || p.get("type").and_then(|t| t.as_str()) != Some("message")
        || p.get("role").and_then(|t| t.as_str()) != Some("assistant")
    {
        return None;
    }
    let parts = p.get("content").and_then(|c| c.as_array())?;
    let joined = parts
        .iter()
        .filter(|p| p.get("type").and_then(|t| t.as_str()) == Some("output_text"))
        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n\n");
    let text = message_preview(&joined)?;
    let at_ms = v.get("timestamp").and_then(|t| t.as_str()).and_then(crate::outbox::time::rfc3339_to_ms);
    Some(LatestMessage { text, at_ms })
}

/// A Claude title record: (`customTitle`, true) for a rename, (`aiTitle`, false) for Claude's own.
/// A record stamped with another session id is not this session's.
fn claude_title_record(line: &str, session_id: &str) -> Option<(String, bool)> {
    if !line.contains("-title\"") {
        return None;
    }
    let v = serde_json::from_str::<serde_json::Value>(line).ok()?;
    if let Some(sid) = v.get("sessionId").and_then(|s| s.as_str()) {
        if !session_id.is_empty() && sid != session_id {
            return None;
        }
    }
    let (key, custom) = match v.get("type").and_then(|t| t.as_str())? {
        "custom-title" => ("customTitle", true),
        "ai-title" => ("aiTitle", false),
        _ => return None,
    };
    let t = title_line(v.get(key)?.as_str()?)?;
    Some((t, custom))
}

/// The Codex thread title (`name` when renamed, else `title`).
pub fn codex_title(thread_id: &str) -> Option<String> {
    codex_thread(thread_id)?.0
}

/// A Codex thread's title and rollout file, read-only from Codex's state DB.
pub fn codex_thread(thread_id: &str) -> Option<(Option<String>, Option<PathBuf>)> {
    let conn = codex_state_db()?;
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

/// Whether Codex started this thread for the owner (`Some(true)`) or for a `codex exec` run
/// (`Some(false)`), from its thread list. `None` when it isn't listed (yet) or says neither.
pub fn codex_thread_attended(thread_id: &str) -> Option<bool> {
    let source: String = codex_state_db()?
        .query_row("SELECT source FROM threads WHERE id = ?1", [thread_id], |r| r.get(0))
        .ok()?;
    attended_source(&source)
}

fn attended_source(source: &str) -> Option<bool> {
    match source {
        "exec" => Some(false),
        "cli" | "vscode" => Some(true),
        _ => None,
    }
}

/// Whether Codex keeps this thread in its thread list: `None` when that cannot be told.
pub fn codex_thread_saved(thread_id: &str) -> Option<bool> {
    match codex_state_db()?.query_row("SELECT 1 FROM threads WHERE id = ?1", [thread_id], |_| Ok(())) {
        Ok(()) => Some(true),
        Err(rusqlite::Error::QueryReturnedNoRows) => Some(false),
        Err(_) => None,
    }
}

/// Codex's thread database, newest schema version first (`state_5.sqlite`, ...), read-only.
fn codex_state_db() -> Option<rusqlite::Connection> {
    let dir = std::env::var_os("CODEX_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".codex")))?;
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
    Some(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As written by `apps/server/src/messages/text.ts`.
    const AOC_TEXTS: [&str; 5] = [
        "AOC message from \"Fix the loader\" on desktop:\n\nIs the build green?\n\nReply with `aoc message \"Fix the loader\" \"...\"`",
        "AOC message from desktop:\n\nIs the build green?",
        "AOC: it's been 55 minutes since your last turn. Check in on your tasks and make sure they're still making progress.",
        "AOC: desktop is down to 9 GB of free disk space on C:. Please clean up what you no longer need, such as old worktrees, scratch folders and review files.",
        "AOC: desktop is down to 612 MB of free memory. That's fine if you expect it, for example during a big build. If not, check whether one of your scripts keeps using more and more.",
    ];

    #[test]
    fn agent_wakes_are_told_from_typed_prompts() {
        for p in [
            "<task-notification>\n<task-id>b1</task-id></task-notification>",
            "<cross-session-message from=\"bridge:session_01\" from-name=\"Mumu\">hi</cross-session-message>",
            "  <agent-message from=\"ab0c\"> Interim heads-up</agent-message>",
        ]
        .iter()
        .chain(&AOC_TEXTS)
        {
            assert!(is_agent_wake(p), "{p}");
        }
        for p in [
            "signal me when done",
            "<pasted>some log</pasted> why does this fail?",
            "<ide_opened_file>The user opened a file</ide_opened_file> fix it",
            "AOC: fix the disk chart",
            "",
        ] {
            assert!(!is_agent_wake(p), "{p}");
        }
    }

    #[test]
    fn previews_are_one_capped_line() {
        assert_eq!(prompt_preview("  pull the crash\n reports and file tickets "), Some("pull the crash reports and file tickets".into()));
        assert_eq!(prompt_preview("<task-notification><task-id>x</task-id></task-notification>"), None);
        for p in AOC_TEXTS {
            assert_eq!(prompt_preview(p), None, "{p}");
        }
        assert_eq!(prompt_preview("AOC: fix the disk chart"), Some("AOC: fix the disk chart".into()));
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

    fn claude_msg(session: &str, ts: &str, text: &str) -> String {
        format!(
            r#"{{"type":"assistant","isSidechain":false,"sessionId":"{session}","timestamp":"{ts}","message":{{"content":[{{"type":"text","text":"{text}"}}]}}}}"#
        ) + "\n"
    }

    fn tool_output(bytes: usize) -> String {
        format!(
            r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","content":"{}"}}]}}}}"#,
            "x".repeat(bytes)
        ) + "\n"
    }

    fn tools(total: usize) -> String {
        (0..total / (128 * 1024)).map(|_| tool_output(128 * 1024 - 80)).collect()
    }

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("aoc-ctx-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let p = dir.join("t.jsonl");
            let _ = std::fs::remove_file(&p);
            Tmp(p)
        }
        fn append(&self, s: &str) {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.0).unwrap();
            f.write_all(s.as_bytes()).unwrap();
        }
        fn len(&self) -> u64 {
            std::fs::metadata(&self.0).unwrap().len()
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    const MB: usize = 1024 * 1024;
    const BUDGET: u64 = 4 * 1024 * 1024;
    const S1: Format = Format::Claude { session_id: "s1" };

    /// One refresh: never more than the budget.
    fn read(t: &Tmp, c: &mut ReadCursor) -> Found {
        let f = read_new(&t.0, c, S1, BUDGET);
        assert!(f.bytes_read <= BUDGET, "{}", f.bytes_read);
        f
    }

    /// Refresh until caught up (or `n` reads), keeping the newest message seen (as the caller
    /// does: newer replaces older).
    fn catch_up(t: &Tmp, c: &mut ReadCursor, n: usize) -> Option<LatestMessage> {
        let mut got = None;
        for _ in 0..n {
            let f = read(t, c);
            if f.message.is_some() {
                got = f.message;
            }
            if !c.behind {
                break;
            }
        }
        got
    }

    #[test]
    fn claude_message_is_main_thread_text_of_this_session() {
        let t = Tmp::new("main");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Launching 4 subagents for the full regression run; I'll report back when they finish."));
        t.append(r#"{"type":"assistant","isSidechain":false,"sessionId":"s1","timestamp":"2026-11-29T10:00:01.000Z","message":{"content":[{"type":"tool_use","name":"Agent","input":{}}]}}"#);
        t.append("\n");
        t.append(r#"{"type":"assistant","isSidechain":true,"sessionId":"s1","timestamp":"2026-11-29T10:00:05.000Z","message":{"content":[{"type":"text","text":"subagent chatter"}]}}"#);
        t.append("\n");
        t.append(r#"{"type":"assistant","agentId":"a1","sessionId":"s1","timestamp":"2026-11-29T10:00:05.500Z","message":{"content":[{"type":"text","text":"agent chatter"}]}}"#);
        t.append("\n");
        t.append(r#"{"type":"assistant","isApiErrorMessage":true,"sessionId":"s1","timestamp":"2026-11-29T10:00:06.000Z","message":{"content":[{"type":"text","text":"API Error: overloaded"}]}}"#);
        t.append("\n");
        t.append(r#"{"type":"user","timestamp":"2026-11-29T10:00:07.000Z","message":{"content":[{"type":"tool_result","content":"\"assistant\" \"text\""}]}}"#);
        t.append("\n");
        // Another session's newer text in the same file is never this session's.
        t.append(&claude_msg("s2", "2026-11-29T10:05:00.000Z", "Not mine: must not leak."));
        let mut c = ReadCursor::default();
        let m = read(&t, &mut c).message.unwrap();
        assert!(m.text.starts_with("Launching 4 subagents"), "{}", m.text);
        assert_eq!(m.at_ms, crate::outbox::time::rfc3339_to_ms("2026-11-29T10:00:00.000Z"));
    }

    #[test]
    fn reads_only_what_is_new() {
        let t = Tmp::new("incr");
        t.append("{\"type\":\"ai-title\",\"aiTitle\":\"Shader cache\",\"sessionId\":\"s1\"}\n");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "First status: building the shader cache now."));
        let mut c = ReadCursor::default();
        let f = read(&t, &mut c);
        assert!(f.message.unwrap().text.starts_with("First status"));
        assert_eq!(f.ai_title.as_deref(), Some("Shader cache"));
        assert_eq!(c.end, t.len());
        // Unchanged: nothing is read.
        assert_eq!(read(&t, &mut c), Found::default());
        // Only the appended bytes are read.
        let added = tool_output(1000) + &claude_msg("s1", "2026-11-29T10:01:00.000Z", "Second status: cache built, measuring frame times.");
        t.append(&added);
        let f = read(&t, &mut c);
        assert!(f.message.unwrap().text.starts_with("Second status"));
        assert_eq!(f.bytes_read, added.len() as u64);
        // New bytes without a message find none (the held one stays, upstream).
        t.append(&tool_output(500));
        assert_eq!(read(&t, &mut c).message, None);
    }

    #[test]
    fn a_burst_bigger_than_the_budget_keeps_the_message_before_it() {
        let t = Tmp::new("burst");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Old status before the run."));
        let mut c = ReadCursor::default();
        read(&t, &mut c);
        t.append(&claude_msg("s1", "2026-11-29T10:01:00.000Z", "Launching the overnight soak; I'll summarize failures when it ends."));
        t.append(&tools(12 * MB));
        // The newest bytes hold no message, so the read goes on in order: the message is next.
        let f = read(&t, &mut c);
        assert!(f.message.unwrap().text.starts_with("Launching the overnight soak"));
        assert!(c.behind);
        assert_eq!(catch_up(&t, &mut c, 10), None);
        assert_eq!(c.end, t.len());
    }

    #[test]
    fn a_message_at_the_end_of_a_burst_is_taken_at_once() {
        let t = Tmp::new("burstend");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Old status."));
        let mut c = ReadCursor::default();
        read(&t, &mut c);
        t.append(&tools(20 * MB));
        t.append(&claude_msg("s1", "2026-11-29T10:30:00.000Z", "The soak passed; ready to playtest."));
        let f = read(&t, &mut c);
        assert!(f.message.unwrap().text.starts_with("The soak passed"));
        assert!(!c.behind);
        assert_eq!(c.end, t.len());
    }

    #[test]
    fn repeated_bursts_never_lose_progress() {
        // Codex review: message, 12 MiB of tools, then 5 MiB more per refresh with quiet
        // refreshes between.
        let t = Tmp::new("repeat");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Old status."));
        let mut c = ReadCursor::default();
        read(&t, &mut c);
        t.append(&claude_msg("s1", "2026-11-29T10:01:00.000Z", "Newest: kicking off the soak run."));
        t.append(&tools(12 * MB));
        let mut got = None;
        let mut last_end = c.end;
        for _ in 0..6 {
            t.append(&tools(5 * MB));
            for _ in 0..2 {
                let f = read(&t, &mut c);
                got = got.or(f.message);
                assert!(c.end >= last_end, "the cursor never goes back");
                last_end = c.end;
            }
        }
        assert!(got.unwrap().text.starts_with("Newest"));
        // Arriving at 2.5 MiB per refresh against 4 MiB available: it catches up.
        assert_eq!(catch_up(&t, &mut c, 20), None);
        assert!(!c.behind);
    }

    #[test]
    fn steady_heavy_output_still_reaches_the_message() {
        // Codex review: 3 MiB of tools per refresh after a capped read.
        let t = Tmp::new("steady");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Before: running the bake."));
        t.append(&tools(6 * MB));
        let mut c = ReadCursor { ..ReadCursor::default() };
        let mut got = None;
        for _ in 0..4 {
            got = got.or(read(&t, &mut c).message);
            t.append(&tools(3 * MB));
        }
        assert!(got.unwrap().text.starts_with("Before: running the bake"));
    }

    #[test]
    fn a_half_written_line_waits_for_its_end() {
        let t = Tmp::new("partial");
        let line = claude_msg("s1", "2026-11-29T10:00:00.000Z", "Rebuilding the cache from scratch, about 40 minutes.");
        let (a, b) = line.split_at(line.len() / 2);
        t.append(a);
        let mut c = ReadCursor::default();
        assert_eq!(read(&t, &mut c).message, None);
        assert_eq!(c.end, 0);
        // Not re-read while nothing changes.
        assert_eq!(read(&t, &mut c).bytes_read, 0);
        t.append(b);
        assert!(read(&t, &mut c).message.unwrap().text.starts_with("Rebuilding"));
    }

    #[test]
    fn a_stalled_long_last_line_is_skipped_and_not_reread() {
        let t = Tmp::new("stalled");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Before the stalled output."));
        // A last line whose writer never finishes it.
        t.append(&format!(r#"{{"type":"user","message":{{"content":"{}"#, "y".repeat(5 * MB)));
        let mut c = ReadCursor::default();
        assert!(catch_up(&t, &mut c, 10).unwrap().text.starts_with("Before the stalled"));
        assert!(c.skipping);
        assert_eq!(read(&t, &mut c).bytes_read, 0);
        // More of it, still unfinished: read once, then not again.
        t.append(&"y".repeat(900 * 1024));
        assert!(read(&t, &mut c).bytes_read > 0);
        assert_eq!(read(&t, &mut c).bytes_read, 0);
        // When it finishes, what follows is read.
        t.append("\"}}\n");
        t.append(&claude_msg("s1", "2026-11-29T10:05:00.000Z", "After the stalled output."));
        assert!(read(&t, &mut c).message.unwrap().text.starts_with("After the stalled"));
        assert!(!c.skipping);
    }

    #[test]
    fn a_rewritten_file_or_another_path_starts_over() {
        let t = Tmp::new("trunc");
        t.append(&tool_output(2000));
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Before the rewrite."));
        let mut c = ReadCursor::default();
        read(&t, &mut c);
        std::fs::write(&t.0, claude_msg("s1", "2026-11-29T11:00:00.000Z", "After the rewrite.")).unwrap();
        assert!(read(&t, &mut c).message.unwrap().text.starts_with("After"));
        let mut other = c.clone();
        other.path = "elsewhere".into();
        assert!(read(&t, &mut other).message.is_some());
    }

    #[test]
    fn a_replaced_file_of_the_same_length_is_read_again() {
        let t = Tmp::new("replaced");
        let a = claude_msg("s1", "2026-11-29T10:00:00.000Z", &format!("Message A {}", "a".repeat(300)));
        let b = claude_msg("s1", "2026-11-29T10:00:01.000Z", &format!("Message B {}", "b".repeat(300)));
        assert_eq!(a.len(), b.len());
        t.append(&a);
        let mut c = ReadCursor::default();
        read(&t, &mut c);
        // Atomic replace (a new file renamed over the old one), no growth.
        let tmp = t.0.with_extension("new");
        std::fs::write(&tmp, &b).unwrap();
        std::fs::rename(&tmp, &t.0).unwrap();
        assert!(read(&t, &mut c).message.unwrap().text.starts_with("Message B"));
    }

    #[test]
    fn a_long_session_first_seen_mid_way_starts_near_the_end() {
        let t = Tmp::new("fresh");
        t.append(&claude_msg("s1", "2026-11-29T09:00:00.000Z", "Ancient history."));
        t.append(&tools(30 * MB));
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Recent: profiling the frame loop."));
        t.append(&tools(3 * MB));
        let mut c = ReadCursor::default();
        let got = catch_up(&t, &mut c, 10).unwrap();
        assert!(got.text.starts_with("Recent"), "{}", got.text);
    }

    #[test]
    fn another_sessions_title_is_not_taken() {
        let t = Tmp::new("foreigntitle");
        t.append("{\"type\":\"custom-title\",\"customTitle\":\"Mine\",\"sessionId\":\"s1\"}\n");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Hello."));
        t.append("{\"type\":\"custom-title\",\"customTitle\":\"Theirs\",\"sessionId\":\"s2\"}\n");
        let mut c = ReadCursor::default();
        assert_eq!(read(&t, &mut c).custom_title.as_deref(), Some("Mine"));
    }

    #[test]
    fn a_line_over_the_limit_is_never_parsed() {
        let t = Tmp::new("overlimit");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Small and real."));
        t.append(&claude_msg("s1", "2026-11-29T10:01:00.000Z", &"z".repeat(LINE_MAX)));
        let mut c = ReadCursor::default();
        assert!(catch_up(&t, &mut c, 10).unwrap().text.starts_with("Small and real"));
    }

    #[test]
    fn the_newest_title_record_is_taken() {
        let t = Tmp::new("title");
        t.append("{\"type\":\"ai-title\",\"aiTitle\":\"Crash report triage\",\"sessionId\":\"s1\"}\n");
        t.append("{\"type\":\"custom-title\",\"customTitle\":\"Client crash tickets\",\"sessionId\":\"s1\"}\n");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Filing the tickets now."));
        let mut c = ReadCursor::default();
        let f = read(&t, &mut c);
        assert_eq!(f.custom_title.as_deref(), Some("Client crash tickets"));
        // Also reported; the caller keeps the rename over it.
        assert_eq!(f.ai_title.as_deref(), Some("Crash report triage"));
    }

    fn rename(title: &str) -> String {
        format!("{{\"type\":\"custom-title\",\"customTitle\":\"{title}\",\"sessionId\":\"s1\"}}\n")
    }

    #[test]
    fn a_newer_rename_found_first_is_not_replaced_by_an_older_one() {
        let t = Tmp::new("rename-order");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Starting."));
        let mut c = ReadCursor::default();
        read(&t, &mut c);
        t.append(&tools(4 * MB));
        t.append(&rename("A"));
        t.append(&tools(5 * MB));
        t.append(&rename("B"));
        // As the caller does: each reported rename replaces the held one.
        let mut held = None;
        for _ in 0..6 {
            if let Some(x) = read(&t, &mut c).custom_title {
                held = Some(x);
            }
        }
        assert_eq!(held.as_deref(), Some("B"));
        t.append(&tools(2 * MB));
        t.append(&claude_msg("s1", "2026-11-29T10:05:00.000Z", "Done."));
        for _ in 0..4 {
            if let Some(x) = read(&t, &mut c).custom_title {
                held = Some(x);
            }
        }
        assert_eq!(held.as_deref(), Some("B"));
    }

    #[test]
    fn a_first_read_goes_on_to_find_a_rename() {
        let t = Tmp::new("title-first");
        t.append(&rename("Crash tickets"));
        t.append(&tool_output(5 * MB));
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Filed them."));
        let mut c = ReadCursor::default();
        let (mut title, mut message) = (None, None);
        for _ in 0..4 {
            let f = read_new(&t.0, &mut c, S1, BUDGET);
            assert!(f.bytes_read <= BUDGET);
            if f.custom_title.is_some() {
                title = f.custom_title;
            }
            if f.message.is_some() {
                message = f.message;
            }
        }
        assert_eq!(title.as_deref(), Some("Crash tickets"));
        assert_eq!(message.unwrap().text, "Filed them.");
        assert!(!c.behind);
    }

    #[test]
    fn an_older_message_met_after_the_newest_is_not_reported() {
        let t = Tmp::new("older-msg");
        t.append(&tools(3 * MB));
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Old."));
        t.append(&tools(5 * MB));
        t.append(&claude_msg("s1", "2026-11-29T10:05:00.000Z", "New."));
        let mut c = ReadCursor::default();
        let first = read_new(&t.0, &mut c, S1, BUDGET);
        assert_eq!(first.message.unwrap().text, "New.");
        assert!(c.behind);
        for _ in 0..6 {
            let f = read_new(&t.0, &mut c, S1, BUDGET);
            assert_eq!(f.message, None);
        }
        assert!(!c.behind);
    }

    #[test]
    fn a_short_file_rewritten_in_place_is_read_again() {
        let t = Tmp::new("short-rewrite");
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "A."));
        let mut c = ReadCursor::default();
        assert_eq!(read(&t, &mut c).message.unwrap().text, "A.");
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).truncate(true).open(&t.0).unwrap();
            f.write_all(claude_msg("s1", "2026-11-29T10:01:00.000Z", &"B".repeat(600)).as_bytes()).unwrap();
        }
        let m = read(&t, &mut c).message.unwrap();
        assert!(m.text.starts_with("BBBB"), "{}", m.text);
    }

    #[test]
    fn a_newer_ai_title_does_not_hide_an_unread_rename() {
        let t = Tmp::new("ai-after-rename");
        t.append(&rename("A"));
        let mut c = ReadCursor::default();
        assert_eq!(read(&t, &mut c).custom_title.as_deref(), Some("A"));
        t.append(&tools(4 * MB));
        t.append(&rename("B"));
        t.append(&tools(5 * MB));
        t.append("{\"type\":\"ai-title\",\"aiTitle\":\"Generated\",\"sessionId\":\"s1\"}\n");
        let mut held = None;
        for _ in 0..6 {
            if let Some(x) = read(&t, &mut c).custom_title {
                held = Some(x);
            }
        }
        assert_eq!(held.as_deref(), Some("B"));
        assert!(!c.behind);
    }

    #[test]
    fn a_file_that_shrank_is_read_again() {
        let t = Tmp::new("shrink");
        t.append(&tools(10 * MB));
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Before."));
        let mut c = ReadCursor::default();
        assert_eq!(read_new(&t.0, &mut c, S1, BUDGET).message.unwrap().text, "Before.");
        assert!(c.behind && c.end < 4 * MB as u64);
        // Cut at a record boundary, above where the in-order read stopped.
        let line = tool_output(128 * 1024 - 80).len() as u64;
        std::fs::OpenOptions::new().write(true).open(&t.0).unwrap().set_len(32 * line).unwrap();
        t.append(&claude_msg("s1", "2026-11-29T10:01:00.000Z", "After."));
        let got = catch_up(&t, &mut c, 4);
        assert_eq!(got.unwrap().text, "After.");
    }

    #[test]
    fn a_record_starting_at_the_fresh_window_is_read() {
        let t = Tmp::new("window-edge");
        t.append(&tool_output(128 * 1024 - tool_output(0).len()));
        let msg = claude_msg("s1", "2026-11-29T10:00:00.000Z", "At the edge.");
        t.append(&msg);
        // Pad so the message and what follows are exactly the fresh window.
        let pad = FRESH_WINDOW as usize - msg.len() - tool_output(0).len();
        t.append(&tool_output(pad));
        assert_eq!(t.len() - FRESH_WINDOW, 128 * 1024);
        let mut c = ReadCursor::default();
        let mut got = None;
        for _ in 0..8 {
            let f = read_new(&t.0, &mut c, S1, BUDGET);
            got = got.or(f.message);
            if !c.behind {
                break;
            }
        }
        assert_eq!(got.unwrap().text, "At the edge.");
    }

    fn ai_title(title: &str) -> String {
        format!("{{\"type\":\"ai-title\",\"aiTitle\":\"{title}\",\"sessionId\":\"s1\"}}\n")
    }

    #[test]
    fn a_rename_beside_a_newer_ai_title_is_taken_before_a_jump() {
        let t = Tmp::new("rename-beside-ai");
        t.append(&rename("A"));
        let mut c = ReadCursor::default();
        read(&t, &mut c);
        t.append(&tools(5 * MB));
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Latest."));
        t.append(&rename("B"));
        t.append(&ai_title("Generated"));
        let f = read(&t, &mut c);
        assert_eq!(f.message.unwrap().text, "Latest.");
        assert_eq!(f.custom_title.as_deref(), Some("B"));
        assert!(!c.behind);
    }

    #[test]
    fn an_ai_title_in_the_newest_bytes_does_not_skip_an_earlier_rename() {
        let t = Tmp::new("first-ai-only");
        t.append(&rename("Owner"));
        t.append(&tool_output(5 * MB));
        t.append(&claude_msg("s1", "2026-11-29T10:00:00.000Z", "Latest."));
        t.append(&ai_title("Generated"));
        let mut c = ReadCursor::default();
        let mut custom = None;
        for _ in 0..4 {
            if let Some(x) = read(&t, &mut c).custom_title {
                custom = Some(x);
            }
        }
        assert_eq!(custom.as_deref(), Some("Owner"));
        assert!(c.discovered && !c.behind);
    }

    #[test]
    fn only_exec_threads_are_headless() {
        assert_eq!(attended_source("exec"), Some(false));
        assert_eq!(attended_source("cli"), Some(true));
        assert_eq!(attended_source("vscode"), Some(true));
        assert_eq!(attended_source("{\"subagent\":{\"thread_spawn\":{}}}"), None);
    }

    #[test]
    fn codex_message_from_rollout() {
        let t = Tmp::new("codex");
        t.append(r#"{"timestamp":"2026-11-29T10:00:00.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Reviewing the diff against L1 and L2 now; the findings go to review.md when I'm done."}]}}
{"timestamp":"2026-11-29T10:00:02.000Z","type":"response_item","payload":{"type":"custom_tool_call","name":"exec"}}
{"timestamp":"2026-11-29T10:00:03.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}}
"#);
        let mut c = ReadCursor::default();
        let f = read_new(&t.0, &mut c, Format::Codex, BUDGET);
        let m = f.message.unwrap();
        assert!(m.text.starts_with("Reviewing the diff"), "{}", m.text);
        assert_eq!(m.at_ms, crate::outbox::time::rfc3339_to_ms("2026-11-29T10:00:00.000Z"));
        assert_eq!(f.custom_title, None);
    }

    #[test]
    fn text_passes_through_unredacted() {
        // Long branch names and hashes used to trip a secret heuristic.
        let p = "committed ee343a345e3 on codex/fix-5358-shoreline-foam-normals-2026";
        assert_eq!(prompt_preview(p), Some(p.into()));
    }


    /// `cargo test -p aoc-observer real_transcripts -- --ignored --nocapture`: today's Claude
    /// transcripts on this machine, read from nothing, then once more unchanged.
    #[test]
    #[ignore]
    fn real_transcripts() {
        let projects = home().unwrap().join(".claude").join("projects");
        let day = std::time::Duration::from_secs(24 * 3600);
        for dir in std::fs::read_dir(projects).unwrap().flatten() {
            for f in std::fs::read_dir(dir.path()).into_iter().flatten().flatten() {
                let p = f.path();
                let meta = f.metadata().unwrap();
                if p.extension().is_none_or(|e| e != "jsonl")
                    || meta.modified().unwrap().elapsed().unwrap_or(day) >= day
                {
                    continue;
                }
                let sid = p.file_stem().unwrap().to_string_lossy().to_string();
                let fmt = Format::Claude { session_id: &sid };
                let mut c = ReadCursor::default();
                let t0 = std::time::Instant::now();
                let first = read_new(&p, &mut c, fmt, BUDGET);
                let first_ms = t0.elapsed().as_millis();
                let again = read_new(&p, &mut c, fmt, BUDGET);
                println!(
                    "{:>7.1} MB | first read {:>5} KB {:>4} ms | behind {} | again {} B | {:?} | {:?}",
                    meta.len() as f64 / 1e6,
                    first.bytes_read / 1024,
                    first_ms,
                    c.behind,
                    again.bytes_read,
                    first.custom_title.or(first.ai_title).unwrap_or_default().chars().take(40).collect::<String>(),
                    first.message.map(|m| m.text.chars().take(50).collect::<String>()),
                );
            }
        }
    }
}

#[test]
fn grok_title_stays_in_the_session_folder_and_on_one_line() {
    let dir = std::env::temp_dir().join(crate::outbox::time::new_uuid_v4());
    let session = dir.join("agent-host/sessions/s");
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(session.join("meta.json"), r#"{"title":"Run\ntests","workspacePaths":["project"]}"#).unwrap();
    assert_eq!(grok_title(&dir, "s", 1024).unwrap().0, "Run tests");
    assert!(grok_title(&dir, "s", 2).is_none());
    assert!(grok_title(&dir, "../sessions/s", 1024).is_none());
    std::fs::remove_dir_all(dir).unwrap();
}
