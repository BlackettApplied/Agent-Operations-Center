//! Fast, fail-open `aoc emit` hook ingress (`plans/protocol-v0.md` §1).
//!
//! Reads raw hook JSON from stdin, keeps ONLY the strict privacy allowlist,
//! derives local repo/branch and host_app, computes local-only `corr_hash` for
//! `PreToolUse` / `PermissionRequest`, and writes one row into `hook_inbox`
//! with a ~150 ms busy timeout.
//!
//! Contract:
//! - NEVER prints to stdout (Claude Code / Codex may parse hook stdout).
//! - On any failure, records a dropped event and exits 0.

use std::io::{self, Read};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::cli::EmitArgs;
use super::git_info::derive_git_info;
use super::store::{self, InboxRecord};

/// Short busy timeout for synchronous hook execution (<20 ms cold target).
pub const EMIT_BUSY_TIMEOUT_MS: u64 = 150;

/// Strict allowlisted fields stored in `hook_inbox.fields_json`.
///
/// Raw `prompt`, `tool_input`, `tool_response`, `last_assistant_message`,
/// `transcript_path`, `cwd`, and `permission_suggestions` are NEVER kept here.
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notification_type: Option<String>,
    /// Derived locally from `cwd` (repo/worktree dir name; never full path).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Derived locally from `.git/HEAD` (no subprocess).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Derived locally from provider env var (e.g. `CLAUDE_CODE_ENTRYPOINT`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_version: Option<String>,
}

/// Entry point for `aoc emit`. Always succeeds (fail-open) and never writes to stdout.
pub fn run_emit(args: EmitArgs) {
    let data_dir = store::resolve_data_dir(args.data_dir);
    let db_path = data_dir.join("aoc.db");

    let mut raw = String::new();
    if io::stdin().read_to_string(&mut raw).is_err() {
        store::record_dropped(&db_path, "inbox_busy");
        return;
    }

    let now_ms = now_epoch_ms();
    let provider = normalize_provider_name(&args.provider);
    let _ = emit_payload_str(&db_path, &provider, &args.event, &raw, now_ms);
}

/// Core emit logic accepting a raw stdin JSON string and explicit timestamp.
///
/// Always fails open (records drop on error, never panics, never writes to stdout).
pub fn emit_payload_str(
    db_path: &Path,
    provider: &str,
    event_arg: &str,
    raw_json: &str,
    received_at_ms: i64,
) -> bool {
    let cleaned = raw_json.trim().trim_start_matches('\u{feff}');
    let parsed: Value = match serde_json::from_str(cleaned) {
        Ok(v) => v,
        Err(_) => {
            store::record_dropped(db_path, "inbox_busy");
            return false;
        }
    };

    let Some(obj) = parsed.as_object() else {
        store::record_dropped(db_path, "inbox_busy");
        return false;
    };

    let record = build_inbox_record(provider, event_arg, obj, received_at_ms);
    if store::inbox_insert(db_path, EMIT_BUSY_TIMEOUT_MS, &record).is_err() {
        store::record_dropped(db_path, "inbox_busy");
        return false;
    }
    true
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
    let event = if !event_arg.trim().is_empty() {
        event_arg.trim().to_string()
    } else {
        hook_event_name
            .clone()
            .unwrap_or_else(|| "Unknown".to_string())
    };

    let cwd = get_str(obj, "cwd");
    let git_info = if cwd.is_some() {
        Some(derive_git_info(cwd.as_deref()))
    } else {
        None
    };

    let tool_name = get_str(obj, "tool_name");
    let corr_hash = if matches!(event.as_str(), "PreToolUse" | "PermissionRequest") {
        compute_corr_hash(tool_name.as_deref(), obj.get("tool_input"))
    } else {
        None
    };

    let tool_use_ids = extract_batch_tool_use_ids(obj);
    let reason = get_str(obj, "reason").or_else(|| get_str(obj, "error_type"));
    let host_app = Some(detect_host_app(&canonical_provider));
    let provider_version = detect_provider_version(&canonical_provider, obj);

    let fields = AllowlistedHookFields {
        session_id: get_str(obj, "session_id"),
        prompt_id: get_str(obj, "prompt_id"),
        turn_id: get_str(obj, "turn_id"),
        hook_event_name,
        source: get_str(obj, "source"),
        reason,
        permission_mode: get_str(obj, "permission_mode"),
        tool_name,
        tool_use_id: get_str(obj, "tool_use_id"),
        duration_ms: obj.get("duration_ms").and_then(Value::as_u64),
        agent_id: get_str(obj, "agent_id"),
        agent_type: get_str(obj, "agent_type"),
        tool_use_ids,
        notification_type: get_str(obj, "notification_type"),
        project: git_info.as_ref().map(|g| g.project.clone()),
        branch: git_info.and_then(|g| g.branch),
        host_app,
        provider_version,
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

fn extract_batch_tool_use_ids(obj: &Map<String, Value>) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(calls) = obj.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            if let Some(id) = call.get("tool_use_id").and_then(Value::as_str) {
                let trimmed = id.trim();
                if !trimmed.is_empty() {
                    ids.push(trimmed.to_string());
                }
            }
        }
    }
    ids
}

fn detect_host_app(provider: &str) -> String {
    if provider == "claude_code" {
        if let Ok(entrypoint) = std::env::var("CLAUDE_CODE_ENTRYPOINT") {
            let lower = entrypoint.trim().to_ascii_lowercase();
            if lower.contains("vscode") || lower.contains("ide") {
                return "vscode".to_string();
            }
            if lower == "cli" || lower.starts_with("sdk-cli") {
                return "cli".to_string();
            }
        }
    }
    "unknown".to_string()
}

fn detect_provider_version(provider: &str, obj: &Map<String, Value>) -> Option<String> {
    if let Some(v) = get_str(obj, "provider_version").or_else(|| get_str(obj, "version")) {
        return Some(v);
    }
    if provider == "claude_code" {
        if let Ok(v) = std::env::var("CLAUDE_CODE_VERSION") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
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
