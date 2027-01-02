//! Claude Code inbox normalization and local correlation (`plans/protocol-v0.md` §3, §10).
//!
//! Turns allowlisted `hook_inbox` rows for `provider = "claude_code"` into v0
//! `WireEvent`s using per-session `adapter_state` for:
//! - `prompt_id` → `turn_id`
//! - `PermissionRequest` → latest unmatched `PreToolUse` in the same session/turn with
//!   the same `corr_hash` → `tool_use_id` (`correlation = matched_pre_tool`), else `ambiguous`
//! - Opaque `request_id` assignment on `permission.requested` with reuse across identical
//!   repeated requests (M1 carryover #6)
//! - Unbound permissions (BL #6): when a permission was raised without a matched `PreToolUse`,
//!   bind it on `PostToolUse` / `PostToolUseFailure` / `PostToolBatch` if matched unambiguously
//!   by `(session, turn, corr_hash)` (emits additive `resolved_request_id` / `resolved_request_ids`).
//! - `attended` detection sent on both real `SessionStart` and synthesized `observed` starts.
//! - Subagent type tracking across `PreToolUse(Agent)` / `SubagentStart` / `SubagentStop`.

use std::collections::HashMap;

use aoc_protocol::wire::{
    TurnStartedPayload, HostApp, PermissionCorrelation, PermissionRequestedPayload, SessionEndedPayload,
    SessionStartedPayload, SubagentPayload, ToolBatchCompletedPayload, ToolCompletedPayload,
    ToolFailedPayload, ToolStartedPayload, TurnCompletedPayload, TurnFailedPayload, WireEvent,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::emit::AllowlistedHookFields;
use super::store::{self, EnqueueMeta, InboxRow};

const MAX_PENDING_TOOLS: usize = 64;
const MAX_OPEN_PERMISSIONS: usize = 64;

/// Persisted per-session correlation state stored in `adapter_state`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ClaudeSessionState {
    #[serde(default)]
    current_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grok_submitted_at_ms: Option<i64>,
    #[serde(default)]
    pending_tools: Vec<PendingTool>,
    #[serde(default)]
    open_permissions: Vec<OpenPermission>,
    /// Map of active `agent_id` -> known `agent_type` so `SubagentStop` never falls back to `unknown`
    /// when only `SubagentStart` or `PreToolUse(Agent)` carried the type.
    #[serde(default)]
    active_subagents: HashMap<String, String>,
    /// Whether a `session.started` (real or synthesized) has been emitted for this session.
    #[serde(default)]
    announced: bool,
    /// Explicit headless classification from the hook environment, when available.
    #[serde(default)]
    attended: Option<bool>,
    #[serde(default)]
    ended_process: Option<(u32, u64)>,
}

impl ClaudeSessionState {
    fn load(conn: &Connection, provider: &str, session_id: &str) -> Result<Self, String> {
        Ok(store::adapter_state_get(conn, provider, session_id)?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default())
    }

    fn save(&self, conn: &Connection, provider: &str, session_id: &str) -> Result<(), String> {
        let json = serde_json::to_string(self)
            .map_err(|e| format!("serialize ClaudeSessionState: {e}"))?;
        store::adapter_state_put(conn, provider, session_id, &json)
    }

    fn clear_turn(&mut self) -> Option<String> {
        self.grok_submitted_at_ms = None;
        self.pending_tools.clear();
        self.open_permissions.clear();
        self.current_turn_id.take()
    }
}

/// Called inside the transaction that retires the tracked process.
pub(super) fn end_if_headless(
    conn: &Connection,
    session_id: &str,
    process: (u32, u64),
    meta: EnqueueMeta,
) -> Result<bool, String> {
    let Some(provider) = meta.provider.clone() else { return Ok(false) };
    let mut state = ClaudeSessionState::load(conn, &provider, session_id)?;
    if !state.announced
        || state.attended != Some(false)
        || state.ended_process.is_some_and(|ended| super::background::same_process(ended, process))
    {
        return Ok(false);
    }
    let turn_id = state.clear_turn();
    state.active_subagents.clear();
    state.announced = false;
    state.ended_process = Some(process);
    super::background::enqueue_process_end(conn, meta, turn_id)?;
    state.save(conn, &provider, session_id)?;
    Ok(true)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingTool {
    tool_use_id: String,
    tool_name: String,
    turn_id: Option<String>,
    corr_hash: Option<String>,
    started_at_ms: i64,
    #[serde(default)]
    matched_permission: bool,
    #[serde(default)]
    subagent_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OpenPermission {
    turn_id: Option<String>,
    tool_name: String,
    corr_hash: Option<String>,
    tool_use_id: Option<String>,
    request_id: String,
}

/// Normalize one Claude Code or Grok inbox row and enqueue any resulting wire event(s).
pub fn normalize_and_enqueue(conn: &Connection, row: &InboxRow) -> Result<usize, String> {
    let mut fields: AllowlistedHookFields =
        serde_json::from_str(&row.record.fields_json).unwrap_or_default();

    let Some(session_id) = fields.session_id.clone().filter(|s| !s.is_empty()) else {
        tracing::debug!(
            row_id = row.id,
            event = %row.record.event,
            "skipping hook row without session_id"
        );
        return Ok(0);
    };

    let grok = row.record.provider == "grok";
    let provider = if grok { "grok" } else { "claude_code" };
    let mut state = ClaudeSessionState::load(conn, provider, &session_id)?;

    let mut state_dirty = false;
    let mut event_name = row.record.event.as_str();
    let predates_turn = grok && state.grok_submitted_at_ms.is_some_and(|t| row.record.received_at_ms < t);
    let ties_submit = grok && state.grok_submitted_at_ms == Some(row.record.received_at_ms);
    if grok {
        // Only root submissions set the turn. Late hooks must not even change context.
        if matches!(event_name, "Stop" | "StopFailure" | "StopCancelled" | "Notification" | "SessionEnd")
            && fields.prompt_id.is_some() && fields.prompt_id != state.current_turn_id
        {
            return Ok(0);
        }
        // On a tie, keep a possible approval request but don't let an old idle end the turn.
        if event_name == "Notification" && fields.prompt_id.is_none()
            && (predates_turn || (ties_submit && fields.notification_type.as_deref() == Some("idle_prompt")))
        {
            return Ok(0);
        }
        if event_name != "UserPromptSubmit" {
            fields.prompt_id = None;
        }
        if event_name == "SessionStart" && matches!(fields.source.as_deref(), Some("load" | "resume")) {
            state.ended_process = None;
        }
        if event_name == "Notification" {
            if state.current_turn_id.is_none() {
                return Ok(0);
            }
            event_name = match fields.notification_type.as_deref() {
                Some("permission_prompt") => "PermissionRequest",
                Some("idle_prompt") => "Stop",
                _ => return Ok(0),
            };
        }
        if event_name == "PermissionDenied" {
            event_name = "PostToolUseFailure";
        }
        if matches!(event_name, "PermissionRequest" | "PostToolUseFailure") && fields.tool_use_id.is_none() {
            let unbound = state.open_permissions.iter().any(|p| p.tool_use_id.is_none());
            if event_name == "PermissionRequest" && (unbound || state.pending_tools.len() != 1) {
                // One unbound permission covers the calls pending at the alert.
                fields.tool_name = None;
                for tool in &mut state.pending_tools {
                    tool.matched_permission = true;
                }
                if unbound {
                    state.save(conn, provider, &session_id)?;
                    return Ok(0);
                }
            } else if let [tool] = state.pending_tools.as_slice() {
                fields.tool_use_id = Some(tool.tool_use_id.clone());
                fields.tool_name = Some(tool.tool_name.clone());
            } else if state.pending_tools.is_empty() {
                if let [open] = state.open_permissions.as_slice() {
                    fields.tool_use_id = Some(open.tool_use_id.clone().unwrap_or_else(|| open.request_id.clone()));
                }
            }
        }
        if let Some(name) = fields.tool_name.as_mut() {
            *name = match name.as_str() {
                "run_terminal_command" => "Shell",
                "read_file" => "Read",
                "write_file" => "Write",
                "search_replace" => "Edit",
                "grep" => "Grep",
                "list_dir" => "List",
                "web_search" => "WebSearch",
                "spawn_subagent" => "Agent",
                other => other,
            }.into();
        }
    }
    let mut emitted: Vec<(WireEvent, Option<String>)> = Vec::new();

    let process = fields.agent_pid.zip(fields.agent_pid_start);
    if process
        .zip(state.ended_process)
        .is_some_and(|(now, ended)| super::background::same_process(now, ended))
        || (!state.announced && state.attended == Some(false) && event_name != "SessionStart"
            && (state.ended_process.is_none() || process.is_none()))
    {
        return Ok(0);
    }
    if grok {
        super::observe_background(conn, row);
    }
    if (event_name == "SessionStart" || !state.announced || fields.attended.is_some())
        && fields.attended != state.attended
    {
        state.attended = fields.attended;
        state_dirty = true;
    }

    // First sighting of a session that started before AOC was watching (hooks installed
    // or observer started mid-session): announce it with locally derived project, branch,
    // host_app, and attended status so headless rules apply even on observed starts.
    if !state.announced && event_name != "SessionStart" && event_name != "SessionEnd" {
        emitted.push((
            WireEvent::SessionStarted(SessionStartedPayload {
                project: fields
                    .project
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                branch: fields.branch.clone(),
                host_app: parse_host_app(fields.host_app.as_deref()),
                source: "observed".to_string(),
                attended: fields.attended,
                parent: super::emit::parent_ref(&fields.parent_provider, &fields.parent_session_id),
            }),
            None,
        ));
        state.announced = true;
        state_dirty = true;
    }

    match event_name {
        "SessionStart" => {
            state.announced = true;
            if !predates_turn && !ties_submit {
                state.clear_turn();
                state.active_subagents.clear();
            }
            state_dirty = true;

            let payload = SessionStartedPayload {
                project: fields.project.unwrap_or_else(|| "unknown".to_string()),
                branch: fields.branch,
                host_app: parse_host_app(fields.host_app.as_deref()),
                source: fields.source.unwrap_or_else(|| "startup".to_string()),
                attended: fields.attended,
                parent: super::emit::parent_ref(&fields.parent_provider, &fields.parent_session_id),
            };
            emitted.push((WireEvent::SessionStarted(payload), None));
        }

        "SessionEnd" => {
            state.clear_turn();
            state.active_subagents.clear();
            if state.attended == Some(false) {
                state.announced = false;
                state.ended_process = process;
            }
            state_dirty = true;

            let payload = SessionEndedPayload {
                reason: fields.reason.unwrap_or_else(|| "other".to_string()),
            };
            emitted.push((WireEvent::SessionEnded(payload), None));
        }

        "UserPromptSubmit" => {
            let turn_id = fields.prompt_id.clone();
            state.current_turn_id = turn_id.clone();
            state.grok_submitted_at_ms = grok.then_some(row.record.received_at_ms);
            state.pending_tools.clear();
            state.open_permissions.clear();
            state_dirty = true;

            let by_agent = fields.agent_wake.then_some(true);
            emitted.push((WireEvent::TurnStarted(TurnStartedPayload { by_agent }), turn_id));
        }

        "Stop" => {
            let turn_id = fields.prompt_id.or(state.clear_turn());
            state_dirty = true;

            // Excerpts remain null until the M4 local opt-in.
            emitted.push((
                WireEvent::TurnCompleted(TurnCompletedPayload { excerpt: None }),
                turn_id,
            ));
        }

        "StopCancelled" if grok => {
            let turn_id = fields.prompt_id.or(state.clear_turn());
            state_dirty = true;
            emitted.push((WireEvent::TurnInterrupted(aoc_protocol::wire::EmptyPayload {}), turn_id));
        }

        "StopFailure" => {
            let turn_id = fields.prompt_id.or(state.clear_turn());
            state_dirty = true;

            emitted.push((
                WireEvent::TurnFailed(TurnFailedPayload {
                    reason: fields.reason,
                }),
                turn_id,
            ));
        }

        "PreToolUse" => {
            let turn_id = resolve_turn_id(&mut state, &mut state_dirty, fields.prompt_id);
            if let Some(tool_use_id) = fields.tool_use_id {
                let tool_label = normalize_tool_label(fields.tool_name.as_deref());
                let subagent_type = if tool_label == "Agent" {
                    fields.agent_type.clone()
                } else {
                    None
                };
                state.pending_tools.push(PendingTool {
                    tool_use_id: tool_use_id.clone(),
                    tool_name: tool_label.clone(),
                    turn_id: turn_id.clone(),
                    corr_hash: row.record.corr_hash.clone(),
                    started_at_ms: row.record.received_at_ms,
                    matched_permission: grok
                        && state.open_permissions.iter().any(|p| p.tool_use_id.is_none())
                        && !state.pending_tools.iter().any(|t| t.matched_permission),
                    subagent_type,
                });
                if state.pending_tools.len() > MAX_PENDING_TOOLS {
                    let excess = state.pending_tools.len() - MAX_PENDING_TOOLS;
                    state.pending_tools.drain(0..excess);
                }
                state_dirty = true;

                emitted.push((
                    WireEvent::ToolStarted(ToolStartedPayload {
                        tool_use_id,
                        tool_label,
                    }),
                    turn_id,
                ));
            }
        }

        "PermissionRequest" => {
            let turn_id = resolve_turn_id(&mut state, &mut state_dirty, fields.prompt_id);
            let tool_label = normalize_tool_label(fields.tool_name.as_deref());
            let corr_hash = row.record.corr_hash.clone();

            let (tool_use_id, correlation, request_id) = correlate_permission(
                &mut state,
                &session_id,
                turn_id.as_deref(),
                &tool_label,
                fields.tool_use_id.as_deref(),
                corr_hash.as_deref(),
            );
            state_dirty = true;

            emitted.push((
                WireEvent::PermissionRequested(PermissionRequestedPayload {
                    tool_label,
                    tool_use_id,
                    correlation,
                    request_id: Some(request_id),
                }),
                turn_id,
            ));
        }

        "PostToolUse" | "PostToolUseFailure" => {
            let turn_id = resolve_turn_id(&mut state, &mut state_dirty, fields.prompt_id);
            if let Some(tool_use_id) = fields.tool_use_id {
                let settle_prompt = grok && (row.record.event == "PermissionDenied"
                    || state.pending_tools.iter().any(|t| t.tool_use_id == tool_use_id && t.matched_permission));
                let (fallback_dur, mut resolved_request_id) = resolve_terminal_tool(
                    &mut state,
                    &tool_use_id,
                    turn_id.as_deref(),
                    row.record.corr_hash.as_deref(),
                    row.record.received_at_ms,
                );
                if settle_prompt && !state.pending_tools.iter().any(|t| t.matched_permission) {
                    resolved_request_id = take_prompt(&mut state);
                }
                state_dirty = true;
                let duration_ms = fields.duration_ms.or(fallback_dur);
                let event = if event_name == "PostToolUse" {
                    WireEvent::ToolCompleted(ToolCompletedPayload {
                        tool_use_id, duration_ms, resolved_request_id,
                    })
                } else {
                    WireEvent::ToolFailed(ToolFailedPayload {
                        tool_use_id, duration_ms, resolved_request_id,
                    })
                };
                emitted.push((event, turn_id));
            }
        }

        "PostToolBatch" => {
            let turn_id = resolve_turn_id(&mut state, &mut state_dirty, fields.prompt_id);
            if !fields.tool_use_ids.is_empty() {
                let hash_by_id: HashMap<&str, &str> = fields
                    .batch_tool_hashes
                    .iter()
                    .map(|(id, h)| (id.as_str(), h.as_str()))
                    .collect();
                let mut resolved_request_ids = Vec::new();
                for id in &fields.tool_use_ids {
                    let (_, req_id) = resolve_terminal_tool(
                        &mut state,
                        id,
                        turn_id.as_deref(),
                        hash_by_id.get(id.as_str()).copied(),
                        row.record.received_at_ms,
                    );
                    if let Some(rid) = req_id {
                        if !resolved_request_ids.contains(&rid) {
                            resolved_request_ids.push(rid);
                        }
                    }
                }
                state_dirty = true;

                emitted.push((
                    WireEvent::ToolBatchCompleted(ToolBatchCompletedPayload {
                        tool_use_ids: fields.tool_use_ids,
                        resolved_request_ids,
                    }),
                    turn_id,
                ));
            }
        }

        "SubagentStart" => {
            let turn_id = resolve_turn_id(&mut state, &mut state_dirty, fields.prompt_id);
            if let Some(agent_id) = fields.agent_id {
                let resolved_type = fields
                    .agent_type
                    .or_else(|| {
                        state
                            .pending_tools
                            .iter()
                            .rev()
                            .find(|pt| pt.tool_name == "Agent" && pt.subagent_type.is_some())
                            .and_then(|pt| pt.subagent_type.clone())
                    })
                    .unwrap_or_else(|| "unknown".to_string());
                if resolved_type != "unknown" {
                    state
                        .active_subagents
                        .insert(agent_id.clone(), resolved_type.clone());
                    state_dirty = true;
                }
                emitted.push((
                    WireEvent::SubagentStarted(SubagentPayload {
                        agent_id,
                        agent_type: resolved_type,
                    }),
                    turn_id,
                ));
            }
        }

        "SubagentStop" => {
            let turn_id = resolve_turn_id(&mut state, &mut state_dirty, fields.prompt_id);
            if let Some(agent_id) = fields.agent_id {
                let remembered = state.active_subagents.remove(&agent_id);
                if remembered.is_some() {
                    state_dirty = true;
                }
                let resolved_type = fields
                    .agent_type
                    .or(remembered)
                    .unwrap_or_else(|| "unknown".to_string());
                emitted.push((
                    WireEvent::SubagentCompleted(SubagentPayload {
                        agent_id,
                        agent_type: resolved_type,
                    }),
                    turn_id,
                ));
            }
        }

        other => {
            tracing::debug!(
                row_id = row.id,
                event = other,
                "ignoring unmapped hook event in v0"
            );
        }
    }

    if !state_dirty && emitted.is_empty() {
        return Ok(0);
    }
    let tx = store::begin_write(conn).map_err(|e| format!("begin Claude hook: {e}"))?;
    if state_dirty {
        state.save(&tx, provider, &session_id)?;
    }

    let mut count = 0;
    for (wire_event, turn_id) in emitted {
        let meta = EnqueueMeta {
            source_kind: "agent_hook".to_string(),
            provider: Some(provider.to_string()),
            provider_version: fields.provider_version.clone(),
            session_id: Some(session_id.clone()),
            turn_id,
            occurred_at_ms: row.record.received_at_ms,
        };
        store::outbox_enqueue(&tx, wire_event, meta)?;
        count += 1;
    }
    tx.commit().map_err(|e| format!("commit Claude hook: {e}"))?;

    Ok(count)
}

// A notification can precede PreToolUse, or arrive while several tools are in flight.
fn take_prompt(state: &mut ClaudeSessionState) -> Option<String> {
    let pos = state.open_permissions.iter().position(|p| p.tool_use_id.is_none())?;
    Some(state.open_permissions.remove(pos).request_id)
}

fn resolve_turn_id(
    state: &mut ClaudeSessionState,
    dirty: &mut bool,
    prompt_id: Option<String>,
) -> Option<String> {
    if let Some(pid) = prompt_id {
        if state.current_turn_id.as_deref() != Some(pid.as_str()) {
            state.current_turn_id = Some(pid.clone());
            *dirty = true;
        }
        Some(pid)
    } else {
        state.current_turn_id.clone()
    }
}

/// Correlate a `PermissionRequest` against unmatched `PreToolUse` entries and open permissions.
///
/// Order of resolution:
/// 1. Exact `tool_use_id` on the hook payload (future-proof) -> `Exact`.
/// 2. Latest unmatched `PreToolUse` in the same session/turn with matching `corr_hash` -> `MatchedPreTool`.
/// 3. Identical repeated open permission in the same turn with matching `(tool_name, corr_hash)` ->
///    reuses its `request_id` (and `tool_use_id` if previously matched).
/// 4. Otherwise -> `Ambiguous` with deterministic opaque `request_id` stored for dedupe and BL #6.
fn correlate_permission(
    state: &mut ClaudeSessionState,
    session_id: &str,
    turn_id: Option<&str>,
    tool_label: &str,
    explicit_tool_use_id: Option<&str>,
    corr_hash: Option<&str>,
) -> (Option<String>, PermissionCorrelation, String) {
    // 1. Direct tool_use_id if present on the PermissionRequest payload itself.
    if let Some(tid) = explicit_tool_use_id {
        if let Some(existing) = state
            .open_permissions
            .iter()
            .rev()
            .find(|p| p.tool_use_id.as_deref() == Some(tid))
        {
            return (
                Some(tid.to_string()),
                PermissionCorrelation::Exact,
                existing.request_id.clone(),
            );
        }
        if let Some(pt) = state
            .pending_tools
            .iter_mut()
            .rev()
            .find(|pt| pt.tool_use_id == tid)
        {
            pt.matched_permission = true;
        }
        let req_id = make_request_id(session_id, turn_id, Some(tid), tool_label, corr_hash);
        push_open_permission(
            state,
            OpenPermission {
                turn_id: turn_id.map(String::from),
                tool_name: tool_label.to_string(),
                corr_hash: corr_hash.map(String::from),
                tool_use_id: Some(tid.to_string()),
                request_id: req_id.clone(),
            },
        );
        return (Some(tid.to_string()), PermissionCorrelation::Exact, req_id);
    }

    // 2. Match latest unmatched PreToolUse in the same session/turn with the same corr_hash.
    if let Some(hash) = corr_hash {
        if let Some(pt) = state.pending_tools.iter_mut().rev().find(|pt| {
            !pt.matched_permission
                && pt.turn_id.as_deref() == turn_id
                && pt.corr_hash.as_deref() == Some(hash)
        }) {
            pt.matched_permission = true;
            let matched_id = pt.tool_use_id.clone();
            let req_id = make_request_id(
                session_id,
                turn_id,
                Some(matched_id.as_str()),
                tool_label,
                Some(hash),
            );
            push_open_permission(
                state,
                OpenPermission {
                    turn_id: turn_id.map(String::from),
                    tool_name: tool_label.to_string(),
                    corr_hash: Some(hash.to_string()),
                    tool_use_id: Some(matched_id.clone()),
                    request_id: req_id.clone(),
                },
            );
            return (
                Some(matched_id),
                PermissionCorrelation::MatchedPreTool,
                req_id,
            );
        }
    }

    // 3. Check for identical repeated open permission request in the same turn (carryover #6).
    if let Some(existing) = state.open_permissions.iter().rev().find(|p| {
        p.turn_id.as_deref() == turn_id
            && p.tool_name == tool_label
            && p.corr_hash.as_deref() == corr_hash
    }) {
        let corr = if existing.tool_use_id.is_some() {
            PermissionCorrelation::MatchedPreTool
        } else {
            PermissionCorrelation::Ambiguous
        };
        return (
            existing.tool_use_id.clone(),
            corr,
            existing.request_id.clone(),
        );
    }

    // 4. Unmatched -> Ambiguous, with deterministic opaque request_id for fallback condition key.
    let req_id = make_request_id(session_id, turn_id, None, tool_label, corr_hash);
    push_open_permission(
        state,
        OpenPermission {
            turn_id: turn_id.map(String::from),
            tool_name: tool_label.to_string(),
            corr_hash: corr_hash.map(String::from),
            tool_use_id: None,
            request_id: req_id.clone(),
        },
    );
    (None, PermissionCorrelation::Ambiguous, req_id)
}

fn push_open_permission(state: &mut ClaudeSessionState, perm: OpenPermission) {
    state.open_permissions.push(perm);
    if state.open_permissions.len() > MAX_OPEN_PERMISSIONS {
        let excess = state.open_permissions.len() - MAX_OPEN_PERMISSIONS;
        state.open_permissions.drain(0..excess);
    }
}

/// Remove a completed/failed pending tool and resolve any matching permission.
///
/// For BL #6: if no permission was bound to `tool_use_id` at raise time, check whether
/// there is a unique unbound `OpenPermission` in the same `(turn_id, corr_hash)` with no
/// other concurrent pending tool sharing that `(turn_id, corr_hash)`. If unambiguous,
/// consume it and return its `request_id` so the server can clear the unbound condition.
fn resolve_terminal_tool(
    state: &mut ClaudeSessionState,
    tool_use_id: &str,
    turn_id: Option<&str>,
    corr_hash: Option<&str>,
    completed_at_ms: i64,
) -> (Option<u64>, Option<String>) {
    let mut duration_ms = None;
    let mut effective_hash = corr_hash.map(String::from);

    if let Some(pos) = state
        .pending_tools
        .iter()
        .rposition(|pt| pt.tool_use_id == tool_use_id)
    {
        let pt = state.pending_tools.remove(pos);
        if completed_at_ms >= pt.started_at_ms {
            duration_ms = Some((completed_at_ms - pt.started_at_ms) as u64);
        }
        if effective_hash.is_none() {
            effective_hash = pt.corr_hash;
        }
    }

    let before_perms = state.open_permissions.len();
    state
        .open_permissions
        .retain(|p| p.tool_use_id.as_deref() != Some(tool_use_id));
    let cleared_bound = state.open_permissions.len() < before_perms;

    if cleared_bound {
        return (duration_ms, None);
    }
    // BL #6: attempt unambiguous late binding by (turn_id, corr_hash).
    if let Some(hash) = effective_hash.as_deref() {
        let other_pending_same_hash = state
            .pending_tools
            .iter()
            .any(|pt| pt.turn_id.as_deref() == turn_id && pt.corr_hash.as_deref() == Some(hash));

        if !other_pending_same_hash {
            let matching_indices: Vec<usize> = state
                .open_permissions
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    p.tool_use_id.is_none()
                        && p.turn_id.as_deref() == turn_id
                        && p.corr_hash.as_deref() == Some(hash)
                })
                .map(|(i, _)| i)
                .collect();

            if matching_indices.len() == 1 {
                let perm = state.open_permissions.remove(matching_indices[0]);
                return (duration_ms, Some(perm.request_id));
            }
        }
    }

    (duration_ms, None)
}

/// Produce an opaque, stable request ID (`pr_<16-hex>`).
pub(crate) fn make_request_id(
    session_id: &str,
    turn_id: Option<&str>,
    tool_use_id: Option<&str>,
    tool_label: &str,
    corr_hash: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"aoc-perm-v1\0");
    hasher.update(session_id.as_bytes());
    hasher.update([0]);
    hasher.update(turn_id.unwrap_or("").as_bytes());
    hasher.update([0]);
    hasher.update(tool_use_id.unwrap_or("").as_bytes());
    hasher.update([0]);
    hasher.update(tool_label.as_bytes());
    hasher.update([0]);
    hasher.update(corr_hash.unwrap_or("").as_bytes());
    let digest = hasher.finalize();

    let mut out = String::from("pr_");
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(crate) fn parse_host_app(raw: Option<&str>) -> HostApp {
    match raw.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("cli") => HostApp::Cli,
        Some("vscode") => HostApp::Vscode,
        Some("desktop") => HostApp::Desktop,
        _ => HostApp::Unknown,
    }
}

fn normalize_tool_label(raw: Option<&str>) -> String {
    let Some(name) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Tool".to_string();
    };
    match name {
        "Task" => "Agent".to_string(),
        other => other.to_string(),
    }
}
