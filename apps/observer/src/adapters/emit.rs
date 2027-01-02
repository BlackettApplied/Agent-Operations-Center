//! Fast, fail-open `aoc emit` hook ingress (`plans/protocol-v0.md` §1).
//!
//! Reads raw hook JSON from stdin, keeps ONLY the strict privacy allowlist,
//! derives local repo/branch, host_app, and attended status, computes local-only
//! `corr_hash` for tool/permission correlation, and writes one row into `hook_inbox`
//! with a ~150 ms busy timeout.
//!
//! Contract:
//! - NEVER prints to stdout (Claude Code / Codex may parse hook stdout).
//! - On any failure, records a dropped event and exits 0.

use std::collections::HashSet;
use std::io::{self, Read};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::cli::EmitArgs;
use super::git_info::{derive_git_info, derive_org};
use super::inbox_address::{self, InboxAddress};
use super::store::{self, InboxRecord};

/// Short busy timeout for synchronous hook execution (<20 ms cold target).
pub const EMIT_BUSY_TIMEOUT_MS: u64 = 150;

/// Strict allowlisted fields stored in `hook_inbox.fields_json`.
///
/// Raw `tool_input`, `tool_response`, `cwd`, and `permission_suggestions` are NEVER kept
/// here. `prompt` and `last_assistant_message` are kept only as one capped line
/// (`adapters::context`); `transcript_path` is local-only (the daemon reads the title).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AllowlistedHookFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook_event_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) limit: Option<crate::core::accounts::Limit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    /// Extracted from `PostToolBatch.tool_calls[].tool_use_id` only (inputs/responses stripped).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_use_ids: Vec<String>,
    /// Local-only `(tool_use_id, corr_hash)` pairs extracted from `PostToolBatch.tool_calls[]`
    /// for BL #6 unbound permission binding. Never leaves the observer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub batch_tool_hashes: Vec<(String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notification_type: Option<String>,
    /// Derived locally from `cwd` (repo/worktree dir name; never full path).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Derived locally from `.git/HEAD` (no subprocess).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Owner in the `origin` URL, derived locally from `.git/config` (`session.context`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    /// Derived locally from provider env var or process ancestry (`cli`, `vscode`, `desktop`, `unknown`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_app: Option<String>,
    /// M2: `Some(false)` for headless runs (`claude -p`/SDK, `codex exec`), `Some(true)` for
    /// interactive sessions, `None` if unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attended: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_version: Option<String>,
    /// Local-only: pid of the agent process that ran this hook (nearest ancestor that is not
    /// a shell). The background scanner counts what that process is still running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_pid: Option<u32>,
    /// Local-only: start time (epoch seconds) of `agent_pid`, so a reused pid is not mistaken
    /// for the agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_pid_start: Option<u64>,
    /// Provider of the session that launched this run, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_provider: Option<String>,
    /// Provider session id of the session that launched this run, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// Local-only: Claude `Stop` inventory of in-flight background work as
    /// `(task id, kind)`, classified in `aoc emit` (commands are never kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_tasks: Option<Vec<(String, String)>>,
    /// Local-only: background task ids a Claude wake-up prompt reports as finished.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finished_task_ids: Vec<String>,
    /// Latest user prompt as one capped line (`session.context`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_preview: Option<String>,
    /// `UserPromptSubmit` whose "prompt" an agent wrote (see `context::is_agent_wake`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_wake: bool,
    /// First paragraph of the agent's last reply, capped (`session.context`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    /// Local-only: the Claude transcript, read by the daemon for the session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
}

/// `session.started.parent` from the allowlisted parent fields.
pub fn parent_ref(
    parent_provider: &Option<String>,
    parent_session_id: &Option<String>,
) -> Option<aoc_protocol::wire::SessionRef> {
    let provider = match parent_provider.as_deref()? {
        "claude_code" => aoc_protocol::Provider::ClaudeCode,
        "codex" => aoc_protocol::Provider::Codex,
        "grok" => aoc_protocol::Provider::Grok,
        _ => return None,
    };
    // An id and nothing else: this value came from an environment variable.
    let id = parent_session_id.clone().filter(|s| {
        (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })?;
    Some(aoc_protocol::wire::SessionRef { provider, id })
}

// A Claude child can inherit the markers from the Grok hook that launched it.
fn hook_provider<'a>(
    provider: &'a str,
    session: Option<&str>,
    hook_session: Option<&str>,
    installed: impl FnOnce() -> bool,
) -> Option<&'a str> {
    let grok = session.is_some() && session == hook_session;
    match provider {
        "claude_code" if grok => (!installed()).then_some("grok"),
        "grok" if !grok => None,
        _ => Some(provider),
    }
}

/// Entry point for `aoc emit`. Always succeeds (fail-open) and never writes to stdout.
pub fn run_emit(args: EmitArgs) {
    let started_at_ms = now_epoch_ms();
    // Hooks time out, and one lost on a busy machine is gone for good.
    crate::core::platform::raise_process_priority();
    let data_dir = store::resolve_data_dir(args.data_dir);
    let db_path = data_dir.join("aoc.db");

    let provider = normalize_provider_name(&args.provider);
    let mut raw = String::new();
    if io::stdin().read_to_string(&mut raw).is_err() {
        store::record_dropped(&db_path, &format!("inbox_busy:{provider}"));
        return;
    }
    emit_payload_str(&db_path, &provider, &args.event, &raw, started_at_ms);
}

pub fn emit_payload_str(
    db_path: &Path,
    provider: &str,
    event_arg: &str,
    raw_json: &str,
    started_at_ms: i64,
) -> bool {
    let received_at_ms = now_epoch_ms();
    let cleaned = raw_json.trim().trim_start_matches('\u{feff}');
    let Ok(Value::Object(ref obj)) = serde_json::from_str(cleaned) else {
        store::record_dropped(db_path, &format!("inbox_busy:{provider}"));
        return false;
    };
    let session = obj.get("session_id").and_then(Value::as_str).filter(|s| !s.is_empty());
    let marker = std::env::var_os("GROK_HOOK_EVENT").and_then(|_| std::env::var("GROK_SESSION_ID").ok());
    let Some(provider) = hook_provider(provider, session, marker.as_deref(), || {
        super::hooks::grok_hooks_path().is_some_and(|p| super::hooks::grok_hook_installed(&p, event_arg))
    }) else { return true };
    if let ("claude_code", Some(dir), Some(id)) = (provider, db_path.parent(), session) {
        inbox_address::note(dir, &hook_event(event_arg, obj), id, InboxAddress::from_env());
    }
    let at = if provider == "grok" { started_at_ms } else { received_at_ms };
    emit_payload(db_path, provider, event_arg, obj, at)
}

fn emit_payload(
    db_path: &Path,
    provider: &str,
    event_arg: &str,
    obj: &Map<String, Value>,
    received_at_ms: i64,
) -> bool {
    if provider == "grok" {
        let event = hook_event(event_arg, obj);
        if (event == "Stop" && get_str(obj, "reason").as_deref() != Some("end_turn"))
            || (!matches!(event.as_str(), "SubagentStart" | "SubagentStop")
                && ["subagentType", "agent_type", "subagentId", "agent_id"].iter().any(|k| get_str(obj, k).is_some()))
            || (event == "Notification" && !matches!(notification_type(obj).as_deref(), Some("permission_prompt" | "idle_prompt")))
        {
            return true;
        }
    }
    if is_app_internal_codex_thread(provider, obj) {
        return true;
    }
    let record = build_inbox_record(provider, event_arg, obj, received_at_ms);
    if !enqueue(db_path, &record) {
        store::record_dropped(db_path, &format!("inbox_busy:{provider}"));
        return false;
    }
    // A sandboxed `aoc signal` that never reached the inbox is recorded from the hook instead.
    if let Some(signal_record) =
        super::signal::hook_fallback_record(&record.provider, &record.event, obj, received_at_ms)
    {
        if !enqueue(db_path, &signal_record) {
            store::record_dropped(db_path, &format!("inbox_busy:{provider}"));
        }
    }
    true
}

/// A thread the Codex app (desktop or IDE extension, through `codex app-server`) runs for itself,
/// such as project suggestions: it is not saved (no transcript, not in Codex's thread list) and
/// the app never shows it, so neither does the wall. A `codex exec --ephemeral` run is still the
/// owner's.
fn is_app_internal_codex_thread(provider: &str, obj: &Map<String, Value>) -> bool {
    normalize_provider_name(provider) == "codex"
        && obj.get("transcript_path").is_some_and(Value::is_null)
        && matches!(probe_codex_ancestry(), (Some(host), attended) if host == "desktop" && attended != Some(false))
        && get_str(obj, "session_id").is_some_and(|id| super::context::codex_thread_saved(&id) == Some(false))
}

/// Put one record in the inbox, or in the spool when the database is busy (or when earlier
/// events are already spooled, so order is kept). False only when both fail.
fn enqueue(db_path: &Path, record: &crate::outbox::api::InboxRecord) -> bool {
    if !super::spool::has_pending(db_path)
        && store::inbox_insert(db_path, EMIT_BUSY_TIMEOUT_MS, record).is_ok()
    {
        return true;
    }
    super::spool::write(db_path, record).is_ok()
}

// A 429 can be a throttle. Assistant prose is not evidence of a limit.
fn stop_limit(obj: &Map<String, Value>) -> Option<crate::core::accounts::Limit> {
    use crate::core::accounts::Limit;
    if obj.get("error")?.as_str()? != "rate_limit" {
        return None;
    }
    for field in ["error_details", "last_assistant_message"] {
        let Some(raw) = obj.get(field).and_then(Value::as_str) else {
            continue;
        };
        if raw.len() > 240 || raw.contains(['\n', '\r']) {
            return Some(Limit::Refresh);
        }
        let s = raw.to_ascii_lowercase();
        if [
            "per minute",
            "per second",
            "throttl",
            "overload",
            "requests/min",
        ]
        .iter()
        .any(|term| s.contains(term))
        {
            return Some(Limit::Refresh);
        }
        let banner = s.split_once(" · resets ").map_or(s.as_str(), |(text, _)| text);
        match banner {
            "you've hit your weekly limit" | "you've hit your weekly usage limit" => return Some(Limit::Week),
            "you've hit your session limit" | "you've hit your 5-hour limit" => return Some(Limit::Session),
            "5-hour limit reached" if field == "error_details" => return Some(Limit::Session),
            "claude usage limit reached" | "you've hit your usage limit" => return Some(Limit::Usage),
            "you've hit your limit" if banner != s => return Some(Limit::Usage),
            _ => (),
        }
    }
    Some(Limit::Refresh)
}

fn hook_event(event_arg: &str, obj: &Map<String, Value>) -> String {
    match event_arg.trim() {
        "" => get_str(obj, "hook_event_name").unwrap_or_else(|| "Unknown".to_string()),
        event => event.to_string(),
    }
}

fn notification_type(obj: &Map<String, Value>) -> Option<String> {
    get_str(obj, "notification_type").or_else(|| get_str(obj, "notificationType"))
}

/// Construct an allowlisted `InboxRecord` from a parsed raw hook JSON object.
pub fn build_inbox_record(
    provider: &str,
    event_arg: &str,
    obj: &Map<String, Value>,
    received_at_ms: i64,
) -> InboxRecord {
    let canonical_provider = normalize_provider_name(provider);
    let hook_event_name = get_str(obj, "hook_event_name");
    let event = hook_event(event_arg, obj);

    let is_grok = canonical_provider == "grok";
    let cwd = get_str(obj, "cwd").or_else(|| get_str(obj, "workspaceRoot").filter(|_| is_grok));
    let git_info = if cwd.is_some() {
        Some(derive_git_info(cwd.as_deref()))
    } else {
        None
    };

    // Looking through a folder of repositories is kept off the per-tool events.
    let org = cwd
        .as_deref()
        .and_then(|cwd| derive_org(cwd, super::background::wants_agent_pid(&event)));

    let tool_name = get_str(obj, "tool_name");
    // Compute local-only correlation hash on PreToolUse, PermissionRequest, AND terminal
    // tool hooks (PostToolUse / PostToolUseFailure) to support BL #6 unbound permission binding.
    let corr_hash = if !is_grok && matches!(
        event.as_str(),
        "PreToolUse" | "PermissionRequest" | "PostToolUse" | "PostToolUseFailure"
    ) {
        compute_corr_hash(tool_name.as_deref(), obj.get("tool_input"))
    } else {
        None
    };

    let (tool_use_ids, batch_tool_hashes) = extract_batch_tool_calls(obj);
    let reason = if is_grok && event == "StopFailure" {
        get_str(obj, "error")
    } else {
        get_str(obj, "reason").or_else(|| get_str(obj, "error_type"))
    };
    let (host_app, attended) = detect_host_app_and_attended(&canonical_provider, &event, obj);
    let provider_version = detect_provider_version(&canonical_provider, obj);
    let agent_id = extract_agent_id(obj);
    let agent_type = extract_agent_type(obj);
    let (agent_pid, agent_pid_start) = if super::background::wants_agent_pid(&event) {
        match super::background::find_agent_root() {
            Some((pid, start)) => (Some(pid), Some(start)),
            None => (None, None),
        }
    } else {
        (None, None)
    };

    let is_claude = canonical_provider == "claude_code";
    let background_tasks = if is_grok && matches!(event.as_str(), "Stop" | "StopFailure" | "StopCancelled") {
        super::background::classify_inventory(obj.get("backgroundTasks"), obj.get("sessionCrons"))
    } else if is_claude && matches!(event.as_str(), "Stop" | "StopFailure") {
        super::background::classify_inventory(obj.get("background_tasks"), obj.get("session_crons"))
    } else {
        None
    };
    let finished_task_ids = if (is_claude || is_grok) && event == "UserPromptSubmit" {
        obj.get("prompt")
            .and_then(Value::as_str)
            .map(super::background::notification_task_ids)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let agent_wake = event == "UserPromptSubmit"
        && obj.get("prompt").and_then(Value::as_str).is_some_and(super::context::is_agent_wake);
    let prompt_preview = if event == "UserPromptSubmit" {
        obj.get("prompt").and_then(Value::as_str).and_then(super::context::prompt_preview)
    } else {
        None
    };
    let limit = if is_claude && event == "StopFailure" {
        stop_limit(obj)
    } else {
        None
    };
    let last_message = if matches!(event.as_str(), "Stop" | "StopFailure" | "StopCancelled") {
        obj.get("last_assistant_message")
            .and_then(Value::as_str)
            .and_then(super::context::message_preview)
    } else {
        None
    };
    let transcript_path = if is_claude && super::background::wants_agent_pid(&event) {
        get_str(obj, "transcript_path")
    } else {
        None
    };

    let session_id = get_str(obj, "session_id");
    let inherited = super::signal::parent_session(&canonical_provider, session_id.as_deref());
    let launcher = agent_pid.zip(agent_pid_start)
        .filter(|_| is_claude || is_grok || std::env::var_os("GROK_SESSION_ID").is_some())
        .and_then(|process| {
            super::signal::headless_launcher(&canonical_provider, session_id.as_deref(), attended, |name| {
                super::background::started_with(process, name)
            })
        });
    let parent = super::signal::nearest_parent(inherited, launcher, || super::signal::agent_ancestry().launcher);
    let (parent_provider, parent_session_id) =
        match parent {
            Some((p, id)) => (Some(p.to_string()), Some(id)),
            None => (None, None),
        };

    let fields = AllowlistedHookFields {
        session_id,
        prompt_id: get_str(obj, if is_grok { "promptId" } else { "prompt_id" }),
        turn_id: get_str(obj, "turn_id"),
        hook_event_name,
        source: get_str(obj, "source"),
        reason,
        limit,
        permission_mode: get_str(obj, "permission_mode"),
        tool_name,
        tool_use_id: get_str(obj, "tool_use_id").map(|id| {
            if is_grok && id.contains(char::is_control) {
                format!("grok-{:x}", Sha256::digest(id.as_bytes()))
            } else { id }
        }),
        duration_ms: obj.get("duration_ms").and_then(Value::as_u64),
        agent_id,
        agent_type,
        tool_use_ids,
        batch_tool_hashes,
        notification_type: notification_type(obj),
        project: git_info.as_ref().map(|g| g.project.clone()),
        branch: git_info.and_then(|g| g.branch),
        org,
        host_app: Some(host_app),
        attended,
        provider_version,
        agent_pid,
        agent_pid_start,
        parent_provider,
        parent_session_id,
        background_tasks,
        finished_task_ids,
        prompt_preview,
        agent_wake,
        last_message,
        transcript_path,
    };

    let fields_json = serde_json::to_string(&fields).unwrap_or_else(|_| "{}".to_string());

    InboxRecord {
        provider: canonical_provider,
        event,
        fields_json,
        corr_hash,
        received_at_ms,
    }
}

pub fn normalize_provider_name(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude_code" | "claude-code" => "claude_code".to_string(),
        "codex" => "codex".to_string(),
        other => other.to_string(),
    }
}

/// Compute local-only correlation hash: `sha256(tool_name + "\0" + command_or_input)` as lowercase hex.
pub fn compute_corr_hash(tool_name: Option<&str>, tool_input: Option<&Value>) -> Option<String> {
    let tool = tool_name?.trim();
    if tool.is_empty() {
        return None;
    }
    let input = tool_input?;

    let command_or_input = if let Some(cmd) = input
        .as_object()
        .and_then(|m| m.get("command"))
        .and_then(Value::as_str)
    {
        cmd.to_string()
    } else {
        canonical_json_string(input)
    };

    let mut hasher = Sha256::new();
    hasher.update(tool.as_bytes());
    hasher.update([0u8]);
    hasher.update(command_or_input.as_bytes());
    let digest = hasher.finalize();

    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Some(hex)
}

/// Deterministic JSON serialization with sorted object keys (independent of `preserve_order`).
fn canonical_json_string(val: &Value) -> String {
    match val {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let mut out = String::from("{");
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let key_json = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_string());
                out.push_str(&key_json);
                out.push(':');
                out.push_str(&canonical_json_string(v));
            }
            out.push('}');
            out
        }
        Value::Array(arr) => {
            let mut out = String::from("[");
            for (idx, v) in arr.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json_string(v));
            }
            out.push(']');
            out
        }
        _ => serde_json::to_string(val).unwrap_or_else(|_| "null".to_string()),
    }
}

fn extract_batch_tool_calls(obj: &Map<String, Value>) -> (Vec<String>, Vec<(String, String)>) {
    let mut ids = Vec::new();
    let mut hashes = Vec::new();
    if let Some(calls) = obj.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let Some(call_obj) = call.as_object() else {
                continue;
            };
            if let Some(id) = get_str(call_obj, "tool_use_id") {
                if let Some(h) = compute_corr_hash(
                    get_str(call_obj, "tool_name").as_deref(),
                    call_obj.get("tool_input"),
                ) {
                    hashes.push((id.clone(), h));
                }
                ids.push(id);
            }
        }
    }
    (ids, hashes)
}

fn extract_agent_id(obj: &Map<String, Value>) -> Option<String> {
    get_str(obj, "agent_id")
        .or_else(|| get_str(obj, "agentId"))
        .or_else(|| get_str(obj, "subagent_id"))
        .or_else(|| get_str(obj, "subagentId"))
        .or_else(|| {
            obj.get("agent")
                .and_then(Value::as_object)
                .and_then(|a| get_str(a, "id").or_else(|| get_str(a, "agent_id")))
        })
        .or_else(|| {
            obj.get("tool_response")
                .and_then(Value::as_object)
                .and_then(|r| get_str(r, "agentId").or_else(|| get_str(r, "agent_id")))
        })
}

fn extract_agent_type(obj: &Map<String, Value>) -> Option<String> {
    get_str(obj, "agent_type")
        .or_else(|| get_str(obj, "subagent_type"))
        .or_else(|| get_str(obj, "agentType"))
        .or_else(|| get_str(obj, "subagentType"))
        .or_else(|| {
            obj.get("agent").and_then(Value::as_object).and_then(|a| {
                get_str(a, "agent_type")
                    .or_else(|| get_str(a, "subagent_type"))
                    .or_else(|| get_str(a, "type"))
            })
        })
        .or_else(|| {
            obj.get("tool_input")
                .and_then(Value::as_object)
                .and_then(|t| get_str(t, "subagent_type").or_else(|| get_str(t, "agent_type")))
        })
        .or_else(|| {
            obj.get("tool_response")
                .and_then(Value::as_object)
                .and_then(|r| {
                    get_str(r, "agentType")
                        .or_else(|| get_str(r, "agent_type"))
                        .or_else(|| get_str(r, "subagent_type"))
                })
        })
}

fn detect_host_app_and_attended(
    provider: &str,
    event: &str,
    obj: &Map<String, Value>,
) -> (String, Option<bool>) {
    match provider {
        "grok" => ("cli".into(), Some(read_lower_env("GROK_AGENT_HOST_RUN_KIND").as_deref() != Some("headless"))),
        "claude_code" => detect_claude_host_and_attended(),
        "codex" => detect_codex_host_and_attended(event, obj),
        _ => ("unknown".to_string(), None),
    }
}

fn detect_claude_host_and_attended() -> (String, Option<bool>) {
    let entrypoint = std::env::var("CLAUDE_CODE_ENTRYPOINT")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let host_app = match entrypoint.as_deref() {
        Some(ep) if ep.contains("vscode") || ep.contains("ide") => "vscode",
        Some(ep) if ep.contains("desktop") || ep.contains("app") => "desktop",
        // Keep host_app = cli for `sdk-cli` per M2.md.
        Some(ep) if ep == "cli" || ep.starts_with("sdk-cli") => "cli",
        _ => "unknown",
    };

    let attended_env = std::env::var("CLAUDE_CODE_SESSION_ATTENDED")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase());

    let attended = match attended_env.as_deref() {
        Some("0") | Some("false") => Some(false),
        Some("1") | Some("true") => Some(true),
        _ => match entrypoint.as_deref() {
            Some(ep) if ep.starts_with("sdk-") => Some(false),
            Some(_) => Some(true),
            None => None,
        },
    };

    (host_app.to_string(), attended)
}

fn detect_codex_host_and_attended(event: &str, obj: &Map<String, Value>) -> (String, Option<bool>) {
    let mut host_app: Option<String> = None;
    let mut attended: Option<bool> = None;

    // 1. Explicit attended override env var.
    if let Some(val) = read_lower_env("CODEX_SESSION_ATTENDED")
        .or_else(|| read_lower_env("AOC_CODEX_ATTENDED"))
    {
        match val.as_str() {
            "0" | "false" => attended = Some(false),
            "1" | "true" => attended = Some(true),
            _ => {}
        }
    }

    // 2. Explicit client/surface hints from payload or Codex environment.
    let hints = [
        get_str(obj, "client").map(|s| s.to_ascii_lowercase()),
        read_lower_env("CODEX_CLIENT"),
        read_lower_env("CODEX_SURFACE"),
        read_lower_env("CODEX_INTERNAL_ORIGINATOR_OVERRIDE"),
    ];
    for hint in hints.into_iter().flatten() {
        if hint.contains("vscode") || hint.contains("ide") {
            host_app.get_or_insert_with(|| "vscode".to_string());
        } else if hint.contains("desktop")
            || hint.contains("aperitif")
            || hint.contains("chatgpt")
            || hint.contains("electron")
            || hint.contains("app")
        {
            host_app.get_or_insert_with(|| "desktop".to_string());
        } else if hint.contains("exec") {
            host_app.get_or_insert_with(|| "cli".to_string());
            attended.get_or_insert(false);
        } else if hint.contains("cli") || hint.contains("tui") {
            host_app.get_or_insert_with(|| "cli".to_string());
        }
    }

    if attended.is_none() {
        if let Some(ci) = read_lower_env("CODEX_CI") {
            if ci == "1" || ci == "true" {
                attended = Some(false);
            }
        }
    }

    // 3. Process ancestry probe (only on SessionStart / UserPromptSubmit so high-frequency
    //    tool hooks stay well under the <20 ms latency budget).
    if (host_app.is_none() || attended.is_none())
        && matches!(event, "SessionStart" | "UserPromptSubmit")
    {
        let (anc_host, anc_attended) = probe_codex_ancestry();
        if host_app.is_none() {
            host_app = anc_host;
        }
        if attended.is_none() {
            attended = anc_attended;
        }
    }

    // 4. VS Code terminal / extension environment fallback.
    if host_app.is_none() {
        let is_vscode_env = read_lower_env("TERM_PROGRAM").as_deref() == Some("vscode")
            || std::env::var_os("VSCODE_PID").is_some()
            || std::env::var_os("VSCODE_IPC_HOOK_CLI").is_some();
        if is_vscode_env {
            host_app = Some("vscode".to_string());
        }
    }

    (host_app.unwrap_or_else(|| "unknown".to_string()), attended)
}

/// Inspect ancestor processes of `aoc emit` to classify Codex surface (`cli`, `vscode`, `desktop`)
/// and headless execution (`codex exec` / `codex e` / `codex review` -> `attended = false`).
fn probe_codex_ancestry() -> (Option<String>, Option<bool>) {
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::OnlyIfNotSet),
    );

    let mut cur_pid = Pid::from_u32(std::process::id());
    let mut visited = HashSet::new();
    let mut saw_codex = false;
    let mut saw_exec = false;
    let mut saw_desktop = false;
    let mut saw_vscode = false;

    for _ in 0..16 {
        let Some(proc_info) = sys.process(cur_pid) else {
            break;
        };
        let Some(parent_pid) = proc_info.parent() else {
            break;
        };
        if !visited.insert(parent_pid) {
            break;
        }
        let Some(parent) = sys.process(parent_pid) else {
            break;
        };

        let name_raw = parent.name().to_string_lossy().to_ascii_lowercase();
        let name = name_raw.strip_suffix(".exe").unwrap_or(&name_raw);
        let cmd_parts: Vec<String> = parent
            .cmd()
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        let cmd_joined_lower = cmd_parts.join(" ").to_ascii_lowercase();

        // Check for Codex desktop app / Electron / ChatGPT Codex helper ancestors.
        if name.contains("aperitif")
            || name.contains("codex-desktop")
            || name.contains("codex desktop")
            || cmd_joined_lower.contains("codex.app")
            || cmd_joined_lower.contains("codex framework.framework")
            || cmd_joined_lower.contains("codex (aperitif)")
            || cmd_joined_lower.contains("chatgpt.app")
        {
            saw_desktop = true;
            saw_codex = true;
        }

        // Check for VS Code / Cursor host ancestors.
        if matches!(name, "code" | "code helper" | "cursor" | "cursor helper")
            || cmd_joined_lower.contains("visual studio code")
            || cmd_joined_lower.contains("microsoft vs code")
        {
            saw_vscode = true;
        }

        // Check for codex CLI / node-wrapped codex process and its subcommand.
        let is_codex_bin = name == "codex"
            || name == "codex-cli"
            || (matches!(name, "node" | "bun" | "deno")
                && cmd_parts.iter().skip(1).take(3).any(|a| {
                    let lower = a.to_ascii_lowercase();
                    let base = lower
                        .rsplit(|c| c == '/' || c == '\\')
                        .next()
                        .unwrap_or(&lower);
                    base == "codex"
                        || base == "codex.js"
                        || base == "codex.mjs"
                        || lower.contains("@openai/codex")
                }));

        if is_codex_bin {
            saw_codex = true;
            if let Some(sub) = extract_codex_subcommand(&cmd_parts) {
                match sub.as_str() {
                    "exec" | "e" | "review" => saw_exec = true,
                    "app-server" | "remote-control" | "app" => saw_desktop = true,
                    _ => {}
                }
            }
        }

        cur_pid = parent_pid;
    }

    let host_app = if saw_desktop {
        Some("desktop".to_string())
    } else if saw_vscode {
        Some("vscode".to_string())
    } else if saw_codex {
        Some("cli".to_string())
    } else {
        None
    };

    let attended = if saw_exec {
        Some(false)
    } else if saw_codex {
        Some(true)
    } else {
        None
    };

    (host_app, attended)
}

/// Extract the first Codex subcommand token from a `codex ...` or `node .../codex ...` argv.
fn extract_codex_subcommand(cmd: &[String]) -> Option<String> {
    if cmd.len() < 2 {
        return None;
    }
    let first_lower = cmd[0].to_ascii_lowercase();
    let first_base = first_lower
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or(&first_lower);
    let first_base = first_base.strip_suffix(".exe").unwrap_or(first_base);

    let mut idx = if matches!(first_base, "node" | "bun" | "deno") {
        // Skip runtime + script path.
        2
    } else {
        1
    };

    while idx < cmd.len() {
        let arg = cmd[idx].as_str();
        if arg == "--" {
            return None;
        }
        if matches!(
            arg,
            "-c" | "--config"
                | "-C"
                | "--cd"
                | "-m"
                | "--model"
                | "-p"
                | "--profile"
                | "-s"
                | "--sandbox"
                | "-a"
                | "--ask-for-approval"
                | "-i"
                | "--image"
                | "--add-dir"
                | "--enable"
                | "--disable"
        ) {
            idx += 2;
            continue;
        }
        if arg.starts_with('-') {
            idx += 1;
            continue;
        }
        return Some(arg.to_ascii_lowercase());
    }
    None
}

fn read_lower_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn detect_provider_version(provider: &str, obj: &Map<String, Value>) -> Option<String> {
    if let Some(v) = get_str(obj, "provider_version").or_else(|| get_str(obj, "version")) {
        return Some(v);
    }
    match provider {
        "claude_code" => std::env::var("CLAUDE_CODE_VERSION")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        "grok" => read_lower_env("GROK_VERSION"),
        "codex" => std::env::var("CODEX_VERSION")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

fn get_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[test]
fn stop_failure_distinguishes_explicit_limits_from_ambiguous_throttles() {
    use crate::core::accounts::Limit::*;
    for (error, detail, message, expected) in [
        ("server_error", "529 overloaded", "", None),
        (
            "rate_limit",
            "429 Too Many Requests",
            "API Error: Rate limit reached",
            Some(Refresh),
        ),
        (
            "rate_limit",
            "usage limit exceeded for requests per minute",
            "",
            Some(Refresh),
        ),
        ("rate_limit", "", "You've hit your weekly limit", Some(Week)),
        ("rate_limit", "5-hour limit reached", "", Some(Session)),
        (
            "rate_limit",
            "",
            "You've hit your limit · resets at noon",
            Some(Usage),
        ),
    ] {
        let input = serde_json::json!({
            "error": error, "error_details": detail, "last_assistant_message": message,
        });
        assert_eq!(stop_limit(input.as_object().unwrap()), expected);
    }
}

#[test]
fn throttle_does_not_turn_assistant_prose_into_a_stop() {
    use crate::core::accounts::Limit;
    for message in [
        "We should test the weekly limit and session limit on a plain 429.",
        "You've hit your weekly limit is an example banner.",
        "You've hit your weekly limit\nThis is an example.",
        &format!("You've hit your limit · resets {}", "x".repeat(240)),
    ] {
        let input = serde_json::json!({
            "error": "rate_limit", "error_details": "429 Too Many Requests",
            "last_assistant_message": message,
        });
        assert_eq!(stop_limit(input.as_object().unwrap()), Some(Limit::Refresh));
    }
}

#[test]
fn claude_stop_failure_keeps_the_same_message_preview_as_stop() {
    let input = serde_json::json!({
        "last_assistant_message": "Ran the tests.\n\n~~~\n\nCheck the last case.",
        "error": "rate_limit", "provider_version": "test",
    });
    let preview = |event| {
        let record = build_inbox_record("claude", event, input.as_object().unwrap(), 0);
        serde_json::from_str::<Value>(&record.fields_json).unwrap()["last_message"].clone()
    };
    assert!(preview("Stop").is_string());
    assert_eq!(preview("StopFailure"), preview("Stop"));
}

#[cfg(test)]
mod tests {
    use super::parent_ref;

    #[test]
    fn a_parent_is_sent_only_when_it_is_an_id() {
        let send = |id: &str| parent_ref(&Some("claude_code".into()), &Some(id.into())).map(|p| p.id);
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        assert_eq!(send(id).as_deref(), Some(id));
        for bad in ["", "/home/someone/secret", "a b", &"x".repeat(65)] {
            assert_eq!(send(bad), None);
        }
    }
}

#[cfg(test)]
mod grok_tests {
    use super::*;
    use crate::adapters::{process_inbox_with_limits, store::adapter_state_get};
    use crate::outbox::schema::open_db;
    use serde_json::json;

    #[test]
    fn claude_compatibility_runs_are_dropped_or_routed_before_address_handling() {
        for installed in [true, false] {
            let route = |name, marker| hook_provider(name, Some("child"), marker, || installed);
            assert_eq!(route("claude_code", Some("child")), (!installed).then_some("grok"));
            assert_eq!(route("claude_code", Some("parent")), Some("claude_code"));
            assert_eq!(route("claude_code", None), Some("claude_code"));
            assert_eq!(route("grok", Some("child")), Some("grok"));
            assert_eq!(route("grok", None), None);
            assert_eq!(route("codex", Some("child")), Some("codex"));
        }
    }

    #[test]
    fn late_grok_hooks_cannot_reset_or_complete_a_newer_turn() {
        let conn = open_db(Path::new(":memory:")).unwrap();
        let send = |provider: &str, at: i64, event: &str, mut fields: Value| {
            fields["session_id"] = json!("s");
            conn.execute("INSERT INTO hook_inbox (received_at, provider, event, fields_json)
                VALUES (?1, ?2, ?3, ?4)", rusqlite::params![at, provider, event, fields.to_string()]).unwrap();
            process_inbox_with_limits(&conn, |_, _| unreachable!()).unwrap();
        };
        let state = |provider| serde_json::from_str::<Value>(&adapter_state_get(&conn, provider, "s").unwrap().unwrap()).unwrap();
        for provider in ["grok", "claude_code"] {
            send(provider, 200, "UserPromptSubmit", json!({"prompt_id":"new"}));
            send(provider, 201, "PreToolUse", json!({"tool_use_id":"a"}));
            if provider == "grok" {
                send(provider, 202, "Notification", json!({"notification_type":"permission_prompt"}));
            } else {
                send(provider, 202, "PermissionRequest", json!({"tool_use_id":"a"}));
            }
            send(provider, 100, "SessionStart", json!({}));
        }
        assert!(state("claude_code")["current_turn_id"].is_null());
        send("grok", 200, "SessionStart", json!({}));
        let current = state("grok");
        assert_eq!(current["current_turn_id"], "new");
        assert_eq!(current["pending_tools"][0]["tool_use_id"], "a");
        assert_eq!(current["open_permissions"][0]["tool_use_id"], "a");
        let count = |kind: &str| conn.query_row(
            "SELECT count(*) FROM outbox WHERE type=?1 AND json_extract(body,'$.session.provider')='grok'",
            [kind], |r| r.get::<_, i64>(0),
        ).unwrap();
        assert_eq!(count("session.started"), 3);
        send("grok", 203, "PostToolUse", json!({"tool_use_id":"a"}));
        for kind in ["idle_prompt", "permission_prompt"] {
            send("grok", 199, "Notification", json!({"notification_type":kind}));
        }
        assert_eq!(count("turn.completed"), 0);
        assert_eq!(count("permission.requested"), 1);
        send("grok", 204, "Notification", json!({"notification_type":"permission_prompt"}));
        assert_eq!(count("permission.requested"), 2);
        send("grok", 205, "Stop", json!({"prompt_id":"new"}));
        assert_eq!(count("turn.completed"), 1);
        send("grok", 206, "UserPromptSubmit", json!({"prompt_id":"next"}));
        send("grok", 207, "Notification", json!({"notification_type":"idle_prompt"}));
        assert_eq!(count("turn.completed"), 2);
    }

    #[test]
    fn repeated_grok_permission_covers_all_tools_pending_at_either_alert() {
        for (concurrent, repeat_early) in [(true, false), (false, false), (false, true)] {
            let conn = open_db(Path::new(":memory:")).unwrap();
            let send = |event: &str, mut fields: Value| {
                fields["session_id"] = json!("s");
                conn.execute("INSERT INTO hook_inbox (received_at, provider, event, fields_json)
                    VALUES ('1000', 'grok', ?1, ?2)", rusqlite::params![event, fields.to_string()]).unwrap();
                process_inbox_with_limits(&conn, |_, _| unreachable!()).unwrap();
            };
            let ask = || send("Notification", json!({"notification_type":"permission_prompt"}));
            let last = || conn.query_row("SELECT body FROM outbox ORDER BY seq DESC LIMIT 1", [],
                |r| r.get::<_, String>(0)).map(|s| serde_json::from_str::<Value>(&s).unwrap()).unwrap();
            send("UserPromptSubmit", json!({"prompt_id":"turn"}));
            if concurrent {
                send("PreToolUse", json!({"tool_use_id":"a"}));
                send("PreToolUse", json!({"tool_use_id":"b"}));
            }
            ask();
            let request = last()["payload"]["request_id"].clone();
            assert!(request.is_string());
            if concurrent {
                send("PostToolUse", json!({"tool_use_id":"a"}));
                assert!(last()["payload"]["resolved_request_id"].is_null());
            }
            if repeat_early {
                ask();
            }
            send("PreToolUse", json!({"tool_use_id":"c"}));
            if repeat_early {
                send("PreToolUse", json!({"tool_use_id":"later"}));
            } else {
                ask();
            }
            assert_eq!(last()["type"], "tool.started");
            if concurrent {
                send("PostToolUse", json!({"tool_use_id":"b"}));
                assert!(last()["payload"]["resolved_request_id"].is_null());
            }
            send("PostToolUse", json!({"tool_use_id":"c"}));
            assert_eq!(last()["payload"]["resolved_request_id"], request);
        }
    }

    #[test]
    fn resume_and_idle_recover_a_headless_turn_with_concurrent_tools() {
        let conn = open_db(Path::new(":memory:")).unwrap();
        let send = |event: &str, mut fields: Value| {
            fields["session_id"] = json!("s");
            fields["agent_pid"] = json!(123);
            fields["agent_pid_start"] = json!(456);
            fields["attended"] = json!(false);
            conn.execute("INSERT INTO hook_inbox (received_at, provider, event, fields_json)
                VALUES ('1000', 'grok', ?1, ?2)", rusqlite::params![event, fields.to_string()]).unwrap();
            process_inbox_with_limits(&conn, |_, _| unreachable!()).unwrap();
        };
        let state = || serde_json::from_str::<Value>(&adapter_state_get(&conn, "grok", "s").unwrap().unwrap()).unwrap();
        send("SessionStart", json!({}));
        send("SessionEnd", json!({}));
        send("UserPromptSubmit", json!({"prompt_id":"late"}));
        assert!(state()["current_turn_id"].is_null());
        send("SessionStart", json!({"source":"load"}));
        send("UserPromptSubmit", json!({"prompt_id":"resumed"}));
        // All these hooks share the submission timestamp. Only the untagged idle loses the tie.
        send("Notification", json!({"notification_type":"idle_prompt"}));
        assert_eq!(state()["current_turn_id"], "resumed");
        for id in ["one", "two"] {
            send("PreToolUse", json!({"tool_use_id":id}));
        }
        let ask = || send("Notification", json!({"notification_type":"permission_prompt"}));
        ask();
        ask();
        send("PreToolUse", json!({"tool_use_id":"later"}));
        for id in ["other", "one"] {
            send("PostToolUse", json!({"tool_use_id":id}));
            assert_eq!(state()["open_permissions"].as_array().unwrap().len(), 1);
        }
        send("PermissionDenied", json!({"tool_use_id":"two"}));
        assert_eq!(state()["open_permissions"], json!([]));
        ask();
        assert_eq!(state()["open_permissions"][0]["tool_use_id"], "later");
        assert_eq!(state()["current_turn_id"], "resumed");
        send("Notification", json!({"notification_type":"idle_prompt","prompt_id":"resumed"}));
        assert!(state()["current_turn_id"].is_null());
        assert_eq!(state()["open_permissions"], json!([]));
        send("UserPromptSubmit", json!({"prompt_id":"plan"}));
        ask();
        send("PostToolUse", json!({"tool_use_id":"unrelated"}));
        assert_eq!(state()["open_permissions"].as_array().unwrap().len(), 1);
        send("Stop", json!({"prompt_id":"plan"}));
        assert_eq!(state()["open_permissions"], json!([]));
    }

    #[test]
    fn grok_turns_permissions_and_shutdown_are_isolated() {
        let dir = std::env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        let project = dir.join("sample");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let db = dir.join("aoc.db");
        let conn = open_db(&db).unwrap();
        let mut now = 1_800_000_000_000;
        let mut send = |event: &str, mut body: Value| {
            body["session_id"] = json!("session");
            body["hook_event_name"] = json!(event);
            body["cwd"] = json!(project);
            body["version"] = json!("2.0.31");
            now += 100;
            assert!(emit_payload(&db, "grok", event, body.as_object().unwrap(), now));
        };
        send("SessionStart", json!({"source":"new"}));
        send(
            "UserPromptSubmit",
            json!({"promptId":"turn","prompt":"Run the tests"}),
        );
        let tool = json!({"tool_name":"run_terminal_command", "tool_use_id":"call-1\nfc_2",
            "tool_input":{"command":"private-command"}, "tool_response":{"output":"private-result"}});
        send("UserPromptSubmit", json!({"subagentType":"reviewer","promptId":"child"}));
        send("PreToolUse", json!({"agent_type":"reviewer","tool_use_id":"child"}));
        send("PreToolUse", tool.clone());
        send(
            "Notification",
            json!({"notificationType":"permission_prompt","message":"private-prompt"}),
        );
        send("PostToolUse", tool.clone());
        send(
            "SubagentStart",
            json!({"subagentId":"worker","subagentType":"reviewer"}),
        );
        send("SubagentStop", json!({"subagentId":"worker","promptId":"child"}));
        send("Notification", json!({"notificationType":"idle_prompt","subagentType":"reviewer"}));
        send("SessionEnd", json!({"subagentType":"reviewer"}));
        send(
            "Stop",
            json!({"reason":"end_turn","promptId":"turn","last_assistant_message":"All done",
            "backgroundTasks":[{"id":"job","type":"shell","command":"private-command"}]}),
        );
        send("Notification", json!({"notification_type":"permission_prompt"}));
        send("Notification", json!({"notification_type":"idle_prompt"}));
        send("Notification", json!({"notification_type":"task_complete"}));
        let drain = || while process_inbox_with_limits(&conn, |_, _| panic!("Claude limit")).unwrap() > 0 {};
        drain();
        let bg = adapter_state_get(&conn, "bg:grok", "session").unwrap().unwrap();
        assert!(bg.contains("job") && !bg.contains("private-"));
        send("UserPromptSubmit", json!({"promptId":"second"}));
        send("Stop", json!({"reason":"end_turn","promptId":"turn","last_assistant_message":"stale","backgroundTasks":[]}));
        send("Notification", json!({"promptId":"turn","notification_type":"permission_prompt"}));
        send("Notification", json!({"promptId":"turn","notification_type":"idle_prompt"}));
        drain();
        let bg = adapter_state_get(&conn, "bg:grok", "session").unwrap().unwrap();
        assert!(bg.contains("job") && !bg.contains("stale"));
        send("Notification", json!({"notification_type":"permission_prompt"}));
        send("PermissionDenied", tool);
        send(
            "StopCancelled",
            json!({"promptId":"second","reason":"user_interrupt"}),
        );
        send("UserPromptSubmit", json!({"promptId":"third"}));
        send(
            "StopFailure",
            json!({"promptId":"third","error":"rate_limit","error_details":"private-error"}),
        );
        send("StopCancelled", json!({"promptId":"second"}));
        send("SessionEnd", json!({"reason":"shutdown"}));
        send(
            "Stop",
            json!({"reason":"shutdown","last_assistant_message":"private-shutdown"}),
        );
        drain();
        assert!(adapter_state_get(&conn, "claude_code", "session")
            .unwrap()
            .is_none());
        let state = adapter_state_get(&conn, "grok", "session").unwrap().unwrap();
        assert!(state.contains("\"open_permissions\":[]"));
        let mut stmt = conn.prepare("SELECT body FROM outbox ORDER BY seq").unwrap();
        let rows: Vec<Value> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| serde_json::from_str(&r.unwrap()).unwrap())
            .collect();
        assert!(rows
            .iter()
            .all(|r| r["session"]["provider"] == "grok" && !r.to_string().contains("private-")));
        let types: Vec<_> = rows.iter().map(|r| r["type"].as_str().unwrap()).collect();
        assert_eq!(
            types,
            [
                "session.started",
                "turn.started",
                "tool.started",
                "permission.requested",
                "tool.completed",
                "subagent.started",
                "subagent.completed",
                "turn.completed",
                "turn.started",
                "permission.requested",
                "tool.failed",
                "turn.interrupted",
                "turn.started",
                "turn.failed",
                "session.ended",
                "session.context"
            ]
        );
        assert_eq!(rows[0]["payload"]["host_app"], "cli");
        assert_eq!(rows[0]["payload"]["project"], "sample");
        assert_eq!(rows[0]["payload"]["branch"], "main");
        assert_eq!(rows[0]["source"]["provider_version"], "2.0.31");
        assert_eq!(rows[2]["turn_id"], "turn");
        assert_eq!(rows[2]["payload"]["tool_label"], "Shell");
        let id = &rows[2]["payload"]["tool_use_id"];
        assert!(!id.as_str().unwrap().contains('\n'));
        assert_eq!(&rows[3]["payload"]["tool_use_id"], id);
        assert_eq!(&rows[4]["payload"]["tool_use_id"], id);
        assert_eq!(rows[6]["payload"]["agent_type"], "reviewer");
        assert_eq!(rows[6]["turn_id"], "turn");
        assert_eq!(
            rows[10]["payload"]["resolved_request_id"],
            rows[9]["payload"]["request_id"]
        );
        assert_eq!(rows[11]["turn_id"], "second");
        assert!(rows[15].to_string().contains("All done"));
        drop(stmt);
        drop(conn);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
