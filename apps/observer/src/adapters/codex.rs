//! Codex native hook inbox normalization and local correlation (`plans/protocol-v0.md` §3, §10).
//!
//! Normalizes the 9 Codex native hooks:
//! - `SessionStart`      -> `session.started` (with `host_app` cli/vscode/desktop and `attended`)
//! - `UserPromptSubmit`  -> `turn.started` (`turn_id` is the turn)
//! - `PreToolUse`        -> `tool.started`
//! - `PermissionRequest` -> `permission.requested` (matched to latest unmatched `PreToolUse`
//!                          with same `(turn_id, corr_hash)`; identical duplicate requests
//!                          already open in the same turn are deduped locally)
//! - `PostToolUse`       -> `tool.completed` (clears matched permission or binds an unambiguous
//!                          unbound permission via BL #6 `resolved_request_id`)
//! - `SubagentStart`     -> `subagent.started` (keeps child `turn_id` separate; never overwrites
//!                          or sets parent `current_turn_id`)
//! - `SubagentStop`      -> `subagent.completed` (keeps child `turn_id` separate)
//! - `Stop`              -> `turn.completed` (also ends a headless session)
//! - `Interrupt`         -> `turn.interrupted` (retires turn & permissions with outcome `unknown`)

use aoc_protocol::wire::{
    EmptyPayload, TurnStartedPayload, PermissionCorrelation, PermissionRequestedPayload, SessionEndedPayload,
    SessionStartedPayload,
    SubagentPayload, ToolCompletedPayload, ToolStartedPayload, TurnCompletedPayload, WireEvent,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::claude::{make_request_id, parse_host_app};
use super::emit::AllowlistedHookFields;
use super::store::{self, EnqueueMeta, InboxRow};

const PROVIDER_CODEX: &str = "codex";
const MAX_PENDING_TOOLS: usize = 64;
const MAX_OPEN_PERMISSIONS: usize = 64;
const MAX_ACTIVE_SUBAGENTS: usize = 64;

/// Persisted per-session correlation state stored in `adapter_state`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CodexSessionState {
    /// Parent session's active turn ID ONLY. Never overwritten by child turn IDs from
    /// `SubagentStart` / `SubagentStop`.
    #[serde(default)]
    current_turn_id: Option<String>,
    #[serde(default)]
    pending_tools: Vec<PendingTool>,
    #[serde(default)]
    open_permissions: Vec<OpenPermission>,
    /// Active subagents with their child turn identities kept separate from the parent turn.
    #[serde(default)]
    active_subagents: Vec<ActiveSubagent>,
    /// Whether the current run has an unmatched `session.started` on the wire.
    #[serde(default)]
    announced: bool,
    /// Last known `attended` for this session. `Some(false)` (e.g. `codex exec`) makes `Stop`
    /// also end the session, because Codex has no SessionEnd hook and a headless run exits
    /// after its single turn.
    #[serde(default)]
    attended: Option<bool>,
    #[serde(default)]
    ended_process: Option<(u32, u64)>,
}

impl CodexSessionState {
    fn load(conn: &Connection, session_id: &str) -> Result<Self, String> {
        Ok(store::adapter_state_get(conn, PROVIDER_CODEX, session_id)?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default())
    }

    fn save(&self, conn: &Connection, session_id: &str) -> Result<(), String> {
        let json = serde_json::to_string(self)
            .map_err(|e| format!("serialize CodexSessionState: {e}"))?;
        store::adapter_state_put(conn, PROVIDER_CODEX, session_id, &json)
    }

    fn clear_turn(&mut self) -> Option<String> {
        self.pending_tools.clear();
        self.open_permissions.clear();
        self.current_turn_id.take()
    }
}

/// Whether this session has started and not ended, as far as the wall knows.
pub(super) fn running(conn: &Connection, session_id: &str) -> bool {
    CodexSessionState::load(conn, session_id).is_ok_and(|s| s.announced)
}

/// Called inside the transaction that retires the tracked process.
pub(super) fn end_if_headless(
    conn: &Connection,
    session_id: &str,
    process: (u32, u64),
    meta: EnqueueMeta,
) -> Result<bool, String> {
    let mut state = CodexSessionState::load(conn, session_id)?;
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
    state.save(conn, session_id)?;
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OpenPermission {
    turn_id: Option<String>,
    tool_name: String,
    corr_hash: Option<String>,
    tool_use_id: Option<String>,
    request_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ActiveSubagent {
    agent_id: String,
    #[serde(default)]
    child_turn_id: Option<String>,
    agent_type: String,
}

/// Normalize one Codex inbox row and enqueue any resulting wire event(s).
pub fn normalize_and_enqueue(conn: &Connection, row: &InboxRow) -> Result<usize, String> {
    normalize_with(conn, row, super::context::codex_thread_attended)
}

/// `thread_attended`: what Codex's own thread list says about a session.
fn normalize_with(
    conn: &Connection,
    row: &InboxRow,
    thread_attended: impl FnOnce(&str) -> Option<bool>,
) -> Result<usize, String> {
    let mut fields: AllowlistedHookFields =
        serde_json::from_str(&row.record.fields_json).unwrap_or_default();

    let Some(session_id) = fields.session_id.clone().filter(|s| !s.is_empty()) else {
        tracing::debug!(
            row_id = row.id,
            event = %row.record.event,
            "skipping Codex hook row without session_id (e.g. notify payload)"
        );
        return Ok(0);
    };

    let mut state = CodexSessionState::load(conn, &session_id)?;

    let mut state_dirty = false;
    let event_name = row.record.event.as_str();
    let mut emitted: Vec<(WireEvent, Option<String>)> = Vec::new();

    let process = fields.agent_pid.zip(fields.agent_pid_start);
    // Only a SessionStart or a new process can reopen an ended headless run.
    if process
        .zip(state.ended_process)
        .is_some_and(|(now, ended)| super::background::same_process(now, ended))
        || (!state.announced && state.attended == Some(false) && event_name != "SessionStart"
            && (state.ended_process.is_none() || process.is_none()))
    {
        return Ok(0);
    }
    // Only SessionStart and UserPromptSubmit look at the process tree. When both were lost (a
    // hook that times out on an overloaded machine is dropped), ask Codex's thread list instead.
    // It says how a thread began, and the owner can resume one that began as `codex exec`, so
    // it counts only for a run another agent started.
    if fields.attended.is_none() && state.attended.is_none() && fields.parent_session_id.is_some() {
        fields.attended = thread_attended(&session_id);
        if fields.attended == Some(false) {
            fields.host_app = Some("cli".to_string());
        }
    }
    // The server takes an unknown session for the owner's. Tell it when that turns out wrong.
    let corrected = state.announced
        && fields.attended.is_some_and(|now| now != state.attended.unwrap_or(true));
    if (event_name == "SessionStart" || !state.announced || fields.attended.is_some())
        && fields.attended != state.attended
    {
        state.attended = fields.attended;
        state_dirty = true;
    }

    // First sighting of a Codex session that started before AOC was watching:
    // synthesize `session.started` with `source = "observed"`, project, branch, host_app, and attended.
    if (!state.announced || corrected) && event_name != "SessionStart" {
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
            state.current_turn_id = None;
            state.pending_tools.clear();
            state.open_permissions.clear();
            state.active_subagents.clear();
            state_dirty = true;

            emitted.push((
                WireEvent::SessionStarted(SessionStartedPayload {
                    project: fields.project.unwrap_or_else(|| "unknown".to_string()),
                    branch: fields.branch,
                    host_app: parse_host_app(fields.host_app.as_deref()),
                    source: fields.source.unwrap_or_else(|| "startup".to_string()),
                    attended: fields.attended,
                parent: super::emit::parent_ref(&fields.parent_provider, &fields.parent_session_id),
                }),
                None,
            ));
        }

        "UserPromptSubmit" => {
            let turn_id = fields.turn_id.clone();
            state.current_turn_id = turn_id.clone();
            state.pending_tools.clear();
            state.open_permissions.clear();
            state_dirty = true;

            emitted.push((WireEvent::TurnStarted(TurnStartedPayload::default()), turn_id));
        }

        "PreToolUse" => {
            let turn_id = resolve_parent_turn_id(&mut state, &mut state_dirty, fields.turn_id);
            if let Some(tool_use_id) = fields.tool_use_id {
                let tool_label = normalize_codex_tool_label(fields.tool_name.as_deref());
                state.pending_tools.push(PendingTool {
                    tool_use_id: tool_use_id.clone(),
                    tool_name: tool_label.clone(),
                    turn_id: turn_id.clone(),
                    corr_hash: row.record.corr_hash.clone(),
                    started_at_ms: row.record.received_at_ms,
                    matched_permission: false,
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
            let turn_id = resolve_parent_turn_id(&mut state, &mut state_dirty, fields.turn_id);
            let tool_label = normalize_codex_tool_label(fields.tool_name.as_deref());
            let corr_hash = row.record.corr_hash.clone();

            match correlate_codex_permission(
                &mut state,
                &session_id,
                turn_id.as_deref(),
                &tool_label,
                fields.tool_use_id.as_deref(),
                corr_hash.as_deref(),
            ) {
                PermissionMatch::Emit {
                    tool_use_id,
                    correlation,
                    request_id,
                } => {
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
                PermissionMatch::DuplicateSuppressed { request_id } => {
                    tracing::debug!(
                        row_id = row.id,
                        session_id = %session_id,
                        request_id = %request_id,
                        tool_label = %tool_label,
                        "deduped duplicate identical Codex PermissionRequest"
                    );
                }
            }
        }

        "PostToolUse" => {
            let turn_id = resolve_parent_turn_id(&mut state, &mut state_dirty, fields.turn_id);
            if let Some(tool_use_id) = fields.tool_use_id {
                let (fallback_dur, resolved_request_id) = resolve_terminal_tool(
                    &mut state,
                    &tool_use_id,
                    turn_id.as_deref(),
                    row.record.corr_hash.as_deref(),
                    row.record.received_at_ms,
                );
                state_dirty = true;

                emitted.push((
                    WireEvent::ToolCompleted(ToolCompletedPayload {
                        tool_use_id,
                        duration_ms: fields.duration_ms.or(fallback_dur),
                        resolved_request_id,
                    }),
                    turn_id,
                ));
            }
        }

        "SubagentStart" => {
            // Codex SubagentStart carries the parent `session_id` and the CHILD `turn_id`.
            // Keep child identity separate; NEVER assign fields.turn_id to state.current_turn_id.
            if let Some(agent_id) = fields.agent_id {
                let agent_type = fields.agent_type.unwrap_or_else(|| "default".to_string());
                let child_turn_id = fields.turn_id;

                if let Some(existing) = state
                    .active_subagents
                    .iter_mut()
                    .find(|s| s.agent_id == agent_id)
                {
                    existing.child_turn_id = child_turn_id;
                    existing.agent_type = agent_type.clone();
                } else {
                    state.active_subagents.push(ActiveSubagent {
                        agent_id: agent_id.clone(),
                        child_turn_id,
                        agent_type: agent_type.clone(),
                    });
                    if state.active_subagents.len() > MAX_ACTIVE_SUBAGENTS {
                        let excess = state.active_subagents.len() - MAX_ACTIVE_SUBAGENTS;
                        state.active_subagents.drain(0..excess);
                    }
                }
                state_dirty = true;

                // Envelope turn_id uses the parent turn if known, never the child turn ID.
                emitted.push((
                    WireEvent::SubagentStarted(SubagentPayload {
                        agent_id,
                        agent_type,
                    }),
                    state.current_turn_id.clone(),
                ));
            }
        }

        "SubagentStop" => {
            // Codex SubagentStop also carries the CHILD `turn_id`. Never mutate parent turn state.
            if let Some(agent_id) = fields.agent_id {
                let removed_type = state
                    .active_subagents
                    .iter()
                    .position(|s| s.agent_id == agent_id)
                    .map(|idx| state.active_subagents.remove(idx).agent_type);
                if removed_type.is_some() {
                    state_dirty = true;
                }
                let agent_type = fields
                    .agent_type
                    .or(removed_type)
                    .unwrap_or_else(|| "default".to_string());

                emitted.push((
                    WireEvent::SubagentCompleted(SubagentPayload {
                        agent_id,
                        agent_type,
                    }),
                    state.current_turn_id.clone(),
                ));
            }
        }

        "Stop" => {
            let turn_id = fields.turn_id.or(state.clear_turn());
            state_dirty = true;

            // Excerpts remain null in v0.
            emitted.push((
                WireEvent::TurnCompleted(TurnCompletedPayload { excerpt: None }),
                turn_id,
            ));

            // Headless `codex exec` runs a single turn and exits, so its Stop is the session end
            // (protocol §10: shows as Finished). A later `codex exec resume` re-announces via
            // SessionStart, which reopens the session server-side.
            if state.attended == Some(false) {
                state.announced = false;
                state.ended_process = process;
                state.active_subagents.clear();
                emitted.push((
                    WireEvent::SessionEnded(SessionEndedPayload {
                        reason: "headless_exit".to_string(),
                    }),
                    None,
                ));
            }
        }

        "Interrupt" => {
            let turn_id = fields.turn_id.or(state.clear_turn());
            state_dirty = true;

            // Interrupted tools produce no PostToolUse; turn.interrupted retires open permissions
            // on the server with outcome `unknown`.
            emitted.push((WireEvent::TurnInterrupted(EmptyPayload {}), turn_id));

            // An interrupted `codex exec` exits too (no Stop follows), so end it like Stop does.
            if state.attended == Some(false) {
                state.announced = false;
                state.ended_process = process;
                state.active_subagents.clear();
                emitted.push((
                    WireEvent::SessionEnded(SessionEndedPayload {
                        reason: "headless_exit".to_string(),
                    }),
                    None,
                ));
            }
        }

        other => {
            tracing::debug!(
                row_id = row.id,
                event = other,
                "ignoring unmapped Codex hook event in v0"
            );
        }
    }

    if !state_dirty && emitted.is_empty() {
        return Ok(0);
    }
    let tx = conn.unchecked_transaction().map_err(|e| format!("begin Codex hook: {e}"))?;
    if state_dirty {
        state.save(&tx, &session_id)?;
    }

    let mut count = 0;
    for (wire_event, turn_id) in emitted {
        let meta = EnqueueMeta {
            source_kind: "agent_hook".to_string(),
            provider: Some(PROVIDER_CODEX.to_string()),
            provider_version: fields.provider_version.clone(),
            session_id: Some(session_id.clone()),
            turn_id,
            occurred_at_ms: row.record.received_at_ms,
        };
        store::outbox_enqueue(&tx, wire_event, meta)?;
        count += 1;
    }
    tx.commit().map_err(|e| format!("commit Codex hook: {e}"))?;

    Ok(count)
}

fn resolve_parent_turn_id(
    state: &mut CodexSessionState,
    dirty: &mut bool,
    incoming_turn_id: Option<String>,
) -> Option<String> {
    if let Some(tid) = incoming_turn_id {
        if state.current_turn_id.as_deref() != Some(tid.as_str()) {
            state.current_turn_id = Some(tid.clone());
            *dirty = true;
        }
        Some(tid)
    } else {
        state.current_turn_id.clone()
    }
}

enum PermissionMatch {
    Emit {
        tool_use_id: Option<String>,
        correlation: PermissionCorrelation,
        request_id: String,
    },
    DuplicateSuppressed {
        request_id: String,
    },
}

/// Correlate a Codex `PermissionRequest` against unmatched `PreToolUse` entries and open permissions.
///
/// Order of resolution:
/// 1. Exact `tool_use_id` on the payload -> `Exact` (dedupes if already open).
/// 2. Latest unmatched `PreToolUse` in the same `(turn_id, corr_hash)` -> `MatchedPreTool`.
/// 3. Identical open permission already open in the same `(turn_id, tool_name, corr_hash)` ->
///    dedupes on the hash (observed on Windows `apply_patch` double PermissionRequest).
/// 4. Otherwise -> `Ambiguous` with deterministic opaque `request_id` (eligible for BL #6
///    late binding on `PostToolUse`, or §5 turn-end clear with outcome `unknown`).
fn correlate_codex_permission(
    state: &mut CodexSessionState,
    session_id: &str,
    turn_id: Option<&str>,
    tool_label: &str,
    explicit_tool_use_id: Option<&str>,
    corr_hash: Option<&str>,
) -> PermissionMatch {
    // 1. Direct tool_use_id if present.
    if let Some(tid) = explicit_tool_use_id {
        if let Some(existing) = state
            .open_permissions
            .iter()
            .rev()
            .find(|p| p.tool_use_id.as_deref() == Some(tid))
        {
            return PermissionMatch::DuplicateSuppressed {
                request_id: existing.request_id.clone(),
            };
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
        return PermissionMatch::Emit {
            tool_use_id: Some(tid.to_string()),
            correlation: PermissionCorrelation::Exact,
            request_id: req_id,
        };
    }

    // 2. Match latest unmatched PreToolUse in the same turn with the same corr_hash.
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
            return PermissionMatch::Emit {
                tool_use_id: Some(matched_id),
                correlation: PermissionCorrelation::MatchedPreTool,
                request_id: req_id,
            };
        }
    }

    // 3. Duplicate identical open permission in the same turn -> dedupe on hash.
    if let Some(existing) = state.open_permissions.iter().rev().find(|p| {
        p.turn_id.as_deref() == turn_id
            && p.tool_name == tool_label
            && p.corr_hash.as_deref() == corr_hash
    }) {
        return PermissionMatch::DuplicateSuppressed {
            request_id: existing.request_id.clone(),
        };
    }

    // 4. Unbound permission -> Ambiguous with deterministic opaque request_id.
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
    PermissionMatch::Emit {
        tool_use_id: None,
        correlation: PermissionCorrelation::Ambiguous,
        request_id: req_id,
    }
}

fn push_open_permission(state: &mut CodexSessionState, perm: OpenPermission) {
    state.open_permissions.push(perm);
    if state.open_permissions.len() > MAX_OPEN_PERMISSIONS {
        let excess = state.open_permissions.len() - MAX_OPEN_PERMISSIONS;
        state.open_permissions.drain(0..excess);
    }
}

fn resolve_terminal_tool(
    state: &mut CodexSessionState,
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

    // BL #6: unambiguously bind an unbound open permission matching (turn_id, corr_hash)
    // when no other concurrent pending tool shares that (turn_id, corr_hash).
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

fn normalize_codex_tool_label(raw: Option<&str>) -> String {
    let Some(name) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Tool".to_string();
    };
    match name {
        "collaborationspawn_agent" | "spawn_agent" => "Agent".to_string(),
        "collaborationwait_agent" | "wait_agent" => "wait".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::store::InboxRecord;
    use crate::outbox::schema::open_db;

    const LEAD: &str = "11111111-2222-4333-8444-555555555555";

    struct Db(std::path::PathBuf, Connection);

    impl Db {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("aoc-codex-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let conn = open_db(dir.join("aoc.db")).unwrap();
            Self(dir, conn)
        }

        /// A hook that says nothing about who runs the session, as tool hooks do.
        fn hook(&self, event: &str, listed: Option<bool>) {
            self.hook_from(event, None, true, listed);
        }

        fn hook_from(&self, event: &str, attended: Option<bool>, launched: bool, listed: Option<bool>) {
            let fields = AllowlistedHookFields {
                attended,
                session_id: Some("thread-1".into()),
                turn_id: Some("turn-1".into()),
                tool_use_id: Some("tool-1".into()),
                tool_name: Some("Bash".into()),
                project: Some("p".into()),
                host_app: Some("vscode".into()),
                parent_provider: launched.then(|| "claude_code".into()),
                parent_session_id: launched.then(|| LEAD.into()),
                ..Default::default()
            };
            let row = InboxRow {
                id: 1,
                record: InboxRecord {
                    provider: "codex".into(),
                    event: event.into(),
                    fields_json: serde_json::to_string(&fields).unwrap(),
                    corr_hash: None,
                    received_at_ms: 1_795_900_000_000,
                },
            };
            crate::adapters::background::observe_row(&self.1, &row).unwrap();
            normalize_with(&self.1, &row, |_| listed).unwrap();
        }

        fn sent(&self) -> Vec<(String, String)> {
            let mut stmt = self.1.prepare("SELECT type, body FROM outbox ORDER BY seq").unwrap();
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            rows.map(Result::unwrap).collect()
        }

        fn tracked(&self) -> bool {
            store::adapter_state_get(&self.1, "bg:codex", "thread-1").unwrap().is_some()
        }

        fn types(&self) -> Vec<String> {
            self.sent().into_iter().map(|r| r.0).collect()
        }
    }

    impl Drop for Db {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_run_whose_first_hooks_were_lost_is_still_headless() {
        let db = Db::new("lost-start");
        db.hook("PreToolUse", Some(false));
        db.hook("PostToolUse", None);
        db.hook("Stop", None);
        assert_eq!(
            db.types(),
            ["session.started", "tool.started", "tool.completed", "turn.completed", "session.ended"]
        );
        let start = &db.sent()[0].1;
        assert!(start.contains("\"attended\":false"), "{start}");
        assert!(start.contains("\"host_app\":\"cli\""), "{start}");
        assert!(start.contains(LEAD), "{start}");
    }

    #[test]
    fn a_run_listed_late_is_corrected_once() {
        let db = Db::new("listed-late");
        db.hook("PreToolUse", None);
        db.hook("PostToolUse", Some(false));
        db.hook("PreToolUse", Some(false));
        assert_eq!(
            db.types(),
            ["session.started", "tool.started", "session.started", "tool.completed", "tool.started"]
        );
        let sent = db.sent();
        assert!(sent[0].1.contains("\"attended\":null"), "{}", sent[0].1);
        assert!(sent[2].1.contains("\"attended\":false"), "{}", sent[2].1);
    }

    #[test]
    fn the_owners_threads_stay_attended() {
        let db = Db::new("owner");
        db.hook("PreToolUse", None);
        db.hook("PostToolUse", Some(true));
        db.hook("Stop", None);
        assert_eq!(db.types(), ["session.started", "tool.started", "tool.completed", "turn.completed"]);
    }

    #[test]
    fn an_exec_thread_the_owner_resumed_is_theirs() {
        let db = Db::new("resumed");
        db.hook_from("PreToolUse", None, false, Some(false));
        db.hook_from("Stop", None, false, Some(false));
        assert_eq!(db.types(), ["session.started", "tool.started", "turn.completed"]);
        assert!(!db.sent()[0].1.contains("\"attended\":false"));
    }

    #[test]
    fn a_wrong_guess_is_corrected_by_the_process_tree() {
        let db = Db::new("corrected");
        db.hook("PreToolUse", Some(false));
        db.hook_from("UserPromptSubmit", Some(true), true, None);
        assert_eq!(db.types(), ["session.started", "tool.started", "session.started", "turn.started"]);
        assert!(db.sent()[2].1.contains("\"attended\":true"));
    }

    #[test]
    fn a_run_without_a_process_is_tracked_until_it_ends() {
        let db = Db::new("tracked");
        db.hook("PreToolUse", Some(false));
        db.hook("PostToolUse", None);
        assert!(db.tracked());
        db.hook("Stop", None);
        db.1.execute("DELETE FROM adapter_state WHERE provider = 'bg:codex'", []).unwrap();
        db.hook("PostToolUse", None);
        assert!(!db.tracked());
    }
}
