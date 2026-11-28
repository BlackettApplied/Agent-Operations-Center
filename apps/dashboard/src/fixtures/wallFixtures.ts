import type {
  AttentionItem,
  CoverageGap,
  Evidence,
  Machine,
  SessionRow,
  WallSnapshot,
} from "@aoc/protocol";

export type FixtureName = "calm" | "attention" | "dropped" | "missing" | "overflow";

export const DEMO_FIXTURES: ReadonlyArray<{ id: FixtureName; keyNum: string; label: string }> = [
  { id: "calm", keyNum: "1", label: "Calm" },
  { id: "attention", keyNum: "2", label: "Attention" },
  { id: "dropped", keyNum: "3", label: "Dropped" },
  { id: "missing", keyNum: "4", label: "Missing" },
];

export function parseFixtureParam(search: string): FixtureName | null {
  const raw = new URLSearchParams(search).get("fixture");
  if (
    raw === "calm" ||
    raw === "attention" ||
    raw === "dropped" ||
    raw === "missing" ||
    raw === "overflow"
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
    terrain: trace(0.5),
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
    },
    {
      machineId: "m-rip",
      name: "buildbox",
      os: "windows",
      connectivity: "online",
      lastHeartbeatAt: ago(4),
      rustdeskId: "100200302",
    },
    {
      machineId: "m-mbp",
      name: "MacBook Pro",
      os: "macos",
      connectivity: "online",
      lastHeartbeatAt: ago(1),
      rustdeskId: "100200303",
    },
    {
      machineId: "m-mini",
      name: "mini",
      os: "macos",
      connectivity: "online",
      lastHeartbeatAt: ago(3),
      rustdeskId: "100200304",
    },
    {
      machineId: "m-air",
      name: "air",
      os: "macos",
      connectivity: "online",
      lastHeartbeatAt: ago(2),
      rustdeskId: "100200305",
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
    },
    {
      sessionId: "s-aoc",
      provider: "claude_code",
      project: "Agent Operations Center",
      branch: "m0-wall",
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
    },
    {
      sessionId: "s-terrain",
      provider: "codex",
      project: "Terrain tools",
      branch: "lod-stitching",
      machineId: "m-air",
      state: "working",
      stateSince: ago(15 * 60),
      turnStartedAt: ago(15 * 60),
      lastEventAt: ago(8),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("last_agent_event", "Last agent event", ago(8))],
      subagentsActive: 0,
      facts: [],
      activity: tr.terrain,
      coverage: "full",
      activityLabel: null,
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
      workingCount: 7,
      longestTurnSince: ago(41 * 60),
      lastKnownCount: 0,
      unobservedCount: 1,
      machinesTotal: 5,
      machinesMissing: 0,
      missingMachineIds: [],
    },
    attention: [],
    sessions: baseSessions(ago),
    machines: baseMachines(ago),
    coverage: baseCoverage(ago),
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
  patch("s-terrain", { state: "your_move", stateSince: ago(8 * 60 + 2) });
  patch("s-game-client", { state: "your_move", stateSince: ago(3 * 60 + 31) });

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
      alsoOpen: 0,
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
      id: "c-turn-2",
      tier: "your_move",
      kind: "turn_done",
      title: "Turn finished",
      detail: null,
      toolName: null,
      sessionId: "s-terrain",
      project: "Terrain tools",
      provider: "codex",
      branch: "lod-stitching",
      machineId: "m-air",
      since: ago(8 * 60 + 2),
      confidence: "confirmed",
      sourceLabel: "turn-end hook",
      evidence: [ev("turn_ran", "turn ran 15m")],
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

  return {
    serverTime: now,
    streamId: "st_7f3a",
    seq: 4812,
    header: {
      sessionCount: 8,
      waitingCount: 5,
      needsYouCount: 2,
      yourMoveCount: 3,
      longestWaitSince: ago(14 * 60 + 20),
      workingCount: 2,
      longestTurnSince: ago(26 * 60),
      lastKnownCount: 0,
      unobservedCount: 1,
      machinesTotal: 5,
      machinesMissing: 0,
      missingMachineIds: [],
    },
    attention,
    sessions,
    machines: baseMachines(ago),
    coverage: baseCoverage(ago),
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
            ev("last_known", "was Working at last report"),
            ev("last_report", "last report", lost),
            ev("caveat", "the agent may still be running"),
          ],
        }
      : s,
  );
  return {
    ...calm,
    streamId: "st_fixture_missing",
    machines,
    sessions,
    header: {
      ...calm.header,
      workingCount: 5,
      lastKnownCount: 2,
      machinesMissing: 1,
      missingMachineIds: ["m-air"],
      longestTurnSince: ago(41 * 60),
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
  patch("s-terrain", { state: "needs_you", stateSince: ago(1 * 60 + 30) });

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
    {
      id: "c-auth-1",
      tier: "needs_you",
      kind: "auth",
      title: "Auth required",
      detail: "GitHub token expired during PR push",
      toolName: null,
      sessionId: "s-terrain",
      project: "Terrain tools",
      provider: "codex",
      branch: "lod-stitching",
      machineId: "m-air",
      since: ago(1 * 60 + 30),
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
      waitingCount: 5,
      needsYouCount: 5,
      yourMoveCount: 0,
      longestWaitSince: ago(6 * 60 + 15),
      workingCount: 2,
      longestTurnSince: ago(26 * 60),
    },
  };
}

export function createFixtureBundle(name: FixtureName, now = Date.now()): FixtureBundle {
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
