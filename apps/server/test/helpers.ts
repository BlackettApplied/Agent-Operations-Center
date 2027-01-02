/**
 * Test harness: loads the real Hono app (`src/app.ts`, which has no startup side effects) with
 * no database. DATABASE_URL points at a closed port, so an accidental query fails instead of
 * touching any real Postgres. Two seams are mocked:
 * - the owner-session middleware accepts one fixed test cookie (and otherwise runs unchanged);
 * - the wall builder returns `fakeWall.snapshot` plus the real Exchange fields, as the real
 *   builder does (`...exchangeWallFields(serverTime)`).
 */
import {
  canonicalString,
  encodeBase64Url,
  HEADER_NONCE,
  HEADER_REG,
  HEADER_SIG,
  HEADER_TS,
} from "../src/auth/signature";
import { mock } from "bun:test";
import type { WallSnapshot } from "@aoc/protocol";
import type { Context, MiddlewareHandler, Next } from "hono";
import { getCookie } from "hono/cookie";

process.env.DATABASE_URL = "postgres://aoc_test:unused@127.0.0.1:9/aoc_test_never";
process.env.AOC_DASHBOARD_DIR = "/nonexistent/aoc-test-dashboard";
delete process.env.AOC_DEV_NO_AUTH;
delete process.env.AOC_OWNER_PASSWORD;
delete process.env.AOC_OWNER_PASSWORD_FILE;
delete process.env.AOC_EXCHANGE_URL;
delete process.env.AOC_EXCHANGE_CONSULT_TOKEN_FILE;
delete process.env.AOC_SERVICE_TOKEN;
delete process.env.AOC_SERVICE_TOKEN_FILE;
delete process.env.AOC_QUOTA;

export const OWNER_COOKIE = "aoc_session=test-owner-session-cookie";

export async function signTelemetryPost(params: {
  regId: string;
  privateKey: CryptoKey;
  path: string;
  audience: string;
  body: string;
}): Promise<Record<string, string>> {
  const ts = Math.floor(Date.now() / 1000);
  const nonce = encodeBase64Url(crypto.getRandomValues(new Uint8Array(16)));
  const canon = await canonicalString({
    method: "POST",
    path: params.path,
    audience: params.audience,
    ts,
    nonce,
    body: params.body,
  });
  const sigBuf = await crypto.subtle.sign(
    { name: "Ed25519" },
    params.privateKey,
    new TextEncoder().encode(canon),
  );
  return {
    "content-type": "application/json",
    [HEADER_REG]: params.regId,
    [HEADER_TS]: String(ts),
    [HEADER_NONCE]: nonce,
    [HEADER_SIG]: encodeBase64Url(new Uint8Array(sigBuf)),
  };
}

export function emptyWall(now = Date.now()): WallSnapshot {
  return {
    serverTime: now,
    streamId: "st_test",
    seq: 1,
    header: {
      sessionCount: 0,
      waitingCount: 0,
      needsYouCount: 0,
      yourMoveCount: 0,
      longestWaitSince: null,
      workingCount: 0,
      longestTurnSince: null,
      lastKnownCount: 0,
      unobservedCount: 0,
      machinesTotal: 0,
      machinesMissing: 0,
      missingMachineIds: [],
      idleCount: 0,
      coverageObserved: 0,
      coverageTotal: 0,
      pendingEnrollmentCount: 0,
    },
    attention: [],
    sessions: [],
    machines: [],
    collectors: [],
    coverage: [],
    machineAttention: [],
    quotas: [],
  };
}

export const fakeWall: { snapshot: WallSnapshot } = { snapshot: emptyWall() };

type AppModule = typeof import("../src/app");
let loaded: AppModule | null = null;
// Keep the real builder available for projection tests after loadApp installs its stub.
export let realWallBuilder: typeof import("../src/wall/builder").buildWallSnapshot;

export async function loadApp(): Promise<AppModule["app"]> {
  if (loaded) return loaded.app;

  const owner = await import("../src/auth/owner");
  const realRequire = owner.requireOwnerSession;
  mock.module("../src/auth/owner", () => ({
    ...owner,
    requireOwnerSession: (opts: { allowDevNoAuth: boolean }): MiddlewareHandler => {
      const real = realRequire(opts) as unknown as MiddlewareHandler;
      return async (c: Context, next: Next) => {
        if (getCookie(c, "aoc_session") === "test-owner-session-cookie") {
          c.set("ownerUser", { id: "00000000-0000-4000-8000-000000000001", username: "owner" });
          await next();
          return;
        }
        return real(c, next);
      };
    },
  }));

  const { exchangeWallFields } = await import("../src/exchange/service");
  const builder = await import("../src/wall/builder");
  realWallBuilder = builder.buildWallSnapshot;
  mock.module("../src/wall/builder", () => ({
    ...builder,
    buildWallSnapshot: async (seq?: number): Promise<WallSnapshot> => {
      const now = Date.now();
      return { ...fakeWall.snapshot, serverTime: now, seq: seq ?? 1, ...exchangeWallFields(now) };
    },
  }));

  loaded = await import("../src/app");
  return loaded.app;
}

// ---------------------------------------------------------------------------
// A fake Backplane Exchange server that records every request it receives
// ---------------------------------------------------------------------------

export interface RecordedRequest {
  method: string;
  path: string;
  search: string;
  authorization: string | null;
  body: string;
}

export interface FakeBackplane {
  url: string;
  requests: RecordedRequest[];
  consultations: unknown[];
  /** When set, the list response body verbatim (raw JSON text, e.g. with `__proto__` keys). */
  rawList: string | null;
  listStatus: number;
  decision: (id: string, body: unknown) => { status: number; body: unknown };
  stop: () => void;
}

export function startFakeBackplane(): FakeBackplane {
  const fake: FakeBackplane = {
    url: "",
    requests: [],
    consultations: [],
    rawList: null,
    listStatus: 200,
    decision: () => ({ status: 200, body: { state: "answered" } }),
    stop: () => server.stop(true),
  };
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(req) {
      const url = new URL(req.url);
      const body = await req.text();
      fake.requests.push({
        method: req.method,
        path: url.pathname,
        search: url.search,
        authorization: req.headers.get("authorization"),
        body,
      });
      if (req.method === "GET" && url.pathname === "/v1/exchange/consultations") {
        if (fake.listStatus !== 200) {
          // Like a careless upstream: the error body echoes the credential it was sent.
          return Response.json({ error: `down; got ${req.headers.get("authorization")}` }, { status: fake.listStatus });
        }
        if (fake.rawList !== null) {
          return new Response(fake.rawList, { headers: { "content-type": "application/json" } });
        }
        return Response.json({ consultations: fake.consultations, cursor: "c-1" });
      }
      const m = /^\/v1\/exchange\/consultations\/([^/]+)\/decision$/.exec(url.pathname);
      if (req.method === "POST" && m) {
        const out = fake.decision(decodeURIComponent(m[1]!), JSON.parse(body || "null"));
        return Response.json(out.body, { status: out.status });
      }
      return Response.json({ error: "not found" }, { status: 404 });
    },
  });
  fake.url = `http://127.0.0.1:${server.port}`;
  return fake;
}

/** A consultation as Backplane's `GET /v1/exchange/consultations` returns it (snake_case). */
export function wireConsultation(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: "0b6c9a52-6f1e-4c55-9a7e-3d1c2b4a5e6f",
    request_id: "r1",
    display_id: "BP-81",
    kind: "resource_selection",
    state: "open",
    question: "Which Windows machine should handle this investigation?",
    reason: "Both have the checkout; one is behind and the other is busy.",
    options: [
      { key: "a", label: "build1", summary: "Current revision; machine under heavy load", workspace_ref: "ws-build1" },
      { key: "b", label: "workstation", summary: "Idle; 14 commits behind", workspace_ref: "ws-workstation" },
    ],
    recommendation: "a",
    recommendation_reason: "Current source; a read-only session adds little load.",
    request: { id: "r1", title: "Legacy rounding behavior for the Rust port", status: "waiting", origin: "MacBook Pro / backplane-demo" },
    candidates: [
      { workspace_ref: "ws-build1", device_name: "build1", revision: "abc1234", behind_by: 0, observation: { cpuPct: 85, sessionCount: 3, activity: "busy" } },
      { workspace_ref: "ws-workstation", device_name: "workstation", revision: "def5678", behind_by: 14, observation: { cpu_pct: 4, session_count: 0, activity: "idle" } },
    ],
    revision: 1,
    expires_at: new Date(Date.now() + 15 * 60_000).toISOString(),
    created_at: new Date(Date.now() - 60_000).toISOString(),
    ...over,
  };
}
