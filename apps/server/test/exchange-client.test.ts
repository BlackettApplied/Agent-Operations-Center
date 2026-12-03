/** A2: the typed Exchange client: wire normalization, decision outcomes, HTTP hygiene. */
import { afterAll, describe, expect, test } from "bun:test";
import {
  classifyDecision,
  createExchangeClient,
  decisionShapeError,
  LIMITS,
  normalizeConsultation,
  normalizeConsultationList,
  MAX_JSON_DEPTH,
  sanitizeJson,
} from "../src/exchange/client";
import { parseExchangeBaseUrl, readExchangeConfig } from "../src/exchange/config";
import { startFakeBackplane, wireConsultation } from "./helpers";

const CID = "0b6c9a52-6f1e-4c55-9a7e-3d1c2b4a5e6f";

describe("normalization", () => {
  test("a full Backplane card", () => {
    const c = normalizeConsultation(wireConsultation())!;
    expect(c).toMatchObject({
      requestId: "r1",
      displayId: "BP-81",
      kind: "resource_selection",
      question: "Which Windows machine should handle this investigation?",
      recommendation: "a",
      requestTitle: "Legacy rounding behavior for the Rust port",
      requestStatus: "waiting",
      origin: "MacBook Pro / backplane-demo",
      revision: 1,
    });
    expect(c.options).toEqual([
      { key: "a", label: "build1", summary: "Current revision; machine under heavy load" },
      { key: "b", label: "workstation", summary: "Idle; 14 commits behind" },
    ]);
    expect(c.candidates).toEqual([
      { label: "build1", optionKey: "a", freshness: "current", behindBy: 0, revision: "abc1234", cpuPct: 85, sessionCount: 3, activity: "busy" },
      { label: "workstation", optionKey: "b", freshness: "behind", behindBy: 14, revision: "def5678", cpuPct: 4, sessionCount: 0, activity: "idle" },
    ]);
    expect(typeof c.expiresAt).toBe("number");
  });

  test("flat request fields, epoch-second expiry and separate observations also work", () => {
    const c = normalizeConsultation(
      wireConsultation({
        request: undefined,
        request_title: "T",
        request_status: "waiting",
        expires_at: 1_900_000_000,
        candidates: undefined,
        candidate_workspaces: [{ workspace_ref: "ws-workstation", label: "workstation", freshness: "behind" }],
        observations_used: [{ workspace_ref: "ws-workstation", machine: { sessionCount: 2, busy: true, metrics: { cpuPct: 50 } } }],
      }),
    )!;
    expect(c.requestTitle).toBe("T");
    expect(c.expiresAt).toBe(1_900_000_000_000);
    expect(c.candidates).toEqual([
      { label: "workstation", optionKey: "b", freshness: "behind", behindBy: null, revision: null, cpuPct: 50, sessionCount: 2, activity: "busy" },
    ]);
  });

  test.each([
    ["no id", { id: undefined }],
    ["an id with a slash", { id: "a/b" }],
    ["no question", { question: "  " }],
    ["no revision", { revision: undefined }],
    ["a fractional revision", { revision: 1.5 }],
    ["no expiry", { expires_at: undefined }],
    ["a non-UUID id", { id: "consult-0001" }],
    ["state answered", { state: "answered" }],
    ["state deferred", { state: "deferred" }],
    ["state expired", { state: "expired" }],
    ["state superseded", { state: "superseded" }],
    ["state cancelled", { state: "cancelled" }],
    ["an unknown state", { state: "paused" }],
  ])("skips a card with %s", (_n, over) => {
    expect(normalizeConsultation(wireConsultation(over))).toBeNull();
  });

  test("an unknown recommendation is dropped, duplicate option keys collapse, text is bounded", () => {
    const c = normalizeConsultation(
      wireConsultation({
        recommendation: "zz",
        question: "q".repeat(2_000),
        options: [
          { key: "a", label: "one" },
          { key: "a", label: "dup" },
          { key: "bad key", label: "x" },
          { key: "b", label: "L".repeat(500) },
        ],
      }),
    )!;
    expect(c.recommendation).toBeNull();
    expect(c.options.map((o) => o.key)).toEqual(["a", "b"]);
    expect(c.question.length).toBe(LIMITS.question);
    expect(c.options[1]!.label.length).toBe(LIMITS.label);
  });

  test("list shapes: wrapped, bare, items; a bad card does not sink the poll", () => {
    const good = wireConsultation();
    expect(normalizeConsultationList({ consultations: [good, { id: 1 }], cursor: "x" })).toHaveLength(1);
    expect(normalizeConsultationList([good, good])).toHaveLength(1);
    expect(normalizeConsultationList({ items: [good] })).toHaveLength(1);
    expect(() => normalizeConsultationList({ nope: true })).toThrow();
  });
});

describe("guidance-only cards", () => {
  test("an empty option list is still a card, with no recommendation", () => {
    const c = normalizeConsultation(
      wireConsultation({ options: [], recommendation: "a", question: "No Windows machine has the checkout. What now?" }),
    )!;
    expect(c).not.toBeNull();
    expect(c.options).toEqual([]);
    expect(c.recommendation).toBeNull();
    expect(c.candidates.every((x) => x.optionKey === null)).toBe(true);
  });

  test("a missing option list reads as empty", () => {
    expect(normalizeConsultation(wireConsultation({ options: undefined }))!.options).toEqual([]);
  });
});

describe("decision outcomes (by status code only, AOC-owned text)", () => {
  test.each([
    [200, "stored"],
    [201, "stored"],
    [409, "conflict"],
    [410, "gone"],
    [400, "rejected"],
    [422, "rejected"],
    [401, "error"],
    [403, "error"],
    [404, "error"],
    [500, "error"],
    [503, "error"],
    [302, "error"],
  ])("%i -> %s", (status, kind) => {
    expect(classifyDecision(status).kind).toBe(kind as never);
  });

  test("the reason never depends on Exchange's body", async () => {
    const secret = "SENTINEL-consult-cred-0123456789abcdef";
    const fake = startFakeBackplane();
    for (const status of [400, 404, 409, 410, 500]) {
      fake.decision = () => ({ status, body: { error: `bad token ${secret}`, message: secret } });
      const c = createExchangeClient({ baseUrl: fake.url, token: secret, pollMs: 5_000 });
      const out = await c.postDecision(CID, { choice: "a", guidance: null, defer: false, revision: 1 });
      expect(JSON.stringify(out)).not.toContain(secret);
      expect(JSON.stringify(out)).not.toContain("bad token");
    }
    fake.stop();
  });
});

describe("sanitizing Exchange JSON", () => {
  const secret = "tok-SENTINEL-9f8e7d6c5b4a";

  test("every string, at any kept depth, loses the secret; the result is still clipped", () => {
    const out = JSON.stringify(
      sanitizeJson({ a: `x${secret}y`, b: [{ c: secret }], [secret]: 1, n: 3, d: { e: { f: `${secret}${secret}` } } }, secret),
    );
    expect(out).not.toContain(secret);
    expect(JSON.parse(out)).toEqual({ a: "x[redacted]y", b: [{ c: "[redacted]" }], n: 3, d: { e: { f: "[redacted][redacted]" } } });
    const list = normalizeConsultationList(
      { consultations: [wireConsultation({ question: `${"q".repeat(600)}${secret}` })] },
      secret,
    );
    expect(list[0]!.question.length).toBeLessThanOrEqual(LIMITS.question);
    expect(JSON.stringify(list)).not.toContain(secret);
  });

  test("anything past the depth cap is dropped, not kept raw", () => {
    let deep: Record<string, unknown> = { leak: secret, other: "raw" };
    for (let i = 0; i < MAX_JSON_DEPTH + 3; i++) deep = { next: deep };
    const out = sanitizeJson({ top: "ok", deep }, secret);
    const text = JSON.stringify(out);
    expect(text).not.toContain(secret);
    expect(text).not.toContain("raw");
    expect(text).toContain('"top":"ok"');
  });

  test("output objects have no prototype and only own data properties", () => {
    const proto = { question: `inherited ${secret}` };
    const input = Object.create(proto) as Record<string, unknown>;
    input.id = "x";
    Object.defineProperty(input, "getter", { enumerable: true, get: () => secret });
    const out = sanitizeJson(input, null) as Record<string, unknown>;
    expect(Object.getPrototypeOf(out)).toBeNull();
    expect(Object.keys(out)).toEqual(["id"]);
    expect("question" in out).toBe(false);
  });

  test("__proto__, constructor and prototype keys are dropped (JSON.parse makes them own keys)", () => {
    const parsed = JSON.parse(
      `{"__proto__":{"question":"Q ${secret}","polluted":true},"constructor":{"prototype":{"x":1}},"prototype":{"y":2},"ok":1}`,
    );
    const out = sanitizeJson(parsed, null) as Record<string, unknown>;
    expect(Object.keys(out)).toEqual(["ok"]);
    expect((out as { question?: unknown }).question).toBeUndefined();
    expect(({} as { polluted?: unknown }).polluted).toBeUndefined();
  });

  test("a card that only has an inherited or __proto__-smuggled question is not a card", () => {
    const smuggled = JSON.parse(JSON.stringify(wireConsultation({ question: undefined })));
    const viaProto = JSON.parse(
      `{"__proto__":{"question":"Q ${secret}","reason":"R ${secret}"},${JSON.stringify(smuggled).slice(1)}`,
    );
    expect(normalizeConsultation(viaProto, secret)).toBeNull();
    const inherited = Object.assign(Object.create({ question: `Q ${secret}` }), smuggled);
    expect(normalizeConsultation(inherited, secret)).toBeNull();
    // An own question with a smuggled reason: the card shows, the reason does not.
    const mixed = JSON.parse(`{"__proto__":{"reason":"R ${secret}"},${JSON.stringify(wireConsultation({ reason: undefined })).slice(1)}`);
    const c = normalizeConsultation(mixed, secret)!;
    expect(c.reason).toBeNull();
    expect(JSON.stringify(c)).not.toContain(secret);
  });

  test("the normalizer never reads an unsanitized object", () => {
    // Plain objects nested in a sanitized tree would be refused too; normalizeConsultation always sanitizes.
    expect(normalizeConsultation(wireConsultation())).not.toBeNull();
  });

  test("a card whose id carried the secret is dropped, not shown", () => {
    const idSecret = "0b6c9a52-6f1e-4c55-9a7e-3d1c2b4a5e6f";
    expect(normalizeConsultationList({ consultations: [wireConsultation()] }, idSecret)).toHaveLength(0);
  });
});

describe("decision shape (spec 02 §5.2)", () => {
  const base = { choice: null, guidance: null, defer: false, revision: 1 };
  test.each([
    ["a choice", { choice: "a" }, null],
    ["a choice with guidance", { choice: "a", guidance: "g" }, null],
    ["guidance alone", { guidance: "g" }, null],
    ["defer alone", { defer: true }, null],
    ["defer with guidance", { defer: true, guidance: "g" }, null],
    ["none of the three", {}, "an answer needs a choice, guidance, or defer"],
    ["defer with a choice", { defer: true, choice: "a" }, "defer excludes a choice"],
    ["a malformed choice", { choice: "a/b" }, "choice must be one of the card's option keys"],
    ["a negative revision", { choice: "a", revision: -1 }, "revision must be the card's revision"],
  ])("%s", (_n, over, error) => {
    expect(decisionShapeError({ ...base, ...over })).toBe(error);
  });

  test("the client refuses a bad shape without sending it", async () => {
    let calls = 0;
    const c = createExchangeClient({ baseUrl: "http://unused:1", token: "t", pollMs: 5_000 }, async () => {
      calls += 1;
      return new Response("{}");
    });
    expect((await c.postDecision(CID, base)).kind).toBe("rejected");
    expect((await c.postDecision(CID, { ...base, defer: true, choice: "a" })).kind).toBe("rejected");
    expect(calls).toBe(0);
  });
});

describe("config", () => {
  test("off unless both URL and token file are set", () => {
    expect(readExchangeConfig({})).toEqual({ enabled: false, reason: null });
    expect(readExchangeConfig({ AOC_EXCHANGE_URL: "http://x:1" }).enabled).toBe(false);
    expect(readExchangeConfig({ AOC_EXCHANGE_CONSULT_TOKEN_FILE: "/tmp/x" }).enabled).toBe(false);
    expect(readExchangeConfig({ AOC_EXCHANGE_URL: "http://x:1", AOC_EXCHANGE_CONSULT_TOKEN_FILE: "/nonexistent/aoc/token" })).toMatchObject({
      enabled: false,
    });
  });

  test("on with both, from a token file", async () => {
    const dir = `${process.env.TMPDIR ?? "/tmp"}/aoc-m65-test-${process.pid}`;
    await Bun.write(`${dir}/consult-token`, "tok-123\n");
    const cfg = readExchangeConfig({
      AOC_EXCHANGE_URL: "http://100.64.0.1:8080/",
      AOC_EXCHANGE_CONSULT_TOKEN_FILE: `${dir}/consult-token`,
    });
    expect(cfg).toEqual({ enabled: true, config: { baseUrl: "http://100.64.0.1:8080", token: "tok-123", pollMs: 5_000 } });
  });

  test("base URL hygiene", () => {
    expect(parseExchangeBaseUrl("https://bp.example/prefix/")).toBe("https://bp.example/prefix");
    expect(parseExchangeBaseUrl("http://user:pw@bp:1")).toBeNull();
    expect(parseExchangeBaseUrl("http://bp:1/?x=1")).toBeNull();
    expect(parseExchangeBaseUrl("file:///etc/passwd")).toBeNull();
    expect(parseExchangeBaseUrl("not a url")).toBeNull();
  });
});

describe("HTTP", () => {
  const fake = startFakeBackplane();
  afterAll(() => fake.stop());
  const client = createExchangeClient({ baseUrl: fake.url, token: "tok", pollMs: 5_000 });

  test("lists with the bearer and state=open", async () => {
    fake.consultations = [wireConsultation()];
    fake.requests.length = 0;
    const list = await client.listOpenConsultations();
    expect(list).toHaveLength(1);
    expect(fake.requests[0]).toMatchObject({ method: "GET", path: "/v1/exchange/consultations", search: "?state=open", authorization: "Bearer tok" });
  });

  test("a refused credential or a 5xx is a failed poll", async () => {
    fake.listStatus = 401;
    await expect(client.listOpenConsultations()).rejects.toThrow("credential refused");
    fake.listStatus = 502;
    await expect(client.listOpenConsultations()).rejects.toThrow("HTTP 502");
    fake.listStatus = 200;
  });

  test("never follows a redirect", async () => {
    const redirecting = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch: () => new Response(null, { status: 302, headers: { location: `${fake.url}/v1/exchange/consultations` } }),
    });
    fake.requests.length = 0;
    const c = createExchangeClient({ baseUrl: `http://127.0.0.1:${redirecting.port}`, token: "tok", pollMs: 5_000 });
    await expect(c.listOpenConsultations()).rejects.toThrow("HTTP 302");
    expect((await c.postDecision(CID, { choice: "a", guidance: null, defer: false, revision: 1 })).kind).toBe("error");
    expect(fake.requests).toHaveLength(0);
    redirecting.stop(true);
  });

  test("an oversized list is refused", async () => {
    const big = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch: () => new Response(`{"consultations":[${'"x",'.repeat(400_000)}"x"]}`, { headers: { "content-type": "application/json" } }),
    });
    const c = createExchangeClient({ baseUrl: `http://127.0.0.1:${big.port}`, token: "tok", pollMs: 5_000 });
    await expect(c.listOpenConsultations()).rejects.toThrow("too large");
    big.stop(true);
  });

  test("an unreachable Exchange is an error outcome, not a throw", async () => {
    const c = createExchangeClient({ baseUrl: "http://127.0.0.1:9", token: "tok", pollMs: 5_000 });
    await expect(c.listOpenConsultations()).rejects.toThrow("unreachable");
    expect(await c.postDecision(CID, { choice: "a", guidance: null, defer: false, revision: 1 })).toEqual({
      kind: "error",
      reason: "Exchange unreachable",
    });
  });
});
