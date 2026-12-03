/**
 * A2: poll -> in-memory store -> wall snapshot; outage (stale, no false pushes); restart;
 * backoff; and the feature being off when not configured.
 */
import { afterAll, beforeEach, describe, expect, test } from "bun:test";
import type { WallSnapshot } from "@aoc/protocol";
import { alertsFrom, type ConsultationPushDeps, createConsultationPusher, payloadFor } from "../src/push/notifier";
import { TOMBSTONE_MS } from "../src/exchange/store";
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
const ID_FIRST = wireConsultation().id as string;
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

describe("push delivery (event-driven from the poller, decoupled from it)", () => {
  type Sub = Parameters<ConsultationPushDeps["sendOne"]>[0];
  type Sent = { endpoint: string; payload: string };
  const sub = (endpoint: string) => ({ endpoint, failures: 0 }) as unknown as Sub;
  let subs: Sub[];
  let sent: Sent[];
  let listFails: boolean;
  /** Per endpoint: what sendOne does. Default: succeed. "slow-vapid": the pre-transport wait
   * (VAPID keys) outlasts the deadline, then the attempt carries on. "bookkeeping-fails": the
   * push service accepts it, then the DB update throws. */
  let behaviour: Map<string, "ok" | "fail" | "hang" | "slow-vapid" | "bookkeeping-fails">;
  let transports: string[];
  let onSend: ((alert: { key: string }) => void) | null;
  const deps = (deadlineMs = 10_000): ConsultationPushDeps => ({
    deadlineMs,
    listSubscriptions: async () => {
      if (listFails) throw new Error("db down");
      return subs;
    },
    // Mirrors send(): pre-transport await, last check, transport, accepted(), bookkeeping.
    sendOne: async (s, alert, hooks) => {
      onSend?.(alert);
      const b = behaviour.get(s.endpoint) ?? "ok";
      if (b === "hang") return new Promise<boolean>(() => {});
      if (b === "slow-vapid") {
        behaviour.delete(s.endpoint); // only the first attempt is slow
        await Bun.sleep(120);
      }
      if (!hooks.proceed()) return false;
      if (b === "fail") return false;
      transports.push(`${s.endpoint} ${alert.key}`);
      sent.push({ endpoint: s.endpoint, payload: payloadFor(alert) });
      hooks.accepted();
      if (b === "bookkeeping-fails") throw new Error("db update failed");
      return true;
    },
  });
  let pusher: ReturnType<typeof createConsultationPusher>;
  const withPush = (deadlineMs?: number) => {
    pusher = createConsultationPusher(deps(deadlineMs));
    const s = createExchangeService(
      { baseUrl: fake.url, token: "tok", pollMs: 5_000 },
      { onChange: () => {}, now: () => clock, push: pusher.offer },
    );
    setExchangeForTests(s);
    return s;
  };
  const poll = async (s: ExchangeService) => {
    await s.poller.pollNow();
    await s.poller.pushSettled();
  };
  const sentKeys = () => sent.map((x) => `${x.endpoint} ${JSON.parse(x.payload).tag}`);
  const ID1 = wireConsultation().id as string;

  beforeEach(() => {
    subs = [sub("https://push.example/a"), sub("https://push.example/b")];
    sent = [];
    listFails = false;
    behaviour = new Map();
    transports = [];
    onSend = null;
  });

  test("the poll that first sees a card pushes it to every subscriber, question only", async () => {
    const s = withPush();
    await poll(s);
    expect(sentKeys()).toEqual([`https://push.example/a c:${ID1}:1`, `https://push.example/b c:${ID1}:1`]);
    expect(JSON.parse(sent[0]!.payload)).toEqual({
      title: "Needs you · Exchange question",
      body: "Which Windows machine should handle this investigation?",
      tag: `c:${ID1}:1`,
      url: "/",
    });
    expect(sent[0]!.payload).not.toContain("Legacy rounding");
    expect(sent[0]!.payload).not.toContain("BP-81");
    await poll(s);
    expect(sent).toHaveLength(2);
  });

  test("many consultations at once: each its own notification, none folded into a summary", async () => {
    const s = withPush();
    fake.consultations = Array.from({ length: 6 }, (_, i) =>
      wireConsultation({ id: `0b6c9a52-6f1e-4c55-9a7e-3d1c2b4a5e6${i}`, question: `Question ${i}?` }),
    );
    await poll(s);
    expect(sent).toHaveLength(12);
    const bodies = sent.filter((x) => x.endpoint.endsWith("/a")).map((x) => JSON.parse(x.payload).body);
    expect(bodies).toEqual(Array.from({ length: 6 }, (_, i) => `Question ${i}?`));
  });

  test("a hung push endpoint delays neither the next poll nor outage detection", async () => {
    behaviour.set("https://push.example/a", "hang");
    const s = withPush(60_000);
    const t0 = performance.now();
    await s.poller.pollNow(); // the push to /a hangs
    fake.consultations = [wireConsultation(), wireConsultation({ id: SECOND, question: "Second?" })];
    await s.poller.pollNow();
    expect(s.store.items(clock).map((c) => c.id).sort()).toEqual([ID1, SECOND].sort());
    fake.listStatus = 503;
    await s.poller.pollNow();
    expect(s.store.status().reachable).toBe(false);
    expect(performance.now() - t0).toBeLessThan(1_000);
    // /b got both cards meanwhile.
    expect(sent.filter((x) => x.endpoint.endsWith("/b"))).toHaveLength(2);
  });

  test("a send past the deadline counts as failed and is retried, to that subscriber only", async () => {
    behaviour.set("https://push.example/a", "hang");
    const s = withPush(50);
    await poll(s);
    expect(sentKeys()).toEqual([`https://push.example/b c:${ID1}:1`]);
    expect([...pusher.deliveredTo(`c:${ID1}:1`)]).toEqual(["https://push.example/b"]);
    behaviour.delete("https://push.example/a");
    await poll(s);
    expect(sentKeys()).toEqual([`https://push.example/b c:${ID1}:1`, `https://push.example/a c:${ID1}:1`]);
  });

  test("an attempt that outlasts its deadline before the transport call never sends late", async () => {
    behaviour.set("https://push.example/a", "slow-vapid");
    subs = [sub("https://push.example/a")];
    const s = withPush(50);
    await poll(s); // the first attempt times out while still waiting for its keys
    await poll(s); // the retry delivers
    await Bun.sleep(150); // the abandoned attempt wakes up and must not send
    expect(transports).toEqual([`https://push.example/a c:${ID1}:1`]);
  });

  test("a card closed while the attempt waited for its keys is not sent", async () => {
    behaviour.set("https://push.example/a", "slow-vapid");
    subs = [sub("https://push.example/a")];
    const s = withPush(10_000);
    await s.poller.pollNow();
    s.store.close(ID1, "answered_here", clock, 1);
    await s.poller.pushSettled();
    expect(transports).toEqual([]);
  });

  test("provider acceptance is recorded before bookkeeping: a DB failure causes no resend", async () => {
    behaviour.set("https://push.example/a", "bookkeeping-fails");
    subs = [sub("https://push.example/a")];
    const s = withPush();
    await poll(s);
    behaviour.delete("https://push.example/a");
    await poll(s);
    await poll(s);
    expect(transports).toEqual([`https://push.example/a c:${ID1}:1`]);
  });

  test("partial fan-out: a failed subscriber is retried, the delivered one is not resent", async () => {
    behaviour.set("https://push.example/b", "fail");
    const s = withPush();
    await poll(s);
    expect(sentKeys()).toEqual([`https://push.example/a c:${ID1}:1`]);
    behaviour.delete("https://push.example/b");
    await poll(s);
    await poll(s);
    expect(sentKeys()).toEqual([`https://push.example/a c:${ID1}:1`, `https://push.example/b c:${ID1}:1`]);
  });

  test("re-checked right before each send: a card closed meanwhile is not pushed", async () => {
    const s = withPush();
    fake.consultations = [wireConsultation(), wireConsultation({ id: SECOND, question: "Second?" })];
    // While the first send is going out, the owner answers the second card.
    onSend = (alert) => {
      if (alert.key === `c:${ID1}:1`) s.store.close(SECOND, "answered_here", clock);
    };
    subs = [sub("https://push.example/a")];
    await poll(s);
    expect(sentKeys()).toEqual([`https://push.example/a c:${ID1}:1`]);
  });

  test("an outage pushes nothing; a card that appeared during it is pushed on recovery", async () => {
    const s = withPush();
    fake.listStatus = 503;
    fake.consultations = [];
    await poll(s);
    expect(sent).toHaveLength(0);
    fake.listStatus = 200;
    fake.consultations = [wireConsultation()];
    await poll(s);
    expect(sent).toHaveLength(2);
  });

  test("a card already pushed is not pushed again after an outage and recovery", async () => {
    const s = withPush();
    await poll(s);
    fake.listStatus = 503;
    await poll(s);
    fake.listStatus = 200;
    await poll(s);
    expect(sent).toHaveLength(2);
  });

  test("an unreadable subscriber list: nothing marked, the next poll retries", async () => {
    const s = withPush();
    listFails = true;
    await poll(s);
    expect(sent).toHaveLength(0);
    listFails = false;
    await poll(s);
    expect(sent).toHaveLength(2);
  });

  test("a new revision pushes again; a restart (new pusher) may repeat once", async () => {
    let s = withPush();
    await poll(s);
    fake.consultations = [wireConsultation({ revision: 2 })];
    await poll(s);
    expect(sent.map((x) => JSON.parse(x.payload).tag)).toContain(`c:${ID1}:2`);
    expect(sent).toHaveLength(4);
    s = withPush();
    await poll(s);
    expect(sent).toHaveLength(6);
  });

  test("a closed card listed again by an older response is never pushed (or shown)", async () => {
    const s = withPush();
    await poll(s);
    s.store.close(ID1, "closed", clock); // e.g. Exchange answered 410
    fake.consultations = [wireConsultation({ revision: 2, id: SECOND }), wireConsultation()];
    await poll(s);
    expect(s.store.items(clock).map((c) => c.id)).toEqual([SECOND]);
    expect(sent.filter((x) => JSON.parse(x.payload).tag === `c:${ID1}:1`)).toHaveLength(2);
  });

  test("no push sink wired: nothing sent", async () => {
    const s = createExchangeService({ baseUrl: fake.url, token: "tok", pollMs: 5_000 }, { onChange: () => {} });
    await s.poller.pollNow();
    await s.poller.pushSettled();
    expect(sent).toHaveLength(0);
  });

  test("the wall-sampling notifier no longer carries consultations", () => {
    const snap = { ...emptyWall(clock), consultations: svc.store.items(clock) };
    expect(alertsFrom(snap).some((a) => a.key.startsWith("c:"))).toBe(false);
  });
});

describe("tombstones suppress stale re-listing", () => {
  test("answered, deferred or closed: an older list cannot bring the card back; a newer revision can", async () => {
    for (const how of ["answered_here", "deferred_here", "closed"] as const) {
      fake.consultations = [wireConsultation()];
      const s = fresh();
      await s.poller.pollNow();
      s.store.close(ID_FIRST, how, clock);
      fake.consultations = [wireConsultation()]; // revision 1, still listed by a lagging response
      await s.poller.pollNow();
      expect(s.store.items(clock)).toHaveLength(0);
      expect(s.store.check(ID_FIRST, clock)).toMatchObject({ ok: false, why: "closed" });
      fake.consultations = [wireConsultation({ revision: 2 })];
      await s.poller.pollNow();
      expect(s.store.items(clock).map((c) => c.revision)).toEqual([2]);
      expect(s.store.check(ID_FIRST, clock).ok).toBe(true);
    }
  });

  test("a late decision response tombstones the submitted revision, not a newer one polling picked up", async () => {
    await svc.poller.pollNow();
    // The owner answered revision 1; before Exchange's response arrives, polling sees revision 2.
    fake.consultations = [wireConsultation({ revision: 2 })];
    await svc.poller.pollNow();
    svc.store.close(ID_FIRST, "answered_here", clock, 1);
    expect(svc.store.items(clock).map((c) => c.revision)).toEqual([2]);
    expect(svc.store.check(ID_FIRST, clock).ok).toBe(true);
    expect(svc.store.stillOpen(ID_FIRST, 2, clock)).toBe(true);
    // Revision 1 stays closed: a lagging list cannot bring it back.
    fake.consultations = [wireConsultation({ revision: 1 })];
    await svc.poller.pollNow();
    expect(svc.store.items(clock)).toHaveLength(0);
  });

  test("a card that left the list and comes back at the same revision stays suppressed", async () => {
    await svc.poller.pollNow();
    fake.consultations = [];
    await svc.poller.pollNow();
    fake.consultations = [wireConsultation()];
    await svc.poller.pollNow();
    expect(svc.store.items(clock)).toHaveLength(0);
  });

  test("the tombstone expires after its lifetime", async () => {
    await svc.poller.pollNow();
    svc.store.close(ID_FIRST, "closed", clock);
    clock += TOMBSTONE_MS + 1;
    fake.consultations = [wireConsultation({ expires_at: new Date(clock + 60_000).toISOString() })];
    await svc.poller.pollNow();
    expect(svc.store.items(clock)).toHaveLength(1);
  });
});
