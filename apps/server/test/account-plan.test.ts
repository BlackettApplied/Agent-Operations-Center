import { expect, test } from "bun:test";
import type { AccountStatus, AccountSwitch } from "@aoc/protocol";
import { accountPlan, cleanStatus, machineAccounts, switchLine, warnings, type StoredSnapshot } from "../src/quota/accounts";
import { noteReadings, type CurrentPlan } from "../src/quota/planning";
import { FRESH_MS, MINUTE, rankAccounts, type Provider, type Sample } from "../src/quota/ranking";

const now = new Date("2026-12-22T18:00:00Z");
const time = now.getTime();
const a = "a".repeat(16), b = "b".repeat(16), c = "c".repeat(16);
const claude = { provider: "claude_code", automation: "on", last_switch: null, deferred: null } as const;
const codex = { ...claude, provider: "codex" } as const;
const status: AccountStatus = {
  paced: true,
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
const desk = "desk";
/** The fleet's plan as the planning loop leaves it, with one machine on `from`. */
function planned(order: string[], from = a, rows = samples): (p: Provider) => CurrentPlan | undefined {
  return (provider) => ({
    at: time, moves: [], pending: new Set(), over: [], order: new Map([[desk, order]]), lasts: new Map(), from: new Map([[desk, { account: from, switched: null }]]),
    ranking: rankAccounts(provider, time, rows.map(s => ({ ...s, provider })), () => 98), leaveAt: () => 98,
    sizes: new Map(), rates: new Map(),
  });
}

test("Grok status is ignored without losing the machine's switchable accounts", () => {
  const mixed: AccountStatus = {
    paced: true, providers: [claude, { ...claude, provider: "grok" }, codex],
    held: [...status.held, { ...status.held[0], provider: "grok" }],
  };
  expect(cleanStatus(mixed)).toEqual({ ...status, providers: [claude, codex] });
  expect(accountPlan(desk, now, "machine", true, mixed, planned([b]))?.providers.map(p => p.provider)).toEqual(["claude_code"]);
  expect(warnings(mixed, now, planned([b]))).not.toHaveProperty("grok");
  expect(machineAccounts(desk, { account_status: mixed } as StoredSnapshot, [], [])?.map(a => a.provider))
    .toEqual(["claude_code", "codex"]);
  expect(rankAccounts("codex", time, samples.map(s => ({ ...s, provider: "grok" })))).toEqual([]);
});

test("its place first, then its own fallbacks, without exhausted accounts even with extra usage", () => {
  const plan = accountPlan(desk, now, "machine", true, status, planned([c, a, b]));
  expect(plan).toEqual({
    version: time, expires_at: new Date(time + FRESH_MS).toISOString(),
    providers: [{ provider: "claude_code", current_out: true, paced: true, leave_at: 98, ranked: [
      { account: c, observed_at: now.toISOString(), blocked_models: ["opus"] },
      { account: b, observed_at: now.toISOString(), blocked_models: [] },
    ] }],
  });
  expect(warnings(status, now, planned([c, a, b]))?.claude_code).toEqual({ missing: [b], expiring: [a] });
});

test("no plan for an unplanned machine, a stopped loop, or one that has moved by itself since", () => {
  const at = (minutes: number) => new Date(time + minutes * MINUTE);
  const get = (machine: string, when: Date, from: string) =>
    accountPlan(machine, when, "machine", true, status, planned([c, b], from));
  expect(get("other", now, a)).toBeUndefined();
  expect(get(desk, at(3), a)).toBeDefined();
  expect(get(desk, at(4), a)).toBeUndefined();
  expect(get(desk, now, b)).toBeUndefined();
  expect(accountPlan(desk, now, "machine", true, status, () => undefined)).toBeUndefined();
  expect(accountPlan(desk, now, "machine", true, status, planned([a, c], b))).toBeUndefined();
  // It went there and came back, all since the plan was made.
  const last_switch = { provider: "claude_code", from: b, to: a, reason: "manual", at: now.toISOString() } as const;
  const back = { ...status, providers: [{ ...claude, last_switch }] };
  expect(accountPlan(desk, now, "machine", true, back, planned([c, b]))).toBeUndefined();
});

test("nobody is sent away from an account whose limit has just reset", () => {
  const plans = planned([c, b]);
  const at = (minutes: number) => new Date(time + minutes * MINUTE);
  const soon = samples.map((s, i) => i ? s : { ...s, figure: { ...s.figure, resets_at: at(1).toISOString() } });
  expect(accountPlan(desk, at(2), "machine", true, status, plans)).toBeDefined();
  expect(accountPlan(desk, at(0.9), "machine", true, status, planned([c, b], a, soon))).toBeDefined();
  expect(accountPlan(desk, at(1), "machine", true, status, planned([c, b], a, soon))).toBeUndefined();
});

test("a model limit that has reset sends nobody away either", () => {
  const at = (minutes: number) => new Date(time + minutes * MINUTE);
  const limits = [{ kind: "week:opus", used_pct: 99, resets_at: at(1).toISOString() }];
  const get = (minutes: number) => accountPlan(desk, at(minutes), "machine", true, status, planned([b, c], a, samples.map((s, i) =>
    i ? s : { ...s, figure: { ...s.figure, used_pct: 10, limits, resets_at: at(600).toISOString() } })));
  // An instruction to leave ends when the limit behind it does.
  expect(get(0.5)?.expires_at).toBe(at(1).toISOString());
  expect(get(1)).toBeUndefined();
});

test("nobody is sent to an account whose week has reset since it was chosen", () => {
  const at = (minutes: number) => new Date(time + minutes * MINUTE);
  const rows = samples.map((s, i) => ({ ...s, figure: { ...s.figure, used_pct: 50, ...(i === 1 && { resets_at: at(1).toISOString() }) } }));
  const get = (minutes: number) => accountPlan(desk, at(minutes), "machine", true, status, planned([b, a, c], a, rows));
  expect(get(0.5)).toMatchObject({ expires_at: at(1).toISOString(), providers: [{ ranked: [{ account: b }, { account: a }, { account: c }] }] });
  expect(get(1)?.providers[0]?.ranked.map(r => r.account)).toEqual([a, c]);
});

test("an old reading of a full account sends nobody away", () => {
  const rows = samples.map((s, i) => ({ ...s, observedAt: time - (i ? 0 : 4 * MINUTE) }));
  const get = (minutes: number) => accountPlan(desk, new Date(time + minutes * MINUTE), "machine", true, status, planned([b, c], a, rows));
  expect(get(0)).toMatchObject({ expires_at: new Date(time + MINUTE).toISOString(), providers: [{ current_out: true }] });
  expect(get(1)?.providers[0]?.current_out).toBe(false);
});

test("nobody is sent to an account the collector has just seen fill up, even without a weekly figure", () => {
  const roomy = "d".repeat(16);
  const rows = [...samples.filter(s => s.account !== b), { ...samples[1]!, account: roomy }]
    .map(s => ({ ...s, figure: { ...s.figure, used_pct: 50 } }));
  const get = () => accountPlan(desk, new Date(time + 20_000), "machine", true, status, planned([roomy, c, a], a, rows))
    ?.providers[0]?.ranked.map(r => r.account);
  const seen = (seconds: number, used_pct: number, resets: number, kind = "5h") => noteReadings([{ provider: "claude_code", account: roomy,
    pool: null, label: null, plan: null, used_pct: null, resets_at: null, source: "live", login_expires_at: null, signed_out: false,
    observed_at: new Date(time + seconds * 1000).toISOString(),
    limits: [{ kind, used_pct, resets_at: new Date(time + resets * 1000).toISOString() }] }], time + 20_000);
  seen(10, 60, 3600);
  seen(10, 100, 15);
  expect(get()).toEqual([roomy, c, a]);
  seen(10, 100, 3600);
  expect(get()).toEqual([a, c]);
  // Newer figures count only if they show room in the same window.
  seen(12, 25, 3600, "week");
  seen(5, 10, 3600);
  expect(get()).toEqual([a, c]);
  seen(14, 10, 3600);
  expect(get()).toEqual([roomy, c, a]);
});

test("losing the account it was sent to does not send it to another", () => {
  const roomy = (missing: string) => samples.filter(s => s.account !== missing)
    .map(s => ({ ...s, figure: { ...s.figure, used_pct: 50 } }));
  const get = (rows: Sample[]) => accountPlan(desk, now, "machine", true, status, planned([b, c, a], a, rows))
    ?.providers[0]?.ranked.map(r => r.account);
  expect(get(roomy(""))).toEqual([b, c, a]);
  expect(get(roomy(b))).toEqual([a, c]);
  // With nothing left here, the next one is right.
  expect(get(samples.filter(s => s.account !== b))).toEqual([c]);
});

test("old observers, collectors, paused machines and disabled quota receive no plan", () => {
  const fail = (): never => { throw new Error("unexpected plan"); };
  expect(accountPlan(desk, now, "machine", true, undefined, fail)).toBeUndefined();
  expect(accountPlan(desk, now, "machine", true, { ...status, paced: false }, fail)).toBeUndefined();
  expect(accountPlan(desk, now, "collector", true, status, fail)).toBeUndefined();
  expect(accountPlan(desk, now, "machine", false, status, fail)).toBeUndefined();
  for (const automation of ["off", "paused_by_hand"] as const) {
    expect(accountPlan(desk, now, "machine", true, { ...status, providers: [{ ...claude, automation }] }, fail)).toBeUndefined();
  }
});

test("only opaque status survives and repeated switch notifications produce one short line", () => {
  const move: AccountSwitch = { provider: "claude_code", from: b, to: c, reason: "limit", at: now.toISOString() };
  const raw = { paced: true, providers: [{ ...claude, last_switch: { ...move, label: "omit" } }], held: [{ ...status.held[0], token: "omit" }] };
  expect(cleanStatus(raw)).toEqual({ ...status, providers: [{ ...claude, last_switch: move }] });
  expect(cleanStatus({ ...raw, providers: [{ ...claude, last_switch: { ...move, to: "x@example.test" } }] })).toBeUndefined();
  expect(cleanStatus({ ...status, providers: [codex, codex] })).toBeUndefined();
  expect(cleanStatus({ ...status, providers: [{ ...codex, last_switch: move }] })).toBeUndefined();
  expect(switchLine("test-machine", move)).toBe(`[accounts] ${move.at} test-mac claude_code bbbbbb -> cccccc (limit)`);
  expect(switchLine("test-machine", move, move.at)).toBeUndefined();
});

test("a Codex login does not satisfy a missing Claude one", () => {
  const codex = { ...status.held[0], provider: "codex" as const, account: b };
  expect(warnings({ ...status, held: [codex] }, now, planned([a]))?.claude_code?.missing).toEqual([b]);
});

test("only actionable problems and enabled login warnings reach the machine panel", () => {
  const held = { ...status.held[0], account: b, usable: false, in_use: false,
    login_expires_at: new Date(time + 3 * 86400000 + 1).toISOString() };
  const account_status: AccountStatus = { ...status, held: [...status.held, held] };
  const snapshot = { account_status, account_warnings: warnings(account_status, now, planned([a])) } as StoredSnapshot;
  expect(machineAccounts("desk", null, [], [])).toBeUndefined();
  for (const deferred of ["delay", "no_plan", "dwell", "busy", "hourly_cap"] as const) {
    account_status.providers = [{ ...claude, deferred }];
    expect(machineAccounts("desk", snapshot, [], [])?.[0]).toMatchObject({
      account: a, label: null, missing: [b], expiring: [a], waiting: null,
    });
  }
  account_status.providers = [{ ...claude, deferred: "verification" }];
  expect(machineAccounts("desk", snapshot, [], [])?.[0].waiting).toBe("could not verify login");
  account_status.providers = [{ ...claude, automation: "paused_by_hand" }];
  expect(machineAccounts("desk", snapshot, [], [])?.[0]).toMatchObject({ missing: [], expiring: [] });
});

test("plans and warnings follow each provider independently", () => {
  const machine: AccountStatus = {
    paced: true,
    providers: [{ ...claude, automation: "paused_by_hand" }, codex],
    held: [...status.held, { ...status.held[0], provider: "codex", account: c }],
  };
  const plans = planned([c, b], c);
  expect(accountPlan(desk, now, "machine", true, machine, plans)?.providers.map(p => p.provider)).toEqual(["codex"]);
  expect(warnings(machine, now, plans)).toEqual({ codex: { missing: [b], expiring: [c] } });
  machine.providers = [claude, codex];
  const partial = (p: Provider) => p === "codex" ? plans(p) : undefined;
  expect(accountPlan(desk, now, "machine", true, machine, partial)?.providers.map(p => p.provider)).toEqual(["codex"]);
  expect(warnings(machine, now, partial)).toMatchObject({
    claude_code: { missing: [], expiring: [a] }, codex: { expiring: [c] },
  });
});
