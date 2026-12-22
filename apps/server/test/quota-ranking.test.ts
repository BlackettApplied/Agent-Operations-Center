import { describe, expect, test } from "bun:test";
import type { QuotaLimit } from "@aoc/protocol";
import { FRESH_MS, MINUTE, rankAccounts, type Sample } from "../src/quota/ranking";

const now = Date.parse("2026-12-22T12:00:00Z");
const iso = (offset: number) => new Date(now + offset).toISOString();
const first = 24 * 60 * MINUTE;
const later = 2 * first;
const held = (account: string, age = 30 * MINUTE, switches: number[] = []) =>
  ({ account, since: now - age, switches });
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
const rank = (rows: Sample[], current: ReturnType<typeof held> | null = null) =>
  rankAccounts("codex", now, rows, current);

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
    expect(rank(rows).choice).toBe(choice);
  });

  test("prefer a valid collector over a newer machine, regardless of arrival order", () => {
    const collector = { ...sample("a", 97, first, MINUTE), role: "collector" as const };
    for (const rows of [[collector, a, b], [b, a, collector]]) {
      expect(rank(rows).choice).toBe("b");
      expect(rank(rows).ranking.find((r) => r.account === "a")?.role).toBe("collector");
    }
    expect(rank([a, b, { ...collector, observedAt: now - FRESH_MS - 1 }]).choice).toBe("a");
    expect(rank([a, b, { ...collector, figure: { used_pct: 97, resets_at: iso(0) } }]).choice).toBe("a");
    expect(rank([a, b, collector, { ...a, role: "collector" }]).choice).toBe("a");
  });
});

test("an unused account without a reset time comes last but still counts", () => {
  const unused = { ...a, account: "c", figure: { used_pct: 0, resets_at: null } };
  expect(rank([unused, b]).ranking.map((r) => r.account)).toEqual(["b", "c"]);
  expect(rank([unused, sample("b", 98, later)], held("b", MINUTE)).choice).toBe("c");
});

test("a missed reading is no reason to leave until the account has gone unread for 30 minutes", () => {
  const unread = (age: number) => rank([sample("a", 40, first, age), b], held("a", 60 * MINUTE)).choice;
  expect(unread(12 * MINUTE)).toBe("a");
  expect(unread(30 * MINUTE)).toBe("b");
});

describe("leave", () => {
  test.each([
    ["week", [sample("a", 97)], "limit"],
    ["5h", [sample("a", 1, first, 0, limit("5h", 97))], "limit"],
    ["unknown", [sample("a", 1, first, 0, limit("new_window", 100))], "limit"],
    ["projected week", [sample("a", 96), sample("a", 91, first, MINUTE)], "pace"],
    ["projected short window", [sample("a", 10, first, 0, limit("5h", 95)),
      sample("a", 10, first, 2 * MINUTE, limit("5h", 84))], "pace"],
  ] as [string, Sample[], string][])("%s overrides minimum stay", (_, rows, reason) => {
    expect(rank([...rows, b], held("a", 1))).toMatchObject({ choice: "b", reason });
  });

  test("100 exactly, a reset before crossing, and an old sample are not projected overshoots", () => {
    expect(rank([sample("a", 96), sample("a", 92, first, MINUTE), b]).choice).toBe("a");
    expect(rank([sample("a", 96, 1000), sample("a", 90, 1000, MINUTE), b]).choice).toBe("a");
    expect(rank([sample("a", 96), sample("a", 40, first, FRESH_MS + 1), b]).choice).toBe("a");
    expect(rank([sample("a", 96), sample("a", 40, -1, MINUTE), b]).choice).toBe("a");
  });

  test("Claude is projected two minutes ahead, the time to its next reading", () => {
    const claude = (rows: Sample[]) => rankAccounts("claude_code", now,
      rows.map((s) => ({ ...s, provider: "claude_code" })), held("a", 1)).choice;
    expect(claude([sample("a", 95), sample("a", 91, first, 2 * MINUTE), b])).toBe("a");
    expect(claude([sample("a", 95), sample("a", 89, first, 2 * MINUTE), b])).toBe("b");
  });

  test("model limits and stops exclude only those models, a throttle never forces a move", () => {
    const rows = [sample("a", 20, first, 0, limit("week:opus", 97), limit("week:fast", 95)),
      sample("a", 20, first, MINUTE, limit("week:fast", 89)), b];
    const result = rankAccounts("codex", now, rows, held("a"), [
      { account: "a", kind: "stop", model: "mini" }, { account: "a", kind: "throttle" },
    ]);
    expect(result.choice).toBe("a");
    expect(result.ranking[0].blockedModels).toEqual(["fast", "mini", "opus"]);
    expect(rankAccounts("codex", now, rows, held("a", 1), [{ account: "a", kind: "stop" }]))
      .toMatchObject({ choice: "b", reason: "stop" });
    expect(rankAccounts("codex", now, [b], held("a", 1), [{ account: "a", kind: "stop" }]))
      .toMatchObject({ choice: "b", reason: "stop" });
  });

  test("no room, no readings or only one exhausted account keeps the follower in place", () => {
    const out = sample("a", 100);
    out.figure.extra_usage = { enabled: true, used_cents: 10, limit_cents: 500 };
    for (const rows of [[], [out], [out, sample("b", 98, later)]]) {
      expect(rank(rows, held("a")).choice).toBe("a");
    }
    expect(rank([out, b], held("a")).choice).toBe("b");
  });

  test("the initial selection is separate from the rolling two-switch cap", () => {
    const rows = [sample("a", 100), b];
    expect(rank(rows, held("a", 1, [now - 1, now - 60 * MINUTE + 1])).choice).toBe("a");
    expect(rank(rows, held("a", 1, [now - 1, now - 60 * MINUTE])).choice).toBe("b");
  });
});

describe("return", () => {
  const low = sample("a", 79.99, first, MINUTE);
  test("two distinct fresh readings below 80 and at least 30 minutes", () => {
    const rows = [a, low, b];
    expect(rank(rows, held("b", 30 * MINUTE - 1)).choice).toBe("b");
    expect(rank(rows, held("b")).choice).toBe("a");
    for (const pair of [[a], [a, a], [a, sample("a", 80, first, MINUTE)], [low, sample("a", 80)],
      [a, sample("a", 1, first, MINUTE, limit("5h", 80))], [a, sample("a", 20, first, FRESH_MS + 1)],
      [a, sample("a", 1, first, MINUTE, limit("week:opus", 80))]]) {
      expect(rank([...pair, b], held("b")).choice).toBe("b");
    }
  });

  test("require a fresh post-reset figure, not a moved deadline or elapsed time alone", () => {
    const prior = sample("a", 99, 0, MINUTE);
    const after = sample("a", 82);
    expect(rank([prior, b], held("b")).choice).toBe("b");
    expect(rank([sample("a", 99, 1, MINUTE), after, b], held("b")).choice).toBe("b");
    expect(rank([prior, sample("a", 99, first, MINUTE / 2), after, b], held("b")).choice).toBe("b");
    expect(rank([prior, after, b], held("b", 1)).choice).toBe("b");
    expect(rank([prior, after, b], held("b"))).toMatchObject({ choice: "a", reason: "reset" });
    expect(rank([sample("a", 82, first, MINUTE, limit("5h", 99, 0)),
      sample("a", 82, first, 0, limit("5h", 1)), b], held("b")).choice).toBe("a");
  });

  test("do not churn on ties or let an unconfirmed earlier account hide a confirmed one", () => {
    expect(rank([a, low, sample("b", 40)], held("b")).choice).toBe("b");
    const early = sample("c", 12, first - 1);
    expect(rank([a, early, sample("b", 40)], held("b")).choice).toBe("b");
    expect(rank([a, b, early, low], held("b")).choice).toBe("a");
    expect(rank([a, low], held("b")).choice).toBe("a");
  });
});
