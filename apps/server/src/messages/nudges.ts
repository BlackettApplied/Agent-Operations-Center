/**
 * The messages AOC writes by itself, checked once a minute: a low-disk warning and a note about
 * almost no free memory to the leads working on that machine, and a check-in to a working lead that
 * has gone quiet.
 */
import type { SessionRow, WallSnapshot } from "@aoc/protocol";
import { and, desc, eq, gt, inArray, sql } from "drizzle-orm";
import { db } from "../db";
import { agentSessions, machines, messages, telemetryEvents } from "../db/schema";
import { buildWallSnapshot } from "../wall/builder";
import { wallBroadcaster } from "../wall/sse";
import { reachable, titleOf } from "./fleet";
import { disksOf, expireMessages, freeMemoryOf, messagingMachines, queueMessage } from "./store";
import { checkInText, diskText, memoryText } from "./text";

const TICK_MS = 60_000;
const MINUTE = 60_000;
/** Under the hour an agent's prompt cache lasts, so a check-in is cheap and keeps it warm. */
export const CHECK_IN_MINUTES = 55;
/** After this many check-ins in a row with nothing moving, stop asking and tell the owner. */
export const MAX_CHECK_INS = 3;
const GB = 1024;
/** Warn at each of these (GB free), once; the higher one again only after space comes back. */
const LOW_GB = 25;
const VERY_LOW_GB = 10;
const LOW_CLEARED_GB = 30;
const VERY_LOW_CLEARED_GB = 15;

/** The warning level a drive is at now, given the one it was last warned at. `send`: say so. */
export function diskLevel(freeMb: number, warned: number | undefined): { level: number | undefined; send: boolean } {
  const free = freeMb / GB;
  if (free < VERY_LOW_GB) return { level: VERY_LOW_GB, send: warned !== VERY_LOW_GB };
  if (warned === VERY_LOW_GB && free < VERY_LOW_CLEARED_GB) return { level: VERY_LOW_GB, send: false };
  if (free < LOW_GB) return { level: LOW_GB, send: warned === undefined };
  if (warned !== undefined && free < LOW_CLEARED_GB) return { level: LOW_GB, send: false };
  return { level: undefined, send: false };
}

/** A runaway script takes the last memory within minutes, so two checks in a row are enough. */
const LOW_MEMORY_MB = 1 * GB;
const LOW_MEMORY_CHECKS = 2;
/** Say it again only after this much was free, and not more often than this: big builds come and go. */
const MEMORY_CLEARED_MB = 4 * GB;
const MEMORY_AGAIN_MS = 120 * MINUTE;

export interface MemorySeen { low: number; told: boolean; at: number; }

/** Counts the checks with almost no free memory. `due`: tell the leads there now. */
export function memoryCheck(freeMb: number, seen: MemorySeen | undefined, now: number): { seen: MemorySeen; due: boolean } {
  const { low, told, at } = seen ?? { low: 0, told: false, at: -Infinity };
  if (freeMb >= LOW_MEMORY_MB) return { seen: { low: 0, told: told && freeMb < MEMORY_CLEARED_MB, at }, due: false };
  return { seen: { low: low + 1, told, at }, due: low + 1 >= LOW_MEMORY_CHECKS && !told && now - at >= MEMORY_AGAIN_MS };
}

/** When this working lead last did anything. Between turns only its own words count, not its agents' activity. */
export function quietSince(s: SessionRow): number {
  return s.turnStartedAt !== null
    ? Math.max(s.turnStartedAt, s.lastEventAt ?? 0, s.lastMessageAt ?? 0)
    : s.lastMessageAt ?? s.stateSince;
}

export interface LastCheckIn { at: number; streak: number; }
const DUE_MS = CHECK_IN_MINUTES * MINUTE;
/** Turns since the last check-in, which starts one itself. The owner's own prompt always counts. */
export const gotMoving = (turns: { total: number; byOwner: number }) => turns.byOwner > 0 || turns.total > 1;

/** What to do about a quiet lead: ask again (making `streak` in a row), hand it to the owner, or nothing yet. */
export function nextCheckIn(
  now: number, quiet: number, last: LastCheckIn | null, moving: boolean,
): { ask: number } | { stuck: number } | null {
  if (now - quiet < DUE_MS || (last && now - last.at < DUE_MS)) return null;
  if (!last || moving) return { ask: 1 };
  return last.streak >= MAX_CHECK_INS ? { stuck: last.streak } : { ask: last.streak + 1 };
}

const atWork = (wall: WallSnapshot, on: ReadonlySet<string>) =>
  wall.sessions.filter((s) => s.state === "working" && s.attended && reachable(s, on));

async function turnsSince(s: SessionRow, providerSessionId: string, since: Date) {
  const [row] = await db.select({
    total: sql<number>`count(*)::int`,
    byOwner: sql<number>`(count(*) filter (where ${telemetryEvents.envelope}->'payload'->>'by_agent' is distinct from 'true'))::int`,
  }).from(telemetryEvents).where(and(
    eq(telemetryEvents.machineId, s.machineId), gt(telemetryEvents.receivedAt, since),
    eq(telemetryEvents.eventType, "turn.started"),
    sql`${telemetryEvents.envelope}->'session'->>'provider' = ${s.provider}`,
    sql`${telemetryEvents.envelope}->'session'->>'id' = ${providerSessionId}`,
  ));
  return row ?? { total: 0, byOwner: 0 };
}

async function checkIns(wall: WallSnapshot, on: ReadonlySet<string>, now: Date): Promise<boolean> {
  let changed = false;
  for (const s of atWork(wall, on)) {
    // Already with the owner; the thread's next turn takes the mark off again (projection/engine.ts).
    if (s.stuckCheckIns !== undefined || now.getTime() - quietSince(s) < DUE_MS) continue;
    const [last] = await db.select().from(messages)
      .where(and(eq(messages.toSessionId, s.sessionId), eq(messages.kind, "check_in")))
      .orderBy(desc(messages.createdAt)).limit(1);
    if (last && now.getTime() - last.createdAt.getTime() < DUE_MS) continue;
    const [session] = await db.select({ id: agentSessions.providerSessionId }).from(agentSessions)
      .where(eq(agentSessions.id, s.sessionId));
    if (!session) continue;
    // One that failed counts too: a thread AOC can't reach for hours is also the owner's to look at.
    const next = nextCheckIn(now.getTime(), quietSince(s), last ? { at: last.createdAt.getTime(), streak: last.streak ?? 1 } : null,
      last ? gotMoving(await turnsSince(s, session.id, last.createdAt)) : true);
    if (next && "ask" in next) {
      const text = checkInText(CHECK_IN_MINUTES);
      await queueMessage(db, { kind: "check_in", to: s, body: text, text, streak: next.ask });
      changed = true;
    } else if (next) {
      await db.update(agentSessions).set({ stuckCheckIns: next.stuck }).where(eq(agentSessions.id, s.sessionId));
      changed = true;
    }
  }
  return changed;
}

/** Whether the last disk warning on this machine reached nobody, long enough ago to try again. */
async function lastWarningLost(machineId: string, now: Date): Promise<boolean> {
  const rows = await db.select({ at: messages.createdAt, status: messages.status }).from(messages)
    .where(and(eq(messages.toMachineId, machineId), eq(messages.kind, "disk")))
    .orderBy(desc(messages.createdAt)).limit(50);
  // One warning's messages are written in one transaction, so they share its time.
  const at = rows[0]?.at.getTime();
  return at !== undefined && now.getTime() - at >= DUE_MS
    && rows.filter((r) => r.at.getTime() === at).every((r) => r.status === "failed");
}

async function diskWarnings(wall: WallSnapshot, on: ReadonlySet<string>, now: Date): Promise<boolean> {
  const rows = await db.select({
    id: machines.id, name: machines.alias, snapshot: machines.latestSnapshot, warned: machines.diskWarned,
  }).from(machines).where(inArray(machines.id, [...on]));
  let changed = false;
  for (const m of rows) {
    const here = atWork(wall, on).filter((s) => s.machineId === m.id);
    const drives = disksOf(m.snapshot);
    // A drive that is unplugged for a moment keeps its level.
    const lost = here.length > 0 && Object.keys(m.warned).length > 0 && await lastWarningLost(m.id, now);
    const warned = lost ? {} : { ...m.warned };
    const low: typeof drives = [];
    for (const d of drives) {
      const { level, send } = diskLevel(d.free_mb, warned[d.name]);
      // Nobody working there to tell: leave it for the lead that starts next.
      if (send && here.length === 0) continue;
      if (send) low.push(d);
      if (level === undefined) delete warned[d.name];
      else warned[d.name] = level;
    }
    const names = [...new Set([...Object.keys(warned), ...Object.keys(m.warned)])];
    if (!lost && names.every((n) => warned[n] === m.warned[n])) continue;
    await db.transaction(async (tx) => {
      await tx.update(machines).set({ diskWarned: warned }).where(eq(machines.id, m.id));
      for (const d of low) {
        for (const s of here) {
          const text = diskText(m.name, d.free_mb, drives.length > 1 ? d.name : null,
            here.filter((o) => o !== s).map(titleOf));
          await queueMessage(tx, { kind: "disk", to: s, body: text, text });
        }
      }
    });
    changed ||= low.length > 0;
  }
  return changed;
}

/** Kept here only: after a restart, the worst that can happen is one more note. */
const memorySeen = new Map<string, MemorySeen>();

async function memoryNotes(wall: WallSnapshot, on: ReadonlySet<string>, now: Date): Promise<boolean> {
  const rows = await db.select({ id: machines.id, name: machines.alias, snapshot: machines.latestSnapshot })
    .from(machines).where(inArray(machines.id, [...on]));
  let changed = false;
  for (const m of rows) {
    const free = freeMemoryOf(m.snapshot);
    if (free === null) continue;
    const { seen, due } = memoryCheck(free, memorySeen.get(m.id), now.getTime());
    memorySeen.set(m.id, seen);
    const here = due ? atWork(wall, on).filter((s) => s.machineId === m.id) : [];
    // Nobody working there to tell: leave it for the lead that starts next.
    if (here.length === 0) continue;
    const text = memoryText(m.name, free);
    for (const s of here) await queueMessage(db, { kind: "memory", to: s, body: text, text });
    memorySeen.set(m.id, { ...seen, told: true, at: now.getTime() });
    changed = true;
  }
  return changed;
}

export async function nudge(now = new Date()): Promise<void> {
  if (await expireMessages(db, now) > 0) wallBroadcaster.notifyChange();
  const on = await messagingMachines();
  if (on.size === 0) return;
  const wall = await buildWallSnapshot();
  const results = await Promise.allSettled([
    diskWarnings(wall, on, now), memoryNotes(wall, on, now), checkIns(wall, on, now),
  ]);
  for (const r of results) {
    if (r.status === "rejected") console.error("[messages] nudge failed:", r.reason);
  }
  if (results.some((r) => r.status === "fulfilled" && r.value)) wallBroadcaster.notifyChange();
}

let running = false;
export function startNudges(): void {
  setInterval(async () => {
    if (running) return;
    running = true;
    try {
      await nudge();
    } catch (err) {
      console.error("[messages] nudge failed:", err);
    } finally {
      running = false;
    }
  }, TICK_MS);
}
