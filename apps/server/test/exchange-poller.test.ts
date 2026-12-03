/**
 * A2: poll -> in-memory store -> wall snapshot; outage (stale, no false pushes); restart;
 * backoff; and the feature being off when not configured.
 */
import { afterAll, beforeEach, describe, expect, test } from "bun:test";
import type { WallSnapshot } from "@aoc/protocol";
import { alertsFrom, type ConsultationPushDeps, payloadFor, pushConsultations } from "../src/push/notifier";
import {
  createExchangeService,
  exchangeWallFields,
  type ExchangeService,
  MAX_BACKOFF_MS,
  setExchangeForTests,
} from "../src/exchange/service";
import { emptyWall, type FakeBackplane, loadApp, OWNER_COOKIE, startFakeBackplane, wireConsultation } from "./helpers";

const app = await loadApp();
const SECOND = "5d2f0a17-91c3-4b8e-a0e4-6c7b8d9e0f12";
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
    fake.consultations = [wireConsultation({ id: SECOND, revision: 1 })];
    await svc.poller.pollNow();
    expect(changes).toBe(2);
    expect(svc.store.items(clock).map((c) => c.id)).toEqual([SECOND]);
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

describe("push delivery (event-driven from the poller)", () => {
  type Sent = { endpoint: string; payload: string };
  const subs = [
    { endpoint: "https://push.example/a", failures: 0 },
    { endpoint: "https://push.example/b", failures: 0 },
  ] as unknown as Parameters<ConsultationPushDeps["sendOne"]>[0][];
  let sent: Sent[];
  let listFails: boolean;
  const deps: ConsultationPushDeps = {
    listSubscriptions: async () => {
      if (listFails) throw new Error("db down");
      return subs;
    },
    sendOne: async (sub, alert) => {
      sent.push({ endpoint: sub.endpoint, payload: payloadFor(alert) });
      return true;
    },
  };
  const withPush = () => {
    const s = createExchangeService(
      { baseUrl: fake.url, token: "tok", pollMs: 5_000 },
      { onChange: () => {}, now: () => clock, push: (cards) => pushConsultations(cards, deps) },
    );
    setExchangeForTests(s);
    return s;
  };
  const sentKeys = () => sent.map((x) => `${x.endpoint} ${JSON.parse(x.payload).tag}`);

  beforeEach(() => {
    sent = [];
    listFails = false;
  });

  test("the poll that first sees a card pushes it to every subscriber at once, question only", async () => {
    const s = withPush();
    await s.poller.pollNow();
    const id = wireConsultation().id as string;
    expect(sentKeys()).toEqual([`https://push.example/a c:${id}:1`, `https://push.example/b c:${id}:1`]);
    const payload = JSON.parse(sent[0]!.payload);
    expect(payload).toEqual({
      title: "Needs you · Exchange question",
      body: "Which Windows machine should handle this investigation?",
      tag: `c:${id}:1`,
      url: "/",
    });
    expect(sent[0]!.payload).not.toContain("Legacy rounding");
    expect(sent[0]!.payload).not.toContain("BP-81");

    // The next poll does not push it again.
    await s.poller.pollNow();
    expect(sent).toHaveLength(2);
  });

  test("a card that opens and is answered before any wall pass is still pushed", async () => {
    const s = withPush();
    await s.poller.pollNow();
    expect(sent).toHaveLength(2);
    s.store.close(wireConsultation().id as string, "answered_here", clock);
    expect(s.store.items(clock)).toHaveLength(0);
  });

  test("many consultations at once: each its own notification, none folded into a summary", async () => {
    const s = withPush();
    fake.consultations = Array.from({ length: 6 }, (_, i) =>
      wireConsultation({ id: `0b6c9a52-6f1e-4c55-9a7e-3d1c2b4a5e6${i}`, question: `Question ${i}?` }),
    );
    await s.poller.pollNow();
    expect(sent).toHaveLength(12);
    const bodies = sent.filter((x) => x.endpoint.endsWith("/a")).map((x) => JSON.parse(x.payload).body);
    expect(bodies).toEqual(Array.from({ length: 6 }, (_, i) => `Question ${i}?`));
  });

  test("an outage pushes nothing; a card that appeared during it is pushed on recovery", async () => {
    const s = withPush();
    fake.listStatus = 503;
    fake.consultations = [];
    await s.poller.pollNow();
    expect(sent).toHaveLength(0);
    fake.listStatus = 200;
    fake.consultations = [wireConsultation()];
    await s.poller.pollNow();
    expect(sent).toHaveLength(2);
  });

  test("a card already pushed is not pushed again after an outage and recovery", async () => {
    const s = withPush();
    await s.poller.pollNow();
    fake.listStatus = 503;
    await s.poller.pollNow();
    fake.listStatus = 200;
    await s.poller.pollNow();
    expect(sent).toHaveLength(2);
  });

  test("a card is not marked pushed when delivery could not be attempted; the next poll retries", async () => {
    const s = withPush();
    listFails = true;
    await s.poller.pollNow();
    expect(sent).toHaveLength(0);
    listFails = false;
    await s.poller.pollNow();
    expect(sent).toHaveLength(2);
  });

  test("a new revision pushes again; a restart (new service) may repeat once", async () => {
    let s = withPush();
    await s.poller.pollNow();
    fake.consultations = [wireConsultation({ revision: 2 })];
    await s.poller.pollNow();
    expect(sent.map((x) => JSON.parse(x.payload).tag)).toContain(`c:${wireConsultation().id}:2`);
    expect(sent).toHaveLength(4);
    s = withPush();
    await s.poller.pollNow();
    expect(sent).toHaveLength(6);
  });

  test("no push sink wired: nothing is marked, nothing sent", async () => {
    const s = createExchangeService({ baseUrl: fake.url, token: "tok", pollMs: 5_000 }, { onChange: () => {} });
    await s.poller.pollNow();
    expect(sent).toHaveLength(0);
  });

  test("the wall-sampling notifier no longer carries consultations", () => {
    const snap = { ...emptyWall(clock), consultations: svc.store.items(clock) };
    expect(alertsFrom(snap).some((a) => a.key.startsWith("c:"))).toBe(false);
  });
});
