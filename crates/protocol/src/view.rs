//! Dashboard view-model and SSE DTOs (normative: `plans/design/wall-v0-viewmodel.md` + `plans/protocol-v0.md` §8).
//!
//! All structs serialize with camelCase field names. All timestamps are `Ts` (`u64` epoch ms,
//! exported to TypeScript as `number`).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub use crate::common::{Os, Provider, QuotaProvider};

/// Server-clock epoch milliseconds (exported as `number` in TypeScript).
pub type Ts = u64;

// ---------------------------------------------------------------------------
// Snapshot & SSE messages (§1)
// ---------------------------------------------------------------------------

/// Full wall view-model sent on SSE `snapshot` events and the read route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WallSnapshot {
    #[ts(type = "number")]
    pub server_time: Ts,
    pub stream_id: String,
    #[ts(type = "number")]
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
}

/// One agent account's weekly usage quota on the wall (one per pool, for an account with several).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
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
    #[ts(type = "number | null")]
    pub resets_at: Option<Ts>,
    /// When the provider reported this figure.
    #[ts(type = "number | null")]
    pub observed_at: Option<Ts>,
    pub source: String,
    /// Machines whose latest reading is this account (signed in there now).
    pub machine_ids: Vec<String>,
}

/// Payload for SSE `heartbeat` events (emitted every ~2 s).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SseHeartbeat {
    #[ts(type = "number")]
    pub server_time: Ts,
    #[ts(type = "number")]
    pub seq: u64,
}

// ---------------------------------------------------------------------------
// Header (§2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Header {
    pub session_count: u32,
    pub waiting_count: u32,
    pub needs_you_count: u32,
    pub your_move_count: u32,
    #[ts(type = "number | null")]
    pub longest_wait_since: Option<Ts>,
    pub working_count: u32,
    #[ts(type = "number | null")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Freshness {
    Live,
    LastKnown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Confidence {
    Confirmed,
    Inferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SessionCoverage {
    Full,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SessionRow {
    pub session_id: String,
    pub provider: Provider,
    pub project: String,
    pub branch: Option<String>,
    pub machine_id: String,
    pub state: SessionState,
    #[ts(type = "number")]
    pub state_since: Ts,
    #[ts(type = "number | null")]
    pub turn_started_at: Option<Ts>,
    #[ts(type = "number | null")]
    pub last_event_at: Option<Ts>,
    pub freshness: Freshness,
    #[ts(type = "number | null")]
    pub last_reported_at: Option<Ts>,
    pub confidence: Confidence,
    pub evidence: Vec<Evidence>,
    pub subagents_active: u32,
    pub facts: Vec<Fact>,
    /// Agent events per 30 s bucket, oldest first, last 15 min.
    #[ts(type = "number[] | null")]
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
    #[ts(type = "number | null")]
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
    #[ts(type = "number | null")]
    pub last_message_at: Option<Ts>,
}

fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------
// AttentionItem (§4 + protocol-v0.md §8)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum AttentionTier {
    NeedsYou,
    YourMove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum AttentionKind {
    Permission,
    Playtest,
    Review,
    Auth,
    Input,
    TurnDone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum AttentionStatus {
    Open,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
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
    #[ts(type = "number")]
    pub since: Ts,
    pub confidence: Confidence,
    pub source_label: String,
    pub evidence: Vec<Evidence>,
    pub clears_on: Option<String>,
    pub status: AttentionStatus,
    pub freshness: Freshness,
    #[ts(type = "number | null")]
    pub acknowledged_at: Option<Ts>,
    /// Count of other open attention items on the same session (`protocol-v0.md` §8).
    pub also_open: u32,
}

// ---------------------------------------------------------------------------
// Machine (§5)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum MachineConnectivity {
    Online,
    Stale,
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Machine {
    pub machine_id: String,
    pub name: String,
    pub os: Os,
    pub connectivity: MachineConnectivity,
    /// Whether to suppress missing-machine alerts while this machine is offline.
    #[serde(default)]
    pub offline_silenced: bool,
    #[ts(type = "number")]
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MachineMetrics {
    /// Whole-percent CPU (0–100).
    pub cpu_pct: u8,
    #[ts(type = "number")]
    pub mem_used_mb: u64,
    #[ts(type = "number")]
    pub mem_total_mb: u64,
    #[ts(type = "number")]
    pub disk_free_mb: u64,
    /// Busiest single core, whole percent. Null from observers that don't report it.
    #[ts(type = "number | null")]
    pub core_max_pct: Option<u8>,
    #[ts(type = "number | null")]
    pub swap_used_mb: Option<u64>,
    #[ts(type = "number | null")]
    pub swap_total_mb: Option<u64>,
    /// Primary GPU, whole percent. Null when the machine reports no supported GPU.
    #[ts(type = "number | null")]
    pub gpu_pct: Option<u8>,
    #[ts(type = "number | null")]
    pub vram_used_mb: Option<u64>,
    #[ts(type = "number | null")]
    pub vram_total_mb: Option<u64>,
    pub gpu_name: Option<String>,
    #[ts(type = "number")]
    pub at: Ts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MachineCoverage {
    pub provider: Provider,
    pub hooks_installed: bool,
    #[ts(type = "number | null")]
    pub last_event_at: Option<Ts>,
    #[ts(type = "number")]
    pub inbox_dropped: u64,
    /// Hook events stuck in the observer's spool for over a minute (0 when healthy).
    #[ts(type = "number")]
    pub spool_backlog: u64,
}

// ---------------------------------------------------------------------------
// Machine-scoped attention (M1, additive)
// ---------------------------------------------------------------------------

/// Attention not bound to an agent session. Never counted as an agent/session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MachineAttentionItem {
    pub id: String,
    pub machine_id: String,
    pub kind: AttentionKind,
    pub title: String,
    pub detail: Option<String>,
    #[ts(type = "number")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum EnrollmentState {
    Pending,
    Approved,
    Rejected,
    Expired,
    Revoked,
}

/// One row on the Pending Machines page. Claimed identity is self-reported and unverified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PendingEnrollment {
    pub request_id: String,
    pub status: EnrollmentState,
    pub claimed_hostname: String,
    pub os: Os,
    pub os_version: Option<String>,
    pub arch: Option<String>,
    pub observer_version: String,
    pub key_fingerprint: String,
    pub verification_code: String,
    #[ts(type = "number")]
    pub first_seen_at: Ts,
    #[ts(type = "number")]
    pub expires_at: Ts,
    #[ts(type = "number | null")]
    pub decided_at: Option<Ts>,
}

// ---------------------------------------------------------------------------
// CoverageGap (§6)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CoverageGap {
    pub id: String,
    pub machine_id: String,
    pub provider: Option<Provider>,
    pub session_id: Option<String>,
    pub text: String,
    #[ts(type = "number")]
    pub since: Ts,
}

// ---------------------------------------------------------------------------
// Shared view types: Evidence & Fact (§7)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum EvidenceAtStyle {
    #[default]
    Ago,
    Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Evidence {
    pub code: String,
    pub text: String,
    #[ts(type = "number | null")]
    pub at: Option<Ts>,
    #[serde(default)]
    pub at_style: EvidenceAtStyle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Fact {
    pub code: String,
    pub text: String,
    #[ts(type = "number")]
    pub since: Ts,
    pub confidence: Confidence,
}
