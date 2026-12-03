/**
 * The AOC's one write path to Backplane Exchange (M6.5, charter exception of 2026-12-02):
 *
 *   POST /api/v1/exchange/consultations/:id/answer   {choice?, guidance?, defer?, revision}
 *
 * The body mirrors Exchange's decision body (spec 02 §5.2): `choice` must be one of the card's
 * option keys, `guidance` may stand alone, `defer: true` excludes a choice, and an answer with
 * none of the three is rejected.
 *
 * Owner session only. The server forwards the answer to Exchange's decision endpoint with the
 * consult credential and keeps nothing. It is not a proxy: the method, the path and the body
 * shape are fixed here, the id must be a consultation this server is showing, and no other
 * Exchange endpoint is reachable through the AOC (`test/exchange-boundary.test.ts` enumerates).
 *
 * With Exchange not configured the route answers 404 exactly like an unknown API path.
 */
import type { Hono, MiddlewareHandler } from "hono";
import { CONSULTATION_ID_RE, type DecisionInput, decisionShapeError, LIMITS, OPTION_KEY_RE } from "./client";
import { getExchange } from "./service";
import type { ClosedHow } from "./store";

export const ANSWER_ROUTE = "/api/v1/exchange/consultations/:id/answer";
const MAX_BODY_BYTES = 8_192;
const ALLOWED_KEYS = new Set(["choice", "guidance", "defer", "revision"]);

const NOT_FOUND = { error: "NOT_FOUND", message: "API route not found" } as const;

/**
 * Exactly `application/json`, optionally followed by one `charset=utf-8` parameter (bare, or in
 * matching double quotes). Case-insensitive; everything else is refused.
 */
const JSON_CONTENT_TYPE_RE = /^application\/json(?:[ \t]*;[ \t]*charset[ \t]*=[ \t]*(?:utf-8|"utf-8"))?$/i;

/** Consultation ids with an answer on its way to Exchange (a double click, two tabs). */
const inFlight = new Set<string>();

function closedMessage(how: ClosedHow): { reason: string; message: string } {
  if (how === "answered_here") return { reason: "already_answered", message: "Already answered from this AOC" };
  if (how === "deferred_here") return { reason: "already_deferred", message: "Already deferred from this AOC" };
  return {
    reason: "closed",
    message: "This question already closed in Exchange (answered elsewhere, expired or cancelled)",
  };
}

export type AnswerBody = DecisionInput;

/** Strict validation: only these keys, these types, these bounds, and the §5.2 shape rules. */
export function validateAnswerBody(raw: unknown): { ok: true; body: AnswerBody } | { ok: false; message: string } {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return { ok: false, message: "Body must be a JSON object" };
  const o = raw as Record<string, unknown>;
  for (const k of Object.keys(o)) {
    if (!ALLOWED_KEYS.has(k)) return { ok: false, message: `Unexpected field: ${k.slice(0, 40)}` };
  }
  let choice: string | null = null;
  if (o.choice !== undefined && o.choice !== null) {
    if (typeof o.choice !== "string" || !OPTION_KEY_RE.test(o.choice)) {
      return { ok: false, message: "choice must be one of the card's option keys" };
    }
    choice = o.choice;
  }
  let defer = false;
  if (o.defer !== undefined) {
    if (typeof o.defer !== "boolean") return { ok: false, message: "defer must be true or false" };
    defer = o.defer;
  }
  if (typeof o.revision !== "number" || !Number.isSafeInteger(o.revision) || o.revision < 0) {
    return { ok: false, message: "revision must be the card's revision" };
  }
  let guidance: string | null = null;
  if (o.guidance !== undefined && o.guidance !== null) {
    if (typeof o.guidance !== "string") return { ok: false, message: "guidance must be text" };
    const t = o.guidance.trim();
    if (t.length > LIMITS.guidance) return { ok: false, message: `guidance is limited to ${LIMITS.guidance} characters` };
    guidance = t.length > 0 ? t : null;
  }
  const body: AnswerBody = { choice, guidance, defer, revision: o.revision };
  const shape = decisionShapeError(body);
  if (shape) return { ok: false, message: shape.charAt(0).toUpperCase() + shape.slice(1) };
  return { ok: true, body };
}

export function registerExchangeAnswerRoute<E extends { Variables: object }>(
  app: Hono<E>,
  ownerAuth: MiddlewareHandler,
  onChange: () => void,
): void {
  // Off means the route does not exist, before any auth (same 404 as the API guard).
  const exchangeEnabled: MiddlewareHandler = async (c, next) => {
    if (!getExchange()) return c.json(NOT_FOUND, 404);
    await next();
  };

  app.post(ANSWER_ROUTE, exchangeEnabled, ownerAuth, async (c) => {
    const svc = getExchange();
    if (!svc) return c.json(NOT_FOUND, 404);

    const id = c.req.param("id");
    if (!CONSULTATION_ID_RE.test(id)) {
      return c.json({ error: "NOT_FOUND", message: "No open consultation with that id" }, 404);
    }
    if (!JSON_CONTENT_TYPE_RE.test((c.req.header("content-type") ?? "").trim())) {
      return c.json({ error: "UNSUPPORTED_MEDIA_TYPE", message: "Send application/json" }, 415);
    }
    const text = await c.req.text();
    if (new TextEncoder().encode(text).byteLength > MAX_BODY_BYTES) {
      return c.json({ error: "PAYLOAD_TOO_LARGE", message: "Answer body is too large" }, 413);
    }
    let raw: unknown;
    try {
      raw = JSON.parse(text);
    } catch {
      return c.json({ error: "BAD_REQUEST", message: "Invalid JSON body" }, 400);
    }
    const parsed = validateAnswerBody(raw);
    if (!parsed.ok) return c.json({ error: "BAD_REQUEST", message: parsed.message }, 400);
    const body = parsed.body;

    const check = svc.store.check(id, Date.now());
    if (!check.ok) {
      if (check.why === "closed") {
        // A second or late answer: a visible conflict, never a silent "not found".
        const { reason, message } = closedMessage(check.tombstone.how);
        return c.json({ error: "CONFLICT", reason, message, closedAt: check.tombstone.at }, 409);
      }
      if (check.why === "unknown") {
        return c.json({ error: "NOT_FOUND", message: "No open consultation with that id" }, 404);
      }
      if (check.why === "expired") {
        return c.json({ error: "GONE", message: "This consultation has expired" }, 410);
      }
      return c.json(
        { error: "EXCHANGE_UNREACHABLE", message: "Exchange is unreachable; this card can't be answered right now" },
        503,
      );
    }
    // The revision first: an answer to an older version of the question is a conflict, even if
    // the option it picked no longer exists.
    if (body.revision !== check.card.revision) {
      void svc.poller.pollNow();
      return c.json(
        {
          error: "CONFLICT",
          reason: "revision_changed",
          message: "The question changed; review the updated card",
        },
        409,
      );
    }
    if (body.choice !== null && !check.card.options.some((o) => o.key === body.choice)) {
      return c.json({ error: "BAD_REQUEST", message: "choice must be one of the card's option keys" }, 400);
    }
    if (inFlight.has(id)) {
      return c.json(
        { error: "CONFLICT", reason: "in_flight", message: "An answer to this question is already being sent" },
        409,
      );
    }

    inFlight.add(id);
    let outcome: Awaited<ReturnType<typeof svc.client.postDecision>>;
    try {
      outcome = await svc.client.postDecision(id, body);
    } finally {
      inFlight.delete(id);
    }
    switch (outcome.kind) {
      case "stored":
        svc.store.close(id, body.defer ? "deferred_here" : "answered_here", Date.now(), body.revision);
        onChange();
        void svc.poller.pollNow();
        return c.json({ ok: true, outcome: body.defer ? "deferred" : "answered" });
      case "conflict":
        void svc.poller.pollNow();
        return c.json({ error: "CONFLICT", reason: "exchange_conflict", message: outcome.reason }, 409);
      case "gone":
        svc.store.close(id, "closed", Date.now(), body.revision);
        onChange();
        void svc.poller.pollNow();
        return c.json({ error: "GONE", message: outcome.reason }, 410);
      case "rejected":
        return c.json({ error: "REJECTED", message: outcome.reason }, 400);
      case "error":
        return c.json({ error: "EXCHANGE_ERROR", message: outcome.reason }, 502);
    }
  });
}
