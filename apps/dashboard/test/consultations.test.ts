/** A3: consultation card rules on the dashboard side (no DOM needed). */
import { describe, expect, test } from "bun:test";
import type { WallSnapshot } from "@aoc/protocol";
import { createFixtureBundle, fixtureConsultations } from "../src/fixtures/wallFixtures";
import { newChimeIds, rememberConsultations } from "../src/hooks/useNeedsYouChime";
import { tabNeedsYouCount } from "../src/hooks/useTabStatus";
import {
  answerUrl,
  candidateSummary,
  answerBody,
  classifyAnswerResponse,
  consultationKey,
  exchangeUnreachable,
  fmtCountdown,
  liveConsultations,
  visibleConsultations,
} from "../src/lib/consultations";

const NOW = 1_800_000_000_000;

function wall(stale = false): WallSnapshot {
  return createFixtureBundle(stale ? "consult-stale" : "consult", NOW).snapshot;
}

describe("which cards show and count", () => {
  test("expired cards disappear by the board clock", () => {
    expect(visibleConsultations(wall(), NOW)).toHaveLength(2);
    expect(visibleConsultations(wall(), NOW + 60_000)).toHaveLength(1);
    expect(visibleConsultations(null, NOW)).toEqual([]);
  });

  test("stale cards show but do not count as Needs you", () => {
    expect(visibleConsultations(wall(true), NOW)).toHaveLength(2);
    expect(liveConsultations(wall(true), NOW)).toHaveLength(0);
    expect(liveConsultations(wall(false), NOW)).toHaveLength(2);
  });

  test("the unreachable indicator needs a configured, failing Exchange", () => {
    expect(exchangeUnreachable(wall(true))).toBe(true);
    expect(exchangeUnreachable(wall(false))).toBe(false);
    const { exchange: _e, consultations: _c, ...off } = wall(false);
    expect(exchangeUnreachable(off as WallSnapshot)).toBe(false);
    // Before the first poll result: not claimed unreachable.
    expect(exchangeUnreachable({ ...wall(false), exchange: { reachable: false, lastOkAt: null, unreachableSince: null } })).toBe(false);
  });
});

describe("answer responses", () => {
  test.each([
    [200, { ok: true }, "answered"],
    [409, { error: "CONFLICT", message: "a different answer is already stored" }, "conflict"],
    [410, { error: "GONE", message: "expired" }, "gone"],
    [404, { error: "NOT_FOUND" }, "gone"],
    [401, {}, "unauthorized"],
    [503, {}, "error"],
    [502, { message: "Exchange answered HTTP 500" }, "error"],
    [400, { message: "choice must be one of the card's option keys" }, "error"],
  ])("%i -> %s", (status, body, kind) => {
    expect(classifyAnswerResponse(status, body).kind).toBe(kind as never);
  });

  test("a stored deferral reads as deferred", () => {
    expect(classifyAnswerResponse(200, { ok: true, outcome: "deferred" })).toEqual({ kind: "answered", deferred: true });
    expect(classifyAnswerResponse(200, { ok: true, outcome: "answered" })).toEqual({ kind: "answered", deferred: false });
  });

  test("a second answer says when this AOC already answered it", () => {
    const at = new Date(2026, 11, 3, 14, 32).getTime();
    expect(
      classifyAnswerResponse(409, {
        error: "CONFLICT",
        reason: "already_answered",
        message: "Already answered from this AOC",
        closedAt: at,
      }),
    ).toEqual({ kind: "conflict", message: "Already answered from this AOC at 14:32." });
    expect(
      classifyAnswerResponse(409, { reason: "closed", message: "This question already closed in Exchange" }),
    ).toEqual({ kind: "conflict", message: "This question already closed in Exchange." });
  });

  test("a stale revision asks for a review of the updated card", () => {
    expect(
      classifyAnswerResponse(409, { reason: "revision_changed", message: "The question changed; review the updated card" }),
    ).toEqual({ kind: "conflict", message: "The question changed; review the updated card." });
  });

  test("a lost answer is never silent: gone carries a message", () => {
    expect(classifyAnswerResponse(404, {})).toEqual({
      kind: "gone",
      message: "Not sent: this question is no longer open.",
    });
    expect(classifyAnswerResponse(410, { message: "This question is closed in Exchange (expired or cancelled)" })).toEqual({
      kind: "gone",
      message: "Not sent: This question is closed in Exchange (expired or cancelled).",
    });
  });

  test("a conflict says so and that the card refreshed", () => {
    const r = classifyAnswerResponse(409, { message: "revision mismatch" });
    expect(r).toEqual({ kind: "conflict", message: "Not accepted: revision mismatch. Refreshed from Exchange." });
  });

  test("the answer goes to the one fixed route", () => {
    expect(answerUrl("abc-1")).toBe("/api/v1/exchange/consultations/abc-1/answer");
    expect(answerUrl("a/b")).toBe("/api/v1/exchange/consultations/a%2Fb/answer");
  });
});

describe("answer body (spec 02 §5.2)", () => {
  test("a pick, with or without guidance", () => {
    expect(answerBody({ choice: "a", guidance: "", defer: false }, 3)).toEqual({ choice: "a", guidance: null, defer: false, revision: 3 });
    expect(answerBody({ choice: "a", guidance: " keep it read-only ", defer: false }, 3)).toEqual({
      choice: "a",
      guidance: "keep it read-only",
      defer: false,
      revision: 3,
    });
  });

  test("guidance alone", () => {
    expect(answerBody({ choice: null, guidance: "wait for workstation", defer: false }, 1)).toEqual({
      choice: null,
      guidance: "wait for workstation",
      defer: false,
      revision: 1,
    });
  });

  test("defer drops any pick and keeps guidance", () => {
    expect(answerBody({ choice: "a", guidance: "", defer: true }, 1)).toEqual({ choice: null, guidance: null, defer: true, revision: 1 });
    expect(answerBody({ choice: null, guidance: "after lunch", defer: true }, 1)).toEqual({
      choice: null,
      guidance: "after lunch",
      defer: true,
      revision: 1,
    });
  });

  test("nothing to send when all three are empty", () => {
    expect(answerBody({ choice: null, guidance: "   ", defer: false }, 1)).toBeNull();
  });
});

describe("card text", () => {
  test("countdown", () => {
    expect(fmtCountdown(12 * 60_000 + 31_000)).toBe("12:31 left");
    expect(fmtCountdown(48_000)).toBe("0:48 left");
    expect(fmtCountdown(3_900_000)).toBe("1h 05m left");
    expect(fmtCountdown(0)).toBe("expired");
  });

  test("candidate observations", () => {
    const [build1, workstation] = fixtureConsultations(NOW)[0]!.candidates;
    expect(candidateSummary(build1!)).toBe("current revision · CPU 85% · 3 active sessions · busy");
    expect(candidateSummary(workstation!)).toBe("14 commits behind · CPU 4% · 0 active sessions · idle");
    expect(
      candidateSummary({ label: "x", optionKey: null, freshness: null, behindBy: null, revision: null, cpuPct: null, sessionCount: null, activity: null }),
    ).toBe("no observation");
  });
});

describe("chime", () => {
  test("a new consultation chimes once per tab, even across a server restart or an outage", () => {
    const key = consultationKey({ id: "fresh-ask", revision: 1 });
    // First seen: new.
    expect(newChimeIds(new Set(["a:x"]), new Set(["a:x", key]))).toEqual([key]);
    rememberConsultations(new Set([key]));
    // Server restart: new stream, fresh baseline without the card (its first Exchange poll has
    // not landed yet), then the card arrives again: no second chime.
    expect(newChimeIds(new Set(), new Set([key]))).toEqual([]);
    // Outage: the card went stale (dropped from the live set) and came back: no chime.
    expect(newChimeIds(new Set(["a:x"]), new Set(["a:x", key]))).toEqual([]);
    // A new revision (re-ask) is new.
    const next = consultationKey({ id: "fresh-ask", revision: 2 });
    expect(newChimeIds(new Set([key]), new Set([next]))).toEqual([next]);
    // Session attention keeps its old rule: gone and back is new again.
    expect(newChimeIds(new Set(), new Set(["a:x"]))).toEqual(["a:x"]);
  });
});

describe("tab title count", () => {
  test("live machine attention still counts while a consultation is active", () => {
    const base = createFixtureBundle("consult").snapshot!;
    const now = base.serverTime;
    const snap: WallSnapshot = {
      ...base,
      header: { ...base.header, needsYouCount: 0 },
      machineAttention: [
        { ...(base.machineAttention?.[0] ?? ({} as never)), id: "ma-1", freshness: "live" },
      ],
      consultations: fixtureConsultations(now, false),
    };
    expect(tabNeedsYouCount(snap)).toBe(1 + 2);
    expect(tabNeedsYouCount({ ...snap, header: { ...snap.header, needsYouCount: 3 } })).toBe(3 + 1 + 2);
    // Stale consultations don't count; machine attention still does.
    expect(tabNeedsYouCount({ ...snap, consultations: fixtureConsultations(now, true) })).toBe(1);
  });
});

