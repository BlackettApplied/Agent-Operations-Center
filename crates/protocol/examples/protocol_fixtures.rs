use std::fs;
use std::path::PathBuf;

use aoc_protocol::view::{
    AccountQuota, AttentionItem, AttentionKind, AttentionStatus, AttentionTier, Confidence, CoverageGap,
    Evidence, EvidenceAtStyle, Fact, Freshness, Header, Machine, MachineConnectivity,
    MachineAccount, QuotaAlert, RecentSwitch, SessionCoverage, SessionRow, SessionState, Ts, WallSnapshot,
};
use aoc_protocol::wire::{
    TurnStartedPayload, EventBatchRequest, EventEnvelope, EventSource, EventSourceKind, HostApp,
    HostMetrics, ObserverGapPayload, ObserverGapReason, ObserverStartedPayload,
    PermissionCorrelation, PermissionRequestedPayload, ProviderCoverage, SessionRef,
    SessionStartedPayload, SignalClearScope, SignalClearedPayload, SignalKind, SignalRaisedPayload,
    SnapshotHeartbeat, SnapshotOutbox, SnapshotSessionItem, SnapshotSessions, SubagentPayload,
    ExtraUsage, QuotaLimit, QuotaReading, TelemetrySnapshot, ToolCompletedPayload, ToolStartedPayload, TurnCompletedPayload, WireEvent,
    AccountAutomation, AccountPlan, AccountStatus, HeldAccount, ProviderPlan, ProviderStatus, RankedAccount,
    SnapshotResponse, WIRE_VERSION,
};
use aoc_protocol::{Os, Provider, QuotaProvider};

fn main() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let out_dir = manifest_dir.join("../../fixtures/protocol");
    fs::create_dir_all(&out_dir).expect("create fixtures/protocol");

    // 1. Wire batch fixture with multiple v0 event types
    let wire_batch = build_wire_batch();
    let wire_batch_json =
        serde_json::to_string_pretty(&wire_batch).expect("serialize wire batch") + "\n";
    let wire_batch_rt: EventBatchRequest =
        serde_json::from_str(&wire_batch_json).expect("round-trip wire batch");
    assert_eq!(wire_batch, wire_batch_rt, "wire batch round-trip mismatch");
    let wire_batch_path = out_dir.join("wire-batch.json");
    fs::write(&wire_batch_path, wire_batch_json).expect("write wire-batch.json");

    // 2. Telemetry snapshot fixture (§4)
    let snapshot = build_snapshot();
    let snapshot_json =
        serde_json::to_string_pretty(&snapshot).expect("serialize snapshot") + "\n";
    let snapshot_rt: TelemetrySnapshot =
        serde_json::from_str(&snapshot_json).expect("round-trip snapshot");
    assert_eq!(snapshot, snapshot_rt, "snapshot round-trip mismatch");
    let snapshot_path = out_dir.join("snapshot.json");
    fs::write(&snapshot_path, snapshot_json).expect("write snapshot.json");

    let response = SnapshotResponse {
        received_at: snapshot.taken_at.clone(),
        quota_enabled: Some(true),
        role: Some(aoc_protocol::ObserverRole::Machine),
        account_plan: Some(AccountPlan {
            version: 1795802860000,
            expires_at: "2026-11-27T18:12:40Z".into(),
            providers: vec![ProviderPlan {
                provider: Provider::ClaudeCode,
                current_out: false,
                ranked: vec![RankedAccount {
                    account: "3f9a1c0d2b7e4a51".into(),
                    blocked_models: vec!["opus".into()],
                    observed_at: snapshot.taken_at.clone(),
                }],
                paced: true,
                leave_at: Some(98.5),
            }],
        }),
    };
    let json = serde_json::to_string_pretty(&response).unwrap() + "\n";
    assert_eq!(response, serde_json::from_str(&json).unwrap());
    fs::write(out_dir.join("snapshot-response.json"), json).unwrap();

    // 3. WallSnapshot fixture mirroring `snapAttention()` in plans/design/wall-v0.html
    let wall = build_wall_attention();
    let wall_json = serde_json::to_string_pretty(&wall).expect("serialize wall snapshot") + "\n";
    let wall_rt: WallSnapshot =
        serde_json::from_str(&wall_json).expect("round-trip wall snapshot");
    assert_eq!(wall, wall_rt, "wall snapshot round-trip mismatch");
    let wall_path = out_dir.join("wall-snapshot-attention.json");
    fs::write(&wall_path, wall_json).expect("write wall-snapshot-attention.json");

    println!("Wrote {}", wire_batch_path.display());
    println!("Wrote {}", snapshot_path.display());
    println!("Wrote {}", wall_path.display());
}

fn build_wire_batch() -> EventBatchRequest {
    let stream_id = "019ab7c0-1000-7000-8000-000000000001".to_string();
    let claude_source = EventSource {
        kind: EventSourceKind::AgentHook,
        provider: Some(Provider::ClaudeCode),
        provider_version: Some("2.1.330".to_string()),
        adapter_version: "0.1.0".to_string(),
    };
    let observer_source = EventSource {
        kind: EventSourceKind::Observer,
        provider: None,
        provider_version: None,
        adapter_version: "0.1.0".to_string(),
    };
    let signal_source = EventSource {
        kind: EventSourceKind::Signal,
        provider: Some(Provider::ClaudeCode),
        provider_version: None,
        adapter_version: "0.1.0".to_string(),
    };
    let session = Some(SessionRef {
        provider: Provider::ClaudeCode,
        id: "claude-sess-foliage-01".to_string(),
    });
    let turn_id = Some("turn-019ab7c0-a".to_string());

    EventBatchRequest {
        v: WIRE_VERSION,
        events: vec![
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2001-7000-8000-000000000001".to_string(),
                stream_id: stream_id.clone(),
                seq: 140,
                occurred_at: "2026-11-27T18:00:00Z".to_string(),
                source: observer_source.clone(),
                session: None,
                turn_id: None,
                event: WireEvent::ObserverStarted(ObserverStartedPayload {
                    observer_version: "0.1.0".to_string(),
                    os: Os::Windows,
                    arch: "x86_64".to_string(),
                }),
            },
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2002-7000-8000-000000000002".to_string(),
                stream_id: stream_id.clone(),
                seq: 141,
                occurred_at: "2026-11-27T18:01:00Z".to_string(),
                source: claude_source.clone(),
                session: session.clone(),
                turn_id: None,
                event: WireEvent::SessionStarted(SessionStartedPayload {
                    project: "Foliage engine".to_string(),
                    branch: Some("feat/instance-culling".to_string()),
                    host_app: HostApp::Cli,
                    source: "startup".to_string(),
                    attended: None,
                    parent: None,
                }),
            },
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2003-7000-8000-000000000003".to_string(),
                stream_id: stream_id.clone(),
                seq: 142,
                occurred_at: "2026-11-27T18:02:00Z".to_string(),
                source: claude_source.clone(),
                session: session.clone(),
                turn_id: turn_id.clone(),
                event: WireEvent::TurnStarted(TurnStartedPayload::default()),
            },
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2004-7000-8000-000000000004".to_string(),
                stream_id: stream_id.clone(),
                seq: 143,
                occurred_at: "2026-11-27T18:02:10Z".to_string(),
                source: claude_source.clone(),
                session: session.clone(),
                turn_id: turn_id.clone(),
                event: WireEvent::ToolStarted(ToolStartedPayload {
                    tool_use_id: "toolu_01ABC".to_string(),
                    tool_label: "Bash".to_string(),
                }),
            },
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2005-7000-8000-000000000005".to_string(),
                stream_id: stream_id.clone(),
                seq: 144,
                occurred_at: "2026-11-27T18:02:11Z".to_string(),
                source: claude_source.clone(),
                session: session.clone(),
                turn_id: turn_id.clone(),
                event: WireEvent::PermissionRequested(PermissionRequestedPayload {
                    tool_label: "Bash".to_string(),
                    tool_use_id: Some("toolu_01ABC".to_string()),
                    correlation: PermissionCorrelation::MatchedPreTool,
                    request_id: Some("pr_01".to_string()),
                }),
            },
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2006-7000-8000-000000000006".to_string(),
                stream_id: stream_id.clone(),
                seq: 145,
                occurred_at: "2026-11-27T18:02:45Z".to_string(),
                source: claude_source.clone(),
                session: session.clone(),
                turn_id: turn_id.clone(),
                event: WireEvent::ToolCompleted(ToolCompletedPayload {
                    tool_use_id: "toolu_01ABC".to_string(),
                    duration_ms: Some(35_000),
                    resolved_request_id: None,
                }),
            },
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2007-7000-8000-000000000007".to_string(),
                stream_id: stream_id.clone(),
                seq: 146,
                occurred_at: "2026-11-27T18:03:00Z".to_string(),
                source: claude_source.clone(),
                session: session.clone(),
                turn_id: turn_id.clone(),
                event: WireEvent::SubagentStarted(SubagentPayload {
                    agent_id: "sub_01".to_string(),
                    agent_type: "Explore".to_string(),
                }),
            },
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2008-7000-8000-000000000008".to_string(),
                stream_id: stream_id.clone(),
                seq: 147,
                occurred_at: "2026-11-27T18:05:00Z".to_string(),
                source: signal_source.clone(),
                session: session.clone(),
                turn_id: turn_id.clone(),
                event: WireEvent::SignalRaised(SignalRaisedPayload {
                    kind: SignalKind::Playtest,
                    message: "Instance culling LOD pass ready for shoreline test".to_string(),
                    signal_id: "sig_019ab7c0".to_string(),
                }),
            },
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2009-7000-8000-000000000009".to_string(),
                stream_id: stream_id.clone(),
                seq: 148,
                occurred_at: "2026-11-27T18:06:00Z".to_string(),
                source: signal_source,
                session: session.clone(),
                turn_id: turn_id.clone(),
                event: WireEvent::SignalCleared(SignalClearedPayload {
                    scope: SignalClearScope::Session,
                }),
            },
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2010-7000-8000-000000000010".to_string(),
                stream_id: stream_id.clone(),
                seq: 149,
                occurred_at: "2026-11-27T18:07:00Z".to_string(),
                source: claude_source,
                session,
                turn_id,
                event: WireEvent::TurnCompleted(TurnCompletedPayload { excerpt: None }),
            },
            EventEnvelope {
                v: WIRE_VERSION,
                event_id: "019ab7c0-2011-7000-8000-000000000011".to_string(),
                stream_id,
                seq: 150,
                occurred_at: "2026-11-27T18:07:30Z".to_string(),
                source: observer_source,
                session: None,
                turn_id: None,
                event: WireEvent::ObserverGap(ObserverGapPayload {
                    dropped_count: 2,
                    reason: ObserverGapReason::InboxBusy,
                    since: "2026-11-27T18:07:10Z".to_string(),
                }),
            },
        ],
    }
}

fn build_snapshot() -> TelemetrySnapshot {
    TelemetrySnapshot {
        v: WIRE_VERSION,
        stream_id: "019ab7c0-1000-7000-8000-000000000001".to_string(),
        reconciled_through_seq: 150,
        taken_at: "2026-11-27T18:07:40Z".to_string(),
        heartbeat: SnapshotHeartbeat {
            uptime_s: 3640,
            observer_version: "0.1.0".to_string(),
        },
        metrics: Some(HostMetrics {
            cpu_pct: 24.5,
            mem_used_mb: 18_432,
            mem_total_mb: 65_536,
            disk_free_mb: 412_000,
            ..Default::default()
        }),
        coverage: vec![
            ProviderCoverage {
                provider: Provider::ClaudeCode,
                hooks_installed: true,
                last_event_at: Some("2026-11-27T18:07:00Z".to_string()),
                inbox_dropped: 0,
                spool_backlog: 0,
            },
            ProviderCoverage {
                provider: Provider::Codex,
                hooks_installed: true,
                last_event_at: Some("2026-11-27T18:06:12Z".to_string()),
                inbox_dropped: 0,
                spool_backlog: 0,
            },
        ],
        sessions: SnapshotSessions {
            complete: false,
            items: vec![
                SnapshotSessionItem {
                    provider: Provider::ClaudeCode,
                    id: "claude-sess-foliage-01".to_string(),
                    last_event_at: "2026-11-27T18:07:00Z".to_string(),
                },
                SnapshotSessionItem {
                    provider: Provider::Codex,
                    id: "codex-sess-water-01".to_string(),
                    last_event_at: "2026-11-27T18:06:12Z".to_string(),
                },
            ],
        },
        outbox: SnapshotOutbox {
            depth: 0,
            dropped_total: 0,
        },
        rustdesk_id: None,
        quotas_complete: None,
        account_status: Some(AccountStatus {
            providers: vec![
                ProviderStatus {
                    provider: Provider::ClaudeCode,
                    automation: AccountAutomation::On,
                    last_switch: None,
                    deferred: None,
                },
                ProviderStatus {
                    provider: Provider::Codex,
                    automation: AccountAutomation::Off,
                    last_switch: None,
                    deferred: None,
                },
            ],
            held: vec![HeldAccount {
                provider: Provider::ClaudeCode,
                account: "3f9a1c0d2b7e4a51".into(),
                usable: true,
                in_use: true,
                login_expires_at: None,
            }],
            paced: true,
        }),
        quotas: vec![
            QuotaReading {
                login_expires_at: None,
                signed_out: false,
                provider: QuotaProvider::ClaudeCode,
                account: "3f9a1c0d2b7e4a51".to_string(),
                pool: None,
                label: Some("dev@example.com".to_string()),
                plan: Some("Max".to_string()),
                plan_at: Some("2026-11-27T12:00:00.000Z".to_string()),
                used_pct: Some(37.0),
                resets_at: Some("2026-12-02T09:00:00.000Z".to_string()),
                limits: Some(vec![
                    QuotaLimit {
                        kind: "week".into(),
                        label: None,
                        used_pct: 37.0,
                        resets_at: Some("2026-12-02T09:00:00.000Z".into()),
                    },
                    QuotaLimit {
                        kind: "week:opus".into(),
                        label: Some("Opus".into()),
                        used_pct: 82.0,
                        resets_at: Some("2026-12-02T09:00:00.000Z".into()),
                    },
                ]),
                extra_usage: Some(ExtraUsage {
                    enabled: false,
                    used_cents: Some(0.0),
                    limit_cents: None,
                }),
                observed_at: Some("2026-11-27T18:07:00.000Z".to_string()),
                source: "live".to_string(),
            },
            // Antigravity: one reading per pool, each with its own week.
            QuotaReading {
                login_expires_at: None,
                signed_out: false,
                provider: QuotaProvider::Antigravity,
                account: "a7c2e94b10d35f68".to_string(),
                pool: Some("gemini".to_string()),
                limits: None,
                extra_usage: None,
                label: Some("dev@example.com".to_string()),
                plan: Some("Pro".to_string()),
                plan_at: None,
                used_pct: Some(100.0),
                resets_at: Some("2026-11-30T07:02:06.000Z".to_string()),
                observed_at: Some("2026-11-27T18:07:00.000Z".to_string()),
                source: "live".to_string(),
            },
            QuotaReading {
                login_expires_at: None,
                signed_out: false,
                provider: QuotaProvider::Antigravity,
                account: "a7c2e94b10d35f68".to_string(),
                pool: Some("3p".to_string()),
                limits: None,
                extra_usage: None,
                label: Some("dev@example.com".to_string()),
                plan: Some("Pro".to_string()),
                plan_at: None,
                used_pct: Some(0.0),
                resets_at: None,
                observed_at: Some("2026-11-27T18:07:00.000Z".to_string()),
                source: "live".to_string(),
            },
        ],
    }
}

/// Deterministic LCG matching `plans/design/wall-v0.html` `rnd` / `trace`.
struct MockRng(u32);

impl MockRng {
    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.0 as f64) / ((1u64 << 32) as f64)
    }

    fn trace(&mut self, busy: f64, quiet_from: usize) -> [u8; 30] {
        let mut out = [0u8; 30];
        for (i, slot) in out.iter_mut().enumerate() {
            if i >= quiet_from {
                *slot = 0;
            } else if self.next_f64() < busy {
                *slot = 1 + (self.next_f64() * 8.0).floor() as u8;
            } else {
                *slot = 0;
            }
        }
        out
    }
}

fn build_wall_attention() -> WallSnapshot {
    const T0: Ts = 1_795_806_166_000;
    let ago = |secs: u64| -> Ts { T0 - secs * 1_000 };
    let mut rng = MockRng(27);

    let machines = vec![
        Machine {
            machine_id: "m-desk".to_string(),
            name: "workstation".to_string(),
            accounts: Some(vec![MachineAccount {
                provider: Provider::ClaudeCode,
                account: Some("3f9a1c0d2b7e4a51".into()),
                label: Some("dev@example.com".into()),
                automation: aoc_protocol::wire::AccountAutomation::On,
                waiting: None,
                missing: vec![],
                expiring: vec![],
                switches: vec![RecentSwitch {
                    from: Some("01d0ac0c0de00001".into()),
                    to: "3f9a1c0d2b7e4a51".into(),
                    at: ago(3600),
                    reason: aoc_protocol::wire::SwitchReason::Fleet,
                }],
            }]),
            os: Os::Windows,
            connectivity: MachineConnectivity::Online,
            offline_silenced: false,
            last_heartbeat_at: ago(2),
            rustdesk_id: Some("100200301".to_string()),
            session_count: 0,
            metrics: None,
            coverage: vec![],
            observer_version: None,
        },
        Machine {
            machine_id: "m-rip".to_string(),
            name: "buildbox".to_string(),
            accounts: None,
            os: Os::Windows,
            connectivity: MachineConnectivity::Online,
            offline_silenced: false,
            last_heartbeat_at: ago(4),
            rustdesk_id: Some("100200302".to_string()),
            session_count: 0,
            metrics: None,
            coverage: vec![],
            observer_version: None,
        },
        Machine {
            machine_id: "m-mbp".to_string(),
            name: "MacBook Pro".to_string(),
            accounts: None,
            os: Os::Macos,
            connectivity: MachineConnectivity::Online,
            offline_silenced: false,
            last_heartbeat_at: ago(1),
            rustdesk_id: Some("100200303".to_string()),
            session_count: 0,
            metrics: None,
            coverage: vec![],
            observer_version: None,
        },
        Machine {
            machine_id: "m-mini".to_string(),
            name: "mini".to_string(),
            accounts: None,
            os: Os::Macos,
            connectivity: MachineConnectivity::Online,
            offline_silenced: false,
            last_heartbeat_at: ago(3),
            rustdesk_id: Some("100200304".to_string()),
            session_count: 0,
            metrics: None,
            coverage: vec![],
            observer_version: None,
        },
        Machine {
            machine_id: "m-air".to_string(),
            name: "air".to_string(),
            accounts: None,
            os: Os::Macos,
            connectivity: MachineConnectivity::Online,
            offline_silenced: false,
            last_heartbeat_at: ago(2),
            rustdesk_id: Some("100200305".to_string()),
            session_count: 0,
            metrics: None,
            coverage: vec![],
            observer_version: None,
        },
    ];

    let sessions = vec![
        SessionRow {
            session_id: "s-foliage".to_string(),
            provider: Provider::ClaudeCode,
            project: "Foliage engine".to_string(),
            branch: Some("feat/instance-culling".to_string()),
            machine_id: "m-desk".to_string(),
            state: SessionState::NeedsYou,
            state_since: ago(2 * 60 + 9),
            turn_started_at: Some(ago(18 * 60)),
            last_event_at: Some(ago(4)),
            freshness: Freshness::Live,
            last_reported_at: None,
            confidence: Confidence::Confirmed,
            evidence: vec![
                Evidence {
                    code: "last_agent_event".to_string(),
                    text: "Last agent event".to_string(),
                    at: Some(ago(4)),
                    at_style: EvidenceAtStyle::Ago,
                },
                Evidence {
                    code: "subagents_active".to_string(),
                    text: "3 subagents active".to_string(),
                    at: None,
                    at_style: EvidenceAtStyle::Ago,
                },
            ],
            subagents_active: 3,
            facts: vec![],
            activity: Some(rng.trace(0.8, 30)),
            coverage: SessionCoverage::Full,
            activity_label: None,
            attended: true,
            host_app: None,
            ended_at: None,
            topic: None,
            last_prompt: None,
            last_message: None,
            last_message_at: None,
            agents: None,
        },
        SessionRow {
            session_id: "s-water".to_string(),
            provider: Provider::Codex,
            project: "Water system".to_string(),
            branch: Some("shoreline-foam".to_string()),
            machine_id: "m-desk".to_string(),
            state: SessionState::YourMove,
            state_since: ago(14 * 60 + 20),
            turn_started_at: Some(ago(7 * 60)),
            last_event_at: Some(ago(11)),
            freshness: Freshness::Live,
            last_reported_at: None,
            confidence: Confidence::Confirmed,
            evidence: vec![
                Evidence {
                    code: "last_agent_event".to_string(),
                    text: "Last agent event".to_string(),
                    at: Some(ago(11)),
                    at_style: EvidenceAtStyle::Ago,
                },
                Evidence {
                    code: "tool_running".to_string(),
                    text: "shell running".to_string(),
                    at: Some(ago(38)),
                    at_style: EvidenceAtStyle::Duration,
                },
            ],
            subagents_active: 0,
            facts: vec![],
            activity: Some(rng.trace(0.55, 30)),
            coverage: SessionCoverage::Full,
            activity_label: None,
            attended: true,
            host_app: None,
            ended_at: None,
            topic: None,
            last_prompt: None,
            last_message: None,
            last_message_at: None,
            agents: None,
        },
        SessionRow {
            session_id: "s-shader".to_string(),
            provider: Provider::ClaudeCode,
            project: "Shader cache".to_string(),
            branch: Some("fix/pso-stutter".to_string()),
            machine_id: "m-rip".to_string(),
            state: SessionState::Working,
            state_since: ago(26 * 60),
            turn_started_at: Some(ago(26 * 60)),
            last_event_at: Some(ago(12 * 60 + 8)),
            freshness: Freshness::Live,
            last_reported_at: None,
            confidence: Confidence::Inferred,
            evidence: vec![
                Evidence {
                    code: "tool_running".to_string(),
                    text: "Bash running".to_string(),
                    at: Some(ago(12 * 60 + 8)),
                    at_style: EvidenceAtStyle::Duration,
                },
                Evidence {
                    code: "no_agent_events".to_string(),
                    text: "no agent events since; not flagged as a stall".to_string(),
                    at: None,
                    at_style: EvidenceAtStyle::Ago,
                },
            ],
            subagents_active: 0,
            facts: vec![Fact {
                code: "quiet".to_string(),
                text: "Quiet".to_string(),
                since: ago(12 * 60 + 8),
                confidence: Confidence::Inferred,
            }],
            activity: Some(rng.trace(0.7, 5)),
            coverage: SessionCoverage::Full,
            activity_label: None,
            attended: true,
            host_app: None,
            ended_at: None,
            topic: None,
            last_prompt: None,
            last_message: None,
            last_message_at: None,
            agents: None,
        },
        SessionRow {
            session_id: "s-asset".to_string(),
            provider: Provider::Codex,
            project: "Asset pipeline".to_string(),
            branch: Some("main".to_string()),
            machine_id: "m-rip".to_string(),
            state: SessionState::Unknown,
            state_since: ago(31 * 60),
            turn_started_at: None,
            last_event_at: None,
            freshness: Freshness::Live,
            last_reported_at: None,
            confidence: Confidence::Confirmed,
            evidence: vec![
                Evidence {
                    code: "process_seen".to_string(),
                    text: "Codex process seen".to_string(),
                    at: Some(ago(4)),
                    at_style: EvidenceAtStyle::Ago,
                },
                Evidence {
                    code: "no_hook_events".to_string(),
                    text: "no hook events for".to_string(),
                    at: Some(ago(31 * 60)),
                    at_style: EvidenceAtStyle::Duration,
                },
                Evidence {
                    code: "hint".to_string(),
                    text: "run `aoc doctor` on buildbox".to_string(),
                    at: None,
                    at_style: EvidenceAtStyle::Ago,
                },
            ],
            subagents_active: 0,
            facts: vec![],
            activity: None,
            coverage: SessionCoverage::None,
            activity_label: None,
            attended: true,
            host_app: None,
            ended_at: None,
            topic: None,
            last_prompt: None,
            last_message: None,
            last_message_at: None,
            agents: None,
        },
        SessionRow {
            session_id: "s-metal".to_string(),
            provider: Provider::Codex,
            project: "Metal rendering".to_string(),
            branch: Some("metal4-port".to_string()),
            machine_id: "m-mini".to_string(),
            state: SessionState::NeedsYou,
            state_since: ago(48),
            turn_started_at: Some(ago(41 * 60)),
            last_event_at: Some(ago(2)),
            freshness: Freshness::Live,
            last_reported_at: None,
            confidence: Confidence::Confirmed,
            evidence: vec![
                Evidence {
                    code: "last_agent_event".to_string(),
                    text: "Last agent event".to_string(),
                    at: Some(ago(2)),
                    at_style: EvidenceAtStyle::Ago,
                },
                Evidence {
                    code: "subagents_active".to_string(),
                    text: "1 subagent active".to_string(),
                    at: None,
                    at_style: EvidenceAtStyle::Ago,
                },
            ],
            subagents_active: 1,
            facts: vec![],
            activity: Some(rng.trace(0.9, 30)),
            coverage: SessionCoverage::Full,
            activity_label: None,
            attended: true,
            host_app: None,
            ended_at: None,
            topic: None,
            last_prompt: None,
            last_message: None,
            last_message_at: None,
            agents: None,
        },
        SessionRow {
            session_id: "s-aoc".to_string(),
            provider: Provider::ClaudeCode,
            project: "Agent Operations Center".to_string(),
            branch: Some("m0-wall".to_string()),
            machine_id: "m-mbp".to_string(),
            state: SessionState::Working,
            state_since: ago(9 * 60),
            turn_started_at: Some(ago(9 * 60)),
            last_event_at: Some(ago(6)),
            freshness: Freshness::Live,
            last_reported_at: None,
            confidence: Confidence::Confirmed,
            evidence: vec![
                Evidence {
                    code: "last_agent_event".to_string(),
                    text: "Last agent event".to_string(),
                    at: Some(ago(6)),
                    at_style: EvidenceAtStyle::Ago,
                },
                Evidence {
                    code: "subagents_active".to_string(),
                    text: "2 subagents active".to_string(),
                    at: None,
                    at_style: EvidenceAtStyle::Ago,
                },
            ],
            subagents_active: 2,
            facts: vec![],
            activity: Some(rng.trace(0.75, 30)),
            coverage: SessionCoverage::Full,
            activity_label: None,
            attended: true,
            host_app: None,
            ended_at: None,
            topic: None,
            last_prompt: None,
            last_message: None,
            last_message_at: None,
            agents: None,
        },
        SessionRow {
            session_id: "s-game".to_string(),
            provider: Provider::ClaudeCode,
            project: "Game client".to_string(),
            branch: Some("ui-refresh".to_string()),
            machine_id: "m-air".to_string(),
            state: SessionState::YourMove,
            state_since: ago(3 * 60 + 31),
            turn_started_at: Some(ago(3 * 60)),
            last_event_at: Some(ago(1)),
            freshness: Freshness::Live,
            last_reported_at: None,
            confidence: Confidence::Confirmed,
            evidence: vec![Evidence {
                code: "last_agent_event".to_string(),
                text: "Last agent event".to_string(),
                at: Some(ago(1)),
                at_style: EvidenceAtStyle::Ago,
            }],
            subagents_active: 0,
            facts: vec![],
            activity: Some(rng.trace(0.6, 30)),
            coverage: SessionCoverage::Full,
            activity_label: None,
            attended: true,
            host_app: None,
            ended_at: None,
            topic: None,
            last_prompt: None,
            last_message: None,
            last_message_at: None,
            agents: None,
        },
        SessionRow {
            session_id: "s-terrain".to_string(),
            provider: Provider::Codex,
            project: "Terrain tools".to_string(),
            branch: Some("lod-stitching".to_string()),
            machine_id: "m-air".to_string(),
            state: SessionState::YourMove,
            state_since: ago(8 * 60 + 2),
            turn_started_at: Some(ago(15 * 60)),
            last_event_at: Some(ago(8)),
            freshness: Freshness::Live,
            last_reported_at: None,
            confidence: Confidence::Confirmed,
            evidence: vec![Evidence {
                code: "last_agent_event".to_string(),
                text: "Last agent event".to_string(),
                at: Some(ago(8)),
                at_style: EvidenceAtStyle::Ago,
            }],
            subagents_active: 0,
            facts: vec![],
            activity: Some(rng.trace(0.5, 30)),
            coverage: SessionCoverage::Full,
            activity_label: None,
            attended: true,
            host_app: None,
            ended_at: None,
            topic: None,
            last_prompt: None,
            last_message: None,
            last_message_at: None,
            agents: None,
        },
    ];

    let attention = vec![
        AttentionItem {
            id: "c-perm-1".to_string(),
            tier: AttentionTier::NeedsYou,
            kind: AttentionKind::Permission,
            title: "Approve Bash".to_string(),
            detail: None,
            tool_name: Some("Bash".to_string()),
            session_id: "s-foliage".to_string(),
            project: "Foliage engine".to_string(),
            provider: Provider::ClaudeCode,
            branch: Some("feat/instance-culling".to_string()),
            machine_id: "m-desk".to_string(),
            since: ago(2 * 60 + 9),
            confidence: Confidence::Confirmed,
            source_label: "permission hook".to_string(),
            evidence: vec![
                Evidence {
                    code: "turn_running".to_string(),
                    text: "turn running".to_string(),
                    at: Some(ago(20 * 60)),
                    at_style: EvidenceAtStyle::Duration,
                },
                Evidence {
                    code: "subagents_active".to_string(),
                    text: "3 subagents active".to_string(),
                    at: None,
                    at_style: EvidenceAtStyle::Ago,
                },
            ],
            clears_on: None,
            status: AttentionStatus::Open,
            freshness: Freshness::Live,
            acknowledged_at: None,
            also_open: 0,
        },
        AttentionItem {
            id: "c-sig-1".to_string(),
            tier: AttentionTier::NeedsYou,
            kind: AttentionKind::Playtest,
            title: "Playtest requested".to_string(),
            detail: Some("Metal 4 port ready, fly the shoreline at dusk".to_string()),
            tool_name: None,
            session_id: "s-metal".to_string(),
            project: "Metal rendering".to_string(),
            provider: Provider::Codex,
            branch: Some("metal4-port".to_string()),
            machine_id: "m-mini".to_string(),
            since: ago(48),
            confidence: Confidence::Confirmed,
            source_label: "aoc signal".to_string(),
            evidence: vec![],
            clears_on: Some("clears on your next prompt or `--clear`".to_string()),
            status: AttentionStatus::Open,
            freshness: Freshness::Live,
            acknowledged_at: None,
            also_open: 0,
        },
        AttentionItem {
            id: "c-turn-1".to_string(),
            tier: AttentionTier::YourMove,
            kind: AttentionKind::TurnDone,
            title: "Turn finished".to_string(),
            detail: None,
            tool_name: None,
            session_id: "s-water".to_string(),
            project: "Water system".to_string(),
            provider: Provider::Codex,
            branch: Some("shoreline-foam".to_string()),
            machine_id: "m-desk".to_string(),
            since: ago(14 * 60 + 20),
            confidence: Confidence::Confirmed,
            source_label: "turn-end hook".to_string(),
            evidence: vec![Evidence {
                code: "turn_ran".to_string(),
                text: "turn ran 23m".to_string(),
                at: None,
                at_style: EvidenceAtStyle::Ago,
            }],
            clears_on: None,
            status: AttentionStatus::Open,
            freshness: Freshness::Live,
            acknowledged_at: None,
            also_open: 0,
        },
        AttentionItem {
            id: "c-turn-2".to_string(),
            tier: AttentionTier::YourMove,
            kind: AttentionKind::TurnDone,
            title: "Turn finished".to_string(),
            detail: None,
            tool_name: None,
            session_id: "s-terrain".to_string(),
            project: "Terrain tools".to_string(),
            provider: Provider::Codex,
            branch: Some("lod-stitching".to_string()),
            machine_id: "m-air".to_string(),
            since: ago(8 * 60 + 2),
            confidence: Confidence::Confirmed,
            source_label: "turn-end hook".to_string(),
            evidence: vec![Evidence {
                code: "turn_ran".to_string(),
                text: "turn ran 15m".to_string(),
                at: None,
                at_style: EvidenceAtStyle::Ago,
            }],
            clears_on: None,
            status: AttentionStatus::Open,
            freshness: Freshness::Live,
            acknowledged_at: None,
            also_open: 0,
        },
        AttentionItem {
            id: "c-turn-3".to_string(),
            tier: AttentionTier::YourMove,
            kind: AttentionKind::TurnDone,
            title: "Turn finished".to_string(),
            detail: None,
            tool_name: None,
            session_id: "s-game".to_string(),
            project: "Game client".to_string(),
            provider: Provider::ClaudeCode,
            branch: Some("ui-refresh".to_string()),
            machine_id: "m-air".to_string(),
            since: ago(3 * 60 + 31),
            confidence: Confidence::Confirmed,
            source_label: "turn-end hook".to_string(),
            evidence: vec![
                Evidence {
                    code: "turn_ran".to_string(),
                    text: "turn ran 6m".to_string(),
                    at: None,
                    at_style: EvidenceAtStyle::Ago,
                },
                Evidence {
                    code: "subagents_active".to_string(),
                    text: "no subagents left running".to_string(),
                    at: None,
                    at_style: EvidenceAtStyle::Ago,
                },
            ],
            clears_on: None,
            status: AttentionStatus::Open,
            freshness: Freshness::Live,
            acknowledged_at: None,
            also_open: 0,
        },
    ];

    let coverage = vec![CoverageGap {
        id: "cg-1".to_string(),
        machine_id: "m-rip".to_string(),
        provider: Some(Provider::Codex),
        session_id: Some("s-asset".to_string()),
        text: "Codex hooks not delivering".to_string(),
        since: ago(31 * 60),
    }];

    WallSnapshot {
        server_time: T0,
        stream_id: "st_7f3a".to_string(),
        seq: 4812,
        header: Header {
            session_count: 8,
            waiting_count: 5,
            needs_you_count: 2,
            your_move_count: 3,
            longest_wait_since: Some(ago(14 * 60 + 20)),
            working_count: 2,
            longest_turn_since: Some(ago(26 * 60)),
            last_known_count: 0,
            unobserved_count: 1,
            machines_total: 5,
            machines_missing: 0,
            missing_machine_ids: vec![],
            idle_count: 0,
            coverage_observed: 7,
            coverage_total: 8,
            pending_enrollment_count: 0,
        },
        attention,
        sessions,
        machines,
        collectors: vec![],
        coverage,
        machine_attention: vec![],
        quota_alerts: Some(vec![QuotaAlert {
            provider: Provider::ClaudeCode,
            since: ago(60),
            account: "3f9a1c0d2b7e4a51".into(),
            label: Some("dev@example.com".into()),
            resets_at: Some(T0 + 3 * 86_400_000),
            unread: 0,
            billing_machines: vec!["workstation".into(), "MacBook Pro".into()],
        }]),
        quotas: vec![
            AccountQuota {
                collector_id: None,
                collector_since: None,
                collected_at: None,
                login_expires_at: None,
                signed_out: false,
                provider: QuotaProvider::ClaudeCode,
                account: "3f9a1c0d2b7e4a51".to_string(),
                pool: None,
                label: Some("dev@example.com".to_string()),
                plan: Some("Max".to_string()),
                used_pct: Some(98),
                resets_at: Some(T0 + 3 * 86_400_000),
                observed_at: Some(ago(60)),
                source: "live".to_string(),
                machine_ids: vec!["m-desk".to_string(), "m-mbp".to_string()],
            },
            AccountQuota {
                collector_id: None,
                collector_since: None,
                collected_at: None,
                login_expires_at: None,
                signed_out: false,
                provider: QuotaProvider::Antigravity,
                account: "a7c2e94b10d35f68".to_string(),
                pool: Some("gemini".to_string()),
                label: Some("dev@example.com".to_string()),
                plan: Some("Pro".to_string()),
                used_pct: Some(100),
                resets_at: Some(T0 + 2 * 86_400_000),
                observed_at: Some(ago(60)),
                source: "live".to_string(),
                machine_ids: vec!["m-desk".to_string()],
            },
            AccountQuota {
                collector_id: None,
                collector_since: None,
                collected_at: None,
                login_expires_at: None,
                signed_out: false,
                provider: QuotaProvider::Antigravity,
                account: "a7c2e94b10d35f68".to_string(),
                pool: Some("3p".to_string()),
                label: Some("dev@example.com".to_string()),
                plan: Some("Pro".to_string()),
                used_pct: Some(0),
                resets_at: None,
                observed_at: Some(ago(60)),
                source: "live".to_string(),
                machine_ids: vec!["m-desk".to_string()],
            },
        ],
        consultations: None,
        exchange: None,
    }
}
