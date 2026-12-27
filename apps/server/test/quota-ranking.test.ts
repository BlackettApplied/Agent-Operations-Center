import { describe, expect, test } from "bun:test";
import type { QuotaLimit } from "@aoc/protocol";
import { FRESH_MS, MINUTE, rankAccounts, type Sample } from "../src/quota/ranking";

const now = Date.parse("2026-12-22T12:00:00Z");
const iso = (offset: number) => new Date(now + offset).toISOString();
const first = 24 * 60 * MINUTE;
const later = 2 * first;
const limit = (kind: string, used_pct: number, offset = MINUTE): QuotaLimit =>
  ({ kind, used_pct, resets_at: iso(offset) });
function sample(account: string, used_pct: number, reset = first, age = 0, ...limits: QuotaLimit[]): Sample {
  return {
    provider: "codex", account, role: "machine", observedAt: now - age,
    figure: { used_pct, resets_at: iso(reset), limits },
  };
}
const a = sample("a", 30);
const b = sample("b", 20, later);
const rank = (rows: Sample[], provider: "codex" | "claude_code" = "codex") =>
  rankAccounts(provider, now, rows.map((s) => s.provider === "codex" ? { ...s, provider } : s));
/** The first account with room. */
const best = (rows: Sample[]) => rank(rows).find((r) => !r.out)?.account ?? null;
const state = (rows: Sample[], provider?: "codex" | "claude_code") =>
  rank(rows, provider).find((r) => r.account === "a")?.out;

describe("weekly order and usable readings", () => {
  test.each([
    ["none", [], null],
    ["one", [a], "a"],
    ["none with room", [sample("a", 100)], null],
    ["main reset wins", [sample("b", 0, later, 0, limit("5h", 0, 1)), a], "a"],
    ["tie by key", [sample("b", 8), a], "a"],
    ["five minutes", [sample("a", 96.99, first, FRESH_MS), b], "a"],
    ["stale", [sample("a", 2, first, FRESH_MS + 1), b], "b"],
    ["future", [sample("a", 2, first, -1), b], "b"],
    ["exact weekly reset", [sample("a", 0, 0), b], "b"],
    ["short reset passed", [sample("a", 1, first, MINUTE, limit("5h", 30, -1)), b], "b"],
    ["missing week", [{ ...a, figure: { used_pct: null, resets_at: iso(first) } }, b], "b"],
    ["missing reset", [{ ...a, figure: { used_pct: 3, resets_at: null } }, b], "b"],
    ["bad date", [{ ...a, figure: { used_pct: 2, resets_at: "bad" } }, b], "b"],
    ["bad percent", [sample("a", NaN), b], "b"],
    ["wrong providers", [{ ...a, provider: "antigravity" }, { ...a, provider: "claude_code" }, b], "b"],
    ["old observer", [{ ...a, figure: { used_pct: 2, resets_at: iso(first) } }, b], "a"],
  ] as [string, Sample[], string | null][])("%s", (_, rows, choice) => {
    expect(best(rows)).toBe(choice);
  });

  test("prefer a valid collector over a newer machine, regardless of arrival order", () => {
    const collector = { ...sample("a", 97, first, MINUTE), role: "collector" as const };
    for (const rows of [[collector, a, b], [b, a, collector]]) {
      expect(best(rows)).toBe("b");
      expect(rank(rows).find((r) => r.account === "a")?.role).toBe("collector");
    }
    expect(best([a, b, { ...collector, observedAt: now - FRESH_MS - 1 }])).toBe("a");
    expect(best([a, b, { ...collector, figure: { used_pct: 97, resets_at: iso(0) } }])).toBe("a");
    expect(best([a, b, collector, { ...a, role: "collector" }])).toBe("a");
  });
});

test("an unused account without a reset time comes last but still counts", () => {
  const unused = { ...a, account: "c", figure: { used_pct: 0, resets_at: null } };
  expect(rank([unused, b]).map((r) => r.account)).toEqual(["b", "c"]);
  expect(best([unused, sample("b", 98, later)])).toBe("c");
});

test("an unused account's sliding reset time is not a real one", () => {
  const week = 7 * first;
  const reset = (used: number, short: number) => rank([sample("a", used, week - short)])[0]!.resetsAt;
  expect(reset(0, 0)).toBe(Infinity);
  expect(reset(0, 10_000)).toBe(Infinity);
  expect(reset(0, 5 * MINUTE)).toBe(now + week - 5 * MINUTE);
  expect(reset(1, 0)).toBe(now + week);
});

describe("out", () => {
  test.each([
    ["week", [sample("a", 97)], "limit"],
    ["just under", [sample("a", 96.99)], null],
    ["5h", [sample("a", 1, first, 0, limit("5h", 97))], "limit"],
    ["unknown", [sample("a", 1, first, 0, limit("new_window", 100))], "limit"],
    ["projected week", [sample("a", 96), sample("a", 91, first, MINUTE)], "pace"],
    ["projected short window", [sample("a", 10, first, 0, limit("5h", 95)),
      sample("a", 10, first, 2 * MINUTE, limit("5h", 84))], "pace"],
    ["exactly 100", [sample("a", 96), sample("a", 92, first, MINUTE)], null],
    ["reset before crossing", [sample("a", 96, 1000), sample("a", 90, 1000, MINUTE)], null],
    ["old sample", [sample("a", 96), sample("a", 40, first, FRESH_MS + 1)], null],
    ["sample from last week", [sample("a", 96), sample("a", 40, -1, MINUTE)], null],
  ] as [string, Sample[], string | null][])("%s", (_, rows, out) => {
    expect(state(rows)).toBe(out as never);
  });

  test("Claude is projected two minutes ahead, the time to its next reading", () => {
    expect(state([sample("a", 95), sample("a", 91, first, 2 * MINUTE)], "claude_code")).toBeNull();
    expect(state([sample("a", 95), sample("a", 89, first, 2 * MINUTE)], "claude_code")).toBe("pace");
  });

  test("model limits exclude only those models and keep the usual 97%", () => {
    const rows = [sample("a", 20, first, 0, limit("week:opus", 97), limit("week:fast", 95)),
      sample("a", 20, first, MINUTE, limit("week:fast", 89))];
    expect(rankAccounts("codex", now, rows, () => 99)[0]).toMatchObject({ out: null, blockedModels: ["fast", "opus"] });
  });

  test("the planner can move the leave point per account", () => {
    const leave = (account: string) => account === "a" ? 99 : 90;
    const states = (used: number) => rankAccounts("codex", now, [sample("a", used), sample("b", used, later)], leave)
      .map((r) => `${r.account} ${r.out}`);
    expect(states(98)).toEqual(["a null", "b limit"]);
    expect(states(99)).toEqual(["a limit", "b limit"]);
    expect(states(89)).toEqual(["a null", "b null"]);
    const short = (used: number) => rankAccounts("codex", now, [sample("a", 1, first, 0, limit("5h", used))],
      (_, kind) => kind === "5h" ? 80 : 99)[0]!.out;
    expect([short(79), short(80)]).toEqual([null, "limit"]);
  });

  test("paid extra usage is not room", () => {
    const out = sample("a", 100);
    out.figure.extra_usage = { enabled: true, used_cents: 10, limit_cents: 500 };
    expect(state([out])).toBe("limit");
  });
});

test("low takes two fresh readings under 80 in every window", () => {
  const low = (rows: Sample[]) => rank(rows).find((r) => r.account === "a")?.twiceLow;
  const before = sample("a", 79.99, first, MINUTE);
  expect(low([a, before])).toBe(true);
  for (const pair of [[a], [a, a], [a, sample("a", 80, first, MINUTE)], [before, sample("a", 80)],
    [a, sample("a", 1, first, MINUTE, limit("5h", 80))], [a, sample("a", 20, first, FRESH_MS + 1)],
    [a, sample("a", 1, first, MINUTE, limit("week:opus", 80))]]) {
    expect(low(pair)).toBe(false);
  }
});
