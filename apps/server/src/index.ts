import type {
  EventBatchRequest,
  EventBatchResponse,
  EventEnvelope,
  EventIngestResult,
  ProtocolVersion,
  SnapshotResponse,
  TelemetrySnapshot,
} from "@aoc/protocol";
import { and, eq, isNull } from "drizzle-orm";
import { Hono } from "hono";
import { cors } from "hono/cors";
import { streamSSE } from "hono/streaming";
import {
  type ResolvedRegistration,
  requireObserverSignature,
} from "./auth/signature";
import { db } from "./db";
import { observerRegistrations, telemetryEvents } from "./db/schema";
import {
  applyEventInTx,
  applySnapshotInTx,
  commitBatchRuntimeScratch,
  createBatchRuntimeScratch,
  runConnectivityAndAgingSweep,
} from "./projection/engine";
import { runtime } from "./state/runtime";
import { buildWallSnapshot } from "./wall/builder";
import { SSE_HEARTBEAT_INTERVAL_MS, wallBroadcaster } from "./wall/sse";

const PROTOCOL_VERSION: ProtocolVersion = { major: 1, minor: 0 };

const port = Number(process.env.PORT ?? 3001);
const hostname = process.env.HOST ?? "127.0.0.1";
const audience = (
  process.env.AOC_AUDIENCE ?? `http://${hostname}:${port}`
).replace(/\/+$/, "");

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
]);

const VALID_PROVIDERS = new Set<string>(["claude_code", "codex"]);

async function resolveApprovedRegistration(
  regId: string,
): Promise<ResolvedRegistration | null> {
  if (!UUID_RE.test(regId)) return null;
  const rows = await db
    .select({
      id: observerRegistrations.id,
      machineId: observerRegistrations.machineId,
      pubkey: observerRegistrations.pubkey,
    })
    .from(observerRegistrations)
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
    machineId: row.machineId,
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
      typeof sess.provider !== "string" ||
      !VALID_PROVIDERS.has(sess.provider) ||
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

export const app = new Hono();

app.use("/api/*", cors());

const telemetryAuth = requireObserverSignature({
  mode: "telemetry",
  audience,
  resolveRegistration: resolveApprovedRegistration,
});

app.get("/api/v1/health", (c) => {
  return c.json({
    status: "ok",
    protocol: PROTOCOL_VERSION,
    serverTime: new Date().toISOString(),
  });
});

app.get("/api/v1/wall", async (c) => {
  const seq = runtime.currentSeq() || runtime.nextSeq();
  const snapshot = await buildWallSnapshot(seq);
  return c.json(snapshot);
});

app.get("/api/v1/stream", (c) => {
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

app.post("/api/v1/telemetry/events", telemetryAuth, async (c) => {
  const reg = c.get("observerRegistration");
  if (!reg) {
    return c.json(
      { error: "UNAUTHORIZED", message: "Missing registration identity" },
      401,
    );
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

      await applyEventInTx(tx, reg.machineId, event, serverNow, scratch);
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

  const serverNow = new Date();
  await db.transaction(async (tx) => {
    await applySnapshotInTx(
      tx,
      reg.machineId,
      reg.registrationId,
      body,
      serverNow,
    );
  });

  wallBroadcaster.notifyChange();

  const response: SnapshotResponse = {
    received_at: serverNow.toISOString(),
  };
  return c.json(response);
});

// Boot hydration + 1 s internal sweep for machine connectivity & 8 h your_move aging
void runtime.hydrateActivityFromDb().catch((err) => {
  console.error("[aoc-server] Failed to hydrate activity buckets:", err);
});

let sweeping = false;
setInterval(async () => {
  if (sweeping) return;
  sweeping = true;
  try {
    const changed = await runConnectivityAndAgingSweep();
    if (changed) {
      wallBroadcaster.notifyChange();
    }
  } catch (err) {
    console.error("[aoc-server] Sweep error:", err);
  } finally {
    sweeping = false;
  }
}, 1_000);

console.log(
  `[aoc-server] listening on http://${hostname}:${port} (audience=${audience}, streamId=${runtime.streamId})`,
);

export default {
  port,
  hostname,
  idleTimeout: 0,
  fetch: app.fetch,
};
