import type {
  AttentionItem,
  CoverageGap,
  Evidence,
  Machine,
  MachineAttentionItem,
  PendingEnrollment,
  SessionRow,
  WallSnapshot,
} from "@aoc/protocol";

export type WallFixtureName = "calm" | "attention" | "dropped" | "missing" | "overflow";
export type FixtureName = WallFixtureName | "pending" | "login";

export const DEMO_FIXTURES: ReadonlyArray<{ id: FixtureName; keyNum: string; label: string }> = [
  { id: "calm", keyNum: "1", label: "Calm" },
  { id: "attention", keyNum: "2", label: "Attention" },
  { id: "dropped", keyNum: "3", label: "Dropped" },
  { id: "missing", keyNum: "4", label: "Missing" },
  { id: "pending", keyNum: "5", label: "Pending" },
];

export function isWallFixture(name: FixtureName | null): name is WallFixtureName {
  return (
    name === "calm" ||
    name === "attention" ||
    name === "dropped" ||
    name === "missing" ||
    name === "overflow"
  );
}

export function parseFixtureParam(search: string): FixtureName | null {
  const raw = new URLSearchParams(search).get("fixture");
  if (
    raw === "calm" ||
    raw === "attention" ||
    raw === "dropped" ||
    raw === "missing" ||
    raw === "overflow" ||
    raw === "pending" ||
    raw === "login"
  ) {
    return raw;
  }
  return null;
}

export interface FixtureBundle {
  snapshot: WallSnapshot;
  streamStatus: "live" | "reconnecting";
  lastMessageAt: number;
  droppedAt: number | null;
  reconnectAttempt: number;
}

function makeTraces() {
  let seed = 27;
  const rnd = () => {
    seed = (seed * 1664525 + 1013904223) >>> 0;
    return seed / 2 ** 32;
  };
  const trace = (busy: number, quietFrom = 30): number[] =>
    Array.from({ length: 30 }, (_, i) =>
      i >= quietFrom ? 0 : rnd() < busy ? 1 + Math.floor(rnd() * 8) : 0,
    );
  return {
    foliage: trace(0.8),
    water: trace(0.55),
    shader: trace(0.7, 5),
    metal: trace(0.9),
    aoc: trace(0.75),
    game-client: trace(0.6),
    terrain: trace(0.5, 8),
  };
}

const ev = (
  code: string,
  text: string,
  at: number | null = null,
  atStyle: Evidence["atStyle"] = "ago",
): Evidence => ({ code, text, at, atStyle });

function baseMachines(ago: (s: number) => number): Machine[] {
  return [
    {
      machineId: "m-desk",
      name: "workstation",
      os: "windows",
      connectivity: "online",
      lastHeartbeatAt: ago(2),
      rustdeskId: "100200301",
      sessionCount: 2,
      metrics: null,
      coverage: [],
      observerVersion: null,
    },
    {
      machineId: "m-rip",
      name: "buildbox",
      os: "windows",
      connectivity: "online",
      lastHeartbeatAt: ago(4),
      rustdeskId: "100200302",
      sessionCount: 2,
      metrics: null,
      coverage: [],
      observerVersion: null,
    },
    {
      machineId: "m-mbp",
      name: "MacBook Pro",
      os: "macos",
      connectivity: "online",
      lastHeartbeatAt: ago(1),
      rustdeskId: "100200303",
      sessionCount: 1,
      metrics: null,
      coverage: [],
      observerVersion: null,
    },
    {
      machineId: "m-mini",
      name: "mini",
      os: "macos",
      connectivity: "online",
      lastHeartbeatAt: ago(3),
      rustdeskId: "100200304",
      sessionCount: 1,
      metrics: null,
      coverage: [],
      observerVersion: null,
    },
    {
      machineId: "m-air",
      name: "air",
      os: "macos",
      connectivity: "online",
      lastHeartbeatAt: ago(2),
      rustdeskId: "100200305",
      sessionCount: 2,
      metrics: null,
      coverage: [],
      observerVersion: null,
    },
  ];
}

function baseSessions(ago: (s: number) => number): SessionRow[] {
  const tr = makeTraces();
  return [
    {
      sessionId: "s-foliage",
      provider: "claude_code",
      project: "Foliage engine",
      branch: "feat/instance-culling",
      machineId: "m-desk",
      state: "working",
      stateSince: ago(18 * 60),
      turnStartedAt: ago(18 * 60),
      lastEventAt: ago(4),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [
        ev("last_agent_event", "Last agent event", ago(4)),
        ev("subagents_active", "3 subagents active"),
      ],
      subagentsActive: 3,
      facts: [],
      activity: tr.foliage,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: null,
      endedAt: null,
    },
    {
      sessionId: "s-water",
      provider: "codex",
      project: "Water system",
      branch: "shoreline-foam",
      machineId: "m-desk",
      state: "working",
      stateSince: ago(7 * 60),
      turnStartedAt: ago(7 * 60),
      lastEventAt: ago(11),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [
        ev("last_agent_event", "Last agent event", ago(11)),
        ev("tool_running", "shell running", ago(38), "duration"),
      ],
      subagentsActive: 0,
      facts: [],
      activity: tr.water,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: null,
      endedAt: null,
    },
    {
      sessionId: "s-shader",
      provider: "claude_code",
      project: "Shader cache",
      branch: "fix/pso-stutter",
      machineId: "m-rip",
      state: "working",
      stateSince: ago(26 * 60),
      turnStartedAt: ago(26 * 60),
      lastEventAt: ago(12 * 60 + 8),
      freshness: "live",
      lastReportedAt: null,
      confidence: "inferred",
      evidence: [
        ev("tool_running", "Bash running", ago(12 * 60 + 8), "duration"),
        ev("no_agent_events", "no agent events since; not flagged as a stall"),
      ],
      subagentsActive: 0,
      facts: [
        {
          code: "quiet",
          text: "Quiet",
          since: ago(12 * 60 + 8),
          confidence: "inferred",
        },
      ],
      activity: tr.shader,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: null,
      endedAt: null,
    },
    {
      sessionId: "s-asset",
      provider: "codex",
      project: "Asset pipeline",
      branch: "main",
      machineId: "m-rip",
      state: "unknown",
      stateSince: ago(31 * 60),
      turnStartedAt: null,
      lastEventAt: null,
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [
        ev("process_seen", "Codex process seen", ago(4)),
        ev("no_hook_events", "no hook events for", ago(31 * 60), "duration"),
        ev("hint", "run `aoc doctor` on buildbox"),
      ],
      subagentsActive: 0,
      facts: [],
      activity: null,
      coverage: "none",
      activityLabel: null,
      attended: true,
      hostApp: null,
      endedAt: null,
    },
    {
      sessionId: "s-metal",
      provider: "codex",
      project: "Metal rendering",
      branch: "metal4-port",
      machineId: "m-mini",
      state: "working",
      stateSince: ago(41 * 60),
      turnStartedAt: ago(41 * 60),
      lastEventAt: ago(2),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [
        ev("last_agent_event", "Last agent event", ago(2)),
        ev("subagents_active", "1 subagent active"),
      ],
      subagentsActive: 1,
      facts: [],
      activity: tr.metal,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: null,
      endedAt: null,
    },
    {
      sessionId: "s-aoc",
      provider: "claude_code",
      project: "Agent Operations Center",
      branch: "m1-wall",
      machineId: "m-mbp",
      state: "working",
      stateSince: ago(9 * 60),
      turnStartedAt: ago(9 * 60),
      lastEventAt: ago(6),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [
        ev("last_agent_event", "Last agent event", ago(6)),
        ev("subagents_active", "2 subagents active"),
      ],
      subagentsActive: 2,
      facts: [],
      activity: tr.aoc,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: null,
      endedAt: null,
    },
    {
      sessionId: "s-game-client",
      provider: "claude_code",
      project: "Game client",
      branch: "ui-refresh",
      machineId: "m-air",
      state: "working",
      stateSince: ago(3 * 60),
      turnStartedAt: ago(3 * 60),
      lastEventAt: ago(1),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("last_agent_event", "Last agent event", ago(1))],
      subagentsActive: 0,
      facts: [],
      activity: tr.game-client,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: null,
      endedAt: null,
    },
    {
      sessionId: "s-terrain",
      provider: "claude_code",
      project: "Terrain tools",
      branch: "lod-stitching",
      machineId: "m-air",
      state: "idle",
      stateSince: ago(24 * 60),
      turnStartedAt: null,
      lastEventAt: ago(24 * 60),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("session_idle", "Session started, awaiting first prompt", ago(24 * 60))],
      subagentsActive: 0,
      facts: [],
      activity: tr.terrain,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: null,
      endedAt: null,
    },
  ];
}

function baseCoverage(ago: (s: number) => number): CoverageGap[] {
  return [
    {
      id: "cg-1",
      machineId: "m-rip",
      provider: "codex",
      sessionId: "s-asset",
      text: "Codex hooks not delivering",
      since: ago(31 * 60),
    },
  ];
}

function buildCalm(now: number): WallSnapshot {
  const ago = (s: number) => now - s * 1000;
  return {
    serverTime: now,
    streamId: "st_fixture_calm",
    seq: 4800,
    header: {
      sessionCount: 8,
      waitingCount: 0,
      needsYouCount: 0,
      yourMoveCount: 0,
      longestWaitSince: null,
      workingCount: 6,
      longestTurnSince: ago(41 * 60),
      lastKnownCount: 0,
      unobservedCount: 1,
      machinesTotal: 5,
      machinesMissing: 0,
      missingMachineIds: [],
      idleCount: 1,
      coverageObserved: 7,
      coverageTotal: 8,
      pendingEnrollmentCount: 0,
    },
    attention: [],
    sessions: baseSessions(ago),
    machines: baseMachines(ago),
    coverage: baseCoverage(ago),
    machineAttention: [],
  };
}

function buildAttention(now: number): WallSnapshot {
  const ago = (s: number) => now - s * 1000;
  const sessions = baseSessions(ago);
  const patch = (id: string, p: Partial<SessionRow>) => {
    const s = sessions.find((x) => x.sessionId === id);
    if (s) Object.assign(s, p);
  };
  patch("s-foliage", { state: "needs_you", stateSince: ago(2 * 60 + 9) });
  patch("s-metal", { state: "needs_you", stateSince: ago(48) });
  patch("s-water", { state: "your_move", stateSince: ago(14 * 60 + 20) });
  patch("s-game-client", { state: "your_move", stateSince: ago(3 * 60 + 31) });

  // Server-ordered attention[]: note s-foliage has TWO open items (c-perm-1 + c-sig-foliage-2).
  // The dashboard renders ONE row per session using the first item (alsoOpen: 1), while the
  // chime tracks ALL live needs_you IDs.
  const attention: AttentionItem[] = [
    {
      id: "c-perm-1",
      tier: "needs_you",
      kind: "permission",
      title: "Approve Bash",
      detail: null,
      toolName: "Bash",
      sessionId: "s-foliage",
      project: "Foliage engine",
      provider: "claude_code",
      branch: "feat/instance-culling",
      machineId: "m-desk",
      since: ago(2 * 60 + 9),
      confidence: "confirmed",
      sourceLabel: "permission hook",
      evidence: [
        ev("turn_running", "turn running", ago(20 * 60), "duration"),
        ev("subagents_active", "3 subagents active"),
      ],
      clearsOn: null,
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 1,
    },
    {
      id: "c-sig-foliage-2",
      tier: "needs_you",
      kind: "review",
      title: "Review requested",
      detail: "Confirm LOD bias threshold before regenerating foliage atlas",
      toolName: null,
      sessionId: "s-foliage",
      project: "Foliage engine",
      provider: "claude_code",
      branch: "feat/instance-culling",
      machineId: "m-desk",
      since: ago(1 * 60 + 15),
      confidence: "confirmed",
      sourceLabel: "aoc signal",
      evidence: [],
      clearsOn: "clears on your next prompt or `--clear`",
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 1,
    },
    {
      id: "c-sig-1",
      tier: "needs_you",
      kind: "playtest",
      title: "Playtest requested",
      detail: "Metal 4 port ready, fly the shoreline at dusk",
      toolName: null,
      sessionId: "s-metal",
      project: "Metal rendering",
      provider: "codex",
      branch: "metal4-port",
      machineId: "m-mini",
      since: ago(48),
      confidence: "confirmed",
      sourceLabel: "aoc signal",
      evidence: [],
      clearsOn: "clears on your next prompt or `--clear`",
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 0,
    },
    {
      id: "c-turn-1",
      tier: "your_move",
      kind: "turn_done",
      title: "Turn finished",
      detail: null,
      toolName: null,
      sessionId: "s-water",
      project: "Water system",
      provider: "codex",
      branch: "shoreline-foam",
      machineId: "m-desk",
      since: ago(14 * 60 + 20),
      confidence: "confirmed",
      sourceLabel: "turn-end hook",
      evidence: [ev("turn_ran", "turn ran 23m")],
      clearsOn: null,
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 0,
    },
    {
      id: "c-turn-3",
      tier: "your_move",
      kind: "turn_done",
      title: "Turn finished",
      detail: null,
      toolName: null,
      sessionId: "s-game-client",
      project: "Game client",
      provider: "claude_code",
      branch: "ui-refresh",
      machineId: "m-air",
      since: ago(3 * 60 + 31),
      confidence: "confirmed",
      sourceLabel: "turn-end hook",
      evidence: [
        ev("turn_ran", "turn ran 6m"),
        ev("subagents_active", "no subagents left running"),
      ],
      clearsOn: null,
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 0,
    },
  ];

  const machineAttention: MachineAttentionItem[] = [
    {
      id: "mc-sig-rip-1",
      machineId: "m-rip",
      kind: "input",
      title: "Input requested",
      detail: "DX12 shader bake script finished — inspect capture before upload",
      since: ago(95),
      confidence: "confirmed",
      sourceLabel: "aoc signal",
      clearsOn: "clears on `aoc signal --clear`",
      status: "open",
      freshness: "live",
    },
  ];

  return {
    serverTime: now,
    streamId: "st_7f3a",
    seq: 4812,
    header: {
      sessionCount: 8,
      waitingCount: 4,
      needsYouCount: 2,
      yourMoveCount: 2,
      longestWaitSince: ago(14 * 60 + 20),
      workingCount: 2,
      longestTurnSince: ago(26 * 60),
      lastKnownCount: 0,
      unobservedCount: 1,
      machinesTotal: 5,
      machinesMissing: 0,
      missingMachineIds: [],
      idleCount: 1,
      coverageObserved: 7,
      coverageTotal: 8,
      pendingEnrollmentCount: 1,
    },
    attention,
    sessions,
    machines: baseMachines(ago),
    coverage: baseCoverage(ago),
    machineAttention,
  };
}

function buildMissing(now: number): WallSnapshot {
  const ago = (s: number) => now - s * 1000;
  const lost = ago(3 * 60 + 12);
  const calm = buildCalm(now);
  const machines = calm.machines.map((m) =>
    m.machineId === "m-air"
      ? { ...m, connectivity: "unreachable" as const, lastHeartbeatAt: lost }
      : m,
  );
  const sessions = calm.sessions.map((s) =>
    s.machineId === "m-air"
      ? {
          ...s,
          freshness: "last_known" as const,
          lastReportedAt: lost,
          activity: null,
          evidence: [
            ev(
              "last_known",
              s.state === "idle" ? "was Idle at last report" : "was Working at last report",
            ),
            ev("last_report", "last report", lost),
            ev("caveat", "the agent may still be running"),
          ],
        }
      : s.sessionId === "s-water"
        ? {
            ...s,
            state: "idle" as const,
            turnStartedAt: null,
            stateSince: ago(19 * 60),
            evidence: [ev("turn_interrupted", "Turn interrupted", ago(19 * 60))],
          }
        : s,
  );

  // Machine-scoped signal on the stale/unreachable machine renders with Last-known treatment
  const machineAttention: MachineAttentionItem[] = [
    {
      id: "mc-sig-air-1",
      machineId: "m-air",
      kind: "auth",
      title: "Auth required",
      detail: "macOS notarization keychain prompt waiting on air",
      since: ago(6 * 60 + 40),
      confidence: "confirmed",
      sourceLabel: "aoc signal",
      clearsOn: "clears on `aoc signal --clear`",
      status: "open",
      freshness: "last_known",
    },
  ];

  return {
    ...calm,
    streamId: "st_fixture_missing",
    machines,
    sessions,
    machineAttention,
    header: {
      ...calm.header,
      workingCount: 4,
      idleCount: 1,
      lastKnownCount: 2,
      machinesMissing: 1,
      missingMachineIds: ["m-air"],
      longestTurnSince: ago(41 * 60),
      pendingEnrollmentCount: 0,
    },
  };
}

function buildOverflow(now: number): WallSnapshot {
  const ago = (s: number) => now - s * 1000;
  const base = buildAttention(now);
  const sessions = base.sessions.map((s) => ({ ...s }));
  const patch = (id: string, p: Partial<SessionRow>) => {
    const s = sessions.find((x) => x.sessionId === id);
    if (s) Object.assign(s, p);
  };
  patch("s-water", { state: "needs_you", stateSince: ago(6 * 60 + 15) });
  patch("s-game-client", { state: "needs_you", stateSince: ago(4 * 60 + 5) });

  const extraNeedsYou: AttentionItem[] = [
    {
      id: "c-perm-2",
      tier: "needs_you",
      kind: "permission",
      title: "Approve Edit",
      detail: null,
      toolName: "Edit",
      sessionId: "s-water",
      project: "Water system",
      provider: "codex",
      branch: "shoreline-foam",
      machineId: "m-desk",
      since: ago(6 * 60 + 15),
      confidence: "confirmed",
      sourceLabel: "permission hook",
      evidence: [ev("turn_running", "turn running", ago(12 * 60), "duration")],
      clearsOn: null,
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 1,
    },
    {
      id: "c-rev-1",
      tier: "needs_you",
      kind: "review",
      title: "Review requested",
      detail: "Confirm shader cache eviction strategy before migrating",
      toolName: null,
      sessionId: "s-game-client",
      project: "Game client",
      provider: "claude_code",
      branch: "ui-refresh",
      machineId: "m-air",
      since: ago(4 * 60 + 5),
      confidence: "confirmed",
      sourceLabel: "aoc signal",
      evidence: [],
      clearsOn: "clears on your next prompt or `--clear`",
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 0,
    },
  ];

  const existingNeedsYou = base.attention.filter((a) => a.tier === "needs_you");
  const attention = [...extraNeedsYou, ...existingNeedsYou].sort((a, b) => a.since - b.since);

  return {
    ...base,
    streamId: "st_fixture_overflow",
    sessions,
    attention,
    header: {
      ...base.header,
      waitingCount: 4,
      needsYouCount: 4,
      yourMoveCount: 0,
      longestWaitSince: ago(6 * 60 + 15),
      workingCount: 2,
      idleCount: 1,
      longestTurnSince: ago(26 * 60),
    },
  };
}

export function createFixtureBundle(name: WallFixtureName, now = Date.now()): FixtureBundle {
  switch (name) {
    case "calm":
      return {
        snapshot: buildCalm(now),
        streamStatus: "live",
        lastMessageAt: now - 1000,
        droppedAt: null,
        reconnectAttempt: 0,
      };
    case "attention":
      return {
        snapshot: buildAttention(now),
        streamStatus: "live",
        lastMessageAt: now - 1000,
        droppedAt: null,
        reconnectAttempt: 0,
      };
    case "dropped":
      return {
        snapshot: buildAttention(now),
        streamStatus: "reconnecting",
        lastMessageAt: now - 23_000,
        droppedAt: now,
        reconnectAttempt: 3,
      };
    case "missing":
      return {
        snapshot: buildMissing(now),
        streamStatus: "live",
        lastMessageAt: now - 1000,
        droppedAt: null,
        reconnectAttempt: 0,
      };
    case "overflow":
      return {
        snapshot: buildOverflow(now),
        streamStatus: "live",
        lastMessageAt: now - 1000,
        droppedAt: null,
        reconnectAttempt: 0,
      };
  }
}

export function createPendingFixture(now = Date.now()): PendingEnrollment[] {
  const ago = (s: number) => now - s * 1000;
  const inSec = (s: number) => now + s * 1000;

  return [
    {
      requestId: "enr_0193f8a4c2d1",
      status: "pending",
      claimedHostname: "WORKSTATION",
      os: "windows",
      osVersion: "Windows 10 Pro 22H2",
      arch: "x86_64",
      observerVersion: "0.1.0",
      keyFingerprint: "SHA256:9f82c1a4e0b73d56a2c48f19e7b30d62c8a14f90b2e5",
      verificationCode: "K7M4-P9Q2",
      firstSeenAt: ago(112),
      expiresAt: inSec(8 * 60 + 8),
      decidedAt: null,
    },
    {
      requestId: "enr_0193f8a917ab",
      status: "pending",
      claimedHostname: "build-linux-02.tailnet",
      os: "linux",
      osVersion: "Ubuntu 24.04 LTS",
      arch: "x86_64",
      observerVersion: "0.1.0",
      keyFingerprint: "SHA256:4d19a6c8b3f027e51d8a9c4e6b21f07a3c5e8b91d4a2",
      verificationCode: "R3V8-W6N5",
      firstSeenAt: ago(45),
      expiresAt: inSec(9 * 60 + 15),
      decidedAt: null,
    },
    {
      requestId: "enr_0193f7120e44",
      status: "approved",
      claimedHostname: "BUILDBOX",
      os: "windows",
      osVersion: "Windows 11 24H2",
      arch: "x86_64",
      observerVersion: "0.1.0",
      keyFingerprint: "SHA256:7b3c91f4d0e28a56c1b47e93f2a05d8e1c6b4a72f9e0",
      verificationCode: "H2J6-T4X9",
      firstSeenAt: ago(2 * 3600 + 14 * 60),
      expiresAt: ago(2 * 3600 + 4 * 60),
      decidedAt: ago(2 * 3600 + 12 * 60),
    },
    {
      requestId: "enr_0193f609aa10",
      status: "rejected",
      claimedHostname: "unknown-laptop-guest",
      os: "macos",
      osVersion: "macOS 15.2",
      arch: "aarch64",
      observerVersion: "0.1.0",
      keyFingerprint: "SHA256:1c5e8a2f7b904d31e6a2c9f8b04d7e1a3c5f9b20e4d8",
      verificationCode: "C9D2-F5L7",
      firstSeenAt: ago(5 * 3600 + 30 * 60),
      expiresAt: ago(5 * 3600 + 20 * 60),
      decidedAt: ago(5 * 3600 + 28 * 60),
    },
    {
      requestId: "enr_0193f4017b22",
      status: "expired",
      claimedHostname: "mac-mini-lab",
      os: "macos",
      osVersion: "macOS 15.1",
      arch: "aarch64",
      observerVersion: "0.1.0",
      keyFingerprint: "SHA256:a2e4c6f8b0d135792468ace0f1b3d5a7c9e1f3b5d7a9",
      verificationCode: "M8N4-Q2S6",
      firstSeenAt: ago(19 * 3600),
      expiresAt: ago(18 * 3600 + 50 * 60),
      decidedAt: null,
    },
  ];
}
