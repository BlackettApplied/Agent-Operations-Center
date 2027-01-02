import type {
  AttentionKind,
  EventEnvelope,
  Evidence,
  MachineConnectivity,
  ObserverRole,
  SessionStartedPayload,
  SignalKind,
  TelemetrySnapshot,
} from "@aoc/protocol";
import { and, eq, inArray, isNotNull, isNull, like, lte, sql as drizzleSql } from "drizzle-orm";
import { db } from "../db";
import {
  agentSessions,
  conditions,
  conditionTombstones,
  machines,
  observerRegistrations,
  type SessionBackgroundState,
} from "../db/schema";
import { SHORT_LABEL } from "../providers";
import { expirePendingEnrollments } from "../enrollment/service";
import { type RunningToolInfo, runtime } from "../state/runtime";
import { ingestTokenUsageBuckets } from "../usage/store";

export type DbTx = Parameters<Parameters<typeof db.transaction>[0]>[0];

export const STALE_THRESHOLD_MS = 30_000;
export const UNREACHABLE_THRESHOLD_MS = 60_000;
export const YOUR_MOVE_IDLE_MS = Number(
  process.env.AOC_YOUR_MOVE_IDLE_MS ?? 8 * 60 * 60 * 1000,
);
export const FINISHED_LINGER_MS = Number(
  process.env.AOC_FINISHED_LINGER_MS ?? 10 * 60 * 1000,
);
export const MACHINE_SIGNAL_TTL_MS = Number(
  process.env.AOC_MACHINE_SIGNAL_TTL_MS ?? 8 * 60 * 60 * 1000,
);
/**
 * Backstop for headless runs whose process died without a Stop and that the observer cannot
 * check (no recorded pid): silent this long while its machine is online, the run is gone.
 */
export const HEADLESS_SILENT_END_MS = Number(
  process.env.AOC_HEADLESS_SILENT_END_MS ?? 6 * 60 * 60 * 1000,
);
/** A machine just back from sleep gets this long for its paused runs to speak again. */
export const HEADLESS_ONLINE_GRACE_MS = Number(
  process.env.AOC_HEADLESS_ONLINE_GRACE_MS ?? 15 * 60 * 1000,
);
/** When each machine was last seen coming online (in memory; a restart restarts the grace). */
const machineOnlineSince = new Map<string, number>();

const SIGNAL_KINDS: SignalKind[] = ["playtest", "review", "auth", "input"];
const SIGNAL_KIND_SET = new Set<string>(SIGNAL_KINDS);

const SIGNAL_TITLES: Record<SignalKind, string> = {
  playtest: "Playtest requested",
  review: "Review requested",
  auth: "Auth required",
  input: "Input needed",
};

const SIGNAL_CLEARS_ON = "clears on your next prompt or `--clear`";
const MACHINE_SIGNAL_CLEARS_ON = "clears on `aoc signal --clear` or after 8h";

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

function permToolTombstoneKey(sessionId: string, toolUseId: string): string {
  return `tombstone:perm:tool:${sessionId}:${toolUseId}`;
}

function permSessionTombstoneKey(sessionId: string): string {
  return `tombstone:perm:session:${sessionId}`;
}

function signalSessionTombstoneKey(sessionId: string): string {
  return `tombstone:signal:session:${sessionId}`;
}

function signalMachineTombstoneKey(machineId: string): string {
  return `tombstone:signal:machine:${machineId}`;
}

function yourMoveSessionTombstoneKey(sessionId: string): string {
  return `tombstone:your_move:session:${sessionId}`;
}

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

type ParentColumns = Pick<typeof agentSessions.$inferSelect, "parentProvider" | "parentProviderSessionId">;

/**
 * The parent to store for a `session.started`, or null to leave it. A late, older start only fills
 * a gap. A run started or resumed without a parent is on its own again.
 */
export function nextParent(
  stored: ParentColumns, start: Pick<SessionStartedPayload, "source" | "parent">, newer: boolean,
): ParentColumns | null {
  const { parent } = start;
  if (typeof parent?.id === "string" && parent.id.length > 0) {
    if (!newer && stored.parentProvider !== null) return null;
    const next = { parentProvider: parent.provider, parentProviderSessionId: parent.id.slice(0, 200) };
    return next.parentProvider === stored.parentProvider &&
      next.parentProviderSessionId === stored.parentProviderSessionId ? null : next;
  }
  const alone = newer && (start.source === "startup" || start.source === "resume");
  return alone && stored.parentProvider !== null
    ? { parentProvider: null, parentProviderSessionId: null } : null;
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

const BACKGROUND_AGENT_NAMES: Record<string, string> = {
  agy: "agy",
  codex: SHORT_LABEL.codex,
  claude: SHORT_LABEL.claude_code,
  grok: SHORT_LABEL.grok,
  gemini: "Gemini",
  "cursor-agent": "Cursor",
  aider: "Aider",
  opencode: "OpenCode",
  amp: "Amp",
  qwen: "Qwen",
  goose: "Goose",
  droid: "Droid",
  crush: "Crush",
  copilot: "Copilot",
};

/**
 * Background kinds that are not agent CLIs. `shell` is a Claude background shell the lead
 * waits on (build, tests, a watcher loop), `workflow` and `task` are Claude background work
 * from its own Stop inventory: busy. `server` (a dev server or watcher that never ends on
 * its own) and `cron` (a scheduled wakeup) are not busy.
 */
const NON_AGENT_KINDS = new Set(["shell", "server", "subagent", "workflow", "task", "cron"]);
const NOT_BUSY_KINDS = new Set(["server", "cron"]);

/** Agent CLIs, subagents, workflows and background shells count as busy; servers and wakeups do not. */
export function isBackgroundBusy(bg: SessionBackgroundState | null | undefined): boolean {
  if (!bg) return false;
  return bg.items.some((i) => i.count > 0 && !NOT_BUSY_KINDS.has(i.kind));
}

/**
 * One-line summary of a session's background work, e.g. "waiting on 3 agy agents".
 * While a turn runs, shells, servers and subagents are left out (the running tool and the
 * subagent count already say that).
 */
export function backgroundSummary(
  bg: SessionBackgroundState | null | undefined,
  turnActive: boolean,
): { text: string; at: number | null; busy: boolean } | null {
  if (!bg) return null;
  const items = bg.items.filter(
    (i) => i.count > 0 && !(turnActive && NON_AGENT_KINDS.has(i.kind)),
  );
  if (items.length === 0) return null;
  const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;
  const agents = items.filter((i) => !NON_AGENT_KINDS.has(i.kind));
  const parts: string[] = [];
  if (agents.length > 0) {
    const total = agents.reduce((n, a) => n + a.count, 0);
    parts.push(
      agents.map((a) => `${a.count} ${BACKGROUND_AGENT_NAMES[a.kind] ?? a.kind}`).join(" + ") +
        (total === 1 ? " agent" : " agents"),
    );
  }
  const count = (kind: string) => items.find((i) => i.kind === kind)?.count ?? 0;
  if (count("subagent")) parts.push(plural(count("subagent"), "subagent"));
  if (count("workflow")) parts.push(plural(count("workflow"), "workflow"));
  if (count("task")) parts.push(plural(count("task"), "background task"));
  if (count("shell")) parts.push(plural(count("shell"), parts.length > 0 ? "shell" : "background shell"));
  const busy = parts.length > 0;
  // Dev servers and wakeups only matter when nothing else runs; next to real work they are noise.
  if (!busy && count("server")) parts.push(plural(count("server"), "dev server") + " running");
  if (!busy && count("cron")) parts.push(count("cron") === 1 ? "wakeup scheduled" : `${count("cron")} wakeups scheduled`);
  const starts = items
    .filter((i) => !busy || !NOT_BUSY_KINDS.has(i.kind))
    .map((i) => i.oldestStartedAt)
    .filter((t): t is number => typeof t === "number");
  return {
    text: busy ? `waiting on ${parts.join(", ")}` : parts.join(", "),
    at: starts.length > 0 ? Math.min(...starts) : null,
    busy,
  };
}

export function buildSessionEvidence(params: {
  lastEventAt: Date | null;
  subagentsActive: number;
  runningTool: RunningToolInfo | null;
  background?: SessionBackgroundState | null;
  turnActive?: boolean;
}): Evidence[] {
  const list: Evidence[] = [];
  const bg = backgroundSummary(params.background, params.turnActive ?? false);
  if (bg) {
    list.push({
      code: "background",
      text: bg.text,
      at: bg.at,
      atStyle: "duration",
    });
  }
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

/**
 * Records a durable clear tombstone / watermark for replay reconciliation (M0 carryover #2).
 * Only advances forward according to `(stream_id, seq)` / timestamp non-regression.
 */
async function recordTombstone(
  tx: DbTx,
  params: {
    machineId: string;
    dedupeKey: string;
    streamId: string;
    seq: number;
    resolvedAt: Date;
    resolvedByEventId: string;
    resolutionOutcome: string;
    serverNow: Date;
  },
): Promise<void> {
  const [existing] = await tx
    .select()
    .from(conditionTombstones)
    .where(
      and(
        eq(conditionTombstones.machineId, params.machineId),
        eq(conditionTombstones.dedupeKey, params.dedupeKey),
      ),
    )
    .limit(1);

  if (!existing) {
    await tx.insert(conditionTombstones).values({
      machineId: params.machineId,
      dedupeKey: params.dedupeKey,
      highWaterStreamId: params.streamId,
      highWaterSeq: params.seq,
      resolvedAt: params.resolvedAt,
      resolvedByEventId: params.resolvedByEventId,
      resolutionOutcome: params.resolutionOutcome,
      updatedAt: params.serverNow,
    });
    return;
  }

  if (
    !isNewerStreamSeq(
      params.streamId,
      params.seq,
      params.resolvedAt,
      existing.highWaterStreamId,
      existing.highWaterSeq,
      existing.resolvedAt,
    )
  ) {
    return;
  }

  await tx
    .update(conditionTombstones)
    .set({
      highWaterStreamId: params.streamId,
      highWaterSeq: params.seq,
      resolvedAt: params.resolvedAt,
      resolvedByEventId: params.resolvedByEventId,
      resolutionOutcome: params.resolutionOutcome,
      updatedAt: params.serverNow,
    })
    .where(eq(conditionTombstones.id, existing.id));
}

async function isSuppressedByTombstones(
  tx: DbTx,
  params: {
    machineId: string;
    keys: string[];
    streamId: string;
    seq: number;
    eventTime: Date;
  },
): Promise<boolean> {
  if (params.keys.length === 0) return false;
  const rows = await tx
    .select()
    .from(conditionTombstones)
    .where(
      and(
        eq(conditionTombstones.machineId, params.machineId),
        inArray(conditionTombstones.dedupeKey, params.keys),
      ),
    );

  for (const t of rows) {
    if (
      !isNewerStreamSeq(
        params.streamId,
        params.seq,
        params.eventTime,
        t.highWaterStreamId,
        t.highWaterSeq,
        t.resolvedAt,
      )
    ) {
      return true;
    }
  }
  return false;
}

async function ensureSession(
  tx: DbTx,
  machineId: string,
  provider: string,
  providerSessionId: string,
  eventTime: Date,
  serverNow: Date,
  defaults?: {
    project?: string;
    branch?: string | null;
    hostApp?: string;
    attended?: boolean;
  },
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

  // Leave lastStreamId / lastSeq null until the first event is actually applied by recomputeSessionState
  const [created] = await tx
    .insert(agentSessions)
    .values({
      machineId,
      provider,
      providerSessionId,
      project: defaults?.project ?? providerSessionId,
      branch: defaults?.branch ?? null,
      hostApp: defaults?.hostApp ?? "unknown",
      attended: defaults?.attended ?? true,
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
      lastStreamId: null,
      lastSeq: null,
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

  // Guarded on the target row: never overwrites a resolution (e.g. a dismissal) that committed
  // after `cond` was read.
  const updated = await tx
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
    .where(and(eq(conditions.id, cond.id), inArray(conditions.status, ["open", "stale"])))
    .returning({ id: conditions.id });
  return updated.length > 0;
}

/** `resolution_outcome` of a Your move the owner dismissed from the wall (`dismissYourMove`). */
const DISMISSED_OUTCOME = "dismissed";

/** WHERE guard for any UPDATE that reopens or re-arms a condition: never a dismissed row. */
function notDismissed() {
  return drizzleSql`${conditions.resolutionOutcome} IS DISTINCT FROM ${DISMISSED_OUTCOME}`;
}

async function upsertConditionNonRegressing(
  tx: DbTx,
  params: {
    machineId: string;
    sessionId: string | null;
    dedupeKey: string;
    tombstoneKeys?: string[];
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
): Promise<boolean> {
  const checkKeys = [params.dedupeKey, ...(params.tombstoneKeys ?? [])];
  const suppressed = await isSuppressedByTombstones(tx, {
    machineId: params.machineId,
    keys: checkKeys,
    streamId: params.streamId,
    seq: params.seq,
    eventTime: params.since,
  });
  if (suppressed) {
    return false;
  }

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
    return true;
  }

  // Dismissed by the owner (`dismissYourMove`): final for this dedupe key (this turn), whatever
  // the seq, stream or occurrence time of later envelopes. A new turn has a new key.
  if (existing.resolutionOutcome === DISMISSED_OUTCOME) {
    return false;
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
    return false;
  }

  // Already open: keep original `since` so wait age doesn't reset
  const nextSince = existing.status === "open" ? existing.since : params.since;

  // The dismissal guard sits in this UPDATE's own WHERE, on the target row: if a dismissal
  // commits after `existing` was read (we then wait on its row lock), Postgres re-checks the
  // qual against the committed row (READ COMMITTED EvalPlanQual) and updates nothing.
  const updated = await tx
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
    .where(and(eq(conditions.id, existing.id), notDismissed()))
    .returning({ id: conditions.id });
  // 0 rows: dismissed meanwhile, so not (re)opened: no state change, no push.
  return updated.length > 0;
}

/** Claude tools that block on the human: a question dialog or a plan to approve. */
const HUMAN_INPUT_TOOLS: Record<string, string> = {
  AskUserQuestion: "Question for you",
  ExitPlanMode: "Plan ready for review",
};

function questionKey(sessionId: string, toolUseId: string): string {
  return `question:${sessionId}:tid:${toolUseId}`;
}

/**
 * Resolves open human-input conditions raised from AskUserQuestion/ExitPlanMode: one tool's
 * (when `toolUseId` is given) or all of the session's (turn end). Returns whether any changed.
 */
async function resolveQuestions(
  tx: DbTx,
  sessionId: string,
  ev: EventEnvelope,
  eventTime: Date,
  outcome: string,
  serverNow: Date,
  toolUseId: string | null,
): Promise<boolean> {
  const open = await tx
    .select()
    .from(conditions)
    .where(
      and(
        eq(conditions.sessionId, sessionId),
        toolUseId
          ? eq(conditions.dedupeKey, questionKey(sessionId, toolUseId))
          : like(conditions.dedupeKey, `question:${sessionId}:%`),
        inArray(conditions.status, ["open", "stale"]),
      ),
    );
  let any = false;
  for (const cond of open) {
    if (await resolveConditionIfNewer(tx, cond, ev, eventTime, outcome, serverNow)) {
      any = true;
    }
  }
  return any;
}

const clip = (v: unknown, max: number): string | null =>
  typeof v === "string" && v.trim().length > 0 ? v.trim().slice(0, max) : null;

/**
 * Threads that never said which organization they belong to (closed ones, or idle since before
 * observers reported it) take it from a thread in a folder of the same name. Rows another machine's
 * events hold are left for next time.
 */
export async function shareOrg(tx: DbTx, project: string, org: string): Promise<void> {
  await tx.update(agentSessions).set({ org }).where(inArray(agentSessions.id,
    tx.select({ id: agentSessions.id }).from(agentSessions)
      .where(and(eq(agentSessions.project, project), isNull(agentSessions.org))).for("update", { skipLocked: true })));
}

/** M2 `session.context`: title, latest prompt, last reply. `null` keeps the stored value. */
async function applySessionContext(
  tx: DbTx,
  machineId: string,
  ev: Extract<EventEnvelope, { type: "session.context" }>,
): Promise<void> {
  if (!ev.session) return;
  const rows = await tx
    .select()
    .from(agentSessions)
    .where(
      and(
        eq(agentSessions.machineId, machineId),
        eq(agentSessions.provider, ev.session.provider),
        eq(agentSessions.providerSessionId, ev.session.id),
      ),
    )
    .limit(1);
  const session = rows[0];
  if (!session) return;
  const title = clip(ev.payload.title, 160);
  const prompt = clip(ev.payload.prompt, 240);
  const lastMessage = clip(ev.payload.last_message, 420);
  const rawAt: unknown = ev.payload.last_message_at;
  const writtenAt = typeof rawAt === "string" ? Date.parse(rawAt) : NaN;
  const lastMessageAt = Number.isNaN(writtenAt) ? null : new Date(writtenAt);
  // Never regress: a message known to be older (or undated, against a dated one) than the
  // stored one is a late or replayed observation.
  const heldAt = session.lastMessageAt?.getTime() ?? null;
  const notOlder =
    heldAt === null || (lastMessageAt !== null && lastMessageAt.getTime() >= heldAt);
  const set: Partial<typeof agentSessions.$inferInsert> = {};
  if (title && title !== session.title) set.title = title;
  if (prompt && prompt !== session.lastPrompt) set.lastPrompt = prompt;
  if (prompt && !session.firstPrompt) set.firstPrompt = prompt;
  if (lastMessage && notOlder) {
    if (lastMessage !== session.lastMessage) set.lastMessage = lastMessage;
    if (lastMessageAt && lastMessageAt.getTime() !== heldAt) set.lastMessageAt = lastMessageAt;
  }
  const org = clip(ev.payload.org, 100);
  if (org && org !== session.org) set.org = org;
  if (org) await shareOrg(tx, session.project, org);
  if (Object.keys(set).length === 0) return;
  await tx.update(agentSessions).set(set).where(eq(agentSessions.id, session.id));
}

async function applySessionBackground(
  tx: DbTx,
  machineId: string,
  ev: Extract<EventEnvelope, { type: "session.background" }>,
  eventTime: Date,
  serverNow: Date,
  scratch: BatchRuntimeScratch,
): Promise<void> {
  if (!ev.session) return;
  const rows = await tx
    .select()
    .from(agentSessions)
    .where(
      and(
        eq(agentSessions.machineId, machineId),
        eq(agentSessions.provider, ev.session.provider),
        eq(agentSessions.providerSessionId, ev.session.id),
      ),
    )
    .limit(1);
  const session = rows[0];
  if (!session || session.endedAt) return;
  const prev = session.background ?? null;
  // Older report (same stream: lower seq; across a stream reset: older occurred_at).
  if (
    prev &&
    !isNewerStreamSeq(
      ev.stream_id,
      ev.seq,
      eventTime,
      prev.streamId ?? null,
      prev.seq ?? null,
      new Date(prev.at),
    )
  ) {
    return;
  }

  const items = (Array.isArray(ev.payload.items) ? ev.payload.items : [])
    .filter((i) => typeof i.kind === "string" && i.kind.length > 0)
    .slice(0, 16)
    .map((i) => {
      const started = i.oldest_started_at ? Date.parse(i.oldest_started_at) : Number.NaN;
      return {
        kind: i.kind.slice(0, 32),
        count: Math.max(0, Math.min(999, Math.floor(Number(i.count) || 0))),
        oldestStartedAt: Number.isNaN(started)
          ? null
          : Math.min(started, eventTime.getTime()),
      };
    })
    .filter((i) => i.count > 0);

  const wasBusy = isBackgroundBusy(prev);
  const next: SessionBackgroundState = {
    items,
    busySince: null,
    at: eventTime.getTime(),
    streamId: ev.stream_id,
    seq: ev.seq,
  };
  const nowBusy = isBackgroundBusy(next);
  // Busy since the oldest agent/subagent/shell started (not when we first saw it), capped at now.
  const busyStarts = items
    .filter((i) => !NOT_BUSY_KINDS.has(i.kind) && typeof i.oldestStartedAt === "number")
    .map((i) => i.oldestStartedAt as number);
  const firstSeenBusy = Math.min(eventTime.getTime(), ...busyStarts);
  next.busySince = nowBusy
    ? wasBusy && prev?.busySince
      ? Math.min(prev.busySince, firstSeenBusy)
      : firstSeenBusy
    : null;

  await tx
    .update(agentSessions)
    .set({ background: next, updatedAt: serverNow })
    .where(eq(agentSessions.id, session.id));

  // The work the lead was waiting on drained with no new turn: "Turn finished" starts now.
  if (wasBusy && !nowBusy && !session.turnStartedAt) {
    await tx
      .update(conditions)
      .set({ since: eventTime, updatedAt: serverNow })
      .where(
        and(
          eq(conditions.sessionId, session.id),
          eq(conditions.tier, "your_move"),
          inArray(conditions.status, ["open", "stale"]),
        ),
      );
  }

  session.background = next;
  await recomputeSessionState(tx, session, scratch, serverNow, { eventTime });
}

async function recomputeSessionState(
  tx: DbTx,
  session: AgentSessionRow,
  scratch: BatchRuntimeScratch,
  serverNow: Date,
  options?: {
    ended?: boolean;
    endedAt?: Date | null;
    stateOverride?: string;
    stateSinceOverride?: Date;
    turnId?: string | null;
    turnStartedAt?: Date | null;
    lastEventAt?: Date | null;
    subagentsActive?: number;
    project?: string;
    branch?: string | null;
    hostApp?: string;
    attended?: boolean;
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
  const attended =
    options?.attended !== undefined ? options.attended : session.attended;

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
      session.endedAt ?? session.lastEventAt ?? session.updatedAt,
    )
  ) {
    nextStreamId = options.streamId;
    nextSeq = options.seq;
  }

  let nextState = session.state;
  let nextStateSince = session.stateSince;
  const bgBusy = isBackgroundBusy(session.background);

  if (options?.stateOverride) {
    nextState = options.stateOverride;
    nextStateSince = options.stateSinceOverride ?? endedAt ?? serverNow;
  } else if (!endedAt) {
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
    } else if (yourMove.length > 0 && !(bgBusy && !turnStartedAt)) {
      nextState = "your_move";
      nextStateSince = yourMove.reduce(
        (min, c) => (c.since.getTime() < min.getTime() ? c.since : min),
        yourMove[0]!.since,
      );
    } else if (turnStartedAt) {
      nextState = "working";
      // A lead that checks in on its background agents keeps one "working since":
      // the earlier of this turn and the background work (no 0m/3h flip per turn).
      const busySince = bgBusy ? session.background?.busySince : null;
      nextStateSince =
        busySince && busySince < turnStartedAt.getTime()
          ? new Date(busySince)
          : turnStartedAt;
    } else if (bgBusy) {
      // Turn over, but agents/subagents the session started are still running (M2).
      nextState = "working";
      nextStateSince = session.background?.busySince
        ? new Date(session.background.busySince)
        : (options?.eventTime ?? serverNow);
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
    background: endedAt ? null : session.background,
    turnActive: turnStartedAt !== null,
  });

  await tx
    .update(agentSessions)
    .set({
      project: options?.project ?? session.project,
      branch: options?.branch !== undefined ? options.branch : session.branch,
      hostApp: options?.hostApp ?? session.hostApp,
      attended,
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
 * inside the caller's PostgreSQL transaction (`protocol-v0.md` §5 and §10).
 */
export async function applyEventInTx(
  tx: DbTx,
  machineId: string,
  ev: EventEnvelope,
  serverNow: Date,
  scratch: BatchRuntimeScratch,
  installationId: string,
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

  if (ev.type === "usage.tokens") {
    await ingestTokenUsageBuckets(
      tx,
      installationId,
      machineId,
      ev.payload.buckets,
      serverNow,
    );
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
        tombstoneKeys: [signalMachineTombstoneKey(machineId)],
        kind: ev.payload.kind,
        tier: "needs_you",
        title: SIGNAL_TITLES[ev.payload.kind] ?? "Signal raised",
        detail: ev.payload.message ? ev.payload.message.slice(0, 240) : null,
        toolName: null,
        sourceLabel: "aoc signal",
        clearsOn: MACHINE_SIGNAL_CLEARS_ON,
        evidence: [],
        since: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        serverNow,
      });
    } else if (ev.type === "signal.cleared") {
      await recordTombstone(tx, {
        machineId,
        dedupeKey: signalMachineTombstoneKey(machineId),
        streamId: ev.stream_id,
        seq: ev.seq,
        resolvedAt: eventTime,
        resolvedByEventId: ev.event_id,
        resolutionOutcome: "signal_cleared",
        serverNow,
      });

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

  // Background report: never creates a session; ignored once the session ended.
  if (ev.type === "session.background") {
    await applySessionBackground(tx, machineId, ev, eventTime, serverNow, scratch);
    return;
  }

  // What the session is about: never creates a session; also kept for finished rows.
  if (ev.type === "session.context") {
    await applySessionContext(tx, machineId, ev);
    return;
  }

  // Session-scoped events
  const session = await ensureSession(
    tx,
    machineId,
    ev.session.provider,
    ev.session.id,
    eventTime,
    serverNow,
    ev.type === "session.started"
      ? {
          project: ev.payload.project,
          branch: ev.payload.branch,
          hostApp: ev.payload.host_app,
          attended: ev.payload.attended === false ? false : true,
        }
      : undefined,
  );

  // Record 30s activity bucket for every session-scoped agent event
  scratch.activityEvents.push({
    sessionId: session.id,
    eventTimeMs: eventTime.getTime(),
  });

  // Per-session high-water check (M0 carryover #1):
  // Older lifecycle events never overwrite newer session or turn state.
  const isNewerThanSession = isNewerStreamSeq(
    ev.stream_id,
    ev.seq,
    eventTime,
    session.lastStreamId,
    session.lastSeq,
    session.endedAt ?? session.lastEventAt ?? session.updatedAt,
  );

  // Mid-turn adoption: a newer turn-scoped event for a turn we never saw start (observer
  // came up or hooks were installed mid-turn, or the turn start was lost) opens that
  // turn with the same §5 clears as turn.started. Terminal turn events record their
  // turn id, so late evidence from an already-finished turn never re-adopts it.
  // Subagent events are excluded: their turn ids may be child turns (Codex).
  if (
    isNewerThanSession &&
    TURN_SCOPED_EVENTS.has(ev.type) &&
    ev.turn_id &&
    !session.endedAt &&
    ev.turn_id !== session.turnId
  ) {
    // Record next-turn clear tombstones for older events.
    // When permission.requested itself triggers adoption, cap the permission watermark at seq - 1
    // so the adopting permission at ev.seq is not suppressed by its own adoption step.
    if (ev.type !== "permission.requested") {
      await recordTombstone(tx, {
        machineId,
        dedupeKey: permSessionTombstoneKey(session.id),
        streamId: ev.stream_id,
        seq: ev.seq,
        resolvedAt: eventTime,
        resolvedByEventId: ev.event_id,
        resolutionOutcome: "unknown",
        serverNow,
      });
    } else if (ev.seq > 0) {
      await recordTombstone(tx, {
        machineId,
        dedupeKey: permSessionTombstoneKey(session.id),
        streamId: ev.stream_id,
        seq: ev.seq - 1,
        resolvedAt: new Date(eventTime.getTime() - 1),
        resolvedByEventId: ev.event_id,
        resolutionOutcome: "unknown",
        serverNow,
      });
    }
    await recordTombstone(tx, {
      machineId,
      dedupeKey: signalSessionTombstoneKey(session.id),
      streamId: ev.stream_id,
      seq: ev.seq,
      resolvedAt: eventTime,
      resolvedByEventId: ev.event_id,
      resolutionOutcome: "next_turn",
      serverNow,
    });
    await recordTombstone(tx, {
      machineId,
      dedupeKey: yourMoveSessionTombstoneKey(session.id),
      streamId: ev.stream_id,
      seq: ev.seq,
      resolvedAt: eventTime,
      resolvedByEventId: ev.event_id,
      resolutionOutcome: "next_turn",
      serverNow,
    });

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
      // Agent-spawned run: remember who launched it (the wall groups it under that lead).
      const parent = nextParent(session, ev.payload, isNewerThanSession);
      if (parent) {
        await tx.update(agentSessions).set(parent).where(eq(agentSessions.id, session.id));
        Object.assign(session, parent);
      }
      const nextAttended =
        ev.payload.attended === false
          ? false
          : ev.payload.attended === true
            ? true
            : session.attended;

      if (!isNewerThanSession) {
        // Older session.started replay: never clobber newer lifecycle state or resurrect an ended session,
        // but backfill authoritative metadata if the session was first synthesized from a later hook.
        const metaUpdates: Partial<typeof agentSessions.$inferInsert> = {};
        if (session.project === session.providerSessionId && ev.payload.project) {
          metaUpdates.project = ev.payload.project;
        }
        if (session.branch === null && ev.payload.branch) {
          metaUpdates.branch = ev.payload.branch;
        }
        if (session.hostApp === "unknown" && ev.payload.host_app !== "unknown") {
          metaUpdates.hostApp = ev.payload.host_app;
        }
        if (
          ev.payload.attended !== null &&
          ev.payload.attended !== undefined &&
          session.attended !== ev.payload.attended
        ) {
          metaUpdates.attended = ev.payload.attended;
        }
        if (Object.keys(metaUpdates).length > 0) {
          await tx
            .update(agentSessions)
            .set({ ...metaUpdates, updatedAt: serverNow })
            .where(eq(agentSessions.id, session.id));
        }
        break;
      }

      const wasEndedOrIdle = session.endedAt !== null || session.state === "idle";
      if (session.endedAt !== null && session.background) {
        await tx
          .update(agentSessions)
          .set({ background: null })
          .where(eq(agentSessions.id, session.id));
        session.background = null;
      }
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
        attended: nextAttended,
        lastEventAt: eventTime,
        subagentsActive: wasEndedOrIdle ? 0 : session.subagentsActive,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "session.ended": {
      // Background work belongs to the process that ended; a resumed session starts clean.
      if (isNewerThanSession && session.background) {
        await tx
          .update(agentSessions)
          .set({ background: null })
          .where(eq(agentSessions.id, session.id));
        session.background = null;
      }
      // Always record tombstones for replay reconciliation (M0 carryover #2)
      await recordTombstone(tx, {
        machineId,
        dedupeKey: permSessionTombstoneKey(session.id),
        streamId: ev.stream_id,
        seq: ev.seq,
        resolvedAt: eventTime,
        resolvedByEventId: ev.event_id,
        resolutionOutcome: "session_ended",
        serverNow,
      });
      await recordTombstone(tx, {
        machineId,
        dedupeKey: yourMoveSessionTombstoneKey(session.id),
        streamId: ev.stream_id,
        seq: ev.seq,
        resolvedAt: eventTime,
        resolvedByEventId: ev.event_id,
        resolutionOutcome: "session_ended",
        serverNow,
      });
      if (session.attended) {
        await recordTombstone(tx, {
          machineId,
          dedupeKey: signalSessionTombstoneKey(session.id),
          streamId: ev.stream_id,
          seq: ev.seq,
          resolvedAt: eventTime,
          resolvedByEventId: ev.event_id,
          resolutionOutcome: "session_ended",
          serverNow,
        });
      }

      const openConds = await tx
        .select()
        .from(conditions)
        .where(
          and(
            eq(conditions.sessionId, session.id),
            inArray(conditions.status, ["open", "stale"]),
          ),
        );

      // Older session.ended replay (M0 carryover #1): never end an active session that has newer events,
      // and never resolve conditions raised at a newer high-water.
      if (!isNewerThanSession) {
        let resolvedAny = false;
        for (const cond of openConds) {
          if (!session.attended && SIGNAL_KIND_SET.has(cond.kind)) {
            continue;
          }
          const didResolve = await resolveConditionIfNewer(
            tx,
            cond,
            ev,
            eventTime,
            "session_ended",
            serverNow,
          );
          if (didResolve) resolvedAny = true;
        }
        if (resolvedAny && !session.endedAt) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            eventTime,
          });
        }
        break;
      }

      if (!session.attended) {
        // Headless rule (protocol-v0 §10):
        // Re-home open signals to machine scope; resolve other conditions; keep row as `finished` for 10 min.
        for (const cond of openConds) {
          if (SIGNAL_KIND_SET.has(cond.kind)) {
            await tx
              .update(conditions)
              .set({
                sessionId: null,
                clearsOn: MACHINE_SIGNAL_CLEARS_ON,
                updatedAt: serverNow,
              })
              .where(eq(conditions.id, cond.id));
          } else {
            await resolveConditionIfNewer(
              tx,
              cond,
              ev,
              eventTime,
              "session_ended",
              serverNow,
            );
          }
        }

        getScratchSubagents(scratch, session.id).clear();
        getScratchTools(scratch, session.id).clear();

        await recomputeSessionState(tx, session, scratch, serverNow, {
          ended: true,
          endedAt: eventTime,
          stateOverride: "finished",
          stateSinceOverride: eventTime,
          turnStartedAt: null,
          lastEventAt: eventTime,
          subagentsActive: 0,
          streamId: ev.stream_id,
          seq: ev.seq,
          eventTime,
        });
      } else {
        // Interactive session: resolve all open conditions and drop from active wall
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
      }
      break;
    }

    case "turn.started": {
      // A turn an agent started (a task notification, another session's message, a subagent
      // writing to its lead) is not the owner's answer: the session's signals stay up until the
      // owner's own next prompt, `aoc signal --clear`, or the session ending.
      const byAgent = ev.payload.by_agent === true;
      // Clear tombstones for permissions (unknown), signals (next_turn), and your_move (next_turn)
      await recordTombstone(tx, {
        machineId,
        dedupeKey: permSessionTombstoneKey(session.id),
        streamId: ev.stream_id,
        seq: ev.seq,
        resolvedAt: eventTime,
        resolvedByEventId: ev.event_id,
        resolutionOutcome: "unknown",
        serverNow,
      });
      if (!byAgent) {
        await recordTombstone(tx, {
          machineId,
          dedupeKey: signalSessionTombstoneKey(session.id),
          streamId: ev.stream_id,
          seq: ev.seq,
          resolvedAt: eventTime,
          resolvedByEventId: ev.event_id,
          resolutionOutcome: "next_turn",
          serverNow,
        });
      }
      await recordTombstone(tx, {
        machineId,
        dedupeKey: yourMoveSessionTombstoneKey(session.id),
        streamId: ev.stream_id,
        seq: ev.seq,
        resolvedAt: eventTime,
        resolvedByEventId: ev.event_id,
        resolutionOutcome: "next_turn",
        serverNow,
      });

      const openConds = await tx
        .select()
        .from(conditions)
        .where(
          and(
            eq(conditions.sessionId, session.id),
            inArray(conditions.status, ["open", "stale"]),
          ),
        );
      let resolvedAny = false;
      for (const cond of openConds) {
        if (byAgent && SIGNAL_KIND_SET.has(cond.kind)) continue;
        const outcome = cond.kind === "permission" ? "unknown" : "next_turn";
        const didResolve = await resolveConditionIfNewer(
          tx,
          cond,
          ev,
          eventTime,
          outcome,
          serverNow,
        );
        if (didResolve) resolvedAny = true;
      }

      if (!isNewerThanSession) {
        // Older turn.started replay: never overwrite newer turnId, turnStartedAt, endedAt, or scratch
        if (resolvedAny && !session.endedAt) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            eventTime,
          });
        }
        break;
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
      // Moving again after three check-ins that changed nothing (messages/nudges.ts).
      if (session.stuckCheckIns !== null) {
        await tx.update(agentSessions).set({ stuckCheckIns: null }).where(eq(agentSessions.id, session.id));
      }
      break;
    }

    case "turn.completed": {
      // Clear open permission conditions with outcome = "unknown" (never "approved"),
      // and record a durable permission tombstone so older delayed raises stay cleared.
      // Signals are NOT cleared by turn.completed (only by signal.cleared, next turn.started, or session.ended).
      await recordTombstone(tx, {
        machineId,
        dedupeKey: permSessionTombstoneKey(session.id),
        streamId: ev.stream_id,
        seq: ev.seq,
        resolvedAt: eventTime,
        resolvedByEventId: ev.event_id,
        resolutionOutcome: "unknown",
        serverNow,
      });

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
      let resolvedAny = await resolveQuestions(
        tx,
        session.id,
        ev,
        eventTime,
        "unknown",
        serverNow,
        null,
      );
      for (const cond of openPerms) {
        const didResolve = await resolveConditionIfNewer(
          tx,
          cond,
          ev,
          eventTime,
          "unknown",
          serverNow,
        );
        if (didResolve) resolvedAny = true;
      }

      // Older turn.completed replay (e.g. T1 seq 8 after T2 turn.started seq 10):
      // never clobber the newer turn's state or open a stale Your move.
      if (!isNewerThanSession) {
        let openedYourMove = false;
        if (session.attended && !session.endedAt) {
          const turnKey = ev.turn_id ?? session.turnId ?? ev.event_id;
          openedYourMove = await upsertConditionNonRegressing(tx, {
            machineId,
            sessionId: session.id,
            dedupeKey: `your_move:${session.id}:${turnKey}`,
            tombstoneKeys: [yourMoveSessionTombstoneKey(session.id)],
            kind: "turn_done",
            tier: "your_move",
            title: "Turn finished",
            detail: null,
            toolName: null,
            sourceLabel: "turn-end hook",
            clearsOn: null,
            evidence: [],
            since: eventTime,
            streamId: ev.stream_id,
            seq: ev.seq,
            serverNow,
          });
        }
        if ((resolvedAny || openedYourMove) && !session.endedAt) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            eventTime,
          });
        }
        break;
      }

      if (session.endedAt) {
        break;
      }

      // Headless rule (protocol-v0 §10): attended === false raises NO Your move.
      if (session.attended) {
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
          tombstoneKeys: [yourMoveSessionTombstoneKey(session.id)],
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
      }

      getScratchSubagents(scratch, session.id).clear();
      getScratchTools(scratch, session.id).clear();

      await recomputeSessionState(tx, session, scratch, serverNow, {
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
      // Clear open permission conditions with outcome = "unknown" + durable tombstone
      await recordTombstone(tx, {
        machineId,
        dedupeKey: permSessionTombstoneKey(session.id),
        streamId: ev.stream_id,
        seq: ev.seq,
        resolvedAt: eventTime,
        resolvedByEventId: ev.event_id,
        resolutionOutcome: "unknown",
        serverNow,
      });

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
      let resolvedAny = await resolveQuestions(
        tx,
        session.id,
        ev,
        eventTime,
        "unknown",
        serverNow,
        null,
      );
      for (const cond of openPerms) {
        const didResolve = await resolveConditionIfNewer(
          tx,
          cond,
          ev,
          eventTime,
          "unknown",
          serverNow,
        );
        if (didResolve) resolvedAny = true;
      }

      if (!isNewerThanSession) {
        if (resolvedAny && !session.endedAt) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            eventTime,
          });
        }
        break;
      }

      if (session.endedAt) {
        break;
      }

      getScratchSubagents(scratch, session.id).clear();
      getScratchTools(scratch, session.id).clear();

      await recomputeSessionState(tx, session, scratch, serverNow, {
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
      if (!isNewerThanSession || session.endedAt) {
        break;
      }

      const tools = getScratchTools(scratch, session.id);
      tools.set(ev.payload.tool_use_id, {
        toolUseId: ev.payload.tool_use_id,
        toolLabel: ev.payload.tool_label,
        startedAtMs: eventTime.getTime(),
      });

      // The agent is blocked on the human (question dialog, plan approval): Needs you.
      const inputTitle = HUMAN_INPUT_TOOLS[ev.payload.tool_label];
      if (inputTitle && session.attended) {
        await upsertConditionNonRegressing(tx, {
          machineId,
          sessionId: session.id,
          dedupeKey: questionKey(session.id, ev.payload.tool_use_id),
          tombstoneKeys: [permToolTombstoneKey(session.id, ev.payload.tool_use_id)],
          kind: "input",
          tier: "needs_you",
          title: inputTitle,
          detail: null,
          toolName: ev.payload.tool_label,
          sourceLabel: "tool hook",
          clearsOn: "answering it in the session",
          evidence: [],
          since: eventTime,
          streamId: ev.stream_id,
          seq: ev.seq,
          serverNow,
        });
      }

      await recomputeSessionState(tx, session, scratch, serverNow, {
        lastEventAt: eventTime,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "tool.completed":
    case "tool.failed": {
      const outcome =
        ev.type === "tool.completed" ? "tool_completed" : "tool_failed";

      // Record durable per-tool tombstone so a delayed permission.requested for this tool stays cleared
      await recordTombstone(tx, {
        machineId,
        dedupeKey: permToolTombstoneKey(session.id, ev.payload.tool_use_id),
        streamId: ev.stream_id,
        seq: ev.seq,
        resolvedAt: eventTime,
        resolvedByEventId: ev.event_id,
        resolutionOutcome: outcome,
        serverNow,
      });

      const tools = getScratchTools(scratch, session.id);
      tools.delete(ev.payload.tool_use_id);
      const answered = await resolveQuestions(
        tx,
        session.id,
        ev,
        eventTime,
        outcome,
        serverNow,
        ev.payload.tool_use_id,
      );

      const suffix = `:tid:${ev.payload.tool_use_id}`;
      // BL #6: the adapter bound an unbound permission (no matched PreToolUse) to this tool.
      const reqSuffix = ev.payload.resolved_request_id
        ? `:req:${ev.payload.resolved_request_id}`
        : null;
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
      let resolvedAny = answered;
      for (const cond of openPerms) {
        if (
          cond.dedupeKey.endsWith(suffix) ||
          (reqSuffix !== null && cond.dedupeKey.endsWith(reqSuffix))
        ) {
          const didResolve = await resolveConditionIfNewer(
            tx,
            cond,
            ev,
            eventTime,
            outcome,
            serverNow,
          );
          if (didResolve) resolvedAny = true;
        }
      }

      if (!session.endedAt) {
        if (isNewerThanSession) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            lastEventAt: eventTime,
            streamId: ev.stream_id,
            seq: ev.seq,
            eventTime,
          });
        } else if (resolvedAny) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            eventTime,
          });
        }
      }
      break;
    }

    case "tool.batch_completed": {
      const tools = getScratchTools(scratch, session.id);
      const idSet = new Set(ev.payload.tool_use_ids);
      for (const tid of idSet) {
        tools.delete(tid);
        await resolveQuestions(tx, session.id, ev, eventTime, "tool_completed", serverNow, tid);
        await recordTombstone(tx, {
          machineId,
          dedupeKey: permToolTombstoneKey(session.id, tid),
          streamId: ev.stream_id,
          seq: ev.seq,
          resolvedAt: eventTime,
          resolvedByEventId: ev.event_id,
          resolutionOutcome: "tool_batch_completed",
          serverNow,
        });
      }

      let resolvedAny = false;
      // BL #6: permissions the adapter bound to tools in this batch by request id.
      const reqKeys = new Set(
        (ev.payload.resolved_request_ids ?? []).map((r: string) => `:req:${r}`),
      );
      if (idSet.size > 0 || reqKeys.size > 0) {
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
          const reqMatch = [...reqKeys].some((k) => cond.dedupeKey.endsWith(k));
          for (const tid of reqMatch ? ["__req__"] : idSet) {
            if (reqMatch || cond.dedupeKey.endsWith(`:tid:${tid}`)) {
              const didResolve = await resolveConditionIfNewer(
                tx,
                cond,
                ev,
                eventTime,
                "tool_batch_completed",
                serverNow,
              );
              if (didResolve) resolvedAny = true;
              break;
            }
          }
        }
      }

      if (!session.endedAt) {
        if (isNewerThanSession) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            lastEventAt: eventTime,
            streamId: ev.stream_id,
            seq: ev.seq,
            eventTime,
          });
        } else if (resolvedAny) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            eventTime,
          });
        }
      }
      break;
    }

    case "permission.requested": {
      if (session.endedAt) {
        break;
      }
      // Headless rule: a run with no one at its keyboard (`codex exec`, `claude -p`, typically an
      // agent's reviewer or worker) has no approval prompt a person could answer. Its runner
      // settles the request itself, so raising Needs you here would only page the owner for an
      // item that clears on its own minutes later.
      if (!session.attended) {
        if (isNewerThanSession) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            lastEventAt: eventTime,
            streamId: ev.stream_id,
            seq: ev.seq,
            eventTime,
          });
        }
        break;
      }

      const turnKey = ev.turn_id ?? session.turnId ?? "_";
      const toolUseId = ev.payload.tool_use_id?.trim() || null;
      const requestId = ev.payload.request_id?.trim() || null;
      const dedupeKey = toolUseId
        ? `perm:${session.id}:${turnKey}:tid:${toolUseId}`
        : requestId
          ? `perm:${session.id}:${turnKey}:req:${requestId}`
          : `perm:${session.id}:${turnKey}:ev:${ev.event_id}`;

      const tombstoneKeys = [permSessionTombstoneKey(session.id)];
      if (toolUseId) {
        tombstoneKeys.push(permToolTombstoneKey(session.id, toolUseId));
      }

      const opened = await upsertConditionNonRegressing(tx, {
        machineId,
        sessionId: session.id,
        dedupeKey,
        tombstoneKeys,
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

      if (isNewerThanSession) {
        await recomputeSessionState(tx, session, scratch, serverNow, {
          lastEventAt: eventTime,
          streamId: ev.stream_id,
          seq: ev.seq,
          eventTime,
        });
      } else if (opened) {
        await recomputeSessionState(tx, session, scratch, serverNow, {
          eventTime,
        });
      }
      break;
    }

    case "subagent.started": {
      if (!isNewerThanSession || session.endedAt) {
        break;
      }

      const subSet = getScratchSubagents(scratch, session.id);
      const isNew = !subSet.has(ev.payload.agent_id);
      subSet.add(ev.payload.agent_id);
      const nextCount = isNew
        ? Math.max(subSet.size, session.subagentsActive + 1)
        : Math.max(subSet.size, session.subagentsActive);

      await recomputeSessionState(tx, session, scratch, serverNow, {
        lastEventAt: eventTime,
        subagentsActive: nextCount,
        streamId: ev.stream_id,
        seq: ev.seq,
        eventTime,
      });
      break;
    }

    case "subagent.completed": {
      if (!isNewerThanSession || session.endedAt) {
        break;
      }

      const subSet = getScratchSubagents(scratch, session.id);
      const existed = subSet.delete(ev.payload.agent_id);
      const nextCount = existed
        ? Math.max(subSet.size, session.subagentsActive - 1, 0)
        : Math.max(0, session.subagentsActive - 1);

      await recomputeSessionState(tx, session, scratch, serverNow, {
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

      // If a headless session has already ended, any signal raised for it lives at machine scope
      // without un-ending the finished session.
      if (session.endedAt && !session.attended) {
        await upsertConditionNonRegressing(tx, {
          machineId,
          sessionId: null,
          dedupeKey,
          tombstoneKeys: [
            signalSessionTombstoneKey(session.id),
            signalMachineTombstoneKey(machineId),
          ],
          kind: ev.payload.kind,
          tier: "needs_you",
          title: SIGNAL_TITLES[ev.payload.kind] ?? "Signal raised",
          detail: ev.payload.message ? ev.payload.message.slice(0, 240) : null,
          toolName: null,
          sourceLabel: "aoc signal",
          clearsOn: MACHINE_SIGNAL_CLEARS_ON,
          evidence: [],
          since: eventTime,
          streamId: ev.stream_id,
          seq: ev.seq,
          serverNow,
        });
        break;
      }

      if (session.endedAt) {
        break;
      }

      const opened = await upsertConditionNonRegressing(tx, {
        machineId,
        sessionId: session.id,
        dedupeKey,
        tombstoneKeys: [signalSessionTombstoneKey(session.id)],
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

      if (isNewerThanSession) {
        await recomputeSessionState(tx, session, scratch, serverNow, {
          lastEventAt: eventTime,
          streamId: ev.stream_id,
          seq: ev.seq,
          eventTime,
        });
      } else if (opened) {
        await recomputeSessionState(tx, session, scratch, serverNow, {
          eventTime,
        });
      }
      break;
    }

    case "signal.cleared": {
      await recordTombstone(tx, {
        machineId,
        dedupeKey: signalSessionTombstoneKey(session.id),
        streamId: ev.stream_id,
        seq: ev.seq,
        resolvedAt: eventTime,
        resolvedByEventId: ev.event_id,
        resolutionOutcome: "signal_cleared",
        serverNow,
      });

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
      let resolvedAny = false;
      for (const cond of openSignals) {
        const didResolve = await resolveConditionIfNewer(
          tx,
          cond,
          ev,
          eventTime,
          "signal_cleared",
          serverNow,
        );
        if (didResolve) resolvedAny = true;
      }

      if (!session.endedAt) {
        if (isNewerThanSession) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            lastEventAt: eventTime,
            streamId: ev.stream_id,
            seq: ev.seq,
            eventTime,
          });
        } else if (resolvedAny) {
          await recomputeSessionState(tx, session, scratch, serverNow, {
            eventTime,
          });
        }
      }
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
  role: ObserverRole = "machine",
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
      // Quotas are validated and stored separately. Collectors have no machine projection.
      latestSnapshot: role === "collector" ? null : { ...snapshot, quotas: [] },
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
 * 1 s internal sweep (`protocol-v0.md` §5 and §10):
 * 1. Machine connectivity by server receipt time (`last_snapshot_at`):
 *    - >= 60 s -> unreachable
 *    - >= 30 s -> stale
 *    - < 30 s  -> online
 * 2. Your-move 8 h aging to idle.
 * 3. Machine-scoped signals (including re-homed headless signals) 8 h aging.
 * 4. Finished headless sessions 10 min linger expiry (flips `finished` -> `ended`).
 * 5. Lazily expire pending enrollment requests.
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

    if (desired !== "online") {
      machineOnlineSince.delete(m.id);
    } else if (!machineOnlineSince.has(m.id)) {
      machineOnlineSince.set(m.id, nowMs);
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
      background: agentSessions.background,
      turnStartedAt: agentSessions.turnStartedAt,
    })
    .from(conditions)
    .innerJoin(agentSessions, eq(conditions.sessionId, agentSessions.id))
    .where(
      and(
        eq(conditions.tier, "your_move"),
        inArray(conditions.status, ["open", "stale"]),
        // `since` restarts when background work drains, so it counts even if events are older.
        drizzleSql`GREATEST(COALESCE(${agentSessions.lastEventAt}, ${conditions.since}), ${conditions.since}) <= ${agingCutoffIso}::timestamptz`,
      ),
    )
    // A Your move hidden behind running background work is not aging: the lead is busy.
    .then((rows) =>
      rows.filter((r) => !(r.turnStartedAt === null && isBackgroundBusy(r.background))),
    );

  if (expiredYourMove.length > 0) {
    const scratch = createBatchRuntimeScratch();
    await db.transaction(async (tx) => {
      const affectedSessionIds = new Set<string>();
      for (const row of expiredYourMove) {
        const updated = await tx
          .update(conditions)
          .set({
            status: "resolved",
            resolvedAt: now,
            resolutionOutcome: "aged_to_idle",
            updatedAt: now,
          })
          // Still open/stale: never overwrites a dismissal committed since the candidate read.
          .where(and(eq(conditions.id, row.conditionId), inArray(conditions.status, ["open", "stale"])))
          .returning({ id: conditions.id });
        if (row.sessionId && updated.length > 0) {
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

  // 3. Machine-scoped signals (including re-homed headless signals) 8 h aging
  const signalCutoff = new Date(nowMs - MACHINE_SIGNAL_TTL_MS);
  const expiredMachineSignals = await db
    .update(conditions)
    .set({
      status: "resolved",
      resolvedAt: now,
      resolutionOutcome: "aged_out",
      updatedAt: now,
    })
    .where(
      and(
        isNull(conditions.sessionId),
        inArray(conditions.kind, SIGNAL_KINDS),
        inArray(conditions.status, ["open", "stale"]),
        lte(conditions.since, signalCutoff),
      ),
    )
    .returning({ id: conditions.id });
  if (expiredMachineSignals.length > 0) {
    changed = true;
  }

  // 4. Silent headless runs: a run killed mid-turn sends no Stop, and the observer can only end
  // it when it recorded the process. Long silence on a machine that is up means it is gone.
  if (await endSilentHeadlessSessions(now)) {
    changed = true;
  }

  // 5. Finished headless sessions 10 min linger expiry (notifies SSE when they drop off)
  const finishedCutoff = new Date(nowMs - FINISHED_LINGER_MS);
  const expiredFinished = await db
    .update(agentSessions)
    .set({
      state: "ended",
      updatedAt: now,
    })
    .where(
      and(
        eq(agentSessions.state, "finished"),
        isNotNull(agentSessions.endedAt),
        lte(agentSessions.endedAt, finishedCutoff),
      ),
    )
    .returning({ id: agentSessions.id });
  if (expiredFinished.length > 0) {
    changed = true;
  }

  // 6. Lazily expire pending enrollment requests so Header.pendingEnrollmentCount stays fresh
  const expiredEnrollments = await expirePendingEnrollments(now);
  if (expiredEnrollments > 0) {
    changed = true;
  }

  return changed;
}

/**
 * Ends headless runs silent for `HEADLESS_SILENT_END_MS` on a machine online for at least
 * `HEADLESS_ONLINE_GRACE_MS`. Mirrors a headless `session.ended` (signals re-homed to the
 * machine, other conditions resolved) but goes straight to `ended`: it did not finish, it
 * vanished. A later `codex exec resume` re-announces and reopens it as usual.
 */
async function endSilentHeadlessSessions(now: Date): Promise<boolean> {
  const nowMs = now.getTime();
  const silentCutoffIso = new Date(nowMs - HEADLESS_SILENT_END_MS).toISOString();
  const candidates = await db
    .select()
    .from(agentSessions)
    .where(
      and(
        eq(agentSessions.attended, false),
        isNull(agentSessions.endedAt),
        drizzleSql`COALESCE(${agentSessions.lastEventAt}, ${agentSessions.updatedAt}) <= ${silentCutoffIso}::timestamptz`,
      ),
    );
  const silent = candidates.filter((s) => {
    const onlineSince = machineOnlineSince.get(s.machineId);
    // Background work the observer still sees running keeps its own pid watch.
    return (
      onlineSince !== undefined &&
      nowMs - onlineSince >= HEADLESS_ONLINE_GRACE_MS &&
      !isBackgroundBusy(s.background)
    );
  });
  if (silent.length === 0) return false;

  const scratch = createBatchRuntimeScratch();
  await db.transaction(async (tx) => {
    for (const candidate of silent) {
      const [session] = await tx
        .select()
        .from(agentSessions)
        .where(and(eq(agentSessions.id, candidate.id), isNull(agentSessions.endedAt)))
        .limit(1);
      // Spoke or ended since the candidate read: leave it to the event path.
      if (!session || (session.lastEventAt?.getTime() ?? 0) !== (candidate.lastEventAt?.getTime() ?? 0)) {
        continue;
      }
      const openConds = await tx
        .select()
        .from(conditions)
        .where(and(eq(conditions.sessionId, session.id), inArray(conditions.status, ["open", "stale"])));
      for (const cond of openConds) {
        await tx
          .update(conditions)
          .set(
            SIGNAL_KIND_SET.has(cond.kind)
              ? { sessionId: null, clearsOn: MACHINE_SIGNAL_CLEARS_ON, updatedAt: now }
              : { status: "resolved", resolvedAt: now, resolutionOutcome: "session_ended", updatedAt: now },
          )
          .where(eq(conditions.id, cond.id));
      }
      getScratchSubagents(scratch, session.id).clear();
      getScratchTools(scratch, session.id).clear();
      await recomputeSessionState(tx, session, scratch, now, {
        ended: true,
        endedAt: now,
        stateOverride: "ended",
        turnStartedAt: null,
        subagentsActive: 0,
        eventTime: now,
      });
      console.log(
        `[aoc-server] Ended silent headless session ${session.id} (${session.provider}, last event ${session.lastEventAt?.toISOString() ?? "never"})`,
      );
    }
  });
  commitBatchRuntimeScratch(scratch);
  return true;
}

export type DismissYourMoveResult =
  | {
      outcome: "dismissed";
      sessionId: string | null;
      /** The requested condition first, then any other open Your move on the same session. */
      conditionIds: string[];
      /** The session's projected state afterwards (`idle` unless something else holds it). */
      sessionState: string | null;
    }
  | { outcome: "not_found" }
  | { outcome: "wrong_tier"; tier: string };

/** Thrown inside the dismissal transaction to roll it back and report `not_found`. */
class DismissTargetGone extends Error {}

/**
 * The owner dismissed a Your move from the wall (`POST /api/v1/attention/:id/dismiss`).
 *
 * Resolves it like the 8 h aging in `runConnectivityAndAgingSweep` (status `resolved`,
 * `resolvedAt` now, outcome `dismissed`), then recomputes the session in the same transaction
 * so it counts as Idle at once. The wall shows one row per session, so any other open Your move
 * on that session goes with it; otherwise the session would stay in Your move.
 *
 * Dismissed is final for that condition row (that turn's dedupe key
 * `your_move:<session>:<turn>`): `upsertConditionNonRegressing` never reopens or re-arms a row
 * whose outcome is `dismissed`, and its reopening UPDATE carries that guard in its own WHERE, so
 * an ingestion that read the row before the dismissal committed waits on the row lock and then
 * updates nothing. A new turn has a new key, so it still raises a new Your move.
 *
 * Locking: the session row, then the session's open Your move rows, both NOWAIT, under a 200 ms
 * `lock_timeout`. Dismissal never waits on a lock for long, so it can't deadlock with ingestion
 * or aging; a busy lock raises 55P03 and the route retries with a short backoff. The session is
 * read under its lock, so the recompute never writes over a newer committed update, and the
 * Your move scan after it sees every sibling ingestion committed.
 *
 * Unlike aging, the recompute keeps the session's actual turn marker: a session with a newer
 * turn running (a late completion of an older turn opened this Your move) stays Working.
 *
 * Returns `not_found` for unknown or already resolved conditions (including one a sibling
 * dismissal just resolved) and `wrong_tier` for Needs you / machine items. The caller
 * broadcasts the change to wall clients.
 */
export async function dismissYourMove(
  database: typeof db | DbTx,
  conditionId: string,
  now: Date = new Date(),
): Promise<DismissYourMoveResult> {
  const scratch = createBatchRuntimeScratch();
  let result: DismissYourMoveResult;
  try {
    result = await database.transaction(async (tx): Promise<DismissYourMoveResult> => {
      // Unlocked read: which session, and is it a Your move at all.
      const [target] = await tx
        .select({ sessionId: conditions.sessionId, tier: conditions.tier, status: conditions.status })
        .from(conditions)
        .where(eq(conditions.id, conditionId))
        .limit(1);
      if (!target || (target.status !== "open" && target.status !== "stale")) {
        return { outcome: "not_found" };
      }
      if (target.tier !== "your_move") {
        return { outcome: "wrong_tier", tier: target.tier };
      }

      // Never wait on a lock: rows are taken NOWAIT, and `lock_timeout` bounds anything else
      // (a table lock, the recompute's own UPDATE). Both raise 55P03 and the route retries. A
      // transaction that never waits cannot be part of a deadlock cycle, and it gives up well
      // before `deadlock_timeout` (1 s), so a concurrent ingestion batch is never aborted.
      await tx.execute(drizzleSql`SET LOCAL lock_timeout = '200ms'`);

      // The session first, locked and read fresh. Ingestion updates the session row in the
      // same transaction as any condition it opens, so once we hold it every Your move that
      // ingestion committed is visible to the scan below, and none can commit until we do. The
      // recompute writes the whole row, so it starts from this latest version (a permission
      // request that landed after our first read keeps the session in Needs you).
      let session: AgentSessionRow | undefined;
      if (target.sessionId) {
        [session] = await tx
          .select()
          .from(agentSessions)
          .where(eq(agentSessions.id, target.sessionId))
          .limit(1)
          .for("update", { noWait: true });
      }

      // Then the session's open Your moves (or just this row).
      const locked = await tx
        .select({ id: conditions.id })
        .from(conditions)
        .where(
          and(
            target.sessionId
              ? eq(conditions.sessionId, target.sessionId)
              : eq(conditions.id, conditionId),
            eq(conditions.tier, "your_move"),
            inArray(conditions.status, ["open", "stale"]),
          ),
        )
        .for("update", { noWait: true });
      // Resolved (or re-homed) since the read.
      if (!locked.some((c) => c.id === conditionId)) throw new DismissTargetGone();

      const lockedIds = locked.map((c) => c.id);
      const updated = await tx
        .update(conditions)
        .set({
          status: "resolved",
          resolvedAt: now,
          resolutionOutcome: DISMISSED_OUTCOME,
          updatedAt: now,
        })
        .where(
          and(
            inArray(conditions.id, lockedIds),
            eq(conditions.tier, "your_move"),
            inArray(conditions.status, ["open", "stale"]),
          ),
        )
        .returning({ id: conditions.id });
      if (!updated.some((c) => c.id === conditionId)) throw new DismissTargetGone();
      const conditionIds = [conditionId, ...updated.map((c) => c.id).filter((id) => id !== conditionId)];

      let sessionState: string | null = session?.state ?? null;
      if (session && !session.endedAt) {
        // From the session's actual state: no `turnStartedAt: null` (that is aging's), so a
        // newer turn that is running keeps the session Working.
        await recomputeSessionState(tx, session, scratch, now, { eventTime: now });
        const [after] = await tx
          .select({ state: agentSessions.state })
          .from(agentSessions)
          .where(eq(agentSessions.id, session.id))
          .limit(1);
        sessionState = after?.state ?? null;
      }

      return { outcome: "dismissed", sessionId: target.sessionId, conditionIds, sessionState };
    });
  } catch (err) {
    if (err instanceof DismissTargetGone) return { outcome: "not_found" };
    throw err;
  }
  if (result.outcome === "dismissed") {
    commitBatchRuntimeScratch(scratch);
  }
  return result;
}
