/**
 * The consult credential's output boundary (fix pass 1): a sentinel credential that Exchange
 * echoes back, in a consultation's text and in error bodies, must reach none of: the browser's
 * JSON responses, the SSE stream, push payloads, or the server's logs.
 */
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { createExchangeService, type ExchangeService, setExchangeForTests } from "../src/exchange/service";
import { MAX_JSON_DEPTH } from "../src/exchange/client";
import { type ConsultationPushDeps, createConsultationPusher, payloadFor } from "../src/push/notifier";
import { type FakeBackplane, loadApp, OWNER_COOKIE, startFakeBackplane, wireConsultation } from "./helpers";

const SECRET = "SENTINEL-consult-credential-7f3a9c1e5b2d4086";
const app = await loadApp();
let fake: FakeBackplane;
let svc: ExchangeService;
const ID = wireConsultation().id as string;
const ANSWER = `/api/v1/exchange/consultations/${ID}/answer`;

const logs: string[] = [];
const pushed: string[] = [];
const originals = { log: console.log, warn: console.warn, error: console.error, info: console.info };

const deps: ConsultationPushDeps = {
  listSubscriptions: async () =>
    [{ endpoint: "https://push.example/a", failures: 0 }] as unknown as Awaited<
      ReturnType<ConsultationPushDeps["listSubscriptions"]>
    >,
  sendOne: async (_sub, alert, hooks) => {
    if (!hooks.proceed()) return false;
    pushed.push(payloadFor(alert));
    hooks.accepted();
    return true;
  },
};

/** A card whose every display field echoes the credential. */
const leakyCard = () =>
  wireConsultation({
    display_id: `BP-${SECRET}`,
    question: `Which machine? (debug: Authorization: Bearer ${SECRET})`,
    reason: `token=${SECRET}`,
    options: [
      { key: "a", label: `build1 ${SECRET}`, summary: `summary ${SECRET}` },
      { key: "b", label: "workstation", summary: "Idle" },
    ],
    recommendation_reason: `because ${SECRET}`,
    request: { id: "r1", title: `title ${SECRET}`, status: "waiting", origin: `origin ${SECRET}` },
    candidates: [{ device_name: `cand ${SECRET}`, freshness: SECRET, observation: { activity: SECRET } }],
  });

beforeAll(async () => {
  for (const k of ["log", "warn", "error", "info"] as const) {
    console[k] = (...args: unknown[]) => {
      logs.push(args.map((a) => (a instanceof Error ? `${a.name} ${a.message} ${a.stack}` : String(a))).join(" "));
    };
  }
  fake = startFakeBackplane();
  fake.consultations = [leakyCard()];
  svc = createExchangeService(
    { baseUrl: fake.url, token: SECRET, pollMs: 60_000 },
    { onChange: () => {}, push: createConsultationPusher(deps).offer },
  );
  setExchangeForTests(svc);
  await svc.poller.pollNow();
  await svc.poller.pushSettled();
});

afterAll(() => {
  Object.assign(console, originals);
  setExchangeForTests(undefined);
  fake.stop();
});

describe("a sentinel credential echoed by Exchange", () => {
  test("is redacted from the wall JSON, and the card is still shown", async () => {
    const res = await app.request("/api/v1/wall", { headers: { cookie: OWNER_COOKIE } });
    const text = await res.text();
    expect(text).not.toContain(SECRET);
    expect(text).toContain("[redacted]");
    expect(JSON.parse(text).consultations).toHaveLength(1);
  });

  test("is not in the SSE stream", async () => {
    const ctrl = new AbortController();
    const res = await app.request("/api/v1/stream", { headers: { cookie: OWNER_COOKIE }, signal: ctrl.signal });
    const reader = res.body!.getReader();
    let text = "";
    while (!text.includes("consultations")) {
      const { value, done } = await reader.read();
      if (done) break;
      text += new TextDecoder().decode(value);
    }
    ctrl.abort();
    await reader.cancel().catch(() => {});
    expect(text).toContain("event: snapshot");
    expect(text).toContain("[redacted]");
    expect(text).not.toContain(SECRET);
  });

  test("is not in push payloads", () => {
    expect(pushed.length).toBeGreaterThan(0);
    for (const p of pushed) expect(p).not.toContain(SECRET);
    expect(JSON.parse(pushed[0]!).body).toContain("[redacted]");
  });

  test.each([400, 401, 404, 409, 410, 422, 500, 503])(
    "is not in the answer route's response when Exchange's %i error body echoes it",
    async (status) => {
      fake.decision = () => ({ status, body: { error: `bad credential ${SECRET}`, message: SECRET, detail: SECRET } });
      fake.consultations = [leakyCard()];
      // A fresh view of the card each time (a 200/410 would close it).
      await svc.poller.pollNow();
      const res = await app.request(ANSWER, {
        method: "POST",
        headers: { cookie: OWNER_COOKIE, "content-type": "application/json" },
        body: JSON.stringify({ choice: "b", revision: 1 }),
      });
      const text = await res.text();
      expect(text).not.toContain(SECRET);
      expect(text).not.toContain("bad credential");
    },
  );

  test("in a nested, over-depth or __proto__/inherited position, it reaches no output", async () => {
    let deep: Record<string, unknown> = { question: SECRET, title: SECRET };
    for (let i = 0; i < MAX_JSON_DEPTH + 2; i++) deep = { observation: deep, machine: deep };
    const base = wireConsultation({ id: "5d2f0a17-91c3-4b8e-a0e4-6c7b8d9e0f12", reason: undefined, question: "Own question?" });
    const card = {
      ...base,
      candidates: [{ device_name: "build1", observation: deep, extra: { a: { b: { c: SECRET } } } }],
      request: { title: "T", status: "waiting", nested: { deeper: { deepest: SECRET } } },
    };
    const json = JSON.stringify(card).slice(1);
    // Own keys named __proto__/constructor (JSON.parse creates them), carrying fields the card
    // lacks, plus a second card that only has a smuggled question.
    const smuggledOnly = JSON.stringify(wireConsultation({ id: "6e3a1b28-02d4-4c9f-b1f5-7d8c9e0a1b23", question: undefined })).slice(1);
    fake.rawList =
      `{"consultations":[` +
      `{"__proto__":{"reason":"R ${SECRET}","recommendation_reason":"${SECRET}"},"constructor":{"prototype":{"reason":"${SECRET}"}},${json},` +
      `{"__proto__":{"question":"Q ${SECRET}"},${smuggledOnly}` +
      `],"__proto__":{"consultations":[{"question":"${SECRET}"}]}}`;
    pushed.length = 0;
    const fresh = createExchangeService(
      { baseUrl: fake.url, token: "a-different-token-so-redaction-is-not-what-saves-us", pollMs: 60_000 },
      { onChange: () => {}, push: createConsultationPusher(deps).offer },
    );
    setExchangeForTests(fresh);
    try {
      await fresh.poller.pollNow();
      await fresh.poller.pushSettled();
      const items = fresh.store.items(Date.now());
      expect(items.map((c) => c.question)).toEqual(["Own question?"]);
      expect(items[0]!.reason).toBeNull();

      const wall = await (await app.request("/api/v1/wall", { headers: { cookie: OWNER_COOKIE } })).text();
      expect(wall).not.toContain(SECRET);
      expect(wall).toContain("Own question?");

      const ctrl = new AbortController();
      const res = await app.request("/api/v1/stream", { headers: { cookie: OWNER_COOKIE }, signal: ctrl.signal });
      const reader = res.body!.getReader();
      let sse = "";
      while (!sse.includes("consultations")) {
        const { value, done } = await reader.read();
        if (done) break;
        sse += new TextDecoder().decode(value);
      }
      ctrl.abort();
      await reader.cancel().catch(() => {});
      expect(sse).toContain("Own question?");
      expect(sse).not.toContain(SECRET);

      expect(pushed.length).toBeGreaterThan(0);
      for (const p of pushed) expect(p).not.toContain(SECRET);
      expect(({} as { reason?: unknown }).reason).toBeUndefined(); // no prototype pollution
    } finally {
      fake.rawList = null;
      setExchangeForTests(svc);
    }
  });

  test("is not in the logs, including failed polls whose error bodies echo it", async () => {
    for (const status of [401, 403, 500, 502]) {
      fake.listStatus = status;
      svc.poller.failures = 0; // log every failure in this test
      await svc.poller.pollNow();
    }
    fake.listStatus = 200;
    expect(logs.length).toBeGreaterThan(0);
    for (const line of logs) expect(line).not.toContain(SECRET);
  });
});
