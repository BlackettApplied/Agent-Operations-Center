//! Main telemetry daemon loop once the observer is approved:
//! - Emits `observer.started` on startup and `observer.gap` whenever dropped counters > 0
//! - Every ~250 ms: invokes `adapters::process_inbox(&conn)` and drains outbox in seq-ordered
//!   signed batches (<= 100) with exponential backoff + jitter
//! - Handles per-event `accepted` / `duplicate` / `rejected` (quarantines rejected)
//! - Every 10 s: posts signed `TelemetrySnapshot` (heartbeat, coverage placeholder, outbox depth/dropped)
//! - Stops sending and persists state if the registration is revoked or rejected

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use aoc_protocol::signing::{sign_telemetry, SigningKey};
use aoc_protocol::wire::{
    EnrollmentStatus, EventBatchRequest, EventBatchResponse, EventEnvelope, EventIngestStatus,
    ObserverGapPayload, ObserverStartedPayload, ProviderCoverage, SnapshotHeartbeat,
    SnapshotOutbox, SnapshotResponse, SnapshotSessions, TelemetrySnapshot, WireEvent, WIRE_VERSION,
};
#[cfg(feature = "adapter-test-double")]
use aoc_protocol::Provider;
use rusqlite::Connection;
use tokio::time::MissedTickBehavior;

use crate::core::accounts::Worker;
use crate::core::config::split_server_url;
use crate::core::enroll::{check_enrollment_status_once, jittered_backoff};
use crate::core::metrics::MetricsCollector;
#[cfg(feature = "adapter-test-double")]
use crate::core::platform::detect_claude_hooks_installed;
use crate::core::platform::{current_arch, current_os, OBSERVER_VERSION};
use crate::outbox::api::{outbox_enqueue, EnqueueMeta};
use crate::outbox::schema::{
    META_ENROLLMENT_REQUEST_ID, META_ENROLLMENT_STATE, META_LAST_SEND_AT, META_LAST_SNAPSHOT_AT,
};
#[cfg(feature = "adapter-test-double")]
use crate::outbox::store::provider_last_event_at;
use crate::outbox::store::{
    consume_unreported_gaps, ensure_stream_id, meta_get, meta_set, outbox_mark_retry,
    outbox_peek_batch, outbox_quarantine_row, outbox_remove_acknowledged, outbox_stats, OutboxRow,
};
use crate::outbox::time::{ms_to_rfc3339_utc, now_ms, now_rfc3339_utc};

const FAST_TICK_MS: u64 = 250;
const SNAPSHOT_INTERVAL_SECS: u64 = 10;
const MAX_BATCH_SIZE: usize = 100;
const MAX_BATCHES_PER_TICK: usize = 10;
const BACKOFF_BASE_MS: u64 = 500;
const BACKOFF_CAP_MS: u64 = 30_000;
const MAX_CONSECUTIVE_AUTH_UNKNOWN: u32 = 3;

#[derive(Debug)]
enum SendOutcome {
    Delivered,
    TransientFailure(String),
    Revoked(String),
}

#[allow(clippy::too_many_arguments)]
pub async fn run_telemetry_loop(
    conn: &Connection,
    http: &reqwest::Client,
    data_dir: &Path,
    server_url: &str,
    audience: &str,
    installation_id: &str,
    registration_id: &str,
    signing_key: &SigningKey,
    metrics: Option<&mut MetricsCollector>,
    mut shutdown: impl std::future::Future<Output = ()> + Unpin,
) -> Result<(), String> {
    let (origin, base_path) = split_server_url(server_url);
    let started_at = Instant::now();

    // A collector shares registration, signing and revocation with a machine. It sends
    // only heartbeats and quota, and never initializes any of the machine workers.
    let Some(metrics) = metrics else {
        let mut failures = 0;
        let mut ticks = tokio::time::interval(Duration::from_secs(SNAPSHOT_INTERVAL_SECS));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        use crate::core::quota::collector;
        let result = tokio::select! {
            biased;
            _ = &mut shutdown => Ok(()),
            result = async {
                loop {
                    ticks.tick().await;
                    match send_snapshot(
                        conn, http, data_dir, &origin, &base_path, audience, registration_id,
                        signing_key, started_at, None, None,
                    ).await {
                        SendOutcome::Delivered => failures = 0,
                        SendOutcome::TransientFailure(err) => {
                            collector::set_enabled(data_dir, None);
                            tracing::warn!(%err, "collector heartbeat failed");
                        }
                        SendOutcome::Revoked(reason) => {
                            collector::set_enabled(data_dir, None);
                            if confirm_or_mark_revoked(
                                conn, http, server_url, audience, installation_id, signing_key, &reason, &mut failures,
                            ).await? {
                                return Ok(());
                            }
                        }
                    }
                }
            } => result,
        };
        collector::set_enabled(data_dir, None);
        return result;
    };

    // Emit observer.started on startup.
    let started_event = WireEvent::ObserverStarted(ObserverStartedPayload {
        observer_version: OBSERVER_VERSION.to_string(),
        os: current_os(),
        arch: current_arch(),
    });
    if let Err(err) = outbox_enqueue(
        conn,
        started_event,
        EnqueueMeta {
            source_kind: "observer".to_string(),
            provider: None,
            provider_version: None,
            session_id: None,
            turn_id: None,
            occurred_at_ms: now_ms(),
        },
    ) {
        tracing::warn!(error = %err, "failed to enqueue observer.started");
    }

    enqueue_unreported_gaps(conn);

    tracing::info!(
        server = %server_url,
        registration_id = %registration_id,
        data_dir = %data_dir.display(),
        "observer daemon running"
    );

    let mut consecutive_batch_failures: u32 = 0;
    let mut consecutive_auth_unknown: u32 = 0;

    // Ensure sysinfo has enough elapsed time between initial prime and first sample for a real CPU %.
    if let Some(delay) = metrics.remaining_prime_delay() {
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = &mut shutdown => {
                tracing::info!("received shutdown signal, exiting observer daemon");
                return Ok(());
            }
        }
    }

    let accounts = Worker::start(data_dir, installation_id);

    // Initial snapshot + immediate first drain so the machine appears online right away.
    match send_snapshot(
        conn,
        http,
        data_dir,
        &origin,
        &base_path,
        audience,
        registration_id,
        signing_key,
        started_at,
        Some(metrics),
        Some(&accounts),
    )
    .await
    {
        SendOutcome::Delivered => {
            consecutive_auth_unknown = 0;
        }
        SendOutcome::TransientFailure(reason) => {
            tracing::warn!(error = %reason, "initial snapshot failed; will retry on next interval");
        }
        SendOutcome::Revoked(reason) => {
            if confirm_or_mark_revoked(
                conn,
                http,
                server_url,
                audience,
                installation_id,
                signing_key,
                &reason,
                &mut consecutive_auth_unknown,
            )
            .await?
            {
                return Ok(());
            }
        }
    }

    let mut background = crate::adapters::background::BackgroundScanner::new();
    let _token_scanner =
        crate::core::tokens::spawn_background_scanner(data_dir.to_path_buf(), server_url.to_string());

    let mut fast_interval = tokio::time::interval(Duration::from_millis(FAST_TICK_MS));
    fast_interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut snapshot_interval = tokio::time::interval(Duration::from_secs(SNAPSHOT_INTERVAL_SECS));
    snapshot_interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Consume the immediate tick since we already sent the initial snapshot above.
    snapshot_interval.tick().await;

    loop {
        tokio::select! {
            _ = &mut shutdown => {
                tracing::info!("received shutdown signal, shutting down observer daemon");
                return Ok(());
            }
            _ = fast_interval.tick() => {
                if let Err(err) = crate::adapters::process_inbox_with_limits(conn, |at, limit| accounts.stopped(at, limit)) {
                    tracing::warn!(error = %err, "adapters::process_inbox returned error");
                }
                background.tick(conn);
                enqueue_unreported_gaps(conn);

                for _ in 0..MAX_BATCHES_PER_TICK {
                    let now_iso = now_rfc3339_utc();
                    let batch = match outbox_peek_batch(conn, MAX_BATCH_SIZE, &now_iso) {
                        Ok(rows) => rows,
                        Err(err) => {
                            tracing::error!(error = %err, "failed to read outbox batch");
                            break;
                        }
                    };
                    if batch.is_empty() {
                        break;
                    }

                    match send_event_batch(
                        conn,
                        http,
                        &origin,
                        &base_path,
                        audience,
                        registration_id,
                        signing_key,
                        &batch,
                    )
                    .await
                    {
                        SendOutcome::Delivered => {
                            consecutive_batch_failures = 0;
                            consecutive_auth_unknown = 0;
                        }
                        SendOutcome::TransientFailure(reason) => {
                            accounts.cancel();
                            consecutive_batch_failures = consecutive_batch_failures.saturating_add(1);
                            let delay = jittered_backoff(
                                consecutive_batch_failures,
                                BACKOFF_BASE_MS,
                                BACKOFF_CAP_MS,
                            );
                            let next_at = ms_to_rfc3339_utc(
                                now_ms().saturating_add(delay.as_millis() as i64),
                            );
                            let ids: Vec<String> =
                                batch.iter().map(|r| r.event_id.clone()).collect();
                            let _ = outbox_mark_retry(conn, &ids, &next_at);
                            tracing::warn!(
                                batch_len = batch.len(),
                                failures = consecutive_batch_failures,
                                backoff_ms = delay.as_millis() as u64,
                                error = %reason,
                                "batch send failed; scheduled backoff retry"
                            );
                            break;
                        }
                        SendOutcome::Revoked(reason) => {
                            accounts.cancel();
                            if confirm_or_mark_revoked(
                                conn,
                                http,
                                server_url,
                                audience,
                                installation_id,
                                signing_key,
                                &reason,
                                &mut consecutive_auth_unknown,
                            )
                            .await?
                            {
                                return Ok(());
                            }
                            let delay = jittered_backoff(
                                consecutive_auth_unknown,
                                BACKOFF_BASE_MS,
                                BACKOFF_CAP_MS,
                            );
                            let next_at = ms_to_rfc3339_utc(
                                now_ms().saturating_add(delay.as_millis() as i64),
                            );
                            let ids: Vec<String> =
                                batch.iter().map(|r| r.event_id.clone()).collect();
                            let _ = outbox_mark_retry(conn, &ids, &next_at);
                            break;
                        }
                    }
                }
            }
            _ = snapshot_interval.tick() => {
                match send_snapshot(
                    conn,
                    http,
                    data_dir,
                    &origin,
                    &base_path,
                    audience,
                    registration_id,
                    signing_key,
                    started_at,
                    Some(metrics),
                    Some(&accounts),
                )
                .await
                {
                    SendOutcome::Delivered => {
                        consecutive_auth_unknown = 0;
                    }
                    SendOutcome::TransientFailure(reason) => {
                        tracing::warn!(error = %reason, "snapshot send failed");
                    }
                    SendOutcome::Revoked(reason) => {
                        if confirm_or_mark_revoked(
                            conn,
                            http,
                            server_url,
                            audience,
                            installation_id,
                            signing_key,
                            &reason,
                            &mut consecutive_auth_unknown,
                        )
                        .await?
                        {
                            return Ok(());
                        }
                    }
                }
            }
        }
    }
}

fn enqueue_unreported_gaps(conn: &Connection) {
    let gaps = match consume_unreported_gaps(conn) {
        Ok(g) => g,
        Err(err) => {
            tracing::warn!(error = %err, "failed to read unreported drop counters");
            return;
        }
    };

    for (reason, dropped_count, since) in gaps {
        let ev = WireEvent::ObserverGap(ObserverGapPayload {
            dropped_count,
            reason,
            since,
        });
        if let Err(err) = outbox_enqueue(
            conn,
            ev,
            EnqueueMeta {
                source_kind: "observer".to_string(),
                provider: None,
                provider_version: None,
                session_id: None,
                turn_id: None,
                occurred_at_ms: now_ms(),
            },
        ) {
            tracing::warn!(error = %err, dropped_count, "failed to enqueue observer.gap");
        } else {
            tracing::warn!(?reason, dropped_count, "enqueued observer.gap");
        }
    }
}

async fn send_event_batch(
    conn: &Connection,
    http: &reqwest::Client,
    origin: &str,
    base_path: &str,
    audience: &str,
    registration_id: &str,
    signing_key: &SigningKey,
    batch: &[OutboxRow],
) -> SendOutcome {
    let mut envelopes = Vec::with_capacity(batch.len());
    let mut row_by_id: HashMap<&str, &OutboxRow> = HashMap::with_capacity(batch.len());

    for row in batch {
        match serde_json::from_str::<EventEnvelope>(&row.body) {
            Ok(env) => {
                row_by_id.insert(row.event_id.as_str(), row);
                envelopes.push(env);
            }
            Err(err) => {
                let reason = format!("corrupt local outbox JSON: {err}");
                tracing::warn!(
                    event_id = %row.event_id,
                    seq = row.seq,
                    error = %reason,
                    "quarantining unparseable outbox event"
                );
                let _ = outbox_quarantine_row(conn, row, Some(&reason));
            }
        }
    }

    if envelopes.is_empty() {
        return SendOutcome::Delivered;
    }

    let stream_id = batch[0].stream_id.clone();
    let payload = EventBatchRequest {
        v: WIRE_VERSION,
        events: envelopes,
    };
    let body = match serde_json::to_vec(&payload) {
        Ok(b) => b,
        Err(err) => return SendOutcome::TransientFailure(format!("batch serialize failed: {err}")),
    };

    let path = format!("{base_path}/api/v1/telemetry/events");
    let url = format!("{origin}{path}");
    let headers = sign_telemetry(signing_key, registration_id, "POST", &path, audience, &body);

    let mut req = http
        .post(&url)
        .header("Content-Type", "application/json")
        .timeout(Duration::from_secs(10));
    for (k, v) in headers.to_header_map() {
        req = req.header(k, v);
    }

    let resp = match req.body(body).send().await {
        Ok(r) => r,
        Err(err) => return SendOutcome::TransientFailure(format!("HTTP error: {err}")),
    };

    let status = resp.status();
    let resp_text = resp.text().await.unwrap_or_default();

    if status.is_success() {
        let parsed: EventBatchResponse = match serde_json::from_str(&resp_text) {
            Ok(p) => p,
            Err(err) => {
                return SendOutcome::TransientFailure(format!(
                    "invalid EventBatchResponse JSON: {err}"
                ));
            }
        };

        let mut acked: Vec<(String, u64)> = Vec::new();
        let mut accepted_count = 0usize;
        let mut duplicate_count = 0usize;
        let mut rejected_count = 0usize;

        for item in &parsed.results {
            let Some(row) = row_by_id.get(item.event_id.as_str()) else {
                continue;
            };
            match item.status {
                EventIngestStatus::Accepted => {
                    accepted_count += 1;
                    acked.push((row.event_id.clone(), row.seq));
                }
                EventIngestStatus::Duplicate => {
                    duplicate_count += 1;
                    acked.push((row.event_id.clone(), row.seq));
                }
                EventIngestStatus::Rejected => {
                    rejected_count += 1;
                    tracing::warn!(
                        event_id = %row.event_id,
                        seq = row.seq,
                        event_type = %row.event_type,
                        reason = ?item.reason,
                        "server rejected event; moving to outbox_quarantine"
                    );
                    if let Err(err) = outbox_quarantine_row(conn, row, item.reason.as_deref()) {
                        tracing::error!(error = %err, event_id = %row.event_id, "failed to quarantine rejected event");
                    }
                }
            }
        }

        if let Err(err) = outbox_remove_acknowledged(conn, &stream_id, &acked) {
            tracing::error!(error = %err, "failed to remove acknowledged outbox rows");
        }
        let _ = meta_set(conn, META_LAST_SEND_AT, &now_rfc3339_utc());

        tracing::debug!(
            sent = batch.len(),
            accepted = accepted_count,
            duplicate = duplicate_count,
            rejected = rejected_count,
            server_received_at = %parsed.received_at,
            "drained outbox batch"
        );
        return SendOutcome::Delivered;
    }

    classify_http_failure(status.as_u16(), &resp_text)
}

/// Collect per-provider hook coverage:
/// - Production builds call `adapters::provider_coverage(data_dir)` directly.
/// - Test-double builds (`--features adapter-test-double`) use a minimal local fallback.
#[cfg(not(feature = "adapter-test-double"))]
fn collect_provider_coverage(
    _conn: &Connection,
    data_dir: &Path,
    _inbox_dropped: u64,
) -> Vec<ProviderCoverage> {
    crate::adapters::provider_coverage(data_dir)
}

#[cfg(feature = "adapter-test-double")]
fn collect_provider_coverage(
    conn: &Connection,
    _data_dir: &Path,
    inbox_dropped: u64,
) -> Vec<ProviderCoverage> {
    let claude_last_event = provider_last_event_at(conn, Provider::ClaudeCode).unwrap_or(None);
    vec![ProviderCoverage {
        provider: Provider::ClaudeCode,
        hooks_installed: detect_claude_hooks_installed(),
        last_event_at: claude_last_event,
        inbox_dropped,
    }]
}

#[allow(clippy::too_many_arguments)]
async fn send_snapshot(
    conn: &Connection,
    http: &reqwest::Client,
    data_dir: &Path,
    origin: &str,
    base_path: &str,
    audience: &str,
    registration_id: &str,
    signing_key: &SigningKey,
    started_at: Instant,
    metrics: Option<&mut MetricsCollector>,
    accounts: Option<&Worker>,
) -> SendOutcome {
    let (epoch, account_status) = accounts.map(Worker::status).unwrap_or_default();
    let reply = |response: Option<&SnapshotResponse>| {
        if let Some(worker) = accounts {
            worker.reply(epoch, response);
        }
    };
    let failed = |err| {
        reply(None);
        SendOutcome::TransientFailure(err)
    };
    let stream_id = match ensure_stream_id(conn) {
        Ok(id) => id,
        Err(err) => return failed(err),
    };
    let (seq, outbox, coverage, rustdesk_id) = if metrics.is_some() {
        let stats = match outbox_stats(conn) {
            Ok(s) => s,
            Err(err) => return failed(err),
        };
        (
            stats.reconciled_through_seq,
            SnapshotOutbox { depth: stats.depth, dropped_total: stats.dropped_total() },
            collect_provider_coverage(conn, data_dir, stats.inbox_dropped),
            crate::core::rustdesk::local_id(),
        )
    } else {
        (0, SnapshotOutbox { depth: 0, dropped_total: 0 }, vec![], None)
    };

    let (quotas, quotas_complete) = if metrics.is_some() {
        (crate::core::quota::readings(), None)
    } else {
        crate::core::quota::collector::snapshot_readings()
    };
    let snapshot = TelemetrySnapshot {
        v: WIRE_VERSION,
        stream_id,
        reconciled_through_seq: seq,
        taken_at: now_rfc3339_utc(),
        heartbeat: SnapshotHeartbeat {
            uptime_s: started_at.elapsed().as_secs(),
            observer_version: OBSERVER_VERSION.to_string(),
        },
        metrics: metrics.map(|m| m.sample()),
        coverage,
        sessions: SnapshotSessions {
            complete: false,
            items: Vec::new(),
        },
        outbox,
        rustdesk_id,
        quotas,
        quotas_complete,
        account_status,
    };

    let body = match serde_json::to_vec(&snapshot) {
        Ok(b) => b,
        Err(err) => {
            return failed(format!("snapshot serialize failed: {err}"));
        }
    };

    let path = format!("{base_path}/api/v1/telemetry/snapshot");
    let url = format!("{origin}{path}");
    let headers = sign_telemetry(signing_key, registration_id, "POST", &path, audience, &body);

    let mut req = http
        .post(&url)
        .header("Content-Type", "application/json")
        .timeout(Duration::from_secs(10));
    for (k, v) in headers.to_header_map() {
        req = req.header(k, v);
    }

    let resp = match req.body(body).send().await {
        Ok(r) => r,
        Err(err) => return failed(format!("HTTP error: {err}")),
    };

    let status = resp.status();
    let resp_text = resp.text().await.unwrap_or_default();

    if status.is_success() {
        let now = now_rfc3339_utc();
        let response = serde_json::from_str::<SnapshotResponse>(&resp_text).ok();
        if snapshot.metrics.is_none() {
            let enabled = crate::core::quota::collector::acknowledged(response.as_ref());
            crate::core::quota::collector::set_enabled(data_dir, enabled.then_some(registration_id));
        } else if let Some(r) = &response {
            crate::core::quota::set_enabled(data_dir, r.quota_enabled.unwrap_or(true));
        }
        reply(response.as_ref());
        let _ = meta_set(conn, META_LAST_SEND_AT, &now);
        let _ = meta_set(conn, META_LAST_SNAPSHOT_AT, &now);
        let (received_at, quota_enabled) = response
            .map(|r| (r.received_at, r.quota_enabled))
            .unwrap_or_else(|| ("-".to_string(), None));
        if let Some(host_metrics) = snapshot.metrics {
            tracing::debug!(
                reconciled_through_seq = snapshot.reconciled_through_seq,
                outbox_depth = snapshot.outbox.depth,
                dropped_total = snapshot.outbox.dropped_total,
                cpu_pct = host_metrics.cpu_pct,
                core_max_pct = ?host_metrics.core_max_pct,
                mem_used_mb = host_metrics.mem_used_mb,
                mem_total_mb = host_metrics.mem_total_mb,
                swap_used_mb = ?host_metrics.swap_used_mb,
                swap_total_mb = ?host_metrics.swap_total_mb,
                disk_free_mb = host_metrics.disk_free_mb,
                gpu_pct = ?host_metrics.gpu_pct,
                vram_used_mb = ?host_metrics.vram_used_mb,
                vram_total_mb = ?host_metrics.vram_total_mb,
                gpu_name = ?host_metrics.gpu_name,
                coverage_count = snapshot.coverage.len(),
                quota_enabled = ?quota_enabled,
                server_received_at = %received_at,
                "sent telemetry snapshot"
            );
        }
        return SendOutcome::Delivered;
    }

    reply(None);
    classify_http_failure(status.as_u16(), &resp_text)
}

fn classify_http_failure(status_code: u16, body: &str) -> SendOutcome {
    let upper = body.to_ascii_uppercase();
    if status_code == 401 || status_code == 403 {
        // Clock skew or nonce collision are transient, never revocation.
        if upper.contains("EXPIRED_TS") || upper.contains("REPLAYED_NONCE") {
            return SendOutcome::TransientFailure(format!(
                "HTTP {status_code}: {}",
                compact_snippet(body)
            ));
        }
        if upper.contains("REVOKED")
            || upper.contains("REJECTED")
            || upper.contains("PUBKEY_NOT_FOUND")
            || status_code == 403
        {
            return SendOutcome::Revoked(format!(
                "HTTP {status_code}: {}",
                compact_snippet(body)
            ));
        }
    }
    SendOutcome::TransientFailure(format!("HTTP {status_code}: {}", compact_snippet(body)))
}

/// Confirm revocation/rejection and persist state. Returns `Ok(true)` if the daemon must stop.
#[allow(clippy::too_many_arguments)]
async fn confirm_or_mark_revoked(
    conn: &Connection,
    http: &reqwest::Client,
    server_url: &str,
    audience: &str,
    installation_id: &str,
    signing_key: &SigningKey,
    reason: &str,
    consecutive_auth_unknown: &mut u32,
) -> Result<bool, String> {
    let upper = reason.to_ascii_uppercase();
    if upper.contains("REVOKED") {
        meta_set(conn, META_ENROLLMENT_STATE, "revoked")?;
        eprintln!("=== AOC Observer Registration Revoked ===");
        eprintln!("Server rejected telemetry ({reason}). Stopping telemetry.");
        eprintln!("Restart this observer with `--re-enroll` to generate a new key and request fresh approval.");
        return Ok(true);
    }
    if upper.contains("REJECTED") {
        meta_set(conn, META_ENROLLMENT_STATE, "rejected")?;
        eprintln!("=== AOC Observer Enrollment Rejected ===");
        eprintln!("Server rejected telemetry ({reason}). Stopping telemetry.");
        eprintln!("Restart this observer with `--re-enroll` to explicitly retry enrollment.");
        return Ok(true);
    }

    // If we have an enrollment request ID, confirm via the signed status endpoint.
    if let Some(req_id) = meta_get(conn, META_ENROLLMENT_REQUEST_ID)? {
        if let Ok(Some(status)) = check_enrollment_status_once(
            http,
            server_url,
            audience,
            installation_id,
            signing_key,
            &req_id,
        )
        .await
        {
            match status {
                EnrollmentStatus::Revoked => {
                    meta_set(conn, META_ENROLLMENT_STATE, "revoked")?;
                    eprintln!("=== AOC Observer Registration Revoked ===");
                    eprintln!("Confirmed revoked via enrollment status. Stopping telemetry.");
                    return Ok(true);
                }
                EnrollmentStatus::Rejected => {
                    meta_set(conn, META_ENROLLMENT_STATE, "rejected")?;
                    eprintln!("=== AOC Observer Enrollment Rejected ===");
                    eprintln!("Confirmed rejected via enrollment status. Stopping telemetry.");
                    return Ok(true);
                }
                _ => {}
            }
        }
    }

    *consecutive_auth_unknown = consecutive_auth_unknown.saturating_add(1);
    if *consecutive_auth_unknown >= MAX_CONSECUTIVE_AUTH_UNKNOWN {
        meta_set(conn, META_ENROLLMENT_STATE, "revoked")?;
        eprintln!("=== AOC Observer Registration Revoked / Unknown ===");
        eprintln!(
            "Server rejected telemetry {} consecutive times ({reason}). Stopping telemetry.",
            *consecutive_auth_unknown
        );
        eprintln!("Restart this observer with `--re-enroll` to generate a new key and request fresh approval.");
        return Ok(true);
    }

    tracing::warn!(
        attempt = *consecutive_auth_unknown,
        reason = %reason,
        "telemetry unauthorized; will verify again before stopping"
    );
    Ok(false)
}

fn compact_snippet(s: &str) -> String {
    let one_line = s.replace(['\r', '\n'], " ");
    let trimmed = one_line.trim();
    if trimmed.len() > 160 {
        format!("{}...", &trimmed[..160])
    } else if trimmed.is_empty() {
        "<empty>".to_string()
    } else {
        trimmed.to_string()
    }
}
