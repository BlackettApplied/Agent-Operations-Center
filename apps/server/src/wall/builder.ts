import type {
  AttentionItem,
  AttentionKind,
  AttentionStatus,
  AttentionTier,
  Confidence,
  CoverageGap,
  Evidence,
  Freshness,
  Header,
  Machine,
  MachineConnectivity,
  Os,
  Provider,
  SessionCoverage,
  SessionRow,
  SessionState,
  WallSnapshot,
} from "@aoc/protocol";
import { and, asc, eq, inArray, isNull, ne } from "drizzle-orm";
import { db } from "../db";
import {
  agentSessions,
  conditions,
  machines,
  observerRegistrations,
} from "../db/schema";
import { buildSessionEvidence } from "../projection/engine";
import { runtime } from "../state/runtime";

const TIER_PRIORITY: Record<AttentionTier, number> = {
  needs_you: 0,
  your_move: 1,
};

function providerDisplayName(provider: Provider): string {
  return provider === "claude_code" ? "Claude Code" : "Codex";
}

function stateDisplayName(state: string): string {
  switch (state) {
    case "working":
      return "Working";
    case "needs_you":
      return "Needs you";
    case "your_move":
      return "Your move";
    default:
      return "Unknown";
  }
}

function buildLastKnownEvidence(
  priorState: string,
  lastReportedAt: number,
): Evidence[] {
  return [
    {
      code: "last_known",
      text: `was ${stateDisplayName(priorState)} at last report`,
      at: null,
      atStyle: "ago",
    },
    {
      code: "last_report",
      text: "last report",
      at: lastReportedAt,
      atStyle: "ago",
    },
    {
      code: "caveat",
      text: "the agent may still be running",
      at: null,
      atStyle: "ago",
    },
  ];
}

/**
 * Builds a complete, server-ordered `WallSnapshot` (`plans/design/wall-v0-viewmodel.md`).
 * The server owns all ordering and counts; the dashboard only renders.
 */
export async function buildWallSnapshot(seq?: number): Promise<WallSnapshot> {
  const serverTime = Date.now();
  const snapshotSeq = seq ?? runtime.currentSeq();

  // 1. Approved machines (only machines with at least one active approved registration)
  const approvedRegs = await db
    .select({ machineId: observerRegistrations.machineId })
    .from(observerRegistrations)
    .where(
      and(
        eq(observerRegistrations.status, "approved"),
        isNull(observerRegistrations.revokedAt),
      ),
    );

  const approvedMachineIds = Array.from(
    new Set(approvedRegs.map((r) => r.machineId)),
  );

  if (approvedMachineIds.length === 0) {
    return {
      serverTime,
      streamId: runtime.streamId,
      seq: snapshotSeq,
      header: {
        sessionCount: 0,
        waitingCount: 0,
        needsYouCount: 0,
        yourMoveCount: 0,
        longestWaitSince: null,
        workingCount: 0,
        longestTurnSince: null,
        lastKnownCount: 0,
        unobservedCount: 0,
        machinesTotal: 0,
        machinesMissing: 0,
        missingMachineIds: [],
      },
      attention: [],
      sessions: [],
      machines: [],
      coverage: [],
    };
  }

  const machineRows = await db
    .select()
    .from(machines)
    .where(inArray(machines.id, approvedMachineIds))
    .orderBy(asc(machines.createdAt), asc(machines.alias), asc(machines.id));

  const machineById = new Map<string, (typeof machineRows)[number]>();
  const machineOrder = new Map<string, number>();
  machineRows.forEach((m, idx) => {
    machineById.set(m.id, m);
    machineOrder.set(m.id, idx);
  });

  const machineDtos: Machine[] = machineRows.map((m) => ({
    machineId: m.id,
    name: m.alias,
    os: m.os as Os,
    connectivity: m.connectivity as MachineConnectivity,
    lastHeartbeatAt: (m.lastHeartbeatAt ?? m.lastSnapshotAt ?? m.createdAt).getTime(),
    rustdeskId: m.rustdeskId,
  }));

  // 2. Active sessions (not ended, not aged-out idle)
  const sessionRows = await db
    .select()
    .from(agentSessions)
    .where(
      and(
        inArray(agentSessions.machineId, approvedMachineIds),
        isNull(agentSessions.endedAt),
        ne(agentSessions.state, "idle"),
      ),
    );

  // Order sessions: by machine (in machines[] order), then project, then sessionId
  sessionRows.sort((a, b) => {
    const ma = machineOrder.get(a.machineId) ?? Number.MAX_SAFE_INTEGER;
    const mb = machineOrder.get(b.machineId) ?? Number.MAX_SAFE_INTEGER;
    if (ma !== mb) return ma - mb;
    const projCmp = a.project.localeCompare(b.project);
    if (projCmp !== 0) return projCmp;
    return a.id.localeCompare(b.id);
  });

  const sessionById = new Map<string, (typeof sessionRows)[number]>();
  for (const s of sessionRows) {
    sessionById.set(s.id, s);
  }

  const sessionDtos: SessionRow[] = sessionRows.map((s) => {
    const m = machineById.get(s.machineId);
    const isLive = m ? m.connectivity === "online" : false;
    const freshness: Freshness = isLive ? "live" : "last_known";
    const lastReportedAt = isLive
      ? null
      : (m?.lastSnapshotAt ?? m?.lastHeartbeatAt ?? m?.createdAt ?? s.updatedAt).getTime();

    let evidence: Evidence[];
    if (!isLive && lastReportedAt !== null) {
      evidence = buildLastKnownEvidence(s.state, lastReportedAt);
    } else if (s.state === "unknown" && s.evidence.length > 0) {
      evidence = s.evidence;
    } else {
      evidence = buildSessionEvidence({
        lastEventAt: s.lastEventAt,
        subagentsActive: s.subagentsActive,
        runningTool: runtime.getPrimaryRunningTool(s.id),
      });
    }

    const coverage = (s.coverage as SessionCoverage) || "full";
    const activity =
      !isLive || coverage === "none"
        ? null
        : runtime.getActivityBuckets(s.id, serverTime);

    return {
      sessionId: s.id,
      provider: s.provider as Provider,
      project: s.project,
      branch: s.branch,
      machineId: s.machineId,
      state: s.state as SessionState,
      stateSince: s.stateSince.getTime(),
      turnStartedAt: s.turnStartedAt ? s.turnStartedAt.getTime() : null,
      lastEventAt: s.lastEventAt ? s.lastEventAt.getTime() : null,
      freshness,
      lastReportedAt,
      confidence: s.confidence as Confidence,
      evidence,
      subagentsActive: s.subagentsActive,
      facts: s.facts ?? [],
      activity,
      coverage,
      activityLabel: null,
    };
  });

  // 3. Open conditions -> AttentionItem[]
  const openConditions = await db
    .select()
    .from(conditions)
    .where(
      and(
        inArray(conditions.machineId, approvedMachineIds),
        inArray(conditions.status, ["open", "stale"]),
      ),
    );

  // Filter out conditions attached to ended/idle sessions
  const activeConditions = openConditions.filter(
    (c) => c.sessionId === null || sessionById.has(c.sessionId),
  );

  // Order: needs_you before your_move; inside a tier, oldest `since` first; tie-break by id
  activeConditions.sort((a, b) => {
    const ta = TIER_PRIORITY[a.tier as AttentionTier] ?? 99;
    const tb = TIER_PRIORITY[b.tier as AttentionTier] ?? 99;
    if (ta !== tb) return ta - tb;
    const sa = a.since.getTime();
    const sb = b.since.getTime();
    if (sa !== sb) return sa - sb;
    return a.id.localeCompare(b.id);
  });

  // Count open items per session for `alsoOpen` and keep highest-priority item per session
  const openCountBySession = new Map<string, number>();
  for (const c of activeConditions) {
    if (c.sessionId) {
      openCountBySession.set(
        c.sessionId,
        (openCountBySession.get(c.sessionId) ?? 0) + 1,
      );
    }
  }

  const seenSessionIds = new Set<string>();
  const attentionDtos: AttentionItem[] = [];

  for (const c of activeConditions) {
    if (c.sessionId) {
      if (seenSessionIds.has(c.sessionId)) continue;
      seenSessionIds.add(c.sessionId);
    }

    const machine = machineById.get(c.machineId);
    const session = c.sessionId ? sessionById.get(c.sessionId) : undefined;
    const isLive = machine ? machine.connectivity === "online" : false;
    const freshness: Freshness = isLive ? "live" : "last_known";

    // Keep live turn_running / subagents_active evidence fresh on permission items
    let itemEvidence: Evidence[] = c.evidence ?? [];
    if (c.kind === "permission" && session) {
      const liveEv: Evidence[] = [];
      if (session.turnStartedAt) {
        liveEv.push({
          code: "turn_running",
          text: "turn running",
          at: session.turnStartedAt.getTime(),
          atStyle: "duration",
        });
      }
      if (session.subagentsActive > 0) {
        liveEv.push({
          code: "subagents_active",
          text: `${session.subagentsActive} subagent${session.subagentsActive === 1 ? "" : "s"} active`,
          at: null,
          atStyle: "ago",
        });
      }
      itemEvidence = liveEv;
    }

    const totalForSession = c.sessionId
      ? (openCountBySession.get(c.sessionId) ?? 1)
      : 1;

    attentionDtos.push({
      id: c.id,
      tier: c.tier as AttentionTier,
      kind: c.kind as AttentionKind,
      title: c.title,
      detail: c.detail,
      toolName: c.toolName,
      sessionId: c.sessionId ?? `machine:${c.machineId}`,
      project: session?.project ?? machine?.alias ?? "Unknown",
      provider: (session?.provider as Provider | undefined) ?? "claude_code",
      branch: session?.branch ?? null,
      machineId: c.machineId,
      since: c.since.getTime(),
      confidence: c.confidence as Confidence,
      sourceLabel: c.sourceLabel,
      evidence: itemEvidence,
      clearsOn: c.clearsOn,
      status: c.status as AttentionStatus,
      freshness,
      acknowledgedAt: c.acknowledgedAt ? c.acknowledgedAt.getTime() : null,
      alsoOpen: Math.max(0, totalForSession - 1),
    });
  }

  // 4. Coverage gaps (from latest snapshots and recent observer.gap events)
  const coverageDtos: CoverageGap[] = [];
  for (const m of machineRows) {
    const snap = m.latestSnapshot;
    const sinceMs = (m.lastSnapshotAt ?? m.createdAt).getTime();
    if (snap?.coverage) {
      for (const cov of snap.coverage) {
        if (!cov.hooks_installed) {
          coverageDtos.push({
            id: `cg-hooks-${m.id}-${cov.provider}`,
            machineId: m.id,
            provider: cov.provider,
            sessionId: null,
            text: `${providerDisplayName(cov.provider)} hooks not installed`,
            since: sinceMs,
          });
        } else if (cov.inbox_dropped > 0) {
          coverageDtos.push({
            id: `cg-inbox-${m.id}-${cov.provider}`,
            machineId: m.id,
            provider: cov.provider,
            sessionId: null,
            text: `${cov.inbox_dropped} ${providerDisplayName(cov.provider)} events dropped`,
            since: sinceMs,
          });
        }
      }
    }

    const gap = runtime.getObserverGap(m.id, serverTime);
    if (gap && gap.droppedCount > 0) {
      coverageDtos.push({
        id: `cg-gap-${m.id}`,
        machineId: m.id,
        provider: null,
        sessionId: null,
        text: `${gap.droppedCount} events dropped`,
        since: gap.sinceMs,
      });
    }
  }

  // 5. Header counts (all computed server-side per wall-v0-viewmodel §2)
  // Items on non-reporting machines are counted in lastKnownCount, not as waiting.
  const liveAttention = attentionDtos.filter((a) => a.freshness === "live");
  const needsYouCount = liveAttention.filter((a) => a.tier === "needs_you").length;
  const yourMoveCount = liveAttention.filter((a) => a.tier === "your_move").length;
  const waitingCount = liveAttention.length;

  let longestWaitSince: number | null = null;
  for (const a of liveAttention) {
    if (longestWaitSince === null || a.since < longestWaitSince) {
      longestWaitSince = a.since;
    }
  }

  let workingCount = 0;
  let longestTurnSince: number | null = null;
  let lastKnownCount = 0;
  let unobservedCount = 0;

  for (const s of sessionDtos) {
    if (s.freshness === "last_known") {
      lastKnownCount += 1;
      continue;
    }
    if (s.state === "working") {
      workingCount += 1;
      if (
        s.turnStartedAt !== null &&
        (longestTurnSince === null || s.turnStartedAt < longestTurnSince)
      ) {
        longestTurnSince = s.turnStartedAt;
      }
    } else if (s.state === "unknown") {
      unobservedCount += 1;
    }
  }

  const missingMachineIds = machineDtos
    .filter((m) => m.connectivity !== "online")
    .map((m) => m.machineId);

  const header: Header = {
    sessionCount: sessionDtos.length,
    waitingCount,
    needsYouCount,
    yourMoveCount,
    longestWaitSince,
    workingCount,
    longestTurnSince,
    lastKnownCount,
    unobservedCount,
    machinesTotal: machineDtos.length,
    machinesMissing: missingMachineIds.length,
    missingMachineIds,
  };

  return {
    serverTime,
    streamId: runtime.streamId,
    seq: snapshotSeq,
    header,
    attention: attentionDtos,
    sessions: sessionDtos,
    machines: machineDtos,
    coverage: coverageDtos,
  };
}
