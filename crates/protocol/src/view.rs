//! Dashboard view-model and SSE DTOs (normative: `plans/design/wall-v0-viewmodel.md` + `plans/protocol-v0.md` §8).
//!
//! All structs serialize with camelCase field names. All timestamps are `Ts` (`u64` epoch ms,
//! exported to TypeScript as `number`).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub use crate::common::{Os, Provider};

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
    #[ts(type = "number")]
    pub last_heartbeat_at: Ts,
    pub rustdesk_id: Option<String>,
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
