import type {
  AttentionKind,
  EventEnvelope,
  Evidence,
  MachineConnectivity,
  SignalKind,
  TelemetrySnapshot,
} from "@aoc/protocol";
import { and, eq, inArray, isNull, sql as drizzleSql } from "drizzle-orm";
import { db } from "../db";
import {
  agentSessions,
  conditions,
  machines,
  observerRegistrations,
} from "../db/schema";
import { expirePendingEnrollments } from "../enrollment/service";
import { type RunningToolInfo, runtime } from "../state/runtime";

export type DbTx = Parameters<Parameters<typeof db.transaction>[0]>[0];

export const STALE_THRESHOLD_MS = 30_000;
export const UNREACHABLE_THRESHOLD_MS = 60_000;
export const YOUR_MOVE_IDLE_MS = Number(
  process.env.AOC_YOUR_MOVE_IDLE_MS ?? 8 * 60 * 60 * 1000,
);

const SIGNAL_KINDS: SignalKind[] = ["playtest", "review", "auth", "input"];

const SIGNAL_TITLES: Record<SignalKind, string> = {
  playtest: "Playtest requested",
  review: "Review requested",
  auth: "Auth required",
  input: "Input needed",
};

const SIGNAL_CLEARS_ON = "clears on your next prompt or `--clear`";

/**
 * Scratch state accumulated inside a DB transaction and committed to the
 * process-level runtime only after the transaction succeeds.
 */
export interface BatchRuntimeScratch {
  activityEvents: Array<{ sessionId: string; eventTimeMs: number }>;
  subagents: Map<string, Set<string>>;
  runningTools: Map<string, Map<string, RunningToolInfo>>;
  observerGaps: Array<{
    machineId: string;
    droppedCount: number;
    reason: "inbox_busy" | "outbox_full" | "reset";
    sinceMs: number;
    recordedAtMs: number;
  }>;
}

const TURN_SCOPED_EVENTS = new Set<string>([
  "tool.started",
  "tool.completed",
  "tool.failed",
  "tool.batch_completed",
  "permission.requested",
]);

export function createBatchRuntimeScratch(): BatchRuntimeScratch {
  return {
    activityEvents: [],
    subagents: new Map(),
    runningTools: new Map(),
    observerGaps: [],
  };
}

export function commitBatchRuntimeScratch(scratch: BatchRuntimeScratch): void {
  for (const item of scratch.activityEvents) {
    runtime.recordActivity(item.sessionId, item.eventTimeMs);
  }
  for (const [sessionId, set] of scratch.subagents) {
    runtime.setSubagentSet(sessionId, set);
  }
  for (const [sessionId, tools] of scratch.runningTools) {
    runtime.setRunningTools(sessionId, tools);
  }
  for (const gap of scratch.observerGaps) {
    runtime.recordObserverGap(gap.machineId, {
      droppedCount: gap.droppedCount,
      reason: gap.reason,
      sinceMs: gap.sinceMs,
      recordedAtMs: gap.recordedAtMs,
    });
  }
}

function getScratchSubagents(
  scratch: BatchRuntimeScratch,
  sessionId: string,
): Set<string> {
  let set = scratch.subagents.get(sessionId);
  if (!set) {
    set = runtime.getSubagentSetCopy(sessionId);
    scratch.subagents.set(sessionId, set);
  }
  return set;
}

function getScratchTools(
  scratch: BatchRuntimeScratch,
  sessionId: string,
): Map<string, RunningToolInfo> {
  let map = scratch.runningTools.get(sessionId);
  if (!map) {
    map = runtime.getRunningToolsCopy(sessionId);
    scratch.runningTools.set(sessionId, map);
  }
  return map;
}

function getPrimaryToolFromMap(
  tools: Map<string, RunningToolInfo>,
): RunningToolInfo | null {
  let oldest: RunningToolInfo | null = null;
  for (const info of tools.values()) {
    if (!oldest || info.startedAtMs < oldest.startedAtMs) {
      oldest = info;
    }
  }
  return oldest;
}

/**
 * Non-regression high-water check (`protocol-v0.md` §5):
 * Within the same stream_id, strictly increasing seq wins.
 * Across a stream reset (different stream_id), newer occurred_at wins.
 */
export function isNewerStreamSeq(
  evStreamId: string,
  evSeq: number,
  evTime: Date,
  hwStreamId: string | null | undefined,
  hwSeq: number | null | undefined,
  hwTime: Date | null | undefined,
): boolean {
  if (!hwStreamId || hwSeq === null || hwSeq === undefined) return true;
  if (evStreamId === hwStreamId) {
    return evSeq > hwSeq;
  }
  if (!hwTime) return true;
  return evTime.getTime() >= hwTime.getTime();
}

export function formatDurationShort(ms: number): string {
  const secs = Math.max(1, Math.floor(ms / 1000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m`;
  const hrs = Math.floor(mins / 60);
  const remMins = mins % 60;
  return remMins > 0 ? `${hrs}h ${String(remMins).padStart(2, "0")}m` : `${hrs}h`;
}

export function buildSessionEvidence(params: {
  lastEventAt: Date | null;
  subagentsActive: number;
  runningTool: RunningToolInfo | null;
}): Evidence[] {
  const list: Evidence[] = [];
  if (params.lastEventAt) {
    list.push({
      code: "last_agent_event",
      text: "Last agent event",
      at: params.lastEventAt.getTime(),
      atStyle: "ago",
    });
  }
  if (params.runningTool) {
    list.push({
      code: "tool_running",
      text: `${params.runningTool.toolLabel} running`,
      at: params.runningTool.startedAtMs,
      atStyle: "duration",
    });
  }
  if (params.subagentsActive > 0) {
    list.push({
      code: "subagents_active",
      text: `${params.subagentsActive} subagent${params.subagentsActive === 1 ? "" : "s"} active`,
      at: null,
      atStyle: "ago",
    });
  }
  return list;
}

function buildPermissionEvidence(params: {
  turnStartedAt: Date | null;
  subagentsActive: number;
}): Evidence[] {
  const list: Evidence[] = [];
  if (params.turnStartedAt) {
    list.push({
      code: "turn_running",
      text: "turn running",
      at: params.turnStartedAt.getTime(),
      atStyle: "duration",
    });
  }
  if (params.subagentsActive > 0) {
    list.push({
      code: "subagents_active",
      text: `${params.subagentsActive} subagent${params.subagentsActive === 1 ? "" : "s"} active`,
      at: null,
      atStyle: "ago",
    });
  }
  return list;
}

function clampEventTime(occurredAtIso: string, serverNow: Date): Date {
  const parsed = new Date(occurredAtIso);
  if (Number.isNaN(parsed.getTime())) return serverNow;
  return parsed.getTime() > serverNow.getTime() ? serverNow : parsed;
}

type AgentSessionRow = typeof agentSessions.$inferSelect;
type ConditionRow = typeof conditions.$inferSelect;

async function ensureSession(
  tx: DbTx,
  machineId: string,
  provider: string,
  providerSessionId: string,
  eventTime: Date,
  streamId: string,
  seq: number,
  serverNow: Date,
  defaults?: { project?: string; branch?: string | null; hostApp?: string },
): Promise<AgentSessionRow> {
  const existingRows = await tx
    .select()
    .from(agentSessions)
    .where(
      and(
        eq(agentSessions.machineId, machineId),
        eq(agentSessions.provider, provider),
        eq(agentSessions.providerSessionId, providerSessionId),
      ),
    )
    .limit(1);

  if (existingRows[0]) {
    return existingRows[0];
  }

  const [created] = await tx
    .insert(agentSessions)
    .values({
      machineId,
      provider,
      providerSessionId,
      project: defaults?.project ?? providerSessionId,
      branch: defaults?.branch ?? null,
      hostApp: defaults?.hostApp ?? "unknown",
      state: "idle",
      stateSince: eventTime,
      lastEventAt: eventTime,
      confidence: "confirmed",
      subagentsActive: 0,
      coverage: "full",
      evidence: buildSessionEvidence({
        lastEventAt: eventTime,
        subagentsActive: 0,
        runningTool: null,
      }),
      facts: [],
      lastStreamId: streamId,
      lastSeq: seq,
      updatedAt: serverNow,
    })
    .returning();

  return created!;
}

async function resolveConditionIfNewer(
  tx: DbTx,
  cond: ConditionRow,
  ev: EventEnvelope,
  eventTime: Date,
  outcome: string,
  serverNow: Date,
): Promise<boolean> {
  if (cond.status !== "open" && cond.status !== "stale") return false;
  if (
    !isNewerStreamSeq(
      ev.stream_id,
      ev.seq,
      eventTime,
      cond.highWaterStreamId,
      cond.highWaterSeq,
      cond.resolvedAt ?? cond.since,
    )
  ) {
    return false;
  }

  await tx
    .update(conditions)
    .set({
      status: "resolved",
      resolvedAt: eventTime,
      resolvedByEventId: ev.event_id,
      resolutionOutcome: outcome,
      highWaterStreamId: ev.stream_id,
      highWaterSeq: ev.seq,
      updatedAt: serverNow,
    })
    .where(eq(conditions.id, cond.id));
  return true;
}

async function upsertConditionNonRegressing(
  tx: DbTx,
  params: {
    machineId: string;
    sessionId: string | null;
    dedupeKey: string;
    kind: AttentionKind;
    tier: "needs_you" | "your_move";
    title: string;
    detail: string | null;
    toolName: string | null;
    sourceLabel: string;
    clearsOn: string | null;
    evidence: Evidence[];
    since: Date;
    streamId: string;
    seq: number;
    serverNow: Date;
  },
): Promise<void> {
  const [existing] = await tx
    .select()
    .from(conditions)
    .where(
      and(
        eq(conditions.machineId, params.machineId),
        eq(conditions.dedupeKey, params.dedupeKey),
      ),
    )
    .limit(1);

  if (!existing) {
    await tx.insert(conditions).values({
      machineId: params.machineId,
      sessionId: params.sessionId,
      dedupeKey: params.dedupeKey,
      kind: params.kind,
      tier: params.tier,
      status: "open",
      title: params.title,
      detail: params.detail,
      toolName: params.toolName,
      confidence: "confirmed",
      sourceLabel: params.sourceLabel,
      clearsOn: params.clearsOn,
      evidence: params.evidence,
      since: params.since,
      highWaterStreamId: params.streamId,
      highWaterSeq: params.seq,
      updatedAt: params.serverNow,
    });
    return;
  }

  // Non-regression: never reopen or mutate if event is older than high-water
  if (
    !isNewerStreamSeq(
      params.streamId,
      params.seq,
      params.since,
      existing.highWaterStreamId,
      existing.highWaterSeq,
      existing.resolvedAt ?? existing.updatedAt,
    )
  ) {
    return;
  }

  // Already open: keep original `since` so wait age doesn't reset
  const nextSince = existing.status === "open" ? existing.since : params.since;

  await tx
    .update(conditions)
    .set({
      sessionId: params.sessionId,
      kind: params.kind,
      tier: params.tier,
      status: "open",
      title: params.title,
      detail: params.detail,
      toolName: params.toolName,
      confidence: "confirmed",
      sourceLabel: params.sourceLabel,
      clearsOn: params.clearsOn,
      evidence: params.evidence,
      since: nextSince,
      resolvedAt: null,
      resolvedByEventId: null,
      resolutionOutcome: null,
      highWaterStreamId: params.streamId,
      highWaterSeq: params.seq,
      updatedAt: params.serverNow,
    })
    .where(eq(conditions.id, existing.id));
}

async function recomputeSessionState(
  tx: DbTx,
  session: AgentSessionRow,
  scratch: BatchRuntimeScratch,
  serverNow: Date,
  options?: {
    ended?: boolean;
    endedAt?: Date | null;
    turnId?: string | null;
    turnStartedAt?: Date | null;
    lastEventAt?: Date | null;
    subagentsActive?: number;
    project?: string;
    branch?: string | null;
    hostApp?: string;
    streamId?: string;
    seq?: number;
    eventTime?: Date;
  },
): Promise<void> {
  const endedAt =
    options?.ended !== undefined
      ? options.ended
        ? (options.endedAt ?? serverNow)
        : null
      : session.endedAt;
  const turnId = options?.turnId !== undefined ? options.turnId : session.turnId;
  const turnStartedAt =
    options?.turnStartedAt !== undefined
      ? options.turnStartedAt
      : session.turnStartedAt;
  const lastEventAt =
    options?.lastEventAt !== undefined
      ? session.lastEventAt &&
        options.lastEventAt &&
        session.lastEventAt.getTime() > options.lastEventAt.getTime()
        ? session.lastEventAt
        : options.lastEventAt
      : session.lastEventAt;
  const subagentsActive =
    options?.subagentsActive !== undefined
      ? options.subagentsActive
      : session.subagentsActive;

  let nextStreamId = session.lastStreamId;
  let nextSeq = session.lastSeq;
  if (
    options?.streamId &&
    options.seq !== undefined &&
    isNewerStreamSeq(
      options.streamId,
      options.seq,
      options.eventTime ?? serverNow,
      session.lastStreamId,
      session.lastSeq,
      session.lastEventAt ?? session.updatedAt,
    )
  ) {
    nextStreamId = options.streamId;
    nextSeq = options.seq;
  }

  let nextState = session.state;
  let nextStateSince = session.stateSince;

  if (!endedAt) {
    const openConds = await tx
      .select()
      .from(conditions)
      .where(
        and(
          eq(conditions.sessionId, session.id),
          inArray(conditions.status, ["open", "stale"]),
        ),
      );

    const needsYou = openConds.filter((c) => c.tier === "needs_you");
    const yourMove = openConds.filter((c) => c.tier === "your_move");

    if (needsYou.length > 0) {
      nextState = "needs_you";
      nextStateSince = needsYou.reduce(
        (min, c) => (c.since.getTime() < min.getTime() ? c.since : min),
        needsYou[0]!.since,
      );
    } else if (yourMove.length > 0) {
      nextState = "your_move";
      nextStateSince = yourMove.reduce(
        (min, c) => (c.since.getTime() < min.getTime() ? c.since : min),
        yourMove[0]!.since,
      );
    } else if (turnStartedAt) {
      nextState = "working";
      nextStateSince = turnStartedAt;
    } else {
      nextState = "idle";
      nextStateSince =
        session.state === "idle" && !session.endedAt
          ? session.stateSince
          : (options?.eventTime ?? serverNow);
    }
  }

  const toolsMap = getScratchTools(scratch, session.id);
  const runningTool = endedAt ? null : getPrimaryToolFromMap(toolsMap);
  const evidence = buildSessionEvidence({
    lastEventAt,
    subagentsActive,
    runningTool,
  });

  await tx
    .update(agentSessions)
    .set({
      project: options?.project ?? session.project,
      branch: options?.branch !== undefined ? options.branch : session.branch,
      hostApp: options?.hostApp ?? session.hostApp,
      state: nextState,
      stateSince: nextStateSince,
      turnId,
      turnStartedAt,
      lastEventAt,
      endedAt,
      subagentsActive,
      evidence,
      lastStreamId: nextStreamId,
      lastSeq: nextSeq,
      updatedAt: serverNow,
    })
    .where(eq(agentSessions.id, session.id));
}

/**
 * Applies a single validated, non-duplicate EventEnvelope to projection tables
 * inside the caller's PostgreSQL transaction (`protocol-v0.md` §5).
 */
export async function applyEventInTx(
  tx: DbTx,
  machineId: string,
  ev: EventEnvelope,
  serverNow: Date,
  scratch: BatchRuntimeScratch,
): Promise<void> {
  const eventTime = clampEventTime(ev.occurred_at, serverNow);

  // Machine-level events (no session)
  if (ev.type === "observer.started") {
    await tx
      .update(machines)
      .set({
        observerVersion: ev.payload.observer_version,
        os: ev.payload.os,
        arch: ev.payload.arch,
        lastStreamId: ev.stream_id,
        updatedAt: serverNow,
      })
      .where(eq(machines.id, machineId));
    return;
  }

  if (ev.type === "observer.gap") {
    const sinceParsed = Date.parse(ev.payload.since);
    scratch.observerGaps.push({
      machineId,
      droppedCount: ev.payload.dropped_count,
      reason: ev.payload.reason,
      sinceMs: Number.isNaN(sinceParsed) ? eventTime.getTime() : sinceParsed,
      recordedAtMs: serverNow.getTime(),
    });
    return;
  }

  // Machine-scoped signal (`session: null` per protocol-v0 §6)
  if (!ev.session) {
    if (ev.type === "signal.raised") {
      const dedupeKey = `signal:machine:${ev.payload.signal_id}`;
      await upsertConditionNonRegressing(tx, {
        machineId,
        sessionId: null,
        dedupeKey,
        kind: ev.payload.kind,
        tier: "needs_you",
        title: SIGNAL_TITLES[ev.payload.kind] ?? "Signal raised",
        detail: ev.payload.message ? ev.payload.message.slice(0, 240) : null,
        toolName: null,
        sourceLabel: "aoc signal",
        clearsOn: SIGNAL_CLEARS_ON,
        evidence: [],
        since: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        serverNow,
      });
    } else if (ev.type === "signal.cleared") {
      const openSignals = await tx
        .select()
        .from(conditions)
        .where(
          and(
            eq(conditions.machineId, machineId),
            isNull(conditions.sessionId),
            inArray(conditions.kind, SIGNAL_KINDS),
            inArray(conditions.status, ["open", "stale"]),
          ),
        );
      for (const cond of openSignals) {
        await resolveConditionIfNewer(
          tx,
          cond,
          ev,
          eventTime,
          "signal_cleared",
          serverNow,
        );
      }
    }
    return;
  }

  // Session-scoped events
  const session = await ensureSession(
    tx,
    machineId,
    ev.session.provider,
    ev.session.id,
    eventTime,
    ev.stream_id,
    ev.seq,
    serverNow,
    ev.type === "session.started"
      ? {
          project: ev.payload.project,
          branch: ev.payload.branch,
          hostApp: ev.payload.host_app,
        }
      : undefined,
  );

  // Record 30s activity bucket for every session-scoped agent event
  scratch.activityEvents.push({
    sessionId: session.id,
    eventTimeMs: eventTime.getTime(),
  });

  // If session was already ended at a newer high-water (stream_id, seq), ignore stale replays
  if (
    session.endedAt &&
    !isNewerStreamSeq(
      ev.stream_id,
      ev.seq,
      eventTime,
      session.lastStreamId,
      session.lastSeq,
      session.endedAt,
    )
  ) {
    return;
  }

  // Mid-turn adoption: a turn-scoped event for a turn we never saw start (observer
  // came up or hooks were installed mid-turn, or the turn start was lost) opens that
  // turn with the same §5 clears as turn.started. Terminal turn events record their
  // turn id, so late evidence from an already-finished turn never re-adopts it.
  // Subagent events are excluded: their turn ids may be child turns (Codex).
  if (
    TURN_SCOPED_EVENTS.has(ev.type) &&
    ev.turn_id &&
    !session.endedAt &&
    ev.turn_id !== session.turnId
  ) {
    const openConds = await tx
      .select()
      .from(conditions)
      .where(
        and(
          eq(conditions.sessionId, session.id),
          inArray(conditions.status, ["open", "stale"]),
        ),
      );
    for (const cond of openConds) {
      const outcome = cond.kind === "permission" ? "unknown" : "next_turn";
      await resolveConditionIfNewer(tx, cond, ev, eventTime, outcome, serverNow);
    }
    getScratchSubagents(scratch, session.id).clear();
    getScratchTools(scratch, session.id).clear();
    session.turnId = ev.turn_id;
    session.turnStartedAt = eventTime;
    session.subagentsActive = 0;
  }

  switch (ev.type) {
    case "session.started": {
      const wasEndedOrIdle = session.endedAt !== null || session.state === "idle";
      if (wasEndedOrIdle) {
        getScratchSubagents(scratch, session.id).clear();
        getScratchTools(scratch, session.id).clear();
      }
      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        turnId: wasEndedOrIdle ? null : session.turnId,
        turnStartedAt: wasEndedOrIdle ? null : session.turnStartedAt,
        project: ev.payload.project,
        branch: ev.payload.branch,
        hostApp: ev.payload.host_app,
        lastEventAt: eventTime,
        subagentsActive: wasEndedOrIdle ? 0 : session.subagentsActive,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "session.ended": {
      const openConds = await tx
        .select()
        .from(conditions)
        .where(
          and(
            eq(conditions.sessionId, session.id),
            inArray(conditions.status, ["open", "stale"]),
          ),
        );
      for (const cond of openConds) {
        await resolveConditionIfNewer(
          tx,
          cond,
          ev,
          eventTime,
          "session_ended",
          serverNow,
        );
      }

      getScratchSubagents(scratch, session.id).clear();
      getScratchTools(scratch, session.id).clear();

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: true,
        endedAt: eventTime,
        turnStartedAt: null,
        lastEventAt: eventTime,
        subagentsActive: 0,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "turn.started": {
      // Clear open permissions (outcome: unknown), open signals, and open your_move
      const openConds = await tx
        .select()
        .from(conditions)
        .where(
          and(
            eq(conditions.sessionId, session.id),
            inArray(conditions.status, ["open", "stale"]),
          ),
        );
      for (const cond of openConds) {
        const outcome = cond.kind === "permission" ? "unknown" : "next_turn";
        await resolveConditionIfNewer(tx, cond, ev, eventTime, outcome, serverNow);
      }

      getScratchSubagents(scratch, session.id).clear();
      getScratchTools(scratch, session.id).clear();

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        turnId: ev.turn_id,
        turnStartedAt: eventTime,
        lastEventAt: eventTime,
        subagentsActive: 0,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "turn.completed": {
      // Clear open permission conditions with outcome = "unknown" (never "approved")
      // Signals are NOT cleared by turn.completed (only by signal.cleared, next turn.started, or session.ended).
      const openPerms = await tx
        .select()
        .from(conditions)
        .where(
          and(
            eq(conditions.sessionId, session.id),
            eq(conditions.kind, "permission"),
            inArray(conditions.status, ["open", "stale"]),
          ),
        );
      for (const cond of openPerms) {
        await resolveConditionIfNewer(tx, cond, ev, eventTime, "unknown", serverNow);
      }

      // Compute turn_ran evidence before clearing turnStartedAt
      const turnEvidence: Evidence[] = [];
      if (session.turnStartedAt) {
        const durMs = Math.max(
          0,
          eventTime.getTime() - session.turnStartedAt.getTime(),
        );
        turnEvidence.push({
          code: "turn_ran",
          text: `turn ran ${formatDurationShort(durMs)}`,
          at: null,
          atStyle: "ago",
        });
      }

      const turnKey = ev.turn_id ?? session.turnId ?? ev.event_id;
      await upsertConditionNonRegressing(tx, {
        machineId,
        sessionId: session.id,
        dedupeKey: `your_move:${session.id}:${turnKey}`,
        kind: "turn_done",
        tier: "your_move",
        title: "Turn finished",
        detail: null,
        toolName: null,
        sourceLabel: "turn-end hook",
        clearsOn: null,
        evidence: turnEvidence,
        since: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        serverNow,
      });

      getScratchSubagents(scratch, session.id).clear();
      getScratchTools(scratch, session.id).clear();

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        turnId: ev.turn_id ?? session.turnId,
        turnStartedAt: null,
        lastEventAt: eventTime,
        subagentsActive: 0,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "turn.failed":
    case "turn.interrupted": {
      // Clear open permission conditions with outcome = "unknown"
      const openPerms = await tx
        .select()
        .from(conditions)
        .where(
          and(
            eq(conditions.sessionId, session.id),
            eq(conditions.kind, "permission"),
            inArray(conditions.status, ["open", "stale"]),
          ),
        );
      for (const cond of openPerms) {
        await resolveConditionIfNewer(tx, cond, ev, eventTime, "unknown", serverNow);
      }

      getScratchSubagents(scratch, session.id).clear();
      getScratchTools(scratch, session.id).clear();

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        turnId: ev.turn_id ?? session.turnId,
        turnStartedAt: null,
        lastEventAt: eventTime,
        subagentsActive: 0,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "tool.started": {
      const tools = getScratchTools(scratch, session.id);
      tools.set(ev.payload.tool_use_id, {
        toolUseId: ev.payload.tool_use_id,
        toolLabel: ev.payload.tool_label,
        startedAtMs: eventTime.getTime(),
      });

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        lastEventAt: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "tool.completed":
    case "tool.failed": {
      const tools = getScratchTools(scratch, session.id);
      tools.delete(ev.payload.tool_use_id);

      const suffix = `:tid:${ev.payload.tool_use_id}`;
      const openPerms = await tx
        .select()
        .from(conditions)
        .where(
          and(
            eq(conditions.sessionId, session.id),
            eq(conditions.kind, "permission"),
            inArray(conditions.status, ["open", "stale"]),
          ),
        );
      const outcome =
        ev.type === "tool.completed" ? "tool_completed" : "tool_failed";
      for (const cond of openPerms) {
        if (cond.dedupeKey.endsWith(suffix)) {
          await resolveConditionIfNewer(tx, cond, ev, eventTime, outcome, serverNow);
        }
      }

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        lastEventAt: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "tool.batch_completed": {
      const tools = getScratchTools(scratch, session.id);
      const idSet = new Set(ev.payload.tool_use_ids);
      for (const tid of idSet) {
        tools.delete(tid);
      }

      if (idSet.size > 0) {
        const openPerms = await tx
          .select()
          .from(conditions)
          .where(
            and(
              eq(conditions.sessionId, session.id),
              eq(conditions.kind, "permission"),
              inArray(conditions.status, ["open", "stale"]),
            ),
          );
        for (const cond of openPerms) {
          for (const tid of idSet) {
            if (cond.dedupeKey.endsWith(`:tid:${tid}`)) {
              await resolveConditionIfNewer(
                tx,
                cond,
                ev,
                eventTime,
                "tool_batch_completed",
                serverNow,
              );
              break;
            }
          }
        }
      }

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        lastEventAt: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "permission.requested": {
      const turnKey = ev.turn_id ?? session.turnId ?? "_";
      const toolUseId = ev.payload.tool_use_id?.trim() || null;
      const requestId = ev.payload.request_id?.trim() || null;
      const dedupeKey = toolUseId
        ? `perm:${session.id}:${turnKey}:tid:${toolUseId}`
        : requestId
          ? `perm:${session.id}:${turnKey}:req:${requestId}`
          : `perm:${session.id}:${turnKey}:ev:${ev.event_id}`;

      await upsertConditionNonRegressing(tx, {
        machineId,
        sessionId: session.id,
        dedupeKey,
        kind: "permission",
        tier: "needs_you",
        title: `Approve ${ev.payload.tool_label}`,
        detail: null,
        toolName: ev.payload.tool_label,
        sourceLabel: "permission hook",
        clearsOn: null,
        evidence: buildPermissionEvidence({
          turnStartedAt: session.turnStartedAt,
          subagentsActive: session.subagentsActive,
        }),
        since: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        serverNow,
      });

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        lastEventAt: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "subagent.started": {
      const subSet = getScratchSubagents(scratch, session.id);
      const isNew = !subSet.has(ev.payload.agent_id);
      subSet.add(ev.payload.agent_id);
      const nextCount = isNew
        ? Math.max(subSet.size, session.subagentsActive + 1)
        : Math.max(subSet.size, session.subagentsActive);

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        lastEventAt: eventTime,
        subagentsActive: nextCount,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "subagent.completed": {
      const subSet = getScratchSubagents(scratch, session.id);
      const existed = subSet.delete(ev.payload.agent_id);
      const nextCount = existed
        ? Math.max(subSet.size, session.subagentsActive - 1, 0)
        : Math.max(0, session.subagentsActive - 1);

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        lastEventAt: eventTime,
        subagentsActive: nextCount,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "signal.raised": {
      const dedupeKey = `signal:${session.id}:${ev.payload.signal_id}`;
      await upsertConditionNonRegressing(tx, {
        machineId,
        sessionId: session.id,
        dedupeKey,
        kind: ev.payload.kind,
        tier: "needs_you",
        title: SIGNAL_TITLES[ev.payload.kind] ?? "Signal raised",
        detail: ev.payload.message ? ev.payload.message.slice(0, 240) : null,
        toolName: null,
        sourceLabel: "aoc signal",
        clearsOn: SIGNAL_CLEARS_ON,
        evidence: [],
        since: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        serverNow,
      });

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        lastEventAt: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "signal.cleared": {
      const openSignals = await tx
        .select()
        .from(conditions)
        .where(
          and(
            eq(conditions.sessionId, session.id),
            inArray(conditions.kind, SIGNAL_KINDS),
            inArray(conditions.status, ["open", "stale"]),
          ),
        );
      for (const cond of openSignals) {
        await resolveConditionIfNewer(
          tx,
          cond,
          ev,
          eventTime,
          "signal_cleared",
          serverNow,
        );
      }

      await recomputeSessionState(tx, session, scratch, serverNow, {
        ended: false,
        lastEventAt: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }
  }
}

/**
 * Applies a latest-only telemetry snapshot (`POST /api/v1/telemetry/snapshot`).
 * Snapshots never end sessions when `sessions.complete === false` (v0 default).
 */
export async function applySnapshotInTx(
  tx: DbTx,
  machineId: string,
  registrationId: string,
  snapshot: TelemetrySnapshot,
  serverNow: Date,
): Promise<void> {
  await tx
    .update(machines)
    .set({
      connectivity: "online",
      lastHeartbeatAt: serverNow,
      lastSnapshotAt: serverNow,
      lastStreamId: snapshot.stream_id,
      reconciledThroughSeq: snapshot.reconciled_through_seq,
      observerVersion: snapshot.heartbeat.observer_version,
      latestSnapshot: snapshot,
      updatedAt: serverNow,
    })
    .where(eq(machines.id, machineId));

  await tx
    .update(observerRegistrations)
    .set({
      lastSeenAt: serverNow,
      updatedAt: serverNow,
    })
    .where(eq(observerRegistrations.id, registrationId));
}

/**
 * 1 s internal sweep (`protocol-v0.md` §5):
 * 1. Machine connectivity by server receipt time (`last_snapshot_at`):
 *    - >= 60 s -> unreachable
 *    - >= 30 s -> stale
 *    - < 30 s  -> online
 * 2. Your-move 8 h aging to idle:
 *    - Open `your_move` conditions whose session has had no events for >= 8 h
 *      are resolved (`aged_to_idle`) and their session collapses to `idle`.
 *
 * Returns `true` if any projection state changed.
 */
export async function runConnectivityAndAgingSweep(): Promise<boolean> {
  const now = new Date();
  const nowMs = now.getTime();
  let changed = false;

  // 1. Machine connectivity sweep
  const allMachines = await db
    .select({
      id: machines.id,
      connectivity: machines.connectivity,
      lastSnapshotAt: machines.lastSnapshotAt,
    })
    .from(machines);

  for (const m of allMachines) {
    let desired: MachineConnectivity;
    if (!m.lastSnapshotAt) {
      desired = "unreachable";
    } else {
      const ageMs = nowMs - m.lastSnapshotAt.getTime();
      if (ageMs >= UNREACHABLE_THRESHOLD_MS) {
        desired = "unreachable";
      } else if (ageMs >= STALE_THRESHOLD_MS) {
        desired = "stale";
      } else {
        desired = "online";
      }
    }

    if (m.connectivity !== desired) {
      await db
        .update(machines)
        .set({ connectivity: desired, updatedAt: now })
        .where(eq(machines.id, m.id));
      changed = true;
    }
  }

  // 2. Your-move 8 h aging to idle
  const agingCutoffIso = new Date(nowMs - YOUR_MOVE_IDLE_MS).toISOString();
  const expiredYourMove = await db
    .select({
      conditionId: conditions.id,
      sessionId: conditions.sessionId,
      since: conditions.since,
      sessionLastEventAt: agentSessions.lastEventAt,
    })
    .from(conditions)
    .innerJoin(agentSessions, eq(conditions.sessionId, agentSessions.id))
    .where(
      and(
        eq(conditions.tier, "your_move"),
        inArray(conditions.status, ["open", "stale"]),
        drizzleSql`COALESCE(${agentSessions.lastEventAt}, ${conditions.since}) <= ${agingCutoffIso}::timestamptz`,
      ),
    );

  if (expiredYourMove.length > 0) {
    const scratch = createBatchRuntimeScratch();
    await db.transaction(async (tx) => {
      const affectedSessionIds = new Set<string>();
      for (const row of expiredYourMove) {
        await tx
          .update(conditions)
          .set({
            status: "resolved",
            resolvedAt: now,
            resolutionOutcome: "aged_to_idle",
            updatedAt: now,
          })
          .where(eq(conditions.id, row.conditionId));
        if (row.sessionId) {
          affectedSessionIds.add(row.sessionId);
        }
      }

      for (const sessionId of affectedSessionIds) {
        const [session] = await tx
          .select()
          .from(agentSessions)
          .where(eq(agentSessions.id, sessionId))
          .limit(1);
        if (session && !session.endedAt) {
          await recomputeSessionState(tx, session, scratch, now, {
            turnStartedAt: null,
            eventTime: now,
          });
        }
      }
    });
    commitBatchRuntimeScratch(scratch);
    changed = true;
  }

  // 3. Lazily expire pending enrollment requests so Header.pendingEnrollmentCount stays fresh
  const expiredEnrollments = await expirePendingEnrollments(now);
  if (expiredEnrollments > 0) {
    changed = true;
  }

  return changed;
}
