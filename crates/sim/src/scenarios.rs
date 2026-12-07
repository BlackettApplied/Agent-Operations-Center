use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use aoc_protocol::wire::{
    TurnStartedPayload, ObserverStartedPayload, PermissionCorrelation, PermissionRequestedPayload,
    SessionRef, SessionStartedPayload, SignalClearScope, SignalClearedPayload, SignalKind,
    SignalRaisedPayload, SubagentPayload, ToolBatchCompletedPayload, ToolCompletedPayload,
    ToolFailedPayload, ToolStartedPayload, TurnCompletedPayload, WireEvent,
};
use aoc_protocol::Provider;
use clap::ValueEnum;
use rand::Rng;
use tokio::sync::{Mutex, MutexGuard, TryLockError};
use tokio::time::sleep;

use crate::client::{hook_source, observer_source, signal_source, MachineRuntime, PendingEvent};
use crate::fleet::{SessionSpec, SIM_OBSERVER_VERSION};
use crate::util::now_rfc3339_utc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ScenarioMode {
    All,
    Permission,
    Playtest,
    YourMove,
    Disconnect,
}

struct SessionState {
    turn_seq: u64,
    current_turn_id: String,
    tool_seq: u64,
    signal_seq: u64,
    subagent_seq: u64,
}

pub struct SessionRuntime {
    pub spec: SessionSpec,
    pub machine: Arc<MachineRuntime>,
    state: Mutex<SessionState>,
    /// Serializes focused scenarios and background operations on this session so a
    /// background op that already emitted starts always finishes its terminal events.
    activity_lock: Mutex<()>,
}

impl SessionRuntime {
    pub fn new(spec: SessionSpec, machine: Arc<MachineRuntime>) -> Self {
        let initial_turn = format!("turn-{}-1", spec.key);
        Self {
            spec,
            machine,
            state: Mutex::new(SessionState {
                turn_seq: 1,
                current_turn_id: initial_turn,
                tool_seq: 0,
                signal_seq: 0,
                subagent_seq: 0,
            }),
            activity_lock: Mutex::new(()),
        }
    }

    pub fn session_ref(&self) -> SessionRef {
        SessionRef {
            provider: self.spec.provider,
            id: self.spec.provider_session_id.to_string(),
        }
    }

    async fn current_turn(&self) -> String {
        self.state.lock().await.current_turn_id.clone()
    }

    async fn next_turn(&self) -> String {
        let mut st = self.state.lock().await;
        st.turn_seq += 1;
        st.current_turn_id = format!("turn-{}-{}", self.spec.key, st.turn_seq);
        st.current_turn_id.clone()
    }

    async fn next_tool_id(&self) -> String {
        let mut st = self.state.lock().await;
        st.tool_seq += 1;
        format!("toolu_{}_{:03}", self.spec.key, st.tool_seq)
    }

    async fn next_signal_id(&self) -> String {
        let mut st = self.state.lock().await;
        st.signal_seq += 1;
        format!("sig_{}_{:03}", self.spec.key, st.signal_seq)
    }

    async fn next_subagent_id(&self) -> String {
        let mut st = self.state.lock().await;
        st.subagent_seq += 1;
        format!("sub_{}_{:03}", self.spec.key, st.subagent_seq)
    }

    async fn lock_activity(&self) -> MutexGuard<'_, ()> {
        self.activity_lock.lock().await
    }

    fn try_lock_activity(&self) -> Result<MutexGuard<'_, ()>, TryLockError> {
        self.activity_lock.try_lock()
    }

    fn hook_event(&self, turn_id: Option<String>, event: WireEvent) -> PendingEvent {
        PendingEvent {
            source: hook_source(self.spec.provider),
            session: Some(self.session_ref()),
            turn_id,
            event,
        }
    }

    fn signal_event(&self, turn_id: Option<String>, event: WireEvent) -> PendingEvent {
        PendingEvent {
            source: signal_source(self.spec.provider),
            session: Some(self.session_ref()),
            turn_id,
            event,
        }
    }
}

pub struct FleetRuntime {
    pub machines: HashMap<String, Arc<MachineRuntime>>,
    pub machine_order: Vec<Arc<MachineRuntime>>,
    pub sessions: HashMap<&'static str, Arc<SessionRuntime>>,
    pub session_order: Vec<Arc<SessionRuntime>>,
    pub speed: f64,
}

impl FleetRuntime {
    pub fn scaled(&self, secs: f64) -> Duration {
        let adjusted = (secs / self.speed).max(0.15);
        Duration::from_secs_f64(adjusted)
    }

    pub fn snapshot_interval(&self) -> Duration {
        let adjusted = (10.0 / self.speed).clamp(2.0, 10.0);
        Duration::from_secs_f64(adjusted)
    }

    pub fn session(&self, key: &'static str) -> Option<Arc<SessionRuntime>> {
        self.sessions.get(key).cloned()
    }

    pub fn machine(&self, name: &str) -> Option<Arc<MachineRuntime>> {
        self.machines.get(name).cloned()
    }
}

/// Boot all 5 machines (`observer.started` + initial snapshot) and all 8 sessions
/// (`session.started` + `turn.started` + initial subagents).
pub async fn boot_fleet(fleet: &Arc<FleetRuntime>) {
    println!(
        "{} SIM    booting {} machines and {} sessions (speed={}x)",
        now_rfc3339_utc(),
        fleet.machine_order.len(),
        fleet.session_order.len(),
        fleet.speed
    );

    // 1. observer.started per machine
    let mut boot_handles = Vec::new();
    for m in &fleet.machine_order {
        let m = Arc::clone(m);
        boot_handles.push(tokio::spawn(async move {
            m.send_event(PendingEvent {
                source: observer_source(),
                session: None,
                turn_id: None,
                event: WireEvent::ObserverStarted(ObserverStartedPayload {
                    observer_version: SIM_OBSERVER_VERSION.to_string(),
                    os: m.record.os,
                    arch: m.record.arch().to_string(),
                }),
            })
            .await;
        }));
    }
    for h in boot_handles {
        let _ = h.await;
    }

    // 2. session.started + turn.started + initial subagents per session
    for s in &fleet.session_order {
        let turn_id = s.current_turn().await;
        let mut batch = vec![
            s.hook_event(
                None,
                WireEvent::SessionStarted(SessionStartedPayload {
                    project: s.spec.project.to_string(),
                    branch: Some(s.spec.branch.to_string()),
                    host_app: s.spec.host_app,
                    source: "startup".to_string(),
                    attended: None,
                    parent: None,
                }),
            ),
            s.hook_event(Some(turn_id.clone()), WireEvent::TurnStarted(TurnStartedPayload::default())),
        ];
        for (agent_id, agent_type) in s.spec.initial_subagents {
            batch.push(s.hook_event(
                Some(turn_id.clone()),
                WireEvent::SubagentStarted(SubagentPayload {
                    agent_id: (*agent_id).to_string(),
                    agent_type: (*agent_type).to_string(),
                }),
            ));
        }
        s.machine.send_events(batch).await;
    }

    // 3. Initial snapshots so all 5 machines appear online immediately
    let mut snap_handles = Vec::new();
    for m in &fleet.machine_order {
        let m = Arc::clone(m);
        snap_handles.push(tokio::spawn(async move {
            m.send_snapshot().await;
        }));
    }
    for h in snap_handles {
        let _ = h.await;
    }
}

/// Spawn all background snapshot tasks and scenario loops for the selected mode.
pub fn spawn_scenarios(fleet: Arc<FleetRuntime>, mode: ScenarioMode) -> Vec<tokio::task::JoinHandle<()>> {
    let mut handles = Vec::new();

    // Periodic snapshots (every ~10s per machine, staggered slightly)
    for (idx, machine) in fleet.machine_order.iter().enumerate() {
        let m = Arc::clone(machine);
        let interval = fleet.snapshot_interval();
        let initial_jitter = Duration::from_millis(400 * (idx as u64 + 1));
        handles.push(tokio::spawn(async move {
            sleep(interval + initial_jitter).await;
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                m.send_snapshot().await;
            }
        }));
    }

    // Background working telemetry keeps active Working sessions dynamic
    {
        let f = Arc::clone(&fleet);
        handles.push(tokio::spawn(run_background_activity(f)));
    }

    match mode {
        ScenarioMode::All => {
            handles.push(tokio::spawn(run_permission_loop(Arc::clone(&fleet), 5.0)));
            handles.push(tokio::spawn(run_playtest_loop(Arc::clone(&fleet), 12.0)));
            handles.push(tokio::spawn(run_your_move_loop(Arc::clone(&fleet), 8.0)));
            handles.push(tokio::spawn(run_disconnect_loop(
                Arc::clone(&fleet),
                35.0,
                60.0,
                false,
            )));
        }
        ScenarioMode::Permission => {
            handles.push(tokio::spawn(run_permission_loop(Arc::clone(&fleet), 2.0)));
        }
        ScenarioMode::Playtest => {
            handles.push(tokio::spawn(run_playtest_loop(Arc::clone(&fleet), 2.0)));
        }
        ScenarioMode::YourMove => {
            handles.push(tokio::spawn(run_your_move_loop(Arc::clone(&fleet), 2.0)));
        }
        ScenarioMode::Disconnect => {
            handles.push(tokio::spawn(run_disconnect_loop(
                Arc::clone(&fleet),
                15.0,
                30.0,
                true,
            )));
        }
    }

    handles
}

/// Permission scenario:
/// Alternates `permission.requested` -> `tool.completed` and `permission.requested` -> `tool.batch_completed`
/// on `Foliage engine` (workstation) and `Shader cache` (buildbox).
async fn run_permission_loop(fleet: Arc<FleetRuntime>, initial_delay_s: f64) {
    sleep(fleet.scaled(initial_delay_s)).await;
    let mut cycle: u64 = 0;

    loop {
        cycle += 1;

        // 1. Foliage engine (workstation, Claude Code): Approve Bash
        if let Some(s) = fleet.session("foliage") {
            let _guard = s.lock_activity().await;
            let turn_id = s.current_turn().await;
            let tool_id = s.next_tool_id().await;

            println!(
                "{} SCEN   [permission #{cycle}] foliage/workstation requesting Bash approval",
                now_rfc3339_utc()
            );
            s.machine
                .send_events(vec![
                    s.hook_event(
                        Some(turn_id.clone()),
                        WireEvent::ToolStarted(ToolStartedPayload {
                            tool_use_id: tool_id.clone(),
                            tool_label: "Bash".to_string(),
                        }),
                    ),
                    s.hook_event(
                        Some(turn_id.clone()),
                        WireEvent::PermissionRequested(PermissionRequestedPayload {
                            tool_label: "Bash".to_string(),
                            tool_use_id: Some(tool_id.clone()),
                            correlation: PermissionCorrelation::MatchedPreTool,
                            request_id: Some(format!("pr-{}", tool_id)),
                        }),
                    ),
                ])
                .await;

            sleep(fleet.scaled(20.0)).await;

            if cycle % 2 == 1 {
                // Resolved by tool.completed (approved)
                s.machine
                    .send_event(s.hook_event(
                        Some(turn_id),
                        WireEvent::ToolCompleted(ToolCompletedPayload {
                            resolved_request_id: None,
                            tool_use_id: tool_id,
                            duration_ms: Some(20_400),
                        }),
                    ))
                    .await;
            } else {
                // Resolved by tool.batch_completed (catches denied / batch resolution)
                s.machine
                    .send_event(s.hook_event(
                        Some(turn_id),
                        WireEvent::ToolBatchCompleted(ToolBatchCompletedPayload {
                            resolved_request_ids: vec![],
                            tool_use_ids: vec![tool_id],
                        }),
                    ))
                    .await;
            }
        }

        sleep(fleet.scaled(10.0)).await;

        // 2. Shader cache (buildbox, Claude Code): Approve Edit
        if let Some(s) = fleet.session("shader") {
            let _guard = s.lock_activity().await;
            let turn_id = s.current_turn().await;
            let tool_id = s.next_tool_id().await;

            println!(
                "{} SCEN   [permission #{cycle}] shader/buildbox requesting Edit approval",
                now_rfc3339_utc()
            );
            s.machine
                .send_events(vec![
                    s.hook_event(
                        Some(turn_id.clone()),
                        WireEvent::ToolStarted(ToolStartedPayload {
                            tool_use_id: tool_id.clone(),
                            tool_label: "Edit".to_string(),
                        }),
                    ),
                    s.hook_event(
                        Some(turn_id.clone()),
                        WireEvent::PermissionRequested(PermissionRequestedPayload {
                            tool_label: "Edit".to_string(),
                            tool_use_id: Some(tool_id.clone()),
                            correlation: PermissionCorrelation::Exact,
                            request_id: Some(format!("pr-{}", tool_id)),
                        }),
                    ),
                ])
                .await;

            sleep(fleet.scaled(15.0)).await;

            if cycle % 2 == 1 {
                s.machine
                    .send_event(s.hook_event(
                        Some(turn_id),
                        WireEvent::ToolBatchCompleted(ToolBatchCompletedPayload {
                            resolved_request_ids: vec![],
                            tool_use_ids: vec![tool_id],
                        }),
                    ))
                    .await;
            } else {
                s.machine
                    .send_event(s.hook_event(
                        Some(turn_id),
                        WireEvent::ToolCompleted(ToolCompletedPayload {
                            resolved_request_id: None,
                            tool_use_id: tool_id,
                            duration_ms: Some(15_200),
                        }),
                    ))
                    .await;
            }
        }

        sleep(fleet.scaled(10.0)).await;
    }
}

/// Playtest / Signal scenario:
/// Alternates `signal.raised` -> `signal.cleared` and `signal.raised` -> next `turn.started`
/// on `Metal rendering` (mini) and `Agent Operations Center` (MacBook Pro).
async fn run_playtest_loop(fleet: Arc<FleetRuntime>, initial_delay_s: f64) {
    sleep(fleet.scaled(initial_delay_s)).await;
    let mut cycle: u64 = 0;

    let playtest_messages = [
        "Metal 4 port ready, fly the shoreline at dusk",
        "Indirect draw culling pass ready for frame-time check",
        "Shadow cascade blend tweaked, verify foliage edges",
    ];

    loop {
        cycle += 1;

        // 1. Metal rendering (mini, Codex): Playtest signal
        if let Some(s) = fleet.session("metal") {
            let _guard = s.lock_activity().await;
            let turn_id = s.current_turn().await;
            let tool_id = s.next_tool_id().await;

            // Quick build tool before raising the playtest signal
            s.machine
                .send_event(s.hook_event(
                    Some(turn_id.clone()),
                    WireEvent::ToolStarted(ToolStartedPayload {
                        tool_use_id: tool_id.clone(),
                        tool_label: "Bash".to_string(),
                    }),
                ))
                .await;
            sleep(fleet.scaled(2.0)).await;

            let signal_id = s.next_signal_id().await;
            let msg = playtest_messages[(cycle as usize - 1) % playtest_messages.len()];
            println!(
                "{} SCEN   [playtest #{cycle}] metal/mini raising playtest signal",
                now_rfc3339_utc()
            );
            s.machine
                .send_events(vec![
                    s.hook_event(
                        Some(turn_id.clone()),
                        WireEvent::ToolCompleted(ToolCompletedPayload {
                            resolved_request_id: None,
                            tool_use_id: tool_id,
                            duration_ms: Some(2_100),
                        }),
                    ),
                    s.signal_event(
                        Some(turn_id.clone()),
                        WireEvent::SignalRaised(SignalRaisedPayload {
                            kind: SignalKind::Playtest,
                            message: msg.to_string(),
                            signal_id,
                        }),
                    ),
                ])
                .await;

            sleep(fleet.scaled(24.0)).await;

            if cycle % 2 == 1 {
                // Explicit `aoc signal --clear`
                s.machine
                    .send_event(s.signal_event(
                        Some(turn_id),
                        WireEvent::SignalCleared(SignalClearedPayload {
                            scope: SignalClearScope::Session,
                        }),
                    ))
                    .await;
            } else {
                // Cleared implicitly by the owner's next prompt (`turn.started`)
                let next_turn = s.next_turn().await;
                s.machine
                    .send_event(
                        s.hook_event(Some(next_turn), WireEvent::TurnStarted(TurnStartedPayload::default())),
                    )
                    .await;
            }
        }

        sleep(fleet.scaled(10.0)).await;

        // 2. Agent Operations Center (MacBook Pro, Claude Code): Review signal
        if let Some(s) = fleet.session("aoc") {
            let _guard = s.lock_activity().await;
            let turn_id = s.current_turn().await;
            let signal_id = s.next_signal_id().await;

            println!(
                "{} SCEN   [playtest #{cycle}] aoc/MacBook Pro raising review signal",
                now_rfc3339_utc()
            );
            s.machine
                .send_event(s.signal_event(
                    Some(turn_id.clone()),
                    WireEvent::SignalRaised(SignalRaisedPayload {
                        kind: SignalKind::Review,
                        message: "Wall layout density pass ready for a look".to_string(),
                        signal_id,
                    }),
                ))
                .await;

            sleep(fleet.scaled(16.0)).await;

            if cycle % 2 == 1 {
                let next_turn = s.next_turn().await;
                s.machine
                    .send_event(
                        s.hook_event(Some(next_turn), WireEvent::TurnStarted(TurnStartedPayload::default())),
                    )
                    .await;
            } else {
                s.machine
                    .send_event(s.signal_event(
                        Some(turn_id),
                        WireEvent::SignalCleared(SignalClearedPayload {
                            scope: SignalClearScope::Session,
                        }),
                    ))
                    .await;
            }
        }

        sleep(fleet.scaled(12.0)).await;
    }
}

/// Your-move scenario:
/// Transitions `Water system` (workstation), `Terrain tools` (air), and `Game client` (air)
/// through `turn.completed` -> Your move -> next `turn.started`.
async fn run_your_move_loop(fleet: Arc<FleetRuntime>, initial_delay_s: f64) {
    sleep(fleet.scaled(initial_delay_s)).await;
    let mut cycle: u64 = 0;

    loop {
        cycle += 1;
        println!(
            "{} SCEN   [your-move #{cycle}] completing turns on water, terrain, game-client",
            now_rfc3339_utc()
        );

        let targets = ["water", "terrain", "game-client"];
        let target_sessions: Vec<Arc<SessionRuntime>> = targets
            .iter()
            .filter_map(|key| fleet.session(key))
            .collect();
        let mut guards = Vec::with_capacity(target_sessions.len());

        // Enter Your move, staggered
        for (i, s) in target_sessions.iter().enumerate() {
            guards.push(s.lock_activity().await);
            let turn_id = s.current_turn().await;
            let tool_id = s.next_tool_id().await;
            let tool_label = match s.spec.provider {
                Provider::ClaudeCode => "Edit",
                Provider::Codex => "apply_patch",
            };
            s.machine
                .send_events(vec![
                    s.hook_event(
                        Some(turn_id.clone()),
                        WireEvent::ToolStarted(ToolStartedPayload {
                            tool_use_id: tool_id.clone(),
                            tool_label: tool_label.to_string(),
                        }),
                    ),
                    s.hook_event(
                        Some(turn_id.clone()),
                        WireEvent::ToolCompleted(ToolCompletedPayload {
                            resolved_request_id: None,
                            tool_use_id: tool_id,
                            duration_ms: Some(1_350),
                        }),
                    ),
                    s.hook_event(
                        Some(turn_id),
                        WireEvent::TurnCompleted(TurnCompletedPayload { excerpt: None }),
                    ),
                ])
                .await;
            if i + 1 < target_sessions.len() {
                sleep(fleet.scaled(6.0)).await;
            }
        }

        // Hold in Your move so the operator sees the quiet list
        sleep(fleet.scaled(20.0)).await;

        // Owner sends next prompts -> clear Your move back to Working
        for (i, (s, guard)) in target_sessions.iter().zip(guards.into_iter()).enumerate() {
            let next_turn = s.next_turn().await;
            s.machine
                .send_event(
                    s.hook_event(Some(next_turn), WireEvent::TurnStarted(TurnStartedPayload::default())),
                )
                .await;
            drop(guard);
            if i + 1 < target_sessions.len() {
                sleep(fleet.scaled(6.0)).await;
            }
        }

        sleep(fleet.scaled(10.0)).await;
    }
}

/// Disconnect scenario:
/// `air` stops sending snapshots (and events) for ~90 s so the server marks it stale (~30 s)
/// then unreachable (~60 s), and its sessions show `last_known`, then resumes snapshots & events.
async fn run_disconnect_loop(
    fleet: Arc<FleetRuntime>,
    warmup_s: f64,
    recovery_s: f64,
    prime_your_move: bool,
) {
    let Some(air) = fleet.machine("air") else {
        eprintln!(
            "{} SCEN   [disconnect] machine 'air' not found in fleet",
            now_rfc3339_utc()
        );
        return;
    };

    let game_session = fleet.session("game-client");
    let mut game_guard = None;

    if prime_your_move {
        sleep(fleet.scaled(3.0)).await;
        if let Some(ref game-client) = game_session {
            game_guard = Some(game-client.lock_activity().await);
            let turn_id = game-client.current_turn().await;
            game-client
                .machine
                .send_event(game-client.hook_event(
                    Some(turn_id),
                    WireEvent::TurnCompleted(TurnCompletedPayload { excerpt: None }),
                ))
                .await;
        }
    }

    sleep(fleet.scaled(warmup_s)).await;
    let mut cycle: u64 = 0;

    loop {
        cycle += 1;
        let silence_dur = fleet.scaled(90.0);
        println!(
            "{} SCEN   [disconnect #{cycle}] pausing machine=air snapshots & events for {:.1}s (server stale@30s, unreachable@60s)",
            now_rfc3339_utc(),
            silence_dur.as_secs_f64()
        );
        air.set_paused(true);

        sleep(silence_dur).await;

        println!(
            "{} SCEN   [disconnect #{cycle}] resuming machine=air snapshots & events",
            now_rfc3339_utc()
        );
        air.set_paused(false);
        // Deliver any terminal events from background ops that started just before pause
        air.flush_deferred().await;
        air.send_snapshot().await;

        // Emit fresh activity on air's sessions upon reconnect
        for key in ["game-client", "terrain"] {
            if let Some(s) = fleet.session(key) {
                let next_turn = s.next_turn().await;
                s.machine
                    .send_event(
                        s.hook_event(Some(next_turn), WireEvent::TurnStarted(TurnStartedPayload::default())),
                    )
                    .await;
                if prime_your_move && key == "game-client" {
                    drop(game_guard.take());
                }
            }
        }

        sleep(fleet.scaled(recovery_s)).await;

        if prime_your_move {
            if let Some(ref game-client) = game_session {
                let _ = game_guard.replace(game-client.lock_activity().await);
                let turn_id = game-client.current_turn().await;
                game-client
                    .machine
                    .send_event(game-client.hook_event(
                        Some(turn_id),
                        WireEvent::TurnCompleted(TurnCompletedPayload { excerpt: None }),
                    ))
                    .await;
            }
            sleep(fleet.scaled(5.0)).await;
        }
    }
}

/// Gentle background tool + subagent activity for non-blocked sessions so Working rows stay alive.
async fn run_background_activity(fleet: Arc<FleetRuntime>) {
    let claude_tools = ["Read", "Edit", "Bash", "Grep", "Agent"];
    let codex_tools = ["apply_patch", "Bash", "Read", "Grep"];
    let subagent_types = ["Explore", "Plan", "worker"];

    let mut tick: u64 = 0;
    loop {
        sleep(fleet.scaled(8.0)).await;
        tick += 1;

        let count = fleet.session_order.len();
        if count == 0 {
            continue;
        }

        // Rotate across 2 sessions each tick
        for offset in 0..2 {
            let idx = ((tick as usize) * 2 + offset) % count;
            let s = Arc::clone(&fleet.session_order[idx]);
            if s.machine.is_paused() {
                continue;
            }
            let Ok(_guard) = s.try_lock_activity() else {
                continue;
            };
            if s.machine.is_paused() {
                continue;
            }

            let turn_id = s.current_turn().await;
            let tool_id = s.next_tool_id().await;
            let (tool_label, duration_ms, should_fail) = {
                let mut rng = rand::thread_rng();
                let pool = match s.spec.provider {
                    Provider::ClaudeCode => &claude_tools[..],
                    Provider::Codex => &codex_tools[..],
                };
                let label = pool[rng.gen_range(0..pool.len())];
                let dur = rng.gen_range(450..4_200);
                let fail = rng.gen_ratio(1, 12);
                (label, dur, fail)
            };

            let started_tool = s
                .machine
                .send_event(s.hook_event(
                    Some(turn_id.clone()),
                    WireEvent::ToolStarted(ToolStartedPayload {
                        tool_use_id: tool_id.clone(),
                        tool_label: tool_label.to_string(),
                    }),
                ))
                .await;
            if !started_tool {
                continue;
            }

            // Occasionally also spin up and complete a short-lived subagent
            let spawned_sub = if tick % 3 == 0 && offset == 0 {
                let agent_id = s.next_subagent_id().await;
                let agent_type = subagent_types[(tick as usize) % subagent_types.len()].to_string();
                let started_sub = s
                    .machine
                    .send_event(s.hook_event(
                        Some(turn_id.clone()),
                        WireEvent::SubagentStarted(SubagentPayload {
                            agent_id: agent_id.clone(),
                            agent_type: agent_type.clone(),
                        }),
                    ))
                    .await;
                if started_sub {
                    Some((agent_id, agent_type))
                } else {
                    None
                }
            } else {
                None
            };

            sleep(fleet.scaled(1.6)).await;

            // Always emit matching terminal events for every start we emitted;
            // if the machine paused during the sleep, defer them for delivery on resume.
            let mut finish_events = Vec::new();
            if should_fail {
                finish_events.push(s.hook_event(
                    Some(turn_id.clone()),
                    WireEvent::ToolFailed(ToolFailedPayload {
                        resolved_request_id: None,
                        tool_use_id: tool_id,
                        duration_ms: Some(duration_ms),
                    }),
                ));
            } else {
                finish_events.push(s.hook_event(
                    Some(turn_id.clone()),
                    WireEvent::ToolCompleted(ToolCompletedPayload {
                        resolved_request_id: None,
                        tool_use_id: tool_id,
                        duration_ms: Some(duration_ms),
                    }),
                ));
            }
            if let Some((agent_id, agent_type)) = spawned_sub {
                finish_events.push(s.hook_event(
                    Some(turn_id),
                    WireEvent::SubagentCompleted(SubagentPayload {
                        agent_id,
                        agent_type,
                    }),
                ));
            }
            s.machine.send_or_defer_terminals(finish_events).await;
        }
    }
}
