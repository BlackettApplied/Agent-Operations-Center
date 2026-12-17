import { describe, expect, test } from "bun:test";
import { cleanReadings } from "../src/quota/store";

describe("cleanReadings pools", () => {
  const reading = (provider: string, pool: string | null) => ({
    provider,
    account: "aaaa1111bbbb2222",
    pool,
    used_pct: 40,
    resets_at: "2026-12-13T03:12:27Z",
    observed_at: "2026-12-06T12:00:00Z",
    source: "live",
  });

  test("accepts 64 readings, bounds the input and normalizes login health", () => {
    const login = "2026-12-06T12:00:00.000Z";
    const got = cleanReadings(Array.from({ length: 65 }, (_, i) => ({
      ...reading("codex", null), account: i.toString(16),
      login_expires_at: i === 0 ? login : "invalid", signed_out: i === 0 ? true : "false",
    })), new Date(login));
    expect(got).toHaveLength(64);
    expect(got[0]).toMatchObject({ signed_out: true, login_expires_at: login });
    expect(got[63]).toMatchObject({ account: "3f", signed_out: false, login_expires_at: null });
  });

  test("Antigravity's Claude + GPT pool is not kept; its Gemini pool and unpooled accounts are", () => {
    const now = new Date("2026-12-06T12:05:00Z");
    const got = cleanReadings(
      [reading("antigravity", "gemini"), reading("antigravity", "3p"), reading("claude_code", null)],
      now,
    );
    expect(got.map((r) => `${r.provider}:${r.pool ?? ""}`)).toEqual(["antigravity:gemini", "claude_code:"]);
  });
});
