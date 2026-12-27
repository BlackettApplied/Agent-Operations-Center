import { expect, test } from "bun:test";
import { eq, sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import * as schema from "../src/db/schema";
import { currentRanking, makePlan, moveLine, plan, usageHistory } from "../src/quota/planning";
import { cleanReadings, pruneQuotas, recordQuotas } from "../src/quota/store";

const provider = "claude_code";
const a = "aaaaaa1111111111";
const b = "bbbbbb2222222222";
const extra_usage = { enabled: true, used_cents: 10.5, limit_cents: 200 };
const now = new Date();
const at = (minutes: number) => new Date(now.getTime() + minutes * 60_000);
const reading = (account: string, minute: number, used_pct: number) => ({
  provider, account, label: "fixture@example.test", used_pct, observed_at: at(minute).toISOString(),
  resets_at: at(account === a ? 600 : 900).toISOString(),
});

test("limit and extra usage validation is bounded and preserves unknown limits", () => {
  const [r, old, partial] = cleanReadings([{
    ...reading(a, 0, 20),
    limits: [
      null, { kind: "week", used_pct: 80 }, { kind: "Not a key", used_pct: 20 },
      { kind: "5h", used_pct: NaN }, { kind: "week:opus", label: "Opus", used_pct: 102 },
      { kind: "future_limit", used_pct: -1, label: "x".repeat(101), resets_at: "bad" },
      { kind: "week:opus", used_pct: 0 }, { kind: "x".repeat(65), used_pct: 0 },
    ],
    extra_usage: { enabled: true, used_cents: -1, limit_cents: Infinity },
  }, { ...reading(b, 0, 15), extra_usage: { enabled: "yes" } },
  { provider, account: a, observed_at: now.toISOString(), limits: [{ kind: "5h", used_pct: 21 }], extra_usage }], now);
  expect(r.limits).toEqual([
    { kind: "week", used_pct: 20, resets_at: r.resets_at },
    { kind: "week:opus", label: "Opus", used_pct: 100, resets_at: null },
    { kind: "future_limit", used_pct: 0, resets_at: null },
  ]);
  expect(r.extra_usage).toEqual({ enabled: true, used_cents: null, limit_cents: null });
  expect(old.limits).toBeUndefined();
  expect(old.extra_usage).toBeUndefined();
  expect(partial).toMatchObject({ used_pct: null, extra_usage, limits: [{ kind: "5h", used_pct: 21, resets_at: null }] });
  const limits = Array.from({ length: 100 }, (_, i) => ({ kind: String(i), used_pct: 1 }));
  expect(cleanReadings([{ ...reading(a, 0, 20), limits }], now)[0].limits).toHaveLength(32);
});

// Opt in with a migrated development database. Temporary tables isolate the whole fleet.
const url = process.env.AOC_TEST_DATABASE_URL;
test.skipIf(!url)("atomic readings, replay, source conflicts and restart in PostgreSQL", async () => {
  const client = postgres(url!, { max: 1 });
  try {
    await drizzle(client, { schema }).transaction(async (tx) => {
      for (const name of ["account_quotas", "machine_accounts", "collector_logins", "account_quota_minutes",
        "quota_samples", "quota_decisions", "account_switches", "machines", "token_usage_minutes"]) {
        const table = sql.identifier(name);
        await tx.execute(sql`CREATE TEMP TABLE ${table} (LIKE public.${table} INCLUDING ALL) ON COMMIT DROP`);
      }
      const id = crypto.randomUUID();
      const report = (rows: unknown[], time = now, role: "machine" | "collector" = "machine") =>
        recordQuotas(tx, id, cleanReadings(rows, time), time, role);
      const stored = async () => (await tx.select().from(schema.accountQuotas)
        .where(eq(schema.accountQuotas.account, a)))[0];
      const full = { ...reading(a, -1, 40), limits: [{ kind: "5h", used_pct: 5 }], extra_usage };
      await report([full]);
      await report([{ ...reading(a, -2, 60), limits: [{ kind: "5h", used_pct: 98 }] }]);
      expect(await stored()).toMatchObject({ usedPct: 40, limits: cleanReadings([full], now)[0].limits, extraUsage: extra_usage });
      await report([reading(a, 0, 41), reading(b, 0, 15)]);
      await report([full]);
      expect(await stored()).toMatchObject({ usedPct: 41, limits: null, extraUsage: null });

      const conflict = { ...full, limits: [{ kind: "5h", used_pct: 99 }] };
      await report([conflict], at(1), "collector");
      expect(await stored()).toMatchObject({ usedPct: 41, limits: null });

      // Two machines on `a`, which the collector says is out. One is paused.
      const held = (automation: string) => ({ account_status: { paced: true,
        providers: [{ provider, automation, last_switch: null, deferred: null }],
        held: [a, b].map((account) => ({ provider, account, in_use: account === a, usable: true, login_expires_at: null })),
      } }) as never;
      const paused = crypto.randomUUID();
      await tx.insert(schema.machines).values([
        { id, alias: "one", os: "linux", connectivity: "live", latestSnapshot: held("on") },
        { id: paused, alias: "two", os: "linux", connectivity: "live", latestSnapshot: held("paused_by_hand") },
      ]);
      const first = await plan(tx, provider, at(1));
      expect(first.moves).toEqual([{ machine: id, from: a, to: b, reason: "limit" }]);
      expect(first.order.get(id)?.[0]).toBe(b);
      expect(first.order.get(paused)).toBeUndefined();
      expect(moveLine(provider, first.moves[0]!))
        .toBe(`[accounts] plan claude_code ${id.slice(0, 8)} aaaaaa -> bbbbbb (limit)`);

      // The move is on record, so a restarted server neither repeats it nor forgets it.
      const again = await plan(tx, provider, at(2));
      expect(again.moves).toEqual([]);
      expect(again.order.get(id)?.[0]).toBe(b);
      const [decision, ...others] = await tx.select().from(schema.quotaDecisions);
      expect(others).toHaveLength(0);
      expect(decision).toMatchObject({ machineId: id, fromAccount: a, toAccount: b, reason: "limit" });
      expect(JSON.stringify(decision!.figures)).not.toContain("@");

      // It never lands: try another for an hour, or the same one last if that is all there is.
      await report([{ ...reading(a, 12, 99) }, reading(b, 12, 15)], at(12), "collector");
      const later = await plan(tx, provider, at(12));
      expect(later.moves).toEqual([]);
      expect(later.order.get(id)).toEqual([a, b]);
      const outcomes = async () => (await tx.select().from(schema.quotaDecisions)
        .orderBy(schema.quotaDecisions.changedAt)).map((d) => d.outcome);
      expect(await outcomes()).toEqual(["failed"]);

      // One that landed stays done when the machine comes back, whatever its own clock says.
      const c = "cccccc3333333333";
      const [other] = await tx.insert(schema.machines).values({ alias: "three", os: "linux", connectivity: "live", latestSnapshot: held("on") }).returning();
      const ask = (minute: number, to: string) => tx.insert(schema.quotaDecisions).values({
        provider, machineId: other!.id, changedAt: at(minute), fromAccount: a, toAccount: to, reason: "limit", figures: [] });
      const moved = (minute: number, from: string, to: string, reason: "limit" | "manual") => tx.insert(schema.accountSwitches).values({
        machineId: other!.id, provider, at: at(minute - 300), fromAccount: from, toAccount: to, reason, receivedAt: at(minute) });
      await ask(12.1, b);
      await moved(12.2, a, b, "limit");
      await moved(12.4, b, a, "manual");
      const back = await plan(tx, provider, at(13));
      expect(back.pending.size).toBe(0);
      expect(back.moves).toMatchObject([{ machine: other!.id, to: b }]);
      expect((await outcomes()).slice(0, 2)).toEqual(["failed", "landed"]);
      expect((await plan(tx, provider, at(13.5))).pending).toEqual(new Set([other!.id]));
      // It went elsewhere by itself.
      await moved(13.6, a, c, "limit");
      expect((await plan(tx, provider, at(13.7))).over.map((o) => o.outcome)).toEqual(["changed"]);
      await tx.delete(schema.accountSwitches);

      // The account it is leaving gets its room back, so the move is taken back.
      await ask(13.8, b);
      await report([{ ...reading(a, 14, 1), resets_at: at(9000).toISOString() }, reading(b, 14, 15)], at(14), "collector");
      expect((await plan(tx, provider, at(14))).moves).toEqual([]);
      expect((await outcomes()).at(-1)).toBe("withdrawn");
      await tx.delete(schema.quotaDecisions).where(eq(schema.quotaDecisions.machineId, other!.id));

      // After a landing this server heard of, optional moves wait for new readings, restart or not.
      await tx.delete(schema.quotaDecisions);
      for (const minute of [15, 16]) {
        await report([{ ...reading(a, minute, 1), resets_at: at(9000).toISOString() }, reading(b, minute, 15)], at(minute), "collector");
      }
      const optional = async () => (await makePlan(tx, provider, at(16))).moves.map((m) => m.reason);
      expect(await optional()).toEqual(["sooner"]);
      const landed = (minute: number) => tx.insert(schema.accountSwitches).values({ machineId: paused, provider,
        at: at(minute - 900), fromAccount: b, toAccount: a, reason: "manual", receivedAt: at(minute) });
      await landed(11);
      expect(await optional()).toEqual(["sooner"]);
      await landed(13);
      expect(await optional()).toEqual([]);

      // The provider's latest word on the plan wins, whatever came with the winning figure.
      const names = async (minute: number, name: string, named?: number) => {
        await report([{ ...reading(a, minute, 42), plan: name, source: "live", ...(named && { plan_at: at(named).toISOString() }) }], at(minute));
        const q = (await stored())!;
        return [q.plan, !!q.planSince];
      };
      expect(await names(17, "promax")).toEqual(["promax", false]);
      expect(await names(18, "plus", 18)).toEqual(["plus", true]);
      const changed = (await stored())!.planSince;
      // Saved logins still carry the old name, beside figures that are live, over and over.
      expect(await names(19, "promax")).toEqual(["plus", true]);
      expect(await names(20, "promax")).toEqual(["plus", true]);
      expect(await names(21, "promax", 17)).toEqual(["plus", true]);
      expect((await stored())!.planSince).toEqual(changed);
      expect(await names(22, "promax", 22)).toEqual(["promax", true]);

      // Any reading can show a full window, even one that doesn't win.
      await tx.delete(schema.accountQuotaMinutes);
      const minute = (m: number, full: boolean, observed = m) => report([{ ...reading(a, observed, 50),
        limits: [{ kind: "5h", used_pct: full ? 100 : 20 }] }], at(m), full ? "collector" : "machine");
      await minute(30, false);
      await minute(37, false);
      await minute(38, true, 36.5);
      const rows = await tx.select().from(schema.accountQuotaMinutes).orderBy(schema.accountQuotaMinutes.bucketAt);
      expect(rows.map((q) => q.full)).toEqual([false, true]);

      // Only intervals between close readings, with room at both ends, say how big an account is.
      await tx.delete(schema.accountQuotaMinutes);
      await tx.update(schema.accountQuotas).set({ planSince: null });
      const hour = Math.floor(now.getTime() / 3_600_000) * 3_600_000 - 20 * 3_600_000;
      const token = (m: number, output: number) => tx.insert(schema.tokenUsageMinutes).values({ installationId: "i", machineId: id,
        provider, account: a, model: "m", speed: "standard", bucketAt: new Date(hour + m * 60_000), output });
      const minutes: [number, number, boolean | null][] = [
        [0, 1, false], [2, 2, false], [4, 4, false], [56, 5, false], [61, 9, false],
        [63, 10, true], [65, 11, false], [67, 12, false], [69, 3, false], [71, 5, null], [73, 6, false], [121, 7, false], [123, 9, false]];
      await tx.insert(schema.accountQuotaMinutes).values(minutes.map(([m, usedPctMax, full]) =>
        ({ provider, account: a, bucketAt: new Date(hour + m * 60_000), usedPctMax, full })));
      // Before any reading, in the first two intervals, in a gap, across the hour, at the limit, after a reset, unknown.
      for (const [m, n] of [[-5, 1e9], [2, 10], [3, 20], [30, 1e9], [58, 40], [62, 1e9], [64, 1e9], [66, 50], [68, 1e9], [70, 1e9], [72, 1e9], [122, 5]] as const) {
        await token(m, n);
      }
      const { climbs, spent } = await usageHistory(tx, now.getTime());
      const by = <T extends { hour: string }>(list: T[], value: (x: T) => unknown) =>
        list.map((x) => [(Date.parse(x.hour) - hour) / 3_600_000, Number(value(x))]).sort((x, y) => x[0]! - y[0]!);
      expect(by(climbs, (x) => x.pct)).toEqual([[0, 3], [1, 5], [2, 2]]);
      expect(by(spent, (x) => x.output)).toEqual([[0, 30], [1, 90], [2, 5]]);

      await tx.execute(sql`UPDATE quota_samples SET observed_at = observed_at - interval '1 day'`);
      await tx.insert(schema.quotaDecisions).values({ ...decision!, changedAt: at(-1) });
      await tx.execute(sql`UPDATE quota_decisions SET changed_at = changed_at - interval '91 days'`);
      await pruneQuotas(tx);
      expect(await tx.select().from(schema.quotaSamples)).toHaveLength(0);
      expect(await tx.select().from(schema.quotaDecisions)).toMatchObject([{ machineId: id, toAccount: b }]);
      expect((await currentRanking(tx, provider, now)).ranking).toEqual([]);
    });
  } finally {
    await client.end();
  }
});
