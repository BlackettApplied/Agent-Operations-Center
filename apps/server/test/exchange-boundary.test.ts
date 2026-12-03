/**
 * A0: the charter boundary. Exactly one write path reaches Backplane Exchange
 * (`POST /api/v1/exchange/consultations/:id/answer`, owner session), it forwards to exactly one
 * fixed Exchange endpoint, and nothing else in the AOC is a proxy to Exchange.
 */
import { afterAll, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import { createExchangeService, type ExchangeService, setExchangeForTests } from "../src/exchange/service";
import { type FakeBackplane, loadApp, OWNER_COOKIE, startFakeBackplane, wireConsultation } from "./helpers";

const app = await loadApp();
let fake: FakeBackplane;
let svc: ExchangeService;
const CONSULT_TOKEN = "consult-token-for-tests-0123456789";
const ID = wireConsultation().id as string;
const ANSWER = `/api/v1/exchange/consultations/${ID}/answer`;

function req(method: string, path: string, init: { body?: string; cookie?: boolean; headers?: Record<string, string> } = {}) {
  const headers: Record<string, string> = { ...(init.headers ?? {}) };
  if (init.cookie !== false) headers.cookie = OWNER_COOKIE;
  if (init.body !== undefined && !headers["content-type"]) headers["content-type"] = "application/json";
  return app.request(path, { method, headers, body: init.body });
}

const answerBody = (over: Record<string, unknown> = {}) =>
  JSON.stringify({ choice: "a", guidance: "Use build1; keep it read-only.", revision: 1, ...over });

/** Everything the fake Backplane received other than consultation list polls. */
const nonPollRequests = () =>
  fake.requests.filter((r) => !(r.method === "GET" && r.path === "/v1/exchange/consultations"));

beforeAll(() => {
  fake = startFakeBackplane();
});

afterAll(() => {
  setExchangeForTests(undefined);
  fake.stop();
});

beforeEach(async () => {
  fake.requests.length = 0;
  fake.consultations = [wireConsultation()];
  fake.listStatus = 200;
  fake.decision = () => ({ status: 200, body: { state: "answered" } });
  svc = createExchangeService(
    { baseUrl: fake.url, token: CONSULT_TOKEN, pollMs: 60_000 },
    { onChange: () => {} },
  );
  setExchangeForTests(svc);
  await svc.poller.pollNow();
  fake.requests.length = 0;
});

describe("the one answer route", () => {
  test("forwards to the fixed decision endpoint with the consult credential, and keeps nothing", async () => {
    const res = await req("POST", ANSWER, { body: answerBody() });
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ ok: true, outcome: "answered" });

    const posts = nonPollRequests();
    expect(posts).toHaveLength(1);
    expect(posts[0]!.method).toBe("POST");
    expect(posts[0]!.path).toBe(`/v1/exchange/consultations/${ID}/decision`);
    expect(posts[0]!.search).toBe("");
    expect(posts[0]!.authorization).toBe(`Bearer ${CONSULT_TOKEN}`);
    // The spec 02 §5.2 decision body, all four fields.
    expect(JSON.parse(posts[0]!.body)).toEqual({
      expected_revision: 1,
      choice: "a",
      guidance: "Use build1; keep it read-only.",
      defer: false,
    });
    // The answered card leaves the wall at once and the server re-polls.
    expect(svc.store.items(Date.now())).toHaveLength(0);
    await Bun.sleep(50);
    expect(fake.requests.filter((r) => r.method === "GET")).toHaveLength(1);
  });

  test("guidance is optional; blank guidance is sent as null", async () => {
    const res = await req("POST", ANSWER, { body: JSON.stringify({ choice: "b", guidance: "   ", revision: 1 }) });
    expect(res.status).toBe(200);
    expect(JSON.parse(nonPollRequests()[0]!.body)).toEqual({
      expected_revision: 1,
      choice: "b",
      guidance: null,
      defer: false,
    });
  });

  test("guidance may stand alone (no option picked)", async () => {
    const res = await req("POST", ANSWER, {
      body: JSON.stringify({ guidance: "Neither: wait for the workstation pull to finish.", revision: 1 }),
    });
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ ok: true, outcome: "answered" });
    expect(JSON.parse(nonPollRequests()[0]!.body)).toEqual({
      expected_revision: 1,
      choice: null,
      guidance: "Neither: wait for the workstation pull to finish.",
      defer: false,
    });
  });

  test("defer, with or without guidance, forwards defer: true and no choice", async () => {
    let res = await req("POST", ANSWER, { body: JSON.stringify({ defer: true, revision: 1 }) });
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ ok: true, outcome: "deferred" });
    expect(JSON.parse(nonPollRequests()[0]!.body)).toEqual({
      expected_revision: 1,
      choice: null,
      guidance: null,
      defer: true,
    });

    // A fresh AOC (no tombstone) for the second shape.
    svc = createExchangeService({ baseUrl: fake.url, token: CONSULT_TOKEN, pollMs: 60_000 }, { onChange: () => {} });
    setExchangeForTests(svc);
    await svc.poller.pollNow();
    fake.requests.length = 0;
    res = await req("POST", ANSWER, { body: JSON.stringify({ defer: true, choice: null, guidance: "Ask me after lunch", revision: 1 }) });
    expect(res.status).toBe(200);
    expect(JSON.parse(nonPollRequests()[0]!.body)).toEqual({
      expected_revision: 1,
      choice: null,
      guidance: "Ask me after lunch",
      defer: true,
    });
  });

  test("needs the owner session", async () => {
    const res = await req("POST", ANSWER, { body: answerBody(), cookie: false });
    expect(res.status).toBe(401);
    expect(nonPollRequests()).toHaveLength(0);
  });

  test("a service bearer token is not an owner session", async () => {
    const res = await req("POST", ANSWER, {
      body: answerBody(),
      cookie: false,
      headers: { authorization: `Bearer ${CONSULT_TOKEN}` },
    });
    expect(res.status).toBe(401);
    expect(nonPollRequests()).toHaveLength(0);
  });

  test.each([
    ["extra field", answerBody({ url: "http://evil/" }), 400],
    ["extra path field", answerBody({ path: "/v1/admin" }), 400],
    ["missing revision", JSON.stringify({ choice: "a" }), 400],
    ["defer null", answerBody({ defer: null }), 400],
    ["defer as a string", JSON.stringify({ defer: "true", revision: 1 }), 400],
    ["defer as a number", JSON.stringify({ defer: 1, revision: 1 }), 400],
    ["none of choice, guidance, defer", JSON.stringify({ revision: 1 }), 400],
    ["all empty", JSON.stringify({ choice: null, guidance: null, defer: false, revision: 1 }), 400],
    ["blank guidance alone", JSON.stringify({ guidance: "   ", defer: false, revision: 1 }), 400],
    ["defer with a choice", answerBody({ defer: true }), 400],
    ["defer not boolean", answerBody({ choice: null, defer: "yes" }), 400],
    ["choice not text", answerBody({ choice: 1 }), 400],
    ["old optionKey field", JSON.stringify({ optionKey: "a", revision: 1 }), 400],
    ["negative revision", answerBody({ revision: -1 }), 400],
    ["string revision", answerBody({ revision: "1" }), 400],
    ["option not on the card", answerBody({ choice: "z" }), 400],
    ["option key with a slash", answerBody({ choice: "a/../b" }), 400],
    ["guidance not text", answerBody({ guidance: 7 }), 400],
    ["guidance too long", answerBody({ guidance: "x".repeat(1_001) }), 400],
    ["array body", "[]", 400],
    ["not JSON", "choice=a", 400],
    ["oversized body", JSON.stringify({ choice: "a", revision: 1, guidance: "x".repeat(9_000) }), 413],
  ])("rejects %s without forwarding", async (_name, body, status) => {
    const res = await req("POST", ANSWER, { body });
    expect(res.status).toBe(status);
    expect(nonPollRequests()).toHaveLength(0);
  });

  test.each([
    "text/plain",
    "application/jsonx",
    "application/json-patch+json",
    "application/json; charset=latin1",
    "application/json; boundary=x",
    'application/json; charset="utf-8',
    'application/json; charset=utf-8"',
    "application/json; charset='utf-8'",
    'application/json; charset=""utf-8""',
    "application/json;",
    "application/json; charset=",
    "application/json; charset=utf-8;",
    "application/json; charset=utf-8; x=1",
    "application/json; charset=utf-8, text/plain",
    "application/json, text/plain",
    "application/json; charset=utf8",
    "application/json charset=utf-8",
    "application/x-www-form-urlencoded",
    "multipart/form-data",
  ])("rejects content type %s without forwarding", async (type) => {
    const res = await req("POST", ANSWER, { body: answerBody(), headers: { "content-type": type } });
    expect(res.status).toBe(415);
    expect(nonPollRequests()).toHaveLength(0);
  });

  test.each([
    "application/json",
    "application/json; charset=utf-8",
    "Application/JSON;charset=UTF-8",
    'application/json; charset="utf-8"',
    'application/json ;charset = "UTF-8"',
  ])(
    "accepts content type %s",
    async (type) => {
      const res = await req("POST", ANSWER, { body: answerBody(), headers: { "content-type": type } });
      expect(res.status).toBe(200);
    },
  );

  test("only answers consultations this server is showing", async () => {
    const res = await req("POST", "/api/v1/exchange/consultations/some-other-id/answer", { body: answerBody() });
    expect(res.status).toBe(404);
    expect(nonPollRequests()).toHaveLength(0);
  });

  test("query strings and forwarding headers cannot steer the forward", async () => {
    const res = await req("POST", `${ANSWER}?url=http://127.0.0.1:1/x&path=/v1/admin`, {
      body: answerBody(),
      headers: { "x-forwarded-host": "evil.example", "x-original-url": "/v1/admin/devices", host: "evil.example" },
    });
    expect(res.status).toBe(200);
    const posts = nonPollRequests();
    expect(posts).toHaveLength(1);
    expect(posts[0]!.path).toBe(`/v1/exchange/consultations/${ID}/decision`);
    expect(posts[0]!.search).toBe("");
  });
});

describe("outcomes from Exchange", () => {
  test("409 from Exchange: a visible conflict with an AOC-owned message, then a refresh", async () => {
    fake.decision = () => ({ status: 409, body: { error: "consultation revision mismatch" } });
    const res = await req("POST", ANSWER, { body: answerBody() });
    expect(res.status).toBe(409);
    expect(await res.json()).toEqual({
      error: "CONFLICT",
      reason: "exchange_conflict",
      message: "Exchange already has a different answer, or the question changed",
    });
    await Bun.sleep(50);
    expect(fake.requests.some((r) => r.method === "GET")).toBe(true);
  });

  test("409 stays 409 whatever its text says (statuses map by code only)", async () => {
    for (const error of ["consultation is expired", "closed", "cancelled", "superseded"]) {
      fake.decision = () => ({ status: 409, body: { error } });
      const res = await req("POST", ANSWER, { body: answerBody() });
      expect(res.status).toBe(409);
      expect(((await res.json()) as { message: string }).message).not.toContain(error);
    }
  });

  test("410: the card disappears, and a later answer is a visible conflict", async () => {
    fake.decision = () => ({ status: 410, body: { error: "consultation expired" } });
    const res = await req("POST", ANSWER, { body: answerBody() });
    expect(res.status).toBe(410);
    expect(svc.store.items(Date.now())).toHaveLength(0);
    const again = await req("POST", ANSWER, { body: answerBody() });
    expect(again.status).toBe(409);
    expect(await again.json()).toMatchObject({ reason: "closed" });
  });

  test("an undeliverable answer shows the error and the card stays open", async () => {
    fake.decision = () => ({ status: 500, body: { error: "boom" } });
    const res = await req("POST", ANSWER, { body: answerBody() });
    expect(res.status).toBe(502);
    expect(svc.store.items(Date.now())).toHaveLength(1);
  });

  test("a stale card (Exchange unreachable) cannot be answered and nothing is sent", async () => {
    fake.listStatus = 503;
    await svc.poller.pollNow();
    fake.requests.length = 0;
    const res = await req("POST", ANSWER, { body: answerBody() });
    expect(res.status).toBe(503);
    expect(fake.requests).toHaveLength(0);
    expect(svc.store.items(Date.now())[0]!.stale).toBe(true);
  });
});

describe("duplicate and stale answers are visible conflicts", () => {
  /** A fake Exchange that really closes the consultation when it stores an answer. */
  function closeOnAnswer() {
    let stored: unknown = null;
    fake.decision = (id, body) => {
      if (stored === null) {
        stored = body;
        fake.consultations = fake.consultations.filter((c) => (c as { id: string }).id !== id);
        return { status: 200, body: { state: "answered" } };
      }
      return { status: 409, body: { error: "already answered" } };
    };
  }

  test("submitting twice: the second gets 409 'already answered from this AOC', never a 404", async () => {
    closeOnAnswer();
    const first = await req("POST", ANSWER, { body: answerBody() });
    expect(first.status).toBe(200);
    await svc.poller.pollNow(); // Exchange's open list no longer has it
    expect(svc.store.items(Date.now())).toHaveLength(0);

    const second = await req("POST", ANSWER, { body: answerBody({ choice: "b" }) });
    expect(second.status).toBe(409);
    const body = (await second.json()) as { reason: string; message: string; closedAt: number };
    expect(body.reason).toBe("already_answered");
    expect(body.message).toBe("Already answered from this AOC");
    expect(typeof body.closedAt).toBe("number");
    // Only the first answer was forwarded.
    expect(nonPollRequests()).toHaveLength(1);
  });

  test("submitting twice before the next poll: still 409, still one forward", async () => {
    closeOnAnswer();
    const [a, b] = await Promise.all([
      req("POST", ANSWER, { body: answerBody() }),
      req("POST", ANSWER, { body: answerBody() }),
    ]);
    expect([a.status, b.status].sort()).toEqual([200, 409]);
    expect(nonPollRequests()).toHaveLength(1);
    const again = await req("POST", ANSWER, { body: answerBody() });
    expect(again.status).toBe(409);
    expect(nonPollRequests()).toHaveLength(1);
  });

  test("deferring twice says 'already deferred'", async () => {
    closeOnAnswer();
    expect((await req("POST", ANSWER, { body: JSON.stringify({ defer: true, revision: 1 }) })).status).toBe(200);
    const second = await req("POST", ANSWER, { body: JSON.stringify({ defer: true, revision: 1 }) });
    expect(second.status).toBe(409);
    expect(await second.json()).toMatchObject({ reason: "already_deferred" });
  });

  test("answered elsewhere (it left the open list): 409 'already closed', nothing forwarded", async () => {
    fake.consultations = [];
    await svc.poller.pollNow();
    fake.requests.length = 0;
    const res = await req("POST", ANSWER, { body: answerBody() });
    expect(res.status).toBe(409);
    expect(await res.json()).toMatchObject({ reason: "closed" });
    expect(nonPollRequests()).toHaveLength(0);
  });

  test("a stale revision whose option was removed: 409 'the question changed', not 400", async () => {
    fake.consultations = [
      wireConsultation({
        revision: 2,
        options: [{ key: "c", label: "buildbox", summary: "Has the checkout now" }],
        recommendation: "c",
      }),
    ];
    await svc.poller.pollNow();
    fake.requests.length = 0;
    const res = await req("POST", ANSWER, { body: answerBody({ choice: "b", revision: 1 }) });
    expect(res.status).toBe(409);
    expect(await res.json()).toEqual({
      error: "CONFLICT",
      reason: "revision_changed",
      message: "The question changed; review the updated card",
    });
    expect(nonPollRequests()).toHaveLength(0);
  });

  test("an unknown id that this AOC never showed is still 404", async () => {
    const res = await req("POST", "/api/v1/exchange/consultations/11111111-2222-4333-8444-555555555555/answer", {
      body: answerBody(),
    });
    expect(res.status).toBe(404);
  });
});

describe("nothing else reaches Exchange", () => {
  const ids = [ID, "x", "..", "%2e%2e", `${ID}%2Fdecision`, `${ID}%2F..%2F..%2Fadmin`];
  const paths = [
    "/api/v1/exchange",
    "/api/v1/exchange/consultations",
    "/api/v1/exchange/consultations?state=open",
    "/api/v1/exchange/requests",
    "/api/v1/exchange/requests/r1",
    "/api/v1/exchange/requests/r1/cancel",
    "/api/v1/exchange/proxy",
    "/api/v1/exchange/v1/exchange/consultations",
    "/api/v1/proxy?url=http://127.0.0.1/v1/exchange/consultations",
    "/api/v1/backplane/v1/exchange/consultations",
    "/api/v1/admin/exchange/consultations",
    "/v1/exchange/consultations",
    "/v1/exchange/requests",
    "/v1/admin/devices",
    ...ids.flatMap((id) => [
      `/api/v1/exchange/consultations/${id}`,
      `/api/v1/exchange/consultations/${id}/decision`,
      `/api/v1/exchange/consultations/${id}/answer/extra`,
      `/api/v1/exchange/consultations/${id}/answer/..%2F..%2Fdecision`,
      `/v1/exchange/consultations/${id}/decision`,
    ]),
  ];
  const methods = ["GET", "POST", "PUT", "PATCH", "DELETE"];
  const cases = paths.flatMap((p) => methods.map((m) => [m, p] as const));

  test.each(cases)("%s %s is denied and sends nothing", async (method, path) => {
    const res = await req(method, path, method === "GET" || method === "DELETE" ? {} : { body: answerBody() });
    expect(res.status === 404 || res.status === 405 || res.status === 401).toBe(true);
    expect(fake.requests).toHaveLength(0);
  });

  // The exact answer route with ids that are not a consultation id: only a UUID-shaped id this
  // server is showing may be forwarded.
  test.each([
    "..%2F",
    "%2e%2e",
    "..",
    `..%2F${ID}`,
    `${ID}%2Fdecision`,
    `${ID}%2F..%2F..%2Fadmin`,
    `%2e%2e%2F${ID}`,
    "consult-0001",
    "0b6c9a52",
    `${ID}x`,
    `${ID}%00`,
    `${ID}%20`,
  ])("POST …/%s/answer is denied and sends nothing", async (id) => {
    const res = await req("POST", `/api/v1/exchange/consultations/${id}/answer`, { body: answerBody() });
    expect([400, 404]).toContain(res.status);
    expect(fake.requests).toHaveLength(0);
  });

  test.each(["GET", "PUT", "PATCH", "DELETE"])("%s on the answer path is denied", async (method) => {
    const res = await req(method, ANSWER, method === "GET" || method === "DELETE" ? {} : { body: answerBody() });
    expect([404, 405]).toContain(res.status);
    expect(fake.requests).toHaveLength(0);
  });

  test("the app registers no other Exchange-facing route and no proxy", () => {
    const suspicious = app.routes
      .filter((r) => /exchange|consult|backplane|proxy|forward|observations/i.test(r.path))
      .map((r) => `${r.method} ${r.path}`);
    expect([...new Set(suspicious)].sort()).toEqual([
      "GET /api/v1/observations",
      "POST /api/v1/exchange/consultations/:id/answer",
    ]);
  });

  test("the observations route never calls Exchange", async () => {
    await app.request("/api/v1/observations", { headers: { cookie: OWNER_COOKIE } });
    expect(fake.requests).toHaveLength(0);
  });
});

describe("Exchange not configured", () => {
  test("the answer route does not exist: same 404 as any unknown API path, before auth", async () => {
    setExchangeForTests(null);
    const unknown = await req("POST", "/api/v1/nothing-here", { body: answerBody(), cookie: false });
    for (const cookie of [true, false]) {
      const res = await req("POST", ANSWER, { body: answerBody(), cookie });
      expect(res.status).toBe(404);
      expect(await res.json()).toEqual(await unknown.clone().json());
    }
    expect(fake.requests).toHaveLength(0);
  });
});
