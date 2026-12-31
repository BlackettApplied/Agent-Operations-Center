import { describe, expect, test } from "bun:test";
import { planMoves, type PlanAccount, type PlanMachine } from "../src/quota/planner";
import { accountSize, learnSizes, leavePoint, outsideUse } from "../src/quota/planning";
import { MINUTE, rankAccounts, type Sample } from "../src/quota/ranking";

const now = Date.parse("2026-12-22T12:00:00Z");
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
/** `left` is dollars before machines should leave. */
const account = (name: string, days: number, left: number, more: Partial<PlanAccount> = {}): PlanAccount => ({
  account: name, resetsAt: now + days * DAY, windows: [{ left, resetsAt: now + days * DAY }],
  out: left <= 0, low: left > 0, blockedModels: [], outside: 0, ...more,
});
const machine = (id: string, on: string, rate: number, more: Partial<PlanMachine> = {}): PlanMachine => ({
  id, account: on, auto: true, usable: ["a", "b", "c", "d"], rate, models: [], since: now - DAY, left: [], switches: 0, failed: [], ...more,
});
const fleet = (on: string, ...rates: number[]) => rates.map((rate, i) => machine(`m${i + 1}`, on, rate));
const moves = (accounts: PlanAccount[], machines: PlanMachine[], lastMove = 0) =>
  planMoves(now, accounts, machines, lastMove).moves.map((m) => `${m.machine} ${m.to} ${m.reason}`);

describe("leaving", () => {
  const big = account("b", 6, 3000);

  test("machines leave one at a time, busiest first, well before the account is empty", () => {
    // Five machines at $50 an hour: 50 minutes of warning is worth $42.
    expect(moves([account("a", 5, 45), big], fleet("a", 5, 30, 8, 5, 2))).toEqual([]);
    expect(moves([account("a", 5, 40), big], fleet("a", 5, 30, 8, 5, 2))).toEqual(["m2 b early"]);
    // The same load is safe if the week resets first.
    expect(moves([account("a", 0.03, 40), big], fleet("a", 5, 30, 8, 5, 2))).toEqual([]);
  });

  test("a filling 5-hour limit moves machines too, even with most of the week left", () => {
    const filling = (left: number, resets: number) => account("a", 5, 3000, {
      windows: [{ left: 3000, resetsAt: now + 5 * DAY }, { left, resetsAt: now + resets }],
    });
    expect(moves([filling(45, 3 * HOUR), big], fleet("a", 5, 30, 8, 5, 2))).toEqual([]);
    expect(moves([filling(40, 3 * HOUR), big], fleet("a", 5, 30, 8, 5, 2))).toEqual(["m2 b early"]);
    // It resets before it runs out: stay.
    expect(moves([filling(40, 0.7 * HOUR), big], fleet("a", 5, 30, 8, 5, 2))).toEqual([]);
  });

  test("the next one waits for the last to land and for new readings", () => {
    const low = [account("a", 5, 10), big];
    const rest = fleet("a", 5, 0, 8, 5, 2);
    rest[1] = machine("m2", "a", 30, { asked: { account: "b", reason: "early" } });
    expect(planMoves(now, low, rest).pending).toEqual(new Set(["m2"]));
    expect(moves(low, rest, now - MINUTE)).toEqual([]);
    rest[1] = machine("m2", "b", 30);
    expect(moves(low, rest, now - 3 * MINUTE)).toEqual([]);
    expect(moves(low, rest, now - 4 * MINUTE)).toEqual(["m3 b early"]);
  });

  test("with minutes left, as many leave at once as it takes", () => {
    expect(moves([account("a", 5, 5), big], fleet("a", 40, 30, 20, 5, 5), now)).toEqual(["m1 b early", "m2 b early"]);
  });

  test("a move that never lands is given up, and the machine tries another account", () => {
    const options = [account("a", 5, 4), big, account("c", 7, 3000)];
    expect(moves(options, [machine("m1", "a", 30, { failed: ["b"] })], now - 11 * MINUTE)).toEqual(["m1 c early"]);
    expect(moves(options, [machine("m1", "a", 30)], now - 80 * MINUTE)).toEqual(["m1 b early"]);
  });

  test("a move is taken back when its reason goes, or its account can no longer take the machine", () => {
    const stands = (here: PlanAccount, to: PlanAccount[], reason: "limit" | "model" | "early" | "sooner", more = {}) => {
      const plan = planMoves(now, [here, ...to], [machine("m1", "a", 30, { asked: { account: "b", reason }, ...more })], now);
      return plan.pending.size === 1 && plan.order.get("m1")![0] === "b";
    };
    const out = account("a", 5, 0), low = account("a", 5, 8), full = account("a", 5, 3000);
    expect(stands(out, [big], "limit")).toBe(true);
    // The limit reset.
    expect(stands(full, [big], "limit")).toBe(false);
    expect(stands(low, [big], "early")).toBe(true);
    expect(stands(full, [big], "early")).toBe(false);
    const fable = { ...full, blockedModels: ["fable"] };
    expect(stands(fable, [big], "model", { models: ["claude-fable-5"] })).toBe(true);
    expect(stands(full, [big], "model", { models: ["claude-fable-5"] })).toBe(false);
    expect(stands(full, [account("b", 2, 3000)], "sooner")).toBe(true);
    expect(stands(full, [account("b", 5, 3000)], "sooner")).toBe(false);
    // Where it was going filled up, or this machine got busier. With nothing left here it still goes.
    for (const reason of ["early", "sooner"] as const) {
      expect(stands(reason === "early" ? low : full, [account("b", 2, 6)], reason)).toBe(false);
    }
    expect(stands(out, [account("b", 2, 6)], "limit")).toBe(true);
    expect(stands(low, [account("b", 2, 40)], "early")).toBe(true);
    // With somewhere better to go, it goes there instead, in one move.
    for (const here of [out, account("a", 5, 4)]) {
      const m = machine("m1", "a", 30, { asked: { account: "b", reason: "early" }, switches: 1 });
      const plan = planMoves(now, [here, account("b", 2, 3), account("c", 6, 3000)], [m]);
      expect([plan.pending.size, plan.moves.map((x) => x.to)]).toEqual([0, ["c"]]);
    }
    // No fresh reading of where it was going, out, no login there, paused, or at its cap.
    expect(stands(out, [], "limit")).toBe(false);
    expect(stands(out, [account("b", 6, 0)], "limit")).toBe(false);
    for (const more of [{ usable: ["a"] }, { auto: false }, { switches: 2 }]) expect(stands(out, [big], "limit", more)).toBe(false);
  });

  test("a machine moves at most once in a pass, and never to where it is", () => {
    const options = [account("a", 5, 8), account("b", 4, 1), account("c", 6, 3)];
    for (const [x, y] of [[10, 45], [45, 10], [5, 5], [60, 60]]) {
      const got = planMoves(now, options, [machine("m1", "b", x!), machine("m2", "c", y!), machine("m3", "a", 3)]).moves;
      expect(new Set(got.map((m) => m.machine)).size).toBe(got.length);
      expect(got.filter((m) => m.from === m.to)).toEqual([]);
    }
  });

  test("paused machines never move, but their use counts", () => {
    const paused = machine("m1", "a", 60, { auto: false });
    expect(moves([account("a", 5, 40), big], [paused, machine("m2", "a", 1)])).toEqual([]);
    expect(moves([account("a", 5, 18), big], [paused, machine("m2", "a", 1)])).toEqual(["m2 b early"]);
  });

  test("so does use from outside the fleet", () => {
    expect(moves([account("a", 5, 40), big], fleet("a", 5))).toEqual([]);
    expect(moves([account("a", 5, 8, { outside: 60 }), big], fleet("a", 5))).toEqual(["m1 b early"]);
  });
});

describe("where to go", () => {
  test("a small account that resets soonest takes the light machines and no more", () => {
    // $30 lasts two light machines about three hours. The rest go to the big one.
    const small = account("b", 2, 30);
    const got = moves([account("a", 5, 0), small, account("c", 6, 3000)], fleet("a", 40, 25, 20, 5, 5));
    expect(got).toEqual(["m1 c limit", "m2 c limit", "m3 c limit", "m4 b limit", "m5 b limit"]);
  });

  test("a short window counts as well as the week", () => {
    const short = account("b", 2, 3000, { windows: [{ left: 3000, resetsAt: now + 2 * DAY }, { left: 10, resetsAt: now + 4 * HOUR }] });
    const others = [account("a", 5, 0), account("c", 6, 3000)];
    expect(moves([...others, short], fleet("a", 20))).toEqual(["m1 c limit"]);
    short.windows[1]!.resetsAt = now + 20 * MINUTE;
    expect(moves([...others, short], fleet("a", 20))).toEqual(["m1 b limit"]);
  });

  test("the longest-lasting account when none is big enough, and nowhere when all are out", () => {
    const a = account("a", 5, 0);
    expect(moves([a, account("b", 2, 10), account("c", 6, 20)], fleet("a", 40))).toEqual(["m1 c limit"]);
    expect(moves([a, account("b", 2, 0)], fleet("a", 40))).toEqual([]);
  });

  test("only accounts it is signed in to, and none that block its model", () => {
    const options = [account("a", 5, 0), account("b", 2, 900, { blockedModels: ["fable"] }), account("c", 6, 900)];
    const m = machine("m1", "a", 5, { models: ["claude-fable-5"] });
    expect(moves(options, [m])).toEqual(["m1 c limit"]);
    expect(moves(options, [{ ...m, models: [] }])).toEqual(["m1 b limit"]);
    expect(moves(options, [{ ...m, usable: ["a"] }])).toEqual([]);
  });

  test("a model limit moves only the machines that use that model", () => {
    const options = [account("a", 5, 900, { blockedModels: ["fable"] }), account("b", 6, 900)];
    expect(moves(options, [machine("m1", "a", 5), machine("m2", "a", 5, { models: ["claude-fable-5"] })]))
      .toEqual(["m2 b model"]);
  });

  test("an account it left nearly empty is a last resort", () => {
    const options = [account("a", 5, 0), account("b", 2, 60, { low: false }), account("c", 6, 5)];
    const m = machine("m1", "a", 5, { left: ["b"] });
    expect(moves(options, [m])).toEqual(["m1 c limit"]);
    expect(moves(options.slice(0, 2), [m])).toEqual(["m1 b limit"]);
  });
});

describe("the week that resets soonest", () => {
  const options = [account("a", 6, 3000), account("b", 2, 3000)];

  test("one machine at a time, once it has stayed put and the last one has settled", () => {
    expect(moves(options, fleet("a", 5, 9))).toEqual(["m2 b sooner"]);
    expect(moves(options, fleet("a", 5, 9), now - MINUTE)).toEqual([]);
    expect(moves(options, [machine("m1", "a", 5, { since: now - 59 * MINUTE })])).toEqual([]);
  });

  test("not for a few hours' difference, without clear room, or back to one it just left", () => {
    expect(moves([account("a", 6, 3000), account("b", 5.6, 3000)], fleet("a", 5))).toEqual([]);
    expect(moves([account("a", 6, 3000), account("b", 2, 3000, { low: false })], fleet("a", 5))).toEqual([]);
    expect(moves([account("a", 6, 3000), account("b", 2, 15)], fleet("a", 5))).toEqual([]);
    expect(moves(options, [machine("m1", "a", 5, { left: ["b"] })])).toEqual([]);
  });

  test("unused accounts come last", () => {
    const unused = (name: string) => account(name, 7, 3000, { resetsAt: Infinity });
    expect(moves([unused("a"), unused("b")], fleet("a", 5))).toEqual([]);
    expect(moves([account("a", 5, 0), unused("b"), account("c", 6, 3000)], fleet("a", 5))).toEqual(["m1 c limit"]);
  });
});

test("a small account takes only as many machines as it can keep for hours, in moves and in fallbacks", () => {
  // $90 would last all nine 2.5 hours, which is not long enough for nine.
  const machines = fleet("a", ...Array(9).fill(4));
  const options = (left: number) => [account("a", 1, left), account("b", 2, 90), account("c", 4, 3000)];
  const to = (list: (string | undefined)[], name: string) => list.filter((x) => x === name).length;
  const moved = planMoves(now, options(0), machines).moves.map((m) => m.to);
  expect([to(moved, "b"), to(moved, "c")]).toEqual([4, 5]);
  const next = [...planMoves(now, options(3000), machines).order.values()].map((o) => o[1]);
  expect([to(next, "b"), to(next, "c")]).toEqual([4, 5]);
});

test("a machine at its hourly cap is not asked to move, and still counts where it is", () => {
  const capped = machine("m1", "a", 60, { switches: 2 });
  const options = (left: number) => [account("a", 5, left), account("b", 6, 3000)];
  expect(moves(options(8), [capped, machine("m2", "a", 10)])).toEqual(["m2 b early"]);
  const out = planMoves(now, options(0), [capped]);
  expect(out.moves).toEqual([]);
  expect(out.order.get("m1")).toEqual(["a", "b"]);
});

test("an account that could not be reached goes last, for as long as it is remembered", () => {
  const options = [account("a", 5, 0), account("b", 2, 3000), account("c", 6, 3000)];
  const m = machine("m1", "a", 5, { failed: ["b"] });
  const plan = planMoves(now, options, [m]);
  expect(plan.moves.map((x) => x.to)).toEqual(["c"]);
  expect(plan.order.get("m1")).toEqual(["c", "b"]);
  // The latest request failed as well as an earlier one.
  const both = { ...m, failed: ["b", "c"] };
  expect(planMoves(now, options, [both]).moves).toEqual([]);
  expect(planMoves(now, options, [both]).order.get("m1")).toEqual(["a", "b", "c"]);
});

test("fallbacks spread the fleet out", () => {
  const plan = planMoves(now, [account("a", 5, 3000), account("b", 6, 60), account("c", 7, 60)], fleet("a", 20, 20, 1));
  expect(plan.moves).toEqual([]);
  expect(plan.order.get("m1")).toEqual(["a", "b", "c"]);
  expect(plan.order.get("m2")).toEqual(["a", "c", "b"]);
  expect(plan.lasts.get("b")).toBe(Infinity);
});

test("a stampede: nine machines never land together on a small account", () => {
  const rates = [40, 30, 20, 12, 9, 8, 5, 2, 1];
  const plan = planMoves(now, [account("a", 5, 0), account("b", 2, 90), account("c", 3, 90), account("d", 6, 3000)], fleet("a", ...rates));
  const load = (to: string) => plan.moves.filter((m) => m.to === to)
    .reduce((sum, m) => sum + rates[Number(m.machine.slice(1)) - 1]!, 0);
  expect(plan.moves).toHaveLength(9);
  expect(load("b")).toBeLessThanOrEqual(45);
  expect(load("c")).toBeLessThanOrEqual(45);
});

test("the leave point keeps more spare on small accounts and where extra usage bills", () => {
  expect(leavePoint("claude_code", 35, false)).toBe(99);
  expect(leavePoint("claude_code", 35, true)).toBe(98);
  expect(leavePoint("codex", 1.5, false)).toBeCloseTo(97.33, 1);
  // A 5-hour window on a small plan: a few dollars.
  expect(leavePoint("claude_code", 0.3, false)).toBe(80);
});

test("an account's size comes from its fuller days and falls back to its plan", () => {
  expect(accountSize([], 7)).toBe(7);
  // Two days where something else used most of the account.
  const days = [{ usd: 20, pct: 20 }, { usd: 100, pct: 20 }, { usd: 1500, pct: 30 }, { usd: 1500, pct: 30 }];
  expect(accountSize(days, 7)).toBeCloseTo(48, 0);
  expect(accountSize([{ usd: 100, pct: 1 }, { usd: 0, pct: 40 }], 7)).toBe(7);
});

test("an hour with an unpriced model says nothing about an account's size", () => {
  const prices = new Map([["known", { standard: { input: 0, output: 1, cacheRead: 0, cacheWrite5m: 0, cacheWrite1h: 0 }, fast: null, ultrafast: null }]]);
  const row = (hour: string, model: string, output: number) => ({ provider: "codex", account: "a", machine: "", speed: "standard", hour, model, output });
  const climb = (hour: string, pct: number) => ({ provider: "codex", account: "a", hour, day: "1", pct });
  const size = (plan: string | null, spent: ReturnType<typeof row>[], climbs: ReturnType<typeof climb>[]) =>
    learnSizes([{ provider: "codex", account: "a", plan }], { spent, climbs }, prices).get("codex a")?.size;
  const spent = [row("1", "known", 100), row("2", "known", 5), row("2", "new", 1e9)];
  expect(size("prolite", spent, [climb("1", 10), climb("2", 10)])).toBeCloseTo(9);
  expect(size("prolite", spent, [climb("2", 10)])).toBe(7);
  // Use in an hour nobody read is left out by itself.
  expect(size("prolite", [...spent, row("3", "known", 1e9)], [climb("1", 10)])).toBeCloseTo(9);
  expect(size(null, spent, [climb("2", 10)])).toBeUndefined();
});

test("use this fleet can't explain is measured over an hour and forgives rounding", () => {
  const at = (minutes: number, used_pct: number): Sample => ({
    provider: "codex", account: "a", role: "collector", observedAt: now + minutes * MINUTE,
    figure: { used_pct, resets_at: new Date(now + DAY).toISOString() },
  });
  const outside = (samples: Sample[], spent: number) =>
    outsideUse(samples, rankAccounts("codex", now, samples)[0]!, 10, spent);
  expect(outside([at(-60, 20), at(0, 25)], 0)).toBe(40);
  expect(outside([at(-60, 20), at(0, 25)], 45)).toBe(0);
  expect(outside([at(-60, 20), at(0, 21)], 0)).toBe(0);
  expect(outside([at(-20, 20), at(0, 25)], 0)).toBe(0);
  // Only the climb since the last reset counts.
  expect(outside([at(-60, 90), at(-40, 1), at(0, 4)], 0)).toBeCloseTo(30);
});
