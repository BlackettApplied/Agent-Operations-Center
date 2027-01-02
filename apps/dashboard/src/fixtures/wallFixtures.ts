import type {
  AccountQuota,
  AttentionItem,
  ConsultationItem,
  CoverageGap,
  Evidence,
  Machine,
  MachineAttentionItem,
  PendingEnrollment,
  SessionRow,
  WallMessage,
  WallSnapshot,
} from "@aoc/protocol";
import { createMetricsFixtureMachines } from "./metricsFixtures";

export type WallFixtureName =
  | "calm"
  | "attention"
  | "headless"
  | "machines"
  | "rustdesk"
  | "phone"
  | "dropped"
  | "missing"
  | "overflow"
  | "busy"
  | "metrics"
  | "consult"
  | "consult-stale";
export type FixtureName = WallFixtureName | "pending" | "login";

export const DEMO_FIXTURES: ReadonlyArray<{ id: FixtureName; keyNum: string; label: string }> = [
  { id: "calm", keyNum: "1", label: "Calm" },
  { id: "attention", keyNum: "2", label: "Attention" },
  { id: "headless", keyNum: "3", label: "Headless" },
  { id: "machines", keyNum: "4", label: "Machines" },
  { id: "rustdesk", keyNum: "5", label: "RustDesk" },
  { id: "phone", keyNum: "6", label: "Phone" },
  { id: "missing", keyNum: "7", label: "Missing" },
  { id: "dropped", keyNum: "8", label: "Dropped" },
  { id: "pending", keyNum: "9", label: "Pending" },
  { id: "metrics", keyNum: "0", label: "Metrics" },
  { id: "busy", keyNum: "b", label: "Busy" },
  { id: "consult", keyNum: "c", label: "Consult" },
  { id: "consult-stale", keyNum: "x", label: "Exchange down" },
];

export function isWallFixture(name: FixtureName | null): name is WallFixtureName {
  return (
    name === "calm" ||
    name === "attention" ||
    name === "headless" ||
    name === "machines" ||
    name === "rustdesk" ||
    name === "phone" ||
    name === "dropped" ||
    name === "missing" ||
    name === "overflow" ||
    name === "busy" ||
    name === "metrics" ||
    name === "consult" ||
    name === "consult-stale"
  );
}

export function parseFixtureParam(search: string): FixtureName | null {
  const raw = new URLSearchParams(search).get("fixture");
  if (
    raw === "calm" ||
    raw === "attention" ||
    raw === "headless" ||
    raw === "machines" ||
    raw === "rustdesk" ||
    raw === "phone" ||
    raw === "dropped" ||
    raw === "missing" ||
    raw === "overflow" ||
    raw === "busy" ||
    raw === "metrics" ||
    raw === "consult" ||
    raw === "consult-stale" ||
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
    gameClient: trace(0.6),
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
      offlineSilenced: false,
      lastHeartbeatAt: ago(2),
      rustdeskId: "100200301",
      sessionCount: 2,
      metrics: {
        cpuPct: 48,
        memUsedMb: 28_672,
        memTotalMb: 65_536,
        diskFreeMb: 219_136,
        coreMaxPct: 86,
        swapUsedMb: 2_150,
        swapTotalMb: 16_384,
        gpuPct: 71,
        vramUsedMb: 11469,
        vramTotalMb: 16_384,
        gpuName: "NVIDIA GeForce RTX 4080",
        at: ago(4),
      },
      coverage: [
        {
          provider: "claude_code",
          hooksInstalled: true,
          lastEventAt: ago(4),
          inboxDropped: 0,
          spoolBacklog: 0,
        },
        {
          provider: "codex",
          hooksInstalled: true,
          lastEventAt: ago(11),
          inboxDropped: 0,
          spoolBacklog: 0,
        },
      ],
      observerVersion: "0.2.0",
    },
    {
      machineId: "m-rip",
      name: "buildbox",
      os: "windows",
      connectivity: "online",
      offlineSilenced: false,
      lastHeartbeatAt: ago(4),
      rustdeskId: "100200302",
      sessionCount: 2,
      metrics: {
        cpuPct: 86,
        memUsedMb: 36_864,
        memTotalMb: 131_072,
        diskFreeMb: 962_560,
        coreMaxPct: 99,
        swapUsedMb: 0,
        swapTotalMb: 32_768,
        gpuPct: 6,
        vramUsedMb: 1843,
        vramTotalMb: 24_576,
        gpuName: "NVIDIA GeForce RTX 3090",
        at: ago(6),
      },
      coverage: [
        {
          provider: "claude_code",
          hooksInstalled: true,
          lastEventAt: ago(12 * 60 + 8),
          inboxDropped: 0,
          spoolBacklog: 0,
        },
        {
          provider: "codex",
          hooksInstalled: false,
          lastEventAt: null,
          inboxDropped: 0,
          spoolBacklog: 0,
        },
      ],
      observerVersion: "0.2.0",
    },
    {
      machineId: "m-mbp",
      name: "MacBook Pro",
      os: "macos",
      connectivity: "online",
      offlineSilenced: false,
      lastHeartbeatAt: ago(1),
      rustdeskId: "100200303",
      sessionCount: 2,
      metrics: {
        cpuPct: 22,
        memUsedMb: 18_432,
        memTotalMb: 36_864,
        diskFreeMb: 147_456,
        coreMaxPct: 49,
        swapUsedMb: 0,
        swapTotalMb: 0,
        gpuPct: null,
        vramUsedMb: null,
        vramTotalMb: null,
        gpuName: null,
        at: ago(3),
      },
      coverage: [
        { provider: "grok", hooksInstalled: true, lastEventAt: ago(7), inboxDropped: 0, spoolBacklog: 0 },
        {
          provider: "claude_code",
          hooksInstalled: true,
          lastEventAt: ago(6),
          inboxDropped: 0,
          spoolBacklog: 0,
        },
        {
          provider: "codex",
          hooksInstalled: true,
          lastEventAt: ago(420),
          inboxDropped: 0,
          spoolBacklog: 0,
        },
      ],
      observerVersion: "0.2.0",
    },
    {
      machineId: "m-mini",
      name: "mini",
      os: "macos",
      connectivity: "online",
      offlineSilenced: false,
      lastHeartbeatAt: ago(3),
      rustdeskId: "100200304",
      sessionCount: 1,
      metrics: {
        cpuPct: 64,
        memUsedMb: 30_720,
        memTotalMb: 32_768,
        diskFreeMb: 114_688,
        coreMaxPct: 100,
        swapUsedMb: 7_578,
        swapTotalMb: 9_216,
        gpuPct: null,
        vramUsedMb: null,
        vramTotalMb: null,
        gpuName: null,
        at: ago(5),
      },
      coverage: [
        {
          provider: "claude_code",
          hooksInstalled: true,
          lastEventAt: ago(95),
          inboxDropped: 0,
          spoolBacklog: 0,
        },
        {
          provider: "codex",
          hooksInstalled: true,
          lastEventAt: ago(2),
          inboxDropped: 0,
          spoolBacklog: 0,
        },
      ],
      observerVersion: "0.2.0",
    },
    {
      machineId: "m-air",
      name: "air",
      os: "macos",
      connectivity: "online",
      offlineSilenced: false,
      lastHeartbeatAt: ago(2),
      rustdeskId: "100200305",
      sessionCount: 2,
      metrics: {
        cpuPct: 14,
        memUsedMb: 10_240,
        memTotalMb: 24_576,
        diskFreeMb: 90_112,
        coreMaxPct: 41,
        swapUsedMb: 410,
        swapTotalMb: 2_048,
        gpuPct: null,
        vramUsedMb: null,
        vramTotalMb: null,
        gpuName: null,
        at: ago(4),
      },
      coverage: [
        {
          provider: "claude_code",
          hooksInstalled: true,
          lastEventAt: ago(1),
          inboxDropped: 0,
          spoolBacklog: 0,
        },
        {
          provider: "codex",
          hooksInstalled: true,
          lastEventAt: ago(14 * 60),
          inboxDropped: 0,
          spoolBacklog: 0,
        },
      ],
      observerVersion: "0.2.0",
    },
  ];
}

function grokThread(ago: (s: number) => number): SessionRow {
  return {
    sessionId: "s-grok", provider: "grok", project: "Terrain tools", branch: "tile-streaming",
    machineId: "m-mbp", state: "working", stateSince: ago(6 * 60), turnStartedAt: ago(6 * 60),
    lastEventAt: ago(7), freshness: "live", lastReportedAt: null, confidence: "confirmed",
    evidence: [ev("last_agent_event", "Last agent event", ago(7))],
    subagentsActive: 0, facts: [], activity: makeTraces().water, coverage: "full",
    activityLabel: null, attended: true, hostApp: "cli", endedAt: null,
    topic: "Stream terrain tiles ahead of the camera",
    lastPrompt: "Check for gaps at the edge of the map.",
    lastMessage: "The mountain pass loads cleanly. I’m testing the same route at twice the speed.",
    lastMessageAt: ago(24),
  };
}

function baseSessions(ago: (s: number) => number): SessionRow[] {
  const tr = makeTraces();
  return [
    grokThread(ago),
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
      hostApp: "vscode",
      endedAt: null,
      topic: "Instance culling for dense foliage",
      lastPrompt: "Get the culling pass under 2 ms on the forest map, then run the full regression.",
      lastMessage:
        "Launching 4 subagents for the full regression run; I'll report back when they finish.",
      lastMessageAt: ago(372),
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
      hostApp: "cli",
      endedAt: null,
      topic: "Shoreline foam pass",
      lastPrompt: "Finish shoreline foam and get it somewhere I can fly it.",
      lastMessage:
        "PR #5067 is ready to playtest on workstation; meanwhile I'm moving on to the fog pass.",
      lastMessageAt: ago(220),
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
      hostApp: "cli",
      endedAt: null,
      topic: "PSO stutter on first load",
      lastPrompt: "Fix the hitch when a new material first appears.",
      lastMessage:
        "The stutter fix needs a clean cache to measure, so I'm rebuilding the whole shader cache from scratch first. That takes about 40 minutes; I'll compare frame times before and after once it finishes.",
      lastMessageAt: ago(750),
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
      hostApp: "desktop",
      endedAt: null,
      topic: null,
      lastPrompt: null,
      lastMessage: null,
      lastMessageAt: null,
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
      hostApp: "desktop",
      endedAt: null,
      topic: "Metal 4 port",
      lastPrompt: "Port the water shaders to Metal 4.",
      lastMessage:
        "While porting the water shaders I noticed the material system is hard to follow, so I've started rewriting the material graph compiler before continuing with the port.",
      lastMessageAt: ago(1320),
    },
    {
      sessionId: "s-aoc",
      provider: "claude_code",
      project: "Agent Operations Center",
      branch: "m2-fleet",
      machineId: "m-mbp",
      state: "working",
      stateSince: ago(160 * 60),
      turnStartedAt: ago(160 * 60),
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
      hostApp: "vscode",
      endedAt: null,
      topic: "Fleet utilization views",
      lastPrompt: "Add the machine drawer Utilization section.",
      lastMessage:
        "History API is in and the drawer renders real data. Two reviewers are going over the diff now; next I'll wire the /metrics fleet page.",
      // Silent past 90 min while Working: the age pulses amber (a reviewer may have hung).
      lastMessageAt: ago(112 * 60),
    },
    {
      sessionId: "s-game",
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
      activity: tr.gameClient,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: "cli",
      endedAt: null,
      topic: "Settings panel refresh",
      lastPrompt: "Rework the graphics settings panel to the new layout.",
      lastMessage: "Reading the existing settings panel before I change anything.",
      lastMessageAt: ago(48),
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
      hostApp: "cli",
      endedAt: null,
      topic: null,
      lastPrompt: null,
      lastMessage: null,
      lastMessageAt: null,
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
      sessionCount: 9,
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
      idleCount: 1,
      coverageObserved: 8,
      coverageTotal: 9,
      pendingEnrollmentCount: 0,
    },
    attention: [],
    sessions: baseSessions(ago),
    machines: baseMachines(ago),
    coverage: baseCoverage(ago),
    machineAttention: [],
    collectors: [],
    quotas: baseQuotas(now),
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
  patch("s-game", { state: "your_move", stateSince: ago(3 * 60 + 31) });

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
      sessionId: "s-game",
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

  const machines = baseMachines(ago);
  const claude = "b6ce100a1f2e3d4c", spare = "5e1a9c0b7d3f2a10";
  const codex = "c0de5a11e7a3b9f0", build = "c0de5a11e7a3b9f1";
  machines[0].accounts = [
    {
      provider: "claude_code", account: claude, label: "work@example.com",
      automation: "on", waiting: null, missing: [], expiring: [],
      switches: [{ from: spare, to: claude, at: ago(42 * 60), reason: "limit" }],
    },
    {
      provider: "codex", account: codex, label: "work@example.com",
      automation: "on", waiting: null, missing: [], expiring: [],
      switches: [{ from: build, to: codex, at: ago(75 * 60), reason: "fleet" }],
    },
  ];
  machines[2].accounts = [{
    provider: "claude_code", account: spare, label: "spare@example.com",
    automation: "paused_by_hand", waiting: null, missing: [], expiring: [],
    switches: [{ from: claude, to: spare, at: ago(680), reason: "manual" }],
  }];
  machines[3].accounts = [{
    provider: "codex", account: null, label: null,
    automation: "on", waiting: "login needed", missing: [codex], expiring: [], switches: [],
  }];
  machines.push(
    {
      machineId: "m-studio",
      name: "studio-macbook-pro-16",
      os: "macos",
      connectivity: "unreachable",
      offlineSilenced: true,
      lastHeartbeatAt: ago(2 * 3600 + 14 * 60),
      rustdeskId: null,
      sessionCount: 0,
      metrics: null,
      coverage: [
        { provider: "claude_code", hooksInstalled: true, lastEventAt: ago(3 * 3600), inboxDropped: 0, spoolBacklog: 0 },
        { provider: "codex", hooksInstalled: false, lastEventAt: null, inboxDropped: 0, spoolBacklog: 0 },
      ],
      observerVersion: "0.2.0",
    },
    {
      machineId: "m-node",
      name: "render",
      os: "linux",
      connectivity: "unreachable",
      offlineSilenced: false,
      lastHeartbeatAt: ago(192),
      rustdeskId: "100200306",
      sessionCount: 0,
      metrics: null,
      coverage: [
        { provider: "codex", hooksInstalled: true, lastEventAt: ago(480), inboxDropped: 0, spoolBacklog: 0 },
      ],
      observerVersion: "0.2.0",
    },
  );

  return {
    serverTime: now,
    streamId: "st_7f3a",
    seq: 4812,
    header: {
      sessionCount: 9,
      waitingCount: 4,
      needsYouCount: 2,
      yourMoveCount: 2,
      longestWaitSince: ago(14 * 60 + 20),
      workingCount: 3,
      longestTurnSince: ago(26 * 60),
      lastKnownCount: 0,
      unobservedCount: 1,
      machinesTotal: machines.length,
      machinesMissing: 1,
      missingMachineIds: ["m-node"],
      idleCount: 1,
      coverageObserved: 8,
      coverageTotal: 9,
      pendingEnrollmentCount: 1,
    },
    attention,
    sessions,
    machines,
    coverage: baseCoverage(ago),
    machineAttention,
    collectors: [{
      machineId: "collector-1", name: "Account collector", connectivity: "online",
      lastHeartbeatAt: ago(5), observerVersion: "0.2.0",
    }],
    quotaAlerts: [{
      provider: "claude_code", since: ago(80), account: claude, label: "work@example.com",
      resetsAt: now + 2 * 86_400_000, unread: 2, billingMachines: ["workstation", "buildbox"],
    }],
    quotas: [
      ...baseQuotas(now).map(q => q.provider === "grok"
        ? { ...q, collectorId: "collector-1", collectorSince: ago(86400), collectedAt: ago(32), signedOut: true }
        : q.account === claude ? { ...q, usedPct: 97 }
        : q.account === spare ? { ...q, usedPct: 99 } : q),
      {
        provider: "codex",
        account: "c0de5a11e7a3b9f1",
        pool: null,
        label: "build@example.com",
        plan: "pro",
        usedPct: 34,
        resetsAt: now + 4 * 86_400_000,
        observedAt: ago(45),
        source: "live",
        machineIds: ["m-rip", "m-node"],
        collectorId: "collector-1", collectedAt: ago(45), collectorSince: ago(86400),
        loginExpiresAt: null, signedOut: false,
      },
    ],
  };
}

const uncollected = {
  collectorId: null, collectorSince: null, collectedAt: null, loginExpiresAt: null, signedOut: false,
};

function baseQuotas(now: number): AccountQuota[] {
  const ago = (s: number) => now - s * 1000;
  return [
    {
      provider: "claude_code",
      account: "b6ce100a1f2e3d4c",
      pool: null,
      label: "work@example.com",
      plan: "Max",
      usedPct: 93,
      resetsAt: now + 2 * 86_400_000,
      observedAt: ago(40),
      source: "live",
      ...uncollected,
      machineIds: ["m-desk", "m-rip"],
    },
    {
      provider: "claude_code",
      account: "5e1a9c0b7d3f2a10",
      pool: null,
      label: "spare@example.com",
      plan: "Max",
      usedPct: 12,
      short: { kind: "5h", usedPct: 81, resetsAt: now + 80 * 60_000 },
      resetsAt: now + 5 * 86_400_000,
      observedAt: ago(3 * 60),
      source: "cache",
      ...uncollected,
      machineIds: ["m-mbp", "m-mini"],
    },
    {
      provider: "codex",
      account: "c0de5a11e7a3b9f0",
      pool: null,
      label: "work@example.com",
      plan: "pro",
      usedPct: 78,
      resetsAt: now + 3 * 86_400_000,
      observedAt: ago(90),
      source: "transcript",
      ...uncollected,
      machineIds: ["m-desk", "m-air"],
    },
    {
      provider: "claude_code",
      account: "9e3b1c0d2a4f6e80",
      pool: null,
      label: "new@example.com",
      plan: null,
      usedPct: null,
      resetsAt: null,
      observedAt: null,
      source: "none",
      ...uncollected,
      machineIds: ["m-air"],
    },
    {
      provider: "claude_code",
      account: "01d0ac0c0de00001",
      pool: null,
      label: "old@example.com",
      plan: "Pro",
      usedPct: 40,
      resetsAt: now - 86_400_000,
      observedAt: ago(9 * 86_400),
      source: "cache",
      ...uncollected,
      machineIds: [],
    },
    {
      provider: "grok", account: "beef103ac0ffee42", label: "Primary", plan: "Ultra", pool: null,
      usedPct: 38, resetsAt: now + 4 * 86_400_000, observedAt: ago(32), source: "live",
      machineIds: ["m-mbp"], ...uncollected,
    },
    // Antigravity: only its Gemini pool is tracked.
    {
      provider: "antigravity",
      account: "a9e7c3b1d5f20864",
      pool: "gemini",
      label: "work@example.com",
      plan: "Pro",
      usedPct: 46,
      resetsAt: now + 3 * 86_400_000 + 8 * 3600_000,
      observedAt: ago(50),
      source: "live",
      ...uncollected,
      machineIds: ["m-desk", "m-mini"],
    },
  ];
}

function buildMissing(now: number): WallSnapshot {
  const ago = (s: number) => now - s * 1000;
  const lost = ago(3 * 60 + 12);
  const calm = buildCalm(now);
  // air is missing; the MacBook Pro is offline too, but silenced (lid closed), so it shows as
  // asleep and stays out of Machine missing.
  const asleep = ago(2 * 3600 + 14 * 60);
  const offline: Record<string, number> = { "m-air": lost, "m-mbp": asleep };
  const machines = calm.machines.map((m) =>
    m.machineId === "m-air"
      ? { ...m, connectivity: "unreachable" as const, lastHeartbeatAt: lost }
      : m.machineId === "m-mbp"
        ? { ...m, connectivity: "unreachable" as const, offlineSilenced: true, lastHeartbeatAt: asleep, metrics: null }
        : m,
  );
  const sessions = calm.sessions.map((s) =>
    offline[s.machineId] !== undefined
      ? {
          ...s,
          freshness: "last_known" as const,
          lastReportedAt: offline[s.machineId]!,
          activity: null,
          evidence: [
            ev(
              "last_known",
              s.state === "idle" ? "was Idle at last report" : "was Working at last report",
            ),
            ev("last_report", "last report", offline[s.machineId]!),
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
      workingCount: 3,
      idleCount: 1,
      lastKnownCount: 4,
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
  patch("s-game", { state: "needs_you", stateSince: ago(4 * 60 + 5) });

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
      sessionId: "s-game",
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
      workingCount: 3,
      idleCount: 1,
      longestTurnSince: ago(26 * 60),
    },
  };
}

function buildHeadless(now: number): WallSnapshot {
  const ago = (s: number) => now - s * 1000;
  const tr = makeTraces();
  const machines = baseMachines(ago);

  // Active interactive + active headless + 2 recently finished headless runs (excluded from header counts)
  const sessions: SessionRow[] = [
    grokThread(ago),
    {
      sessionId: "s-foliage",
      provider: "claude_code",
      project: "Foliage engine",
      branch: "feat/instance-culling",
      machineId: "m-desk",
      state: "needs_you",
      stateSince: ago(85),
      turnStartedAt: ago(11 * 60),
      lastEventAt: ago(85),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("last_agent_event", "Last agent event", ago(85))],
      subagentsActive: 1,
      facts: [],
      activity: tr.foliage,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: "vscode",
      endedAt: null,
      topic: null,
      lastPrompt: null,
      lastMessage: null,
      lastMessageAt: null,
    },
    {
      sessionId: "s-codex-app",
      provider: "codex",
      project: "Metal rendering",
      branch: "metal4-port",
      machineId: "m-rip",
      state: "your_move",
      stateSince: ago(6 * 60 + 12),
      turnStartedAt: null,
      lastEventAt: ago(6 * 60 + 12),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("turn_ran", "turn ran 14m")],
      subagentsActive: 0,
      facts: [],
      activity: tr.metal,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: "desktop",
      endedAt: null,
      topic: "Metal 4 port",
      lastPrompt: "Port the water shaders to Metal 4.",
      lastMessage:
        "Water shaders are ported and the shoreline scene renders. You can playtest it on buildbox; until then I'll hold here.",
      lastMessageAt: ago(372),
    },
    {
      sessionId: "s-nightly-eval",
      provider: "claude_code",
      project: "Nightly bake",
      branch: "ci/shader-sweep",
      machineId: "m-desk",
      state: "working",
      stateSince: ago(9 * 60),
      turnStartedAt: ago(9 * 60),
      lastEventAt: ago(5),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [
        ev("last_agent_event", "Last agent event", ago(5)),
        ev("tool_running", "Bash running", ago(42), "duration"),
      ],
      subagentsActive: 0,
      facts: [],
      activity: tr.water,
      coverage: "full",
      activityLabel: null,
      attended: false,
      hostApp: "cli",
      endedAt: null,
      topic: "Nightly shader sweep",
      lastPrompt: null,
      lastMessage:
        "Sweep is 212 of 640 permutations in, no failures so far. Continuing with the DX12 variants.",
      lastMessageAt: ago(125),
    },
    {
      sessionId: "s-codex-exec-live",
      provider: "codex",
      project: "Physics soak suite",
      branch: "fix/cloth-nan",
      machineId: "m-mini",
      state: "working",
      stateSince: ago(4 * 60),
      turnStartedAt: ago(4 * 60),
      lastEventAt: ago(2),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("last_agent_event", "Last agent event", ago(2))],
      subagentsActive: 2,
      facts: [],
      activity: tr.aoc,
      coverage: "full",
      activityLabel: null,
      attended: false,
      hostApp: "cli",
      endedAt: null,
      topic: "Cloth NaN soak",
      lastPrompt: null,
      lastMessage:
        "Reproduced the NaN on seed 4471. Two workers are bisecting the solver change while I write the regression test.",
      lastMessageAt: ago(70),
    },
    // Finished headless runs: remain visible dimmed for 10 min, excluded from header counts
    {
      sessionId: "s-fin-1",
      provider: "claude_code",
      project: "Asset LOD generator",
      branch: "auto/lod-pass-42",
      machineId: "m-desk",
      state: "finished",
      stateSince: ago(3 * 60 + 20),
      turnStartedAt: null,
      lastEventAt: ago(3 * 60 + 20),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("session_ended", "exited cleanly after 6m")],
      subagentsActive: 0,
      facts: [],
      activity: null,
      coverage: "full",
      activityLabel: null,
      attended: false,
      hostApp: "cli",
      endedAt: ago(3 * 60 + 20),
      topic: null,
      lastPrompt: null,
      lastMessage:
        "Generated LODs for 318 meshes; 4 skipped for non-manifold geometry (listed in the log).",
      lastMessageAt: ago(200),
    },
    {
      sessionId: "s-fin-2",
      provider: "codex",
      project: "Protocol codegen check",
      branch: "m2/b-dashboard",
      machineId: "m-air",
      state: "finished",
      stateSince: ago(7 * 60 + 45),
      turnStartedAt: null,
      lastEventAt: ago(7 * 60 + 45),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("session_ended", "codex exec exited")],
      subagentsActive: 0,
      facts: [],
      activity: null,
      coverage: "full",
      activityLabel: null,
      attended: false,
      hostApp: "cli",
      endedAt: ago(7 * 60 + 45),
      topic: null,
      lastPrompt: null,
      lastMessage: null,
      lastMessageAt: null,
    },
  ];

  const attention: AttentionItem[] = [
    {
      id: "c-headless-perm",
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
      since: ago(85),
      confidence: "confirmed",
      sourceLabel: "permission hook",
      evidence: [ev("turn_running", "turn running", ago(11 * 60), "duration")],
      clearsOn: null,
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 0,
    },
    {
      id: "c-headless-ym",
      tier: "your_move",
      kind: "turn_done",
      title: "Turn finished",
      detail: null,
      toolName: null,
      sessionId: "s-codex-app",
      project: "Metal rendering",
      provider: "codex",
      branch: "metal4-port",
      machineId: "m-rip",
      since: ago(6 * 60 + 12),
      confidence: "confirmed",
      sourceLabel: "turn-end hook",
      evidence: [ev("turn_ran", "turn ran 14m")],
      clearsOn: null,
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 0,
    },
  ];

  // Signal re-homed to machine scope when headless Asset LOD generator ended
  const machineAttention: MachineAttentionItem[] = [
    {
      id: "mc-rehomed-1",
      machineId: "m-desk",
      kind: "review",
      title: "Review requested",
      detail: "Asset LOD generator finished — inspect 14 regenerated meshes before commit",
      since: ago(3 * 60 + 20),
      confidence: "confirmed",
      sourceLabel: "aoc signal (re-homed)",
      clearsOn: "clears on `aoc signal --clear`",
      status: "open",
      freshness: "live",
    },
  ];

  return {
    serverTime: now,
    streamId: "st_fixture_headless",
    seq: 4920,
    header: {
      sessionCount: 5, // Finished headless sessions excluded per protocol §10
      waitingCount: 2,
      needsYouCount: 1,
      yourMoveCount: 1,
      longestWaitSince: ago(6 * 60 + 12),
      workingCount: 3,
      longestTurnSince: ago(9 * 60),
      lastKnownCount: 0,
      unobservedCount: 0,
      machinesTotal: 5,
      machinesMissing: 0,
      missingMachineIds: [],
      idleCount: 0,
      coverageObserved: 5,
      coverageTotal: 5,
      pendingEnrollmentCount: 0,
    },
    attention,
    sessions,
    machines,
    coverage: [],
    machineAttention,
    collectors: [],
    quotas: baseQuotas(now),
  };
}

function buildMachines(now: number): WallSnapshot {
  const ago = (s: number) => now - s * 1000;
  const base = buildCalm(now);
  const machines: Machine[] = [
    {
      machineId: "m-desk",
      name: "workstation",
      os: "windows",
      connectivity: "online",
      offlineSilenced: false,
      lastHeartbeatAt: ago(2),
      rustdeskId: "100200301",
      sessionCount: 2,
      metrics: {
        cpuPct: 78,
        memUsedMb: 42_188,
        memTotalMb: 65_536,
        diskFreeMb: 188_416,
        coreMaxPct: 100,
        swapUsedMb: 2_150,
        swapTotalMb: 16_384,
        gpuPct: 71,
        vramUsedMb: 11469,
        vramTotalMb: 16_384,
        gpuName: "NVIDIA GeForce RTX 4080",
        at: ago(3),
      },
      coverage: [
        { provider: "claude_code", hooksInstalled: true, lastEventAt: ago(4), inboxDropped: 0, spoolBacklog: 0 },
        { provider: "codex", hooksInstalled: true, lastEventAt: ago(11), inboxDropped: 0, spoolBacklog: 0 },
      ],
      observerVersion: "0.2.0",
    },
    {
      machineId: "m-rip",
      name: "buildbox",
      os: "windows",
      connectivity: "online",
      offlineSilenced: false,
      lastHeartbeatAt: ago(5),
      rustdeskId: "100200302",
      sessionCount: 2,
      metrics: {
        cpuPct: 24,
        memUsedMb: 20_275,
        memTotalMb: 131_072,
        diskFreeMb: 1_258_291,
        coreMaxPct: 51,
        swapUsedMb: 0,
        swapTotalMb: 32_768,
        gpuPct: 6,
        vramUsedMb: 1843,
        vramTotalMb: 24_576,
        gpuName: "NVIDIA GeForce RTX 3090",
        at: ago(5),
      },
      coverage: [
        { provider: "claude_code", hooksInstalled: true, lastEventAt: ago(19), inboxDropped: 0, spoolBacklog: 0 },
        { provider: "codex", hooksInstalled: true, lastEventAt: ago(120), inboxDropped: 4, spoolBacklog: 0 },
      ],
      observerVersion: "0.2.0",
    },
    {
      machineId: "m-mini",
      name: "mini",
      os: "macos",
      connectivity: "online",
      offlineSilenced: false,
      lastHeartbeatAt: ago(3),
      rustdeskId: "100200304",
      sessionCount: 1,
      metrics: {
        cpuPct: 91,
        memUsedMb: 27_648,
        memTotalMb: 32_768,
        diskFreeMb: 46_080,
        coreMaxPct: 100,
        swapUsedMb: 7_578,
        swapTotalMb: 9_216,
        gpuPct: null,
        vramUsedMb: null,
        vramTotalMb: null,
        gpuName: null,
        at: ago(3),
      },
      coverage: [
        { provider: "claude_code", hooksInstalled: true, lastEventAt: ago(32), inboxDropped: 0, spoolBacklog: 0 },
        { provider: "codex", hooksInstalled: true, lastEventAt: ago(2), inboxDropped: 0, spoolBacklog: 0 },
      ],
      observerVersion: "0.2.0",
    },
    {
      machineId: "m-air",
      name: "air",
      os: "macos",
      connectivity: "online",
      offlineSilenced: false,
      lastHeartbeatAt: ago(4),
      rustdeskId: null, // Intentionally unset to exercise empty RustDesk state + edit form
      sessionCount: 2,
      metrics: {
        cpuPct: 12,
        memUsedMb: 9_625,
        memTotalMb: 24_576,
        diskFreeMb: 90_112,
        coreMaxPct: 39,
        swapUsedMb: 410,
        swapTotalMb: 2_048,
        gpuPct: null,
        vramUsedMb: null,
        vramTotalMb: null,
        gpuName: null,
        at: ago(4),
      },
      coverage: [
        { provider: "claude_code", hooksInstalled: true, lastEventAt: ago(8), inboxDropped: 0, spoolBacklog: 0 },
        { provider: "codex", hooksInstalled: false, lastEventAt: null, inboxDropped: 0, spoolBacklog: 0 },
      ],
      observerVersion: "0.2.0",
    },
    {
      machineId: "m-mbp",
      name: "MacBook Pro",
      os: "macos",
      connectivity: "online",
      offlineSilenced: false,
      lastHeartbeatAt: ago(1),
      rustdeskId: "100200303",
      sessionCount: 1,
      // M1 observer placeholder state: metrics null, coverage empty
      metrics: null,
      coverage: [],
      observerVersion: "0.1.0",
    },
  ];

  return {
    ...base,
    streamId: "st_fixture_machines",
    seq: 4950,
    machines,
  };
}

function buildRustdesk(now: number): WallSnapshot {
  const ago = (s: number) => now - s * 1000;
  const attn = buildAttention(now);
  // Make m-air have no RustDesk ID so rows on air verify hidden Connect/Copy fallback,
  // while workstation, buildbox, mini, MacBook Pro show Connect + Copy ID everywhere.
  const machines = attn.machines.map((m) =>
    m.machineId === "m-air" ? { ...m, rustdeskId: null } : m,
  );
  return {
    ...attn,
    streamId: "st_fixture_rustdesk",
    seq: 4960,
    machines,
  };
}

function buildPhone(now: number): WallSnapshot {
  const ago = (s: number) => now - s * 1000;
  const tr = makeTraces();
  const machines = baseMachines(ago);

  const sessions: SessionRow[] = [
    grokThread(ago),
    {
      sessionId: "s-foliage",
      provider: "claude_code",
      project: "Foliage engine",
      branch: "feat/instance-culling",
      machineId: "m-desk",
      state: "needs_you",
      stateSince: ago(2 * 60 + 18),
      turnStartedAt: ago(19 * 60),
      lastEventAt: ago(2 * 60 + 18),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("turn_running", "turn running", ago(19 * 60), "duration")],
      subagentsActive: 2,
      facts: [],
      activity: tr.foliage,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: "vscode",
      endedAt: null,
      topic: null,
      lastPrompt: null,
      lastMessage: null,
      lastMessageAt: null,
    },
    {
      sessionId: "s-metal",
      provider: "codex",
      project: "Metal rendering",
      branch: "metal4-port",
      machineId: "m-mini",
      state: "needs_you",
      stateSince: ago(54),
      turnStartedAt: ago(38 * 60),
      lastEventAt: ago(54),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [],
      subagentsActive: 1,
      facts: [],
      activity: tr.metal,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: "desktop",
      endedAt: null,
      topic: null,
      lastPrompt: null,
      lastMessage: null,
      lastMessageAt: null,
    },
    {
      sessionId: "s-water",
      provider: "codex",
      project: "Water system",
      branch: "shoreline-foam",
      machineId: "m-rip",
      state: "your_move",
      stateSince: ago(11 * 60),
      turnStartedAt: null,
      lastEventAt: ago(11 * 60),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("turn_ran", "turn ran 16m")],
      subagentsActive: 0,
      facts: [],
      activity: tr.water,
      coverage: "full",
      activityLabel: null,
      attended: true,
      hostApp: "cli",
      endedAt: null,
      topic: "Shoreline foam pass",
      lastPrompt: "Finish shoreline foam and get it somewhere I can fly it.",
      lastMessage:
        "Foam is in and PR #5067 is up. You can playtest it on buildbox; I'd start with the dusk shoreline.",
      lastMessageAt: ago(11 * 60),
    },
    {
      sessionId: "s-nightly",
      provider: "claude_code",
      project: "Nightly shader sweep",
      branch: "ci/dx12-matrix",
      machineId: "m-desk",
      state: "working",
      stateSince: ago(8 * 60),
      turnStartedAt: ago(8 * 60),
      lastEventAt: ago(3),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("last_agent_event", "Last agent event", ago(3))],
      subagentsActive: 0,
      facts: [],
      activity: tr.aoc,
      coverage: "full",
      activityLabel: null,
      attended: false,
      hostApp: "cli",
      endedAt: null,
      topic: "Nightly shader sweep",
      lastPrompt: null,
      lastMessage:
        "Sweep is 212 of 640 permutations in, no failures so far. Continuing with the DX12 variants.",
      lastMessageAt: ago(125),
    },
    {
      sessionId: "s-phone-fin",
      provider: "claude_code",
      project: "Release smoke check",
      branch: "main",
      machineId: "m-air",
      state: "finished",
      stateSince: ago(4 * 60 + 10),
      turnStartedAt: null,
      lastEventAt: ago(4 * 60 + 10),
      freshness: "live",
      lastReportedAt: null,
      confidence: "confirmed",
      evidence: [ev("session_ended", "passed 42 checks")],
      subagentsActive: 0,
      facts: [],
      activity: null,
      coverage: "full",
      activityLabel: null,
      attended: false,
      hostApp: "cli",
      endedAt: ago(4 * 60 + 10),
      topic: null,
      lastPrompt: null,
      lastMessage: null,
      lastMessageAt: null,
    },
  ];

  const attention: AttentionItem[] = [
    {
      id: "c-phone-perm",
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
      since: ago(2 * 60 + 18),
      confidence: "confirmed",
      sourceLabel: "permission hook",
      evidence: [
        ev("turn_running", "turn running", ago(19 * 60), "duration"),
        ev("subagents_active", "2 subagents active"),
      ],
      clearsOn: null,
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 1,
    },
    {
      id: "c-phone-playtest",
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
      since: ago(54),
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
      id: "c-phone-ym",
      tier: "your_move",
      kind: "turn_done",
      title: "Turn finished",
      detail: null,
      toolName: null,
      sessionId: "s-water",
      project: "Water system",
      provider: "codex",
      branch: "shoreline-foam",
      machineId: "m-rip",
      since: ago(11 * 60),
      confidence: "confirmed",
      sourceLabel: "turn-end hook",
      evidence: [ev("turn_ran", "turn ran 16m")],
      clearsOn: null,
      status: "open",
      freshness: "live",
      acknowledgedAt: null,
      alsoOpen: 0,
    },
  ];

  const machineAttention: MachineAttentionItem[] = [
    {
      id: "mc-phone-1",
      machineId: "m-rip",
      kind: "input",
      title: "Input requested",
      detail: "DX12 shader bake finished — inspect capture before upload",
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
    streamId: "st_fixture_phone",
    seq: 4980,
    header: {
      sessionCount: 5,
      waitingCount: 3,
      needsYouCount: 2,
      yourMoveCount: 1,
      longestWaitSince: ago(11 * 60),
      workingCount: 2,
      longestTurnSince: ago(8 * 60),
      lastKnownCount: 0,
      unobservedCount: 0,
      machinesTotal: 5,
      machinesMissing: 0,
      missingMachineIds: [],
      idleCount: 0,
      coverageObserved: 5,
      coverageTotal: 5,
      pendingEnrollmentCount: 1,
    },
    attention,
    sessions,
    machines,
    coverage: [],
    machineAttention,
    collectors: [],
    quotas: baseQuotas(now),
  };
}

/**
 * A busy fleet: more Working and Idle rows than one screen holds, so the board scrolls.
 * Every Working row carries a mid-turn message; Idle rows carry the reply that ended their turn.
 */
function buildBusy(now: number): WallSnapshot {
  const ago = (s: number) => now - s * 1000;
  const calm = buildCalm(now);
  const tr = makeTraces();
  const traces = [tr.foliage, tr.water, tr.metal, tr.aoc, tr.gameClient];

  type Extra = {
    id: string;
    project: string;
    topic: string;
    branch: string | null;
    provider: SessionRow["provider"];
    machineId: string;
    hostApp: SessionRow["hostApp"];
    /** Seconds since the turn started (working) or since the session went idle. */
    since: number;
    said: string | null;
    /** Seconds since the agent wrote `said`; null as from an older observer. */
    saidAgo: number | null;
    label?: string;
  };

  const row = (e: Extra, state: "working" | "idle", idx: number): SessionRow => ({
    sessionId: e.id,
    provider: e.provider,
    project: e.project,
    branch: e.branch,
    machineId: e.machineId,
    state,
    stateSince: ago(e.since),
    turnStartedAt: state === "working" ? ago(e.since) : null,
    lastEventAt: state === "working" ? ago(3 + idx) : ago(e.since),
    freshness: "live",
    lastReportedAt: null,
    confidence: "confirmed",
    evidence:
      state === "working"
        ? [ev("last_agent_event", "Last agent event", ago(3 + idx))]
        : [ev("last_agent_event", "Last agent event", ago(e.since))],
    subagentsActive: 0,
    facts: [],
    activity: state === "working" ? traces[idx % traces.length] : tr.terrain,
    coverage: "full",
    activityLabel: e.label ?? null,
    attended: true,
    hostApp: e.hostApp,
    endedAt: null,
    topic: e.topic,
    lastPrompt: null,
    lastMessage: e.said,
    lastMessageAt: e.said !== null && e.saidAgo !== null ? ago(e.saidAgo) : null,
  });

  const working: Extra[] = [
    {
      id: "s-b-weather",
      project: "game-client",
      topic: "Ocean water integration into weather system",
      branch: "feature/water-surf-v3",
      provider: "claude_code",
      machineId: "m-desk",
      hostApp: "vscode",
      since: 2 * 3600 + 39 * 60,
      said: "Storm swell now follows wind direction. You can playtest it on workstation (PR #5067); until then I'm working through the foam LOD popping.",
      saidAgo: 14 * 60,
      label: "waiting on 1 subagent, 1 shell",
    },
    {
      id: "s-b-infra",
      project: "infra-refactor",
      topic: "Tool duplication error on ops site",
      branch: null,
      provider: "claude_code",
      machineId: "m-desk",
      hostApp: "vscode",
      since: 2 * 60,
      said: "Found it: the tool registry is loaded twice when the ops site hot-reloads. Writing the fix now.",
      saidAgo: 35,
    },
    {
      id: "s-b-pr4110",
      project: "game-client",
      topic: "PR 4110 continuation and planning",
      branch: "release/next",
      provider: "claude_code",
      machineId: "m-rip",
      hostApp: "vscode",
      since: 18 * 3600 + 51 * 60,
      said: "Launching 6 subagents for the overnight soak across all four maps; I'll summarize failures when they finish.",
      saidAgo: 3 * 3600 + 12 * 60,
      label: "waiting on 2 subagents, 7 shells",
    },
    {
      id: "s-b-triage",
      project: "game-client",
      topic: "Open issue triage and fixes",
      branch: "release/next",
      provider: "claude_code",
      machineId: "m-mini",
      hostApp: "vscode",
      since: 64 * 60,
      said: "12 of 31 issues closed. #4702 and #4688 need your call on scope, so I've parked them and I'm continuing down the list.",
      saidAgo: 9 * 60,
      label: "waiting on 1 subagent, 5 shells",
    },
    {
      id: "s-b-media",
      project: "game-client",
      topic: "Native media player PR 4980",
      branch: "fix/4686-gpu-frame-fence-hang",
      provider: "claude_code",
      machineId: "m-mbp",
      hostApp: "vscode",
      since: 28 * 60,
      said: "Handed the fence-hang repro to an agy agent; reviewing its patch as soon as it lands.",
      saidAgo: 21 * 60,
      label: "waiting on 1 agy agent",
    },
    {
      id: "s-b-backplane",
      project: "backplane-server",
      topic: "Backplane engineering specification council",
      branch: "dev",
      provider: "claude_code",
      machineId: "m-mbp",
      hostApp: "vscode",
      since: 14 * 60,
      // From an observer that predates `lastMessageAt`: the message shows without an age.
      said: "Council round 2 is running: codex on the bus protocol, agy on power budget.",
      saidAgo: null,
      label: "waiting on 2 background shells",
    },
    {
      id: "s-b-fog",
      project: "game-client",
      topic: "Volumetric fog pass",
      branch: "feat/fog-froxels",
      provider: "codex",
      machineId: "m-air",
      hostApp: "cli",
      since: 37 * 60,
      said: "Froxel grid is rendering; tuning the temporal reprojection to kill the shimmer.",
      saidAgo: 6 * 60,
    },
    {
      id: "s-b-docs",
      project: "Agent-Operations-Center",
      topic: "Observer install docs",
      branch: "dev",
      provider: "codex",
      machineId: "m-air",
      hostApp: "cli",
      since: 5 * 60,
      // A turn that has not said anything yet.
      said: null,
      saidAgo: null,
    },
  ];

  const idle: Extra[] = [
    {
      id: "s-b-i1",
      project: "game-client",
      topic: "Audio occlusion probes",
      branch: "feat/occlusion-probes",
      provider: "claude_code",
      machineId: "m-desk",
      hostApp: "vscode",
      since: 52 * 60,
      // Said a while before the session went idle: the message keeps its own age.
      said: "Probes bake in 40s now. Ready for you to listen in the cave map whenever you have a minute.",
      saidAgo: 71 * 60,
    },
    {
      id: "s-b-i2",
      project: "game-client",
      topic: "Crash on avatar load",
      branch: "fix/4711-avatar-null",
      provider: "claude_code",
      machineId: "m-rip",
      hostApp: "vscode",
      since: 2 * 3600 + 5 * 60,
      said: "Fixed and merged in PR #5052; nothing left on this one.",
      saidAgo: 2 * 3600 + 5 * 60,
    },
    {
      id: "s-b-i3",
      project: "backplane-server",
      topic: "Connector pinout review",
      branch: "dev",
      provider: "codex",
      machineId: "m-mini",
      hostApp: "cli",
      since: 3 * 3600 + 40 * 60,
      said: "Pinout rev C matches the spec. Two open questions are in the review doc.",
      saidAgo: 3 * 3600 + 40 * 60,
    },
    {
      id: "s-b-i4",
      project: "infra-refactor",
      topic: "Build cache on build1",
      branch: "infra/sccache",
      provider: "claude_code",
      machineId: "m-mbp",
      hostApp: "vscode",
      since: 4 * 3600 + 18 * 60,
      said: "sccache is live on build1; cold builds went from 31 to 12 minutes.",
      saidAgo: 4 * 3600 + 18 * 60,
    },
    {
      id: "s-b-i5",
      project: "game-client",
      topic: "Terrain LOD stitching",
      branch: "lod-stitching",
      provider: "claude_code",
      machineId: "m-air",
      hostApp: "cli",
      since: 5 * 3600 + 2 * 60,
      said: "Seams are gone at LOD 0-2. LOD 3 still cracks at tile corners; I stopped there for your direction.",
      saidAgo: 5 * 3600 + 2 * 60,
    },
    {
      id: "s-b-i6",
      project: "Agent-Operations-Center",
      topic: "Web Push for Needs you",
      branch: "dev",
      provider: "claude_code",
      machineId: "m-mbp",
      hostApp: "vscode",
      since: 7 * 3600 + 30 * 60,
      said: "Push works on iOS once the wall is installed to the home screen.",
      saidAgo: 7 * 3600 + 30 * 60,
    },
    {
      id: "s-b-i7",
      project: "game-client",
      topic: "Shader permutation audit",
      branch: null,
      provider: "codex",
      machineId: "m-desk",
      hostApp: "desktop",
      since: 9 * 3600 + 11 * 60,
      said: null,
      saidAgo: null,
    },
  ];

  const labels: Record<string, SessionRow["label"]> = {
    "s-b-weather": { project: "Weather", task: "surf and storm swell" },
    "s-b-fog": { project: "Weather", task: "froxel fog" },
    "s-b-triage": { project: "Release 24", task: "open issue triage" },
  };
  const grouped = (e: Extra): Pick<SessionRow, "org" | "workspace" | "label"> => ({
    ...(e.project.startsWith("game-client") ? { org: "northwind-games", workspace: "Northwind" }
      : e.project.startsWith("backplane") ? { org: "example-labs", workspace: "example-labs" } : {}),
    label: labels[e.id],
  });

  // Headless runs under the long-running lead, one of them with a worker of its own.
  const run = (e: Pick<Extra, "id" | "topic" | "provider" | "since" | "said"> & Partial<Extra>, ended = false): SessionRow => ({
    ...row({ project: "game-client", branch: "release/next", machineId: "m-rip", hostApp: "cli", saidAgo: 60, ...e }, "working", 1),
    attended: false,
    ...(ended ? { state: "finished" as const, turnStartedAt: null, endedAt: ago(4 * 60), activity: null } : {}),
  });
  const agents = [
    {
      ...run({ id: "s-b-a1", topic: "Harbor map soak and crash triage", provider: "claude_code", since: 48 * 60,
        said: "Two crashes in 40 minutes, both in the audio thread. Asked Codex for a fix and I'm soaking the next build." }),
      agents: [run({ id: "s-b-a1x", topic: "Fix the audio thread shutdown race", provider: "codex", since: 7 * 60,
        project: "game-client-audio", branch: "fix/audio-shutdown", said: "Reproduced it under the thread sanitizer; writing the fix." })],
    },
    run({ id: "s-b-a2", topic: "Desert map soak", provider: "claude_code", since: 46 * 60, said: "Clean so far: 38 minutes, no hitches over 50 ms." }),
    run({ id: "s-b-a3", topic: "Review the streaming budget change", provider: "grok", since: 12 * 60, said: null }),
    run({ id: "s-b-a4", topic: "Canyon map soak", provider: "claude_code", since: 50 * 60, said: "Finished with no failures. The log is attached to the PR." }, true),
  ];

  const sessions = [
    ...calm.sessions,
    ...working.map((e, i) => ({ ...row(e, "working", i), ...(e.id === "s-b-pr4110" ? { agents, stuckCheckIns: 3 } : {}), ...grouped(e) })),
    ...idle.map((e, i) => ({ ...row(e, "idle", i), ...grouped(e) })),
  ];
  const count = (state: SessionRow["state"]) => sessions.filter((s) => s.state === state).length;
  const checkIn = "AOC: it's been 55 minutes since your last turn. Check in on your tasks and make sure they're still making progress.";
  const toSoak = { to: "PR 4110 continuation and planning", toMachine: "buildbox", toSessionId: "s-b-pr4110" };
  const messages: WallMessage[] = [
    { id: "msg-1", kind: "agent", at: ago(20), from: "Open issue triage and fixes", fromMachine: "mini",
      to: "Ocean water integration into weather system", toMachine: "workstation", toSessionId: "s-b-weather",
      text: "#4688 is the foam popping you're already on. Can you take it, and close it from your PR?", status: "queued", error: null },
    { id: "msg-2", kind: "check_in", at: ago(12 * 60), from: null, fromMachine: null, ...toSoak, text: checkIn, status: "delivered", error: null },
    { id: "msg-3", kind: "disk", at: ago(50 * 60), from: null, fromMachine: null, ...toSoak,
      text: "AOC: buildbox is down to 13 GB of free disk space. Please clean up what you no longer need, such as old worktrees, scratch folders and review files.",
      status: "delivered", error: null },
    { id: "msg-4", kind: "agent", at: ago(3 * 3600), from: "Tool duplication error on ops site", fromMachine: "workstation",
      to: "Native media player PR 4980", toMachine: "MacBook Pro", toSessionId: "s-b-media",
      text: "The ops site is back up, so you can deploy again.", status: "failed", error: "that session is closed" },
  ];

  return {
    ...calm,
    streamId: "st_fixture_busy",
    seq: 5200,
    sessions,
    messages,
    header: {
      ...calm.header,
      sessionCount: sessions.length,
      workingCount: count("working"),
      idleCount: count("idle"),
      longestTurnSince: ago(18 * 3600 + 51 * 60),
      coverageObserved: sessions.length - 1,
      coverageTotal: sessions.length,
    },
  };
}

/** The calm wall on the fleet whose utilization history `metricsFixtures` generates. */
function buildMetrics(now: number): WallSnapshot {
  return {
    ...buildCalm(now),
    streamId: "st_fixture_metrics",
    seq: 5100,
    machines: createMetricsFixtureMachines(now),
  };
}

/** M6.5: Exchange consultations in Needs you (the spec 02 §4.1 example, plus a second ask). */
export function fixtureConsultations(now: number, stale = false): ConsultationItem[] {
  return [
    {
      id: "0b6c9a52-6f1e-4c55-9a7e-3d1c2b4a5e6f",
      requestId: "r-81",
      displayId: "BP-81",
      kind: "resource_selection",
      question: "Which Windows machine should handle this investigation?",
      reason: "Both Windows machines have the checkout. workstation is behind by 14 commits and build1 is under heavy load.",
      options: [
        { key: "a", label: "build1", summary: "Current revision; machine under heavy load" },
        { key: "b", label: "workstation", summary: "Idle; 14 commits behind" },
      ],
      recommendation: "a",
      recommendationReason: "The read-only session is light and needs current source.",
      requestTitle: "Legacy rounding behavior for the Rust port",
      requestStatus: "waiting",
      origin: "MacBook Pro / backplane-demo",
      candidates: [
        { label: "build1", optionKey: "a", freshness: "current", behindBy: 0, revision: "a1b2c3d", cpuPct: 85, sessionCount: 3, activity: "busy" },
        { label: "workstation", optionKey: "b", freshness: "behind", behindBy: 14, revision: "9f8e7d6", cpuPct: 4, sessionCount: 0, activity: "idle" },
      ],
      revision: 1,
      expiresAt: now + 12 * 60_000 + 31_000,
      since: now - 2 * 60_000 - 29_000,
      stale,
    },
    {
      id: "5d2f0a17-91c3-4b8e-a0e4-6c7b8d9e0f12",
      requestId: "r-84",
      displayId: "BP-84",
      kind: "resource_selection",
      question: "No machine has the asset pipeline checkout. What should the router do with this request?",
      reason: "The request needs the asset-pipeline repository and no workspace offers it.",
      // A guidance-only question: no options, answered with guidance or a deferral.
      options: [],
      recommendation: null,
      recommendationReason: null,
      requestTitle: "Compare texture compression settings",
      requestStatus: "waiting",
      origin: "build1 / game-tools",
      candidates: [],
      revision: 2,
      expiresAt: now + 48_000,
      since: now - 14 * 60_000,
      stale,
    },
  ];
}

function buildConsult(now: number, stale: boolean): WallSnapshot {
  return {
    ...buildAttention(now),
    streamId: "st_fixture_consult",
    consultations: fixtureConsultations(now, stale),
    exchange: stale
      ? { reachable: false, lastOkAt: now - 95_000, unreachableSince: now - 90_000 }
      : { reachable: true, lastOkAt: now - 2_000, unreachableSince: null },
  };
}

export function createFixtureBundle(name: WallFixtureName, now = Date.now()): FixtureBundle {
  switch (name) {
    case "consult":
    case "consult-stale":
      return {
        snapshot: buildConsult(now, name === "consult-stale"),
        streamStatus: "live",
        lastMessageAt: now - 1000,
        droppedAt: null,
        reconnectAttempt: 0,
      };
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
    case "headless":
      return {
        snapshot: buildHeadless(now),
        streamStatus: "live",
        lastMessageAt: now - 1000,
        droppedAt: null,
        reconnectAttempt: 0,
      };
    case "machines":
      return {
        snapshot: buildMachines(now),
        streamStatus: "live",
        lastMessageAt: now - 1000,
        droppedAt: null,
        reconnectAttempt: 0,
      };
    case "rustdesk":
      return {
        snapshot: buildRustdesk(now),
        streamStatus: "live",
        lastMessageAt: now - 1000,
        droppedAt: null,
        reconnectAttempt: 0,
      };
    case "phone":
      return {
        snapshot: buildPhone(now),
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
    case "busy":
      return {
        snapshot: buildBusy(now),
        streamStatus: "live",
        lastMessageAt: now - 1000,
        droppedAt: null,
        reconnectAttempt: 0,
      };
    case "metrics":
      return {
        snapshot: buildMetrics(now),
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
      role: "machine",
      claimedHostname: "workstation-win-01",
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
      role: "collector",
      claimedHostname: "collector",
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
      role: "machine",
      claimedHostname: "buildbox-win-02",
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
      role: "machine",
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
      role: "machine",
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
