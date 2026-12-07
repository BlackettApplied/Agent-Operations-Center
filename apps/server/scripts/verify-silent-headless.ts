#!/usr/bin/env bun
/**
 * Verifies the silent-headless backstop in `runConnectivityAndAgingSweep` against a (scratch!)
 * Postgres. No server process is needed: rows are inserted directly and the sweep is called.
 *
 *   DATABASE_URL=postgres://...scratch... bun run apps/server/scripts/verify-silent-headless.ts
 *
 * Thresholds are shortened through env before the engine loads (silence 60 s, grace 1.5 s).
 * Covers:
 * 1. A headless run silent past the threshold on a machine that just came online is left alone
 *    until the online grace has passed.
 * 2. After the grace it is ended (state `ended`, turn cleared); its open permission is resolved
 *    and its signal re-homed to machine scope.
 * 3. Left alone: a headless run that spoke recently, an attended session silent just as long, a
 *    headless run with busy background work, and a silent headless run on an offline machine.
 */
process.env.AOC_HEADLESS_SILENT_END_MS = "60000";
process.env.AOC_HEADLESS_ONLINE_GRACE_MS = "1500";

if (!process.env.DATABASE_URL) {
  console.error("Refusing to run without an explicit DATABASE_URL (use a scratch database).");
  process.exit(2);
}

const { eq } = await import("drizzle-orm");
const { db, sql } = await import("../src/db");
const { agentSessions, conditions, machines } = await import("../src/db/schema");
const { runConnectivityAndAgingSweep } = await import("../src/projection/engine");

function assert(cond: unknown, msg: string): asserts cond {
  if (!cond) throw new Error(`ASSERTION FAILED: ${msg}`);
}
let passed = 0;
function ok(msg: string): void {
  passed += 1;
  console.log(`  ok  ${msg}`);
}

const now = Date.now();
const ago = (ms: number) => new Date(now - ms);

async function machine(alias: string, online: boolean): Promise<string> {
  const [m] = await db
    .insert(machines)
    .values({ alias, os: "macos", lastSnapshotAt: online ? new Date() : null })
    .returning({ id: machines.id });
  return m!.id;
}

async function session(
  machineId: string,
  name: string,
  opts: { attended: boolean; silentMs: number; background?: unknown },
): Promise<string> {
  const [s] = await db
    .insert(agentSessions)
    .values({
      machineId,
      provider: "codex",
      providerSessionId: `silent-${name}`,
      project: "silent-test",
      attended: opts.attended,
      state: "working",
      stateSince: ago(opts.silentMs + 60_000),
      turnId: `turn-${name}`,
      turnStartedAt: ago(opts.silentMs + 60_000),
      lastEventAt: ago(opts.silentMs),
      background: (opts.background ?? null) as never,
    })
    .returning({ id: agentSessions.id });
  return s!.id;
}

async function condition(machineId: string, sessionId: string, kind: string, tier: string) {
  const [c] = await db
    .insert(conditions)
    .values({
      machineId,
      sessionId,
      dedupeKey: `silent:${sessionId}:${kind}`,
      kind,
      tier,
      title: kind,
      sourceLabel: "test",
      since: ago(120_000),
      highWaterStreamId: "test",
      highWaterSeq: 1,
    })
    .returning({ id: conditions.id });
  return c!.id;
}

async function row(id: string) {
  const [s] = await db.select().from(agentSessions).where(eq(agentSessions.id, id));
  return s!;
}
async function cond(id: string) {
  const [c] = await db.select().from(conditions).where(eq(conditions.id, id));
  return c!;
}

try {
  const up = await machine("silent-up", true);
  const down = await machine("silent-down", false);

  const dead = await session(up, "dead", { attended: false, silentMs: 120_000 });
  const perm = await condition(up, dead, "permission", "needs_you");
  const signal = await condition(up, dead, "review", "needs_you");
  const recent = await session(up, "recent", { attended: false, silentMs: 10_000 });
  const attended = await session(up, "attended", { attended: true, silentMs: 120_000 });
  const busy = await session(up, "busy", {
    attended: false,
    silentMs: 120_000,
    background: { items: [{ kind: "codex", count: 1 }], busySince: now - 200_000 },
  });
  const offline = await session(down, "offline", { attended: false, silentMs: 120_000 });

  console.log("1. Online grace");
  await runConnectivityAndAgingSweep();
  assert((await row(dead)).endedAt === null, "silent run ended before the machine's online grace");
  ok("a machine that just came online gets its grace before its silent runs end");

  await new Promise((r) => setTimeout(r, 1_700));
  const changed = await runConnectivityAndAgingSweep();

  console.log("2. Silent headless run ends");
  const d = await row(dead);
  assert(changed, "sweep reported no change");
  assert(d.endedAt !== null, "silent headless run not ended");
  assert(d.state === "ended", `state ${d.state}, want ended`);
  assert(d.turnStartedAt === null && d.turnId === "turn-dead", "turn not cleared as expected");
  ok("silent headless run is ended, straight to `ended`");
  const p = await cond(perm);
  assert(p.status === "resolved" && p.resolutionOutcome === "session_ended", `permission ${p.status}/${p.resolutionOutcome}`);
  ok("its open permission is resolved (session_ended)");
  const sg = await cond(signal);
  assert(sg.status === "open" && sg.sessionId === null && sg.clearsOn !== null, "signal not re-homed");
  ok("its signal stays up, re-homed to the machine");

  console.log("3. Left alone");
  for (const [id, label] of [
    [recent, "a headless run that spoke recently"],
    [attended, "an attended session silent as long"],
    [busy, "a headless run with busy background work"],
    [offline, "a silent headless run on an offline machine"],
  ] as const) {
    const s = await row(id);
    assert(s.endedAt === null && s.state === "working", `${label} was touched (${s.state})`);
    ok(`${label} stays open`);
  }

  console.log(`\nPASS: ${passed} checks — silent headless runs end, everything else stays`);
} finally {
  await sql.end({ timeout: 2 });
}
