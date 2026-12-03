/**
 * The typed Backplane Exchange client (M6.5). The ONLY file that knows Exchange's wire shapes:
 * if a field name drifts, fix it here.
 *
 * It can do exactly two things, both with the consult credential (Exchange spec 02 §5.2):
 *   GET  {base}/v1/exchange/consultations?state=open
 *   POST {base}/v1/exchange/consultations/{id}/decision
 *        {expected_revision, choice: key | null, guidance: text | null, defer: bool}
 *
 * There is no generic request method: the AOC is not a proxy (Exchange spec 02 §4).
 * Every request has a timeout, follows no redirects and reads a bounded body.
 */
import type { ConsultationCandidate, ConsultationItem, ConsultationOption } from "@aoc/protocol";
import type { ExchangeConfig } from "./config";

export const REQUEST_TIMEOUT_MS = 4_000;
const MAX_LIST_BYTES = 1_000_000;
const MAX_DECISION_BYTES = 16_000;

/** Bounds on what one card may carry into the wall (Exchange validates too). */
export const LIMITS = {
  consultations: 50,
  options: 8,
  candidates: 8,
  id: 128,
  optionKey: 64,
  question: 500,
  reason: 1_000,
  label: 80,
  summary: 300,
  title: 200,
  short: 64,
  guidance: 1_000,
} as const;

/** A consultation as Exchange describes it, normalized; the store adds `since` and `stale`. */
export type ExchangeConsultation = Omit<ConsultationItem, "since" | "stale"> & {
  createdAt: number | null;
};

export type DecisionOutcome =
  /** Stored, or the same answer repeated (Exchange returns 200 for both). */
  | { kind: "stored" }
  /** A different answer is already stored, or the revision moved on. */
  | { kind: "conflict"; reason: string }
  /** Expired, cancelled or superseded: the card is no longer answerable. */
  | { kind: "gone"; reason: string }
  /** Exchange rejected the body (should not happen: the route validated it). */
  | { kind: "rejected"; reason: string }
  /** Not delivered: network, timeout, 5xx, credential refused, unexpected status. */
  | { kind: "error"; reason: string };

/** One answer (spec 02 §5.2): a choice, guidance, or a deferral; guidance may stand alone. */
export interface DecisionInput {
  choice: string | null;
  guidance: string | null;
  defer: boolean;
  revision: number;
}

export interface ExchangeClient {
  listOpenConsultations(): Promise<ExchangeConsultation[]>;
  postDecision(consultationId: string, input: DecisionInput): Promise<DecisionOutcome>;
}

export class ExchangeFetchError extends Error {}

type FetchFn = (input: string, init: RequestInit) => Promise<Response>;

// ---------------------------------------------------------------------------
// Wire -> view normalization (tolerant: unknown fields are ignored, a bad card is skipped)
// ---------------------------------------------------------------------------

type Obj = Record<string, unknown>;

function isObj(v: unknown): v is Obj {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function clip(v: unknown, max: number): string | null {
  if (typeof v !== "string") return null;
  const t = v.replace(/\s+/g, " ").trim();
  if (!t) return null;
  return t.length > max ? `${t.slice(0, max - 1)}…` : t;
}

function firstStr(o: Obj, keys: string[], max: number): string | null {
  for (const k of keys) {
    const v = clip(o[k], max);
    if (v) return v;
  }
  return null;
}

function firstNum(o: Obj, keys: string[]): number | null {
  for (const k of keys) {
    const v = o[k];
    if (typeof v === "number" && Number.isFinite(v)) return v;
  }
  return null;
}

/** RFC 3339 string, or epoch seconds/milliseconds. */
export function parseTime(v: unknown): number | null {
  if (typeof v === "number" && Number.isFinite(v) && v > 0) {
    return v < 1e12 ? Math.round(v * 1000) : Math.round(v);
  }
  if (typeof v === "string" && v.trim()) {
    const t = Date.parse(v);
    return Number.isNaN(t) ? null : t;
  }
  return null;
}

/** Exchange ids are opaque; we accept what can sit safely in one URL path segment. */
export const CONSULTATION_ID_RE = /^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$/;
export const OPTION_KEY_RE = /^[A-Za-z0-9][A-Za-z0-9_.:-]{0,63}$/;

function pct(v: number | null): number | null {
  return v === null ? null : Math.min(100, Math.max(0, Math.round(v)));
}

function count(v: number | null): number | null {
  return v === null || v < 0 ? null : Math.min(1_000_000, Math.round(v));
}

function normalizeOption(raw: unknown): (ConsultationOption & { workspaceRef: string | null }) | null {
  if (!isObj(raw)) return null;
  const key = typeof raw.key === "string" && OPTION_KEY_RE.test(raw.key) ? raw.key : null;
  const label = firstStr(raw, ["label", "name"], LIMITS.label);
  if (!key || !label) return null;
  return {
    key,
    label,
    summary: firstStr(raw, ["summary", "detail", "description"], LIMITS.summary),
    workspaceRef: typeof raw.workspace_ref === "string" ? raw.workspace_ref : null,
  };
}

function observationOf(c: Obj, observations: Obj[]): Obj | null {
  for (const k of ["observation", "aoc_observation"]) {
    if (isObj(c[k])) return c[k] as Obj;
  }
  const refs = ["workspace_ref", "device_id", "machine_id"]
    .map((k) => c[k])
    .filter((v): v is string => typeof v === "string");
  if (refs.length === 0) return null;
  return (
    observations.find((o) =>
      ["workspace_ref", "device_id", "machine_id", "machineId"].some(
        (k) => typeof o[k] === "string" && refs.includes(o[k] as string),
      ),
    ) ?? null
  );
}

function normalizeCandidate(
  raw: unknown,
  options: Array<{ key: string; workspaceRef: string | null }>,
  observations: Obj[],
): ConsultationCandidate | null {
  if (!isObj(raw)) return null;
  const label = firstStr(raw, ["label", "device_name", "machine_name", "name", "device", "machine"], LIMITS.label);
  if (!label) return null;
  const wsRef = typeof raw.workspace_ref === "string" ? raw.workspace_ref : null;
  const explicitKey = typeof raw.option_key === "string" ? raw.option_key : null;
  const optionKey =
    (explicitKey && options.some((o) => o.key === explicitKey) ? explicitKey : null) ??
    (wsRef ? (options.find((o) => o.workspaceRef === wsRef)?.key ?? null) : null);

  const behindBy = count(firstNum(raw, ["behind_by", "commits_behind"]));
  let freshness = firstStr(raw, ["freshness", "revision_status", "checkout"], LIMITS.short);
  if (!freshness && behindBy !== null) freshness = behindBy > 0 ? "behind" : "current";

  const obs = observationOf(raw, observations);
  let activity: string | null = null;
  let cpuPct: number | null = null;
  let sessionCount: number | null = null;
  if (obs) {
    const machine = isObj(obs.machine) ? (obs.machine as Obj) : obs;
    const metrics = isObj(machine.metrics) ? (machine.metrics as Obj) : machine;
    cpuPct = pct(firstNum(metrics, ["cpuPct", "cpu_pct", "cpu"]));
    sessionCount = count(firstNum(machine, ["sessionCount", "session_count", "active_sessions", "activeSessions"]));
    activity = firstStr(machine, ["activity", "status"], LIMITS.short);
    if (!activity && typeof machine.busy === "boolean") activity = machine.busy ? "busy" : "idle";
  }

  return {
    label,
    optionKey,
    freshness,
    behindBy,
    revision: firstStr(raw, ["revision", "head", "commit"], 40),
    cpuPct,
    sessionCount,
    activity,
  };
}

function originOf(o: Obj): string | null {
  const v = o.origin;
  if (typeof v === "string") return clip(v, LIMITS.title);
  if (isObj(v)) {
    const parts = [
      firstStr(v, ["device_name", "device", "machine", "label"], LIMITS.label),
      firstStr(v, ["project", "workspace", "repo"], LIMITS.label),
    ].filter(Boolean);
    return parts.length ? parts.join(" / ") : null;
  }
  return null;
}

/** One wire card -> view card, or null when it lacks what a card needs. */
export function normalizeConsultation(raw: unknown): ExchangeConsultation | null {
  if (!isObj(raw)) return null;
  const id = typeof raw.id === "string" && CONSULTATION_ID_RE.test(raw.id) ? raw.id : null;
  const question = clip(raw.question, LIMITS.question);
  const revision = raw.revision ?? raw.consultation_revision;
  const expiresAt = parseTime(raw.expires_at ?? raw.expiresAt);
  if (!id || !question || typeof revision !== "number" || !Number.isSafeInteger(revision) || revision < 0 || expiresAt === null) {
    return null;
  }
  // Spec 02 §5.1 states: open | answered | deferred | expired | superseded | cancelled. Only an
  // open card is answerable; any other state leaves Needs you (a missing state reads as open,
  // since the list is requested with state=open).
  const state = raw.state === undefined || raw.state === null ? "open" : raw.state;
  if (state !== "open") return null;

  const seen = new Set<string>();
  const options = (Array.isArray(raw.options) ? raw.options : [])
    .map(normalizeOption)
    .filter((o): o is NonNullable<typeof o> => o !== null && !seen.has(o.key) && Boolean(seen.add(o.key)))
    .slice(0, LIMITS.options);
  if (options.length === 0) return null;

  const req = isObj(raw.request) ? (raw.request as Obj) : {};
  const observations = [raw.observations_used, raw.observations]
    .find((v) => Array.isArray(v)) as unknown[] | undefined;
  const obsList = (observations ?? []).filter(isObj);
  const candRaw = [raw.candidates, raw.candidate_workspaces, raw.workspaces].find((v) => Array.isArray(v)) as
    | unknown[]
    | undefined;
  const candidates = (candRaw ?? [])
    .map((c) => normalizeCandidate(c, options, obsList))
    .filter((c): c is ConsultationCandidate => c !== null)
    .slice(0, LIMITS.candidates);

  const recommendation =
    typeof raw.recommendation === "string" && options.some((o) => o.key === raw.recommendation)
      ? raw.recommendation
      : null;

  return {
    id,
    requestId: firstStr(raw, ["request_id"], LIMITS.id) ?? firstStr(req, ["id"], LIMITS.id),
    displayId: firstStr(raw, ["display_id"], LIMITS.short) ?? firstStr(req, ["display_id"], LIMITS.short),
    kind: firstStr(raw, ["kind"], LIMITS.short),
    question,
    reason: firstStr(raw, ["reason"], LIMITS.reason),
    options: options.map(({ key, label, summary }) => ({ key, label, summary })),
    recommendation,
    recommendationReason: firstStr(raw, ["recommendation_reason"], LIMITS.reason),
    requestTitle: firstStr(raw, ["request_title"], LIMITS.title) ?? firstStr(req, ["title"], LIMITS.title),
    requestStatus:
      firstStr(raw, ["request_status"], LIMITS.short) ?? firstStr(req, ["status", "state"], LIMITS.short),
    origin: originOf(raw) ?? originOf(req),
    candidates,
    revision,
    expiresAt,
    createdAt: parseTime(raw.created_at ?? raw.opened_at),
  };
}

/** `{consultations: [...]}` (with an optional cursor) or a bare array. */
export function normalizeConsultationList(body: unknown): ExchangeConsultation[] {
  const list = Array.isArray(body)
    ? body
    : isObj(body) && Array.isArray(body.consultations)
      ? body.consultations
      : isObj(body) && Array.isArray(body.items)
        ? body.items
        : null;
  if (!list) throw new ExchangeFetchError("unexpected consultations response shape");
  const out: ExchangeConsultation[] = [];
  const ids = new Set<string>();
  for (const raw of list) {
    const c = normalizeConsultation(raw);
    if (!c || ids.has(c.id)) continue;
    ids.add(c.id);
    out.push(c);
    if (out.length >= LIMITS.consultations) break;
  }
  return out;
}

/** The decision response -> outcome. Exchange errors look like `{"error": "<message>"}`. */
export function classifyDecision(status: number, body: unknown): DecisionOutcome {
  const reason =
    (isObj(body) && (clip(body.error, 200) ?? clip(body.reason, 200) ?? clip(body.message, 200))) ||
    `HTTP ${status}`;
  if (status === 200 || status === 201) return { kind: "stored" };
  if (status === 410) return { kind: "gone", reason };
  if (status === 409) {
    return /expired|cancel|supersed|closed/i.test(reason) ? { kind: "gone", reason } : { kind: "conflict", reason };
  }
  if (status === 400 || status === 422) return { kind: "rejected", reason };
  if (status === 401 || status === 403) return { kind: "error", reason: "Exchange refused the AOC's consult credential" };
  return { kind: "error", reason: `Exchange answered ${reason}` };
}

/**
 * The §5.2 shape rules, shared by the answer route and the client: `choice` is an option-key
 * string or null, `defer: true` excludes a choice, and an answer needs at least one of choice,
 * guidance or defer. (Whether `choice` is one of the card's keys is checked against the card.)
 */
export function decisionShapeError(input: DecisionInput): string | null {
  if (input.choice !== null && !OPTION_KEY_RE.test(input.choice)) return "choice must be one of the card's option keys";
  if (input.defer && input.choice !== null) return "defer excludes a choice";
  if (input.choice === null && input.guidance === null && !input.defer) {
    return "an answer needs a choice, guidance, or defer";
  }
  if (input.guidance !== null && input.guidance.length > LIMITS.guidance) {
    return `guidance is limited to ${LIMITS.guidance} characters`;
  }
  if (!Number.isSafeInteger(input.revision) || input.revision < 0) return "revision must be the card's revision";
  return null;
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

async function readBounded(res: Response, max: number): Promise<string> {
  const declared = Number(res.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > max) {
    await res.body?.cancel().catch(() => {});
    throw new ExchangeFetchError("response too large");
  }
  if (!res.body) return "";
  const reader = res.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > max) {
      await reader.cancel().catch(() => {});
      throw new ExchangeFetchError("response too large");
    }
    chunks.push(value);
  }
  return new TextDecoder().decode(Buffer.concat(chunks));
}

function parseJson(text: string): unknown {
  if (!text) return null;
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

export function createExchangeClient(config: ExchangeConfig, fetchFn: FetchFn = fetch): ExchangeClient {
  const headers = {
    Authorization: `Bearer ${config.token}`,
    Accept: "application/json",
  };

  async function send(path: string, init: RequestInit): Promise<Response> {
    try {
      return await fetchFn(`${config.baseUrl}${path}`, {
        ...init,
        redirect: "manual",
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      });
    } catch (err) {
      const name = (err as { name?: string }).name;
      throw new ExchangeFetchError(name === "TimeoutError" || name === "AbortError" ? "timed out" : "unreachable");
    }
  }

  return {
    async listOpenConsultations() {
      const res = await send("/v1/exchange/consultations?state=open", { method: "GET", headers });
      if (res.status !== 200) {
        await res.body?.cancel().catch(() => {});
        throw new ExchangeFetchError(
          res.status === 401 || res.status === 403 ? "credential refused" : `HTTP ${res.status}`,
        );
      }
      const body = parseJson(await readBounded(res, MAX_LIST_BYTES));
      return normalizeConsultationList(body);
    },

    async postDecision(consultationId, input) {
      if (!CONSULTATION_ID_RE.test(consultationId)) return { kind: "rejected", reason: "invalid consultation id" };
      const shape = decisionShapeError(input);
      if (shape) return { kind: "rejected", reason: shape };
      // All four fields, always: the shape is fixed (spec 02 §5.2).
      const body = {
        expected_revision: input.revision,
        choice: input.choice,
        guidance: input.guidance,
        defer: input.defer,
      };
      let res: Response;
      try {
        res = await send(`/v1/exchange/consultations/${encodeURIComponent(consultationId)}/decision`, {
          method: "POST",
          headers: { ...headers, "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
      } catch (err) {
        return { kind: "error", reason: `Exchange ${(err as Error).message}` };
      }
      let text = "";
      try {
        text = await readBounded(res, MAX_DECISION_BYTES);
      } catch {
        // Status alone decides; the body is only a reason string.
      }
      return classifyDecision(res.status, parseJson(text));
    },
  };
}
