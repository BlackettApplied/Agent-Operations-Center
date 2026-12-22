import { expect, test } from "bun:test";
import type { AccountStatus, AccountSwitch } from "@aoc/protocol";
import { db } from "../src/db";
import { accountPlan, cleanStatus, machineAccounts, switchLine, warnings, type StoredSnapshot } from "../src/quota/accounts";
import { FRESH_MS, MINUTE, rankAccounts, type Sample } from "../src/quota/ranking";

const now = new Date("2026-12-22T18:00:00Z");
const time = now.getTime();
const a = "a".repeat(16), b = "b".repeat(16), c = "c".repeat(16);
const claude = { provider: "claude_code", automation: "on", last_switch: null, deferred: null } as const;
const codex = { ...claude, provider: "codex" } as const;
const status: AccountStatus = {
  providers: [claude],
  held: [{ provider: "claude_code", account: a, in_use: true, usable: true,
    login_expires_at: new Date(time + 3 * 24 * 60 * MINUTE).toISOString() }],
};
const samples: Sample[] = [a, b, c].map((account, i) => ({
  provider: "claude_code", account, observedAt: time, role: "collector",
  figure: {
    used_pct: i === 0 ? 100 : 10,
    resets_at: new Date(time + (i + 10) * MINUTE).toISOString(),
    extra_usage: { enabled: true, limit_cents: 1000, used_cents: 0 },
    limits: i === 2 ? [{ kind: "week:opus", used_pct: 98, resets_at: null }] : [],
  },
}));
const rank = async (_: unknown, p: "claude_code" | "codex", at: Date) => ({
  from: c, ...rankAccounts(p, at.getTime(), samples, null),
});

test("committed first, exhausted omitted even with extra usage, model limits retained", async () => {
  const plan = await accountPlan(db, now, "machine", true, status, rank);
  expect(plan).toEqual({
    version: time, expires_at: new Date(time + FRESH_MS).toISOString(),
    providers: [{ provider: "claude_code", current_out: true, ranked: [
      { account: c, observed_at: now.toISOString(), blocked_models: ["opus"] },
      { account: b, observed_at: now.toISOString(), blocked_models: [] },
    ] }],
  });
  expect(warnings(status, plan, now)?.claude_code).toEqual({ missing: [c], expiring: [a] });
  expect(await accountPlan(db, new Date(time + FRESH_MS + 1), "machine", true, status, rank)).toBeUndefined();
});

test("old observers, collectors, paused machines and disabled quota receive no plan", async () => {
  const fail = async (): Promise<never> => { throw new Error("unexpected ranking"); };
  expect(await accountPlan(db, now, "machine", true, undefined, fail)).toBeUndefined();
  expect(await accountPlan(db, now, "collector", true, status, fail)).toBeUndefined();
  expect(await accountPlan(db, now, "machine", false, status, fail)).toBeUndefined();
  for (const automation of ["off", "paused_by_hand"] as const) {
    expect(await accountPlan(db, now, "machine", true, { ...status, providers: [{ ...claude, automation }] }, fail)).toBeUndefined();
  }
});

test("only opaque status survives and repeated switch notifications produce one short line", () => {
  const move: AccountSwitch = { provider: "claude_code", from: b, to: c, reason: "limit", at: now.toISOString() };
  const raw = { providers: [{ ...claude, last_switch: { ...move, label: "omit" } }], held: [{ ...status.held[0], token: "omit" }] };
  expect(cleanStatus(raw)).toEqual({ ...status, providers: [{ ...claude, last_switch: move }] });
  expect(cleanStatus({ ...raw, providers: [{ ...claude, last_switch: { ...move, to: "x@example.test" } }] })).toBeUndefined();
  expect(cleanStatus({ ...status, providers: [codex, codex] })).toBeUndefined();
  expect(cleanStatus({ ...status, providers: [{ ...codex, last_switch: move }] })).toBeUndefined();
  expect(switchLine("test-machine", move)).toBe(`[accounts] ${move.at} test-mac claude_code bbbbbb -> cccccc (limit)`);
  expect(switchLine("test-machine", move, move.at)).toBeUndefined();
});

test("an exhausted decision defers to the simulation, rejected returns are a last resort", async () => {
  const readings = samples.map((s, i) => ({
    ...s, figure: { ...s.figure, used_pct: [92, 100, 20][i] },
  }));
  const machine = (account: string) => ({ ...status, held: [{ ...status.held[0], account }] });
  const rank = async (_: unknown, p: "claude_code" | "codex") => ({
    from: b, ...rankAccounts(p, time, readings, { account: b, since: time, switches: [] }),
  });
  const order = async (account: string) =>
    (await accountPlan(db, now, "machine", true, machine(account), rank))?.providers[0].ranked.map(r => r.account);
  expect(await order(b)).toEqual([c, a]);
  expect(await order(c)).toEqual([c]);
  readings.pop();
  expect(await order(c)).toBeUndefined();
  expect(await order(b)).toEqual([a]);
});

test("Claude automation warns only for missing Claude choices", async () => {
  const plan = (await accountPlan(db, now, "machine", true, status, rank))!;
  plan.providers.push({ ...plan.providers[0], provider: "codex" });
  expect(warnings(status, plan, now)?.claude_code?.missing).toEqual([c]);
  const codex = { ...status.held[0], provider: "codex" as const, account: c };
  expect(warnings({ ...status, held: [codex] }, plan, now)?.claude_code?.missing).toEqual([c]);
});

test("only actionable problems and enabled login warnings reach the machine panel", async () => {
  const plan = await accountPlan(db, now, "machine", true, status, rank);
  const held = { ...status.held[0], account: c, usable: false, in_use: false,
    login_expires_at: new Date(time + 3 * 86400000 + 1).toISOString() };
  const account_status: AccountStatus = { ...status, held: [...status.held, held] };
  const snapshot = { account_status, account_warnings: warnings(account_status, plan, now) } as StoredSnapshot;
  expect(machineAccounts("desk", null, [], [])).toBeUndefined();
  for (const deferred of ["delay", "no_plan", "dwell", "busy", "hourly_cap"] as const) {
    account_status.providers = [{ ...claude, deferred }];
    expect(machineAccounts("desk", snapshot, [], [])?.[0]).toMatchObject({
      account: a, label: null, missing: [c], expiring: [a], waiting: null,
    });
  }
  account_status.providers = [{ ...claude, deferred: "verification" }];
  expect(machineAccounts("desk", snapshot, [], [])?.[0].waiting).toBe("could not verify login");
  account_status.providers = [{ ...claude, automation: "paused_by_hand" }];
  expect(machineAccounts("desk", snapshot, [], [])?.[0]).toMatchObject({ missing: [], expiring: [] });
});

test("plans and warnings follow each provider independently", async () => {
  const calls: string[] = [];
  const both = async (_: unknown, p: "claude_code" | "codex") => {
    calls.push(p);
    return { from: b, ...rankAccounts(p, time, samples.map(s => ({ ...s, provider: p })), null) };
  };
  const machine: AccountStatus = {
    providers: [{ ...claude, automation: "paused_by_hand" }, codex],
    held: [...status.held, { ...status.held[0], provider: "codex", account: c }],
  };
  const plan = await accountPlan(db, now, "machine", true, machine, both);
  expect(calls).toEqual(["codex"]);
  expect(plan?.providers.map(p => p.provider)).toEqual(["codex"]);
  expect(warnings(machine, plan, now)).toEqual({ codex: { missing: [b], expiring: [c] } });
  machine.providers = [claude, codex];
  const partial = await accountPlan(db, now, "machine", true, machine, async (tx, p) => {
    if (p === "claude_code") throw new Error("unavailable");
    return both(tx, p);
  });
  expect(partial?.providers.map(p => p.provider)).toEqual(["codex"]);
  expect(warnings(machine, partial, now)).toMatchObject({
    claude_code: { expiring: [a] }, codex: { expiring: [c] },
  });
});
