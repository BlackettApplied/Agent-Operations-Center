/** The message queue. A machine picks its messages up with each heartbeat and reports back in the next. */
import type { MessageResult, MessageStatus, SessionMessage, SessionRow, WallMessage, WallMessageKind } from "@aoc/protocol";
import { and, asc, desc, eq, exists, gt, inArray, isNull, lt, ne, or, sql } from "drizzle-orm";
import { db } from "../db";
import { agentSessions, conditions, machines, messages } from "../db/schema";
import type { DbTx } from "../projection/engine";
import type { StoredSnapshot } from "../quota/accounts";
import { titleOf } from "./fleet";
import { cut } from "./text";

/** Hand a message over again when its result has not come back by now. */
const RESEND_MS = 60_000;
/** Undelivered by now: the moment has passed. AOC's own notes describe right now, so theirs passes soon. */
const EXPIRE_MS = 24 * 3600_000;
const NOTE_EXPIRE_MS = 10 * 60_000;
const PER_HEARTBEAT = 20;
const WALL_MAX = 50;

type Tx = Pick<DbTx, "select" | "insert" | "update">;
const UUID = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;

/** Machines whose owner turned messages on: only those report results, even an empty list. */
export async function messagingMachines(): Promise<Set<string>> {
  const rows = await db.select({ id: machines.id }).from(machines)
    .where(and(eq(machines.connectivity, "online"), sql`jsonb_typeof(${machines.latestSnapshot}->'message_results') = 'array'`));
  return new Set(rows.map((r) => r.id));
}

export interface NewMessage {
  kind: WallMessageKind;
  to: SessionRow;
  body: string;
  text: string;
  from?: { session: SessionRow | null; machine: string } | null;
  streak?: number;
}

export async function queueMessage(tx: Tx, m: NewMessage): Promise<string> {
  const [row] = await tx.insert(messages).values({
    kind: m.kind,
    fromSessionId: m.from?.session?.sessionId ?? null,
    fromTitle: m.from?.session ? titleOf(m.from.session) : null,
    fromMachine: m.from?.machine ?? null,
    toSessionId: m.to.sessionId,
    toMachineId: m.to.machineId,
    toTitle: titleOf(m.to),
    body: m.body,
    text: m.text,
    streak: m.streak ?? null,
  }).returning({ id: messages.id });
  return row!.id;
}

/** Give up on messages nobody picked up, also for a machine that is offline or has messages off. */
export async function expireMessages(tx: Tx, now: Date): Promise<number> {
  const before = (ms: number) => lt(messages.createdAt, new Date(now.getTime() - ms));
  const expired = await tx.update(messages)
    .set({ status: "failed", settledAt: now, error: "it was not delivered in time" })
    .where(and(eq(messages.status, "queued"), or(before(EXPIRE_MS), and(ne(messages.kind, "agent"), before(NOTE_EXPIRE_MS)))))
    .returning({ id: messages.id });
  return expired.length;
}

/** Record what a machine did with its messages, then hand it the ones still waiting. */
export async function exchangeMessages(
  tx: Tx, machineId: string, results: MessageResult[] | undefined, now: Date,
): Promise<{ messages: SessionMessage[] | undefined; settled: number }> {
  if (!Array.isArray(results)) return { messages: undefined, settled: 0 };
  let settled = 0;
  for (const r of results.slice(0, 200)) {
    if (!r || typeof r.id !== "string" || !UUID.test(r.id)) continue;
    const status: MessageStatus = r.delivered === true ? "delivered" : "failed";
    const done = await tx.update(messages).set({
      status, settledAt: now,
      error: status === "failed" ? cut(String(r.error ?? "it could not be delivered"), 0, 200) : null,
    }).where(and(eq(messages.id, r.id), eq(messages.toMachineId, machineId), eq(messages.status, "queued")))
      .returning({ id: messages.id });
    settled += done.length;
  }
  const waiting = or(isNull(messages.sentAt), lt(messages.sentAt, new Date(now.getTime() - RESEND_MS)));
  // A thread that started waiting on the owner after AOC wrote its note is left alone.
  const dropped = await tx.update(messages)
    .set({ status: "failed", settledAt: now, error: "the thread is waiting for you" })
    .where(and(eq(messages.toMachineId, machineId), eq(messages.status, "queued"), ne(messages.kind, "agent"),
      waiting, exists(tx.select({ one: sql`1` }).from(conditions).where(and(
        eq(conditions.sessionId, messages.toSessionId), eq(conditions.tier, "needs_you"), inArray(conditions.status, ["open", "stale"]),
      )))))
    .returning({ id: messages.id });
  settled += dropped.length;
  const due = await tx.select({
    id: messages.id, text: messages.text, provider: agentSessions.provider, session: agentSessions.providerSessionId,
  }).from(messages).innerJoin(agentSessions, eq(agentSessions.id, messages.toSessionId))
    .where(and(eq(messages.toMachineId, machineId), eq(messages.status, "queued"), eq(agentSessions.provider, "claude_code"), waiting))
    .orderBy(asc(messages.createdAt)).limit(PER_HEARTBEAT);
  if (due.length > 0) {
    await tx.update(messages).set({ sentAt: now }).where(inArray(messages.id, due.map((d) => d.id)));
  }
  return {
    settled,
    messages: due.map((d) => ({
      id: d.id, text: d.text, session: { provider: d.provider as SessionMessage["session"]["provider"], id: d.session },
    })),
  };
}

/** Messages of the last day, newest first. */
export async function recentMessages(tx: Pick<DbTx, "select">, now: Date): Promise<WallMessage[]> {
  const rows = await tx.select({ m: messages, machine: machines.alias }).from(messages)
    .innerJoin(machines, eq(machines.id, messages.toMachineId))
    .where(gt(messages.createdAt, new Date(now.getTime() - EXPIRE_MS)))
    .orderBy(desc(messages.createdAt)).limit(WALL_MAX);
  return rows.map(({ m, machine }) => ({
    id: m.id, kind: m.kind, at: m.createdAt.getTime(), from: m.fromTitle, fromMachine: m.fromMachine,
    to: m.toTitle, toMachine: machine, toSessionId: m.toSessionId, text: cut(m.body, 0, 600), status: m.status, error: m.error,
  }));
}

/** Free space per drive. Older observers report only the drive they live on, without its size. */
export function disksOf(snapshot: StoredSnapshot | null | undefined) {
  const metrics = snapshot?.metrics;
  const size = (n: unknown): n is number => typeof n === "number" && Number.isFinite(n) && n >= 0;
  const disks = (Array.isArray(metrics?.disks) ? metrics.disks : [])
    .filter((d) => d && typeof d.name === "string" && d.name && size(d.free_mb) && size(d.total_mb))
    .slice(0, 26).map((d) => ({ name: d.name.slice(0, 60), free_mb: d.free_mb, total_mb: d.total_mb }));
  if (disks.length > 0) return disks;
  return size(metrics?.disk_free_mb) ? [{ name: "disk", free_mb: metrics.disk_free_mb, total_mb: 0 }] : [];
}

/** Memory still free, in MB, or null when the machine hasn't said. */
export function freeMemoryOf(snapshot: StoredSnapshot | null | undefined): number | null {
  const { mem_used_mb: used, mem_total_mb: total } = snapshot?.metrics ?? {};
  return typeof used === "number" && typeof total === "number" && total > 0 && used >= 0 ? Math.max(0, total - used) : null;
}
