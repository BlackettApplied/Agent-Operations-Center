import type { AccountQuota, Machine, MachineAccount, QuotaAlert, QuotaLimit } from "@aoc/protocol";
import { expect, test } from "bun:test";
import { sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import * as schema from "../src/db/schema";
import { allOutAlert, createEpisodePusher } from "../src/push/notifier";
import { machineAccounts, recentSwitches, recordSwitch, type StoredSnapshot } from "../src/quota/accounts";
import { acknowledge, nextEpisode, quotaAlerts, refreshEpisodes } from "../src/quota/episodes";
import { FRESH_MS, MINUTE, rankAccounts, type Sample } from "../src/quota/ranking";
import { pruneQuotas } from "../src/quota/store";

const provider = "claude_code";
const a = "a".repeat(16), b = "b".repeat(16), c = "c".repeat(16);
const now = Date.now();
const reset = now + 60 * MINUTE;
const known = [a, b, c].map(account => ({
  account, extraUsage: null, usedPct: null as number | null, resetsAt: null as Date | null,
  limits: null as QuotaLimit[] | null, observedAt: null as Date | null,
}));
const sample = (used_pct: number, account = a, at: number | null = reset): Sample => ({
  provider, account, observedAt: now, role: "machine",
  figure: { used_pct, resets_at: at === null ? null : new Date(at).toISOString() },
});
const ranked = (...samples: Sample[]) => rankAccounts(provider, now, samples, null).ranking;

test("every fresh account must be out, including pace and stops but excluding model limits", () => {
  const scoped = sample(12);
  scoped.figure.limits = [{ kind: "week:opus", used_pct: 100, resets_at: null }];
  expect(nextEpisode(undefined, ranked(scoped, sample(97, b)), known, now)).toBeUndefined();
  const pace = ranked(sample(94), { ...sample(85), observedAt: now - MINUTE });
  expect(nextEpisode(undefined, pace, known, now)?.since).toBe(now);
  const stopped = rankAccounts(provider, now, [scoped], null, [{ account: a, kind: "stop" }]);
  expect(nextEpisode(undefined, stopped.ranking, known, now)?.since).toBe(now);
  const short = sample(30);
  short.figure.limits = [{ kind: "5h", used_pct: 97, resets_at: null }];
  expect(nextEpisode(undefined, ranked(short), known, now)?.since).toBe(now);
});

test("weekly reset order, unread grace, clear, flap and re-arm boundaries", () => {
  const out = ranked(sample(99, a, null), sample(97, b));
  expect(nextEpisode(undefined, [], known, now)).toBeUndefined();
  const first = nextEpisode(undefined, out, known, now)!;
  expect(first).toMatchObject({ account: b, resetsAt: reset, since: now, unread: 1 });
  expect(nextEpisode(first, out, known, now + 1)).toEqual(first);
  const end = now + FRESH_MS + 30 * MINUTE;
  expect(nextEpisode(first, [], known, end - 1)).toMatchObject({ since: now, unread: 3 });
  // Unread for too long: hidden, then the same warning again. A reset ends it.
  const hidden = nextEpisode(first, [], known, end)!;
  expect(hidden).toMatchObject({ since: now, hidden: true });
  expect(quotaAlerts([{ provider, state: hidden }], [], [])).toEqual([]);
  expect(nextEpisode(hidden, out, known, end)).toEqual(first);
  expect(nextEpisode(hidden, [], known, reset)).toBeUndefined();
  expect(nextEpisode(hidden, ranked(sample(94)), known, end)).toBeUndefined();
  for (const pct of [95, 96]) {
    const clear = nextEpisode(first, ranked(sample(pct)), known, now + 1);
    expect(clear?.since).toBeNull();
    expect(nextEpisode(clear, out, known, now + 2)?.since).toBeNull();
    const low = sample(94);
    low.figure.limits = [{ kind: "week:opus", used_pct: 100, resets_at: null }];
    expect(nextEpisode(clear, ranked(low), known, now + 2)).toBeUndefined();
    expect(nextEpisode(clear, ranked(sample(99, a, null)), known, reset)?.since).toBe(reset);
  }
});

test("an unread account that had room within 30 minutes holds the alert back", () => {
  const out = ranked(sample(97));
  const start = (last: Partial<typeof known[0]>) => nextEpisode(undefined, out,
    [known[0], { ...known[1], usedPct: 40, observedAt: new Date(now - 10 * MINUTE), ...last }], now);
  expect(start({})).toBeUndefined();
  expect(start({ usedPct: 98 })?.unread).toBe(1);
  expect(start({ usedPct: 98, resetsAt: new Date(now - 1) })).toBeUndefined();
  expect(start({ limits: [{ kind: "5h", used_pct: 99, resets_at: null }] })?.unread).toBe(1);
  expect(start({ limits: [{ kind: "week:opus", used_pct: 99, resets_at: null }] })).toBeUndefined();
  expect(start({ observedAt: new Date(now - 31 * MINUTE) })?.unread).toBe(1);
  // A warning already showing stays.
  const shown = nextEpisode(undefined, out, [known[0]], now)!;
  expect(nextEpisode(shown, out, [known[0], { ...known[1], usedPct: 40, observedAt: new Date(now) }], now)?.since).toBe(now);
});

test("only a reset that frees an account re-arms the warning", () => {
  const rearm = (week: number, short: number) => {
    const s = sample(week);
    s.figure.limits = [{ kind: "5h", used_pct: short, resets_at: new Date(now + MINUTE).toISOString() }];
    return nextEpisode(undefined, ranked(s), [known[0]], now)?.rearmAt;
  };
  expect(rearm(98, 15)).toBe(reset);
  expect(rearm(98, 99)).toBe(reset);
  expect(rearm(30, 99)).toBe(now + MINUTE);
});

test("a device is alerted once, failures back off and never reach the other alerts", async () => {
  const alert = { provider, since: now, account: a, label: null, resetsAt: null, unread: 0, billingMachines: [] } as QuotaAlert;
  const subs = [{ id: "bad" }, { id: "good" }] as Parameters<ReturnType<typeof createEpisodePusher>>[1];
  const sent: string[] = [], acked: string[] = [];
  let ackFails = true;
  const push = createEpisodePusher({
    sendOne: async (sub, _, hooks) => {
      expect(hooks.retried).toBe(true);
      sent.push(sub.id);
      if (sub.id === "bad") throw new Error("offline");
      hooks.accepted();
      return true;
    },
    acknowledge: async (_, id) => { if (ackFails) throw new Error("database"); acked.push(id); },
  });
  await push(alert, subs, now);
  await push(alert, subs, now + 5_000);
  expect(sent).toEqual(["bad", "good"]);
  ackFails = false;
  await push(alert, subs, now + MINUTE);
  expect(sent).toEqual(["bad", "good", "bad"]);
  expect(acked).toEqual(["good"]);
  await push(alert, [subs[0]], now + 2 * MINUTE);
  expect(sent).toHaveLength(3);
  await push(alert, [subs[0]], now + 3 * MINUTE);
  expect(sent).toHaveLength(4);
});

test("billing follows reported use before signed-in fallback, never unknown usage", () => {
  const paid = sample(97, a, null);
  paid.figure.extra_usage = { enabled: true, used_cents: 0, limit_cents: 500 };
  const state = nextEpisode(undefined, ranked(paid, sample(98, b, null)), known, now)!;
  const quotas = [{ provider, account: a, label: "work@example.com", machineIds: ["buildbox", "desk"] }] as AccountQuota[];
  const machine = (name: string, account?: string) => ({
    machineId: name, name, accounts: account ? [{ provider, account } as MachineAccount] : undefined,
  }) as Machine;
  const [alert] = quotaAlerts([{ provider, state }], quotas, [
    machine("desk", b), machine("buildbox"), machine("air", a), machine("mini", c),
    { ...machine("asleep", a), connectivity: "unreachable" },
  ]);
  expect(alert.billingMachines).toEqual(["buildbox", "air"]);
  expect(allOutAlert(alert, now)).toMatchObject({
    title: "All Claude accounts are nearly out", category: "quota",
    body: "work@example.com · reset time unknown · Couldn't read 1 account\nExtra usage can bill on: buildbox, air",
  });
  const codex = allOutAlert({ ...alert, provider: "codex", resetsAt: reset, unread: 0, billingMachines: [] }, now);
  expect(codex.title).toBe("All Codex accounts are nearly out");
  expect(codex.body).toBe("work@example.com resets in 1h");
});

const url = process.env.AOC_TEST_DATABASE_URL;
test.skipIf(!url)("PostgreSQL persists episodes, delivery and switch history across passes", async () => {
  const client = postgres(url!, { max: 1 });
  try {
    await drizzle(client, { schema }).transaction(async tx => {
      for (const name of ["account_quotas", "account_switches", "account_quota_minutes", "quota_samples",
        "quota_decisions", "quota_episodes"]) {
        const table = sql.identifier(name);
        await tx.execute(sql`CREATE TEMP TABLE ${table} (LIKE public.${table} INCLUDING ALL) ON COMMIT DROP`);
      }
      const id = crypto.randomUUID(), phone = crypto.randomUUID();
      const move = { provider, at: new Date(now).toISOString(), reason: "fleet", from: a, to: b } as const;
      await recordSwitch(tx, id, move);
      await recordSwitch(tx, id, move);
      await recordSwitch(tx, id, { ...move, provider: "codex" });
      for (let i = 1; i <= 5; i++) {
        await recordSwitch(tx, id, { ...move, at: new Date(now - i * MINUTE).toISOString() });
      }
      await recordSwitch(tx, id, { ...move, at: new Date(now - 31 * 86400000).toISOString() });
      expect(await tx.select().from(schema.accountSwitches)).toHaveLength(8);
      await pruneQuotas(tx);
      expect(await tx.select().from(schema.accountSwitches)).toHaveLength(7);
      const history = await recentSwitches(tx);
      expect(history.map(h => h.at)).toEqual([now, now, now - MINUTE, now - 2 * MINUTE, now - 3 * MINUTE]);
      const snapshot = { account_status: {
        providers: [{ provider, automation: "on", last_switch: move, deferred: null }],
        held: [{ provider, account: b, in_use: true, usable: true, login_expires_at: null }],
      } } as StoredSnapshot;
      const quotas = [{ provider, account: b, label: "work@example.com" }] as AccountQuota[];
      expect(machineAccounts(id, snapshot, quotas, history)?.[0]).toMatchObject({
        account: b, label: "work@example.com", switches: history.filter(h => h.provider === provider)
          .map(h => ({ from: a, to: b, at: h.at, reason: "fleet" })),
      });

      await tx.insert(schema.accountQuotas).values([
        { provider, account: a }, { provider, account: b }, { provider: "codex", account: a },
        { provider, account: c, lastSeenAt: new Date(now - 31 * 86400000) },
      ].map(q => ({ ...q, source: "fixture" })));
      const read = (minute: number, used_pct: number, agent: string = provider) =>
        tx.insert(schema.quotaSamples).values({
          provider: agent, account: a, role: "machine", observedAt: new Date(now + minute * MINUTE),
          figure: sample(used_pct).figure,
        });
      const poll = (minute: number, devices = [id, phone]) =>
        refreshEpisodes(tx, new Date(now + minute * MINUTE), devices);
      const alerts = async () => quotaAlerts(await tx.select().from(schema.quotaEpisodes), [], []);
      await read(0, 97);
      await read(0, 15, "codex");
      // First pass after downtime, then a restart with only one device delivered.
      expect((await poll(0)).deliveries).toHaveLength(1);
      const [alert] = await alerts();
      expect(alert).toMatchObject({ provider, since: now, unread: 1 });
      await acknowledge(tx, alert, id);
      expect((await poll(1)).deliveries[0].pending).toEqual([phone]);
      await acknowledge(tx, alert, phone);
      expect(await poll(2)).toEqual({ changed: false, deliveries: [] });
      await read(3, 96);
      await poll(3);
      expect(await alerts()).toEqual([]);
      await read(4, 97);
      expect((await poll(4)).deliveries).toEqual([]);
      await read(5, 94);
      await poll(5);
      await read(6, 97);
      expect((await poll(6)).deliveries[0].pending).toEqual([id, phone]);
      await acknowledge(tx, alert, id);
      expect((await poll(7)).deliveries[0].pending).toEqual([id, phone]);
      await read(8, 97, "codex");
      expect((await poll(8, [])).deliveries).toEqual([]);
      expect(await alerts()).toHaveLength(2);
      expect((await poll(9)).deliveries).toEqual([]);
      const old = process.env.AOC_QUOTA;
      try {
        process.env.AOC_QUOTA = "off";
        expect(await poll(10)).toEqual({ changed: false, deliveries: [] });
      } finally {
        if (old === undefined) delete process.env.AOC_QUOTA;
        else process.env.AOC_QUOTA = old;
      }
    });
  } finally {
    await client.end();
  }
});
