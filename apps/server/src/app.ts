import { existsSync, statSync } from "node:fs";
import { join, resolve, sep } from "node:path";
import type {
  EventBatchRequest,
  EventBatchResponse,
  EventEnvelope,
  EventIngestResult,
  MachineConnectivity,
  Os,
  ProtocolVersion,
  SnapshotResponse,
  TelemetrySnapshot,
} from "@aoc/protocol";
import { and, eq, inArray, isNull } from "drizzle-orm";
import { Hono } from "hono";
import { cors } from "hono/cors";
import { streamSSE } from "hono/streaming";
import {
  authenticateOwnerPassword,
  clearSessionCookie,
  createWebSession,
  destroyWebSessionFromRequest,
  isDevNoAuthEnabled,
  OWNER_USERNAME,
  type OwnerUser,
  requireOwnerSession,
  resolveWebSessionFromRequest,
  setSessionCookie,
  waitForOwnerBootstrap,
} from "./auth/owner";
import {
  type ObserverIdentity,
  type ResolvedRegistration,
  requireObserverSignature,
} from "./auth/signature";
import { db } from "./db";
import {
  enrollmentRequests,
  machines,
  observerRegistrations,
  telemetryEvents,
} from "./db/schema";
import {
  approveEnrollmentRequest,
  EnrollmentHttpError,
  getEnrollmentStatus,
  issueEnrollmentChallenge,
  listAdminEnrollments,
  rejectEnrollmentRequest,
  submitEnrollmentRequest,
  VALID_ENROLLMENT_STATUSES,
  validateRustdeskIdInput,
} from "./enrollment/service";
import {
  applyEventInTx,
  applySnapshotInTx,
  commitBatchRuntimeScratch,
  createBatchRuntimeScratch,
  dismissYourMove,
} from "./projection/engine";
import { isProvider } from "./providers";
import { runtime } from "./state/runtime";
import {
  agentCountsFor,
  fleetMetrics,
  machineHistory,
  parseRange,
  parseTz,
  recordSnapshotSample,
} from "./metrics/store";
import { buildWallSnapshot } from "./wall/builder";
import { accountPlan, cleanStatus, recordSwitch, switchLine, warnings, type StoredSnapshot } from "./quota/accounts";
import { quotaEnabled } from "./quota/config";
import { isSwitchProvider } from "./quota/ranking";
import { noteReadings } from "./quota/planning";
import { cleanReadings, quotaHistory, recordQuotas, retireMissingLogins } from "./quota/store";
import {
  getAccountsUsage,
  parseWeeksParam,
  validateUsageTokensPayload,
} from "./usage/store";
import {
  getSubscription as getPushSubscription,
  getVapid,
  removeSubscription as removePushSubscription,
  saveSubscription as savePushSubscription,
  sendTest as sendPushTest,
} from "./push/notifier";
import { SSE_HEARTBEAT_INTERVAL_MS, wallBroadcaster } from "./wall/sse";
import { requireServiceToken } from "./auth/service-token";
import { registerExchangeAnswerRoute } from "./exchange/answer-route";
import { projectObservations } from "./observations/projection";
import { registerFleetRoutes } from "./messages/routes";
import { registerWorkspaceRoutes } from "./workspaces";
import { exchangeMessages } from "./messages/store";

const PROTOCOL_VERSION: ProtocolVersion = { major: 1, minor: 0 };

export const port = Number(process.env.PORT ?? 3001);
export const hostname = (process.env.HOST ?? "127.0.0.1").trim();
export const audience = (
  process.env.AOC_AUDIENCE ?? `http://${hostname}:${port}`
)
  .trim()
  .replace(/\/+$/, "");

const UUID_RE =
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

const KNOWN_EVENT_TYPES = new Set<string>([
  "observer.started",
  "observer.gap",
  "session.started",
  "session.ended",
  "turn.started",
  "turn.completed",
  "turn.failed",
  "turn.interrupted",
  "tool.started",
  "tool.completed",
  "tool.failed",
  "tool.batch_completed",
  "permission.requested",
  "subagent.started",
  "subagent.completed",
  "signal.raised",
  "signal.cleared",
  "session.background",
  "session.context",
  "usage.tokens",
]);

const SESSION_REQUIRED_TYPES = new Set<string>([
  "session.started",
  "session.ended",
  "turn.started",
  "turn.completed",
  "turn.failed",
  "turn.interrupted",
  "tool.started",
  "tool.completed",
  "tool.failed",
  "tool.batch_completed",
  "permission.requested",
  "subagent.started",
  "subagent.completed",
  "session.background",
  "session.context",
]);

async function resolveApprovedRegistration(
  regId: string,
): Promise<ResolvedRegistration | null> {
  if (!UUID_RE.test(regId)) return null;
  const rows = await db
    .select({
      id: observerRegistrations.id,
      machineId: observerRegistrations.machineId,
      role: machines.role,
      installationId: observerRegistrations.installationId,
      pubkey: observerRegistrations.pubkey,
    })
    .from(observerRegistrations)
    .innerJoin(machines, eq(machines.id, observerRegistrations.machineId))
    .where(
      and(
        eq(observerRegistrations.id, regId),
        eq(observerRegistrations.status, "approved"),
        isNull(observerRegistrations.revokedAt),
      ),
    )
    .limit(1);

  const row = rows[0];
  if (!row) return null;
  return {
    registrationId: row.id,
    role: row.role,
    machineId: row.machineId,
    installationId: row.installationId,
    pubkey: row.pubkey,
  };
}

function validateEventEnvelope(raw: unknown): {
  ok: true;
  event: EventEnvelope;
} | {
  ok: false;
  eventId: string;
  reason: string;
} {
  if (!raw || typeof raw !== "object") {
    return { ok: false, eventId: "", reason: "event must be an object" };
  }
  const ev = raw as Record<string, unknown>;
  const eventId = typeof ev.event_id === "string" ? ev.event_id : "";

  if (ev.v !== 1) {
    return { ok: false, eventId, reason: "unsupported envelope version" };
  }
  if (!eventId) {
    return { ok: false, eventId: "", reason: "missing event_id" };
  }
  if (typeof ev.stream_id !== "string" || !ev.stream_id) {
    return { ok: false, eventId, reason: "missing stream_id" };
  }
  if (
    typeof ev.seq !== "number" ||
    !Number.isSafeInteger(ev.seq) ||
    ev.seq < 0
  ) {
    return { ok: false, eventId, reason: "invalid seq" };
  }
  if (
    typeof ev.occurred_at !== "string" ||
    Number.isNaN(Date.parse(ev.occurred_at))
  ) {
    return { ok: false, eventId, reason: "invalid occurred_at timestamp" };
  }
  if (typeof ev.type !== "string" || !KNOWN_EVENT_TYPES.has(ev.type)) {
    return {
      ok: false,
      eventId,
      reason: `unknown event type: ${String(ev.type)}`,
    };
  }
  if (!ev.source || typeof ev.source !== "object") {
    return { ok: false, eventId, reason: "missing source" };
  }
  if (ev.payload === null || typeof ev.payload !== "object") {
    return { ok: false, eventId, reason: "missing payload object" };
  }

  if (ev.session !== null && ev.session !== undefined) {
    if (typeof ev.session !== "object") {
      return { ok: false, eventId, reason: "invalid session reference" };
    }
    const sess = ev.session as Record<string, unknown>;
    if (
      !isProvider(sess.provider) ||
      typeof sess.id !== "string" ||
      !sess.id
    ) {
      return {
        ok: false,
        eventId,
        reason: "invalid session provider or id",
      };
    }
  } else if (SESSION_REQUIRED_TYPES.has(ev.type)) {
    return {
      ok: false,
      eventId,
      reason: `event type ${ev.type} requires session`,
    };
  }

  if (ev.type === "usage.tokens") {
    const check = validateUsageTokensPayload(ev.payload);
    if (!check.ok) {
      return { ok: false, eventId, reason: check.reason };
    }
  }

  return { ok: true, event: raw as EventEnvelope };
}

function validateSnapshot(raw: unknown): raw is TelemetrySnapshot {
  if (!raw || typeof raw !== "object") return false;
  const s = raw as Record<string, unknown>;
  if (s.v !== 1) return false;
  if (typeof s.stream_id !== "string" || !s.stream_id) return false;
  if (
    typeof s.reconciled_through_seq !== "number" ||
    !Number.isSafeInteger(s.reconciled_through_seq) ||
    s.reconciled_through_seq < 0
  ) {
    return false;
  }
  if (typeof s.taken_at !== "string" || Number.isNaN(Date.parse(s.taken_at))) {
    return false;
  }
  if (!s.heartbeat || typeof s.heartbeat !== "object") return false;
  if (!Array.isArray(s.coverage)) return false;
  if (!s.sessions || typeof s.sessions !== "object") return false;
  if (!s.outbox || typeof s.outbox !== "object") return false;
  return true;
}

type AppVariables = {
  ownerUser?: OwnerUser;
  ownerSessionExpiresAt?: Date;
  observerIdentity?: ObserverIdentity;
  observerRegistration?: ResolvedRegistration;
};

export const app = new Hono<{ Variables: AppVariables }>();

app.use(
  "/api/*",
  cors({
    origin: (origin) => origin ?? "*",
    credentials: true,
  }),
);

const telemetryAuth = requireObserverSignature({
  mode: "telemetry",
  audience,
  resolveRegistration: resolveApprovedRegistration,
});

const enrollmentAuth = requireObserverSignature({
  mode: "enrollment",
  audience,
});

const dashboardReadAuth = requireOwnerSession({ allowDevNoAuth: true });
const adminAuth = requireOwnerSession({ allowDevNoAuth: false });

// ---------------------------------------------------------------------------
// Public health
// ---------------------------------------------------------------------------

app.get("/api/v1/health", (c) => {
  return c.json({
    status: "ok",
    protocol: PROTOCOL_VERSION,
    serverTime: new Date().toISOString(),
  });
});

// ---------------------------------------------------------------------------
// Owner authentication (HTTP-only, SameSite=Strict cookie backed by web_sessions)
// ---------------------------------------------------------------------------

app.post("/api/v1/auth/login", async (c) => {
  const configured = await waitForOwnerBootstrap();
  if (!configured) {
    return c.json(
      {
        error: "AUTH_NOT_CONFIGURED",
        message: "AOC_OWNER_PASSWORD is not configured on the server",
      },
      503,
    );
  }

  let body: Record<string, unknown>;
  try {
    body = (await c.req.json()) as Record<string, unknown>;
  } catch {
    return c.json({ error: "BAD_REQUEST", message: "Invalid JSON body" }, 400);
  }

  if (
    typeof body?.username === "string" &&
    body.username.trim() !== "" &&
    body.username.trim() !== OWNER_USERNAME
  ) {
    return c.json(
      { error: "INVALID_CREDENTIALS", message: "Invalid credentials" },
      401,
    );
  }

  const password = typeof body?.password === "string" ? body.password : "";
  if (!password) {
    return c.json(
      { error: "BAD_REQUEST", message: "Password is required" },
      400,
    );
  }

  const user = await authenticateOwnerPassword(password);
  if (!user) {
    return c.json(
      { error: "INVALID_CREDENTIALS", message: "Invalid credentials" },
      401,
    );
  }

  const { token, expiresAt } = await createWebSession(user.id);
  setSessionCookie(c, token, audience);

  return c.json({
    authenticated: true,
    user,
    expiresAt: expiresAt.getTime(),
  });
});

app.post("/api/v1/auth/logout", async (c) => {
  await destroyWebSessionFromRequest(c);
  clearSessionCookie(c, audience);
  return c.json({ ok: true });
});

app.get("/api/v1/auth/me", async (c) => {
  const session = await resolveWebSessionFromRequest(c);
  const devNoAuth = isDevNoAuthEnabled();
  if (!session) {
    return c.json(
      {
        authenticated: false,
        devNoAuth,
        error: "UNAUTHORIZED",
        message: "Not authenticated",
      },
      401,
    );
  }
  return c.json({
    authenticated: true,
    user: session.user,
    expiresAt: session.expiresAt.getTime(),
    devNoAuth,
  });
});

// ---------------------------------------------------------------------------
// Dashboard read routes (protected by owner session; AOC_DEV_NO_AUTH=1 skips reads only)
// ---------------------------------------------------------------------------

app.get("/api/v1/wall", dashboardReadAuth, async (c) => {
  const seq = runtime.currentSeq() || runtime.nextSeq();
  const snapshot = await buildWallSnapshot(seq);
  return c.json(snapshot);
});

// Machine utilization history (contract: packages/protocol/src/metrics.ts).

app.get("/api/v1/metrics/machines/:machineId", dashboardReadAuth, async (c) => {
  const machineId = c.req.param("machineId");
  const range = parseRange(c.req.query("range"));
  if (!UUID_RE.test(machineId) || !range) {
    return c.json({ error: "BAD_REQUEST", message: "Unknown machine or range" }, 400);
  }
  return c.json(await machineHistory(machineId, range, await parseTz(c.req.query("tz"))));
});

app.get("/api/v1/metrics/fleet", dashboardReadAuth, async (c) => {
  const range = parseRange(c.req.query("range"));
  if (!range) return c.json({ error: "BAD_REQUEST", message: "Unknown range" }, 400);
  return c.json(await fleetMetrics(range, await parseTz(c.req.query("tz"))));
});

app.get("/api/v1/metrics/quotas", dashboardReadAuth, async (c) => {
  const range = parseRange(c.req.query("range"));
  if (!range) return c.json({ error: "BAD_REQUEST", message: "Unknown range" }, 400);
  return c.json(await quotaHistory(range));
});

app.get("/api/v1/usage/accounts", dashboardReadAuth, async (c) => {
  const weeks = parseWeeksParam(c.req.query("weeks"));
  if (weeks === null) {
    return c.json({ error: "BAD_REQUEST", message: "weeks must be a positive integer" }, 400);
  }
  return c.json(await getAccountsUsage(weeks));
});

app.get("/api/v1/stream", dashboardReadAuth, (c) => {
  c.header("Cache-Control", "no-cache");
  c.header("X-Accel-Buffering", "no");

  return streamSSE(c, async (stream) => {
    let closed = false;

    const sendEvent = async (event: string, data: string) => {
      if (closed) return;
      await stream.writeSSE({ event, data });
    };

    const client = wallBroadcaster.addClient(sendEvent);
    stream.onAbort(() => {
      closed = true;
      wallBroadcaster.removeClient(client);
    });

    try {
      // Initial snapshot immediately on connect
      const initialSeq = runtime.currentSeq() || runtime.nextSeq();
      const initialSnapshot = await buildWallSnapshot(initialSeq);
      await sendEvent("snapshot", JSON.stringify(initialSnapshot));

      // Heartbeat every 2 s (`protocol-v0.md` §8)
      while (!closed) {
        await stream.sleep(SSE_HEARTBEAT_INTERVAL_MS);
        if (closed) break;
        await sendEvent("heartbeat", wallBroadcaster.buildHeartbeatPayload());
      }
    } catch {
      // Connection closed
    } finally {
      closed = true;
      wallBroadcaster.removeClient(client);
    }
  });
});

// ---------------------------------------------------------------------------
// Phone notifications (Web Push). Owner-only; the subscription endpoint identifies a device.
// ---------------------------------------------------------------------------

function pushEndpointOf(body: unknown): string | null {
  const endpoint = (body as { endpoint?: unknown } | null)?.endpoint;
  if (typeof endpoint !== "string" || endpoint.length > 2048) return null;
  try {
    return new URL(endpoint).protocol === "https:" ? endpoint : null;
  } catch {
    return null;
  }
}

app.get("/api/v1/push/key", adminAuth, async (c) => {
  const keys = await getVapid();
  return c.json({ publicKey: keys.publicKey });
});

app.post("/api/v1/push/subscribe", adminAuth, async (c) => {
  let body: {
    subscription?: { endpoint?: unknown; keys?: { p256dh?: unknown; auth?: unknown } };
    yourMove?: unknown;
    missing?: unknown;
    quota?: unknown;
  };
  try {
    body = await c.req.json();
  } catch {
    return c.json({ error: "BAD_REQUEST", message: "Invalid JSON body" }, 400);
  }
  const endpoint = pushEndpointOf(body.subscription);
  const p256dh = body.subscription?.keys?.p256dh;
  const auth = body.subscription?.keys?.auth;
  if (!endpoint || typeof p256dh !== "string" || typeof auth !== "string") {
    return c.json({ error: "BAD_REQUEST", message: "Missing push subscription" }, 400);
  }
  await savePushSubscription({
    endpoint,
    keys: { p256dh, auth },
    yourMove: body.yourMove === true,
    missing: body.missing !== false,
    quota: body.quota !== false,
    userAgent: c.req.header("user-agent") ?? null,
  });
  return c.json({ ok: true });
});

app.post("/api/v1/push/status", adminAuth, async (c) => {
  const endpoint = pushEndpointOf(await c.req.json().catch(() => null));
  if (!endpoint) return c.json({ error: "BAD_REQUEST", message: "Missing endpoint" }, 400);
  const sub = await getPushSubscription(endpoint);
  return c.json({
    subscribed: sub !== null,
    yourMove: sub?.yourMove ?? false,
    missing: sub?.missing ?? true,
    quota: sub?.quota ?? true,
  });
});

app.post("/api/v1/push/unsubscribe", adminAuth, async (c) => {
  const endpoint = pushEndpointOf(await c.req.json().catch(() => null));
  if (!endpoint) return c.json({ error: "BAD_REQUEST", message: "Missing endpoint" }, 400);
  await removePushSubscription(endpoint);
  return c.json({ ok: true });
});

app.post("/api/v1/push/test", adminAuth, async (c) => {
  const endpoint = pushEndpointOf(await c.req.json().catch(() => null));
  if (!endpoint) return c.json({ error: "BAD_REQUEST", message: "Missing endpoint" }, 400);
  const ok = await sendPushTest(endpoint);
  return c.json({ ok }, ok ? 200 : 502);
});

// ---------------------------------------------------------------------------
// Wall actions (owner-only)
// ---------------------------------------------------------------------------

// Dismiss a Your move: the turn is done with as far as the owner is concerned (e.g. an archived
// Codex chat nobody can prompt again). The session counts as Idle right away instead of aging
// out after AOC_YOUR_MOVE_IDLE_MS. `:id` is the wall's AttentionItem id (the condition id).

/**
 * Postgres lock not available (55P03, from dismissal's NOWAIT), deadlock (40P01) or
 * serialization failure (40001), possibly wrapped by Drizzle.
 */
function isRetryableTxError(err: unknown): boolean {
  for (let e: unknown = err, depth = 0; e && depth < 5; depth++) {
    const code = (e as { code?: unknown }).code;
    if (code === "55P03" || code === "40P01" || code === "40001") return true;
    e = (e as { cause?: unknown }).cause;
  }
  return false;
}

const DISMISS_RETRY_DELAYS_MS = [25, 50, 100, 200, 400, 800];

app.post("/api/v1/attention/:id/dismiss", adminAuth, async (c) => {
  const id = c.req.param("id");
  if (!UUID_RE.test(id)) {
    return c.json({ error: "NOT_FOUND", message: "No open attention item with that id" }, 404);
  }
  let result: Awaited<ReturnType<typeof dismissYourMove>> | undefined;
  for (let attempt = 0; ; attempt++) {
    try {
      result = await dismissYourMove(db, id, new Date());
      break;
    } catch (err) {
      if (!isRetryableTxError(err)) throw err;
      const delay = DISMISS_RETRY_DELAYS_MS[attempt];
      if (delay === undefined) {
        return c.json({ error: "BUSY", message: "Couldn't dismiss right now; try again" }, 503);
      }
      await new Promise((r) => setTimeout(r, delay));
    }
  }
  if (result.outcome === "not_found") {
    return c.json({ error: "NOT_FOUND", message: "No open attention item with that id" }, 404);
  }
  if (result.outcome === "wrong_tier") {
    return c.json(
      { error: "CONFLICT", message: `Only Your move items can be dismissed (this one is ${result.tier})` },
      409,
    );
  }
  wallBroadcaster.notifyChange();
  return c.json({
    ok: true,
    dismissed: result.conditionIds,
    sessionId: result.sessionId,
    sessionState: result.sessionState,
  });
});

// ---------------------------------------------------------------------------
// Observer enrollment routes (spec §5.3)
// ---------------------------------------------------------------------------

app.post("/api/v1/enrollment/challenges", (c) => {
  const challenge = issueEnrollmentChallenge();
  return c.json(challenge);
});

app.post("/api/v1/enrollment/requests", enrollmentAuth, async (c) => {
  const identity = c.get("observerIdentity");
  if (!identity || identity.mode !== "enrollment") {
    return c.json(
      { error: "UNAUTHORIZED", message: "Missing enrollment signature identity" },
      401,
    );
  }

  let body: unknown;
  try {
    body = await c.req.json();
  } catch {
    return c.json({ error: "BAD_REQUEST", message: "Invalid JSON body" }, 400);
  }

  try {
    const result = await submitEnrollmentRequest({
      installId: identity.installId,
      pubkey: identity.pubkey,
      rawBody: body,
    });
    if (result.pendingChanged) {
      wallBroadcaster.notifyChange();
    }
    return c.json(result.response, result.statusCode);
  } catch (err) {
    if (err instanceof EnrollmentHttpError) {
      if (err.pendingChanged) {
        wallBroadcaster.notifyChange();
      }
      return c.json({ error: err.code, message: err.message }, err.status);
    }
    throw err;
  }
});

app.get("/api/v1/enrollment/requests/:id/status", enrollmentAuth, async (c) => {
  const identity = c.get("observerIdentity");
  if (!identity || identity.mode !== "enrollment") {
    return c.json(
      { error: "UNAUTHORIZED", message: "Missing enrollment signature identity" },
      401,
    );
  }

  try {
    const result = await getEnrollmentStatus({
      requestId: c.req.param("id"),
      installId: identity.installId,
      pubkey: identity.pubkey,
    });
    if (result.pendingChanged) {
      wallBroadcaster.notifyChange();
    }
    return c.json(result.response);
  } catch (err) {
    if (err instanceof EnrollmentHttpError) {
      if (err.pendingChanged) {
        wallBroadcaster.notifyChange();
      }
      return c.json({ error: err.code, message: err.message }, err.status);
    }
    throw err;
  }
});

// ---------------------------------------------------------------------------
// Admin routes (ALWAYS protected by real owner session; never skipped by AOC_DEV_NO_AUTH)
// ---------------------------------------------------------------------------

app.use("/api/v1/admin/*", adminAuth);

app.get("/api/v1/admin/enrollment", async (c) => {
  const statusQuery = c.req.query("status");
  if (statusQuery && !VALID_ENROLLMENT_STATUSES.has(statusQuery)) {
    return c.json(
      { error: "BAD_REQUEST", message: `Invalid status filter: ${statusQuery}` },
      400,
    );
  }

  const result = await listAdminEnrollments({ status: statusQuery });
  if (result.pendingChanged) {
    wallBroadcaster.notifyChange();
  }
  return c.json(result.items);
});

app.post("/api/v1/admin/enrollment/:id/approve", async (c) => {
  const ownerUser = c.get("ownerUser");
  if (!ownerUser) {
    return c.json(
      { error: "UNAUTHORIZED", message: "Owner login required" },
      401,
    );
  }

  let body: unknown;
  try {
    body = await c.req.json();
  } catch {
    return c.json({ error: "BAD_REQUEST", message: "Invalid JSON body" }, 400);
  }

  try {
    const approved = await approveEnrollmentRequest({
      requestId: c.req.param("id"),
      ownerUserId: ownerUser.id,
      rawBody: body,
    });
    wallBroadcaster.notifyChange();
    return c.json(approved);
  } catch (err) {
    if (err instanceof EnrollmentHttpError) {
      if (err.pendingChanged) {
        wallBroadcaster.notifyChange();
      }
      return c.json({ error: err.code, message: err.message }, err.status);
    }
    throw err;
  }
});

app.post("/api/v1/admin/enrollment/:id/reject", async (c) => {
  const ownerUser = c.get("ownerUser");
  if (!ownerUser) {
    return c.json(
      { error: "UNAUTHORIZED", message: "Owner login required" },
      401,
    );
  }

  try {
    const rejected = await rejectEnrollmentRequest({
      requestId: c.req.param("id"),
      ownerUserId: ownerUser.id,
    });
    wallBroadcaster.notifyChange();
    return c.json(rejected);
  } catch (err) {
    if (err instanceof EnrollmentHttpError) {
      if (err.pendingChanged) {
        wallBroadcaster.notifyChange();
      }
      return c.json({ error: err.code, message: err.message }, err.status);
    }
    throw err;
  }
});

app.post("/api/v1/admin/collectors/:id/revoke", async (c) => {
  const id = c.req.param("id");
  if (!UUID_RE.test(id)) return c.json({ error: "BAD_REQUEST" }, 400);
  const now = new Date();
  const revoked = await db.transaction(async (tx) => {
    const [collector] = await tx.select({ id: machines.id }).from(machines)
      .where(and(eq(machines.id, id), eq(machines.role, "collector"))).for("update");
    if (!collector) return false;
    const regs = await tx.update(observerRegistrations)
      .set({ status: "revoked", revokedAt: now, updatedAt: now })
      .where(and(eq(observerRegistrations.machineId, id), eq(observerRegistrations.status, "approved")))
      .returning({ requestId: observerRegistrations.enrollmentRequestId });
    if (regs.length === 0) return false;
    const ids = regs.flatMap((r) => r.requestId ? [r.requestId] : []);
    await tx.update(enrollmentRequests).set({ status: "revoked", updatedAt: now })
      .where(inArray(enrollmentRequests.id, ids));
    await retireMissingLogins(tx, id, []);
    return true;
  });
  if (!revoked) return c.json({ error: "NOT_FOUND" }, 404);
  wallBroadcaster.notifyChange();
  return c.json({ revoked: true });
});

app.patch("/api/v1/admin/machines/:id", async (c) => {
  const machineId = c.req.param("id");
  if (!UUID_RE.test(machineId)) {
    return c.json({ error: "NOT_FOUND", message: "Machine not found" }, 404);
  }

  let rawBody: unknown;
  try {
    rawBody = await c.req.json();
  } catch {
    return c.json({ error: "BAD_REQUEST", message: "Invalid JSON body" }, 400);
  }

  if (!rawBody || typeof rawBody !== "object") {
    return c.json(
      { error: "BAD_REQUEST", message: "Body must be a JSON object" },
      400,
    );
  }

  const body = rawBody as Record<string, unknown>;
  const hasName = Object.prototype.hasOwnProperty.call(body, "name");
  const hasRustdesk = Object.prototype.hasOwnProperty.call(body, "rustdeskId");
  const hasOfflineSilenced = Object.prototype.hasOwnProperty.call(body, "offlineSilenced");

  if (!hasName && !hasRustdesk && !hasOfflineSilenced) {
    return c.json(
      {
        error: "BAD_REQUEST",
        message: "Provide at least one of name, rustdeskId or offlineSilenced",
      },
      400,
    );
  }

  const updates: {
    alias?: string;
    rustdeskId?: string | null;
    offlineSilenced?: boolean;
    updatedAt: Date;
  } = { updatedAt: new Date() };

  if (hasName) {
    if (typeof body.name !== "string") {
      return c.json(
        { error: "BAD_REQUEST", message: "name must be a string" },
        400,
      );
    }
    const trimmed = body.name.trim();
    if (trimmed.length === 0 || trimmed.length > 64) {
      return c.json(
        { error: "BAD_REQUEST", message: "name must be 1..64 characters" },
        400,
      );
    }
    updates.alias = trimmed;
  }

  if (hasRustdesk) {
    const rdCheck = validateRustdeskIdInput(body.rustdeskId);
    if (!rdCheck.ok) {
      return c.json(
        { error: "INVALID_RUSTDESK_ID", message: rdCheck.message },
        400,
      );
    }
    updates.rustdeskId = rdCheck.value;
  }

  if (hasOfflineSilenced) {
    if (typeof body.offlineSilenced !== "boolean") {
      return c.json(
        { error: "BAD_REQUEST", message: "offlineSilenced must be a boolean" },
        400,
      );
    }
    updates.offlineSilenced = body.offlineSilenced;
  }

  const updatedRows = await db
    .update(machines)
    .set(updates)
    .where(eq(machines.id, machineId))
    .returning();

  const updated = updatedRows[0];
  if (!updated) {
    return c.json({ error: "NOT_FOUND", message: "Machine not found" }, 404);
  }

  wallBroadcaster.notifyChange();

  return c.json({
    machineId: updated.id,
    name: updated.alias,
    os: updated.os as Os,
    connectivity: updated.connectivity as MachineConnectivity,
    offlineSilenced: updated.offlineSilenced,
    lastHeartbeatAt: (
      updated.lastHeartbeatAt ??
      updated.lastSnapshotAt ??
      updated.createdAt
    ).getTime(),
    rustdeskId: updated.rustdeskId,
  });
});

// ---------------------------------------------------------------------------
// Authenticated observer telemetry routes
// ---------------------------------------------------------------------------

app.post("/api/v1/telemetry/events", telemetryAuth, async (c) => {
  const reg = c.get("observerRegistration");
  if (!reg) {
    return c.json(
      { error: "UNAUTHORIZED", message: "Missing registration identity" },
      401,
    );
  }

  if (reg.role === "collector") {
    return c.json({ error: "FORBIDDEN", message: "Collectors can only send snapshots" }, 403);
  }

  let body: EventBatchRequest;
  try {
    body = (await c.req.json()) as EventBatchRequest;
  } catch {
    return c.json({ error: "BAD_REQUEST", message: "Invalid JSON body" }, 400);
  }

  if (
    !body ||
    typeof body !== "object" ||
    body.v !== 1 ||
    !Array.isArray(body.events)
  ) {
    return c.json(
      {
        error: "BAD_REQUEST",
        message: "Expected { v: 1, events: EventEnvelope[] }",
      },
      400,
    );
  }

  const serverNow = new Date();
  const results = new Array<EventIngestResult>(body.events.length);
  const validEntries: Array<{ index: number; event: EventEnvelope }> = [];

  for (let i = 0; i < body.events.length; i++) {
    const check = validateEventEnvelope(body.events[i]);
    if (!check.ok) {
      results[i] = {
        event_id: check.eventId,
        status: "rejected",
        reason: check.reason,
      };
    } else {
      validEntries.push({ index: i, event: check.event });
    }
  }

  let acceptedCount = 0;
  const scratch = createBatchRuntimeScratch();

  await db.transaction(async (tx) => {
    for (const { index, event } of validEntries) {
      const inserted = await tx
        .insert(telemetryEvents)
        .values({
          registrationId: reg.registrationId,
          machineId: reg.machineId,
          eventId: event.event_id,
          streamId: event.stream_id,
          seq: event.seq,
          eventType: event.type,
          occurredAt: new Date(event.occurred_at),
          receivedAt: serverNow,
          envelope: event,
        })
        .onConflictDoNothing({
          target: [telemetryEvents.registrationId, telemetryEvents.eventId],
        })
        .returning({ id: telemetryEvents.id });

      if (inserted.length === 0) {
        results[index] = {
          event_id: event.event_id,
          status: "duplicate",
          reason: null,
        };
        continue;
      }

      await applyEventInTx(
        tx,
        reg.machineId,
        event,
        serverNow,
        scratch,
        reg.installationId,
      );
      acceptedCount += 1;
      results[index] = {
        event_id: event.event_id,
        status: "accepted",
        reason: null,
      };
    }

    await tx
      .update(observerRegistrations)
      .set({ lastSeenAt: serverNow, updatedAt: serverNow })
      .where(eq(observerRegistrations.id, reg.registrationId));
  });

  commitBatchRuntimeScratch(scratch);

  if (acceptedCount > 0) {
    wallBroadcaster.notifyChange();
  }

  const response: EventBatchResponse = {
    received_at: serverNow.toISOString(),
    results,
  };
  return c.json(response);
});

app.post("/api/v1/telemetry/snapshot", telemetryAuth, async (c) => {
  const reg = c.get("observerRegistration");
  if (!reg) {
    return c.json(
      { error: "UNAUTHORIZED", message: "Missing registration identity" },
      401,
    );
  }

  let body: unknown;
  try {
    body = await c.req.json();
  } catch {
    return c.json({ error: "BAD_REQUEST", message: "Invalid JSON body" }, 400);
  }

  if (!validateSnapshot(body)) {
    return c.json(
      { error: "BAD_REQUEST", message: "Invalid TelemetrySnapshot payload" },
      400,
    );
  }

  // Agent counts to pair with this snapshot's utilization sample (cached, seconds old).
  const collector = reg.role === "collector";
  const agents = collector ? null : await agentCountsFor(reg.machineId);
  const serverNow = new Date();
  const quotasOn = quotaEnabled();
  const status = collector ? undefined : cleanStatus(body.account_status);
  const snapshot: StoredSnapshot = { ...body, account_status: status };
  let plan: SnapshotResponse["account_plan"];
  let messages: SnapshotResponse["messages"];
  const lines: string[] = [];
  const accepted = await db.transaction(async (tx) => {
    // Revoke takes this lock first. A signature checked before we waited
    // cannot authorize a write after revocation has committed.
    const [machine] = await tx.select({ role: machines.role, previous: machines.latestSnapshot }).from(machines)
      .where(eq(machines.id, reg.machineId)).for("update");
    if (!machine || machine.role !== reg.role) return false;
    const [approved] = await tx.select({ id: observerRegistrations.id }).from(observerRegistrations)
      .where(and(
        eq(observerRegistrations.id, reg.registrationId),
        eq(observerRegistrations.machineId, reg.machineId),
        eq(observerRegistrations.status, "approved"),
        isNull(observerRegistrations.revokedAt),
      )).limit(1);
    if (!approved) return false;
    // Startup can send a heartbeat before the account worker has loaded its status.
    const previous = machine.previous?.last_account_switch_at;
    const last: NonNullable<StoredSnapshot["last_account_switch_at"]> =
      typeof previous === "string" ? {} : { ...previous };
    if (typeof previous === "string") {
      const legacy = machine.previous?.account_status;
      const move = legacy && "last_switch" in legacy ? legacy.last_switch : null;
      const provider = move && typeof move === "object" && "provider" in move ? move.provider : "claude_code";
      if (isSwitchProvider(provider)) last[provider] = previous;
    }
    for (const { provider, last_switch } of status?.providers ?? []) {
      const line = switchLine(reg.machineId, last_switch, last[provider]);
      if (line && last_switch) {
        try {
          await tx.transaction((sp) => recordSwitch(sp, reg.machineId, last_switch));
          lines.push(line);
          last[provider] = last_switch.at;
        } catch {
          console.error(`[accounts] ${provider} switch history unavailable`);
        }
      }
    }
    snapshot.last_account_switch_at = last;
    let healthy = quotasOn;
    // In a savepoint: a metrics failure must never fail the heartbeat.
    if (agents) {
      try {
        await tx.transaction((sp) => recordSnapshotSample(sp, reg.machineId, body, serverNow, agents));
      } catch (err) {
        console.error("[aoc-server] Recording utilization sample failed:", err);
      }
    }
    if (quotasOn) {
      const quotas = cleanReadings(body.quotas, serverNow);
      // A startup heartbeat, paused pass or malformed list is not a removal.
      const complete = collector && body.quotas_complete === true &&
        Array.isArray(body.quotas) && quotas.length === body.quotas.length;
      if (quotas.length > 0 || complete) {
        try {
          await tx.transaction(async (sp) => {
            await recordQuotas(sp, reg.machineId, quotas, serverNow, reg.role);
            if (complete) await retireMissingLogins(sp, reg.machineId, quotas);
          });
          if (collector) noteReadings(quotas, serverNow.getTime());
        } catch (err) {
          healthy = false;
          console.error("[aoc-server] Recording quota readings failed:", err);
        }
      }
    }
    plan = accountPlan(reg.machineId, serverNow, reg.role, healthy, status);
    snapshot.account_warnings = warnings(status, serverNow);
    await applySnapshotInTx(tx, reg.machineId, reg.registrationId, snapshot, serverNow, reg.role);
    if (!collector) {
      try {
        ({ messages } = await tx.transaction((sp) => exchangeMessages(sp, reg.machineId, body.message_results, serverNow)));
      } catch (err) {
        console.error("[messages] could not exchange messages:", err);
      }
    }
    return true;
  });
  if (!accepted) return c.json({ error: "PUBKEY_NOT_FOUND" }, 401);

  wallBroadcaster.notifyChange();

  for (const line of lines) console.log(line);
  const response: SnapshotResponse = {
    account_plan: plan,
    role: reg.role,
    received_at: serverNow.toISOString(),
    quota_enabled: quotasOn,
    messages,
  };
  return c.json(response);
});

// ---------------------------------------------------------------------------
// Backplane Exchange (M6.5). Charter exception of 2026-12-02: the AOC may forward consultation
// ANSWERS to Exchange, and nothing else. Two routes, one per direction:
// - observations: read-only machine aggregates for the router, service bearer token only;
// - the one fixed answer route, owner session only (404 when Exchange is not configured).
// There is no other Exchange or proxy route; `test/exchange-boundary.test.ts` enforces that.
// ---------------------------------------------------------------------------

app.get("/api/v1/observations", requireServiceToken(), async (c) => {
  const machine = c.req.query("machine");
  if (machine !== undefined && !UUID_RE.test(machine)) {
    return c.json({ error: "BAD_REQUEST", message: "machine must be an AOC machine id" }, 400);
  }
  const snapshot = await buildWallSnapshot(runtime.currentSeq());
  return c.json(projectObservations(snapshot, machine ?? null));
});

registerWorkspaceRoutes(app, () => wallBroadcaster.notifyChange());
registerFleetRoutes(app, telemetryAuth, () => wallBroadcaster.notifyChange());
registerExchangeAnswerRoute(app, adminAuth, () => wallBroadcaster.notifyChange());

// ---------------------------------------------------------------------------
// API 404 guard & built dashboard static serving with SPA index.html fallback
// ---------------------------------------------------------------------------

app.all("/api/*", (c) => {
  return c.json(
    { error: "NOT_FOUND", message: "API route not found" },
    404,
  );
});

export const dashboardDir = process.env.AOC_DASHBOARD_DIR
  ? resolve(process.env.AOC_DASHBOARD_DIR)
  : resolve(import.meta.dir, "../../dashboard/dist");
export const dashboardIndexPath = join(dashboardDir, "index.html");
const dashboardPrefix = dashboardDir.endsWith(sep)
  ? dashboardDir
  : `${dashboardDir}${sep}`;

app.get("*", (c) => {
  if (!existsSync(dashboardIndexPath)) {
    return c.text(
      "Dashboard build not found (run `bun run build` or use Vite dev server).",
      404,
    );
  }

  let pathname: string;
  try {
    pathname = decodeURIComponent(c.req.path);
  } catch {
    return c.text("Bad Request", 400);
  }

  const relPath = pathname.replace(/^\/+/, "");
  if (relPath.length > 0) {
    const candidate = resolve(dashboardDir, relPath);
    if (candidate.startsWith(dashboardPrefix) && existsSync(candidate)) {
      try {
        if (statSync(candidate).isFile()) {
          const isHashedAsset = pathname.startsWith("/assets/");
          return new Response(Bun.file(candidate), {
            headers: {
              "Cache-Control": isHashedAsset
                ? "public, max-age=31536000, immutable"
                : "no-cache",
            },
          });
        }
      } catch {
        // Fall through to SPA / 404 handling
      }
    }

    if (pathname.startsWith("/assets/")) {
      return c.text("Not Found", 404);
    }
  }

  return new Response(Bun.file(dashboardIndexPath), {
    headers: {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "no-cache",
    },
  });
});
