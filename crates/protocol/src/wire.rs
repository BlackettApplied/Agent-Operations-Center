//! Observer-to-server wire protocol DTOs (frozen v0, snake_case JSON).
//!
//! Covers:
//! - Telemetry event envelope and all v0 event types (`plans/protocol-v0.md` §2–§3)
//! - Periodic host/coverage/session snapshot (`plans/protocol-v0.md` §4)
//! - Event batch ingest request/response (`POST /api/v1/telemetry/events`)
//! - Enrollment challenge, registration request, pending response, and status polling

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts")]
use ts_rs::TS;

pub use crate::common::{ObserverRole, Os, Provider, QuotaProvider};

/// Wire schema version for v0 envelopes, batches, snapshots, and enrollment requests.
pub const WIRE_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Envelope (§2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum EventSourceKind {
    AgentHook,
    Observer,
    Signal,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct EventSource {
    pub kind: EventSourceKind,
    pub provider: Option<Provider>,
    pub provider_version: Option<String>,
    pub adapter_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SessionRef {
    pub provider: Provider,
    pub id: String,
}

/// Wire telemetry event envelope (§2).
///
/// Serializes with `"type"` and `"payload"` flattened into the top-level object.
/// Machine identity is never carried here; it comes solely from the authenticated registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct EventEnvelope {
    pub v: u32,
    pub event_id: String,
    pub stream_id: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub seq: u64,
    /// RFC3339 UTC timestamp from the observer clock (server also stamps `received_at`).
    pub occurred_at: String,
    pub source: EventSource,
    pub session: Option<SessionRef>,
    pub turn_id: Option<String>,
    #[serde(flatten)]
    pub event: WireEvent,
}

// ---------------------------------------------------------------------------
// Event types and typed payloads (§3)
// ---------------------------------------------------------------------------

/// Empty JSON object `{}` payload for events with no additional fields beyond the envelope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct EmptyPayload {}

/// `turn.started`. A turn a person started has no fields; older observers always send `{}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct TurnStartedPayload {
    /// The turn was started by an agent, not a person: a background task's notification, a
    /// message from another session, or a subagent writing to its lead. Such a turn is not the
    /// owner's answer, so it leaves the session's open signals up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub by_agent: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(tag = "type", content = "payload")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum WireEvent {
    #[serde(rename = "observer.started")]
    ObserverStarted(ObserverStartedPayload),
    #[serde(rename = "observer.gap")]
    ObserverGap(ObserverGapPayload),
    #[serde(rename = "session.started")]
    SessionStarted(SessionStartedPayload),
    #[serde(rename = "session.ended")]
    SessionEnded(SessionEndedPayload),
    #[serde(rename = "turn.started")]
    TurnStarted(TurnStartedPayload),
    #[serde(rename = "turn.completed")]
    TurnCompleted(TurnCompletedPayload),
    #[serde(rename = "turn.failed")]
    TurnFailed(TurnFailedPayload),
    #[serde(rename = "turn.interrupted")]
    TurnInterrupted(EmptyPayload),
    #[serde(rename = "tool.started")]
    ToolStarted(ToolStartedPayload),
    #[serde(rename = "tool.completed")]
    ToolCompleted(ToolCompletedPayload),
    #[serde(rename = "tool.failed")]
    ToolFailed(ToolFailedPayload),
    #[serde(rename = "tool.batch_completed")]
    ToolBatchCompleted(ToolBatchCompletedPayload),
    #[serde(rename = "permission.requested")]
    PermissionRequested(PermissionRequestedPayload),
    #[serde(rename = "subagent.started")]
    SubagentStarted(SubagentPayload),
    #[serde(rename = "subagent.completed")]
    SubagentCompleted(SubagentPayload),
    #[serde(rename = "signal.raised")]
    SignalRaised(SignalRaisedPayload),
    #[serde(rename = "signal.cleared")]
    SignalCleared(SignalClearedPayload),
    /// M2: what a session is still running after its turn (agent CLIs it started, background
    /// shells, open subagents). Full replacement; empty `items` means nothing is left.
    #[serde(rename = "session.background")]
    SessionBackground(SessionBackgroundPayload),
    #[serde(rename = "session.context")]
    SessionContext(SessionContextPayload),
    /// Per-minute token usage totals (absolute values, not deltas) per account/model/speed.
    /// Machine-level event with no session id; re-sending is idempotent.
    #[serde(rename = "usage.tokens")]
    UsageTokens(UsageTokensPayload),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ObserverStartedPayload {
    pub observer_version: String,
    pub os: Os,
    pub arch: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum ObserverGapReason {
    InboxBusy,
    OutboxFull,
    Reset,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ObserverGapPayload {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub dropped_count: u64,
    pub reason: ObserverGapReason,
    /// RFC3339 UTC timestamp marking the start of the gap window.
    pub since: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum HostApp {
    Cli,
    Vscode,
    /// M2: a provider's own desktop app (e.g. the Codex app).
    Desktop,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SessionStartedPayload {
    /// Repository or project name derived locally.
    pub project: String,
    pub branch: Option<String>,
    pub host_app: HostApp,
    /// Provider session start reason (e.g. `"startup"`, `"resume"`, `"observed"`).
    pub source: String,
    /// M2: `Some(false)` for headless runs (`claude -p`/SDK: `CLAUDE_CODE_ENTRYPOINT=sdk-*`
    /// or `CLAUDE_CODE_SESSION_ATTENDED=0`; `codex exec`). `None` = unknown, treated as attended.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "boolean | null"))]
    pub attended: Option<bool>,
    /// M2: the session that started this run, when another agent launched it (a `codex exec`
    /// worker under Claude Code, `claude -p` under Codex, ...). From inherited agent env.
    #[serde(default)]
    pub parent: Option<SessionRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SessionEndedPayload {
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct TurnCompletedPayload {
    /// Null until the M4 local opt-in for excerpts.
    pub excerpt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct TurnFailedPayload {
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ToolStartedPayload {
    pub tool_use_id: String,
    /// Normalized tool label (e.g. `"Bash"`, `"Edit"`, `"Read"`, `"Agent"`, `"apply_patch"`).
    pub tool_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ToolCompletedPayload {
    pub tool_use_id: String,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub duration_ms: Option<u64>,
    /// M2 (BL #6): opaque `request_id` of an unbound `permission.requested` matched
    /// unambiguously to this tool completion via local `(session, turn, corr_hash)`.
    #[serde(default)]
    pub resolved_request_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ToolFailedPayload {
    pub tool_use_id: String,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub duration_ms: Option<u64>,
    /// M2 (BL #6): opaque `request_id` of an unbound `permission.requested` matched
    /// unambiguously to this tool failure via local `(session, turn, corr_hash)`.
    #[serde(default)]
    pub resolved_request_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ToolBatchCompletedPayload {
    pub tool_use_ids: Vec<String>,
    /// M2 (BL #6): opaque `request_id`s of unbound `permission.requested` entries matched
    /// unambiguously to completed tools in this batch via local `(session, turn, corr_hash)`.
    #[serde(default)]
    pub resolved_request_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum PermissionCorrelation {
    Exact,
    MatchedPreTool,
    Ambiguous,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct PermissionRequestedPayload {
    pub tool_label: String,
    pub tool_use_id: Option<String>,
    pub correlation: PermissionCorrelation,
    /// M1: opaque adapter-assigned request identity; identical requests reuse it. Fallback condition key.
    #[serde(default)]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SubagentPayload {
    pub agent_id: String,
    pub agent_type: String,
}

/// M2: one kind of background work a session is running (counts only; no command lines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct BackgroundItem {
    /// `agy`, `codex`, `claude`, `gemini`, ... for agent CLIs; `shell` for background shells;
    /// `subagent` for open subagents.
    pub kind: String,
    pub count: u32,
    /// RFC 3339 start of the oldest item of this kind, when known.
    #[serde(default)]
    pub oldest_started_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SessionBackgroundPayload {
    pub items: Vec<BackgroundItem>,
}

/// M2: what a session is about, one capped line each (owner opt-in: the wall is personal).
/// Sent by the observer when any field changes; `null` means "unknown, keep what you have".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SessionContextPayload {
    /// The agent's own session title (Claude `ai-title`/rename, Codex thread title).
    #[serde(default)]
    pub title: Option<String>,
    /// The latest user prompt.
    #[serde(default)]
    pub prompt: Option<String>,
    /// The agent's latest message: its last text in the transcript, mid-turn included
    /// (opening paragraph, one line).
    #[serde(default)]
    pub last_message: Option<String>,
    /// When the agent wrote `last_message` (RFC 3339). Absent from older observers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub last_message_at: Option<String>,
    /// Owner of the repository's `origin` remote (its GitHub organization), or the one owner
    /// shared by every repository inside a plain folder. Groups sessions into workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub org: Option<String>,
}

/// Service speed tier recorded in provider transcripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum UsageSpeed {
    Standard,
    Fast,
    Ultrafast,
}

impl UsageSpeed {
    pub fn as_str(self) -> &'static str {
        match self {
            UsageSpeed::Standard => "standard",
            UsageSpeed::Fast => "fast",
            UsageSpeed::Ultrafast => "ultrafast",
        }
    }
}

/// One per-minute token usage bucket with absolute totals (not deltas).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct TokenUsageBucket {
    /// RFC3339 UTC timestamp floored to the minute of the records' own timestamps.
    pub bucket_at: String,
    pub provider: Provider,
    /// Stable, opaque account key (empty string when unattributed).
    pub account: String,
    pub model: String,
    pub speed: UsageSpeed,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub uncached_input: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub cache_read: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub cache_write_5m: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub cache_write_1h: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub output: u64,
    /// Informational subset of `output` (already included in `output`, never added or billed twice).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub reasoning: u64,
    pub requests: u32,
}

/// Batch of dirty per-minute token buckets reported by the observer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct UsageTokensPayload {
    pub buckets: Vec<TokenUsageBucket>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum SignalKind {
    Playtest,
    Review,
    Auth,
    Input,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SignalRaisedPayload {
    pub kind: SignalKind,
    /// <= 240 chars.
    pub message: String,
    pub signal_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum SignalClearScope {
    Session,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SignalClearedPayload {
    pub scope: SignalClearScope,
}

// ---------------------------------------------------------------------------
// Snapshot (`POST /api/v1/telemetry/snapshot`, §4)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct TelemetrySnapshot {
    pub v: u32,
    pub stream_id: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub reconciled_through_seq: u64,
    /// RFC3339 UTC timestamp when the observer took the snapshot.
    pub taken_at: String,
    pub heartbeat: SnapshotHeartbeat,
    /// Optional host metrics (populated in M2).
    pub metrics: Option<HostMetrics>,
    pub coverage: Vec<ProviderCoverage>,
    pub sessions: SnapshotSessions,
    pub outbox: SnapshotOutbox,
    /// This machine's RustDesk ID as the local RustDesk install reports it (`--get-id`).
    /// The server shows it when the owner hasn't entered one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub rustdesk_id: Option<String>,
    /// The agent accounts signed in on this machine, with each one's weekly usage quota as last
    /// read. An account appears as soon as it is signed in, before it has a figure.
    #[serde(default)]
    pub quotas: Vec<QuotaReading>,
    // Only a completed folder scan can retire a removed login. Omitted while
    // waiting for policy or the first pass, and by all machine observers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub quotas_complete: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub account_status: Option<AccountStatus>,
    /// What became of messages handed to this machine. Present, even when empty, only while the
    /// owner has messages turned on here (`aoc messages on`); the server sends none otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub message_results: Option<Vec<MessageResult>>,
}

/// Whether one message reached its session's inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct MessageResult {
    pub id: String,
    pub delivered: bool,
    /// Why not, in words for the sender.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AccountAutomation {
    #[default]
    Off,
    On,
    PausedByHand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SwitchReason {
    Manual,
    Fleet,
    Limit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SwitchDeferred {
    Busy,
    LoginChanged,
    NoLogin,
    Dwell,
    HourlyCap,
    Delay,
    Verification,
    Unavailable,
    NoPlan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct HeldAccount {
    pub provider: Provider,
    pub account: String,
    pub usable: bool,
    pub in_use: bool,
    pub login_expires_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct AccountSwitch {
    pub provider: Provider,
    pub from: Option<String>,
    pub to: String,
    pub at: String,
    pub reason: SwitchReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ProviderStatus {
    pub provider: Provider,
    pub automation: AccountAutomation,
    pub last_switch: Option<AccountSwitch>,
    pub deferred: Option<SwitchDeferred>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct AccountStatus {
    pub providers: Vec<ProviderStatus>,
    pub held: Vec<HeldAccount>,
    /// This observer follows `ProviderPlan::paced` and `leave_at`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(optional, as = "Option<bool>"))]
    pub paced: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct RankedAccount {
    pub account: String,
    pub blocked_models: Vec<String>,
    /// Distinguishes a new reading from a replay after a local limit stop.
    pub observed_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ProviderPlan {
    pub provider: Provider,
    /// The account reported in use is exhausted. Missing readings do not imply this.
    pub current_out: bool,
    pub ranked: Vec<RankedAccount>,
    /// The server times each machine's moves, so the first ranked account applies at once and
    /// the rest are this machine's own fallbacks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(optional, as = "Option<bool>"))]
    pub paced: bool,
    /// Used percentage at which this machine leaves its current account by itself. 97 if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub leave_at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct AccountPlan {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub version: i64,
    pub expires_at: String,
    pub providers: Vec<ProviderPlan>,
}

/// An agent account signed in on this machine, and its weekly (7-day) usage quota as the
/// provider last reported it (`used_pct`/`observed_at` are `None` until there is a figure).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct QuotaReading {
    pub provider: QuotaProvider,
    /// Stable, opaque account key (a hash of the provider's account id).
    pub account: String,
    /// Which of the account's quotas this is, when it has several, each with its own week
    /// (Antigravity: `gemini`, `3p`). `None` for an account with one weekly quota.
    #[serde(default)]
    pub pool: Option<String>,
    /// Shown name: the account's email address, when known.
    pub label: Option<String>,
    /// Plan name as the provider reports it ("Max", "promax", ...).
    pub plan: Option<String>,
    /// RFC3339 UTC time the provider itself named the plan. Absent when it comes from a saved
    /// login, which can be out of date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub plan_at: Option<String>,
    /// Share of the weekly quota used, 0-100.
    pub used_pct: Option<f32>,
    /// RFC3339 UTC time the weekly window resets.
    pub resets_at: Option<String>,
    /// RFC3339 UTC time the provider reported this figure.
    pub observed_at: Option<String>,
    /// `live` (asked the provider), `cache` (the agent's own cached figure), `transcript`, or
    /// `none` (signed in, no figure yet).
    pub source: String,
    // Collector sign-in lifetime (RFC3339), independent of access-token renewal.
    #[serde(default)]
    pub login_expires_at: Option<String>,
    #[serde(default)]
    pub signed_out: bool,
    // All reported windows, including the headline week.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub limits: Option<Vec<QuotaLimit>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub extra_usage: Option<ExtraUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct QuotaLimit {
    // Open set of lowercase keys, e.g. week, 5h, week:opus.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub label: Option<String>,
    pub used_pct: f32,
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS), ts(export))]
pub struct ExtraUsage {
    pub enabled: bool,
    pub used_cents: Option<f64>,
    pub limit_cents: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SnapshotHeartbeat {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub uptime_s: u64,
    pub observer_version: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct HostMetrics {
    pub cpu_pct: f32,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub mem_used_mb: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub mem_total_mb: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub disk_free_mb: u64,
    /// Busiest single logical core (0-100). Global CPU hides one saturated core on a
    /// many-core machine. Absent from older observers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub core_max_pct: Option<f32>,
    /// Swap (pagefile on Windows) in use and its size, MiB. Swap growth is the clearest
    /// memory-pressure sign, especially on macOS. Absent from older observers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub swap_used_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub swap_total_mb: Option<u64>,
    /// Primary GPU utilization (0-100), where the machine exposes it (NVIDIA via NVML).
    /// Absent when there is no supported GPU.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub gpu_pct: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub vram_used_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub vram_total_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub gpu_name: Option<String>,
    /// Every fixed drive agents can fill. `disk_free_mb` covers only the drive the observer
    /// lives on. Absent from older observers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub disks: Option<Vec<DiskSpace>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct DiskSpace {
    /// Drive letter (`C:`) or mount point (`/`).
    pub name: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub free_mb: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub total_mb: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ProviderCoverage {
    pub provider: Provider,
    pub hooks_installed: bool,
    /// RFC3339 UTC timestamp of the last observed hook event, or `null` if none yet.
    pub last_event_at: Option<String>,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub inbox_dropped: u64,
    /// Hook events that missed the database lock and are still waiting in the spool after
    /// a minute (the daemon is not draining it). 0 when healthy; clears as soon as it drains.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub spool_backlog: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SnapshotSessions {
    /// `false` is the v0 default; an incomplete snapshot never ends a session.
    pub complete: bool,
    pub items: Vec<SnapshotSessionItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SnapshotSessionItem {
    pub provider: Provider,
    pub id: String,
    /// RFC3339 UTC timestamp.
    pub last_event_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SnapshotOutbox {
    pub depth: u32,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub dropped_total: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SnapshotResponse {
    /// RFC3339 UTC server receipt timestamp.
    pub received_at: String,
    /// Whether the server wants observers to collect weekly usage quotas.
    /// Older servers omit this field. Only machines default to `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub quota_enabled: Option<bool>,
    // Approved role, absent on older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub role: Option<ObserverRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub account_plan: Option<AccountPlan>,
    /// Text to put in the inbox of agent sessions on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub messages: Option<Vec<SessionMessage>>,
}

/// Text for one agent session. Messages are the only thing the server can send into a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct SessionMessage {
    pub id: String,
    pub session: SessionRef,
    pub text: String,
}

// ---------------------------------------------------------------------------
// Fleet lookups and messages from agents (`POST /api/v1/fleet/*`, signed like telemetry)
// ---------------------------------------------------------------------------

/// `POST /api/v1/fleet/machines` and `/threads`. `session` is the calling agent's own, if any.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetQuery {
    #[serde(default)]
    pub session: Option<SessionRef>,
    /// Threads of every workspace, not only the caller's.
    #[serde(default)]
    pub all: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetMachine {
    pub name: String,
    pub os: Os,
    pub online: bool,
    /// The machine the caller is on.
    pub here: bool,
    pub cpu_pct: Option<f32>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub mem_used_mb: Option<u64>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub mem_total_mb: Option<u64>,
    pub gpu_name: Option<String>,
    pub disks: Vec<DiskSpace>,
    /// Titles of the threads working there now.
    pub working: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetMachinesResponse {
    pub machines: Vec<FleetMachine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetThread {
    /// Short id that names this thread when its title is shared or changes.
    pub id: String,
    pub title: String,
    pub machine: String,
    pub project: String,
    pub branch: Option<String>,
    pub workspace: Option<String>,
    /// What the agent says it is on, as `<project>: <task>` (`aoc task`).
    #[serde(default)]
    pub label: Option<String>,
    /// `working`, `waiting` (on the owner), `idle`, `closed` or `unknown`.
    pub state: String,
    /// The caller's own thread.
    pub you: bool,
    /// Whether `aoc message` can reach it.
    pub reachable: bool,
    /// The agent's latest message, and how many seconds ago it wrote it.
    pub last_message: Option<String>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub last_message_age_s: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetThreadsResponse {
    /// The workspace the list was narrowed to, when it was.
    pub workspace: Option<String>,
    pub threads: Vec<FleetThread>,
    /// Threads in other workspaces, left out of the list.
    pub hidden: u32,
}

/// `POST /api/v1/fleet/messages`. `to` is a thread's title or short id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetMessageRequest {
    #[serde(default)]
    pub from: Option<SessionRef>,
    pub to: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum MessageStatus {
    Queued,
    Delivered,
    Failed,
}

/// Answer to a new message, and to `POST /api/v1/fleet/messages/status` (`{ "id": ... }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetMessageResponse {
    pub id: String,
    pub to: String,
    pub machine: String,
    pub status: MessageStatus,
    pub error: Option<String>,
}

/// `POST /api/v1/fleet/task`: label the caller's thread. Without a project and task, only look up
/// its label and the project names in use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetTaskRequest {
    pub session: SessionRef,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetTaskResponse {
    pub label: Option<String>,
    pub workspace: Option<String>,
    /// No other thread in the workspace uses this project name.
    pub new_project: bool,
    /// Project names in use in the workspace, latest first.
    pub projects: Vec<String>,
}

/// `POST /api/v1/fleet/find`: threads, closed ones too, whose words match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetFindRequest {
    /// The caller's own thread is left out: the search itself is in it.
    #[serde(default)]
    pub session: Option<SessionRef>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetFound {
    pub thread: FleetThread,
    /// The agent's own session id, to resume it on its machine.
    pub session: SessionRef,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub last_active_s: u64,
    /// The latest text that matched, and how long ago it was written.
    pub excerpt: Option<String>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub excerpt_age_s: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetFindResponse {
    pub found: Vec<FleetFound>,
    /// Matches left out of the list.
    pub more: u32,
}

/// 4xx body of the fleet routes. `matches` lists the threads an ambiguous name could mean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct FleetError {
    pub error: String,
    pub message: String,
    #[serde(default)]
    pub matches: Vec<FleetThread>,
}

// ---------------------------------------------------------------------------
// Telemetry batch ingest (`POST /api/v1/telemetry/events`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct EventBatchRequest {
    pub v: u32,
    pub events: Vec<EventEnvelope>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum EventIngestStatus {
    Accepted,
    Duplicate,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct EventIngestResult {
    pub event_id: String,
    pub status: EventIngestStatus,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct EventBatchResponse {
    /// RFC3339 UTC server receipt timestamp.
    pub received_at: String,
    pub results: Vec<EventIngestResult>,
}

// ---------------------------------------------------------------------------
// Enrollment DTOs (challenge, signed registration request, pending, status)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct EnrollmentChallengeResponse {
    pub challenge: String,
    /// RFC3339 UTC expiry timestamp.
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct MinimalInventory {
    pub hostname: String,
    pub os: Os,
    pub os_version: String,
    pub arch: String,
    pub observer_version: String,
    pub rustdesk_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct EnrollmentRequest {
    pub v: u32,
    pub installation_id: String,
    pub challenge: String,
    /// Unpadded base64url raw 32-byte Ed25519 verifying key.
    pub pubkey: String,
    pub inventory: MinimalInventory,
    #[serde(default)]
    pub role: ObserverRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", ts(export))]
pub enum EnrollmentStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct EnrollmentPendingResponse {
    pub request_id: String,
    pub status: EnrollmentStatus,
    pub verification_code: String,
    pub key_fingerprint: String,
    /// RFC3339 UTC expiry timestamp.
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct EnrollmentStatusResponse {
    pub request_id: String,
    pub status: EnrollmentStatus,
    pub registration_id: Option<String>,
    pub machine_id: Option<String>,
    pub verification_code: Option<String>,
    pub key_fingerprint: String,
    pub expires_at: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrollment_role_defaults_to_machine_and_rejects_unknown_roles() {
        let mut request = serde_json::json!({
            "v": 1, "installation_id": "install", "challenge": "challenge", "pubkey": "key",
            "inventory": {"hostname":"host","os":"linux","os_version":"test",
                          "arch":"test","observer_version":"test"}
        });
        let old: EnrollmentRequest = serde_json::from_value(request.clone()).unwrap();
        assert_eq!(old.role, ObserverRole::Machine);
        request["role"] = "collector".into();
        let collector: EnrollmentRequest = serde_json::from_value(request.clone()).unwrap();
        assert_eq!(collector.role, ObserverRole::Collector);
        request["role"] = "other".into();
        assert!(serde_json::from_value::<EnrollmentRequest>(request).is_err());
    }

    #[test]
    fn older_quota_readings_round_trip_without_window_details() {
        let old = serde_json::json!({
            "provider":"codex", "account":"abcdef", "pool":null, "label":null, "plan":null,
            "used_pct":42.0, "resets_at":null, "observed_at":"2026-12-22T00:00:00Z",
            "source":"live", "login_expires_at":null, "signed_out":false
        });
        let reading: QuotaReading = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(reading.limits, None);
        assert_eq!(reading.extra_usage, None);
        assert_eq!(serde_json::to_value(reading).unwrap(), old);
    }

    #[test]
    fn an_old_observer_does_not_report_automation() {
        let mut old: serde_json::Value =
            serde_json::from_str(include_str!("../../../fixtures/protocol/snapshot.json")).unwrap();
        old.as_object_mut().unwrap().remove("account_status");
        let snapshot: TelemetrySnapshot = serde_json::from_value(old).unwrap();
        assert_eq!(snapshot.account_status, None);
        assert!(serde_json::to_value(snapshot)
            .unwrap()
            .get("account_status")
            .is_none());
    }

    #[test]
    fn snapshot_response_distinguishes_missing_policy_and_role() {
        let older: SnapshotResponse =
            serde_json::from_str(r#"{"received_at":"2026-12-07T00:00:00Z"}"#).unwrap();
        assert_eq!(older.account_plan, None);
        assert_eq!(older.quota_enabled, None);
        assert_eq!(older.role, None);

        let disabled: SnapshotResponse = serde_json::from_str(
            r#"{"received_at":"2026-12-07T00:00:00Z","quota_enabled":false}"#,
        )
        .unwrap();
        assert_eq!(disabled.quota_enabled, Some(false));

        let enabled: SnapshotResponse = serde_json::from_str(
            r#"{"received_at":"2026-12-07T00:00:00Z","quota_enabled":true}"#,
        )
        .unwrap();
        assert_eq!(enabled.quota_enabled, Some(true));
    }
}
