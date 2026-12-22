import { expect, test } from "bun:test";
import { eq, sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import * as schema from "../src/db/schema";
import { currentRanking, decisionLine, simulate } from "../src/quota/simulation";
import { cleanReadings, pruneQuotas, recordQuotas } from "../src/quota/store";

const provider = "claude_code";
const a = "aaaaaa111111";
const b = "bbbbbb222222";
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

// Opt in with a migrated development database. Temporary tables isolate even the simulated fleet.
const url = process.env.AOC_TEST_DATABASE_URL;
test.skipIf(!url)("atomic readings, replay, source conflicts and restart in PostgreSQL", async () => {
  const client = postgres(url!, { max: 1 });
  try {
    await drizzle(client, { schema }).transaction(async (tx) => {
      for (const name of ["account_quotas", "machine_accounts", "collector_logins", "account_quota_minutes",
        "quota_samples", "quota_decisions", "account_switches"]) {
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

      const initial = await simulate(tx, provider, now);
      expect(initial).toMatchObject({ fromAccount: null, toAccount: a });
      expect(await simulate(tx, provider, at(1))).toBeNull();
      const conflict = { ...full, limits: [{ kind: "5h", used_pct: 99 }] };
      await report([conflict], at(1), "collector");
      expect(await stored()).toMatchObject({ usedPct: 41, limits: null });
      const move = await simulate(tx, provider, at(1));
      expect(move).toMatchObject({ fromAccount: a, toAccount: b, reason: "limit" });
      expect(decisionLine(move!)).toBe(`[quota simulation] ${at(1).toISOString()} claude_code aaaaaa -> bbbbbb (limit)`);
      expect(JSON.stringify(move!.figures)).not.toContain("@");

      // The only state available to each new invocation is the recorded rows.
      await report([reading(a, 29, 10), reading(b, 29, 20)], at(29));
      await report([reading(a, 29, 10)], at(30));
      expect(await simulate(tx, provider, at(31))).toBeNull();
      await report([reading(a, 30, 11)], at(30));
      expect(await simulate(tx, provider, at(30))).toBeNull();
      expect((await currentRanking(tx, provider, at(31))).choice).toBe(a);
      expect((await simulate(tx, provider, at(31)))?.toAccount).toBe(a);
      expect(await simulate(tx, provider, at(32))).toBeNull();
      expect(await tx.select().from(schema.quotaDecisions)).toHaveLength(3);
      await tx.execute(sql`UPDATE quota_samples SET observed_at = observed_at - interval '1 day'`);
      await tx.execute(sql`UPDATE quota_decisions SET changed_at = changed_at - interval '91 days'`);
      await pruneQuotas(tx);
      expect(await tx.select().from(schema.quotaSamples)).toHaveLength(0);
      expect(await tx.select().from(schema.quotaDecisions)).toHaveLength(1);
      expect((await currentRanking(tx, provider, now)).from).toBe(a);
    });
  } finally {
    await client.end();
  }
});
