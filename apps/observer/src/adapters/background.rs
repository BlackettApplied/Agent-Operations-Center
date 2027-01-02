//! M2 background work: what a lead agent is still running after its turn ends.
//!
//! A lead often ends its turn while agent CLIs it started (`agy -p`, `codex exec`,
//! `claude -p`, `gemini`), Claude background shells, or subagents keep working. The
//! wall would show "Turn finished" although the lead is busy. This module:
//!
//! 1. Remembers, per session, the agent process that runs its hooks (`aoc emit` records the
//!    nearest non-shell ancestor's pid and start time) and the subagents it has open.
//! 2. Every few seconds (and right after a turn ends) walks each agent process's children
//!    and counts agent CLIs, background shells (servers and watchers apart), and open
//!    subagents. Agent CLIs cut off from the tree (on Windows, an MSYS `exec` leaves the new
//!    process with a dead parent) are found by the session id in their environment.
//! 3. Sends `session.background` only when the counts or oldest starts change.
//! 4. Ends a headless session when its recorded process is gone on consecutive scans.
//!
//! Only kinds and counts leave the machine: never command lines, paths, or prompts.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aoc_protocol::wire::{
    BackgroundItem, EmptyPayload, SessionBackgroundPayload, SessionContextPayload,
    SessionEndedPayload, WireEvent,
};
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, UpdateKind};

use super::emit::{now_epoch_ms, AllowlistedHookFields};
use super::store::{self, EnqueueMeta, InboxRow};
use crate::outbox::time::ms_to_rfc3339_utc;

/// `adapter_state.provider` prefix for background bookkeeping rows.
const BG_PREFIX: &str = "bg:";
/// Regular scan cadence, start to start.
const SCAN_INTERVAL: Duration = Duration::from_secs(5);
/// A scan is followed by a rest this many times as long as it took, so a machine that is too
/// busy to scan quickly is scanned less often instead of back to back.
const REST_FACTOR: u32 = 10;
/// The longest such rest.
const MAX_REST: Duration = Duration::from_secs(60);
/// Subagents without a stop event are dropped after this long.
const SUBAGENT_EXPIRY_MS: i64 = 6 * 60 * 60 * 1000;
/// Entries with no agent process and nothing open are dropped after this long.
const IDLE_ENTRY_EXPIRY_MS: i64 = 24 * 60 * 60 * 1000;
/// How far down the process tree to look.
const MAX_DEPTH: usize = 12;
/// Processes per orphan (itself first, then descendants) checked for a session id.
const ORPHAN_ENV_NODES: usize = 8;
/// Upper bound on processes inspected per session per scan.
const MAX_NODES: usize = 4000;

/// Set when a turn ends, so the next daemon tick scans at once, even during a rest: that scan
/// is what tells "Your move" from "waiting on a build".
static TURN_ENDED: AtomicBool = AtomicBool::new(false);
/// Set when another hook arrives that likely changes background state (subagent stop, new
/// prompt), so the next daemon tick scans without waiting for the interval, unless it is resting
/// after a slow scan: agents send these often enough to keep a busy machine scanning nonstop.
static SCAN_SOON: AtomicBool = AtomicBool::new(false);

/// Agent CLIs we count when a lead starts them. Matched against the process name and argv[0]
/// (lower case, `.exe` stripped).
const AGENT_BINS: &[&str] = &[
    "agy",
    "codex",
    "grok",
    "claude",
    "gemini",
    "cursor-agent",
    "aider",
    "opencode",
    "amp",
    "qwen",
    "goose",
    "droid",
    "crush",
    "copilot",
];

/// Script hosts that may run an agent CLI as a script (`node .../codex.js`).
const INTERPRETERS: &[&str] = &["node", "bun", "deno", "python", "python3", "uv", "uvx", "npx"];

/// Processes between `aoc emit` and the agent that are not the agent itself.
const WRAPPERS: &[&str] = &[
    "aoc", "sh", "bash", "zsh", "dash", "fish", "ksh", "tcsh", "csh", "cmd", "powershell",
    "pwsh", "conhost", "env", "nohup", "timeout", "nice", "sudo", "winpty", "time",
];

/// Shells (Claude runs its Bash tool through one of these).
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "fish", "ksh", "cmd", "powershell", "pwsh",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct BgState {
    #[serde(default)]
    root_pid: Option<u32>,
    #[serde(default)]
    root_start: Option<u64>,
    #[serde(default)]
    last_event_ms: i64,
    /// Open subagents: agent_id -> started (epoch ms).
    #[serde(default)]
    subagents: BTreeMap<String, i64>,
    /// Last report sent to the server.
    #[serde(default)]
    reported: Vec<BackgroundItem>,
    /// Claude's own inventory from the last `Stop` (`background_tasks`): task id -> kind.
    #[serde(default)]
    inventory: Option<Inventory>,
    /// Session context (`session.context`): latest prompt and last reply, one line each.
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    last_message: Option<String>,
    /// When the agent wrote `last_message` (epoch ms).
    #[serde(default)]
    last_message_at: Option<i64>,
    /// Local-only: Claude transcript, read for the title and the latest message.
    #[serde(default)]
    transcript_path: Option<String>,
    #[serde(default)]
    title: Option<String>,
    /// `title` is the owner's rename (`custom-title`), which Claude's own titles never replace.
    #[serde(default)]
    title_custom: bool,
    /// How far the transcript / rollout has been read.
    #[serde(default)]
    cursor: Option<super::context::ReadCursor>,
    /// Last `session.context` sent: (title, prompt, last message), and the message's time.
    #[serde(default)]
    context_sent: Option<(Option<String>, Option<String>, Option<String>)>,
    #[serde(default)]
    context_sent_at: Option<i64>,
    /// Owner of the repository it works in, and the one last sent. A session from before this
    /// was kept has neither, so its next hook sends it.
    #[serde(default)]
    org: Option<String>,
    #[serde(default)]
    org_sent: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Inventory {
    at_ms: i64,
    tasks: BTreeMap<String, String>,
}

/// Kinds the process walk sees on a live root. A Stop alone can't keep these
/// alive, but can corroborate a still-live shell after its marker disappears.
fn walk_visible(kind: &str) -> bool {
    matches!(kind, "shell" | "server") || AGENT_BINS.contains(&kind)
}

/// Hook events where `aoc emit` looks up its agent process. Kept off the per-tool events so
/// the hot path stays cheap.
pub fn wants_agent_pid(event: &str) -> bool {
    matches!(
        event,
        "SessionStart"
            | "SessionEnd"
            | "UserPromptSubmit"
            | "Stop"
            | "Interrupt"
            | "StopCancelled"
            | "StopFailure"
            | "SubagentStart"
            | "SubagentStop"
            | "PermissionRequest"
    )
}

fn base_name(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower).to_string();
    match base.strip_suffix(".exe") {
        Some(s) => s.to_string(),
        None => base,
    }
}

fn proc_name(p: &Process) -> String {
    base_name(&p.name().to_string_lossy())
}

/// Find the agent process that ran this hook: the nearest ancestor that is not a shell or
/// wrapper. Returns `(pid, start_time_secs)`.
pub fn find_agent_root() -> Option<(u32, u64)> {
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, false, ProcessRefreshKind::nothing());
    let mut cur = Pid::from_u32(std::process::id());
    let mut visited = HashSet::new();
    for _ in 0..MAX_DEPTH {
        let parent = sys.process(cur)?.parent()?;
        if !visited.insert(parent) {
            return None;
        }
        let p = sys.process(parent)?;
        let name = proc_name(p);
        if !WRAPPERS.contains(&name.as_str()) {
            return Some((parent.as_u32(), p.start_time()));
        }
        cur = parent;
    }
    None
}

/// One variable from the environment a process (pid, start time) was started with. Only the value
/// asked for is kept.
pub(super) fn started_with((pid, start): (u32, u64), name: &str) -> Option<String> {
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        false,
        ProcessRefreshKind::nothing().with_environ(UpdateKind::Always),
    );
    let p = sys.process(pid).filter(|p| p.start_time() == start)?;
    env_value(p.environ(), name).map(str::to_string)
}

fn bg_key(provider: &str) -> String {
    format!("{BG_PREFIX}{provider}")
}

fn load_state(conn: &Connection, provider: &str, session_id: &str) -> Option<BgState> {
    store::adapter_state_get(conn, &bg_key(provider), session_id)
        .ok()
        .flatten()
        .and_then(|j| serde_json::from_str(&j).ok())
}

fn save_state(conn: &Connection, provider: &str, session_id: &str, st: &BgState) -> Result<(), String> {
    let json = serde_json::to_string(st).map_err(|e| format!("serialize bg state: {e}"))?;
    store::adapter_state_put(conn, &bg_key(provider), session_id, &json)
}

fn delete_state(conn: &Connection, provider: &str, session_id: &str) -> Result<(), String> {
    conn.execute(
        "DELETE FROM adapter_state WHERE provider = ?1 AND session_id = ?2",
        params![bg_key(provider), session_id],
    )
    .map_err(|e| format!("delete bg state: {e}"))?;
    Ok(())
}

/// Bytes one context refresh may read (the next refresh carries on from there).
const REFRESH_BYTES: u64 = 4 * 1024 * 1024;
/// Bytes all refreshes in one scanner pass may read together.
const PASS_BYTES: u64 = 12 * 1024 * 1024;
/// A refresh starts only with at least this much of the pass budget left.
const REFRESH_MIN_BYTES: u64 = 2 * super::context::MIN_SCAN;
/// At SessionEnd, reads that may catch up before the state is dropped.
const END_REFRESHES: usize = 4;
/// Sessions refreshed per scanner pass, most overdue first; the rest wait for the next pass.
const REFRESHES_PER_PASS: usize = 8;

/// Read what the agent wrote since the last look: its title, and its latest message when that
/// is newer than the one held (a `Stop` reply is not replaced by an older transcript line).
/// Returns the bytes read.
fn refresh_context(provider: &str, session_id: &str, st: &mut BgState, budget: u64) -> u64 {
    use super::context::{read_new, Format, ReadCursor};
    let (path, format, db_title) = match provider {
        "claude_code" => {
            if st.transcript_path.is_none() {
                // Sessions seen before their first hook (adopted, or running when the
                // observer was upgraded): find the transcript by session id.
                st.transcript_path = super::context::find_claude_transcript(session_id)
                    .map(|p| p.to_string_lossy().to_string());
            }
            let Some(p) = st.transcript_path.clone() else { return 0 };
            (std::path::PathBuf::from(p), Format::Claude { session_id }, None)
        }
        "grok" => {
            let Some(home) = crate::core::platform::grok_home() else { return 0 };
            if let Some((title, bytes)) = super::context::grok_title(&home, session_id, budget) {
                st.title = Some(title);
                return bytes;
            }
            return 0;
        }
        "codex" => match super::context::codex_thread(session_id) {
            Some((title, Some(rollout))) => (rollout, Format::Codex, title),
            Some((title, None)) => {
                if title.is_some() {
                    st.title = title;
                }
                return 0;
            }
            None => return 0,
        },
        _ => return 0,
    };
    let cursor = st.cursor.get_or_insert_with(ReadCursor::default);
    let found = read_new(&path, cursor, format, budget);
    if let Some(t) = found.custom_title {
        st.title = Some(t);
        st.title_custom = true;
    } else if let Some(t) = found.ai_title.filter(|_| !st.title_custom) {
        st.title = Some(t);
    }
    if db_title.is_some() {
        st.title = db_title;
    }
    if let Some(m) = found.message {
        merge_message(st, m.text, m.at_ms);
    }
    found.bytes_read
}

/// One rule for every source (transcript, `Stop`): a message replaces the held one only when
/// it is not known to be older. Known times beat unknown ones; the same text only fills in a
/// missing time or advances a repeat ("Done." on the next turn).
fn merge_message(st: &mut BgState, text: String, at_ms: Option<i64>) {
    let same = st.last_message.as_deref() == Some(text.as_str());
    let take = match (at_ms, st.last_message_at) {
        (Some(new), Some(held)) => new > held,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => !same,
    };
    if take {
        st.last_message = Some(text);
        st.last_message_at = at_ms;
    }
}

/// Inbox provider tag for queued `session.context` rows.
pub const CONTEXT_PROVIDER_TAG: &str = "context";

#[derive(Debug, Serialize, Deserialize)]
struct ContextInboxFields {
    provider: String,
    session_id: String,
    title: Option<String>,
    prompt: Option<String>,
    last_message: Option<String>,
    last_message_at: Option<String>,
    #[serde(default)]
    org: Option<String>,
}

/// Normalize a queued context row into the `session.context` wire event.
pub fn normalize_context(conn: &Connection, row: &InboxRow) -> Result<usize, String> {
    let Ok(f) = serde_json::from_str::<ContextInboxFields>(&row.record.fields_json) else {
        return Ok(0); // malformed: drop it rather than wedge the inbox
    };
    store::outbox_enqueue(
        conn,
        WireEvent::SessionContext(SessionContextPayload {
            title: f.title,
            prompt: f.prompt,
            last_message: f.last_message,
            last_message_at: f.last_message_at,
            org: f.org,
        }),
        EnqueueMeta {
            source_kind: "observer".to_string(),
            provider: Some(f.provider),
            provider_version: None,
            session_id: Some(f.session_id),
            turn_id: None,
            occurred_at_ms: row.record.received_at_ms,
        },
    )?;
    Ok(1)
}

/// Queue `session.context` when title, prompt, last reply or organization changed. Returns whether it queued.
fn send_context(conn: &Connection, provider: &str, session_id: &str, st: &mut BgState, now_ms: i64) -> Result<bool, String> {
    let ctx = (st.title.clone(), st.prompt.clone(), st.last_message.clone());
    let at = st.last_message_at.filter(|_| ctx.2.is_some());
    let empty = ctx.0.is_none() && ctx.1.is_none() && ctx.2.is_none();
    let known = empty || (st.context_sent.as_ref() == Some(&ctx) && st.context_sent_at == at);
    if known && st.org == st.org_sent {
        return Ok(false);
    }
    // Through the inbox, not straight to the outbox: inbox rows are normalized in order, so
    // the context lands behind this session's start (an adoption's synthetic one included)
    // and behind the hook that triggered it (a SessionEnd being processed right now).
    let fields = ContextInboxFields {
        provider: provider.to_string(),
        session_id: session_id.to_string(),
        title: ctx.0.clone(),
        prompt: ctx.1.clone(),
        last_message: ctx.2.clone(),
        last_message_at: at.map(crate::outbox::time::ms_to_rfc3339_utc),
        org: st.org.clone(),
    };
    let json = serde_json::to_string(&fields).map_err(|e| format!("serialize context: {e}"))?;
    conn.execute(
        "INSERT INTO hook_inbox (received_at, provider, event, fields_json, corr_hash) VALUES (?1, ?2, 'session.context', ?3, NULL)",
        params![now_ms.to_string(), CONTEXT_PROVIDER_TAG, json],
    )
    .map_err(|e| format!("queue session context: {e}"))?;
    st.context_sent = Some(ctx);
    st.context_sent_at = at;
    st.org_sent = st.org.clone();
    Ok(true)
}

/// Inbox hook: keep the per-session agent process and open subagents up to date.
pub fn observe_row(conn: &Connection, row: &InboxRow) -> Result<(), String> {
    let provider = match row.record.provider.as_str() {
        "claude_code" | "claude" => "claude_code",
        "codex" => "codex",
        "grok" => "grok",
        _ => return Ok(()),
    };
    let fields: AllowlistedHookFields =
        serde_json::from_str(&row.record.fields_json).unwrap_or_default();
    let Some(session_id) = fields.session_id.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let event = row.record.event.as_str();
    let at_ms = row.record.received_at_ms;

    if event == "SessionEnd" {
        // Headless runs end right after their last Stop: send what they were about first.
        if let Some(mut st) = load_state(conn, provider, session_id) {
            // Finish reading (within a few reads) before the state is dropped.
            for _ in 0..END_REFRESHES {
                refresh_context(provider, session_id, &mut st, REFRESH_BYTES);
                if st.cursor.as_ref().is_none_or(|c| !c.behind) {
                    break;
                }
            }
            send_context(conn, provider, session_id, &mut st, at_ms)?;
        }
        return delete_state(conn, provider, session_id);
    }

    let existing = load_state(conn, provider, session_id);
    let mut st = existing.clone().unwrap_or_default();
    // A Codex run whose first hooks were lost never names its process, but its title and messages
    // can still be read.
    let mut changed = existing.is_none() && (fields.agent_pid.is_some()
            || (provider == "codex" && super::codex::running(conn, session_id)));

    let mut new_process = false;
    let process = fields.agent_pid.zip(fields.agent_pid_start);
    // Keep a known real start time if a hook/announcement for the same pid arrives with start 0
    // (unreadable on Windows). A later real reading still replaces a recorded 0.
    let downgrade_to_unknown = matches!(
        (st.root_pid.zip(st.root_start), process),
        (Some((rp, rs)), Some((p, 0))) if rp == p && rs > 0
    );
    if !downgrade_to_unknown
        && (process.is_some() || event == "SessionStart")
        && st.root_pid.zip(st.root_start) != process
    {
        new_process = st.root_pid.is_some()
            && !matches!(
                (st.root_pid, st.root_start, process),
                (Some(rp), Some(0), Some((p, _))) if rp == p
            );
        st.root_pid = process.map(|(pid, _)| pid);
        st.root_start = process.map(|(_, start)| start);
        changed = true;
    }

    match event {
        // Subagents live inside the agent process: a SessionStart from the same process
        // (compaction, /clear) keeps them; a new process does not.
        "SessionStart" if new_process => {
            if !st.subagents.is_empty() {
                st.subagents.clear();
                changed = true;
            }
        }
        "SubagentStart" => {
            if let Some(id) = fields.agent_id.as_deref().filter(|s| !s.is_empty()) {
                st.subagents.entry(id.to_string()).or_insert(at_ms);
                changed = true;
            }
        }
        "SubagentStop" => {
            if let Some(id) = fields.agent_id.as_deref() {
                if provider == "grok" {
                    if let Some(inv) = st.inventory.as_mut() {
                        changed |= inv.tasks.remove(id).is_some();
                    }
                }
                if st.subagents.remove(id).is_some() {
                    changed = true;
                }
            }
        }
        _ => {}
    }
    if new_process && st.inventory.take().is_some() {
        changed = true;
    }
    if let Some(tasks) = &fields.background_tasks {
        let inv = Inventory { at_ms, tasks: tasks.iter().cloned().collect() };
        if st.inventory.as_ref().map(|i| &i.tasks) != Some(&inv.tasks) {
            changed = true;
        }
        st.inventory = Some(inv);
    }
    // A `Stop` reply is the latest message as of this hook, unless the transcript already
    // showed a newer one.
    if let Some(m) = fields.last_message.clone() {
        let before = (st.last_message.clone(), st.last_message_at);
        merge_message(&mut st, m, Some(at_ms));
        if (st.last_message.clone(), st.last_message_at) != before {
            changed = true;
        }
    }
    for (slot, value) in [
        (&mut st.prompt, &fields.prompt_preview),
        (&mut st.transcript_path, &fields.transcript_path),
    ] {
        if value.is_some() && slot != value {
            *slot = value.clone();
            changed = true;
        }
    }
    // The first one stays: an agent that steps into another repository is still at the same work.
    if fields.org.is_some()
        && st.org != fields.org
        && (st.org.is_none() || event == "SessionStart")
    {
        st.org = fields.org.clone();
        changed |= existing.is_some(); // not a reason to start keeping state
    }
    if !fields.finished_task_ids.is_empty() {
        if let Some(inv) = st.inventory.as_mut() {
            for id in &fields.finished_task_ids {
                if inv.tasks.remove(id).is_some() {
                    changed = true;
                }
            }
        }
    }

    match event {
        "Stop" | "StopFailure" | "StopCancelled" => TURN_ENDED.store(true, Ordering::Release),
        "SubagentStop" | "SessionStart" | "UserPromptSubmit" => SCAN_SOON.store(true, Ordering::Release),
        _ => {}
    }

    // Only touch the DB when something changed, or once a minute for the activity stamp.
    if existing.is_none() && !changed {
        return Ok(());
    }
    if at_ms - st.last_event_ms >= 60_000 {
        st.last_event_ms = at_ms;
        changed = true;
    }
    if changed {
        save_state(conn, provider, session_id, &st)?;
    }
    Ok(())
}

/// The stdin wrapper reads one frame and ends with a single eval. Once that
/// command starts, a gap between children cannot mean the shell is idle again.
/// Keep the earliest evidence in memory for this process identity. Servers
/// and agents are classified anew on each walk.
#[derive(Default)]
struct RunningShells {
    since: HashMap<(Pid, u64), u64>,
}

impl RunningShells {
    fn retain_live(&mut self, start_of: impl Fn(Pid) -> Option<u64>) {
        self.since.retain(|&(pid, start), _| start_of(pid) == Some(start));
    }

    fn confirm(&mut self, pid: Pid, start: u64, since: u64) -> u64 {
        if start == 0 {
            return since; // No safe way to recognize this PID on the next scan.
        }
        let since = if since == 0 { now_epoch_ms() as u64 / 1000 } else { since };
        let since = since.max(start);
        let earliest = self.since.entry((pid, start)).or_insert(since);
        *earliest = (*earliest).min(since);
        *earliest
    }
}

/// Per-kind tally while walking a process tree.
#[derive(Default)]
struct Tally {
    /// kind -> (count, oldest start secs)
    kinds: BTreeMap<String, (u32, u64)>,
    /// Every counted process, for attribution on shared roots.
    found: Vec<(String, u64, Pid)>,
    /// Live wrappers with a missing marker and no visible payload. Only a Stop from
    /// the same (unshared) root can corroborate them.
    unconfirmed_shells: Vec<(u64, Pid)>,
    visited: usize,
}

impl Tally {
    fn add_proc(&mut self, kind: &str, start_secs: u64, pid: Pid) {
        self.add(kind, start_secs);
        self.found.push((kind.to_string(), start_secs, pid));
    }

    fn add(&mut self, kind: &str, start_secs: u64) {
        let e = self.kinds.entry(kind.to_string()).or_insert((0, u64::MAX));
        e.0 += 1;
        if start_secs > 0 && start_secs < e.1 {
            e.1 = start_secs;
        }
    }

    /// Raise a kind's count to at least `n` (merging two views of the same work).
    fn at_least(&mut self, kind: &str, n: u32) {
        let e = self.kinds.entry(kind.to_string()).or_insert((0, u64::MAX));
        e.0 = e.0.max(n);
    }

    fn agents(&self) -> u32 {
        self.kinds
            .iter()
            .filter(|(k, _)| AGENT_BINS.contains(&k.as_str()))
            .map(|(_, v)| v.0)
            .sum()
    }

    fn add_shell(
        &mut self,
        pid: Pid,
        start: u64,
        state: ShellState,
        work: ShellWork,
        running: &mut RunningShells,
    ) {
        let evidence = match state {
            ShellState::Running(0) => Some(work.oldest.unwrap_or(0)),
            ShellState::Running(since) => Some(since),
            ShellState::Waiting => {
                running.since.remove(&(pid, start));
                return;
            }
            ShellState::Missing | ShellState::Unknown => work.oldest,
        };
        let since = if let Some(since) = evidence {
            running.confirm(pid, start, since)
        } else if let Some(&since) = running.since.get(&(pid, start)) {
            since
        } else {
            if state == ShellState::Missing && start > 0 {
                self.unconfirmed_shells.push((start, pid));
            }
            return;
        };
        if work.agent {
            return; // Record the launch even if the agent was our first sight of it.
        }
        let kind = if work.long_lived { "server" } else { "shell" };
        self.add_proc(kind, since, pid);
    }

    fn corroborate_shells(&mut self, listed: u32, at_ms: i64) {
        // MSYS exec can sever the link even for a simple sleep. The wrapper must
        // already have existed when Stop listed the task.
        let visible = self.kinds.get("shell").map_or(0, |v| v.0);
        let stop = at_ms.max(0) as u64 / 1000;
        if listed <= visible {
            return;
        }
        // Stop has no PIDs. Prefer the oldest eligible wrappers consistently.
        self.unconfirmed_shells.sort_unstable_by(|a, b| b.cmp(a));
        for _ in visible..listed {
            let Some(&(start, pid)) = self.unconfirmed_shells.last() else { break };
            if start > stop {
                break;
            }
            self.unconfirmed_shells.pop();
            // This estimate lasts one scan. Only observed execution enters the cache.
            self.add_proc("shell", stop, pid);
        }
    }
}

/// Classify a process as an agent CLI. Returns the kind (`agy`, `codex`, ...).
fn agent_kind(p: &Process) -> Option<String> {
    let argv: Vec<String> = p.cmd().iter().map(|a| a.to_string_lossy().to_string()).collect();
    agent_kind_argv(&proc_name(p), &argv)
}

/// `agent_kind` on a process name and argv (also used for commands from hook payloads).
fn agent_kind_argv(name: &str, argv: &[String]) -> Option<String> {
    let name = name.to_string();
    let argv0 = argv.first().map(|a| base_name(a)).unwrap_or_default();

    let mut kind: Option<String> = None;
    let mut sub_index = 1usize;
    // argv[0] wins when readable: Claude Code re-runs its own binary as `ugrep`/`rg`, and
    // versioned installs are named after the version while argv[0] stays `claude`. The
    // process name is the fallback when the command line can't be read.
    let primary = if argv0.is_empty() { &name } else { &argv0 };
    if AGENT_BINS.contains(&primary.as_str()) {
        kind = Some(primary.clone());
    }
    if kind.is_none() && (INTERPRETERS.contains(&name.as_str()) || INTERPRETERS.contains(&argv0.as_str())) {
        for (i, arg) in argv.iter().enumerate().skip(1).take(4) {
            let lower = arg.to_ascii_lowercase();
            let found = if lower.contains("@openai/codex") {
                Some("codex".to_string())
            } else if lower.contains("@anthropic-ai/claude-code") {
                Some("claude".to_string())
            } else if lower.contains("@google/gemini-cli") {
                Some("gemini".to_string())
            } else {
                let b = base_name(&lower);
                let stem = b
                    .trim_end_matches(".js")
                    .trim_end_matches(".mjs")
                    .trim_end_matches(".cjs")
                    .trim_end_matches(".py")
                    .to_string();
                ((stem != "grok" || (i == 1 && !arg.starts_with('-'))) && AGENT_BINS.contains(&stem.as_str()))
                    .then_some(stem)
            };
            if found.is_some() {
                kind = found;
                sub_index = i + 1;
                break;
            }
        }
    }
    let kind = kind?;
    if kind == "grok" && matches!(
        argv.get(sub_index).map(String::as_str),
        Some("host-server" | "usage" | "login" | "whoami" | "help" | "--version")
    ) {
        return None;
    }

    // Long-lived helpers are not background work: Electron helper processes, MCP servers,
    // and app servers.
    if argv.iter().any(|a| a.starts_with("--type=") || a == "--hub") {
        return None; // Electron helpers, agy's long-lived hub server
    }
    let sub = argv
        .iter()
        .skip(sub_index)
        .find(|a| !a.starts_with('-'))
        .map(|a| a.to_ascii_lowercase());
    if matches!(sub.as_deref(), Some("mcp" | "mcp-server" | "app-server")) {
        return None;
    }
    Some(kind)
}

/// Long-running background scanner owned by the daemon loop.
pub struct BackgroundScanner {
    sys: System,
    running_shells: RunningShells,
    /// When the next regular scan is due (`None` before the first).
    next_scan: Option<Instant>,
    /// The last scan was slow, so the wait for the next one is longer than the usual interval.
    resting: bool,
    last_adopt: Option<Instant>,
    /// When each session's title was last looked up.
    title_checked: HashMap<(String, String), Instant>,
    /// Processes absent on the previous scan, keyed by provider and session.
    missing_roots: HashMap<(String, String), (u32, u64)>,
}

/// How often a session's title is looked up (Claude retitles as the work changes).
const TITLE_INTERVAL: Duration = Duration::from_secs(30);

/// How often to look for running Claude sessions that no hook has reported yet.
const ADOPT_INTERVAL: Duration = Duration::from_secs(30);

/// Claude Code writes `~/.claude/sessions/<pid>.json` (`pid`, `sessionId`, `updatedAt`) for
/// each running session. Sessions that started before this observer (or whose turn has not
/// ended since) are adopted from there so a lead already waiting on agents shows as busy.
/// Hook-recorded processes always win.
fn adopt_claude_sessions(conn: &Connection, sys: &mut System) -> Result<(), String> {
    let Some(home) = std::env::var_os("USERPROFILE")
        .filter(|_| cfg!(windows))
        .or_else(|| std::env::var_os("HOME"))
    else {
        return Ok(());
    };
    let dir = std::path::Path::new(&home).join(".claude").join("sessions");
    adopt_claude_sessions_in(conn, sys, &dir)
}

fn adopt_claude_sessions_in(
    conn: &Connection,
    sys: &mut System,
    dir: &std::path::Path,
) -> Result<(), String> {
    let Ok(read) = std::fs::read_dir(dir) else { return Ok(()) };
    for entry in read.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let (Some(pid), Some(session_id)) = (
            v.get("pid").and_then(|p| p.as_u64()),
            v.get("sessionId").and_then(|s| s.as_str()),
        ) else {
            continue;
        };
        if session_id.is_empty() || pid > u32::MAX as u64 {
            continue;
        }
        let updated = v.get("updatedAt").and_then(|u| u.as_i64()).unwrap_or(0);
        if now_epoch_ms() - updated > IDLE_ENTRY_EXPIRY_MS {
            continue; // quiet for a day: left to hooks
        }
        let ppid = Pid::from_u32(pid as u32);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[ppid]),
            false,
            ProcessRefreshKind::nothing().with_cmd(UpdateKind::OnlyIfNotSet),
        );
        let Some(p) = sys.process(ppid) else { continue };
        if WRAPPERS.contains(&proc_name(p).as_str()) {
            continue; // stale file, pid reused
        }
        // `claude -p` and Agent SDK runs register too (with `kind: "interactive"` and
        // `entrypoint: "sdk-cli"` / `"sdk-ts"` / `"sdk-py"`, or with their parent's entrypoint).
        // Those are non-interactive runs, often with hooks turned off, and on Windows elevated
        // processes have unreadable command lines so `is_print_mode` alone cannot catch them.
        // Hooks still announce them normally.
        let is_sdk = v
            .get("entrypoint")
            .and_then(|e| e.as_str())
            .is_some_and(|e| e.starts_with("sdk-"));
        if is_sdk || is_print_mode(p) {
            continue;
        }
        let mut st = load_state(conn, "claude_code", session_id).unwrap_or_default();
        let pid_u32 = pid as u32;
        // Never record 0 as a root start from the registry path when a real one is already known.
        let known_start = (st.root_pid == Some(pid_u32))
            .then_some(st.root_start)
            .flatten()
            .filter(|&s| s > 0);
        let pid_start = match p.start_time() {
            0 => known_start.unwrap_or(0),
            s => s,
        };
        // Announce before keeping any state: a session's context is only ever queued behind
        // its start, so there must be no state (and no context) if the start never got queued.
        if !announced(conn, "claude_code", session_id) {
            announce_registry_session(conn, &v, session_id, pid_u32, pid_start)?;
        }
        if st.root_pid.is_none()
            || (st.root_pid == Some(pid_u32) && st.root_start == Some(0) && pid_start > 0)
        {
            st.root_pid = Some(pid_u32);
            st.root_start = Some(pid_start);
            if st.last_event_ms == 0 {
                st.last_event_ms = updated;
            }
            save_state(conn, "claude_code", session_id, &st)?;
        }
    }
    Ok(())
}

/// A Claude process started with `-p` / `--print` (a one-shot, non-interactive call).
fn is_print_mode(p: &Process) -> bool {
    p.cmd().iter().any(|a| {
        let a = a.to_string_lossy();
        a == "-p" || a == "--print"
    })
}

/// Finish a confirmed process exit and retire its background entry atomically. Pending hooks
/// for this session go first: a Stop can already have ended it, or a SessionStart changed its root.
fn finish_process_exit(
    conn: &Connection,
    entry: &Entry,
    process: (u32, u64),
    now_ms: i64,
) -> Result<(), String> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| format!("begin process exit: {e}"))?;
    let pending: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM hook_inbox
              WHERE (provider = ?1 OR (?1 = 'claude_code' AND provider = 'claude'))
                AND CASE WHEN json_valid(fields_json) THEN json_extract(fields_json, '$.session_id') END = ?2)",
            params![entry.provider, entry.session_id],
            |row| row.get(0),
        )
        .map_err(|e| format!("check pending hooks for process exit: {e}"))?;
    if pending {
        return Ok(());
    }
    let meta = EnqueueMeta {
        source_kind: "observer".into(),
        provider: Some(entry.provider.clone()),
        provider_version: None,
        session_id: Some(entry.session_id.clone()),
        turn_id: None,
        occurred_at_ms: now_ms,
    };
    match entry.provider.as_str() {
        "codex" => {
            super::codex::end_if_headless(&tx, &entry.session_id, process, meta)?;
        }
        "claude_code" | "grok" => {
            // Headless runs end with `process_gone`. Any other Claude session whose process is
            // gone never ended either (killed, crashed, terminal closed): it gets the synthetic
            // SessionEnd it always has, so it doesn't stay Working on the wall.
            if !super::claude::end_if_headless(&tx, &entry.session_id, process, meta)? {
                end_exited_session(&tx, &entry.provider, &entry.session_id, now_ms)?;
            }
        }
        _ => {}
    }
    delete_state(&tx, &entry.provider, &entry.session_id)?;
    tx.commit().map_err(|e| format!("commit process exit: {e}"))
}

/// Queue a synthetic `SessionEnd` for a Claude session whose process exited without one.
fn end_exited_session(conn: &Connection, provider: &str, session_id: &str, now_ms: i64) -> Result<(), String> {
    if !announced(conn, provider, session_id) {
        return Ok(());
    }
    let fields = AllowlistedHookFields {
        session_id: Some(session_id.to_string()),
        hook_event_name: Some("SessionEnd".into()),
        reason: Some("process_exited".into()),
        ..Default::default()
    };
    insert_inbox(conn, provider, "SessionEnd", &fields, now_ms)?;
    tracing::info!(session_id, provider, "agent process exited without SessionEnd; ending the session");
    Ok(())
}

/// Whether a live process's `start_time()` matches a recorded root start.
///
/// sysinfo derives start times from boot time, which it re-reads on each refresh, so a 2 s
/// tolerance applies. On Windows, a non-elevated observer cannot `OpenProcess` an elevated
/// agent (e.g. launched over OpenSSH as an admin), so sysinfo lists the process with
/// `start_time() == 0`; an unreadable live start counts as matching until the pid disappears
/// from the process list. A readable live start never matches a recorded 0: that is a pid
/// the observer could not read before and can now, so most likely another process.
fn start_matches(actual: u64, recorded: u64) -> bool {
    actual == 0 || actual.abs_diff(recorded) <= 2
}

/// The same process: same pid, and start times within 2 s. sysinfo derives a start time from
/// the boot time, which it re-reads on each refresh, so the same process can read a second off.
pub(super) fn same_process(a: (u32, u64), b: (u32, u64)) -> bool {
    a.0 == b.0 && a.1.abs_diff(b.1) <= 2
}

pub(super) fn enqueue_process_end(
    conn: &Connection,
    mut meta: EnqueueMeta,
    turn_id: Option<String>,
) -> Result<(), String> {
    if turn_id.is_some() {
        meta.turn_id = turn_id;
        store::outbox_enqueue(conn, WireEvent::TurnInterrupted(EmptyPayload {}), meta.clone())?;
        meta.turn_id = None;
    }
    store::outbox_enqueue(
        conn,
        WireEvent::SessionEnded(SessionEndedPayload { reason: "process_gone".into() }),
        meta,
    )?;
    Ok(())
}

/// Whether the Claude adapter has already announced this session (sent `session.started`).
fn announced(conn: &Connection, provider: &str, session_id: &str) -> bool {
    store::adapter_state_get(conn, provider, session_id)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get("announced").and_then(|a| a.as_bool()))
        .unwrap_or(false)
}

/// Queue a synthetic `SessionStart` (and `UserPromptSubmit` when Claude says the session is
/// busy) for a session found in `~/.claude/sessions`, as if its hooks had fired.
/// A session no hook has reported yet is announced from the registry, so it shows on the wall
/// now rather than at its next hook (which may be an hour away while it waits on background
/// agents).
fn announce_registry_session(
    conn: &Connection,
    v: &serde_json::Value,
    session_id: &str,
    pid: u32,
    pid_start: u64,
) -> Result<(), String> {
    let cwd = v.get("cwd").and_then(|c| c.as_str());
    let git = super::git_info::derive_git_info(cwd);
    let entrypoint = v.get("entrypoint").and_then(|e| e.as_str()).unwrap_or("");
    let host_app = if entrypoint.contains("vscode") {
        "vscode"
    } else if entrypoint.contains("desktop") {
        "desktop"
    } else if entrypoint == "cli" {
        "cli"
    } else {
        "unknown"
    };
    let attended = match v.get("kind").and_then(|k| k.as_str()) {
        Some("interactive") => Some(true),
        Some("headless") => Some(false),
        _ => None,
    };
    let busy = v.get("status").and_then(|s| s.as_str()) == Some("busy");
    let now = now_epoch_ms();

    let mut fields = AllowlistedHookFields {
        session_id: Some(session_id.to_string()),
        hook_event_name: Some("SessionStart".into()),
        source: Some("observed".into()),
        project: Some(git.project),
        branch: git.branch,
        org: cwd.and_then(|cwd| super::git_info::derive_org(cwd, true)),
        host_app: Some(host_app.into()),
        attended,
        agent_pid: Some(pid),
        agent_pid_start: Some(pid_start),
        ..Default::default()
    };
    insert_inbox(conn, "claude_code", "SessionStart", &fields, now)?;
    if busy {
        fields.hook_event_name = Some("UserPromptSubmit".into());
        fields.source = None;
        insert_inbox(conn, "claude_code", "UserPromptSubmit", &fields, now)?;
    }
    tracing::info!(session_id, project = ?fields.project, busy, "announced a running Claude session from its registry file");
    Ok(())
}

fn insert_inbox(conn: &Connection, provider: &str, event: &str, fields: &AllowlistedHookFields, now_ms: i64) -> Result<(), String> {
    let json = serde_json::to_string(fields).map_err(|e| format!("serialize fields: {e}"))?;
    conn.execute(
        "INSERT INTO hook_inbox (received_at, provider, event, fields_json, corr_hash) VALUES (?1, ?2, ?3, ?4, NULL)",
        params![now_ms.to_string(), provider, event, json],
    )
    .map_err(|e| format!("insert synthetic {event}: {e}"))?;
    Ok(())
}

impl Default for BackgroundScanner {
    fn default() -> Self {
        Self::new()
    }
}

struct Entry {
    provider: String,
    session_id: String,
    state: BgState,
}

/// Time from the start of a scan that took `took` to the start of the next regular one. A failed
/// scan is retried after the usual interval: what it was meant to report is still missing.
fn until_next_scan(took: Duration, succeeded: bool) -> Duration {
    let longest = if succeeded { MAX_REST } else { SCAN_INTERVAL };
    let rest = took.saturating_mul(REST_FACTOR).min(longest);
    took.saturating_add(rest).max(SCAN_INTERVAL)
}

impl BackgroundScanner {
    pub fn new() -> Self {
        Self {
            sys: System::new(),
            running_shells: RunningShells::default(),
            next_scan: None,
            resting: false,
            last_adopt: None,
            title_checked: HashMap::new(),
            missing_roots: HashMap::new(),
        }
    }

    /// Called every daemon fast tick; scans when due or when a hook asked for it.
    pub fn tick(&mut self, conn: &Connection) {
        let turn_ended = TURN_ENDED.swap(false, Ordering::AcqRel);
        let soon = SCAN_SOON.swap(false, Ordering::AcqRel);
        let started = Instant::now();
        if !self.should_scan(started, turn_ended, soon) {
            return;
        }
        let result = self.scan(conn);
        let wait = until_next_scan(started.elapsed(), result.is_ok());
        self.next_scan = Some(started + wait);
        self.resting = wait > SCAN_INTERVAL;
        if let Err(err) = result {
            tracing::debug!(error = %err, "background scan failed");
        }
    }

    fn should_scan(&self, now: Instant, turn_ended: bool, soon: bool) -> bool {
        turn_ended || (soon && !self.resting) || self.next_scan.is_none_or(|t| now >= t)
    }

    fn load_entries(conn: &Connection) -> Result<Vec<Entry>, String> {
        let mut stmt = conn
            .prepare("SELECT provider, session_id, json FROM adapter_state WHERE provider LIKE 'bg:%'")
            .map_err(|e| format!("prepare bg list: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })
            .map_err(|e| format!("query bg list: {e}"))?;
        let mut out = Vec::new();
        for r in rows.flatten() {
            let (prov, sid, json) = r;
            let Some(provider) = prov.strip_prefix(BG_PREFIX) else { continue };
            let state: BgState = serde_json::from_str(&json).unwrap_or_default();
            out.push(Entry {
                provider: provider.to_string(),
                session_id: sid,
                state,
            });
        }
        Ok(out)
    }

    fn scan(&mut self, conn: &Connection) -> Result<(), String> {
        let started = Instant::now();
        let res = self.scan_inner(conn);
        let took = started.elapsed();
        if took > Duration::from_millis(250) {
            tracing::warn!(ms = took.as_millis() as u64, "background scan was slow");
        }
        res
    }

    fn scan_inner(&mut self, conn: &Connection) -> Result<(), String> {
        self.scan_with(conn, Process::start_time)
    }

    fn scan_with(
        &mut self,
        conn: &Connection,
        observed_start: impl Fn(&Process) -> u64,
    ) -> Result<(), String> {
        let adopt = self.last_adopt.is_none_or(|t| t.elapsed() >= ADOPT_INTERVAL);
        if !adopt && Self::load_entries(conn)?.is_empty() {
            self.missing_roots.clear();
            self.running_shells.since.clear();
            return Ok(());
        }
        self.sys
            .refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        self.running_shells.retain_live(|pid| {
            let p = self.sys.process(pid)?;
            (!matches!(p.status(), ProcessStatus::Zombie)).then(|| p.start_time())
        });
        if adopt {
            self.last_adopt = Some(Instant::now());
            if let Err(err) = adopt_claude_sessions(conn, &mut self.sys) {
                tracing::debug!(error = %err, "adopting Claude sessions failed");
            }
        }
        let mut entries = Self::load_entries(conn)?;
        if entries.is_empty() {
            self.missing_roots.clear();
            return Ok(());
        }
        let now_ms = now_epoch_ms();

        // A parent that started after its child is a reused pid, not the real parent.
        let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
        for (pid, p) in self.sys.processes() {
            let Some(parent) = p.parent() else { continue };
            let Some(pp) = self.sys.process(parent) else { continue };
            if !is_orphan(true, observed_start(pp), observed_start(p), parent.as_u32()) {
                children.entry(parent).or_default().push(*pid);
            }
        }

        // Which roots are alive.
        let alive = |sys: &System, st: &BgState| -> Option<Pid> {
            let pid = Pid::from_u32(st.root_pid?);
            let p = sys.process(pid)?;
            let start = st.root_start?;
            (start_matches(observed_start(p), start)
                && !matches!(p.status(), ProcessStatus::Zombie))
            .then_some(pid)
        };

        // Collect every live root's descendants so we fetch command lines once, only for them.
        let mut roots: Vec<Option<Pid>> = Vec::with_capacity(entries.len());
        let mut want_cmd: Vec<Pid> = Vec::new();
        for e in &entries {
            let root = alive(&self.sys, &e.state);
            if let Some(r) = root {
                want_cmd.push(r);
                let mut stack = vec![(r, 0usize)];
                let mut seen = HashSet::new();
                while let Some((pid, depth)) = stack.pop() {
                    if depth >= MAX_DEPTH || seen.len() >= MAX_NODES || !seen.insert(pid) {
                        continue;
                    }
                    if let Some(kids) = children.get(&pid) {
                        for k in kids {
                            want_cmd.push(*k);
                            stack.push((*k, depth + 1));
                        }
                    }
                }
            }
            roots.push(root);
        }

        // Orphans whose parent link broke (e.g. Windows MSYS `exec` of a shim script, or
        // Unix reparenting to pid 1) still carry the session id in their environment.
        let from_roots: HashSet<Pid> = want_cmd.iter().copied().collect();
        let mut matched_orphans: Vec<(usize, Pid)> = Vec::new();
        {
            let mut claude_live: HashMap<&str, usize> = HashMap::new();
            let mut grok_live = HashMap::new();
            let mut codex_live: HashMap<&str, usize> = HashMap::new();
            for (i, e) in entries.iter().enumerate() {
                if roots[i].is_none() {
                    continue;
                }
                match e.provider.as_str() {
                    "claude_code" => {
                        claude_live.insert(e.session_id.as_str(), i);
                    }
                    "grok" => {
                        grok_live.insert(e.session_id.as_str(), i);
                    }
                    "codex" => {
                        codex_live.insert(e.session_id.as_str(), i);
                    }
                    _ => {}
                }
            }
            if !claude_live.is_empty() || !codex_live.is_empty() || !grok_live.is_empty() {
                let mut candidates: Vec<Pid> = Vec::new();
                for (&pid, p) in self.sys.processes() {
                    if from_roots.contains(&pid) || matches!(p.status(), ProcessStatus::Zombie) {
                        continue;
                    }
                    if !is_orphan_candidate_name(&proc_name(p)) {
                        continue;
                    }
                    let (parent_present, parent_start, parent_pid) = match p.parent() {
                        Some(ppid) => match self.sys.process(ppid) {
                            Some(parent) => (true, observed_start(parent), ppid.as_u32()),
                            None => (false, 0, ppid.as_u32()),
                        },
                        None => (false, 0, 0),
                    };
                    if is_orphan(parent_present, parent_start, observed_start(p), parent_pid) {
                        candidates.push(pid);
                        if candidates.len() >= MAX_NODES {
                            break;
                        }
                    }
                }
                if !candidates.is_empty() {
                    // An MSYS process (Git Bash's sh.exe) keeps its environment to itself:
                    // Windows shows only a few variables. Its native children (node.exe,
                    // codex.exe) carry the full environment, so look a little way down too.
                    let subtrees: Vec<Vec<Pid>> = candidates
                        .iter()
                        .map(|&c| {
                            let mut order = vec![c];
                            let mut i = 0;
                            while i < order.len() && order.len() < ORPHAN_ENV_NODES {
                                if let Some(kids) = children.get(&order[i]) {
                                    order.extend(kids.iter().take(ORPHAN_ENV_NODES - order.len()));
                                }
                                i += 1;
                            }
                            order
                        })
                        .collect();
                    let mut refresh: Vec<Pid> = subtrees.iter().flatten().copied().collect();
                    refresh.sort_unstable();
                    refresh.dedup();
                    self.sys.refresh_processes_specifics(
                        ProcessesToUpdate::Some(&refresh),
                        false,
                        ProcessRefreshKind::nothing()
                            .with_environ(UpdateKind::Always)
                            .with_cmd(UpdateKind::Always),
                    );
                    for (pid, subtree) in candidates.into_iter().zip(subtrees) {
                        // The orphan's own environment first, then its descendants nearest first.
                        let entry_idx = subtree.iter().find_map(|q| {
                            let p = self.sys.process(*q)?;
                            let env = p.environ();
                            // Nested agents (Claude runs Codex, or the reverse) leave both ids
                            // in the environment; the inner session, started later, owns it.
                            [
                                env_value(env, "CLAUDE_CODE_SESSION_ID")
                                    .and_then(|sid| claude_live.get(sid).copied()),
                                env_value(env, "GROK_SESSION_ID")
                                    .and_then(|sid| grok_live.get(sid).copied()),
                                env_value(env, "CODEX_THREAD_ID")
                                    .and_then(|sid| codex_live.get(sid).copied()),
                            ]
                            .into_iter()
                            .flatten()
                            .max_by_key(|i| entries[*i].state.root_start.unwrap_or(0))
                        });
                        tracing::debug!(
                            orphan = pid.as_u32(),
                            subtree = subtree.len(),
                            matched = ?entry_idx.map(|i| entries[i].session_id.as_str()),
                            "orphan checked"
                        );
                        if let Some(idx) = entry_idx {
                            matched_orphans.push((idx, pid));
                        }
                    }
                    for &(_, orphan) in &matched_orphans {
                        let mut stack = vec![(orphan, 0usize)];
                        let mut seen = HashSet::new();
                        while let Some((pid, depth)) = stack.pop() {
                            if depth >= MAX_DEPTH || seen.len() >= MAX_NODES || !seen.insert(pid) {
                                continue;
                            }
                            if let Some(kids) = children.get(&pid) {
                                for k in kids {
                                    want_cmd.push(*k);
                                    stack.push((*k, depth + 1));
                                }
                            }
                        }
                    }
                }
            }
        }

        if !want_cmd.is_empty() {
            want_cmd.sort_unstable();
            want_cmd.dedup();
            self.sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&want_cmd),
                false,
                // Always: a shell that `exec`s an agent keeps its pid and start time.
                ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
            );
            refresh_shell_markers(&mut self.sys, &want_cmd);
        }

        // Fallback owner of a shared root (a resumed Claude process): the most recently
        // active session.
        let mut owner: HashMap<Pid, usize> = HashMap::new();
        for (i, root) in roots.iter().enumerate() {
            let Some(r) = root else { continue };
            match owner.get(r) {
                Some(&j) if entries[j].state.last_event_ms >= entries[i].state.last_event_ms => {}
                _ => {
                    owner.insert(*r, i);
                }
            }
        }

        // Walk each live root once. A root with one session gets its whole tree. A shared
        // root (a Codex app server hosts many threads; a Claude process can be resumed into
        // a new session) attributes each process by the session id agents pass to their tool
        // commands (`CODEX_THREAD_ID`, `CLAUDE_CODE_SESSION_ID`); unmatched work goes to the
        // most recent session, except on an app server, where it is not counted.
        let mut per_entry: HashMap<usize, Tally> = HashMap::new();
        let mut walked: HashSet<Pid> = HashSet::new();
        for (i, root) in roots.iter().enumerate() {
            let Some(r) = *root else { continue };
            if !walked.insert(r) {
                continue;
            }
            let sharers: Vec<usize> = (0..entries.len()).filter(|j| roots[*j] == Some(r)).collect();
            let is_app_server = self.sys.process(r).is_some_and(|p| {
                p.cmd().iter().any(|a| a.to_string_lossy() == "app-server")
            });
            let claude_root = entries[i].provider == "claude_code";
            let mut t = Tally::default();
            walk_root(&self.sys, &children, r, claude_root, &mut t, &mut self.running_shells);
            if sharers.len() == 1 && !is_app_server {
                per_entry.insert(i, t);
                continue;
            }
            if t.found.is_empty() {
                continue;
            }
            let pids: Vec<Pid> = t.found.iter().map(|f| f.2).collect();
            self.sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&pids),
                false,
                ProcessRefreshKind::nothing().with_environ(UpdateKind::Always),
            );
            let var = match entries[i].provider.as_str() {
                "claude_code" => "CLAUDE_CODE_SESSION_ID",
                "grok" => "GROK_SESSION_ID",
                _ => "CODEX_THREAD_ID",
            };
            for (kind, start, pid) in &t.found {
                let sid = self.sys.process(*pid).and_then(|p| env_value(p.environ(), var));
                let target = sid
                    .and_then(|sid| sharers.iter().copied().find(|j| entries[*j].session_id == sid))
                    .or(if is_app_server { None } else { owner.get(&r).copied() });
                if let Some(j) = target {
                    per_entry.entry(j).or_default().add_proc(kind, *start, *pid);
                }
            }
        }

        // Count agent CLIs in matched orphans as background work of their session, merging
        // with the root walk. Only agents: an orphan carrying the session id may also be an
        // MCP server, a terminal or another helper that never ends, and plain shells are only
        // recognised by the Bash-tool marker the orphan has lost. Each process counts once
        // (pid reuse can nest one orphan under another).
        let mut counted: HashSet<Pid> =
            per_entry.values().flat_map(|t| t.found.iter().map(|f| f.2)).collect();
        for (entry_idx, orphan) in matched_orphans {
            let Some(p) = self.sys.process(orphan) else { continue };
            let mut found = Tally::default();
            if let Some(kind) = agent_kind(p) {
                found.add_proc(&kind, p.start_time(), orphan);
            } else {
                walk_root(&self.sys, &children, orphan, false, &mut found, &mut self.running_shells);
            }
            let tally = per_entry.entry(entry_idx).or_default();
            for (kind, start, pid) in found.found {
                if counted.insert(pid) {
                    tally.add_proc(&kind, start, pid);
                }
            }
        }

        // Context refreshes this pass: the most overdue live sessions, a few per pass, so the
        // reading is spread evenly; under load each session is just refreshed a little later.
        let mut overdue: Vec<(Option<Instant>, (String, String))> = entries
            .iter()
            .enumerate()
            .filter(|(i, e)| e.state.root_pid.is_none() || roots[*i].is_some())
            .map(|(_, e)| (e.provider.clone(), e.session_id.clone()))
            .filter_map(|key| {
                let last = self.title_checked.get(&key).copied();
                last.is_none_or(|t| t.elapsed() >= TITLE_INTERVAL).then_some((last, key))
            })
            .collect();
        overdue.sort_by_key(|(last, _)| *last); // never refreshed (None) first, then oldest
        // Run them in that order and stop when the budget runs short, so the most overdue
        // session always goes first and none can be crowded out.
        let mut read_moved: HashSet<usize> = HashSet::new();
        let mut pass_bytes_left = PASS_BYTES;
        for (_, key) in overdue.into_iter().take(REFRESHES_PER_PASS) {
            let budget = pass_bytes_left.min(REFRESH_BYTES);
            if budget < REFRESH_MIN_BYTES {
                break;
            }
            let Some(i) = entries.iter().position(|e| e.provider == key.0 && e.session_id == key.1)
            else {
                continue;
            };
            let e = &mut entries[i];
            let before = e.state.cursor.clone();
            let used = refresh_context(&e.provider, &e.session_id, &mut e.state, budget);
            pass_bytes_left = pass_bytes_left.saturating_sub(used);
            if e.state.cursor != before {
                read_moved.insert(i);
            }
            self.title_checked.insert(key, Instant::now());
        }

        let previous_missing = std::mem::take(&mut self.missing_roots);
        for (i, e) in entries.iter_mut().enumerate() {
            let root = roots[i];
            let missing = e.state.root_pid.zip(e.state.root_start).filter(|_| root.is_none());
            if let Some(process) = missing {
                let key = (e.provider.clone(), e.session_id.clone());
                let confirmed =
                    previous_missing.get(&key).is_some_and(|&prev| same_process(prev, process));
                self.missing_roots.insert(key, process);
                if !confirmed {
                    // Keep the identity through the second scan even if the entry is old.
                    continue;
                }
            }
            let root_dead = missing.is_some();

            e.state
                .subagents
                .retain(|_, started| now_ms - *started < SUBAGENT_EXPIRY_MS);

            let mut tally = per_entry.remove(&i).unwrap_or_default();
            if !root_dead {
                for started in e.state.subagents.values() {
                    let secs = (*started / 1000).max(0) as u64;
                    tally.add("subagent", secs);
                }
            }
            if e.state.inventory.as_ref().is_some_and(|inv| now_ms - inv.at_ms > SUBAGENT_EXPIRY_MS) {
                e.state.inventory = None;
            }
            // The hook inventory adds what the walk can't see (in-process background
            // agents, workflows, scheduled wakeups), and stands in for the walk when the
            // agent process is unknown.
            if let (false, Some(inv)) = (root_dead, e.state.inventory.as_ref()) {
                let mut counts: BTreeMap<&str, u32> = BTreeMap::new();
                for kind in inv.tasks.values() {
                    *counts.entry(kind.as_str()).or_default() += 1;
                }
                for (kind, n) in counts {
                    if e.provider != "grok" && root.is_some() && walk_visible(kind) {
                        if kind == "shell" {
                            tally.corroborate_shells(n, inv.at_ms);
                        }
                        continue;
                    }
                    tally.at_least(kind, n);
                }
            }

            report_background(conn, e, &tally, now_ms)?;

            // What the session is about and what it last said (the agent's own records).
            if !root_dead {
                let sent = send_context(conn, &e.provider, &e.session_id, &mut e.state, now_ms)?;
                if sent || read_moved.contains(&i) {
                    save_state(conn, &e.provider, &e.session_id, &e.state)?;
                }
            }

            // Quiet sessions are dropped even while their process lives (Codex has no
            // SessionEnd); a later hook or adoption brings them back.
            let idle_expired = e.state.subagents.is_empty()
                && e.state.reported.is_empty()
                && now_ms - e.state.last_event_ms > IDLE_ENTRY_EXPIRY_MS;
            if let Some(process) = missing {
                finish_process_exit(conn, e, process, now_ms)?;
            } else if idle_expired {
                delete_state(conn, &e.provider, &e.session_id)?;
            }
        }
        let live: HashSet<(String, String)> =
            entries.iter().map(|e| (e.provider.clone(), e.session_id.clone())).collect();
        self.title_checked.retain(|k, _| live.contains(k));
        Ok(())
    }
}

fn report_background(conn: &Connection, e: &mut Entry, tally: &Tally, now_ms: i64) -> Result<(), String> {
    let report: Vec<BackgroundItem> = tally
        .kinds
        .iter()
        .map(|(kind, (count, oldest))| BackgroundItem {
            kind: kind.clone(),
            count: *count,
            oldest_started_at: (*oldest != u64::MAX)
                .then(|| ms_to_rfc3339_utc((*oldest as i64) * 1000)),
        })
        .collect();

    if report != e.state.reported {
        let meta = EnqueueMeta {
            source_kind: "observer".to_string(),
            provider: Some(e.provider.clone()),
            provider_version: None,
            session_id: Some(e.session_id.clone()),
            turn_id: None,
            occurred_at_ms: now_ms,
        };
        store::outbox_enqueue(
            conn,
            WireEvent::SessionBackground(SessionBackgroundPayload {
                items: report.clone(),
            }),
            meta,
        )?;
        e.state.reported = report;
        save_state(conn, &e.provider, &e.session_id, &e.state)?;
    }
    Ok(())
}

/// Keep the extra environment lookup specific to launchers that can wait for a
/// command. Git's native launcher retains the marker even when MSYS hides it.
fn refresh_shell_markers(sys: &mut System, pids: &[Pid]) {
    let launchers: Vec<_> = pids
        .iter()
        .copied()
        .filter(|pid| {
            let Some(p) = sys.process(*pid) else { return false };
            p.environ().is_empty()
                && SHELLS.contains(&proc_name(p).as_str())
                && matches!(
                    tool_shell_argv(p.cmd().iter().filter_map(|arg| arg.to_str())),
                    Some(ToolShell::BashStdin | ToolShell::PowerShellLauncher)
                )
        })
        .collect();
    if !launchers.is_empty() {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&launchers),
            false,
            ProcessRefreshKind::nothing().with_environ(UpdateKind::OnlyIfNotSet),
        );
    }
}

fn walk_root(
    sys: &System,
    children: &HashMap<Pid, Vec<Pid>>,
    root: Pid,
    claude: bool,
    tally: &mut Tally,
    running: &mut RunningShells,
) {
    let lookup = |pid| sys.process(pid)
        .filter(|p| !matches!(p.status(), ProcessStatus::Zombie))
        .map(WalkProcess::from);
    walk(&lookup, children, root, 0, None, claude, tally, running);
}

/// The walk borrows the process environment and only looks up the marker it needs.
struct WalkProcess<'a> {
    name: String,
    argv: Vec<String>,
    start: u64,
    env: &'a [OsString],
}

impl<'a> From<&'a Process> for WalkProcess<'a> {
    fn from(p: &'a Process) -> Self {
        Self {
            name: proc_name(p),
            argv: p.cmd().iter().map(|a| a.to_string_lossy().into_owned()).collect(),
            start: p.start_time(),
            env: p.environ(),
        }
    }
}

#[derive(Default)]
struct ShellWork {
    oldest: Option<u64>,
    long_lived: bool,
    agent: bool,
}

impl ShellWork {
    fn observe(&mut self, p: &WalkProcess, wrapper: bool) {
        // A waiting Git Bash already has an MSYS bash with identical argv and a
        // console host. Neither that pair nor another fork of the wrapper is a job.
        if wrapper || p.name == "conhost" || (p.name == "bash" && p.argv.len() <= 1) {
            return;
        }
        let oldest = self.oldest.get_or_insert(p.start);
        if *oldest == 0 || (p.start > 0 && p.start < *oldest) {
            *oldest = p.start;
        }
        if !self.long_lived {
            self.long_lived = runs_long_lived(p);
        }
    }
}

/// Count top-most agents. Collect payload evidence in the same bounded walk, once
/// per outer tool shell. An agent below it always takes precedence over the shell.
#[allow(clippy::too_many_arguments)]
fn walk<'a>(
    lookup: &impl Fn(Pid) -> Option<WalkProcess<'a>>,
    children: &HashMap<Pid, Vec<Pid>>,
    pid: Pid,
    depth: usize,
    mut in_shell: Option<&mut ShellWork>,
    claude_root: bool,
    tally: &mut Tally,
    running: &mut RunningShells,
) {
    if depth >= MAX_DEPTH {
        return;
    }
    let Some(kids) = children.get(&pid) else { return };
    for kid in kids {
        tally.visited += 1;
        if tally.visited > MAX_NODES {
            return;
        }
        let Some(p) = lookup(*kid) else { continue };
        if let Some(kind) = agent_kind_argv(&p.name, &p.argv) {
            if let Some(work) = in_shell.as_deref_mut() {
                work.observe(&p, false);
                work.agent = true;
            }
            tally.add_proc(&kind, p.start, *kid);
            continue;
        }
        let shell = if claude_root && SHELLS.contains(&p.name.as_str()) {
            tool_shell_argv(p.argv.iter().map(String::as_str))
        } else {
            None
        };
        if let Some(work) = in_shell.as_deref_mut() {
            work.observe(&p, shell.is_some());
        } else if shell.is_some() || (claude_root && running.since.contains_key(&(*kid, p.start))) {
            // After exec the cached PID can itself be the server or watcher.
            let mut work = ShellWork {
                long_lived: shell.is_none() && runs_long_lived(&p),
                ..ShellWork::default()
            };
            walk(lookup, children, *kid, depth + 1, Some(&mut work), claude_root, tally, running);
            let state = shell.map_or(ShellState::Unknown, |s| s.state(&p));
            tally.add_shell(*kid, p.start, state, work, running);
            continue;
        }
        walk(lookup, children, *kid, depth + 1, in_shell.as_deref_mut(), claude_root, tally, running);
    }
}

/// Commands that run until stopped: servers and file watchers.
const SERVER_BINS: &[&str] = &[
    "nodemon", "http-server", "live-server", "browser-sync", "webpack-dev-server", "json-server",
    "watchexec", "cargo-watch", "uvicorn", "gunicorn", "hypercorn", "ngrok", "caddy", "nginx",
    "httpd", "redis-server", "mongod", "postgres", "serve",
];
/// Dev tools whose `dev`/`serve`/... verb starts a server; `build`, `test` etc. finish.
const DEV_TOOLS: &[&str] = &[
    "vite", "next", "astro", "nuxt", "nuxi", "remix", "wrangler", "expo", "storybook",
    "svelte-kit", "ng", "gatsby", "docusaurus", "hugo", "jekyll", "vitepress", "mkdocs",
    "eleventy", "flask", "rails", "dotnet", "cargo", "deno",
];
const DEV_VERBS: &[&str] = &[
    "dev", "start", "serve", "server", "preview", "develop", "watch", "runserver",
];
/// Package managers; their script name says whether it serves (`npm run dev`, `bun start`).
const PKG_MANAGERS: &[&str] = &["npm", "npm-cli", "pnpm", "yarn", "bun", "deno"];

fn script_stem(arg: &str) -> String {
    let b = base_name(arg);
    for ext in [".js", ".mjs", ".cjs", ".cmd", ".ps1", ".py"] {
        if let Some(s) = b.strip_suffix(ext) {
            return s.to_string();
        }
    }
    b
}

/// Whether this argv runs something that never finishes on its own. Local only: the
/// command line is inspected here and never sent.
fn is_long_lived_argv(argv: &[String]) -> bool {
    let lower: Vec<String> = argv.iter().map(|a| a.to_ascii_lowercase()).collect();
    let Some(first) = lower.first() else { return false };
    let mut prog = script_stem(first);
    let mut rest: &[String] = &lower[1..];
    if INTERPRETERS.contains(&prog.as_str()) && !PKG_MANAGERS.contains(&prog.as_str()) {
        if rest.iter().any(|a| a == "http.server" || a == "runserver") {
            return true;
        }
        if let Some(i) = rest.iter().position(|a| !a.starts_with('-')) {
            prog = script_stem(&rest[i]);
            rest = &rest[i + 1..];
        }
    }
    if rest.iter().any(|a| a == "--watch" || a == "--watchall" || a == "--watch-all") {
        return true;
    }
    let verbs: Vec<&str> = rest.iter().filter(|a| !a.starts_with('-')).map(|s| s.as_str()).collect();
    let verb = verbs.first().copied();
    if SERVER_BINS.contains(&prog.as_str()) {
        return true;
    }
    if PKG_MANAGERS.contains(&prog.as_str()) {
        let script = match verb {
            Some("run" | "run-script" | "task") => verbs.get(1).copied(),
            v => v,
        };
        return script.is_some_and(|s| {
            DEV_VERBS.contains(&s)
                || s.starts_with("dev:")
                || s.starts_with("start:")
                || s.starts_with("serve")
                || s.ends_with(":dev")
                || s.ends_with(":watch")
        });
    }
    if DEV_TOOLS.contains(&prog.as_str()) {
        // `vite` / `next` serve unless told to do a finite job (`vite --port 5173` serves).
        if matches!(prog.as_str(), "vite" | "next") {
            return !verb.is_some_and(|v| {
                matches!(v, "build" | "lint" | "test" | "info" | "telemetry" | "export" | "optimize")
            });
        }
        return match verb {
            None => false,
            Some(v) => DEV_VERBS.contains(&v) || (prog == "flask" && v == "run") || (prog == "rails" && v == "s"),
        };
    }
    let has = |f: &str| rest.iter().any(|a| a == f);
    match prog.as_str() {
        "tail" => has("-f") || has("-F") || has("--follow"),
        "docker" | "docker-compose" | "podman" => {
            (has("up") && !has("-d") && !has("--detach"))
                || (has("logs") && (has("-f") || has("--follow")))
        }
        "kubectl" => has("port-forward") || (has("logs") && (has("-f") || has("--follow"))),
        _ => false,
    }
}

/// A server or watcher anywhere in a tool shell's payload makes it a server.
fn runs_long_lived(p: &WalkProcess) -> bool {
    if p.argv.is_empty() {
        is_long_lived_argv(std::slice::from_ref(&p.name))
    } else {
        is_long_lived_argv(&p.argv)
    }
}

/// Claude's `Stop`/`StopFailure` inventory (`background_tasks`, `session_crons`) as
/// `(task id, kind)`, classified here: `shell`, `server`, an agent kind, `subagent`,
/// `workflow`, `task` (unknown type), `cron`. Commands and descriptions are read only to
/// classify and are never kept. `None` when the payload has no inventory.
pub fn classify_inventory(
    tasks: Option<&serde_json::Value>,
    crons: Option<&serde_json::Value>,
) -> Option<Vec<(String, String)>> {
    let tasks = tasks?.as_array()?;
    let text = |v: &serde_json::Value, k: &str| {
        v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
    };
    let mut out = Vec::new();
    for (i, t) in tasks.iter().enumerate() {
        let status = text(t, "status").to_ascii_lowercase();
        if matches!(
            status.as_str(),
            "completed" | "complete" | "done" | "failed" | "error" | "killed" | "stopped"
                | "cancelled" | "canceled"
        ) {
            continue;
        }
        let desc = text(t, "description").to_ascii_lowercase();
        let command = text(t, "command");
        let kind = match text(t, "type").to_ascii_lowercase().as_str() {
            "shell" | "bash" | "local_bash" => classify_command(&command),
            "monitor" => {
                // Claude's always-on artifact monitors are not work.
                if desc.starts_with("live updates for artifact ") || desc.starts_with("presence on artifact ") {
                    continue;
                }
                if command.is_empty() { "shell".to_string() } else { classify_command(&command) }
            }
            "subagent" | "agent" | "local_agent" | "remote_agent" => "subagent".to_string(),
            "workflow" => "workflow".to_string(),
            _ => "task".to_string(),
        };
        let id = text(t, "id");
        out.push((if id.is_empty() { format!("#{i}") } else { id }, kind));
    }
    for (i, c) in crons.and_then(|c| c.as_array()).into_iter().flatten().enumerate() {
        let id = text(c, "id");
        out.push((if id.is_empty() { format!("cron#{i}") } else { format!("cron:{id}") }, "cron".to_string()));
    }
    Some(out)
}

/// Kind of a background shell command: an agent CLI it runs, `server` for a dev server or
/// watcher, otherwise `shell`.
fn classify_command(command: &str) -> String {
    let mut normalized = command.to_string();
    for sep in ["&&", "||", ";", "|", "&", "\n", "(", ")", "{", "}"] {
        normalized = normalized.replace(sep, "\n");
    }
    let mut server = false;
    for segment in normalized.lines() {
        let tokens: Vec<String> = segment
            .split_whitespace()
            .map(|t| t.trim_matches(|c| c == '"' || c == '\'' || c == '`').to_string())
            .filter(|t| !t.is_empty())
            .collect();
        // Skip env assignments and wrappers (`FOO=1 nohup timeout 60 npm run dev`).
        let mut start = 0;
        while let Some(t) = tokens.get(start) {
            let b = base_name(t);
            if t.contains('=') && !t.starts_with('-')
                || matches!(b.as_str(), "nohup" | "env" | "time" | "nice" | "sudo" | "exec" | "command" | "start")
                || (b == "timeout" || t.parse::<f64>().is_ok() && start > 0 && base_name(&tokens[start - 1]) == "timeout")
            {
                start += 1;
            } else {
                break;
            }
        }
        let argv = &tokens[start..];
        let Some(first) = argv.first() else { continue };
        if let Some(kind) = agent_kind_argv(&base_name(first), argv) {
            return kind;
        }
        server |= is_long_lived_argv(argv);
    }
    if server { "server".to_string() } else { "shell".to_string() }
}

/// Task ids from a Claude wake-up prompt (`<task-notification><task-id>…</task-id>…`).
/// Only the ids are kept; the prompt itself never is.
pub fn notification_task_ids(prompt: &str) -> Vec<String> {
    if !prompt.trim_start().starts_with("<task-notification>") {
        return Vec::new();
    }
    let mut ids = Vec::new();
    let mut rest = prompt;
    while let Some(i) = rest.find("<task-id>") {
        rest = &rest[i + "<task-id>".len()..];
        let Some(j) = rest.find("</task-id>") else { break };
        let id = rest[..j].trim();
        if !id.is_empty() && id.len() <= 128 {
            ids.push(id.to_string());
        }
        rest = &rest[j..];
    }
    ids
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolShell {
    Snapshot,
    BashStdin,
    PowerShellLauncher,
    PowerShellHandover,
}

#[derive(Debug, PartialEq, Eq)]
enum ShellState {
    Waiting,
    Running(u64),
    Missing,
    Unknown,
}

/// Claude Code 2.1.346 can pass the command on stdin. Match its bootstrap as a
/// whole so a reference to a single variable in a normal command doesn't qualify.
fn tool_shell_argv<'a>(argv: impl Iterator<Item = &'a str>) -> Option<ToolShell> {
    let mut legacy = None;
    for arg in argv {
        if arg.contains("__CLAUDE_MARK_PATH")
            && arg.contains("__claude_bytes")
            && arg.contains("__claude_line")
            && arg.contains("builtin read")
        {
            return Some(ToolShell::BashStdin);
        }
        if arg.contains("CLAUDE_CODE_SHELL_HANDOVER_PATH") && arg.contains("$__claudeCode") {
            return Some(ToolShell::PowerShellHandover);
        }
        if arg.contains("CLAUDE_CODE_SHELL_LAUNCHER_SCRIPT") {
            legacy = Some(ToolShell::PowerShellLauncher);
        } else if arg.contains("shell-snapshots") {
            legacy = Some(ToolShell::Snapshot);
        }
    }
    legacy
}

impl ToolShell {
    fn state(self, p: &WalkProcess) -> ShellState {
        match self {
            Self::Snapshot => ShellState::Running(p.start),
            // cmd /c may carry the ordinary PowerShell launcher even when the
            // script it launches waits for a file handover. Never read that script.
            Self::PowerShellLauncher if env_value(p.env, "CLAUDE_CODE_SHELL_HANDOVER_PATH").is_none() => {
                ShellState::Running(p.start)
            }
            Self::PowerShellHandover | Self::PowerShellLauncher => ShellState::Unknown,
            Self::BashStdin => {
                let Some(path) = env_value(p.env, "__CLAUDE_MARK_PATH") else { return ShellState::Unknown };
                let base = std::env::var_os("CLAUDE_CONFIG_DIR")
                    .filter(|dir| !dir.is_empty())
                    .map(std::path::PathBuf::from)
                    .or_else(|| crate::core::platform::user_home_dir().map(|h| h.join(".claude")));
                let Some(base) = base else { return ShellState::Unknown };
                bash_marker(&base.join("session-env"), Path::new(path))
            }
        }
    }
}

fn marker_in_dir(dir: &Path, path: &Path) -> bool {
    // Windows Path components handle both separators. Git Bash uses a drive
    // letter and forward slashes even when our config directory uses backslashes.
    let Some(session) = path.parent() else { return false };
    session.parent() == Some(dir)
        && session.file_name().is_some()
        && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("bash-"))
}

/// Claude appends a byte before the blocking read and one after it. The second
/// write dates the command. The file can disappear during work.
/// Only stat a marker under Claude's local session directory, never read its contents.
fn bash_marker(dir: &Path, path: &Path) -> ShellState {
    if !marker_in_dir(dir, path) {
        return ShellState::Unknown;
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ShellState::Missing,
        Err(_) => return ShellState::Unknown,
    };
    if !meta.is_file() {
        return ShellState::Unknown;
    }
    match meta.len() {
        0 | 1 => ShellState::Waiting,
        2 => ShellState::Running(
            meta.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs()),
        ),
        _ => ShellState::Unknown,
    }
}

/// Whether a process is orphaned: parent missing, parent PID reused (started after this
/// process, when both start times are non-zero), or reparented to pid 1 on Unix.
fn is_orphan(parent_present: bool, parent_start: u64, own_start: u64, parent_pid: u32) -> bool {
    !parent_present
        || (cfg!(unix) && parent_pid == 1)
        || (parent_start > 0 && own_start > 0 && parent_start > own_start)
}

fn is_orphan_candidate_name(name: &str) -> bool {
    SHELLS.contains(&name)
        || INTERPRETERS.contains(&name)
        || AGENT_BINS.contains(&name)
        // Versioned installs are named after the version (`2.1.337`); argv[0] says `claude`.
        || (name.contains('.')
            && name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// Value of `var` in `KEY=VALUE` environment entries, ignoring empty values.
fn env_value<'a>(environ: &'a [OsString], var: &str) -> Option<&'a str> {
    environ.iter().find_map(|kv| {
        let (k, v) = kv.to_str()?.split_once('=')?;
        (k == var && !v.is_empty()).then_some(v)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aoc_protocol::wire::EventEnvelope;

    const SESSION: &str = "11111111-2222-4333-8444-555555555555";
    const GONE_PROCESS: (u32, u64) = (u32::MAX, 1);

    fn scanner() -> BackgroundScanner {
        // Keep these tests independent of the user's Claude registry.
        BackgroundScanner { last_adopt: Some(Instant::now()), ..BackgroundScanner::new() }
    }

    #[test]
    fn slow_scans_are_spread_out() {
        let secs = Duration::from_secs;
        let ms = Duration::from_millis;
        // Quick scans keep the regular cadence.
        assert_eq!(until_next_scan(ms(20), true), SCAN_INTERVAL);
        assert_eq!(until_next_scan(ms(400), true), SCAN_INTERVAL);
        // Slow ones rest ten times as long as they took, a minute at most.
        assert_eq!(until_next_scan(secs(2), true), secs(22));
        assert_eq!(until_next_scan(secs(10), true), secs(70));
        assert_eq!(until_next_scan(secs(380), true), secs(440));
        assert_eq!(until_next_scan(Duration::MAX, true), Duration::MAX);
        // A failed one is retried soon, but never back to back.
        assert_eq!(until_next_scan(ms(20), false), SCAN_INTERVAL);
        assert_eq!(until_next_scan(secs(10), false), secs(15));
    }

    #[test]
    fn only_a_turn_end_interrupts_a_rest() {
        let now = Instant::now();
        let later = now + Duration::from_secs(30);
        let waiting = BackgroundScanner { next_scan: Some(later), ..scanner() };
        assert!(!waiting.should_scan(now, false, false));
        assert!(waiting.should_scan(now, false, true));
        assert!(waiting.should_scan(now, true, false));

        let resting = BackgroundScanner { resting: true, ..waiting };
        assert!(!resting.should_scan(now, false, true));
        assert!(resting.should_scan(now, true, false));
        assert!(resting.should_scan(later, false, false));
    }

    #[test]
    fn a_turn_end_hook_starts_a_scan_during_a_rest() {
        let conn = crate::outbox::schema::open_db(":memory:").unwrap();
        let far = Instant::now() + Duration::from_secs(3600);
        let mut scanner = BackgroundScanner { next_scan: Some(far), resting: true, ..scanner() };
        TURN_ENDED.store(true, Ordering::Release);
        scanner.tick(&conn);
        assert!(scanner.next_scan.unwrap() < far);
    }

    fn queue_hook(conn: &Connection, provider: &str, event: &str, fields: &AllowlistedHookFields) {
        let received_at = now_epoch_ms() - 20 * 60 * 60 * 1000;
        conn.execute(
            "INSERT INTO hook_inbox (received_at, provider, event, fields_json) VALUES (?1, ?2, ?3, ?4)",
            params![received_at.to_string(), provider, event, serde_json::to_string(fields).unwrap()],
        )
        .unwrap();
    }

    fn hook_fields(attended: Option<bool>, process: Option<(u32, u64)>) -> AllowlistedHookFields {
        AllowlistedHookFields {
            session_id: Some(SESSION.into()),
            turn_id: Some("turn-1".into()),
            prompt_id: Some("turn-1".into()),
            attended,
            agent_pid: process.map(|(pid, _)| pid),
            agent_pid_start: process.map(|(_, start)| start),
            ..Default::default()
        }
    }

    fn start_turn(provider: &str, fields: &AllowlistedHookFields) -> Connection {
        let conn = crate::outbox::schema::open_db(":memory:").unwrap();
        queue_hook(&conn, provider, "SessionStart", fields);
        queue_hook(&conn, provider, "UserPromptSubmit", fields);
        super::super::process_inbox(&conn).unwrap();
        conn
    }

    fn terminal_events(conn: &Connection) -> Vec<EventEnvelope> {
        let mut stmt = conn
            .prepare("SELECT body FROM outbox WHERE type IN ('turn.interrupted', 'session.ended') ORDER BY seq")
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn dead_headless_process_ends_once_and_can_resume() {
        for provider in ["codex", "claude_code", "grok"] {
            let fields = hook_fields(Some(false), Some(GONE_PROCESS));
            let conn = start_turn(provider, &fields);
            let mut tool = fields.clone();
            tool.tool_name = Some("Bash".into());
            tool.tool_use_id = Some("tool-1".into());
            queue_hook(&conn, provider, "PreToolUse", &tool);
            queue_hook(&conn, provider, "PermissionRequest", &tool);
            super::super::process_inbox(&conn).unwrap();

            let mut first = scanner();
            first.scan_inner(&conn).unwrap();
            assert!(terminal_events(&conn).is_empty());
            assert!(load_state(&conn, provider, SESSION).is_some());
            first.scan_inner(&conn).unwrap();
            assert!(load_state(&conn, provider, SESSION).is_none());

            // Late hooks from the same process must not reopen or end the session again.
            queue_hook(&conn, provider, "SessionStart", &fields);
            queue_hook(&conn, provider, if provider == "codex" { "Stop" } else { "SessionEnd" }, &fields);
            super::super::process_inbox(&conn).unwrap();
            let mut restarted = scanner();
            restarted.scan_inner(&conn).unwrap();
            restarted.scan_inner(&conn).unwrap();

            let events = terminal_events(&conn);
            assert_eq!(events.len(), 2, "{provider}");
            assert!(matches!(events[0].event, WireEvent::TurnInterrupted(_)));
            assert_eq!(events[0].turn_id.as_deref(), Some("turn-1"));
            assert!(matches!(&events[1].event, WireEvent::SessionEnded(p) if p.reason == "process_gone"));
            assert!(events[1].turn_id.is_none());

            let state: serde_json::Value = serde_json::from_str(
                &store::adapter_state_get(&conn, provider, SESSION).unwrap().unwrap(),
            )
            .unwrap();
            assert_eq!(state["announced"], false);
            assert!(state["current_turn_id"].is_null());
            for field in ["pending_tools", "open_permissions"] {
                assert!(state[field].as_array().unwrap().is_empty());
            }

            let resume = hook_fields(Some(false), Some((GONE_PROCESS.0, GONE_PROCESS.1 + 100)));
            queue_hook(&conn, provider, "SessionStart", &resume);
            super::super::process_inbox(&conn).unwrap();
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM outbox WHERE type = 'session.started'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 2, "{provider}");
        }
    }

    #[test]
    fn reused_pid_counts_as_gone() {
        let mut scanner = scanner();
        let pid = Pid::from_u32(std::process::id());
        scanner.sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing(),
        );
        let start = scanner.sys.process(pid).unwrap().start_time();
        let conn = start_turn("codex", &hook_fields(Some(false), Some((pid.as_u32(), start + 100))));
        scanner.scan_inner(&conn).unwrap();
        assert!(terminal_events(&conn).is_empty());
        scanner.scan_inner(&conn).unwrap();
        assert!(matches!(&terminal_events(&conn)[1].event, WireEvent::SessionEnded(p) if p.reason == "process_gone"));
    }

    #[test]
    fn attended_unknown_and_untracked_sessions_are_left_open() {
        // Codex only: an attended Claude session whose process is gone gets a synthetic
        // SessionEnd (`dead_attended_claude_session_still_ends`).
        for provider in ["codex"] {
            for (attended, process) in [
                (Some(true), Some(GONE_PROCESS)),
                (None, Some(GONE_PROCESS)),
                (Some(false), None),
            ] {
                let conn = start_turn(provider, &hook_fields(attended, process));
                let mut scanner = scanner();
                scanner.title_checked.insert((provider.into(), SESSION.into()), Instant::now());
                scanner.scan_inner(&conn).unwrap();
                scanner.scan_inner(&conn).unwrap();
                assert!(terminal_events(&conn).is_empty(), "{provider}, {attended:?}, {process:?}");
            }
        }
    }

    #[test]
    fn dead_attended_claude_session_still_ends() {
        let conn = start_turn("claude_code", &hook_fields(Some(true), Some(GONE_PROCESS)));
        let mut scanner = scanner();
        scanner.title_checked.insert(("claude_code".into(), SESSION.into()), Instant::now());
        scanner.scan_inner(&conn).unwrap();
        scanner.scan_inner(&conn).unwrap();
        super::super::process_inbox(&conn).unwrap();
        let events = terminal_events(&conn);
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(matches!(&events[0].event, WireEvent::SessionEnded(p) if p.reason == "process_exited"));
    }

    #[test]
    fn pid_with_start_time_within_tolerance_is_the_same_process() {
        assert!(same_process((10, 1000), (10, 1002)));
        assert!(!same_process((10, 1000), (10, 1003)));
        assert!(!same_process((10, 1000), (11, 1000)));
    }

    #[test]
    fn start_matches_allows_unknown_zero_and_tolerance() {
        assert!(start_matches(0, 1_796_303_012));
        assert!(!start_matches(1_796_303_012, 0));
        assert!(start_matches(0, 0));
        assert!(start_matches(1000, 1000));
        assert!(start_matches(1000, 1002));
        assert!(start_matches(1002, 1000));
        assert!(!start_matches(1000, 1003));
        assert!(!start_matches(1003, 1000));
    }

    #[test]
    fn unreadable_start_time_keeps_live_root_alive() {
        let pid = std::process::id();
        let real_start = 1_796_303_012;
        for provider in ["claude_code", "codex"] {
            let conn = start_turn(provider, &hook_fields(Some(false), Some((pid, real_start))));
            let mut scanner = scanner();
            scanner.title_checked.insert((provider.into(), SESSION.into()), Instant::now());
            scanner.scan_with(&conn, |_| 0).unwrap();
            scanner.scan_with(&conn, |_| 0).unwrap();
            assert!(terminal_events(&conn).is_empty(), "{provider}");
            assert!(load_state(&conn, provider, SESSION).is_some(), "{provider}");
        }

        // A recorded 0 start is replaced by a later real hook reading, and a 0 reading never
        // overwrites a real one for the same pid.
        let conn = start_turn("claude_code", &hook_fields(Some(false), Some((pid, 0))));
        assert_eq!(load_state(&conn, "claude_code", SESSION).unwrap().root_start, Some(0));
        queue_hook(&conn, "claude_code", "Stop", &hook_fields(Some(false), Some((pid, real_start))));
        super::super::process_inbox(&conn).unwrap();
        assert_eq!(load_state(&conn, "claude_code", SESSION).unwrap().root_start, Some(real_start));
        queue_hook(&conn, "claude_code", "SessionStart", &hook_fields(Some(true), Some((pid, 0))));
        super::super::process_inbox(&conn).unwrap();
        assert_eq!(load_state(&conn, "claude_code", SESSION).unwrap().root_start, Some(real_start));
    }

    #[test]
    fn adopt_claude_sessions_skips_sdk_entrypoints() {
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("aoc-adopt-sdk-{pid}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let now = now_epoch_ms();
        let sdk_file = dir.join(format!("{pid}.json"));
        let write_entry = |session_id: &str, entrypoint: &str| {
            let body = serde_json::json!({
                "pid": pid,
                "sessionId": session_id,
                "kind": "interactive",
                "entrypoint": entrypoint,
                "updatedAt": now,
            });
            std::fs::write(&sdk_file, serde_json::to_string(&body).unwrap()).unwrap();
        };

        let conn = crate::outbox::schema::open_db(":memory:").unwrap();
        let mut sys = System::new();

        write_entry(SESSION, "sdk-cli");
        adopt_claude_sessions_in(&conn, &mut sys, &dir).unwrap();
        write_entry("22222222-2222-4333-8444-555555555555", "sdk-ts");
        adopt_claude_sessions_in(&conn, &mut sys, &dir).unwrap();

        let sdk_inbox_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM hook_inbox", [], |r| r.get(0))
            .unwrap();
        let sdk_state = load_state(&conn, "claude_code", SESSION);

        // Control: a regular interactive CLI entry in the same directory is adopted.
        let cli_session = "33333333-2222-4333-8444-555555555555";
        write_entry(cli_session, "cli");
        let adopt_cli = adopt_claude_sessions_in(&conn, &mut sys, &dir);
        let _ = std::fs::remove_dir_all(&dir);

        adopt_cli.unwrap();
        assert_eq!(sdk_inbox_count, 0);
        assert!(sdk_state.is_none());
        let cli_inbox_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM hook_inbox", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cli_inbox_count, 1);
        assert_eq!(load_state(&conn, "claude_code", cli_session).unwrap().root_pid, Some(pid));
    }

    #[test]
    fn pending_stop_takes_precedence_over_process_exit() {
        let fields = hook_fields(Some(false), Some(GONE_PROCESS));
        let conn = start_turn("codex", &fields);
        let mut scanner = scanner();
        scanner.scan_inner(&conn).unwrap();
        queue_hook(&conn, "codex", "Stop", &fields);
        scanner.scan_inner(&conn).unwrap();
        assert!(terminal_events(&conn).is_empty());
        super::super::process_inbox(&conn).unwrap();
        scanner.scan_inner(&conn).unwrap();
        assert!(load_state(&conn, "codex", SESSION).is_none());
        let events = terminal_events(&conn);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0].event, WireEvent::SessionEnded(p) if p.reason == "headless_exit"));
    }

    #[test]
    fn failed_process_end_keeps_the_turn_and_retries() {
        let conn = start_turn("codex", &hook_fields(Some(false), Some(GONE_PROCESS)));
        conn.execute_batch(
            "CREATE TRIGGER fail_end BEFORE INSERT ON outbox WHEN NEW.type = 'session.ended'
             BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
        )
        .unwrap();
        let mut scanner = scanner();
        scanner.scan_inner(&conn).unwrap();
        assert!(scanner.scan_inner(&conn).is_err());
        assert!(terminal_events(&conn).is_empty());
        assert!(load_state(&conn, "codex", SESSION).is_some());

        conn.execute_batch("DROP TRIGGER fail_end").unwrap();
        scanner.scan_inner(&conn).unwrap();
        assert_eq!(terminal_events(&conn).len(), 2);
    }

    #[test]
    fn message_merge_never_regresses() {
        let mut st = BgState::default();
        merge_message(&mut st, "A".into(), Some(100));
        // A delayed Stop (received earlier) or an older transcript line loses.
        merge_message(&mut st, "old".into(), Some(90));
        assert_eq!((st.last_message.as_deref(), st.last_message_at), (Some("A"), Some(100)));
        // Undated text never displaces a dated message.
        merge_message(&mut st, "undated".into(), None);
        assert_eq!(st.last_message.as_deref(), Some("A"));
        // Newer wins; a repeat of the same text advances its time.
        merge_message(&mut st, "B".into(), Some(200));
        merge_message(&mut st, "B".into(), Some(300));
        assert_eq!((st.last_message.as_deref(), st.last_message_at), (Some("B"), Some(300)));
        // An undated held message gets its time filled in.
        let mut legacy = BgState { last_message: Some("C".into()), ..Default::default() };
        merge_message(&mut legacy, "C".into(), Some(50));
        assert_eq!(legacy.last_message_at, Some(50));
    }

    #[test]
    fn base_names() {
        assert_eq!(base_name("C:\\Users\\b\\AppData\\Local\\agy\\bin\\agy.exe"), "agy");
        assert_eq!(base_name("/usr/local/bin/codex"), "codex");
        assert_eq!(base_name("Claude.EXE"), "claude");
    }

    #[test]
    fn wants_pid_only_on_low_frequency_events() {
        assert_eq!(agent_kind_argv("grok", &["Grok.exe".into(), "-p".into()]).as_deref(), Some("grok"));
        assert!(agent_kind_argv("grok", &["grok".into(), "usage".into()]).is_none());
        assert!(agent_kind_argv("node", &["node.exe".into(), "script.js".into(), "grok".into()]).is_none());
        assert!(agent_kind_argv("node", &["node".into(), "--redirect-warnings=./grok".into(), "script.cjs".into()]).is_none());
        assert!(wants_agent_pid("Stop"));
        assert!(wants_agent_pid("UserPromptSubmit"));
        assert!(!wants_agent_pid("PreToolUse"));
        assert!(!wants_agent_pid("PostToolUse"));
    }

    #[test]
    fn tally_counts_agents_apart_from_shells() {
        let mut t = Tally::default();
        t.add("agy", 100);
        t.add("agy", 50);
        t.add("shell", 10);
        t.add("subagent", 5);
        assert_eq!(t.agents(), 2);
        assert_eq!(t.kinds["agy"], (2, 50));
    }

    #[test]
    fn stop_inventory_is_classified_locally() {
        // Shapes captured from a real Claude 2.1.33x Stop hook on Windows.
        let tasks = serde_json::json!([
            {"id": "b1", "type": "shell", "status": "running", "description": "Ping", "command": "ping -n 30 127.0.0.1"},
            {"id": "b2", "type": "shell", "status": "running", "description": "Serve", "command": "npx --yes http-server -p 8765"},
            {"id": "b3", "type": "shell", "status": "running", "command": "cd app && AOC=1 agy -p \"fix it\" > out.txt"},
            {"id": "b4", "type": "shell", "status": "running", "command": "timeout 600 npm run dev"},
            {"id": "a1", "type": "subagent", "status": "running", "agent_type": "general-purpose"},
            {"id": "m1", "type": "monitor", "status": "running", "description": "live updates for artifact x"},
            {"id": "w1", "type": "workflow", "status": "pending"},
            {"id": "z1", "type": "something_new", "status": "running"},
            {"id": "d1", "type": "shell", "status": "completed", "command": "make"}
        ]);
        let crons = serde_json::json!([{"id": "c1"}]);
        let got = classify_inventory(Some(&tasks), Some(&crons)).unwrap();
        let kinds: Vec<(&str, &str)> = got.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        assert_eq!(
            kinds,
            vec![
                ("b1", "shell"),
                ("b2", "server"),
                ("b3", "agy"),
                ("b4", "server"),
                ("a1", "subagent"),
                ("w1", "workflow"),
                ("z1", "task"),
                ("cron:c1", "cron"),
            ]
        );
        assert_eq!(classify_inventory(None, None), None);
        assert_eq!(classify_inventory(Some(&serde_json::json!([])), None), Some(vec![]));
    }

    #[test]
    fn wake_up_prompts_yield_task_ids_only() {
        let p = "<task-notification>\n<task-id>bc4gr3wyj</task-id>\n<status>completed</status>\n<summary>x</summary>\n</task-notification>\n<task-notification><task-id>a15</task-id></task-notification>";
        assert_eq!(notification_task_ids(p), vec!["bc4gr3wyj", "a15"]);
        assert!(notification_task_ids("please look at <task-id>x</task-id>").is_empty());
    }

    #[test]
    fn claude_tool_shells_are_recognised_on_every_platform() {
        let recognized = |s: &str| tool_shell_argv(std::iter::once(s)).is_some();
        assert!(recognized(
            "/bin/zsh -c source /tmp/shell-snapshots/snapshot-zsh-1.sh && eval 'npm test'"
        ));
        // Windows: `cmd.exe /q /d /s /c "chcp 65001 >nul & powershell.exe ... -Command
        // \"$__claudeCodeScript = $env:CLAUDE_CODE_SHELL_LAUNCHER_SCRIPT; ...\" > ...\tasks\b1.output"`.
        assert!(recognized(
            r#"C:\Windows\System32\cmd.exe /q /d /s /c ""C:\Windows\System32\chcp.com" 65001 >nul & "powershell.exe" -NoProfile -Command "$__claudeCodeScript = $env:CLAUDE_CODE_SHELL_LAUNCHER_SCRIPT; Invoke-Expression -Command $__claudeCodeScript" > "C:\Temp\claude\tasks\b1.output" 2>&1""#
        ));
        assert!(!recognized("cmd.exe /c npm run build"));
        assert!(!recognized("powershell.exe -NoProfile -File build.ps1"));
    }

    // The bootstrap is one -c argument, including the literal backslashes. The
    // command itself never appears here.
    const STDIN_WRAPPER: &str = concat!(
        r#"(( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 404 )) && \builtin printf . >> "$__CLAUDE_MARK_PATH" && "#,
        r#"IFS= \builtin read -r -d '' __claude_bytes && [[ $__claude_bytes == [0-9][0-9][0-9][0-9][0-9] ]] && "#,
        r#"LC_ALL=C IFS= \builtin read -r -N "$__claude_bytes" __claude_line && \builtin printf . >> "$__CLAUDE_MARK_PATH" "#,
        r#"|| { \builtin echo 'This command did not run. The shell stopped waiting. Run it again.'; \builtin exit 126; }; "#,
        r#"SECONDS=0; eval "\builtin unset -v __CLAUDE_MARK_PATH __claude_bytes __claude_line; $__claude_line""#,
    );

    // PID is the one-based row number, 0 is the Claude root.
    fn walk_tree(rows: &[(u32, u64, &[&str])]) -> Tally {
        scan_tree(rows, &mut RunningShells::default())
    }

    fn scan_tree(rows: &[(u32, u64, &[&str])], running: &mut RunningShells) -> Tally {
        running.retain_live(|pid| rows.get(pid.as_u32() as usize - 1).map(|row| row.1));
        let mut children = HashMap::<Pid, Vec<Pid>>::new();
        for (i, (parent, _, _)) in rows.iter().enumerate() {
            children.entry(Pid::from_u32(*parent)).or_default().push(Pid::from_u32(i as u32 + 1));
        }
        let lookup = |pid: Pid| {
            let (_, start, args) = rows[pid.as_u32() as usize - 1];
            Some(WalkProcess {
                name: base_name(args[0]),
                argv: args.iter().map(|a| a.to_string()).collect(),
                start,
                env: &[],
            })
        };
        let mut t = Tally::default();
        walk(&lookup, &children, Pid::from_u32(0), 0, None, true, &mut t, running);
        t
    }

    #[test]
    fn waiting_git_bash_is_idle_and_each_running_tree_counts_once() {
        let launcher = &[r"C:\Tools\Git\bin\bash.exe", "-c", STDIN_WRAPPER][..];
        let msys = &[r"C:\Tools\Git\usr\bin\bash.exe", "-c", STDIN_WRAPPER][..];
        let mut rows = vec![(0, 10, launcher), (1, 10, msys), (2, 10, &["conhost.exe"][..])];
        let mut idle = walk_tree(&rows);
        idle.corroborate_shells(1, 50_000);
        assert!(idle.kinds.is_empty());
        // If only the MSYS executable is readable, it still isn't evidence of work.
        assert!(walk_tree(&[(0, 10, launcher), (1, 10, &["bash.exe"])]).kinds.is_empty());
        rows.push((2, 40, msys));
        rows.push((4, 41, &["cmd.exe", "/c", "batch-job.bat"]));
        let t = walk_tree(&rows);
        assert_eq!(t.found, [("shell".into(), 41, Pid::from_u32(1))]);
        rows.push((5, 42, &["node.exe", r"C:\Tools\npm-cli.js", "run", "dev"]));
        assert_eq!(walk_tree(&rows).found, [("server".into(), 41, Pid::from_u32(1))]);
        rows.push((5, 43, &["codex.exe", "exec"]));
        assert_eq!(walk_tree(&rows).found, [("codex".into(), 43, Pid::from_u32(7))]);
    }

    #[test]
    fn unix_stdin_shell_needs_work_and_legacy_launchers_still_count() {
        let shell = &["/bin/bash", "-c", STDIN_WRAPPER][..];
        let t = walk_tree(&[
            (0, 10, shell),
            (0, 15, shell),
            (2, 30, &["python3", "job.py"]),
            (0, 20, &["bash", "-c", "echo $__CLAUDE_MARK_PATH"]),
            (4, 21, &["sleep", "15"]),
            (0, 40, &["zsh", "-c", "source /tmp/shell-snapshots/setup.sh && eval 'wait'"]),
        ]);
        assert_eq!(t.kinds["shell"], (2, 30));
        assert_eq!(t.found.len(), 2);
    }

    #[test]
    fn windows_git_bash_marker_has_drive_letter_and_forward_slashes() {
        let path = format!("C:/Sandbox/.claude/session-env/{SESSION}/bash-22222222-2222-4333-8444-555555555555");
        let dir = Path::new("C:/Sandbox/.claude/session-env");
        assert!(marker_in_dir(dir, Path::new(&path)));
        assert!(!marker_in_dir(&dir.join("other"), Path::new(&path)));
        #[cfg(windows)]
        assert!(marker_in_dir(Path::new(r"C:\Sandbox\.claude\session-env"), Path::new(&path)));
    }

    #[test]
    fn marker_dates_a_childless_command_and_cleanup_requires_corroboration() {
        let dir = std::env::temp_dir().join(format!("aoc-marker-{}", rand::random::<u64>()));
        let path = dir.join(SESSION).join("bash-1234");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let pid = Pid::from_u32(1);
        let mut running = RunningShells::default();
        let mut t = Tally::default();
        std::fs::write(&path, ".").unwrap();
        assert_eq!(bash_marker(&dir, &path), ShellState::Waiting);
        t.add_shell(pid, 10, bash_marker(&dir, &path), ShellWork::default(), &mut running);
        t.corroborate_shells(1, 50_000);
        assert!(t.kinds.is_empty());

        std::fs::write(&path, "..").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        t.add_shell(pid, 10, bash_marker(&dir, &path), ShellWork::default(), &mut running);
        assert_eq!(t.kinds["shell"], (1, modified));
        assert_eq!(bash_marker(&dir.join("other"), &path), ShellState::Unknown);
        std::fs::remove_dir_all(&dir).unwrap();

        let mut t = Tally::default();
        t.add_shell(pid, 10, bash_marker(&dir, &path), ShellWork::default(), &mut running);
        assert_eq!(t.kinds["shell"], (1, modified));

        // After an observer restart the first positive evidence must be found again.
        let mut running = RunningShells::default();
        let mut t = Tally::default();
        t.add_shell(pid, 10, bash_marker(&dir, &path), ShellWork::default(), &mut running);
        assert!(t.kinds.is_empty());
        t.corroborate_shells(1, 5_000); // older Stop
        assert!(t.kinds.is_empty());
        t.add_proc("shell", 20, Pid::from_u32(2));
        t.corroborate_shells(1, 50_000);
        assert_eq!(t.kinds["shell"], (1, 20));
        t.corroborate_shells(3, 50_000); // at most one extra live wrapper
        assert_eq!(t.kinds["shell"], (2, 20));
        // Only an observed child can establish a persistent start after cleanup.
        for (oldest, expected) in [(Some(55), 55), (Some(40), 40), (None, 40)] {
            let mut next = Tally::default();
            let work = ShellWork { oldest, ..ShellWork::default() };
            next.add_shell(pid, 10, ShellState::Missing, work, &mut running);
            assert_eq!(next.kinds["shell"], (1, expected));
        }
    }

    #[test]
    fn stop_only_supports_eligible_shells_while_the_inventory_stands() {
        let mut running = RunningShells::default();
        let pid = Pid::from_u32(1);
        let mut scan = |start, state, listed| {
            let mut t = Tally::default();
            t.add_shell(pid, start, state, ShellWork::default(), &mut running);
            t.corroborate_shells(listed, 50_000);
            t.kinds.get("shell").copied()
        };
        // An older command's Stop must not attach to a newly spawned spare.
        assert_eq!(scan(51, ShellState::Missing, 1), None);
        assert_eq!(scan(51, ShellState::Waiting, 1), None);
        for _ in 0..2 {
            assert_eq!(scan(45, ShellState::Missing, 1), Some((1, 50)));
        }
        assert_eq!(scan(45, ShellState::Missing, 0), None);
        assert_eq!(scan(45, ShellState::Missing, 1), Some((1, 50)));
        assert_eq!(scan(45, ShellState::Waiting, 1), None);
        // Positive waiting evidence must also evict any previously cached start.
        assert_eq!(scan(45, ShellState::Running(48), 0), Some((1, 48)));
        assert_eq!(scan(45, ShellState::Waiting, 1), None);
        assert_eq!(scan(45, ShellState::Missing, 0), None);
        assert!(running.since.is_empty());
    }

    #[test]
    fn cached_shell_exec_into_a_watcher_or_dev_server_is_not_busy() {
        for command in [&["tail", "-f", "sample.log"], &["npm", "run", "dev"]] {
            let mut running = RunningShells::default();
            let t = scan_tree(&[
                (0, 10, &["bash", "-c", STDIN_WRAPPER]),
                (1, 20, &["sleep", "15"]),
            ], &mut running);
            assert_eq!(t.kinds["shell"], (1, 20));
            let after_exec = scan_tree(&[(0, 10, command)], &mut running);
            assert_eq!(after_exec.found, [("server".into(), 20, Pid::from_u32(1))]);
        }
    }

    #[test]
    fn shell_survives_child_gaps_and_agent_exit_but_not_pid_reuse() {
        let shell = (0, 10, &["bash", "-c", STDIN_WRAPPER][..]);
        let mut running = RunningShells::default();
        let agent = (1, 32, &["codex", "exec"][..]);
        let server = (1, 45, &["python", "-m", "http.server"][..]);
        // An agent is itself evidence that the command began.
        let first = scan_tree(&[shell, agent], &mut running);
        assert_eq!(first.found, [("codex".into(), 32, Pid::from_u32(2))]);
        assert_eq!(scan_tree(&[shell], &mut running).kinds["shell"], (1, 32));
        assert_eq!(scan_tree(&[shell, server], &mut running).kinds["server"], (1, 32));
        let again = scan_tree(&[shell, (1, 60, agent.2)], &mut running);
        assert_eq!(again.found, [("codex".into(), 60, Pid::from_u32(2))]);
        assert_eq!(scan_tree(&[shell], &mut running).kinds["shell"], (1, 32));
        let reused = (0, 70, shell.2);
        assert!(scan_tree(&[reused], &mut running).kinds.is_empty());
        assert!(running.since.is_empty());
        let unknown = (0, 0, shell.2);
        scan_tree(&[unknown, agent], &mut running);
        assert!(scan_tree(&[unknown], &mut running).kinds.is_empty());
    }

    fn background_events(conn: &Connection) -> Vec<Vec<BackgroundItem>> {
        let mut stmt = conn.prepare("SELECT body FROM outbox WHERE type = 'session.background' ORDER BY seq").unwrap();
        stmt.query_map([], |row| row.get::<_, String>(0)).unwrap().map(|row| {
            let ev: EventEnvelope = serde_json::from_str(&row.unwrap()).unwrap();
            let WireEvent::SessionBackground(payload) = ev.event else { unreachable!() };
            payload.items
        }).collect()
    }

    /// `title` and the rest unchanged, a session from before `org` existed sends it once.
    #[test]
    fn a_known_session_reports_its_org_once() {
        for provider in ["claude_code", "codex"] {
            let conn = start_turn(provider, &hook_fields(Some(true), Some(GONE_PROCESS)));
            let mut st = load_state(&conn, provider, SESSION).unwrap();
            st.title = Some("Fix the loader".into());
            st.context_sent = Some((st.title.clone(), None, None));
            save_state(&conn, provider, SESSION, &st).unwrap();
            assert!(!send_context(&conn, provider, SESSION, &mut st, 1).unwrap());

            let hook = |org: &str| {
                let fields = AllowlistedHookFields {
                    session_id: Some(SESSION.into()),
                    org: Some(org.into()),
                    ..Default::default()
                };
                let row = InboxRow {
                    id: 1,
                    record: super::super::store::InboxRecord {
                        provider: provider.into(),
                        event: "PreToolUse".into(),
                        fields_json: serde_json::to_string(&fields).unwrap(),
                        corr_hash: None,
                        received_at_ms: 2,
                    },
                };
                observe_row(&conn, &row).unwrap();
                let mut st = load_state(&conn, provider, SESSION).unwrap();
                let sent = send_context(&conn, provider, SESSION, &mut st, 2).unwrap();
                save_state(&conn, provider, SESSION, &st).unwrap();
                sent
            };
            assert!(hook("example-org"), "{provider}");
            assert!(!hook("example-org"));
            assert!(!hook("elsewhere"), "stepping into another repository moved the session");
            let queued: String = conn
                .query_row("SELECT fields_json FROM hook_inbox WHERE event = 'session.context'", [], |r| r.get(0))
                .unwrap();
            assert!(queued.contains("\"org\":\"example-org\""), "{queued}");
        }
    }

    #[test]
    fn polling_loop_enqueues_only_start_and_exit() {
        let conn = start_turn("claude_code", &hook_fields(Some(true), Some(GONE_PROCESS)));
        let mut entry = BackgroundScanner::load_entries(&conn).unwrap().pop().unwrap();
        let mut running = RunningShells::default();
        let shell = (0, 10, &["bash", "-c", STDIN_WRAPPER][..]);
        for i in 0..4 {
            let start = 30 + i * 10;
            let t = scan_tree(&[shell, (1, start, &["sleep", "10"])], &mut running);
            report_background(&conn, &mut entry, &t, start as i64 * 1000).unwrap();
            let gap = scan_tree(&[shell], &mut running);
            report_background(&conn, &mut entry, &gap, start as i64 * 1000 + 5000).unwrap();
        }
        let gone = scan_tree(&[], &mut running);
        assert!(running.since.is_empty());
        report_background(&conn, &mut entry, &gone, 80_000).unwrap();
        assert_eq!(background_events(&conn), vec![
            vec![BackgroundItem {
                kind: "shell".into(),
                count: 1,
                oldest_started_at: Some(ms_to_rfc3339_utc(30_000)),
            }],
            vec![],
        ]);
    }

    #[test]
    fn foreground_shell_events_match_snapshot_shells_during_a_turn() {
        let events = |script: &str| {
            let conn = start_turn("claude_code", &hook_fields(Some(true), Some(GONE_PROCESS)));
            let state = store::adapter_state_get(&conn, "claude_code", SESSION).unwrap().unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&state).unwrap()["current_turn_id"], "turn-1");
            let mut entry = BackgroundScanner::load_entries(&conn).unwrap().pop().unwrap();
            let mut running = RunningShells::default();
            for start in [20, 30] {
                let rows = [(0, start, &["bash", "-c", script][..]), (1, start, &["job"][..])];
                for scan in [&rows[..], &rows[..], &[]] {
                    let t = scan_tree(scan, &mut running);
                    report_background(&conn, &mut entry, &t, now_epoch_ms()).unwrap();
                }
            }
            background_events(&conn)
        };
        let legacy = events("source /tmp/shell-snapshots/setup.sh && job");
        assert_eq!(legacy.iter().map(Vec::len).collect::<Vec<_>>(), [1, 0, 1, 0]);
        assert_eq!(events(STDIN_WRAPPER), legacy);
    }

    #[test]
    fn powershell_handover_is_distinct_from_legacy_launcher() {
        let launcher = "$__claudeCodeScript = $env:CLAUDE_CODE_SHELL_LAUNCHER_SCRIPT";
        let handover = "$__claudeCode = @{ Path = $env:CLAUDE_CODE_SHELL_HANDOVER_PATH }";
        let t = walk_tree(&[
            (0, 10, &["cmd.exe", "/c", launcher]),
            (1, 11, &["powershell.exe", "-Command", launcher]),
            (0, 20, &["pwsh", "-Command", handover]),
            (0, 30, &["pwsh", "-Command", handover]),
            (4, 40, &["python", "-m", "http.server"]),
        ]);
        assert_eq!(t.kinds["shell"], (1, 10));
        assert_eq!(t.kinds["server"], (1, 40));
        let cmd = WalkProcess {
            name: "cmd".into(),
            start: 10,
            argv: vec![launcher.into()],
            env: &["CLAUDE_CODE_SHELL_HANDOVER_PATH=placeholder".into()],
        };
        assert_eq!(ToolShell::PowerShellLauncher.state(&cmd), ShellState::Unknown);
    }

    #[test]
    fn long_lived_commands_are_told_apart_from_jobs() {
        let v = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        for cmd in [
            "npm run dev",
            "C:\\nodejs\\node.exe C:\\npm\\bin\\npm-cli.js run dev",
            "bun dev",
            "pnpm start",
            "yarn run serve:docs",
            "node /app/node_modules/.bin/vite",
            "node /app/node_modules/next/dist/bin/next dev",
            "vite --port 5173",
            "tsc --watch",
            "cargo watch -x test",
            "tail -f server.log",
            "docker compose up",
            "python3 -m http.server 8000",
            "python manage.py runserver",
            "uvicorn app:app --reload",
            "flask run",
            "jekyll serve",
        ] {
            assert!(is_long_lived_argv(&v(cmd)), "{cmd}");
        }
        for cmd in [
            "npm test",
            "npm run build",
            "bun run test:e2e",
            "vite build",
            "next build",
            "cargo test --release",
            "cargo build",
            "tail -n 50 server.log",
            "docker compose up -d",
            "docker build .",
            "psql postgres",
            "pytest -x",
            "sleep 30",
            "playwright test",
        ] {
            assert!(!is_long_lived_argv(&v(cmd)), "{cmd}");
        }
    }

    #[test]
    fn orphan_detection_handles_missing_reused_unknown_and_init_parents() {
        // Parent missing from process table.
        assert!(is_orphan(false, 0, 200, 22240));
        assert!(is_orphan(false, 0, 0, 0));

        // Normal live parent started before or at the same second as the child.
        assert!(!is_orphan(true, 100, 200, 42));
        assert!(!is_orphan(true, 200, 200, 42));

        // Parent PID reused: current holder started after this process.
        assert!(is_orphan(true, 201, 200, 42));

        // Unknown start time (0) on either side does not trigger PID-reuse detection.
        assert!(!is_orphan(true, 0, 200, 42));
        assert!(!is_orphan(true, 200, 0, 42));
        assert!(!is_orphan(true, 0, 0, 42));

        // Reparented to pid 1 counts as orphaned on Unix only.
        assert_eq!(is_orphan(true, 1, 200, 1), cfg!(unix));
        assert_eq!(is_orphan(true, 0, 0, 1), cfg!(unix));
    }

    #[test]
    fn orphan_candidate_names_cover_shells_interpreters_and_agents() {
        for name in ["sh", "bash", "cmd", "powershell", "node", "python3", "codex", "claude", "agy", "2.1.337"] {
            assert!(is_orphan_candidate_name(name), "{name}");
        }
        for name in ["sleep", "cargo", "rg", "launchd", "systemd", "conhost", "1234", "."] {
            assert!(!is_orphan_candidate_name(name), "{name}");
        }
    }

    #[test]
    fn env_value_extracts_exact_non_empty_value() {
        let env: Vec<OsString> = [
            "PATH=/usr/bin",
            "CLAUDE_CODE_SESSION_ID_EXTRA=wrong",
            "CLAUDE_CODE_SESSION_ID=sess-123",
            "CODEX_THREAD_ID=thread=456",
            "EMPTY_VAR=",
            "MALFORMED",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();

        assert_eq!(env_value(&env, "CLAUDE_CODE_SESSION_ID"), Some("sess-123"));
        assert_eq!(env_value(&env, "CODEX_THREAD_ID"), Some("thread=456"));
        assert_eq!(env_value(&env, "EMPTY_VAR"), None);
        assert_eq!(env_value(&env, "MALFORMED"), None);
        assert_eq!(env_value(&env, "MISSING"), None);
    }
}

#[cfg(test)]
mod started_with {
    use super::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

    fn start_of(pid: u32) -> u64 {
        let pid = Pid::from_u32(pid);
        let mut sys = System::new();
        sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, ProcessRefreshKind::nothing());
        sys.process(pid).map_or(0, |p| p.start_time())
    }

    #[test]
    fn reads_what_a_child_process_was_started_with() {
        // This test binary again, held open on stdin, so it works the same on every OS.
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "adapters::background::started_with::hold", "--nocapture"])
            .env("AOC_TEST_STARTED_WITH", "lead-1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut got = None;
        for _ in 0..50 {
            got = super::started_with((child.id(), start_of(child.id())), "AOC_TEST_STARTED_WITH");
            if got.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let start = start_of(child.id());
        let missing = super::started_with((child.id(), start), "AOC_TEST_NOT_SET");
        let reused = super::started_with((child.id(), start + 1), "AOC_TEST_STARTED_WITH");
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!(got.as_deref(), Some("lead-1"));
        assert_eq!(missing, None);
        assert_eq!(reused, None);
    }

    /// `AOC_ENV_PID=<claude pid> cargo test -p aoc-observer --lib live_pid -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a running headless Claude"]
    fn live_pid() {
        let pid = std::env::var("AOC_ENV_PID").unwrap().parse().unwrap();
        println!("started-with {:?}", super::started_with((pid, start_of(pid)), "CLAUDE_CODE_SESSION_ID"));
    }

    #[test]
    #[ignore = "helper process for the test above"]
    fn hold() {
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// `AOC_BG_PID=<agent pid> cargo test -p aoc-observer --lib live_walk -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_walk() {
        let pid: u32 = std::env::var("AOC_BG_PID").unwrap().parse().unwrap();
        let mut sys = System::new();
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
        let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
        for (p, proc_) in sys.processes() {
            if let Some(parent) = proc_.parent() {
                children.entry(parent).or_default().push(*p);
            }
        }
        let mut pids = vec![Pid::from_u32(pid)];
        let mut i = 0;
        while i < pids.len() && pids.len() < MAX_NODES {
            pids.extend_from_slice(children.get(&pids[i]).map_or(&[], Vec::as_slice));
            i += 1;
        }
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            false,
            ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
        );
        refresh_shell_markers(&mut sys, &pids);
        let mut tally = Tally::default();
        walk_root(&sys, &children, Pid::from_u32(pid), true, &mut tally, &mut RunningShells::default());
        println!("TALLY {:?}", tally.kinds);
    }
}
