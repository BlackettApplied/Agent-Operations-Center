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
  HostApp,
  Machine,
  MachineAttentionItem,
  MachineConnectivity,
  MachineCoverage,
  MachineMetrics,
  Os,
  Provider,
  SessionCoverage,
  SessionRow,
  SessionState,
  TelemetrySnapshot,
  WallSnapshot,
} from "@aoc/protocol";
import { and, asc, eq, gt, inArray, isNull, or, sql as drizzleSql } from "drizzle-orm";
import { db } from "../db";
import {
  agentSessions,
  conditions,
  enrollmentRequests,
  machines,
  observerRegistrations,
  quotaEpisodes,
} from "../db/schema";
import {
  backgroundSummary,
  buildSessionEvidence,
  FINISHED_LINGER_MS,
  isBackgroundBusy,
} from "../projection/engine";
import { PROVIDER_LABEL } from "../providers";
import { runtime } from "../state/runtime";
import { wallQuotas } from "../quota/store";
import { quotaEnabled } from "../quota/config";
import { machineAccounts, recentSwitches } from "../quota/accounts";
import { quotaAlerts } from "../quota/episodes";
import { exchangeWallFields } from "../exchange/service";
import { recentMessages } from "../messages/store";
import { workspaceNamesOf, workspaceOf } from "../workspaces";
import { buildTree, missingParents, nestAgents, workingSince } from "./agents";

const TIER_PRIORITY: Record<AttentionTier, number> = {
  needs_you: 0,
  your_move: 1,
};

const VALID_HOST_APPS = new Set<HostApp>(["cli", "vscode", "desktop", "unknown"]);

function normalizeHostApp(raw: string | null | undefined): HostApp {
  if (raw && VALID_HOST_APPS.has(raw as HostApp)) {
    return raw as HostApp;
  }
  return "unknown";
}

function stateDisplayName(state: string): string {
  switch (state) {
    case "working":
      return "Working";
    case "needs_you":
      return "Needs you";
    case "your_move":
      return "Your move";
    case "idle":
      return "Idle";
    case "finished":
      return "Finished";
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

/** Optional observer percentages: whole 0-100, or null when absent or not a number. */
function pctOrNull(v: number | undefined): number | null {
  return typeof v === "number" && Number.isFinite(v) ? Math.min(100, Math.max(0, Math.round(v))) : null;
}

function mbOrNull(v: number | undefined): number | null {
  return typeof v === "number" && Number.isFinite(v) ? Math.max(0, Math.round(v)) : null;
}

function projectMachineMetrics(
  snap: TelemetrySnapshot | null,
  fallbackAtMs: number,
  serverTime: number,
): MachineMetrics | null {
  if (!snap?.metrics) return null;
  const m = snap.metrics;
  const parsedAt = Date.parse(snap.taken_at);
  const at = Number.isNaN(parsedAt)
    ? fallbackAtMs
    : Math.min(parsedAt, serverTime);
  const cpuPct = Number.isFinite(m.cpu_pct)
    ? Math.min(100, Math.max(0, Math.round(m.cpu_pct)))
    : 0;
  return {
    cpuPct,
    memUsedMb: Number.isFinite(m.mem_used_mb)
      ? Math.max(0, Math.round(m.mem_used_mb))
      : 0,
    memTotalMb: Number.isFinite(m.mem_total_mb)
      ? Math.max(0, Math.round(m.mem_total_mb))
      : 0,
    diskFreeMb: Number.isFinite(m.disk_free_mb)
      ? Math.max(0, Math.round(m.disk_free_mb))
      : 0,
    coreMaxPct: pctOrNull(m.core_max_pct),
    swapUsedMb: mbOrNull(m.swap_used_mb),
    swapTotalMb: mbOrNull(m.swap_total_mb),
    gpuPct: pctOrNull(m.gpu_pct),
    vramUsedMb: mbOrNull(m.vram_used_mb),
    vramTotalMb: mbOrNull(m.vram_total_mb),
    gpuName: typeof m.gpu_name === "string" && m.gpu_name.trim() ? m.gpu_name.trim().slice(0, 80) : null,
    at,
  };
}

function projectMachineCoverage(
  snap: TelemetrySnapshot | null,
  serverTime: number,
): MachineCoverage[] {
  if (!snap?.coverage) return [];
  return snap.coverage.map((cov) => {
    let lastEventAt: number | null = null;
    if (cov.last_event_at) {
      const parsed = Date.parse(cov.last_event_at);
      if (!Number.isNaN(parsed)) {
        lastEventAt = Math.min(parsed, serverTime);
      }
    }
    return {
      provider: cov.provider,
      hooksInstalled: Boolean(cov.hooks_installed),
      lastEventAt,
      inboxDropped: Number.isFinite(cov.inbox_dropped)
        ? Math.max(0, Math.trunc(cov.inbox_dropped))
        : 0,
      // Older observers do not report it.
      spoolBacklog: Number.isFinite(cov.spool_backlog)
        ? Math.max(0, Math.trunc(cov.spool_backlog))
        : 0,
    };
  });
}

/**
 * Builds a complete, server-ordered `WallSnapshot` (`plans/design/wall-v0-viewmodel.md`)
 * from a single `REPEATABLE READ READ ONLY` database transaction so machines, sessions,
 * conditions, and pending-enrollment counts always reflect one consistent snapshot.
 * The server owns all ordering and counts; the dashboard only renders.
 */
export async function buildWallSnapshot(seq?: number): Promise<WallSnapshot> {
  const serverNow = new Date();
  const serverTime = serverNow.getTime();
  const snapshotSeq = seq ?? runtime.currentSeq();
  const finishedCutoff = new Date(serverTime - FINISHED_LINGER_MS);

  const {
    pendingEnrollmentCount,
    machineRows,
    collectors,
    sessionRows, goneParents,
    openConditions,
    quotas, episodes, history, messages, names,
  } = await db.transaction(
    async (tx) => {
      const pendingCountRows = await tx
        .select({ count: drizzleSql<number>`count(*)::int` })
        .from(enrollmentRequests)
        .where(
          and(
            eq(enrollmentRequests.status, "pending"),
            gt(enrollmentRequests.expiresAt, serverNow),
          ),
        );
      const pendingCount = pendingCountRows[0]?.count ?? 0;

      const approvedRegs = await tx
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

      const quotas = await wallQuotas(tx);
      const episodes = quotaEnabled() ? await tx.select({
        provider: quotaEpisodes.provider, state: quotaEpisodes.state,
      }).from(quotaEpisodes).orderBy(asc(quotaEpisodes.provider)) : [];
      if (approvedMachineIds.length === 0) {
        return {
          quotas, episodes, history: [],
          pendingEnrollmentCount: pendingCount,
          collectors: [],
          machineRows: [] as (typeof machines.$inferSelect)[],
          sessionRows: [] as (typeof agentSessions.$inferSelect)[],
          openConditions: [] as (typeof conditions.$inferSelect)[],
          messages: [],
          names: new Map<string, string>(),
        };
      }

      const mRows = await tx
        .select()
        .from(machines)
        .where(inArray(machines.id, approvedMachineIds))
        .orderBy(asc(machines.createdAt), asc(machines.alias), asc(machines.id));

      const machineRows = mRows.filter((m) => m.role !== "collector");
      const machineIds = machineRows.map((m) => m.id);
      const collectors = mRows.filter((m) => m.role === "collector").map((m) => ({
        machineId: m.id,
        name: m.alias,
        connectivity: m.connectivity as MachineConnectivity,
        lastHeartbeatAt: m.lastHeartbeatAt?.getTime() ?? null,
        observerVersion: m.observerVersion,
      }));

      // Active sessions (endedAt IS NULL) PLUS recently ended headless runs (`finished` for 10 min)
      const sRows = await tx
        .select()
        .from(agentSessions)
        .where(
          and(
            inArray(agentSessions.machineId, machineIds),
            or(
              isNull(agentSessions.endedAt),
              and(
                eq(agentSessions.attended, false),
                eq(agentSessions.state, "finished"),
                gt(agentSessions.endedAt, finishedCutoff),
              ),
            ),
          ),
        );

      // Parents that already left the wall still link their runs to the lead above them.
      const goneParents: typeof sRows = [];
      for (let depth = 0; depth < 5; depth += 1) {
        const ids = missingParents([...sRows, ...goneParents]);
        const found = ids.length === 0 ? [] : await tx.select().from(agentSessions).where(and(
          inArray(agentSessions.machineId, machineIds), inArray(agentSessions.providerSessionId, ids),
        ));
        const known = new Set([...sRows, ...goneParents].map((s) => s.id));
        const added = found.filter((s) => !known.has(s.id));
        if (added.length === 0) break;
        goneParents.push(...added);
      }

      const cRows = await tx
        .select()
        .from(conditions)
        .where(
          and(
            inArray(conditions.machineId, machineIds),
            inArray(conditions.status, ["open", "stale"]),
          ),
        );

      return {
        pendingEnrollmentCount: pendingCount,
        quotas, episodes,
        history: machineRows.some(m => m.latestSnapshot?.account_status) ? await recentSwitches(tx) : [],
        machineRows,
        collectors,
        sessionRows: sRows, goneParents,
        openConditions: cRows,
        messages: await recentMessages(tx, serverNow),
        names: await workspaceNamesOf(tx),
      };
    },
    { isolationLevel: "repeatable read", accessMode: "read only" },
  );

  if (machineRows.length === 0) {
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
        idleCount: 0,
        coverageObserved: 0,
        coverageTotal: 0,
        pendingEnrollmentCount,
      },
      attention: [],
      sessions: [],
      machines: [],
      collectors,
      coverage: [],
      machineAttention: [],
      quotas, quotaAlerts: quotaAlerts(episodes, quotas, []),
      ...exchangeWallFields(serverTime),
    };
  }

  const machineById = new Map<string, (typeof machineRows)[number]>();
  const machineOrder = new Map<string, number>();
  machineRows.forEach((m, idx) => {
    machineById.set(m.id, m);
    machineOrder.set(m.id, idx);
  });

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
  // Agent-spawned runs (a `codex exec` worker under a Claude lead, ...) are listed inside their
  // lead's row while the lead is live, and left out of every count: its background label already
  // counts them (M2).
  const parents = nestAgents(sessionRows, goneParents);

  const sessionCountByMachine = new Map<string, number>();
  for (const s of sessionRows) {
    sessionById.set(s.id, s);
    if (parents.has(s.id)) continue;
    // Finished headless rows are excluded from every count (protocol-v0 §10)
    if (s.endedAt === null && s.state !== "finished") {
      sessionCountByMachine.set(
        s.machineId,
        (sessionCountByMachine.get(s.machineId) ?? 0) + 1,
      );
    }
  }

  const reportedRustdeskId = (snap: { rustdesk_id?: unknown } | null): string | null => {
    const id = snap?.rustdesk_id;
    return typeof id === "string" && /^\d{6,16}$/.test(id) ? id : null;
  };

  const machineDtos: Machine[] = machineRows.map((m) => {
    const snap = m.latestSnapshot ?? null;
    const lastHeartbeatAt = (
      m.lastHeartbeatAt ??
      m.lastSnapshotAt ??
      m.createdAt
    ).getTime();
    return {
      machineId: m.id,
      name: m.alias,
      os: m.os as Os,
      connectivity: m.connectivity as MachineConnectivity,
      offlineSilenced: m.offlineSilenced,
      lastHeartbeatAt,
      // The owner's entry wins; else the ID the machine's own RustDesk reported.
      rustdeskId: m.rustdeskId ?? reportedRustdeskId(snap),
      sessionCount: sessionCountByMachine.get(m.id) ?? 0,
      metrics: projectMachineMetrics(snap, lastHeartbeatAt, serverTime),
      coverage: projectMachineCoverage(snap, serverTime).filter(c => c.provider !== "grok" ||
        c.hooksInstalled || c.lastEventAt !== null || c.inboxDropped > 0 || c.spoolBacklog > 0 ||
        sessionRows.some(s => s.machineId === m.id && s.provider === c.provider) ||
        quotas.some(q => q.provider === c.provider && q.machineIds.includes(m.id))),
      accounts: machineAccounts(m.id, snap, quotas, history),
      observerVersion: m.observerVersion ?? snap?.heartbeat?.observer_version ?? null,
    };
  });

  const allSessionDtos: SessionRow[] = sessionRows.map((s) => {
    const m = machineById.get(s.machineId);
    const isFinished = s.state === "finished" && s.endedAt !== null;
    const isLive = m ? m.connectivity === "online" : false;
    const freshness: Freshness = isFinished ? "live" : isLive ? "live" : "last_known";
    const lastReportedAt =
      isFinished || isLive
        ? null
        : (
            m?.lastSnapshotAt ??
            m?.lastHeartbeatAt ??
            m?.createdAt ??
            s.updatedAt
          ).getTime();

    let evidence: Evidence[];
    if (!isFinished && !isLive && lastReportedAt !== null) {
      evidence = buildLastKnownEvidence(s.state, lastReportedAt);
    } else if (s.state === "unknown" && s.evidence.length > 0) {
      evidence = s.evidence;
    } else {
      evidence = buildSessionEvidence({
        lastEventAt: s.lastEventAt,
        subagentsActive: isFinished ? 0 : s.subagentsActive,
        runningTool: isFinished ? null : runtime.getPrimaryRunningTool(s.id),
        background: isFinished ? null : s.background,
        turnActive: s.turnStartedAt !== null,
      });
    }

    const coverage = (s.coverage as SessionCoverage) || "full";
    const activity =
      isFinished || !isLive || coverage === "none"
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
      subagentsActive: isFinished ? 0 : s.subagentsActive,
      facts: s.facts ?? [],
      activity,
      coverage,
      activityLabel: isFinished
        ? null
        : (backgroundSummary(s.background, s.turnStartedAt !== null)?.text ?? null),
      attended: s.attended,
      hostApp: normalizeHostApp(s.hostApp),
      endedAt: isFinished && s.endedAt ? s.endedAt.getTime() : null,
      topic: s.title ?? s.firstPrompt ?? null,
      lastPrompt: s.lastPrompt ?? null,
      lastMessage: s.lastMessage ?? null,
      lastMessageAt: s.lastMessage && s.lastMessageAt ? s.lastMessageAt.getTime() : null,
      org: s.org ?? undefined,
      workspace: workspaceOf(names, s.project, s.org) ?? undefined,
      label: s.labelProject && s.labelTask ? { project: s.labelProject, task: s.labelTask } : undefined,
      stuckCheckIns: s.state === "finished" ? undefined : s.stuckCheckIns ?? undefined,
    };
  });
  const sessionDtos = buildTree(
    allSessionDtos, parents, new Map(sessionRows.map((s) => [s.id, s.createdAt.getTime()])),
  );

  // 3. Separate session-scoped conditions (`attention[]`) from machine-scoped signals (`machineAttention[]`)
  const leadsAtWork = new Set(
    sessionDtos.filter((s) => s.agents && workingSince(s) !== null).map((s) => s.sessionId),
  );
  const sessionConditions = openConditions.filter((c) => {
    if (c.sessionId === null) return false;
    const sess = sessionById.get(c.sessionId);
    if (sess === undefined || sess.endedAt !== null || sess.state === "finished") return false;
    // A folded child's Your move is its lead's business; Needs you still shows.
    if (c.tier === "your_move" && parents.has(sess.id)) return false;
    // A lead whose turn ended but whose agents/subagents still run is busy, not waiting (M2).
    if (c.tier === "your_move" && sess.turnStartedAt === null &&
        (isBackgroundBusy(sess.background) || leadsAtWork.has(sess.id))) {
      return false;
    }
    return true;
  });
  const machineConditions = openConditions.filter(
    (c) => c.sessionId === null && machineById.has(c.machineId),
  );

  // Order session attention: needs_you before your_move; inside a tier, oldest `since` first; tie-break by id.
  sessionConditions.sort((a, b) => {
    const ta = TIER_PRIORITY[a.tier as AttentionTier] ?? 99;
    const tb = TIER_PRIORITY[b.tier as AttentionTier] ?? 99;
    if (ta !== tb) return ta - tb;
    const sa = a.since.getTime();
    const sb = b.since.getTime();
    if (sa !== sb) return sa - sb;
    return a.id.localeCompare(b.id);
  });

  const openCountBySession = new Map<string, number>();
  for (const c of sessionConditions) {
    if (c.sessionId) {
      openCountBySession.set(
        c.sessionId,
        (openCountBySession.get(c.sessionId) ?? 0) + 1,
      );
    }
  }

  const attentionDtos: AttentionItem[] = [];
  for (const c of sessionConditions) {
    const sessionId = c.sessionId!;
    const machine = machineById.get(c.machineId);
    const session = sessionById.get(sessionId)!;
    const isLive = machine ? machine.connectivity === "online" : false;
    const freshness: Freshness = isLive ? "live" : "last_known";

    // Keep live turn_running / subagents_active evidence fresh on permission items
    let itemEvidence: Evidence[] = c.evidence ?? [];
    if (c.kind === "permission") {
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

    const totalForSession = openCountBySession.get(sessionId) ?? 1;

    attentionDtos.push({
      id: c.id,
      tier: c.tier as AttentionTier,
      kind: c.kind as AttentionKind,
      title: c.title,
      detail: c.detail,
      toolName: c.toolName,
      sessionId,
      project: session.project,
      provider: session.provider as Provider,
      branch: session.branch,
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

  // Machine-scoped attention (oldest first; never invents a session or provider)
  machineConditions.sort((a, b) => {
    const sa = a.since.getTime();
    const sb = b.since.getTime();
    if (sa !== sb) return sa - sb;
    return a.id.localeCompare(b.id);
  });

  const machineAttentionDtos: MachineAttentionItem[] = machineConditions.map((c) => {
    const machine = machineById.get(c.machineId);
    const isLive = machine ? machine.connectivity === "online" : false;
    const freshness: Freshness = isLive ? "live" : "last_known";
    return {
      id: c.id,
      machineId: c.machineId,
      kind: c.kind as AttentionKind,
      title: c.title,
      detail: c.detail,
      since: c.since.getTime(),
      confidence: c.confidence as Confidence,
      sourceLabel: c.sourceLabel,
      clearsOn: c.clearsOn,
      status: c.status as AttentionStatus,
      freshness,
    };
  });

  // 4. Coverage gaps (from latest snapshots and recent observer.gap events)
  const coverageDtos: CoverageGap[] = [];
  for (const m of machineDtos) {
    const machine = machineById.get(m.machineId)!;
    const sinceMs = (machine.lastSnapshotAt ?? machine.createdAt).getTime();
    for (const cov of m.coverage) {
      if (!cov.hooksInstalled) {
        coverageDtos.push({
          id: `cg-hooks-${m.machineId}-${cov.provider}`,
          machineId: m.machineId,
          provider: cov.provider,
          sessionId: null,
          text: `${PROVIDER_LABEL[cov.provider]} hooks not installed`,
          since: sinceMs,
        });
      } else if (cov.inboxDropped > 0) {
        coverageDtos.push({
          id: `cg-inbox-${m.machineId}-${cov.provider}`,
          machineId: m.machineId,
          provider: cov.provider,
          sessionId: null,
          text: `${cov.inboxDropped} ${PROVIDER_LABEL[cov.provider]} events dropped`,
          since: sinceMs,
        });
      }
    }

    const gap = runtime.getObserverGap(m.machineId, serverTime);
    if (gap && gap.droppedCount > 0) {
      coverageDtos.push({
        id: `cg-gap-${m.machineId}`,
        machineId: m.machineId,
        provider: null,
        sessionId: null,
        text: `${gap.droppedCount} events dropped`,
        since: gap.sinceMs,
      });
    }
  }

  // 5. Header counts (all computed server-side per wall-v0-viewmodel §2, M1 lead ruling, and §10)
  // Finished headless rows are excluded from every count.
  const liveSessionTier = new Map<string, AttentionTier>();
  let longestWaitSince: number | null = null;

  for (const a of attentionDtos) {
    if (a.freshness !== "live") continue;
    if (!liveSessionTier.has(a.sessionId)) {
      liveSessionTier.set(a.sessionId, a.tier);
    }
    if (longestWaitSince === null || a.since < longestWaitSince) {
      longestWaitSince = a.since;
    }
  }

  let needsYouCount = 0;
  let yourMoveCount = 0;
  for (const tier of liveSessionTier.values()) {
    if (tier === "needs_you") needsYouCount += 1;
    else yourMoveCount += 1;
  }
  const waitingCount = needsYouCount + yourMoveCount;

  const activeSessionDtos = sessionDtos.filter((s) => s.state !== "finished");

  let workingCount = 0;
  let longestTurnSince: number | null = null;
  let lastKnownCount = 0;
  let unobservedCount = 0;
  let idleCount = 0;
  let coverageObserved = 0;

  for (const s of activeSessionDtos) {
    if (s.coverage === "full" && s.state !== "unknown") {
      coverageObserved += 1;
    }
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
    } else if (s.state === "idle") {
      idleCount += 1;
    } else if (s.state === "unknown") {
      unobservedCount += 1;
    }
  }

  const missingMachineIds = machineDtos
    .filter((m) => m.connectivity !== "online" && !m.offlineSilenced)
    .map((m) => m.machineId);

  const header: Header = {
    sessionCount: activeSessionDtos.length,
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
    idleCount,
    coverageObserved,
    coverageTotal: activeSessionDtos.length,
    pendingEnrollmentCount,
  };

  return {
    serverTime,
    streamId: runtime.streamId,
    seq: snapshotSeq,
    header,
    attention: attentionDtos,
    sessions: sessionDtos,
    machines: machineDtos,
    collectors,
    coverage: coverageDtos,
    machineAttention: machineAttentionDtos,
    quotas, quotaAlerts: quotaAlerts(episodes, quotas, machineDtos),
    messages,
    // M6.5: open Exchange consultations from server memory; no keys at all when Exchange is off.
    ...exchangeWallFields(serverTime),
  };
}
