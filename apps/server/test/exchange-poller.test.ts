/**
 * A2: poll -> in-memory store -> wall snapshot; outage (stale, no false pushes); restart;
 * backoff; and the feature being off when not configured.
 */
import { afterAll, beforeEach, describe, expect, test } from "bun:test";
import type { WallSnapshot } from "@aoc/protocol";
import { normalizeConsultation } from "../src/exchange/client";
import { alertsFrom, selectFresh } from "../src/push/notifier";
import {
  createExchangeService,
  exchangeWallFields,
  type ExchangeService,
  MAX_BACKOFF_MS,
  setExchangeForTests,
} from "../src/exchange/service";
import { emptyWall, type FakeBackplane, loadApp, OWNER_COOKIE, startFakeBackplane, wireConsultation } from "./helpers";

const app = await loadApp();
const fake: FakeBackplane = startFakeBackplane();
let svc: ExchangeService;
let changes = 0;
let clock = 1_800_000_000_000;

afterAll(() => {
  setExchangeForTests(undefined);
  fake.stop();
});

function fresh(): ExchangeService {
  changes = 0;
  const s = createExchangeService(
    { baseUrl: fake.url, token: "tok", pollMs: 5_000 },
    { onChange: () => (changes += 1), now: () => clock },
  );
  setExchangeForTests(s);
  return s;
}

async function wall(): Promise<WallSnapshot> {
  const res = await app.request("/api/v1/wall", { headers: { cookie: OWNER_COOKIE } });
  expect(res.status).toBe(200);
  return (await res.json()) as WallSnapshot;
}

beforeEach(() => {
  clock = Date.now();
  fake.consultations = [wireConsultation()];
  fake.listStatus = 200;
  fake.requests.length = 0;
  svc = fresh();
});

describe("off when not configured", () => {
  test("no service, no wall keys, no requests", async () => {
    setExchangeForTests(null);
    expect(exchangeWallFields(Date.now())).toEqual({});
    const w = await wall();
    expect("consultations" in w).toBe(false);
    expect("exchange" in w).toBe(false);
    expect(JSON.stringify(w)).toBe(JSON.stringify({ ...emptyWall(w.serverTime), seq: w.seq }));
    expect(fake.requests).toHaveLength(0);
  });
});

describe("poll -> snapshot", () => {
  test("a poll puts the card on the wall with explicit status, and signals a change", async () => {
    await svc.poller.pollNow();
    expect(changes).toBe(1);
    const w = await wall();
    expect(w.exchange).toEqual({ reachable: true, lastOkAt: clock, unreachableSince: null });
    expect(w.consultations).toHaveLength(1);
    expect(w.consultations![0]).toMatchObject({
      id: wireConsultation().id,
      question: "Which Windows machine should handle this investigation?",
      recommendation: "a",
      revision: 1,
      stale: false,
    });
  });

  test("an unchanged poll is not a change; a closed card leaves; a re-ask is a new card", async () => {
    await svc.poller.pollNow();
    await svc.poller.pollNow();
    expect(changes).toBe(1);
    fake.consultations = [wireConsultation({ id: "second-ask", revision: 1 })];
    await svc.poller.pollNow();
    expect(changes).toBe(2);
    expect(svc.store.items(clock).map((c) => c.id)).toEqual(["second-ask"]);
  });

  test("an expired card is not shown even before Exchange drops it", async () => {
    fake.consultations = [wireConsultation({ expires_at: new Date(clock + 1_000).toISOString() })];
    await svc.poller.pollNow();
    expect(svc.store.items(clock)).toHaveLength(1);
    expect(svc.store.items(clock + 2_000)).toHaveLength(0);
  });
});

describe("outage", () => {
  test("cards stay, marked stale and unanswerable; the status says unreachable", async () => {
    await svc.poller.pollNow();
    fake.listStatus = 503;
    clock += 5_000;
    await svc.poller.pollNow();
    expect(changes).toBe(2);
    const w = await wall();
    expect(w.exchange).toMatchObject({ reachable: false, unreachableSince: clock });
    expect(w.consultations).toHaveLength(1);
    expect(w.consultations![0]!.stale).toBe(true);
    expect(svc.store.check(wireConsultation().id as string, clock)).toEqual({ ok: false, why: "stale" });

    // Repeated failures are not new changes.
    await svc.poller.pollNow();
    expect(changes).toBe(2);

    // Recovery: live again.
    fake.listStatus = 200;
    await svc.poller.pollNow();
    expect(changes).toBe(3);
    expect(svc.store.items(clock)[0]!.stale).toBe(false);
  });

  test("an AOC started during an outage has no cards and says Exchange is unreachable", async () => {
    fake.listStatus = 503;
    await svc.poller.pollNow();
    const w = await wall();
    expect(w.consultations).toEqual([]);
    expect(w.exchange).toMatchObject({ reachable: false, lastOkAt: null });
  });

  test("a connection refused counts as an outage too", async () => {
    await svc.poller.pollNow();
    const dead = createExchangeService({ baseUrl: "http://127.0.0.1:9", token: "tok", pollMs: 5_000 }, { onChange: () => {} });
    await dead.poller.pollNow();
    expect(dead.store.status().reachable).toBe(false);
  });

  test("backoff doubles from the interval and caps", async () => {
    fake.listStatus = 503;
    const delays: number[] = [];
    for (let i = 0; i < 7; i++) {
      await svc.poller.pollNow();
      delays.push(svc.poller.nextDelayMs());
    }
    expect(delays).toEqual([10_000, 20_000, 40_000, MAX_BACKOFF_MS, MAX_BACKOFF_MS, MAX_BACKOFF_MS, MAX_BACKOFF_MS]);
    fake.listStatus = 200;
    await svc.poller.pollNow();
    expect(svc.poller.nextDelayMs()).toBe(5_000);
  });
});

describe("push", () => {
  const snapWith = (stale: boolean, revision = 1): WallSnapshot => {
    const s = createExchangeService({ baseUrl: "http://unused:1", token: "t", pollMs: 5_000 });
    s.store.applyList([{ ...normalized(), revision }], clock);
    if (stale) s.store.markFailure(clock);
    return { ...emptyWall(clock), consultations: s.store.items(clock), exchange: s.store.status() };
  };
  const normalized = () => normalizeConsultation(wireConsultation())!;

  test("a consultation alert carries the question only", () => {
    const alerts = alertsFrom(snapWith(false));
    expect(alerts).toHaveLength(1);
    expect(alerts[0]).toMatchObject({
      key: `c:${wireConsultation().id}:1`,
      category: "needs_you",
      title: "Needs you · Exchange question",
      body: "Which Windows machine should handle this investigation?",
    });
    expect(JSON.stringify(alerts[0])).not.toContain("Legacy rounding");
    expect(JSON.stringify(alerts[0])).not.toContain("BP-81");
  });

  test("first pass after a restart pushes open consultations (exempt from silent seeding)", () => {
    const signal = { key: "a:x", category: "needs_you" as const, title: "Needs you · x", body: "" };
    const { fresh } = selectFresh(null, [signal, ...alertsFrom(snapWith(false))]);
    expect(fresh.map((a) => a.key)).toEqual([`c:${wireConsultation().id}:1`]);
  });

  test("an outage and recovery never re-push a card already pushed", () => {
    let seen = selectFresh(null, alertsFrom(snapWith(false))).seen;
    const during = selectFresh(seen, alertsFrom(snapWith(true)));
    expect(during.fresh).toHaveLength(0);
    seen = during.seen;
    const after = selectFresh(seen, alertsFrom(snapWith(false)));
    expect(after.fresh).toHaveLength(0);
  });

  test("a stale card is never pushed, even if first seen stale", () => {
    expect(selectFresh(null, alertsFrom(snapWith(true))).fresh).toHaveLength(0);
    expect(selectFresh(new Set(), alertsFrom(snapWith(true))).fresh).toHaveLength(0);
  });

  test("a new revision is a new push", () => {
    const seen = selectFresh(null, alertsFrom(snapWith(false, 1))).seen;
    expect(selectFresh(seen, alertsFrom(snapWith(false, 2))).fresh).toHaveLength(1);
  });
});
