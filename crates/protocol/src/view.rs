//! Dashboard view-model and SSE DTOs (normative: `plans/design/wall-v0-viewmodel.md` + `plans/protocol-v0.md` §8).
//!
//! All structs serialize with camelCase field names. All timestamps are `Ts` (`u64` epoch ms,
//! exported to TypeScript as `number`).

use crate::wire::{AccountAutomation, SwitchReason};
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts")]
use ts_rs::TS;

pub use crate::common::{ObserverRole, Os, Provider, QuotaProvider};

/// Server-clock epoch milliseconds (exported as `number` in TypeScript).
pub type Ts = u64;

// ---------------------------------------------------------------------------
// Snapshot & SSE messages (§1)
// ---------------------------------------------------------------------------

/// Full wall view-model sent on SSE `snapshot` events and the read route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct WallSnapshot {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub server_time: Ts,
    pub stream_id: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub seq: u64,
    pub header: Header,
    pub attention: Vec<AttentionItem>,
    pub sessions: Vec<SessionRow>,
    pub machines: Vec<Machine>,
    pub coverage: Vec<CoverageGap>,
    /// M1: attention raised without a resolvable agent session (`aoc signal` machine-scoped fallback).
    #[serde(default)]
    pub machine_attention: Vec<MachineAttentionItem>,
    /// Weekly usage quota per agent account, newest reading of each.
    #[serde(default)]
    pub quotas: Vec<AccountQuota>,
    /// M6.5: open Backplane Exchange consultations, held in server memory only. Absent when the
    /// server has no Exchange configured (the wall is then exactly as before M6.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub consultations: Option<Vec<ConsultationItem>>,
    /// M6.5: whether the server can reach Exchange. Absent when Exchange is not configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub exchange: Option<ExchangeStatus>,
    #[serde(default)]
    pub collectors: Vec<Collector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub quota_alerts: Option<Vec<QuotaAlert>>,
    /// Messages AOC put into agent sessions in the last day, newest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub messages: Option<Vec<WallMessage>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum WallMessageKind {
    /// One agent wrote to another.
    Agent,
    /// AOC warned a lead about low disk space.
    Disk,
    /// AOC told a lead that the machine has almost no free memory.
    Memory,
    /// AOC asked a quiet lead to look at its tasks.
    CheckIn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct WallMessage {
    pub id: String,
    pub kind: WallMessageKind,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at: Ts,
    /// The sending thread's title; null when AOC wrote it.
    pub from: Option<String>,
    pub from_machine: Option<String>,
    pub to: String,
    pub to_machine: String,
    pub to_session_id: String,
    pub text: String,
    pub status: crate::wire::MessageStatus,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct QuotaAlert {
    pub provider: Provider,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since: Ts,
    pub account: String,
    pub label: Option<String>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub resets_at: Option<Ts>,
    pub unread: u32,
    pub billing_machines: Vec<String>,
}

// ---------------------------------------------------------------------------
// Exchange consultations (M6.5, additive; Backplane Exchange spec 02 §4)
// ---------------------------------------------------------------------------

/// A question from the Backplane Exchange router to the owner. Not bound to an AOC session or
/// machine, so it is not an `AttentionItem`. Exchange owns it; the AOC only displays it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ConsultationItem {
    /// Exchange consultation id (the answer route's `:id`).
    pub id: String,
    /// Exchange request id the consultation belongs to.
    pub request_id: Option<String>,
    /// Human id of the request, e.g. `BP-81`.
    pub display_id: Option<String>,
    /// e.g. `resource_selection`.
    pub kind: Option<String>,
    pub question: String,
    /// Why the owner is being asked.
    pub reason: Option<String>,
    pub options: Vec<ConsultationOption>,
    /// The router's recommended option key, when it has one.
    pub recommendation: Option<String>,
    pub recommendation_reason: Option<String>,
    pub request_title: Option<String>,
    pub request_status: Option<String>,
    /// Where the request came from, e.g. `MacBook Pro / backplane-demo`.
    pub origin: Option<String>,
    pub candidates: Vec<ConsultationCandidate>,
    /// Exchange's revision of the consultation; the answer must carry it.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expires_at: Ts,
    /// When Exchange opened it (or when this server first saw it, if Exchange did not say).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since: Ts,
    /// True while Exchange is unreachable: shown, but it cannot be answered.
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ConsultationOption {
    pub key: String,
    pub label: String,
    /// One line on what picking it means (spec 02 §5.2 `summary`).
    pub summary: Option<String>,
}

/// One candidate workspace and the evidence the router used about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ConsultationCandidate {
    /// Machine or workspace name.
    pub label: String,
    /// The option that picks this candidate, when one does.
    pub option_key: Option<String>,
    /// Checkout state: `current`, `behind`, `unknown`, or Exchange's own word.
    pub freshness: Option<String>,
    pub behind_by: Option<u32>,
    pub revision: Option<String>,
    /// Machine load from the AOC observation the router used.
    pub cpu_pct: Option<u8>,
    pub session_count: Option<u32>,
    /// `busy`, `idle` or `unknown` (from the observation).
    pub activity: Option<String>,
}

/// The server's view of its Exchange connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ExchangeStatus {
    /// The last poll succeeded.
    pub reachable: bool,
    /// When a poll last succeeded (null: not since this server started).
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub last_ok_at: Option<Ts>,
    /// When polls started failing (null while reachable).
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub unreachable_since: Option<Ts>,
}

/// One agent account's weekly usage quota on the wall (one per pool, for an account with several).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct AccountQuota {
    pub provider: QuotaProvider,
    pub account: String,
    /// Which of the account's quotas this is (Antigravity: `gemini`, `3p`); `None` when the
    /// account has one weekly quota.
    #[serde(default)]
    pub pool: Option<String>,
    pub label: Option<String>,
    pub plan: Option<String>,
    /// Share of the weekly quota used, whole percent (0-100); `None` until there is a figure.
    pub used_pct: Option<u8>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub resets_at: Option<Ts>,
    /// When the provider reported this figure.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub observed_at: Option<Ts>,
    pub source: String,
    /// Machines whose latest reading is this account (signed in there now).
    pub machine_ids: Vec<String>,
    // The collector responsible for this login, independent of the winning quota source.
    pub collector_id: Option<String>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub collector_since: Option<Ts>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub collected_at: Option<Ts>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub login_expires_at: Option<Ts>,
    #[serde(default)]
    pub signed_out: bool,
    /// The plan's short limit, which fills and resets within the week. Absent on plans without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub short: Option<ShortQuota>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ShortQuota {
    /// How long it runs, e.g. `5h`.
    pub kind: String,
    pub used_pct: u8,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub resets_at: Option<Ts>,
}

/// Payload for SSE `heartbeat` events (emitted every ~2 s).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SseHeartbeat {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub server_time: Ts,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub seq: u64,
}

// ---------------------------------------------------------------------------
// Header (§2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct Header {
    pub session_count: u32,
    pub waiting_count: u32,
    pub needs_you_count: u32,
    pub your_move_count: u32,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub longest_wait_since: Option<Ts>,
    pub working_count: u32,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub longest_turn_since: Option<Ts>,
    pub last_known_count: u32,
    pub unobserved_count: u32,
    pub machines_total: u32,
    pub machines_missing: u32,
    pub missing_machine_ids: Vec<String>,
    /// M1: observed sessions with no active turn and no open attention.
    #[serde(default)]
    pub idle_count: u32,
    /// M1: sessions with working adapter coverage / all active sessions (footer "Coverage 7 of 8").
    #[serde(default)]
    pub coverage_observed: u32,
    #[serde(default)]
    pub coverage_total: u32,
    /// M1: open (pending, unexpired) enrollment requests, for the admin indicator.
    #[serde(default)]
    pub pending_enrollment_count: u32,
}

// ---------------------------------------------------------------------------
// SessionRow (§3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum SessionState {
    Working,
    NeedsYou,
    YourMove,
    /// M1: observed, no active turn, not awaiting the owner (fresh session, failed/interrupted turn, aged Your move).
    Idle,
    /// M2: a headless run that ended recently (shown dimmed for ~10 min, then dropped).
    Finished,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum Freshness {
    Live,
    LastKnown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum Confidence {
    Confirmed,
    Inferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum SessionCoverage {
    Full,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SessionRow {
    pub session_id: String,
    pub provider: Provider,
    pub project: String,
    pub branch: Option<String>,
    pub machine_id: String,
    pub state: SessionState,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub state_since: Ts,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub turn_started_at: Option<Ts>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub last_event_at: Option<Ts>,
    pub freshness: Freshness,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub last_reported_at: Option<Ts>,
    pub confidence: Confidence,
    pub evidence: Vec<Evidence>,
    pub subagents_active: u32,
    pub facts: Vec<Fact>,
    /// Agent events per 30 s bucket, oldest first, last 15 min.
    #[cfg_attr(feature = "ts", ts(type = "number[] | null"))]
    pub activity: Option<[u8; 30]>,
    pub coverage: SessionCoverage,
    pub activity_label: Option<String>,
    /// M2: `false` for headless runs (see `SessionStartedPayload.attended`).
    #[serde(default = "default_true")]
    pub attended: bool,
    /// M2: where the agent runs (CLI, VS Code, desktop app).
    #[serde(default)]
    pub host_app: Option<crate::wire::HostApp>,
    /// M2: set for `Finished` rows.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub ended_at: Option<Ts>,
    /// M2: what the session is about: its title, else its first prompt.
    #[serde(default)]
    pub topic: Option<String>,
    /// M2: the latest user prompt.
    #[serde(default)]
    pub last_prompt: Option<String>,
    /// The agent's latest message (mid-turn included), opening paragraph.
    #[serde(default)]
    pub last_message: Option<String>,
    /// When the agent wrote `last_message`; null when unknown (older observer).
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub last_message_at: Option<Ts>,
    /// Runs this session started (`claude -p`, `codex exec`), each with its own. They are listed
    /// only here, not in `WallSnapshot.sessions`, and not counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub agents: Option<Vec<SessionRow>>,
    /// AOC's check-ins in a row that this working lead answered without getting anything moving.
    /// Set once AOC has stopped asking and it is the owner's turn to look.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub stuck_check_ins: Option<u32>,
    /// GitHub organization of the repository it works in, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub org: Option<String>,
    /// The owner's name for its folder, else for its `org`, else `org` itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub workspace: Option<String>,
    /// What the agent says it is on (`aoc task`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub label: Option<TaskLabel>,
}

/// `project` is one larger piece of work, which can span repositories and threads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct TaskLabel {
    pub project: String,
    pub task: String,
}

fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------
// AttentionItem (§4 + protocol-v0.md §8)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum AttentionTier {
    NeedsYou,
    YourMove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum AttentionKind {
    Permission,
    Playtest,
    Review,
    Auth,
    Input,
    TurnDone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum AttentionStatus {
    Open,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct AttentionItem {
    pub id: String,
    pub tier: AttentionTier,
    pub kind: AttentionKind,
    pub title: String,
    pub detail: Option<String>,
    pub tool_name: Option<String>,
    pub session_id: String,
    pub project: String,
    pub provider: Provider,
    pub branch: Option<String>,
    pub machine_id: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since: Ts,
    pub confidence: Confidence,
    pub source_label: String,
    pub evidence: Vec<Evidence>,
    pub clears_on: Option<String>,
    pub status: AttentionStatus,
    pub freshness: Freshness,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub acknowledged_at: Option<Ts>,
    /// Count of other open attention items on the same session (`protocol-v0.md` §8).
    pub also_open: u32,
}

// ---------------------------------------------------------------------------
// Machine (§5)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum MachineConnectivity {
    Online,
    Stale,
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct Collector {
    pub machine_id: String,
    pub name: String,
    pub connectivity: MachineConnectivity,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub last_heartbeat_at: Option<Ts>,
    pub observer_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct Machine {
    pub machine_id: String,
    pub name: String,
    pub os: Os,
    pub connectivity: MachineConnectivity,
    /// Whether to suppress missing-machine alerts while this machine is offline.
    #[serde(default)]
    pub offline_silenced: bool,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub last_heartbeat_at: Ts,
    pub rustdesk_id: Option<String>,
    /// M1: active (non-ended) sessions on this machine, server-computed.
    #[serde(default)]
    pub session_count: u32,
    /// M2: latest host metrics from the observer snapshot.
    #[serde(default)]
    pub metrics: Option<MachineMetrics>,
    /// M2: per-provider hook coverage from the observer snapshot.
    #[serde(default)]
    pub coverage: Vec<MachineCoverage>,
    /// M2: observer version reported at startup.
    #[serde(default)]
    pub observer_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub accounts: Option<Vec<MachineAccount>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct MachineAccount {
    pub provider: Provider,
    pub account: Option<String>,
    pub label: Option<String>,
    pub automation: AccountAutomation,
    pub waiting: Option<String>,
    pub missing: Vec<String>,
    pub expiring: Vec<String>,
    pub switches: Vec<RecentSwitch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct RecentSwitch {
    pub from: Option<String>,
    pub to: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at: Ts,
    pub reason: SwitchReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct MachineMetrics {
    /// Whole-percent CPU (0–100).
    pub cpu_pct: u8,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub mem_used_mb: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub mem_total_mb: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub disk_free_mb: u64,
    /// Busiest single core, whole percent. Null from observers that don't report it.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub core_max_pct: Option<u8>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub swap_used_mb: Option<u64>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub swap_total_mb: Option<u64>,
    /// Primary GPU, whole percent. Null when the machine reports no supported GPU.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub gpu_pct: Option<u8>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub vram_used_mb: Option<u64>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub vram_total_mb: Option<u64>,
    pub gpu_name: Option<String>,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub at: Ts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct MachineCoverage {
    pub provider: Provider,
    pub hooks_installed: bool,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub last_event_at: Option<Ts>,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub inbox_dropped: u64,
    /// Hook events stuck in the observer's spool for over a minute (0 when healthy).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub spool_backlog: u64,
}

// ---------------------------------------------------------------------------
// Machine-scoped attention (M1, additive)
// ---------------------------------------------------------------------------

/// Attention not bound to an agent session. Never counted as an agent/session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct MachineAttentionItem {
    pub id: String,
    pub machine_id: String,
    pub kind: AttentionKind,
    pub title: String,
    pub detail: Option<String>,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since: Ts,
    pub confidence: Confidence,
    pub source_label: String,
    pub clears_on: Option<String>,
    pub status: AttentionStatus,
    pub freshness: Freshness,
}

// ---------------------------------------------------------------------------
// Admin: pending enrollment (M1, additive)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum EnrollmentState {
    Pending,
    Approved,
    Rejected,
    Expired,
    Revoked,
}

/// One row on the Pending Machines page. Claimed identity is self-reported and unverified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct PendingEnrollment {
    #[serde(default)]
    pub role: ObserverRole,
    pub request_id: String,
    pub status: EnrollmentState,
    pub claimed_hostname: String,
    pub os: Os,
    pub os_version: Option<String>,
    pub arch: Option<String>,
    pub observer_version: String,
    pub key_fingerprint: String,
    pub verification_code: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub first_seen_at: Ts,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expires_at: Ts,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub decided_at: Option<Ts>,
}

// ---------------------------------------------------------------------------
// CoverageGap (§6)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct CoverageGap {
    pub id: String,
    pub machine_id: String,
    pub provider: Option<Provider>,
    pub session_id: Option<String>,
    pub text: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since: Ts,
}

// ---------------------------------------------------------------------------
// Shared view types: Evidence & Fact (§7)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum EvidenceAtStyle {
    #[default]
    Ago,
    Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct Evidence {
    pub code: String,
    pub text: String,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub at: Option<Ts>,
    #[serde(default)]
    pub at_style: EvidenceAtStyle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(export))]
pub struct Fact {
    pub code: String,
    pub text: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub since: Ts,
    pub confidence: Confidence,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_header() -> Header {
        Header {
            session_count: 0,
            waiting_count: 0,
            needs_you_count: 0,
            your_move_count: 0,
            longest_wait_since: None,
            working_count: 0,
            longest_turn_since: None,
            last_known_count: 0,
            unobserved_count: 0,
            machines_total: 0,
            machines_missing: 0,
            missing_machine_ids: vec![],
            idle_count: 0,
            coverage_observed: 0,
            coverage_total: 0,
            pending_enrollment_count: 0,
        }
    }

    fn wall(
        consultations: Option<Vec<ConsultationItem>>,
        exchange: Option<ExchangeStatus>,
    ) -> WallSnapshot {
        WallSnapshot {
            server_time: 1,
            stream_id: "st".to_string(),
            seq: 1,
            header: empty_header(),
            attention: vec![],
            sessions: vec![],
            machines: vec![],
            collectors: vec![],
            coverage: vec![],
            machine_attention: vec![],
            quotas: vec![],
            messages: None,
            quota_alerts: None,
            consultations,
            exchange,
        }
    }

    /// Without Exchange the wall serializes exactly as before M6.5: no new keys at all.
    #[test]
    fn wall_without_exchange_has_no_new_keys() {
        let json = serde_json::to_value(wall(None, None)).unwrap();
        let obj = json.as_object().unwrap();
        assert!(!obj.contains_key("consultations"));
        assert!(!obj.contains_key("exchange"));
        // An older wall (no keys) still parses.
        let back: WallSnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(back.consultations, None);
    }

    #[test]
    fn consultation_round_trips_in_camel_case() {
        let item = ConsultationItem {
            id: "c1".to_string(),
            request_id: Some("r1".to_string()),
            display_id: Some("BP-81".to_string()),
            kind: Some("resource_selection".to_string()),
            question: "Which machine?".to_string(),
            reason: None,
            options: vec![ConsultationOption {
                key: "a".to_string(),
                label: "build1".to_string(),
                summary: None,
            }],
            recommendation: Some("a".to_string()),
            recommendation_reason: None,
            request_title: Some("Legacy rounding".to_string()),
            request_status: Some("waiting".to_string()),
            origin: None,
            candidates: vec![ConsultationCandidate {
                label: "build1".to_string(),
                option_key: Some("a".to_string()),
                freshness: Some("current".to_string()),
                behind_by: None,
                revision: None,
                cpu_pct: Some(85),
                session_count: Some(3),
                activity: Some("busy".to_string()),
            }],
            revision: 2,
            expires_at: 10,
            since: 5,
            stale: false,
        };
        let snap = wall(
            Some(vec![item]),
            Some(ExchangeStatus {
                reachable: true,
                last_ok_at: Some(9),
                unreachable_since: None,
            }),
        );
        let json = serde_json::to_value(&snap).unwrap();
        assert_eq!(json["consultations"][0]["expiresAt"], 10);
        assert_eq!(json["consultations"][0]["candidates"][0]["cpuPct"], 85);
        assert_eq!(json["exchange"]["lastOkAt"], 9);
        let back: WallSnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(back, snap);
    }
}
