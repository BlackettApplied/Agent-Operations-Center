#!/usr/bin/env bun
/**
 * Verifies dismissing a Your move from the wall (`POST /api/v1/attention/:id/dismiss`) against a
 * live `@aoc/server` and its (scratch!) Postgres. Events are applied straight through the
 * projection engine in this process, so no observer keys or signing are needed; the route, its
 * auth and the SSE push are exercised over HTTP.
 *
 *   DATABASE_URL=postgres://...scratch... SERVER_URL=http://127.0.0.1:3112 \
 *   AOC_OWNER_PASSWORD=<the server's> bun run apps/server/scripts/verify-dismiss.ts
 *
 * Covers:
 * 1. Auth: 401 without an owner session.
 * 2. 404 for a malformed / unknown id, 409 for a Needs you item.
 * 3. Dismiss resolves the condition (resolved, resolvedAt, outcome "dismissed"), the session is
 *    Idle in the same transaction, and wall clients get a fresh SSE snapshot.
 * 4. 404 for an already dismissed item.
 * 5. Late or replayed ends of the dismissed turn never reopen it: the same event (same
 *    stream/seq), an out-of-order duplicate, a reset stream from before the dismissal, a HIGHER
 *    seq than anything seen, and a reset stream from after the dismissal.
 * 6. A new turn on the same session still raises a new Your move when it finishes.
 * 7. Engine: `dismissYourMove` returns not_found / wrong_tier, and dismisses a `stale` item.
 * 8. Races, reproduced with two extra connections and explicit transactions (the dismissal locks
 *    its rows NOWAIT and never waits; ingestion and aging lock exactly as before the feature):
 *    - an ingestion that read the row before the dismissal committed, committing after it;
 *    - real ingestion whose reopening UPDATE waits on the uncommitted dismissal's row lock,
 *      then updates 0 rows;
 *    - two concurrent sibling dismissals over HTTP (never a lock waiter, no 5xx; the route
 *      retries 55P03 with backoff);
 *    - a dismissal while an ingestion has an uncommitted newer session update (a permission
 *      request): retried, it keeps the update (Needs you, permission open);
 *    - a dismissal inside an ingestion batch (session locked by event 1, condition touched by
 *      event 2): fails fast with 55P03, the batch commits, the retry applies;
 *    - a dismissal while a batch opens a sibling Your move: dismissed with it, session Idle;
 *    - the aging sweep picking the row before the dismissal commits: its guarded UPDATE
 *      updates 0 rows, outcome stays "dismissed" and the session is not recomputed.
 * 9. A dismissal while a newer turn runs leaves the session Working.
 */
import type { EventEnvelope, WallSnapshot } from "@aoc/protocol";
import { and, eq } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import { db, sql } from "../src/db";
import * as schema from "../src/db/schema";
import {
  agentSessions,
  conditions,
  conditionTombstones,
  machines,
  observerRegistrations,
} from "../src/db/schema";
import {
  applyEventInTx,
  commitBatchRuntimeScratch,
  createBatchRuntimeScratch,
  type DismissYourMoveResult,
  dismissYourMove,
  runConnectivityAndAgingSweep,
} from "../src/projection/engine";

if (!process.env.DATABASE_URL) {
  console.error("Refusing to run without an explicit DATABASE_URL (use a scratch database).");
  process.exit(2);
}

const SERVER_URL = (process.env.SERVER_URL ?? "http://127.0.0.1:3112").replace(/\/+$/, "");
const OWNER_PASSWORD = process.env.AOC_OWNER_PASSWORD;
if (!OWNER_PASSWORD) {
  console.error("Set AOC_OWNER_PASSWORD to the server's owner password.");
  process.exit(2);
}

function assert(cond: unknown, msg: string): asserts cond {
  if (!cond) throw new Error(`ASSERTION FAILED: ${msg}`);
}

let passed = 0;
function ok(msg: string): void {
  passed += 1;
  console.log(`  ok  ${msg}`);
}

async function req(
  method: string,
  path: string,
  opts?: { body?: unknown; cookie?: string },
): Promise<{ status: number; json: any; setCookie: string | null }> {
  const headers: Record<string, string> = {};
  if (opts?.body !== undefined) headers["Content-Type"] = "application/json";
  if (opts?.cookie) headers.Cookie = opts.cookie;
  const res = await fetch(`${SERVER_URL}${path}`, {
    method,
    headers,
    body: opts?.body !== undefined ? JSON.stringify(opts.body) : undefined,
  });
  const text = await res.text();
  let json: any = null;
  try {
    json = JSON.parse(text);
  } catch {
    // not JSON
  }
  return { status: res.status, json, setCookie: res.headers.get("set-cookie") };
}

/** Collects `snapshot` events from `GET /api/v1/stream`. */
function openStream(cookie: string) {
  const snapshots: WallSnapshot[] = [];
  const ctrl = new AbortController();
  const done = (async () => {
    const res = await fetch(`${SERVER_URL}/api/v1/stream`, {
      headers: { Cookie: cookie, Accept: "text/event-stream" },
      signal: ctrl.signal,
    });
    assert(res.status === 200 && res.body, `stream status ${res.status}`);
    const reader = res.body.getReader();
    const decoder = new TextDecoder();
    let buf = "";
    for (;;) {
      const { value, done } = await reader.read();
      if (done) return;
      buf += decoder.decode(value, { stream: true });
      let idx: number;
      while ((idx = buf.indexOf("\n\n")) >= 0) {
        const block = buf.slice(0, idx);
        buf = buf.slice(idx + 2);
        const event = /^event: ?(.*)$/m.exec(block)?.[1];
        const data = block
          .split("\n")
          .filter((l) => l.startsWith("data:"))
          .map((l) => l.replace(/^data: ?/, ""))
          .join("\n");
        if (event === "snapshot" && data) snapshots.push(JSON.parse(data) as WallSnapshot);
      }
    }
  })().catch((err) => {
    if ((err as Error).name !== "AbortError") throw err;
  });
  return {
    snapshots,
    async waitFor(pred: (s: WallSnapshot) => boolean, ms = 4000): Promise<WallSnapshot> {
      const until = Date.now() + ms;
      for (;;) {
        const hit = snapshots.find(pred);
        if (hit) return hit;
        if (Date.now() > until) throw new Error("ASSERTION FAILED: no matching SSE snapshot");
        await Bun.sleep(50);
      }
    },
    close: async () => {
      ctrl.abort();
      await done;
    },
  };
}

const S1 = `dismiss-s1-${crypto.randomUUID()}`;
const S2 = `dismiss-s2-${crypto.randomUUID()}`;
let machineId = "";
let stream: ReturnType<typeof openStream> | null = null;

function envelope(
  type: string,
  seq: number,
  session: { provider: "claude" | "codex"; id: string },
  turn: string | null,
  payload: Record<string, unknown>,
  opts?: { stream?: string; at?: Date },
): EventEnvelope {
  return {
    v: 1,
    event_id: crypto.randomUUID(),
    stream_id: opts?.stream ?? S1,
    seq,
    occurred_at: (opts?.at ?? new Date()).toISOString(),
    source: { kind: "agent_hook", provider: session.provider, provider_version: null, adapter_version: "test" },
    session,
    turn_id: turn,
    type,
    payload,
  } as unknown as EventEnvelope;
}

async function apply(...events: EventEnvelope[]): Promise<void> {
  const scratch = createBatchRuntimeScratch();
  const now = new Date();
  await db.transaction(async (tx) => {
    for (const ev of events) await applyEventInTx(tx, machineId, ev, now, scratch);
  });
  commitBatchRuntimeScratch(scratch);
}

async function keepOnline(): Promise<void> {
  await db
    .update(machines)
    .set({ connectivity: "online", lastSnapshotAt: new Date(), lastHeartbeatAt: new Date() })
    .where(eq(machines.id, machineId));
}

async function sessionRow(providerSessionId: string) {
  const [s] = await db
    .select()
    .from(agentSessions)
    .where(and(eq(agentSessions.machineId, machineId), eq(agentSessions.providerSessionId, providerSessionId)));
  assert(s, `session ${providerSessionId} exists`);
  return s;
}

async function conditionByKey(dedupeKey: string) {
  const [c] = await db
    .select()
    .from(conditions)
    .where(and(eq(conditions.machineId, machineId), eq(conditions.dedupeKey, dedupeKey)));
  return c ?? null;
}

const STARTED = (project: string) => ({
  project,
  branch: "main",
  host_app: "vscode",
  source: "startup",
  attended: true,
  parent: null,
});

async function main(): Promise<void> {
  console.log(`verify-dismiss against ${SERVER_URL}`);
  const health = await req("GET", "/api/v1/health");
  assert(health.status === 200, "server healthy");

  // Seed an approved, online machine.
  const [m] = await db
    .insert(machines)
    .values({ alias: "dismiss-test", os: "macos", connectivity: "online", lastSnapshotAt: new Date() })
    .returning();
  machineId = m!.id;
  await db.insert(observerRegistrations).values({
    machineId,
    installationId: `inst-${crypto.randomUUID()}`,
    pubkey: `pk-${crypto.randomUUID()}`,
    keyFingerprint: `fp-${crypto.randomUUID()}`,
    status: "approved",
  });

  const A = { provider: "claude" as const, id: `sess-a-${crypto.randomUUID()}` };
  const B = { provider: "codex" as const, id: `sess-b-${crypto.randomUUID()}` };

  // Session A: one finished turn (T1), then a late tool hook from that same turn.
  await apply(
    envelope("session.started", 1, A, null, STARTED("dismiss-proj")),
    envelope("turn.started", 2, A, "T1", {}),
    envelope("turn.completed", 3, A, "T1", { excerpt: null }),
  );
  await apply(
    envelope("tool.completed", 6, A, "T1", { tool_use_id: "late-tool", duration_ms: null, resolved_request_id: null }),
  );
  // Session B: blocked on a permission (Needs you).
  await apply(
    envelope("session.started", 10, B, null, STARTED("other-proj")),
    envelope("turn.started", 11, B, "U1", {}),
    envelope("permission.requested", 12, B, "U1", {
      tool_label: "Bash",
      tool_use_id: "tool-b",
      correlation: "exact",
      request_id: null,
    }),
  );

  const sessA = await sessionRow(A.id);
  const ymKey1 = `your_move:${sessA.id}:T1`;
  const ym1 = await conditionByKey(ymKey1);
  assert(ym1 && ym1.status === "open" && ym1.tier === "your_move", "T1 Your move is open");
  assert(sessA.state === "your_move", `session A is your_move (got ${sessA.state})`);
  const sessB = await sessionRow(B.id);
  const [nyB] = await db
    .select()
    .from(conditions)
    .where(and(eq(conditions.sessionId, sessB.id), eq(conditions.tier, "needs_you")));
  assert(nyB && nyB.status === "open", "B Needs you is open");
  ok("seeded: A in Your move (T1), B in Needs you");

  // 1. Auth
  const anon = await req("POST", `/api/v1/attention/${ym1.id}/dismiss`);
  assert(anon.status === 401, `unauthenticated dismiss -> 401 (got ${anon.status})`);
  ok("401 without an owner session");

  const login = await req("POST", "/api/v1/auth/login", { body: { password: OWNER_PASSWORD } });
  assert(login.status === 200 && login.setCookie, `login (got ${login.status})`);
  const cookie = login.setCookie.split(";")[0]!;

  await keepOnline();
  stream = openStream(cookie);
  await stream.waitFor((s) => s.attention.some((a) => a.id === ym1.id));
  ok("SSE initial snapshot shows the Your move");

  // 2. Bad ids and wrong tier
  const bad = await req("POST", "/api/v1/attention/not-a-uuid/dismiss", { cookie });
  assert(bad.status === 404, `malformed id -> 404 (got ${bad.status})`);
  const unknown = await req("POST", `/api/v1/attention/${crypto.randomUUID()}/dismiss`, { cookie });
  assert(unknown.status === 404, `unknown id -> 404 (got ${unknown.status})`);
  const wrongTier = await req("POST", `/api/v1/attention/${nyB.id}/dismiss`, { cookie });
  assert(wrongTier.status === 409, `needs_you -> 409 (got ${wrongTier.status})`);
  const nyAfter = await conditionByKey(nyB.dedupeKey);
  assert(nyAfter?.status === "open", "Needs you untouched by the 409");
  ok("404 malformed/unknown id, 409 for Needs you (left open)");

  // 3. Dismiss
  const before = Date.now();
  const res = await req("POST", `/api/v1/attention/${ym1.id}/dismiss`, { cookie });
  assert(res.status === 200 && res.json?.ok === true, `dismiss -> 200 (got ${res.status} ${JSON.stringify(res.json)})`);
  assert(res.json.sessionState === "idle", `response sessionState idle (got ${res.json.sessionState})`);
  assert(res.json.dismissed?.[0] === ym1.id, "response lists the dismissed id");
  const ym1After = await conditionByKey(ymKey1);
  assert(ym1After?.status === "resolved", "condition resolved");
  assert(ym1After.resolutionOutcome === "dismissed", "outcome dismissed");
  assert(ym1After.resolvedAt && ym1After.resolvedAt.getTime() >= before - 1000, "resolvedAt is now");
  const sessAIdle = await sessionRow(A.id);
  assert(sessAIdle.state === "idle", `session A idle (got ${sessAIdle.state})`);
  const tombs = await db
    .select()
    .from(conditionTombstones)
    .where(and(eq(conditionTombstones.machineId, machineId), eq(conditionTombstones.dedupeKey, ymKey1)));
  assert(tombs.length === 0, "no per-key dismissal tombstone (dismissed lives on the condition row)");
  ok("dismiss: resolved/dismissed, session Idle, no tombstone watermark");

  const pushed = await stream.waitFor(
    (s) =>
      !s.attention.some((a) => a.id === ym1.id) &&
      s.sessions.some((x) => x.sessionId === sessA.id && x.state === "idle"),
  );
  assert(pushed.header.yourMoveCount === 0, "pushed header has no Your move");
  ok("SSE pushed a snapshot with A in Idle and the item gone");

  // 4. Already dismissed
  const again = await req("POST", `/api/v1/attention/${ym1.id}/dismiss`, { cookie });
  assert(again.status === 404, `second dismiss -> 404 (got ${again.status})`);
  ok("404 for an already dismissed item");

  // 5. Replays of T1's end never reopen it
  const stillDismissed = async (label: string) => {
    const c = await conditionByKey(ymKey1);
    assert(c?.status === "resolved" && c.resolutionOutcome === "dismissed", `${label}: still dismissed (got ${c?.status}/${c?.resolutionOutcome})`);
    const open = await db
      .select()
      .from(conditions)
      .where(and(eq(conditions.sessionId, sessA.id), eq(conditions.tier, "your_move"), eq(conditions.status, "open")));
    assert(open.length === 0, `${label}: no open Your move`);
    const s = await sessionRow(A.id);
    assert(s.state === "idle", `${label}: session idle (got ${s.state})`);
  };
  await apply(envelope("turn.completed", 3, A, "T1", { excerpt: null }));
  await stillDismissed("same turn end replayed (same stream/seq)");
  ok("replay of the same turn end (S1/3) keeps it dismissed");
  await apply(envelope("turn.completed", 5, A, "T1", { excerpt: null }));
  await stillDismissed("out-of-order duplicate turn end (S1/5 < high water 6)");
  ok("out-of-order duplicate turn end (S1/5) keeps it dismissed");
  await apply(
    envelope("turn.completed", 1, A, "T1", { excerpt: null }, { stream: S2, at: new Date(before - 60_000) }),
  );
  await stillDismissed("reset stream replay from before the dismissal");
  ok("turn end from a reset stream, before the dismissal (S2/1), keeps it dismissed");
  // Higher seq than anything seen (8 > session high water 6), stamped before the dismissal.
  await apply(envelope("turn.completed", 8, A, "T1", { excerpt: null }, { at: new Date(before - 1_000) }));
  await stillDismissed("same turn end with a HIGHER seq (S1/8)");
  ok("same-turn completion with a higher seq (S1/8 > 6) keeps it dismissed");
  // Even a reset stream stamped after the dismissal cannot reopen that turn's row.
  await apply(envelope("turn.completed", 2, A, "T1", { excerpt: null }, { stream: S2 }));
  await stillDismissed("reset stream turn end after the dismissal (S2/2)");
  ok("same-turn completion from a reset stream after the dismissal (S2/2) keeps it dismissed");

  // 6. A new turn still raises a new Your move
  await apply(envelope("turn.started", 20, A, "T2", {}));
  assert((await sessionRow(A.id)).state === "working", "new turn: working");
  await apply(envelope("turn.completed", 21, A, "T2", { excerpt: null }));
  const ym2 = await conditionByKey(`your_move:${sessA.id}:T2`);
  assert(ym2 && ym2.status === "open" && ym2.id !== ym1.id, "new turn opens a new Your move");
  assert((await sessionRow(A.id)).state === "your_move", "session back in your_move");
  assert((await conditionByKey(ymKey1))?.resolutionOutcome === "dismissed", "T1 stays dismissed");
  await keepOnline();
  const wall = await req("GET", "/api/v1/wall", { cookie });
  assert(wall.status === 200, "wall 200");
  assert((wall.json as WallSnapshot).attention.some((a) => a.id === ym2.id), "wall shows the new Your move");
  ok("new turn (T2) raises a new Your move on the wall");

  // 7. Engine-level
  assert((await dismissYourMove(db, crypto.randomUUID())).outcome === "not_found", "engine not_found");
  const wt = await dismissYourMove(db, nyB.id);
  assert(wt.outcome === "wrong_tier" && wt.tier === "needs_you", "engine wrong_tier");
  await db.update(conditions).set({ status: "stale" }).where(eq(conditions.id, ym2.id));
  const st = await dismissYourMove(db, ym2.id);
  assert(st.outcome === "dismissed" && st.sessionState === "idle", "engine dismisses a stale item");
  assert((await sessionRow(A.id)).state === "idle", "session idle after engine dismiss");
  ok("engine: not_found, wrong_tier, stale item dismissed");

  // 8. Concurrency (two extra single-connection clients, explicit transactions)
  await raceIngestionReadThenDismiss(cookie);
  await raceIngestionBlockedOnDismissedRow();
  await raceSiblingDismissals(cookie);
  await raceDismissBehindNewerSessionUpdate(cookie);
  await raceDismissInsideIngestionBatch(cookie);
  await raceDismissWithSiblingBeingOpened(cookie);
  await raceAgingAfterDismissal();

  // 9. A dismissal while a newer turn runs leaves the session Working
  await dismissWithNewerTurnRunning();
}

// ---------------------------------------------------------------------------
// Concurrency helpers
// ---------------------------------------------------------------------------

const sql1 = postgres(process.env.DATABASE_URL!, { max: 1, onnotice: () => {} });
const sql2 = postgres(process.env.DATABASE_URL!, { max: 1, onnotice: () => {} });
const db1 = drizzle(sql1, { schema });
const db2 = drizzle(sql2, { schema });

function deferred<T = void>() {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

/** Waits until `n` backends of this database are blocked on a lock; returns their queries. */
async function waitForLockWaiters(n: number, ms = 5_000): Promise<string[]> {
  const until = Date.now() + ms;
  for (;;) {
    const rows = await sql<{ query: string }[]>`
      SELECT query FROM pg_stat_activity
      WHERE datname = current_database() AND wait_event_type = 'Lock'`;
    if (rows.length >= n) return rows.map((r) => r.query);
    if (Date.now() > until) throw new Error(`ASSERTION FAILED: expected ${n} lock waiter(s), saw ${rows.length}`);
    await Bun.sleep(25);
  }
}

/** The blocked statements are UPDATEs of `conditions` (a condition row lock, not a session one). */
function assertWaitingOnConditionsUpdate(queries: string[], label: string): void {
  for (const q of queries) {
    assert(/^\s*update\s+"conditions"/i.test(q), `${label}: blocked on a conditions UPDATE (got ${q.slice(0, 80)})`);
  }
}

/** A fresh attended session with one finished turn: an open Your move. */
async function seedYourMove(label: string, turn = "T1") {
  const S = { provider: "claude" as const, id: `sess-${label}-${crypto.randomUUID()}` };
  await apply(
    envelope("session.started", 1, S, null, STARTED(`${label}-proj`)),
    envelope("turn.started", 2, S, turn, {}),
    envelope("turn.completed", 3, S, turn, { excerpt: null }),
  );
  const sess = await sessionRow(S.id);
  const key = `your_move:${sess.id}:${turn}`;
  const cond = await conditionByKey(key);
  assert(cond?.status === "open" && sess.state === "your_move", `${label}: seeded open Your move`);
  return { S, sess, key, cond };
}

async function expectDismissed(label: string, key: string, providerSessionId: string, state = "idle") {
  const c = await conditionByKey(key);
  assert(
    c?.status === "resolved" && c.resolutionOutcome === "dismissed",
    `${label}: stays dismissed (got ${c?.status}/${c?.resolutionOutcome})`,
  );
  const s = await sessionRow(providerSessionId);
  assert(s.state === state, `${label}: session ${state} (got ${s.state})`);
}

/**
 * The race as described: an ingestion transaction has read the row (open), the dismissal
 * commits, then the ingestion applies a same-turn completion with a higher seq and commits.
 */
async function raceIngestionReadThenDismiss(cookie: string): Promise<void> {
  const { S, key, cond } = await seedYourMove("race-read");
  const hasRead = deferred();
  const go = deferred();
  const scratch = createBatchRuntimeScratch();
  const ingestion = db2.transaction(async (tx) => {
    const [row] = await tx.select().from(conditions).where(eq(conditions.id, cond.id));
    assert(row?.status === "open", "ingestion read the row while it was open");
    hasRead.resolve();
    await go.promise;
    await applyEventInTx(tx, machineId, envelope("turn.completed", 9, S, "T1", { excerpt: null }), new Date(), scratch);
  });
  await hasRead.promise;
  const res = await req("POST", `/api/v1/attention/${cond.id}/dismiss`, { cookie });
  assert(res.status === 200, `dismiss during the open ingestion (got ${res.status})`);
  go.resolve();
  await ingestion;
  commitBatchRuntimeScratch(scratch);
  await expectDismissed("ingestion read, dismissal committed, ingestion committed", key, S.id);
  ok("race: ingestion that read the row before the dismissal commits after it -> stays dismissed");
}

/**
 * Real ingestion against an uncommitted dismissal: the ingestion reads the row as open (the
 * dismissal is not committed), passes the dismissed/high-water checks, and its reopening UPDATE
 * in `upsertConditionNonRegressing` waits on the dismissal's row lock. Once the dismissal commits,
 * Postgres re-checks that UPDATE's WHERE (`resolution_outcome IS DISTINCT FROM 'dismissed'`) on
 * the committed row and updates 0 rows: not reopened, no session change.
 */
async function raceIngestionBlockedOnDismissedRow(): Promise<void> {
  const { S, key, cond } = await seedYourMove("race-epq");
  const dismissed = deferred<DismissYourMoveResult>();
  const release = deferred();
  const dismissal = db1.transaction(async (tx) => {
    dismissed.resolve(await dismissYourMove(tx, cond.id, new Date()));
    await release.promise; // locks held, not committed
  });
  const r = await dismissed.promise;
  assert(r.outcome === "dismissed", "dismissal applied (uncommitted)");
  const scratch = createBatchRuntimeScratch();
  const ingestion = db2.transaction(async (tx) => {
    // seq 50: far above the row's and the session's high water.
    await applyEventInTx(tx, machineId, envelope("turn.completed", 50, S, "T1", { excerpt: null }), new Date(), scratch);
  });
  const waiting = await waitForLockWaiters(1);
  assertWaitingOnConditionsUpdate(waiting, "ingestion behind the dismissal");
  release.resolve();
  await Promise.all([dismissal, ingestion]);
  commitBatchRuntimeScratch(scratch);
  await expectDismissed("reopen blocked behind the dismissal", key, S.id);
  ok("race: ingestion's reopen UPDATE waits on the dismissal's row lock, then updates 0 rows -> stays dismissed");
}

/**
 * Two sibling Your moves on one session, dismissed at once over HTTP, while a third connection
 * holds one sibling's row lock. Dismissal locks NOWAIT, so neither request ever waits on a lock
 * (no lock waiters); both get 55P03, back off and retry. Once the holder lets go, the first to
 * get the rows dismisses both; the other finds its target already dismissed (404, which the wall
 * treats as done). Neither may fail with a 5xx.
 */
async function raceSiblingDismissals(cookie: string): Promise<void> {
  const { S, sess, key, cond } = await seedYourMove("race-siblings");
  const key2 = `your_move:${sess.id}:sibling`;
  const [sib] = await db
    .insert(conditions)
    .values({
      machineId,
      sessionId: sess.id,
      dedupeKey: key2,
      kind: "turn_done",
      tier: "your_move",
      status: "open",
      title: "Turn finished",
      sourceLabel: "turn-end hook",
      since: new Date(),
      highWaterStreamId: S1,
      highWaterSeq: 3,
    })
    .returning();
  const holding = deferred();
  const release = deferred();
  const holder = db1.transaction(async (tx) => {
    await tx.select().from(conditions).where(eq(conditions.id, cond.id)).for("update");
    holding.resolve();
    await release.promise;
  });
  await holding.promise;
  const both = Promise.all([
    req("POST", `/api/v1/attention/${cond.id}/dismiss`, { cookie }),
    req("POST", `/api/v1/attention/${sib!.id}/dismiss`, { cookie }),
  ]);
  await assertNoLockWaitersFor(150, "sibling dismissals behind a held row");
  release.resolve();
  await holder;
  const [a, b] = await both;
  const statuses = [a.status, b.status];
  assert(statuses.every((st) => st === 200 || st === 404), `no 5xx (got ${statuses.join(",")})`);
  assert(statuses.includes(200), `one dismissal applied (got ${statuses.join(",")})`);
  const winner = a.status === 200 ? a : b;
  assert(
    winner.json.dismissed.length === 2 && winner.json.sessionState === "idle",
    `the applied dismissal took both siblings (got ${JSON.stringify(winner.json)})`,
  );
  await expectDismissed("sibling 1", key, S.id);
  await expectDismissed("sibling 2", key2, S.id);
  ok(`race: two concurrent sibling dismissals never wait on a lock and settle without a 5xx (${statuses.join(" + ")}), both rows dismissed`);
}

/**
 * Round-3 review, finding 1: an ingestion batch has written a newer session update (a
 * permission request at seq 4) but not committed it when the dismissal arrives. The dismissal
 * must not write over it: its NOWAIT session lock fails, it retries, and once the ingestion
 * commits it recomputes from the fresh row. The Your move is dismissed and the session stays in
 * Needs you with the permission open.
 */
async function raceDismissBehindNewerSessionUpdate(cookie: string): Promise<void> {
  const { S, sess, key, cond } = await seedYourMove("race-newer");
  const applied = deferred();
  const release = deferred();
  const scratch = createBatchRuntimeScratch();
  const ingestion = db2.transaction(async (tx) => {
    await applyEventInTx(
      tx,
      machineId,
      envelope("permission.requested", 4, S, "T1", {
        tool_label: "Bash",
        tool_use_id: "race-newer-tool",
        correlation: "exact",
        request_id: null,
      }),
      new Date(),
      scratch,
    );
    applied.resolve();
    await release.promise; // session row written and locked, not committed
  });
  await applied.promise;
  const dismissal = req("POST", `/api/v1/attention/${cond.id}/dismiss`, { cookie });
  await assertNoLockWaitersFor(150, "dismissal behind an uncommitted session update");
  release.resolve();
  await ingestion;
  commitBatchRuntimeScratch(scratch);
  const res = await dismissal;
  assert(res.status === 200, `dismissal applied after the ingestion committed (got ${res.status})`);
  assert(res.json.sessionState === "needs_you", `reported needs_you (got ${res.json.sessionState})`);
  await expectDismissed("dismissal after a newer session update", key, S.id, "needs_you");
  const [perm] = await db
    .select()
    .from(conditions)
    .where(and(eq(conditions.sessionId, sess.id), eq(conditions.tier, "needs_you")));
  assert(perm?.status === "open", `permission still open (got ${perm?.status})`);
  const after = await sessionRow(S.id);
  assert(after.lastSeq === 4, `session high water kept at seq 4 (got ${after.lastSeq})`);
  ok("race: dismissal behind an uncommitted newer session update retries and keeps it -> Needs you, permission open");
}

/**
 * Round-3 review, finding 2: an ingestion batch locks the session on its first event, and its
 * second event touches the Your move row. A dismissal in between must not hold that row while
 * waiting for the session (a deadlock that aborted the ingestion with 40P01). With NOWAIT the
 * dismissal fails at once with 55P03 and holds nothing, so the ingestion's second event goes
 * through and the batch commits; a later dismissal then succeeds.
 */
async function raceDismissInsideIngestionBatch(cookie: string): Promise<void> {
  const { S, key, cond } = await seedYourMove("race-batch");
  const firstApplied = deferred();
  const second = deferred();
  const scratch = createBatchRuntimeScratch();
  const ingestion = db2.transaction(async (tx) => {
    // Event 1 updates (and locks) the session row.
    await applyEventInTx(
      tx,
      machineId,
      envelope("tool.completed", 4, S, "T1", { tool_use_id: "race-batch-tool", duration_ms: null, resolved_request_id: null }),
      new Date(),
      scratch,
    );
    firstApplied.resolve();
    await second.promise;
    // Event 2 re-arms the same turn's Your move: an UPDATE of the condition row.
    await applyEventInTx(tx, machineId, envelope("turn.completed", 5, S, "T1", { excerpt: null }), new Date(), scratch);
  });
  await firstApplied.promise;
  // Engine level: fails immediately with 55P03 instead of waiting (and holds no row after).
  let code: unknown = null;
  const t0 = Date.now();
  try {
    await dismissYourMove(db1, cond.id, new Date());
  } catch (err) {
    for (let e: unknown = err, d = 0; e && d < 5 && code !== "55P03"; d++) {
      code = (e as { code?: unknown }).code;
      e = (e as { cause?: unknown }).cause;
    }
  }
  assert(code === "55P03", `dismissal inside the batch fails with 55P03 (got ${String(code)})`);
  assert(Date.now() - t0 < 1_000, "dismissal did not wait on the session lock");
  // Over HTTP at the same time: the route backs off and retries.
  const dismissal = req("POST", `/api/v1/attention/${cond.id}/dismiss`, { cookie });
  await Bun.sleep(60);
  second.resolve();
  await ingestion; // must not be aborted (40P01)
  commitBatchRuntimeScratch(scratch);
  const res = await dismissal;
  assert(res.status === 200, `HTTP dismissal applied after the batch committed (got ${res.status})`);
  await expectDismissed("dismissal around an ingestion batch", key, S.id);
  ok("race: dismissal inside an ingestion batch fails fast (55P03), the batch commits, the retried dismissal applies");
}

/**
 * Round-4 review: an ingestion batch opens another Your move on the same session (a late
 * completion of an older turn) and has not committed when the dismissal arrives. The dismissal
 * takes the session first, so it retries until the batch commits and then sees and dismisses
 * both rows: the session ends Idle, not back in Your move.
 */
async function raceDismissWithSiblingBeingOpened(cookie: string): Promise<void> {
  const { S, sess, key, cond } = await seedYourMove("race-late-sibling");
  const lateKey = `your_move:${sess.id}:T0`;
  const applied = deferred();
  const release = deferred();
  const scratch = createBatchRuntimeScratch();
  const ingestion = db2.transaction(async (tx) => {
    await applyEventInTx(tx, machineId, envelope("turn.completed", 4, S, "T0", { excerpt: null }), new Date(), scratch);
    applied.resolve();
    await release.promise;
  });
  await applied.promise;
  const dismissal = req("POST", `/api/v1/attention/${cond.id}/dismiss`, { cookie });
  await assertNoLockWaitersFor(150, "dismissal behind a batch opening a sibling");
  release.resolve();
  await ingestion;
  commitBatchRuntimeScratch(scratch);
  const res = await dismissal;
  assert(res.status === 200, `dismissal applied (got ${res.status})`);
  assert(res.json.dismissed.length === 2, `took the late sibling too (got ${JSON.stringify(res.json)})`);
  await expectDismissed("original", key, S.id);
  await expectDismissed("late sibling", lateKey, S.id);
  ok("race: a sibling Your move committed while the dismissal retries is dismissed with it -> Idle");
}

/** For `ms`, no backend of this database is blocked on a lock (dismissal never waits). */
async function assertNoLockWaitersFor(ms: number, label: string): Promise<void> {
  const until = Date.now() + ms;
  while (Date.now() < until) {
    const rows = await sql<{ query: string }[]>`
      SELECT query FROM pg_stat_activity
      WHERE datname = current_database() AND wait_event_type = 'Lock'`;
    assert(rows.length === 0, `${label}: no lock waiters (got ${rows.map((r) => r.query.slice(0, 60)).join(" | ")})`);
    await Bun.sleep(15);
  }
}

/**
 * Aging picks a Your move as a candidate while the dismissal is still uncommitted; its UPDATE
 * waits on the dismissal's row lock, then (status no longer open/stale) updates 0 rows. The
 * outcome stays "dismissed" and the sweep does not recompute that session.
 */
async function raceAgingAfterDismissal(): Promise<void> {
  const { S, sess, key, cond } = await seedYourMove("race-aging");
  const old = new Date(Date.now() - 9 * 3_600_000);
  await db.update(conditions).set({ since: old }).where(eq(conditions.id, cond.id));
  await db.update(agentSessions).set({ lastEventAt: old }).where(eq(agentSessions.id, sess.id));
  const dismissed = deferred();
  const release = deferred();
  const dismissal = db1.transaction(async (tx) => {
    const r = await dismissYourMove(tx, cond.id, new Date());
    assert(r.outcome === "dismissed", "dismissed (uncommitted) before the sweep");
    dismissed.resolve();
    await release.promise;
  });
  await dismissed.promise;
  const sweep = runConnectivityAndAgingSweep(); // reads the candidate, then waits on its row
  const waiting = await waitForLockWaiters(1);
  assertWaitingOnConditionsUpdate(waiting, "aging behind the dismissal");
  release.resolve();
  await dismissal;
  const afterDismissal = await sessionRow(S.id);
  await sweep;
  await expectDismissed("aging after a committed dismissal", key, S.id);
  const afterSweep = await sessionRow(S.id);
  assert(
    afterSweep.updatedAt.getTime() === afterDismissal.updatedAt.getTime(),
    "aging did not recompute the session (0 rows aged)",
  );
  ok("race: aging that read the row before the dismissal committed updates 0 rows -> \"dismissed\", session not recomputed");
}

/**
 * T1's turn end was missed, T2 started and runs; T1's completion arrives late (older than the
 * session's high water) and opens a Your move. Dismissing it must not clear T2's running turn.
 */
async function dismissWithNewerTurnRunning(): Promise<void> {
  const W = { provider: "claude" as const, id: `sess-working-${crypto.randomUUID()}` };
  await apply(
    envelope("session.started", 1, W, null, STARTED("working-proj")),
    envelope("turn.started", 2, W, "T1", {}),
    envelope("turn.started", 4, W, "T2", {}),
    envelope("tool.completed", 6, W, "T2", { tool_use_id: "t2-tool", duration_ms: null, resolved_request_id: null }),
  );
  await apply(envelope("turn.completed", 5, W, "T1", { excerpt: null }));
  const sess = await sessionRow(W.id);
  const key = `your_move:${sess.id}:T1`;
  const cond = await conditionByKey(key);
  assert(cond?.status === "open", "late T1 completion opened a Your move");
  assert(sess.turnStartedAt !== null && sess.turnId === "T2", "T2 still running");
  assert(sess.state === "your_move", `session in your_move (got ${sess.state})`);
  const r = await dismissYourMove(db, cond.id);
  assert(r.outcome === "dismissed" && r.sessionState === "working", `dismiss -> working (got ${JSON.stringify(r)})`);
  const after = await sessionRow(W.id);
  assert(after.state === "working" && after.turnStartedAt !== null, "session Working, T2 marker kept");
  ok("dismissing a late T1 Your move while T2 runs leaves the session Working");
}

try {
  await main();
  console.log(`\nverify-dismiss: ${passed} checks passed`);
} catch (err) {
  console.error(err);
  process.exitCode = 1;
} finally {
  await (stream as ReturnType<typeof openStream> | null)?.close().catch(() => {});
  if (machineId) await db.delete(machines).where(eq(machines.id, machineId)).catch(() => {});
  await sql1.end({ timeout: 5 });
  await sql2.end({ timeout: 5 });
  await sql.end({ timeout: 5 });
}
