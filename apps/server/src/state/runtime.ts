import { randomUUID } from "node:crypto";
import type { EventEnvelope, ObserverGapReason } from "@aoc/protocol";
import { and, gte, isNotNull } from "drizzle-orm";
import { db } from "../db";
import { agentSessions, telemetryEvents } from "../db/schema";

const BUCKET_MS = 30_000;
const BUCKET_COUNT = 30;
const BUCKET_RETENTION_BUCKETS = 34; // keep small buffer beyond 30 buckets (15 min)
const GAP_DISPLAY_TTL_MS = 15 * 60 * 1000;

export interface RunningToolInfo {
  toolUseId: string;
  toolLabel: string;
  startedAtMs: number;
}

export interface ObserverGapInfo {
  droppedCount: number;
  reason: ObserverGapReason;
  sinceMs: number;
  recordedAtMs: number;
}

/**
 * Process-lifetime runtime state for lightweight in-memory tracking:
 * - SSE streamId and monotonic seq counter
 * - Per-session 30s activity buckets (last 15 min, hydrated on startup)
 * - Per-session active subagent IDs and running tools (for evidence clauses)
 * - Per-machine recent observer.gap records
 */
class ServerRuntimeState {
  /** Stable for the lifetime of this server process (`protocol-v0.md` §8). */
  readonly streamId: string = `st_${randomUUID().replace(/-/g, "").slice(0, 12)}`;
  private seqCounter = 0;

  /** sessionId -> (bucketIndex -> eventCount) */
  private readonly activityBuckets = new Map<string, Map<number, number>>();

  /** sessionId -> Set<agent_id> */
  private readonly activeSubagents = new Map<string, Set<string>>();

  /** sessionId -> Map<tool_use_id, RunningToolInfo> */
  private readonly runningTools = new Map<string, Map<string, RunningToolInfo>>();

  /** machineId -> latest observer.gap info */
  private readonly observerGaps = new Map<string, ObserverGapInfo>();

  nextSeq(): number {
    this.seqCounter += 1;
    return this.seqCounter;
  }

  currentSeq(): number {
    return this.seqCounter;
  }

  recordActivity(sessionId: string, eventTimeMs: number): void {
    const bucket = Math.floor(eventTimeMs / BUCKET_MS);
    let buckets = this.activityBuckets.get(sessionId);
    if (!buckets) {
      buckets = new Map<number, number>();
      this.activityBuckets.set(sessionId, buckets);
    }
    buckets.set(bucket, Math.min(255, (buckets.get(bucket) ?? 0) + 1));

    const minBucket = Math.floor(Date.now() / BUCKET_MS) - BUCKET_RETENTION_BUCKETS;
    if (buckets.size > BUCKET_RETENTION_BUCKETS) {
      for (const key of buckets.keys()) {
        if (key < minBucket) {
          buckets.delete(key);
        }
      }
    }
  }

  /**
   * Returns 30 buckets (u8), oldest first, covering the last 15 minutes ending at `nowMs`.
   */
  getActivityBuckets(sessionId: string, nowMs: number): number[] {
    const currentBucket = Math.floor(nowMs / BUCKET_MS);
    const oldestBucket = currentBucket - (BUCKET_COUNT - 1);
    const buckets = this.activityBuckets.get(sessionId);

    const out = new Array<number>(BUCKET_COUNT).fill(0);
    if (!buckets) return out;

    for (let i = 0; i < BUCKET_COUNT; i++) {
      const count = buckets.get(oldestBucket + i);
      if (count) {
        out[i] = Math.min(255, count);
      }
    }
    return out;
  }

  getSubagentSetCopy(sessionId: string): Set<string> {
    const existing = this.activeSubagents.get(sessionId);
    return existing ? new Set(existing) : new Set<string>();
  }

  setSubagentSet(sessionId: string, set: Set<string>): void {
    if (set.size === 0) {
      this.activeSubagents.delete(sessionId);
    } else {
      this.activeSubagents.set(sessionId, set);
    }
  }

  getRunningToolsCopy(sessionId: string): Map<string, RunningToolInfo> {
    const existing = this.runningTools.get(sessionId);
    return existing ? new Map(existing) : new Map<string, RunningToolInfo>();
  }

  setRunningTools(sessionId: string, tools: Map<string, RunningToolInfo>): void {
    if (tools.size === 0) {
      this.runningTools.delete(sessionId);
    } else {
      this.runningTools.set(sessionId, tools);
    }
  }

  getPrimaryRunningTool(sessionId: string): RunningToolInfo | null {
    const tools = this.runningTools.get(sessionId);
    if (!tools || tools.size === 0) return null;
    // Return oldest currently running tool
    let oldest: RunningToolInfo | null = null;
    for (const info of tools.values()) {
      if (!oldest || info.startedAtMs < oldest.startedAtMs) {
        oldest = info;
      }
    }
    return oldest;
  }

  clearSessionRuntime(sessionId: string): void {
    this.activeSubagents.delete(sessionId);
    this.runningTools.delete(sessionId);
  }

  recordObserverGap(machineId: string, info: ObserverGapInfo): void {
    this.observerGaps.set(machineId, info);
  }

  getObserverGap(machineId: string, nowMs: number): ObserverGapInfo | null {
    const gap = this.observerGaps.get(machineId);
    if (!gap) return null;
    if (nowMs - gap.recordedAtMs > GAP_DISPLAY_TTL_MS) {
      this.observerGaps.delete(machineId);
      return null;
    }
    return gap;
  }

  /**
   * Hydrate the last 15 minutes of per-session 30s activity buckets from `telemetry_events`
   * on server boot so restarts preserve activity sparklines.
   */
  async hydrateActivityFromDb(): Promise<void> {
    const cutoff = new Date(Date.now() - BUCKET_COUNT * BUCKET_MS);
    const sessions = await db
      .select({
        id: agentSessions.id,
        machineId: agentSessions.machineId,
        provider: agentSessions.provider,
        providerSessionId: agentSessions.providerSessionId,
      })
      .from(agentSessions);

    const sessionKeyToId = new Map<string, string>();
    for (const s of sessions) {
      sessionKeyToId.set(`${s.machineId}\0${s.provider}\0${s.providerSessionId}`, s.id);
    }
    if (sessionKeyToId.size === 0) return;

    const recentEvents = await db
      .select({
        machineId: telemetryEvents.machineId,
        occurredAt: telemetryEvents.occurredAt,
        envelope: telemetryEvents.envelope,
      })
      .from(telemetryEvents)
      .where(
        and(
          gte(telemetryEvents.occurredAt, cutoff),
          isNotNull(telemetryEvents.envelope),
        ),
      );

    for (const row of recentEvents) {
      const env = row.envelope as EventEnvelope | null;
      if (!env?.session) continue;
      const key = `${row.machineId}\0${env.session.provider}\0${env.session.id}`;
      const sessionId = sessionKeyToId.get(key);
      if (sessionId) {
        this.recordActivity(sessionId, row.occurredAt.getTime());
      }
    }
  }
}

export const runtime = new ServerRuntimeState();
