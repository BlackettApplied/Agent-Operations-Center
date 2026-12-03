/**
 * The AOC's one write path to Backplane Exchange (M6.5, charter exception of 2026-12-02):
 *
 *   POST /api/v1/exchange/consultations/:id/answer   {optionKey, guidance?, revision}
 *
 * Owner session only. The server forwards the answer to Exchange's decision endpoint with the
 * consult credential and keeps nothing. It is not a proxy: the method, the path and the body
 * shape are fixed here, the id must be a consultation this server is showing, and no other
 * Exchange endpoint is reachable through the AOC (`test/exchange-boundary.test.ts` enumerates).
 *
 * With Exchange not configured the route answers 404 exactly like an unknown API path.
 */
import type { Hono, MiddlewareHandler } from "hono";
import { CONSULTATION_ID_RE, LIMITS, OPTION_KEY_RE } from "./client";
import { getExchange } from "./service";

export const ANSWER_ROUTE = "/api/v1/exchange/consultations/:id/answer";
const MAX_BODY_BYTES = 8_192;
const ALLOWED_KEYS = new Set(["optionKey", "guidance", "revision"]);

const NOT_FOUND = { error: "NOT_FOUND", message: "API route not found" } as const;

export type AnswerBody = { optionKey: string; guidance: string | null; revision: number };

/** Strict validation: exactly these keys, these types, these bounds. */
export function validateAnswerBody(raw: unknown): { ok: true; body: AnswerBody } | { ok: false; message: string } {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return { ok: false, message: "Body must be a JSON object" };
  const o = raw as Record<string, unknown>;
  for (const k of Object.keys(o)) {
    if (!ALLOWED_KEYS.has(k)) return { ok: false, message: `Unexpected field: ${k.slice(0, 40)}` };
  }
  if (typeof o.optionKey !== "string" || !OPTION_KEY_RE.test(o.optionKey)) {
    return { ok: false, message: "optionKey must be one of the card's option keys" };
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
  return { ok: true, body: { optionKey: o.optionKey, guidance, revision: o.revision } };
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
    if (!(c.req.header("content-type") ?? "").toLowerCase().startsWith("application/json")) {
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
    if (!check.card.options.some((o) => o.key === body.optionKey)) {
      return c.json({ error: "BAD_REQUEST", message: "optionKey must be one of the card's option keys" }, 400);
    }

    const outcome = await svc.client.postDecision(id, body);
    switch (outcome.kind) {
      case "stored":
        svc.store.remove(id);
        onChange();
        void svc.poller.pollNow();
        return c.json({ ok: true, outcome: "answered" });
      case "conflict":
        void svc.poller.pollNow();
        return c.json({ error: "CONFLICT", message: outcome.reason }, 409);
      case "gone":
        svc.store.remove(id);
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
