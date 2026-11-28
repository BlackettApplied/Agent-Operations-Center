//! Enrollment state machine (spec §5.3):
//!   challenge -> signed request -> pending (print code + fingerprint) -> signed status poll -> approved
//!
//! Handles:
//! - Resuming pending polls across observer restarts without creating duplicate requests
//! - Bounded backoff + jitter during status polling and network retries
//! - Automatic fresh challenge retry on `expired` (with bounded backoff)
//! - Stopping without sending on `rejected` or `revoked` (requiring explicit `--re-enroll`)

use std::time::Duration;

use aoc_protocol::signing::{sign_enrollment, SigningKey};
use aoc_protocol::wire::{
    EnrollmentChallengeResponse, EnrollmentPendingResponse, EnrollmentRequest, EnrollmentStatus,
    EnrollmentStatusResponse, WIRE_VERSION,
};
use rand::Rng;
use rusqlite::Connection;

use crate::core::config::{split_server_url, ObserverConfig};
use crate::core::identity::{key_fingerprint, pubkey_b64url};
use crate::core::platform::{gather_inventory, shutdown_signal};
use crate::outbox::schema::{
    META_ENROLLMENT_CODE, META_ENROLLMENT_EXPIRES_AT, META_ENROLLMENT_FINGERPRINT,
    META_ENROLLMENT_REQUEST_ID, META_ENROLLMENT_STATE, META_MACHINE_ID, META_REGISTRATION_ID,
};
use crate::outbox::store::{meta_delete, meta_get, meta_set};

#[derive(Debug, Clone)]
pub struct EnrolledRegistration {
    pub registration_id: String,
    #[allow(dead_code)]
    pub machine_id: Option<String>,
}

#[derive(Debug, Clone)]
pub enum EnrollmentOutcome {
    Approved(EnrolledRegistration),
    Rejected,
    Revoked,
    Interrupted,
}

pub fn enrollment_status_str(status: EnrollmentStatus) -> &'static str {
    match status {
        EnrollmentStatus::Pending => "pending",
        EnrollmentStatus::Approved => "approved",
        EnrollmentStatus::Rejected => "rejected",
        EnrollmentStatus::Expired => "expired",
        EnrollmentStatus::Revoked => "revoked",
    }
}

/// Ensure this installation has an approved registration before starting telemetry.
pub async fn ensure_enrolled(
    conn: &Connection,
    http: &reqwest::Client,
    server_url: &str,
    audience: &str,
    cfg: &ObserverConfig,
    installation_id: &str,
    signing_key: &SigningKey,
) -> Result<EnrollmentOutcome, String> {
    let existing_state = meta_get(conn, META_ENROLLMENT_STATE)?;
    let existing_reg = meta_get(conn, META_REGISTRATION_ID)?;

    match existing_state.as_deref() {
        Some("approved") => {
            if let Some(reg_id) = existing_reg.filter(|s| !s.trim().is_empty()) {
                let machine_id = meta_get(conn, META_MACHINE_ID)?;
                return Ok(EnrollmentOutcome::Approved(EnrolledRegistration {
                    registration_id: reg_id,
                    machine_id,
                }));
            }
        }
        None => {
            // Support pre-seeded registrations where registration_id was persisted directly.
            if let Some(reg_id) = existing_reg.filter(|s| !s.trim().is_empty()) {
                meta_set(conn, META_ENROLLMENT_STATE, "approved")?;
                let machine_id = meta_get(conn, META_MACHINE_ID)?;
                return Ok(EnrollmentOutcome::Approved(EnrolledRegistration {
                    registration_id: reg_id,
                    machine_id,
                }));
            }
        }
        Some("rejected") => {
            eprintln!("Enrollment was REJECTED by the server.");
            eprintln!("Telemetry will not be sent. Run `aoc run --re-enroll` to explicitly retry enrollment.");
            return Ok(EnrollmentOutcome::Rejected);
        }
        Some("revoked") => {
            eprintln!("This observer registration has been REVOKED.");
            eprintln!("Telemetry will not be sent. Run `aoc run --re-enroll` to generate a new key and request fresh approval.");
            return Ok(EnrollmentOutcome::Revoked);
        }
        _ => {}
    }

    let (origin, base_path) = split_server_url(server_url);
    let local_fingerprint = key_fingerprint(&signing_key.verifying_key());
    meta_set(conn, META_ENROLLMENT_FINGERPRINT, &local_fingerprint)?;

    let mut request_retry_attempt: u32 = 0;

    loop {
        // Check if we already have a pending request_id from a previous run.
        let mut active_request_id = if meta_get(conn, META_ENROLLMENT_STATE)?.as_deref()
            == Some("pending")
        {
            meta_get(conn, META_ENROLLMENT_REQUEST_ID)?
                .filter(|s| !s.trim().is_empty())
        } else {
            None
        };

        if let Some(ref req_id) = active_request_id {
            let code = meta_get(conn, META_ENROLLMENT_CODE)?
                .unwrap_or_else(|| "(pending)".to_string());
            let fp = meta_get(conn, META_ENROLLMENT_FINGERPRINT)?
                .unwrap_or_else(|| local_fingerprint.clone());
            let exp = meta_get(conn, META_ENROLLMENT_EXPIRES_AT)?
                .unwrap_or_else(|| "unknown".to_string());
            print_pending_banner(server_url, req_id, &code, &fp, &exp);
        }

        // Step 1 & 2: Request challenge and submit signed enrollment request if we don't have one.
        if active_request_id.is_none() {
            match request_challenge_and_enroll(
                http,
                &origin,
                &base_path,
                audience,
                cfg,
                installation_id,
                signing_key,
            )
            .await
            {
                Ok(pending) => {
                    request_retry_attempt = 0;
                    meta_set(
                        conn,
                        META_ENROLLMENT_STATE,
                        enrollment_status_str(pending.status),
                    )?;
                    meta_set(conn, META_ENROLLMENT_REQUEST_ID, &pending.request_id)?;
                    meta_set(conn, META_ENROLLMENT_CODE, &pending.verification_code)?;
                    meta_set(conn, META_ENROLLMENT_FINGERPRINT, &pending.key_fingerprint)?;
                    meta_set(conn, META_ENROLLMENT_EXPIRES_AT, &pending.expires_at)?;

                    match pending.status {
                        EnrollmentStatus::Pending => {
                            print_pending_banner(
                                server_url,
                                &pending.request_id,
                                &pending.verification_code,
                                &pending.key_fingerprint,
                                &pending.expires_at,
                            );
                            active_request_id = Some(pending.request_id);
                        }
                        EnrollmentStatus::Rejected => {
                            let _ = meta_delete(conn, META_ENROLLMENT_CODE);
                            eprintln!("Enrollment request was REJECTED by the server.");
                            return Ok(EnrollmentOutcome::Rejected);
                        }
                        EnrollmentStatus::Revoked => {
                            let _ = meta_delete(conn, META_ENROLLMENT_CODE);
                            eprintln!("Enrollment request was REVOKED by the server.");
                            return Ok(EnrollmentOutcome::Revoked);
                        }
                        EnrollmentStatus::Approved => {
                            // Unlikely on initial submission; poll once to fetch registration_id.
                            active_request_id = Some(pending.request_id);
                        }
                        EnrollmentStatus::Expired => {
                            tracing::warn!("enrollment request immediately expired; retrying after backoff");
                        }
                    }
                }
                Err(err) => {
                    request_retry_attempt = request_retry_attempt.saturating_add(1);
                    let delay = jittered_backoff(request_retry_attempt, 2_000, 30_000);
                    tracing::warn!(
                        attempt = request_retry_attempt,
                        delay_ms = delay.as_millis() as u64,
                        error = %err,
                        "enrollment request failed; retrying after backoff"
                    );
                    if sleep_or_ctrl_c(delay).await {
                        return Ok(EnrollmentOutcome::Interrupted);
                    }
                    continue;
                }
            }
        }

        let Some(request_id) = active_request_id else {
            request_retry_attempt = request_retry_attempt.saturating_add(1);
            let delay = jittered_backoff(request_retry_attempt, 5_000, 30_000);
            if sleep_or_ctrl_c(delay).await {
                return Ok(EnrollmentOutcome::Interrupted);
            }
            continue;
        };

        // Step 3: Poll signed status endpoint with bounded backoff + jitter.
        let mut poll_attempt: u32 = 0;
        loop {
            poll_attempt = poll_attempt.saturating_add(1);
            let delay = poll_backoff(poll_attempt);
            if sleep_or_ctrl_c(delay).await {
                return Ok(EnrollmentOutcome::Interrupted);
            }

            match poll_enrollment_status(
                http,
                &origin,
                &base_path,
                audience,
                installation_id,
                signing_key,
                &request_id,
            )
            .await
            {
                Ok(PollResult::Status(resp)) => {
                    meta_set(
                        conn,
                        META_ENROLLMENT_STATE,
                        enrollment_status_str(resp.status),
                    )?;
                    meta_set(conn, META_ENROLLMENT_FINGERPRINT, &resp.key_fingerprint)?;
                    if let Some(ref code) = resp.verification_code {
                        meta_set(conn, META_ENROLLMENT_CODE, code)?;
                    }
                    if let Some(ref exp) = resp.expires_at {
                        meta_set(conn, META_ENROLLMENT_EXPIRES_AT, exp)?;
                    }

                    match resp.status {
                        EnrollmentStatus::Pending => {
                            tracing::debug!(
                                request_id = %resp.request_id,
                                poll_attempt,
                                "enrollment still pending approval"
                            );
                        }
                        EnrollmentStatus::Approved => {
                            let Some(reg_id) =
                                resp.registration_id.filter(|s| !s.trim().is_empty())
                            else {
                                tracing::warn!(
                                    request_id = %resp.request_id,
                                    "server reported approved without registration_id; continuing poll"
                                );
                                continue;
                            };
                            meta_set(conn, META_REGISTRATION_ID, &reg_id)?;
                            meta_set(
                                conn,
                                crate::outbox::schema::META_REGISTERED_SERVER,
                                server_url.trim_end_matches('/'),
                            )?;
                            if let Some(ref mid) = resp.machine_id {
                                meta_set(conn, META_MACHINE_ID, mid)?;
                            }
                            meta_set(conn, META_ENROLLMENT_STATE, "approved")?;
                            let _ = meta_delete(conn, META_ENROLLMENT_CODE);
                            let _ = meta_delete(conn, META_ENROLLMENT_EXPIRES_AT);

                            println!("=== AOC Observer Enrollment Approved ===");
                            println!("Registration ID:   {reg_id}");
                            if let Some(ref mid) = resp.machine_id {
                                println!("Machine ID:        {mid}");
                            }
                            println!("Key Fingerprint:   {}", resp.key_fingerprint);

                            return Ok(EnrollmentOutcome::Approved(EnrolledRegistration {
                                registration_id: reg_id,
                                machine_id: resp.machine_id,
                            }));
                        }
                        EnrollmentStatus::Rejected => {
                            let _ = meta_delete(conn, META_ENROLLMENT_CODE);
                            let _ = meta_delete(conn, META_ENROLLMENT_EXPIRES_AT);
                            eprintln!("=== AOC Observer Enrollment Rejected ===");
                            eprintln!(
                                "Request {} was rejected by the owner. Stopping telemetry.",
                                resp.request_id
                            );
                            eprintln!("Run `aoc run --re-enroll` to explicitly request enrollment again.");
                            return Ok(EnrollmentOutcome::Rejected);
                        }
                        EnrollmentStatus::Revoked => {
                            let _ = meta_delete(conn, META_ENROLLMENT_CODE);
                            let _ = meta_delete(conn, META_ENROLLMENT_EXPIRES_AT);
                            eprintln!("=== AOC Observer Registration Revoked ===");
                            eprintln!("This installation was revoked. Stopping telemetry.");
                            eprintln!("Run `aoc run --re-enroll` to generate a new key and request fresh approval.");
                            return Ok(EnrollmentOutcome::Revoked);
                        }
                        EnrollmentStatus::Expired => {
                            tracing::info!(
                                request_id = %resp.request_id,
                                "enrollment request expired; will request a fresh challenge after backoff"
                            );
                            let _ = meta_delete(conn, META_ENROLLMENT_REQUEST_ID);
                            let _ = meta_delete(conn, META_ENROLLMENT_CODE);
                            let _ = meta_delete(conn, META_ENROLLMENT_EXPIRES_AT);
                            request_retry_attempt = request_retry_attempt.saturating_add(1);
                            let retry_delay = jittered_backoff(request_retry_attempt, 5_000, 30_000);
                            if sleep_or_ctrl_c(retry_delay).await {
                                return Ok(EnrollmentOutcome::Interrupted);
                            }
                            break;
                        }
                    }
                }
                Ok(PollResult::NotFound) => {
                    tracing::warn!(
                        request_id = %request_id,
                        "enrollment request not found on server; starting fresh enrollment"
                    );
                    let _ = meta_set(conn, META_ENROLLMENT_STATE, "expired");
                    let _ = meta_delete(conn, META_ENROLLMENT_REQUEST_ID);
                    let _ = meta_delete(conn, META_ENROLLMENT_CODE);
                    let _ = meta_delete(conn, META_ENROLLMENT_EXPIRES_AT);
                    request_retry_attempt = request_retry_attempt.saturating_add(1);
                    let retry_delay = jittered_backoff(request_retry_attempt, 3_000, 30_000);
                    if sleep_or_ctrl_c(retry_delay).await {
                        return Ok(EnrollmentOutcome::Interrupted);
                    }
                    break;
                }
                Ok(PollResult::Revoked) => {
                    meta_set(conn, META_ENROLLMENT_STATE, "revoked")?;
                    let _ = meta_delete(conn, META_ENROLLMENT_CODE);
                    eprintln!("=== AOC Observer Registration Revoked ===");
                    return Ok(EnrollmentOutcome::Revoked);
                }
                Err(err) => {
                    tracing::warn!(
                        request_id = %request_id,
                        poll_attempt,
                        error = %err,
                        "enrollment status poll failed; will retry"
                    );
                }
            }
        }
    }
}

/// One-shot signed status check for a stored `enrollment_request_id` (used by telemetry loop to
/// distinguish a revoked registration from transient 401 errors).
pub async fn check_enrollment_status_once(
    http: &reqwest::Client,
    server_url: &str,
    audience: &str,
    installation_id: &str,
    signing_key: &SigningKey,
    request_id: &str,
) -> Result<Option<EnrollmentStatus>, String> {
    let (origin, base_path) = split_server_url(server_url);
    match poll_enrollment_status(
        http,
        &origin,
        &base_path,
        audience,
        installation_id,
        signing_key,
        request_id,
    )
    .await?
    {
        PollResult::Status(resp) => Ok(Some(resp.status)),
        PollResult::Revoked => Ok(Some(EnrollmentStatus::Revoked)),
        PollResult::NotFound => Ok(None),
    }
}

async fn request_challenge_and_enroll(
    http: &reqwest::Client,
    origin: &str,
    base_path: &str,
    audience: &str,
    cfg: &ObserverConfig,
    installation_id: &str,
    signing_key: &SigningKey,
) -> Result<EnrollmentPendingResponse, String> {
    // 1. Obtain short-lived challenge
    let challenge_path = format!("{base_path}/api/v1/enrollment/challenges");
    let challenge_url = format!("{origin}{challenge_path}");
    let challenge_resp = http
        .post(&challenge_url)
        .header("Content-Type", "application/json")
        .body("{}")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("POST {challenge_path} failed: {e}"))?;

    let challenge_status = challenge_resp.status();
    let challenge_text = challenge_resp.text().await.unwrap_or_default();
    if !challenge_status.is_success() {
        return Err(format!(
            "POST {challenge_path} returned HTTP {}: {}",
            challenge_status.as_u16(),
            snippet(&challenge_text)
        ));
    }

    let challenge: EnrollmentChallengeResponse = serde_json::from_str(&challenge_text)
        .map_err(|e| format!("invalid EnrollmentChallengeResponse JSON: {e}"))?;

    // 2. Submit signed enrollment request proving key possession + challenge binding
    let req_body = EnrollmentRequest {
        v: WIRE_VERSION,
        installation_id: installation_id.to_string(),
        challenge: challenge.challenge,
        pubkey: pubkey_b64url(signing_key),
        inventory: gather_inventory(cfg.rustdesk_id.clone()),
    };
    let body_bytes = serde_json::to_vec(&req_body)
        .map_err(|e| format!("failed to serialize EnrollmentRequest: {e}"))?;

    let req_path = format!("{base_path}/api/v1/enrollment/requests");
    let req_url = format!("{origin}{req_path}");
    let headers = sign_enrollment(
        signing_key,
        installation_id,
        "POST",
        &req_path,
        audience,
        &body_bytes,
    );

    let mut req = http
        .post(&req_url)
        .header("Content-Type", "application/json")
        .timeout(Duration::from_secs(10));
    for (k, v) in headers.to_header_map() {
        req = req.header(k, v);
    }

    let resp = req
        .body(body_bytes)
        .send()
        .await
        .map_err(|e| format!("POST {req_path} failed: {e}"))?;

    let status = resp.status();
    let resp_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "POST {req_path} returned HTTP {}: {}",
            status.as_u16(),
            snippet(&resp_text)
        ));
    }

    serde_json::from_str::<EnrollmentPendingResponse>(&resp_text)
        .map_err(|e| format!("invalid EnrollmentPendingResponse JSON: {e}"))
}

enum PollResult {
    Status(EnrollmentStatusResponse),
    NotFound,
    Revoked,
}

async fn poll_enrollment_status(
    http: &reqwest::Client,
    origin: &str,
    base_path: &str,
    audience: &str,
    installation_id: &str,
    signing_key: &SigningKey,
    request_id: &str,
) -> Result<PollResult, String> {
    let path = format!("{base_path}/api/v1/enrollment/requests/{request_id}/status");
    let url = format!("{origin}{path}");
    let headers = sign_enrollment(signing_key, installation_id, "GET", &path, audience, b"");

    let mut req = http.get(&url).timeout(Duration::from_secs(10));
    for (k, v) in headers.to_header_map() {
        req = req.header(k, v);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("GET {path} failed: {e}"))?;

    let status = resp.status();
    let resp_text = resp.text().await.unwrap_or_default();

    if status.as_u16() == 404 || status.as_u16() == 410 {
        return Ok(PollResult::NotFound);
    }
    if (status.as_u16() == 401 || status.as_u16() == 403)
        && resp_text.to_ascii_uppercase().contains("REVOKED")
    {
        return Ok(PollResult::Revoked);
    }
    if !status.is_success() {
        return Err(format!(
            "GET {path} returned HTTP {}: {}",
            status.as_u16(),
            snippet(&resp_text)
        ));
    }

    let parsed = serde_json::from_str::<EnrollmentStatusResponse>(&resp_text)
        .map_err(|e| format!("invalid EnrollmentStatusResponse JSON: {e}"))?;
    Ok(PollResult::Status(parsed))
}

fn print_pending_banner(
    server_url: &str,
    request_id: &str,
    verification_code: &str,
    key_fingerprint: &str,
    expires_at: &str,
) {
    println!("=== AOC Observer Enrollment Pending ===");
    println!("Server:            {server_url}");
    println!("Request ID:        {request_id}");
    println!("Verification Code: {verification_code}");
    println!("Key Fingerprint:   {key_fingerprint}");
    println!("Expires At:        {expires_at}");
    println!("Compare the verification code and fingerprint on the dashboard to approve this machine.");
}

/// Gentle polling backoff: 2s, 3s, 5s, 8s, capped at 10s with ±20% jitter.
fn poll_backoff(attempt: u32) -> Duration {
    let base_ms: u64 = match attempt {
        0 | 1 => 2_000,
        2 => 3_000,
        3 => 5_000,
        4 => 8_000,
        _ => 10_000,
    };
    apply_jitter(base_ms, 0.20)
}

/// Exponential backoff with ±25% jitter.
pub fn jittered_backoff(attempt: u32, base_ms: u64, cap_ms: u64) -> Duration {
    let shift = attempt.saturating_sub(1).min(10);
    let raw = base_ms.saturating_mul(1u64 << shift).min(cap_ms);
    apply_jitter(raw, 0.25)
}

fn apply_jitter(base_ms: u64, fraction: f64) -> Duration {
    let mut rng = rand::thread_rng();
    let factor: f64 = rng.gen_range((1.0 - fraction)..=(1.0 + fraction));
    let ms = ((base_ms as f64) * factor).round().max(100.0) as u64;
    Duration::from_millis(ms)
}

async fn sleep_or_ctrl_c(duration: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(duration) => false,
        _ = shutdown_signal() => true,
    }
}

fn snippet(s: &str) -> String {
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
