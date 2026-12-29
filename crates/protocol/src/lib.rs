pub mod common;
pub mod signing;
pub mod view;
pub mod wire;

#[cfg(feature = "ts")]
use std::path::Path;

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts")]
use ts_rs::TS;

pub use common::{ObserverRole, Os, Provider, QuotaProvider};

/// Protocol metadata version for health checks and handshake diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(TS))]
#[cfg_attr(feature = "ts", ts(export))]
pub struct ProtocolVersion {
    pub major: u32,
    pub minor: u32,
}

pub const CURRENT_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion { major: 1, minor: 0 };

/// Export all ts-rs protocol types into `out_dir`.
#[cfg(feature = "ts")]
pub fn export_ts_types(out_dir: impl AsRef<Path>) -> Result<(), ts_rs::ExportError> {
    let dir = out_dir.as_ref();

    // Common & version
    ProtocolVersion::export_all_to(dir)?;
    Provider::export_all_to(dir)?;
    QuotaProvider::export_all_to(dir)?;
    Os::export_all_to(dir)?;

    // Wire telemetry, snapshot, batch, and enrollment
    wire::EventEnvelope::export_all_to(dir)?;
    wire::WireEvent::export_all_to(dir)?;
    wire::TelemetrySnapshot::export_all_to(dir)?;
    wire::SnapshotResponse::export_all_to(dir)?;
    wire::EventBatchRequest::export_all_to(dir)?;
    wire::EventBatchResponse::export_all_to(dir)?;
    wire::EnrollmentChallengeResponse::export_all_to(dir)?;
    wire::EnrollmentRequest::export_all_to(dir)?;
    wire::EnrollmentPendingResponse::export_all_to(dir)?;
    wire::EnrollmentStatusResponse::export_all_to(dir)?;

    // Fleet lookups and messages
    wire::FleetQuery::export_all_to(dir)?;
    wire::FleetMachinesResponse::export_all_to(dir)?;
    wire::FleetThreadsResponse::export_all_to(dir)?;
    wire::FleetMessageRequest::export_all_to(dir)?;
    wire::FleetMessageResponse::export_all_to(dir)?;
    wire::FleetError::export_all_to(dir)?;
    wire::FleetTaskRequest::export_all_to(dir)?;
    wire::FleetTaskResponse::export_all_to(dir)?;
    wire::FleetFindRequest::export_all_to(dir)?;
    wire::FleetFindResponse::export_all_to(dir)?;

    // Dashboard view-model & SSE
    view::WallSnapshot::export_all_to(dir)?;
    view::SseHeartbeat::export_all_to(dir)?;
    view::PendingEnrollment::export_all_to(dir)?;

    Ok(())
}
