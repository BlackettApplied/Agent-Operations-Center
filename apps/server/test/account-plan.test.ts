import { expect, test } from "bun:test";
import type { AccountStatus, AccountSwitch } from "@aoc/protocol";
import { db } from "../src/db";
import { accountPlan, cleanStatus, switchLine, warnings } from "../src/quota/accounts";
import { FRESH_MS, MINUTE, rankAccounts, type Sample } from "../src/quota/ranking";

const now = new Date("2026-12-22T18:00:00Z");
const time = now.getTime();
const a = "a".repeat(16), b = "b".repeat(16), c = "c".repeat(16);
const status: AccountStatus = {
  automation: "on", last_switch: null, deferred: null,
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
  expect(warnings(status, plan, now)).toEqual({ missing: [c], expiring: [a] });
  expect(await accountPlan(db, new Date(time + FRESH_MS + 1), "machine", true, status, rank)).toBeUndefined();
});

test("old observers, collectors, paused machines and disabled quota receive no plan", async () => {
  const fail = async (): Promise<never> => { throw new Error("unexpected ranking"); };
  expect(await accountPlan(db, now, "machine", true, undefined, fail)).toBeUndefined();
  expect(await accountPlan(db, now, "collector", true, status, fail)).toBeUndefined();
  expect(await accountPlan(db, now, "machine", false, status, fail)).toBeUndefined();
  for (const automation of ["off", "paused_by_hand"] as const) {
    expect(await accountPlan(db, now, "machine", true, { ...status, automation }, fail)).toBeUndefined();
  }
});

test("only opaque status survives and repeated switch notifications produce one short line", () => {
  const move: AccountSwitch = { provider: "claude_code", from: b, to: c, reason: "limit", at: now.toISOString() };
  const raw = { ...status, last_switch: { ...move, label: "omit" }, held: [{ ...status.held[0], token: "omit" }] };
  expect(cleanStatus(raw)).toEqual({ ...status, last_switch: move });
  expect(cleanStatus({ ...raw, last_switch: { ...move, to: "x@example.test" } })).toBeUndefined();
  expect(switchLine("test-machine", move)).toBe(`[accounts] ${move.at} test-mac claude_code bbbbbb -> cccccc (limit)`);
  expect(switchLine("test-machine", move, move.at)).toBeUndefined();
});
