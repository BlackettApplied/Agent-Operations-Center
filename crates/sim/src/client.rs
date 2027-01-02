use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aoc_protocol::signing::{sign_telemetry, SigningKey};
use aoc_protocol::wire::{
    EventBatchRequest, EventBatchResponse, EventEnvelope, EventIngestStatus, EventSource,
    EventSourceKind, HostMetrics, ProviderCoverage, SessionRef, SnapshotHeartbeat, SnapshotOutbox,
    SnapshotResponse, SnapshotSessionItem, SnapshotSessions, TelemetrySnapshot, WireEvent,
    WIRE_VERSION,
};
use aoc_protocol::Provider;
use rand::Rng;
use tokio::sync::Mutex;

use crate::fleet::{SimMachineRecord, SIM_OBSERVER_VERSION};
use crate::util::{new_uuid_v7, now_rfc3339_utc};

/// Split a server base URL into `(origin, base_path)` with no trailing slash.
/// Example: `"http://127.0.0.1:3001/"` -> `("http://127.0.0.1:3001", "")`.
pub fn split_server_url(server: &str) -> (String, String) {
    let trimmed = server.trim().trim_end_matches('/');
    if let Some(scheme_end) = trimmed.find("://") {
        let rest_start = scheme_end + 3;
        if let Some(slash_rel) = trimmed[rest_start..].find('/') {
            let split = rest_start + slash_rel;
            return (trimmed[..split].to_string(), trimmed[split..].to_string());
        }
    }
    (trimmed.to_string(), String::new())
}

pub struct PendingEvent {
    pub source: EventSource,
    pub session: Option<SessionRef>,
    pub turn_id: Option<String>,
    pub event: WireEvent,
}

struct MachineState {
    next_seq: u64,
    reconciled_through_seq: u64,
    provider_last_event: HashMap<Provider, String>,
    sessions: BTreeMap<String, (Provider, String)>,
    /// Terminal events for operations that already emitted starts before the machine paused.
    deferred_terminals: Vec<PendingEvent>,
}

pub struct MachineRuntime {
    pub record: SimMachineRecord,
    signing_key: SigningKey,
    stream_id: String,
    started_at: Instant,
    origin: String,
    base_path: String,
    audience: String,
    http: reqwest::Client,
    paused: AtomicBool,
    installed_providers: Vec<Provider>,
    state: Mutex<MachineState>,
}

impl MachineRuntime {
    pub fn new(
        record: SimMachineRecord,
        installed_providers: Vec<Provider>,
        server: &str,
        audience: &str,
        http: reqwest::Client,
    ) -> Result<Self, String> {
        let signing_key = record.signing_key()?;
        let (origin, base_path) = split_server_url(server);
        Ok(Self {
            record,
            signing_key,
            stream_id: new_uuid_v7(),
            started_at: Instant::now(),
            origin,
            base_path,
            audience: audience.to_string(),
            http,
            paused: AtomicBool::new(false),
            installed_providers,
            state: Mutex::new(MachineState {
                next_seq: 1,
                reconciled_through_seq: 0,
                provider_last_event: HashMap::new(),
                sessions: BTreeMap::new(),
                deferred_terminals: Vec::new(),
            }),
        })
    }

    pub fn name(&self) -> &str {
        &self.record.name
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Send a single event as a 1-item batch (respects `paused`).
    /// Returns `true` if the event was emitted (machine not paused), `false` if skipped while paused.
    pub async fn send_event(&self, event: PendingEvent) -> bool {
        self.send_events(vec![event]).await
    }

    /// Emit terminal events for an already-started operation immediately if unpaused,
    /// or retain them for automatic delivery on resume if paused.
    pub async fn send_or_defer_terminals(&self, pending: Vec<PendingEvent>) {
        if pending.is_empty() {
            return;
        }
        let mut st = self.state.lock().await;
        if self.is_paused() {
            st.deferred_terminals.extend(pending);
            return;
        }
        self.send_events_locked(&mut st, pending).await;
    }

    /// Flush any deferred terminal events once the machine is unpaused.
    pub async fn flush_deferred(&self) {
        if self.is_paused() {
            return;
        }
        let mut st = self.state.lock().await;
        if self.is_paused() || st.deferred_terminals.is_empty() {
            return;
        }
        self.send_events_locked(&mut st, Vec::new()).await;
    }

    /// Assign sequential `seq` numbers, log one line per event sent, POST signed batch,
    /// and log one line for the batch result.
    /// Returns `true` if emitted (or empty), `false` if skipped due to `paused`.
    pub async fn send_events(&self, pending: Vec<PendingEvent>) -> bool {
        if self.is_paused() {
            return false;
        }

        // Hold the per-machine lock across seq assignment + send so seq order is preserved
        // on the wire for this machine, while other machines run concurrently.
        let mut st = self.state.lock().await;
        if self.is_paused() {
            return false;
        }
        self.send_events_locked(&mut st, pending).await;
        true
    }

    async fn send_events_locked(&self, st: &mut MachineState, pending: Vec<PendingEvent>) {
        let mut all_pending = Vec::with_capacity(st.deferred_terminals.len() + pending.len());
        if !st.deferred_terminals.is_empty() {
            all_pending.append(&mut st.deferred_terminals);
        }
        all_pending.extend(pending);

        if all_pending.is_empty() {
            return;
        }

        let mut envelopes = Vec::with_capacity(all_pending.len());
        let mut max_seq = st.reconciled_through_seq;

        for item in all_pending {
            let seq = st.next_seq;
            st.next_seq += 1;
            max_seq = seq;

            let occurred_at = now_rfc3339_utc();
            if let Some(ref sref) = item.session {
                st.provider_last_event
                    .insert(sref.provider, occurred_at.clone());
                st.sessions
                    .insert(sref.id.clone(), (sref.provider, occurred_at.clone()));
            } else if let Some(prov) = item.source.provider {
                st.provider_last_event.insert(prov, occurred_at.clone());
            }

            let env = EventEnvelope {
                v: WIRE_VERSION,
                event_id: new_uuid_v7(),
                stream_id: self.stream_id.clone(),
                seq,
                occurred_at,
                source: item.source,
                session: item.session,
                turn_id: item.turn_id,
                event: item.event,
            };
            log_event_sent(self.name(), &env);
            envelopes.push(env);
        }

        let count = envelopes.len();
        let batch = EventBatchRequest {
            v: WIRE_VERSION,
            events: envelopes,
        };
        let body = match serde_json::to_vec(&batch) {
            Ok(b) => b,
            Err(err) => {
                eprintln!(
                    "{} BATCH  machine={} sent={} error=\"serialize failed: {}\"",
                    now_rfc3339_utc(),
                    self.name(),
                    count,
                    err
                );
                return;
            }
        };

        let path = format!("{}/api/v1/telemetry/events", self.base_path);
        let url = format!("{}{}", self.origin, path);
        let sig_headers = sign_telemetry(
            &self.signing_key,
            &self.record.registration_id,
            "POST",
            &path,
            &self.audience,
            &body,
        );

        let mut req = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .timeout(Duration::from_secs(5));
        for (k, v) in sig_headers.to_header_map() {
            req = req.header(k, v);
        }

        match req.body(body).send().await {
            Ok(resp) => {
                let status = resp.status();
                let resp_text = resp.text().await.unwrap_or_default();
                if status.is_success() {
                    st.reconciled_through_seq = st.reconciled_through_seq.max(max_seq);
                    match serde_json::from_str::<EventBatchResponse>(&resp_text) {
                        Ok(parsed) => {
                            let mut accepted = 0usize;
                            let mut duplicate = 0usize;
                            let mut rejected = 0usize;
                            let mut rej_reasons = Vec::new();
                            for r in &parsed.results {
                                match r.status {
                                    EventIngestStatus::Accepted => accepted += 1,
                                    EventIngestStatus::Duplicate => duplicate += 1,
                                    EventIngestStatus::Rejected => {
                                        rejected += 1;
                                        if let Some(ref why) = r.reason {
                                            rej_reasons.push(format!("{}:{why}", r.event_id));
                                        }
                                    }
                                }
                            }
                            if rej_reasons.is_empty() {
                                println!(
                                    "{} BATCH  machine={} status={} sent={} accepted={} duplicate={} rejected={} received_at={}",
                                    now_rfc3339_utc(),
                                    self.name(),
                                    status.as_u16(),
                                    count,
                                    accepted,
                                    duplicate,
                                    rejected,
                                    parsed.received_at
                                );
                            } else {
                                println!(
                                    "{} BATCH  machine={} status={} sent={} accepted={} duplicate={} rejected={} reasons=[{}] received_at={}",
                                    now_rfc3339_utc(),
                                    self.name(),
                                    status.as_u16(),
                                    count,
                                    accepted,
                                    duplicate,
                                    rejected,
                                    rej_reasons.join(", "),
                                    parsed.received_at
                                );
                            }
                        }
                        Err(_) => {
                            println!(
                                "{} BATCH  machine={} status={} sent={} body={}",
                                now_rfc3339_utc(),
                                self.name(),
                                status.as_u16(),
                                count,
                                compact_snippet(&resp_text)
                            );
                        }
                    }
                } else {
                    eprintln!(
                        "{} BATCH  machine={} status={} sent={} error={}",
                        now_rfc3339_utc(),
                        self.name(),
                        status.as_u16(),
                        count,
                        compact_snippet(&resp_text)
                    );
                }
            }
            Err(err) => {
                eprintln!(
                    "{} BATCH  machine={} status=ERR sent={} error=\"{}\"",
                    now_rfc3339_utc(),
                    self.name(),
                    count,
                    err
                );
            }
        }
    }

    /// Build and POST a signed `TelemetrySnapshot` (no-op while `paused`).
    pub async fn send_snapshot(&self) {
        if self.is_paused() {
            return;
        }

        let (reconciled_through_seq, coverage, session_items) = {
            let st = self.state.lock().await;
            let coverage = self
                .installed_providers
                .iter()
                .map(|&provider| ProviderCoverage {
                    provider,
                    hooks_installed: true,
                    last_event_at: st.provider_last_event.get(&provider).cloned(),
                    inbox_dropped: 0,
                    spool_backlog: 0,
                })
                .collect::<Vec<_>>();
            let items = st
                .sessions
                .iter()
                .map(|(id, (provider, last_event_at))| SnapshotSessionItem {
                    provider: *provider,
                    id: id.clone(),
                    last_event_at: last_event_at.clone(),
                })
                .collect::<Vec<_>>();
            (st.reconciled_through_seq, coverage, items)
        };

        let metrics = self.jittered_metrics();
        let session_count = session_items.len();
        let snapshot = TelemetrySnapshot {
            v: WIRE_VERSION,
            stream_id: self.stream_id.clone(),
            reconciled_through_seq,
            taken_at: now_rfc3339_utc(),
            heartbeat: SnapshotHeartbeat {
                uptime_s: self.started_at.elapsed().as_secs(),
                observer_version: SIM_OBSERVER_VERSION.to_string(),
            },
            metrics: Some(metrics.clone()),
            coverage,
            sessions: SnapshotSessions {
                complete: false,
                items: session_items,
            },
            outbox: SnapshotOutbox {
                depth: 0,
                dropped_total: 0,
            },
            rustdesk_id: None,
            quotas: Vec::new(),
            quotas_complete: None,
            account_status: None,
            message_results: None,
        };

        let body = match serde_json::to_vec(&snapshot) {
            Ok(b) => b,
            Err(err) => {
                eprintln!(
                    "{} SNAP   machine={} error=\"serialize failed: {}\"",
                    now_rfc3339_utc(),
                    self.name(),
                    err
                );
                return;
            }
        };

        let path = format!("{}/api/v1/telemetry/snapshot", self.base_path);
        let url = format!("{}{}", self.origin, path);
        let sig_headers = sign_telemetry(
            &self.signing_key,
            &self.record.registration_id,
            "POST",
            &path,
            &self.audience,
            &body,
        );

        let mut req = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .timeout(Duration::from_secs(5));
        for (k, v) in sig_headers.to_header_map() {
            req = req.header(k, v);
        }

        match req.body(body).send().await {
            Ok(resp) => {
                let status = resp.status();
                let resp_text = resp.text().await.unwrap_or_default();
                if status.is_success() {
                    let received = serde_json::from_str::<SnapshotResponse>(&resp_text)
                        .map(|r| r.received_at)
                        .unwrap_or_else(|_| "-".to_string());
                    println!(
                        "{} SNAP   machine={} status={} seq={} cpu={:.1}% mem={}/{}MB sessions={} received_at={}",
                        now_rfc3339_utc(),
                        self.name(),
                        status.as_u16(),
                        reconciled_through_seq,
                        metrics.cpu_pct,
                        metrics.mem_used_mb,
                        metrics.mem_total_mb,
                        session_count,
                        received
                    );
                } else {
                    eprintln!(
                        "{} SNAP   machine={} status={} seq={} error={}",
                        now_rfc3339_utc(),
                        self.name(),
                        status.as_u16(),
                        reconciled_through_seq,
                        compact_snippet(&resp_text)
                    );
                }
            }
            Err(err) => {
                eprintln!(
                    "{} SNAP   machine={} status=ERR seq={} error=\"{}\"",
                    now_rfc3339_utc(),
                    self.name(),
                    reconciled_through_seq,
                    err
                );
            }
        }
    }

    fn jittered_metrics(&self) -> HostMetrics {
        let (base_cpu, base_mem, mem_total, disk_free) = self.record.resource_profile();
        let mut rng = rand::thread_rng();
        let cpu_delta: f32 = rng.gen_range(-8.5..12.5);
        let mem_delta: i64 = rng.gen_range(-640..960);
        let cpu_pct = (base_cpu + cpu_delta).clamp(2.0, 96.0);
        let mem_used_mb = (base_mem as i64 + mem_delta).clamp(2_048, mem_total as i64 - 512) as u64;
        HostMetrics {
            cpu_pct: (cpu_pct * 10.0).round() / 10.0,
            mem_used_mb,
            mem_total_mb: mem_total,
            disk_free_mb: disk_free,
            ..Default::default()
        }
    }
}

pub fn observer_source() -> EventSource {
    EventSource {
        kind: EventSourceKind::Observer,
        provider: None,
        provider_version: None,
        adapter_version: SIM_OBSERVER_VERSION.to_string(),
    }
}

pub fn hook_source(provider: Provider) -> EventSource {
    let provider_version = match provider {
        Provider::ClaudeCode => "2.1.330",
        Provider::Codex => "0.169.0",
        Provider::Grok => "2.0.31",
    };
    EventSource {
        kind: EventSourceKind::AgentHook,
        provider: Some(provider),
        provider_version: Some(provider_version.to_string()),
        adapter_version: SIM_OBSERVER_VERSION.to_string(),
    }
}

pub fn signal_source(provider: Provider) -> EventSource {
    EventSource {
        kind: EventSourceKind::Signal,
        provider: Some(provider),
        provider_version: None,
        adapter_version: SIM_OBSERVER_VERSION.to_string(),
    }
}

fn log_event_sent(machine_name: &str, env: &EventEnvelope) {
    let session_str = env
        .session
        .as_ref()
        .map(|s| s.id.as_str())
        .unwrap_or("-");
    let turn_str = env.turn_id.as_deref().unwrap_or("-");
    let (event_type, detail) = describe_wire_event(&env.event);
    println!(
        "{} EVENT  machine={} seq={} type={} session={} turn={} {}",
        env.occurred_at, machine_name, env.seq, event_type, session_str, turn_str, detail
    );
}

fn describe_wire_event(event: &WireEvent) -> (&'static str, String) {
    match event {
        WireEvent::ObserverStarted(p) => (
            "observer.started",
            format!("os={:?} arch={} ver={}", p.os, p.arch, p.observer_version),
        ),
        WireEvent::ObserverGap(p) => (
            "observer.gap",
            format!("dropped={} reason={:?}", p.dropped_count, p.reason),
        ),
        WireEvent::SessionStarted(p) => (
            "session.started",
            format!(
                "project=\"{}\" branch={} app={:?}",
                p.project,
                p.branch.as_deref().unwrap_or("-"),
                p.host_app
            ),
        ),
        WireEvent::SessionEnded(p) => ("session.ended", format!("reason={}", p.reason)),
        WireEvent::TurnStarted(_) => ("turn.started", "state=working".to_string()),
        WireEvent::TurnCompleted(_) => ("turn.completed", "tier=your_move".to_string()),
        WireEvent::TurnFailed(p) => (
            "turn.failed",
            format!("reason={}", p.reason.as_deref().unwrap_or("-")),
        ),
        WireEvent::TurnInterrupted(_) => ("turn.interrupted", String::new()),
        WireEvent::ToolStarted(p) => (
            "tool.started",
            format!("tool={} id={}", p.tool_label, p.tool_use_id),
        ),
        WireEvent::ToolCompleted(p) => (
            "tool.completed",
            format!(
                "id={} duration_ms={}",
                p.tool_use_id,
                p.duration_ms
                    .map(|d| d.to_string())
                    .unwrap_or_else(|| "-".to_string())
            ),
        ),
        WireEvent::ToolFailed(p) => ("tool.failed", format!("id={}", p.tool_use_id)),
        WireEvent::ToolBatchCompleted(p) => (
            "tool.batch_completed",
            format!("ids=[{}]", p.tool_use_ids.join(",")),
        ),
        WireEvent::PermissionRequested(p) => (
            "permission.requested",
            format!(
                "tool={} id={} corr={:?}",
                p.tool_label,
                p.tool_use_id.as_deref().unwrap_or("-"),
                p.correlation
            ),
        ),
        WireEvent::SubagentStarted(p) => (
            "subagent.started",
            format!("agent={} type={}", p.agent_id, p.agent_type),
        ),
        WireEvent::SubagentCompleted(p) => (
            "subagent.completed",
            format!("agent={} type={}", p.agent_id, p.agent_type),
        ),
        WireEvent::SignalRaised(p) => (
            "signal.raised",
            format!(
                "kind={:?} id={} msg=\"{}\"",
                p.kind, p.signal_id, p.message
            ),
        ),
        WireEvent::SignalCleared(p) => ("signal.cleared", format!("scope={:?}", p.scope)),
        WireEvent::SessionBackground(p) => (
            "session.background",
            p.items
                .iter()
                .map(|i| format!("{}={}", i.kind, i.count))
                .collect::<Vec<_>>()
                .join(" "),
        ),
        WireEvent::SessionContext(p) => (
            "session.context",
            format!("title={:?}", p.title.as_deref().unwrap_or("")),
        ),
        WireEvent::UsageTokens(p) => (
            "usage.tokens",
            format!("buckets={}", p.buckets.len()),
        ),
    }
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
