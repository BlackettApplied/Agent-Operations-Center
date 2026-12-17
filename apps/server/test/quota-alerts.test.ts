import { describe, expect, test } from "bun:test";
import type { AccountQuota } from "@aoc/protocol";
import { quotaOutAlerts } from "../src/push/notifier";

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const NOW = Date.parse("2026-12-07T12:00:00Z");

function quota(overrides: Partial<AccountQuota> = {}): AccountQuota {
  return {
    provider: "claude_code",
    account: "aaaa1111",
    pool: null,
    label: "alice@example.com",
    plan: "max",
    usedPct: 50,
    resetsAt: NOW + 2 * DAY + 4 * HOUR,
    observedAt: NOW - 60_000,
    source: "live",
    machineIds: [],
    collectorId: null,
    collectorSince: null,
    collectedAt: null,
    loginExpiresAt: null,
    signedOut: false,
    ...overrides,
  };
}

describe("quotaOutAlerts", () => {
  test("seeding pass records already-out pools silently and emits no alerts", () => {
    const seeded = quotaOutAlerts([quota({ usedPct: 100 })], NOW, null);
    expect(seeded.alerts).toEqual([]);
    expect([...seeded.out.keys()]).toEqual(["claude_code:aaaa1111:"]);

    // Staying out on the next pass still does not alert.
    const next = quotaOutAlerts([quota({ usedPct: 100 })], NOW + 5_000, seeded.out);
    expect(next.alerts).toEqual([]);
  });

  test("becoming out alerts once and staying out does not re-alert", () => {
    const s0 = quotaOutAlerts([quota({ usedPct: 90 })], NOW, null);
    expect(s0.alerts).toEqual([]);

    const t1 = NOW + 5_000;
    const s1 = quotaOutAlerts([quota({ usedPct: 100, resetsAt: t1 + 2 * DAY + 4 * HOUR })], t1, s0.out);
    expect(s1.alerts).toEqual([
      {
        key: `q:claude_code:aaaa1111::${t1}`,
        category: "quota",
        title: "Quota out · alice@example.com",
        body: "Claude Code weekly quota used up · resets in 2d 4h",
      },
    ]);

    const s2 = quotaOutAlerts([quota({ usedPct: 100, resetsAt: t1 + 2 * DAY + 4 * HOUR })], t1 + 5_000, s1.out);
    expect(s2.alerts).toEqual([]);
  });

  test("100 -> 99 -> 100 flap does not re-alert, while dropping to <= 95 re-arms", () => {
    const s0 = quotaOutAlerts([quota({ usedPct: 100 })], NOW, null);

    // Flap down to 99 and back to 100: stays latched, no second alert.
    const s1 = quotaOutAlerts([quota({ usedPct: 99 })], NOW + 5_000, s0.out);
    expect(s1.alerts).toEqual([]);
    expect(s1.out.has("claude_code:aaaa1111:")).toBe(true);

    const s2 = quotaOutAlerts([quota({ usedPct: 100 })], NOW + 10_000, s1.out);
    expect(s2.alerts).toEqual([]);

    // Drop to 95 re-arms; hitting 100 again alerts with a new timestamped key.
    const s3 = quotaOutAlerts([quota({ usedPct: 95 })], NOW + 15_000, s2.out);
    expect(s3.alerts).toEqual([]);
    expect(s3.out.has("claude_code:aaaa1111:")).toBe(false);

    const t4 = NOW + 20_000;
    const s4 = quotaOutAlerts([quota({ usedPct: 100 })], t4, s3.out);
    expect(s4.alerts).toHaveLength(1);
    expect(s4.alerts[0]!.key).toBe(`q:claude_code:aaaa1111::${t4}`);
  });

  test("week over (resetsAt <= now) re-arms and stale over-week 100% does not alert", () => {
    const reset = NOW + HOUR;
    const s0 = quotaOutAlerts([quota({ usedPct: 100, resetsAt: reset })], NOW, null);

    // At reset time, stale 100% reading from the ended week does not alert and re-arms.
    const s1 = quotaOutAlerts([quota({ usedPct: 100, resetsAt: reset })], reset, s0.out);
    expect(s1.alerts).toEqual([]);
    expect(s1.out.size).toBe(0);

    // Still stale after reset: still silent.
    const s2 = quotaOutAlerts([quota({ usedPct: 100, resetsAt: reset })], reset + 60_000, s1.out);
    expect(s2.alerts).toEqual([]);

    // Next week's reading hits 100% with future resetsAt: alerts again.
    const t3 = reset + 2 * HOUR;
    const s3 = quotaOutAlerts([quota({ usedPct: 100, resetsAt: t3 + 6 * DAY })], t3, s2.out);
    expect(s3.alerts).toHaveLength(1);
    expect(s3.alerts[0]!.body).toBe("Claude Code weekly quota used up · resets in 6d");
  });

  test("leaving snapshot.quotas re-arms and observedAt null does not alert", () => {
    const s0 = quotaOutAlerts([quota({ usedPct: 100 })], NOW, null);
    const s1 = quotaOutAlerts([], NOW + 5_000, s0.out);
    expect(s1.out.size).toBe(0);

    // Missing observedAt cannot trigger an alert.
    const s2 = quotaOutAlerts([quota({ usedPct: 100, observedAt: null })], NOW + 10_000, s1.out);
    expect(s2.alerts).toEqual([]);

    // Returning with observedAt alerts again.
    const s3 = quotaOutAlerts([quota({ usedPct: 100 })], NOW + 15_000, s2.out);
    expect(s3.alerts).toHaveLength(1);
  });

  test("includes pool label in title and falls back when account label is null", () => {
    const empty = new Map<string, number | null>();
    const res = quotaOutAlerts(
      [
        quota({
          provider: "antigravity",
          account: "bbbb2222",
          pool: "gemini",
          label: "bob@example.com",
          usedPct: 100,
          resetsAt: NOW + 3 * HOUR + 25 * 60_000,
        }),
        quota({
          provider: "codex",
          account: "cccc3333",
          pool: null,
          label: null,
          usedPct: 100,
          resetsAt: NOW + 40 * 60_000,
        }),
      ],
      NOW,
      empty,
    );

    expect(res.alerts).toEqual([
      {
        key: `q:antigravity:bbbb2222:gemini:${NOW}`,
        category: "quota",
        title: "Quota out · bob@example.com (Gemini)",
        body: "Antigravity weekly quota used up · resets in 3h 25m",
      },
      {
        key: `q:codex:cccc3333::${NOW}`,
        category: "quota",
        title: "Quota out · Codex account",
        body: "Codex weekly quota used up · resets in 40m",
      },
    ]);
  });

  test("omits the resets part when resetsAt is null", () => {
    const res = quotaOutAlerts([quota({ usedPct: 100, resetsAt: null })], NOW, new Map());
    expect(res.alerts).toEqual([
      {
        key: `q:claude_code:aaaa1111::${NOW}`,
        category: "quota",
        title: "Quota out · alice@example.com",
        body: "Claude Code weekly quota used up",
      },
    ]);
  });

  test("a week that ends between passes re-arms even when the new week's first reading is high", () => {
    const reset = NOW + HOUR;
    const s0 = quotaOutAlerts([quota({ usedPct: 100, resetsAt: reset })], NOW, null);
    expect(s0.out.has("claude_code:aaaa1111:")).toBe(true);

    // The next reading already belongs to the new week, at 99%: no alert, latch cleared.
    const t1 = reset + 5_000;
    const s1 = quotaOutAlerts([quota({ usedPct: 99, resetsAt: t1 + 7 * DAY })], t1, s0.out);
    expect(s1.alerts).toEqual([]);
    expect(s1.out.has("claude_code:aaaa1111:")).toBe(false);

    // Running out in the new week alerts.
    const s2 = quotaOutAlerts([quota({ usedPct: 100, resetsAt: t1 + 7 * DAY })], t1 + 5_000, s1.out);
    expect(s2.alerts).toHaveLength(1);
  });
});
