/**
 * A1: `GET /api/v1/observations`: machine aggregates only, behind a service token that grants
 * this route and nothing else, and that nothing else grants.
 */
import { afterAll, afterEach, beforeAll, describe, expect, test } from "bun:test";
import type { Machine, SessionRow, WallSnapshot } from "@aoc/protocol";
import { resetServiceTokenCacheForTests, serviceTokenMatches } from "../src/auth/service-token";
import { setExchangeForTests } from "../src/exchange/service";
import { projectObservations } from "../src/observations/projection";
import { emptyWall, fakeWall, loadApp, OWNER_COOKIE } from "./helpers";

const app = await loadApp();
const TOKEN = "svc-token-0123456789abcdef0123456789abcdef";
const SECRET = "PERSONAL-SENTINEL";

const M1 = "11111111-1111-4111-8111-111111111111";
const M2 = "22222222-2222-4222-8222-222222222222";

function machine(id: string, name: string, over: Partial<Machine> = {}): Machine {
  return {
    machineId: id,
    name,
    os: "windows",
    connectivity: "online",
    offlineSilenced: false,
    lastHeartbeatAt: 1_796_223_595_000,
    rustdeskId: `rd-${SECRET}`,
    sessionCount: 3,
    metrics: {
      cpuPct: 85,
      memUsedMb: 21_400,
      memTotalMb: 32_768,
      diskFreeMb: 100_000,
      coreMaxPct: 100,
      swapUsedMb: 1,
      swapTotalMb: 2,
      gpuPct: null,
      vramUsedMb: null,
      vramTotalMb: null,
      gpuName: `GPU ${SECRET}`,
      at: 1_796_223_595_000,
    },
    coverage: [{ provider: "claude_code", hooksInstalled: true, lastEventAt: 1, inboxDropped: 0, spoolBacklog: 0 }],
    observerVersion: "0.9.0",
    ...over,
  };
}

function session(id: string, machineId: string, state: SessionRow["state"]): SessionRow {
  return {
    sessionId: `${id}-${SECRET}`,
    provider: "claude_code",
    project: `project-${SECRET}`,
    branch: `branch-${SECRET}`,
    machineId,
    state,
    stateSince: 1,
    turnStartedAt: null,
    lastEventAt: null,
    freshness: "live",
    lastReportedAt: null,
    confidence: "confirmed",
    evidence: [{ code: "x", text: `evidence ${SECRET}`, at: null, atStyle: "ago" }],
    subagentsActive: 0,
    facts: [{ code: "f", text: `fact ${SECRET}`, since: 1, confidence: "confirmed" }],
    activity: null,
    coverage: "full",
    activityLabel: `label ${SECRET}`,
    attended: true,
    hostApp: "cli",
    endedAt: null,
    topic: `topic ${SECRET}`,
    lastPrompt: `prompt ${SECRET}`,
    lastMessage: `message ${SECRET}`,
    lastMessageAt: null,
  };
}

function personalWall(): WallSnapshot {
  return {
    ...emptyWall(1_796_223_600_000),
    machines: [machine(M1, "build1"), machine(M2, "workstation", { connectivity: "unreachable", sessionCount: 1, metrics: null })],
    sessions: [
      session("s1", M1, "working"),
      session("s2", M1, "needs_you"),
      session("s3", M1, "idle"),
      session("s4", M1, "finished"),
      session("s5", M2, "your_move"),
    ],
    attention: [
      {
        id: "a1",
        tier: "needs_you",
        kind: "input",
        title: `title ${SECRET}`,
        detail: `detail ${SECRET}`,
        toolName: null,
        sessionId: "s2",
        project: `project-${SECRET}`,
        provider: "claude_code",
        branch: null,
        machineId: M1,
        since: 1,
        confidence: "confirmed",
        sourceLabel: "aoc signal",
        evidence: [],
        clearsOn: null,
        status: "open",
        freshness: "live",
        acknowledgedAt: null,
        alsoOpen: 0,
      },
    ],
  };
}

describe("projection", () => {
  test("machine aggregates only, nothing personal", () => {
    const out = projectObservations(personalWall());
    const json = JSON.stringify(out);
    expect(json).not.toContain(SECRET);
    for (const word of ["topic", "prompt", "lastMessage", "project", "branch", "title", "cwd", "path", "sessionId", "evidence"]) {
      expect(json).not.toContain(`"${word}"`);
    }
    expect(Object.keys(out).sort()).toEqual(["machines", "observedAt"]);
    expect(Object.keys(out.machines[0]!).sort()).toEqual([
      "activity",
      "connectivity",
      "lastHeartbeatAt",
      "machineId",
      "metrics",
      "name",
      "observerVersion",
      "sessionCount",
      "sessions",
    ]);
    expect(Object.keys(out.machines[0]!.metrics!).sort()).toEqual([
      "at",
      "coreMaxPct",
      "cpuPct",
      "gpuPct",
      "memTotalMb",
      "memUsedMb",
    ]);
  });

  test("counts, activity and server time", () => {
    const out = projectObservations(personalWall());
    expect(out.observedAt).toBe(1_796_223_600_000);
    expect(out.machines[0]).toMatchObject({
      machineId: M1,
      name: "build1",
      connectivity: "online",
      sessionCount: 3,
      sessions: { working: 1, waiting: 1, idle: 1, unknown: 0 },
      activity: "busy",
      metrics: { cpuPct: 85, coreMaxPct: 100, memUsedMb: 21_400, memTotalMb: 32_768, gpuPct: null },
    });
    expect(out.machines[1]).toMatchObject({ connectivity: "unreachable", activity: "unknown", metrics: null });
  });

  test("sessions and activity are aggregates only: integer counts and one fixed word", () => {
    const out = projectObservations(personalWall());
    for (const m of out.machines) {
      expect(Object.keys(m.sessions).sort()).toEqual(["idle", "unknown", "waiting", "working"]);
      for (const v of Object.values(m.sessions)) {
        expect(Number.isInteger(v)).toBe(true);
        expect(v).toBeGreaterThanOrEqual(0);
      }
      expect(Object.values(m.sessions).reduce((a, b) => a + b, 0)).toBeLessThanOrEqual(m.sessionCount);
      expect(["busy", "idle", "unknown"]).toContain(m.activity);
    }
  });

  test("the machine filter", () => {
    expect(projectObservations(personalWall(), M2).machines.map((m) => m.machineId)).toEqual([M2]);
    expect(projectObservations(personalWall(), "33333333-3333-4333-8333-333333333333").machines).toEqual([]);
  });
});

describe("service token", () => {
  beforeAll(() => {
    fakeWall.snapshot = personalWall();
    setExchangeForTests(null);
  });
  afterEach(() => {
    delete process.env.AOC_SERVICE_TOKEN;
    resetServiceTokenCacheForTests();
  });
  afterAll(() => {
    fakeWall.snapshot = emptyWall();
    setExchangeForTests(undefined);
  });

  const withToken = () => {
    process.env.AOC_SERVICE_TOKEN = TOKEN;
    resetServiceTokenCacheForTests();
  };
  const get = (path: string, headers: Record<string, string> = {}) => app.request(path, { headers });

  test("not configured: 503, and no bearer works", async () => {
    resetServiceTokenCacheForTests();
    expect((await get("/api/v1/observations", { authorization: `Bearer ${TOKEN}` })).status).toBe(503);
  });

  test("a too-short token is refused as configuration", async () => {
    process.env.AOC_SERVICE_TOKEN = "short";
    resetServiceTokenCacheForTests();
    expect((await get("/api/v1/observations", { authorization: "Bearer short" })).status).toBe(503);
  });

  test("the token reads observations", async () => {
    withToken();
    const res = await get("/api/v1/observations", { authorization: `Bearer ${TOKEN}` });
    expect(res.status).toBe(200);
    expect(res.headers.get("cache-control")).toBe("no-store");
    const body = (await res.json()) as { machines: unknown[] };
    expect(body.machines).toHaveLength(2);
    expect(JSON.stringify(body)).not.toContain(SECRET);

    const one = await get(`/api/v1/observations?machine=${M1}`, { authorization: `Bearer ${TOKEN}` });
    expect(((await one.json()) as { machines: unknown[] }).machines).toHaveLength(1);
    const bad = await get("/api/v1/observations?machine=../../x", { authorization: `Bearer ${TOKEN}` });
    expect(bad.status).toBe(400);
  });

  test.each([
    ["no credentials", {}],
    ["a wrong token", { authorization: `Bearer ${TOKEN}x` }],
    ["a token prefix", { authorization: `Bearer ${TOKEN.slice(0, -1)}` }],
    ["the token without Bearer", { authorization: TOKEN }],
    ["Basic auth", { authorization: `Basic ${btoa(`owner:${TOKEN}`)}` }],
    ["the owner session", { cookie: OWNER_COOKIE }],
    ["the token as a cookie", { cookie: `aoc_session=${TOKEN}` }],
    ["observer signature headers", { "x-aoc-reg": M1, "x-aoc-ts": "1", "x-aoc-nonce": "n", "x-aoc-sig": "s" }],
  ])("%s does not read observations", async (_name, headers) => {
    withToken();
    expect((await get("/api/v1/observations", headers as Record<string, string>)).status).toBe(401);
  });

  test("the token grants nothing else: every other route answers it exactly as it answers no credentials", async () => {
    withToken();
    const routes = [
      ...new Set(
        app.routes
          .filter((r) => r.method !== "ALL" && r.path !== "/api/v1/observations")
          .map((r) => `${r.method} ${r.path}`),
      ),
    ];
    expect(routes.length).toBeGreaterThan(15);
    const concrete = (path: string) =>
      path.replace(/:id|:machineId/g, "00000000-0000-4000-8000-000000000009").replace("*", "anything");
    for (const route of [...routes, "GET /api/v1/unknown", "POST /api/v1/admin/anything"]) {
      const [method, path] = route.split(" ") as [string, string];
      // The SSE stream stays open when it succeeds; a 401 returns at once either way.
      const send = (headers: Record<string, string>) =>
        app.request(concrete(path), {
          method,
          headers: { "content-type": "application/json", ...headers },
          body: method === "GET" ? undefined : "{}",
        });
      const plain = await send({});
      const bearer = await send({ authorization: `Bearer ${TOKEN}` });
      expect(`${route} -> ${bearer.status}`).toBe(`${route} -> ${plain.status}`);
      expect(bearer.status === 200 && path.startsWith("/api/v1/") && !["/api/v1/health", "/api/v1/auth/logout", "/api/v1/enrollment/challenges"].includes(path)).toBe(false);
    }
  });
});

test("constant-time comparison is exact", () => {
  expect(serviceTokenMatches(TOKEN, TOKEN)).toBe(true);
  expect(serviceTokenMatches(`${TOKEN} `, TOKEN)).toBe(false);
  expect(serviceTokenMatches("", TOKEN)).toBe(false);
});
