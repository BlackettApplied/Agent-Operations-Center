/**
 * Per-account token usage ingest (`usage.tokens`) and weekly quota-aligned aggregation
 * (`GET /api/v1/usage/accounts?weeks=N`).
 *
 * Contract: `packages/protocol/src/usage.ts`.
 * Scope: Claude Code (`claude_code`) and Codex (`codex`) only; Antigravity and pooled quota rows
 * (`pool != ''`) are ignored.
 */

import type {
  AccountUsage,
  AccountUsageModel,
  AccountUsageWindow,
  AccountsUsageResponse,
  Provider,
  TokenChannelTotals,
  UsageSpan,
  UsageSpeed,
} from "@aoc/protocol";
import { sql, type SQL } from "drizzle-orm";
import { db } from "../db";
import { quotaEnabled } from "../quota/config";
import { loadModelPrices, lookupModelPrice, priceBucketUsd, type PriceTable } from "./pricing";

export const DEFAULT_USAGE_WEEKS = 8;
export const MAX_USAGE_WEEKS = 26;
export const WEEK_MS = 7 * 86_400_000;
/** The monthly figure's span: a subscription is billed monthly. */
export const MONTH_SPAN_MS = 30 * 86_400_000;
/** Weeks read back at least, so the monthly span is always inside what was read. */
const MONTH_LOOKBACK_WEEKS = 5;
const MINUTE_MS = 60_000;
const MAX_BUCKETS_PER_EVENT = 1_000;
/** PostgreSQL `integer` (signed 32-bit) maximum, used by `token_usage_minutes.requests`. */
export const MAX_PG_INT32 = 2_147_483_647;
/** PostgreSQL `bigint` (signed 64-bit) max; JS safe integers (`2^53 - 1`) sit strictly below it. */
export const MAX_CHANNEL_TOKENS = Number.MAX_SAFE_INTEGER;

const VALID_PROVIDERS = new Set<Provider>(["claude_code", "codex"]);
const VALID_SPEEDS = new Set<UsageSpeed>(["standard", "fast", "ultrafast"]);
const HEX_ACCOUNT_RE = /^[0-9a-f]+$/;

export interface SqlExecutor {
  execute: (query: SQL) => Promise<unknown>;
}

export interface CleanTokenBucket {
  bucketAtIso: string;
  provider: Provider;
  account: string;
  model: string;
  speed: UsageSpeed;
  uncachedInput: number;
  cacheRead: number;
  cacheWrite5m: number;
  cacheWrite1h: number;
  output: number;
  reasoning: number;
  requests: number;
}

function boundedNonNegInt(v: unknown, max: number): number | null {
  return typeof v === "number" && Number.isSafeInteger(v) && v >= 0 && v <= max ? v : null;
}

export type UsagePayloadValidation =
  | { ok: true; buckets: CleanTokenBucket[] }
  | { ok: false; reason: string };

/**
 * Validate a `usage.tokens` payload against protocol and PostgreSQL column bounds before
 * entering the telemetry transaction, so malformed rows are rejected per-event instead of
 * aborting the batch transaction.
 */
export function validateUsageTokensPayload(payload: unknown): UsagePayloadValidation {
  if (!payload || typeof payload !== "object") {
    return { ok: false, reason: "usage.tokens payload must be an object" };
  }
  const raw = (payload as Record<string, unknown>).buckets;
  if (!Array.isArray(raw)) {
    return { ok: false, reason: "usage.tokens payload.buckets must be an array" };
  }
  if (raw.length > MAX_BUCKETS_PER_EVENT) {
    return {
      ok: false,
      reason: `usage.tokens payload exceeds max ${MAX_BUCKETS_PER_EVENT} buckets`,
    };
  }

  const byKey = new Map<string, CleanTokenBucket>();
  for (let i = 0; i < raw.length; i++) {
    const item = raw[i];
    if (!item || typeof item !== "object") {
      return { ok: false, reason: `usage.tokens bucket[${i}] must be an object` };
    }
    const b = item as Record<string, unknown>;
    const provider = b.provider as Provider;
    if (!VALID_PROVIDERS.has(provider)) {
      return { ok: false, reason: `usage.tokens bucket[${i}] has invalid provider` };
    }

    const account = typeof b.account === "string" ? b.account : null;
    if (
      account === null ||
      account.length > 64 ||
      (account.length > 0 && !HEX_ACCOUNT_RE.test(account))
    ) {
      return { ok: false, reason: `usage.tokens bucket[${i}] has invalid account` };
    }

    const model = typeof b.model === "string" ? b.model.trim() : "";
    if (model.length === 0 || model.length > 200) {
      return { ok: false, reason: `usage.tokens bucket[${i}] has invalid model` };
    }

    const speed = b.speed as UsageSpeed;
    if (!VALID_SPEEDS.has(speed)) {
      return { ok: false, reason: `usage.tokens bucket[${i}] has invalid speed` };
    }

    const parsedTs = typeof b.bucket_at === "string" ? Date.parse(b.bucket_at) : NaN;
    if (!Number.isFinite(parsedTs)) {
      return { ok: false, reason: `usage.tokens bucket[${i}] has invalid bucket_at` };
    }
    const bucketAtIso = new Date(Math.floor(parsedTs / MINUTE_MS) * MINUTE_MS).toISOString();

    const uncachedInput = boundedNonNegInt(b.uncached_input, MAX_CHANNEL_TOKENS);
    const cacheRead = boundedNonNegInt(b.cache_read, MAX_CHANNEL_TOKENS);
    const cacheWrite5m = boundedNonNegInt(b.cache_write_5m, MAX_CHANNEL_TOKENS);
    const cacheWrite1h = boundedNonNegInt(b.cache_write_1h, MAX_CHANNEL_TOKENS);
    const output = boundedNonNegInt(b.output, MAX_CHANNEL_TOKENS);
    const reasoning = boundedNonNegInt(b.reasoning, MAX_CHANNEL_TOKENS);
    if (
      uncachedInput === null ||
      cacheRead === null ||
      cacheWrite5m === null ||
      cacheWrite1h === null ||
      output === null ||
      reasoning === null
    ) {
      return {
        ok: false,
        reason: `usage.tokens bucket[${i}] has invalid or out-of-range channel count`,
      };
    }

    const requests = boundedNonNegInt(b.requests, MAX_PG_INT32);
    if (requests === null) {
      return {
        ok: false,
        reason: `usage.tokens bucket[${i}] has invalid or out-of-range requests count`,
      };
    }

    const dedupe = `${provider}\0${account}\0${model}\0${speed}\0${bucketAtIso}`;
    byKey.set(dedupe, {
      bucketAtIso,
      provider,
      account,
      model,
      speed,
      uncachedInput,
      cacheRead,
      cacheWrite5m,
      cacheWrite1h,
      output,
      reasoning,
      requests,
    });
  }
  return { ok: true, buckets: [...byKey.values()] };
}

/**
 * Validate and normalize buckets from a `usage.tokens` payload, dropping malformed rows.
 * Prefer `validateUsageTokensPayload` on the ingest boundary so malformed events are rejected
 * explicitly instead of partially dropped.
 */
export function cleanTokenBuckets(raw: unknown): CleanTokenBucket[] {
  if (!Array.isArray(raw)) return [];
  const byKey = new Map<string, CleanTokenBucket>();
  for (const item of raw.slice(0, MAX_BUCKETS_PER_EVENT)) {
    const check = validateUsageTokensPayload({ buckets: [item] });
    if (!check.ok || check.buckets.length === 0) continue;
    const b = check.buckets[0]!;
    const dedupe = `${b.provider}\0${b.account}\0${b.model}\0${b.speed}\0${b.bucketAtIso}`;
    byKey.set(dedupe, b);
  }
  return [...byKey.values()];
}

/**
 * Ingest a `usage.tokens` batch inside the caller's transaction.
 * Keyed by the authenticated registration's `installationId` (never taken from the payload) so
 * same-server re-enrollment under a new `machineId` replaces the same rows rather than double
 * counting; `machine_id` is updated to the latest machine on every upsert.
 * Buckets carry absolute totals (not deltas), so conflicts REPLACE all channel counts.
 */
export async function ingestTokenUsageBuckets(
  tx: SqlExecutor,
  installationId: string,
  machineId: string,
  rawBuckets: unknown,
  serverNow: Date,
): Promise<number> {
  const buckets = cleanTokenBuckets(rawBuckets);
  if (buckets.length === 0) return 0;

  const updatedAtIso = serverNow.toISOString();
  for (const b of buckets) {
    await tx.execute(sql`
      INSERT INTO token_usage_minutes (
        installation_id, machine_id, provider, account, model, speed, bucket_at,
        uncached_input, cache_read, cache_write_5m, cache_write_1h,
        output, reasoning, requests, updated_at
      ) VALUES (
        ${installationId}, ${machineId}, ${b.provider}, ${b.account}, ${b.model}, ${b.speed}, ${b.bucketAtIso}::timestamptz,
        ${b.uncachedInput}, ${b.cacheRead}, ${b.cacheWrite5m}, ${b.cacheWrite1h},
        ${b.output}, ${b.reasoning}, ${b.requests}, ${updatedAtIso}::timestamptz
      )
      ON CONFLICT (installation_id, provider, account, model, speed, bucket_at) DO UPDATE SET
        machine_id = EXCLUDED.machine_id,
        uncached_input = EXCLUDED.uncached_input,
        cache_read = EXCLUDED.cache_read,
        cache_write_5m = EXCLUDED.cache_write_5m,
        cache_write_1h = EXCLUDED.cache_write_1h,
        output = EXCLUDED.output,
        reasoning = EXCLUDED.reasoning,
        requests = EXCLUDED.requests,
        updated_at = EXCLUDED.updated_at
    `);
  }
  return buckets.length;
}

// ---------------------------------------------------------------------------
// Query parameter parsing & weekly window math
// ---------------------------------------------------------------------------

/** Parse `?weeks=N`: default 8, valid positive integer clamped to max 26; null when malformed. */
export function parseWeeksParam(raw: string | undefined): number | null {
  if (raw === undefined || raw === "") return DEFAULT_USAGE_WEEKS;
  if (!/^\d+$/.test(raw)) return null;
  const n = Number(raw);
  if (!Number.isSafeInteger(n) || n < 1) return null;
  return Math.min(MAX_USAGE_WEEKS, n);
}

export interface TimeWindow {
  readonly start: number;
  readonly end: number;
}

/**
 * Build `weeks` contiguous 7-day half-open windows `[start, end)`, oldest first (current window last).
 *
 * - When `resetsAtMs` is known, the current window aligns to the account's quota week
 *   `[anchorEnd - 7d, anchorEnd)` where `anchorEnd` is `resetsAtMs` shifted by whole weeks so
 *   `anchorEnd - 7d <= nowMs < anchorEnd`. When `nowMs < resetsAtMs <= nowMs + 7d`, `anchorEnd`
 *   is `resetsAtMs` verbatim.
 * - When `resetsAtMs` is null, aligns to UTC calendar weeks (Monday 00:00 UTC to Monday 00:00 UTC).
 */
export function buildWeeklyWindows(
  weeks: number,
  nowMs: number,
  resetsAtMs: number | null,
): TimeWindow[] {
  let anchorEnd: number;
  if (resetsAtMs !== null && Number.isFinite(resetsAtMs)) {
    const shiftWeeks = Math.floor((nowMs - resetsAtMs) / WEEK_MS) + 1;
    anchorEnd = resetsAtMs + shiftWeeks * WEEK_MS;
  } else {
    const d = new Date(nowMs);
    const daysSinceMonday = (d.getUTCDay() + 6) % 7;
    const mondayStart = Date.UTC(
      d.getUTCFullYear(),
      d.getUTCMonth(),
      d.getUTCDate() - daysSinceMonday,
    );
    anchorEnd = mondayStart + WEEK_MS;
  }

  const out: TimeWindow[] = [];
  for (let i = weeks - 1; i >= 0; i--) {
    out.push({
      start: anchorEnd - (i + 1) * WEEK_MS,
      end: anchorEnd - i * WEEK_MS,
    });
  }
  return out;
}

// ---------------------------------------------------------------------------
// Pure aggregation (used by the API route and directly by unit tests)
// ---------------------------------------------------------------------------

export interface QuotaAccountRow {
  provider: string;
  account: string;
  pool: string;
  label: string | null;
  plan: string | null;
  resetsAtMs: number | null;
}

export interface QuotaMinuteRow {
  provider: string;
  account: string;
  pool: string;
  bucketAtMs: number;
  usedPctMax: number;
}

export interface TokenUsageRow {
  provider: string;
  account: string;
  model: string;
  speed: string;
  bucketAtMs: number;
  uncachedInput: number;
  cacheRead: number;
  cacheWrite5m: number;
  cacheWrite1h: number;
  output: number;
  reasoning: number;
  requests: number;
}

function emptyTotals(): TokenChannelTotals {
  return {
    uncachedInput: 0,
    cacheRead: 0,
    cacheWrite5m: 0,
    cacheWrite1h: 0,
    output: 0,
    reasoning: 0,
    totalTokens: 0,
    requests: 0,
  };
}

function totalChannelTokens(c: {
  uncachedInput: number;
  cacheRead: number;
  cacheWrite5m: number;
  cacheWrite1h: number;
  output: number;
}): number {
  // reasoning is already inside output and must not be added again.
  return c.uncachedInput + c.cacheRead + c.cacheWrite5m + c.cacheWrite1h + c.output;
}

function buildWindowSummaries(
  windows: readonly TimeWindow[],
  tokenRows: readonly TokenUsageRow[],
  quotaMinutes: readonly QuotaMinuteRow[],
  prices: PriceTable,
): AccountUsageWindow[] {
  interface ModelAcc {
    totals: TokenChannelTotals;
    usd: number | null;
  }

  const winModels: Array<Map<string, ModelAcc>> = windows.map(() => new Map());
  const winTotals: TokenChannelTotals[] = windows.map(() => emptyTotals());
  const winTotalUsd: number[] = windows.map(() => 0);
  const winUnpricedTokens: number[] = windows.map(() => 0);
  const winPeakPct: Array<number | null> = windows.map(() => null);

  const firstStart = windows[0]?.start ?? 0;
  const lastEnd = windows[windows.length - 1]?.end ?? 0;

  const windowIndex = (tsMs: number): number => {
    if (tsMs < firstStart || tsMs >= lastEnd) return -1;
    const idx = Math.floor((tsMs - firstStart) / WEEK_MS);
    return idx >= 0 && idx < windows.length ? idx : -1;
  };

  for (const row of tokenRows) {
    const idx = windowIndex(row.bucketAtMs);
    if (idx === -1) continue;

    const rowTotal = totalChannelTokens(row);
    const price = lookupModelPrice(prices, row.model);
    const rowUsd = price !== null ? priceBucketUsd(price, row, row.speed) : null;

    const wt = winTotals[idx]!;
    wt.uncachedInput += row.uncachedInput;
    wt.cacheRead += row.cacheRead;
    wt.cacheWrite5m += row.cacheWrite5m;
    wt.cacheWrite1h += row.cacheWrite1h;
    wt.output += row.output;
    wt.reasoning += row.reasoning;
    wt.totalTokens += rowTotal;
    wt.requests += row.requests;

    const modelsMap = winModels[idx]!;
    let acc = modelsMap.get(row.model);
    if (!acc) {
      acc = { totals: emptyTotals(), usd: rowUsd !== null ? 0 : null };
      modelsMap.set(row.model, acc);
    }
    acc.totals.uncachedInput += row.uncachedInput;
    acc.totals.cacheRead += row.cacheRead;
    acc.totals.cacheWrite5m += row.cacheWrite5m;
    acc.totals.cacheWrite1h += row.cacheWrite1h;
    acc.totals.output += row.output;
    acc.totals.reasoning += row.reasoning;
    acc.totals.totalTokens += rowTotal;
    acc.totals.requests += row.requests;

    if (rowUsd !== null) {
      acc.usd = (acc.usd ?? 0) + rowUsd;
      winTotalUsd[idx]! += rowUsd;
    } else {
      winUnpricedTokens[idx]! += rowTotal;
    }
  }

  for (const qm of quotaMinutes) {
    const idx = windowIndex(qm.bucketAtMs);
    if (idx === -1) continue;
    const cur = winPeakPct[idx]!;
    if (cur === null || qm.usedPctMax > cur) {
      winPeakPct[idx] = qm.usedPctMax;
    }
  }

  return windows.map((w, idx) => {
    const totals = winTotals[idx]!;
    const totalUsd = winTotalUsd[idx]!;
    const unpricedTokens = winUnpricedTokens[idx]!;
    const peakUsedPct = winPeakPct[idx]!;
    const models: AccountUsageModel[] = [...winModels[idx]!.entries()]
      .map(([model, acc]) => ({
        model,
        ...acc.totals,
        usd: acc.usd,
      }))
      .sort((a, b) => {
        const aUsd = a.usd ?? -1;
        const bUsd = b.usd ?? -1;
        if (bUsd !== aUsd) return bUsd - aUsd;
        if (b.totalTokens !== a.totalTokens) return b.totalTokens - a.totalTokens;
        return a.model.localeCompare(b.model);
      });

    const usablePct = peakUsedPct !== null && peakUsedPct >= 1 ? peakUsedPct : null;
    return {
      start: w.start,
      end: w.end,
      totals,
      models,
      totalUsd,
      unpricedTokens,
      peakUsedPct,
      usdPerPct: usablePct !== null ? totalUsd / usablePct : null,
      tokensPerPct: usablePct !== null ? totals.totalTokens / usablePct : null,
    };
  });
}

/**
 * API-equivalent value of `rows` in `[start, end)`. Unattributed and account rows are disjoint, so
 * spans add up to the fleet's.
 */
function spanSummary(rows: readonly TokenUsageRow[], start: number, end: number, prices: PriceTable): UsageSpan {
  let totalTokens = 0;
  let totalUsd = 0;
  let unpricedTokens = 0;
  for (const row of rows) {
    if (row.bucketAtMs < start || row.bucketAtMs >= end) continue;
    const rowTotal = totalChannelTokens(row);
    totalTokens += rowTotal;
    const price = lookupModelPrice(prices, row.model);
    if (price !== null) totalUsd += priceBucketUsd(price, row, row.speed);
    else unpricedTokens += rowTotal;
  }
  return { start, end, totalTokens, totalUsd, unpricedTokens };
}

export function aggregateAccountsUsage(input: {
  weeks: number;
  nowMs: number;
  prices: PriceTable;
  pricesFetchedAtMs: number | null;
  quotas: readonly QuotaAccountRow[];
  quotaMinutes: readonly QuotaMinuteRow[];
  tokenRows: readonly TokenUsageRow[];
  /** Whether any usage was counted before the monthly span: if not, the span starts at the first. */
  countedBeforeMonth?: boolean;
}): AccountsUsageResponse {
  const { weeks, nowMs, prices, pricesFetchedAtMs } = input;

  // Ignore Antigravity and pooled quota rows (`pool != ''`).
  const quotaByKey = new Map<string, QuotaAccountRow>();
  for (const q of input.quotas) {
    if (!VALID_PROVIDERS.has(q.provider as Provider) || q.pool !== "" || q.account === "") continue;
    quotaByKey.set(`${q.provider}\0${q.account}`, q);
  }

  const quotaMinsByKey = new Map<string, QuotaMinuteRow[]>();
  for (const m of input.quotaMinutes) {
    if (!VALID_PROVIDERS.has(m.provider as Provider) || m.pool !== "" || m.account === "") continue;
    const key = `${m.provider}\0${m.account}`;
    let list = quotaMinsByKey.get(key);
    if (!list) {
      list = [];
      quotaMinsByKey.set(key, list);
    }
    list.push(m);
  }

  const tokensByKey = new Map<string, TokenUsageRow[]>();
  const unattributedRows: TokenUsageRow[] = [];
  for (const t of input.tokenRows) {
    if (!VALID_PROVIDERS.has(t.provider as Provider)) continue;
    if (t.account === "") {
      unattributedRows.push(t);
      continue;
    }
    const key = `${t.provider}\0${t.account}`;
    let list = tokensByKey.get(key);
    if (!list) {
      list = [];
      tokensByKey.set(key, list);
    }
    list.push(t);
  }

  // The last 30 days, or since the fleet's first counted minute when counting began inside them.
  let monthStart = nowMs - MONTH_SPAN_MS;
  if (!input.countedBeforeMonth) {
    let firstBucket: number | null = null;
    for (const t of input.tokenRows) {
      if (!VALID_PROVIDERS.has(t.provider as Provider)) continue;
      if (firstBucket === null || t.bucketAtMs < firstBucket) firstBucket = t.bucketAtMs;
    }
    if (firstBucket !== null && firstBucket > monthStart) monthStart = firstBucket;
  }
  const month = (rows: readonly TokenUsageRow[]): UsageSpan => spanSummary(rows, monthStart, nowMs, prices);

  const allAccountKeys = new Set<string>([...quotaByKey.keys(), ...tokensByKey.keys()]);
  const accounts: AccountUsage[] = [];

  for (const key of allAccountKeys) {
    const [provider, account] = key.split("\0") as [Provider, string];
    const quota = quotaByKey.get(key);
    const resetsAtMs = quota?.resetsAtMs ?? null;
    const windows = buildWeeklyWindows(weeks, nowMs, resetsAtMs);
    accounts.push({
      provider,
      account,
      label: quota?.label ?? null,
      plan: quota?.plan ?? null,
      windowAlignedTo: resetsAtMs !== null ? "quota" : "utc_week",
      resetsAt: resetsAtMs,
      windows: buildWindowSummaries(
        windows,
        tokensByKey.get(key) ?? [],
        quotaMinsByKey.get(key) ?? [],
        prices,
      ),
      last30Days: month(tokensByKey.get(key) ?? []),
    });
  }

  accounts.sort((a, b) => {
    if (a.provider !== b.provider) return a.provider.localeCompare(b.provider);
    const aLabel = a.label ?? "\uffff";
    const bLabel = b.label ?? "\uffff";
    if (aLabel !== bLabel) return aLabel.localeCompare(bLabel);
    return a.account.localeCompare(b.account);
  });

  const unattributedWindows = buildWeeklyWindows(weeks, nowMs, null);
  const unattributedMonth = month(unattributedRows);
  const fleetMonth: UsageSpan = { ...unattributedMonth };
  for (const a of accounts) {
    fleetMonth.totalTokens += a.last30Days.totalTokens;
    fleetMonth.totalUsd += a.last30Days.totalUsd;
    fleetMonth.unpricedTokens += a.last30Days.unpricedTokens;
  }
  return {
    weeks,
    generatedAt: nowMs,
    pricesFetchedAt: pricesFetchedAtMs,
    accounts,
    unattributed: {
      windows: buildWindowSummaries(unattributedWindows, unattributedRows, [], prices),
      last30Days: unattributedMonth,
    },
    last30Days: fleetMonth,
  };
}

// ---------------------------------------------------------------------------
// Database query wrapper
// ---------------------------------------------------------------------------

type RawRow = Record<string, unknown>;

async function queryRows(q: SQL): Promise<RawRow[]> {
  return (await db.execute(q)) as unknown as RawRow[];
}

export async function getAccountsUsage(
  weeks: number,
  now = new Date(),
): Promise<AccountsUsageResponse> {
  const nowMs = now.getTime();
  // Two extra weeks of lookback buffer guarantees coverage for any quota-reset alignment offset;
  // never less than the monthly span.
  const lookbackIso = new Date(nowMs - Math.max(weeks + 2, MONTH_LOOKBACK_WEEKS) * WEEK_MS).toISOString();
  const quotasOn = quotaEnabled();

  const monthStartIso = new Date(nowMs - MONTH_SPAN_MS).toISOString();
  const [{ table: prices, fetchedAtMs: pricesFetchedAtMs }, rawQuotas, rawQuotaMins, rawTokens, rawEarlier] =
    await Promise.all([
      loadModelPrices(),
      quotasOn
        ? queryRows(sql`
            SELECT provider, account, pool, label, plan, resets_at
            FROM account_quotas
            WHERE provider IN ('claude_code', 'codex') AND pool = ''
          `)
        : Promise.resolve([] as RawRow[]),
      quotasOn
        ? queryRows(sql`
            SELECT provider, account, pool, bucket_at, used_pct_max
            FROM account_quota_minutes
            WHERE provider IN ('claude_code', 'codex') AND pool = '' AND bucket_at >= ${lookbackIso}::timestamptz
          `)
        : Promise.resolve([] as RawRow[]),
      queryRows(sql`
        SELECT provider, account, model, speed, bucket_at,
          SUM(uncached_input)::bigint AS uncached_input,
          SUM(cache_read)::bigint AS cache_read,
          SUM(cache_write_5m)::bigint AS cache_write_5m,
          SUM(cache_write_1h)::bigint AS cache_write_1h,
          SUM(output)::bigint AS output,
          SUM(reasoning)::bigint AS reasoning,
          SUM(requests)::bigint AS requests
        FROM token_usage_minutes
        WHERE provider IN ('claude_code', 'codex') AND bucket_at >= ${lookbackIso}::timestamptz
        GROUP BY provider, account, model, speed, bucket_at
      `),
      // Any usage at all before the monthly span, however long ago: stops at the first row found.
      queryRows(sql`
        SELECT EXISTS (
          SELECT 1 FROM token_usage_minutes
          WHERE provider IN ('claude_code', 'codex') AND bucket_at < ${monthStartIso}::timestamptz
        ) AS earlier
      `),
    ]);

  const quotas: QuotaAccountRow[] = rawQuotas.map((r) => ({
    provider: String(r.provider),
    account: String(r.account),
    pool: String(r.pool ?? ""),
    label: (r.label as string | null) ?? null,
    plan: (r.plan as string | null) ?? null,
    resetsAtMs: r.resets_at ? new Date(r.resets_at as string).getTime() : null,
  }));

  const quotaMinutes: QuotaMinuteRow[] = rawQuotaMins.map((r) => ({
    provider: String(r.provider),
    account: String(r.account),
    pool: String(r.pool ?? ""),
    bucketAtMs: new Date(r.bucket_at as string).getTime(),
    usedPctMax: Number(r.used_pct_max),
  }));

  const tokenRows: TokenUsageRow[] = rawTokens.map((r) => ({
    provider: String(r.provider),
    account: String(r.account),
    model: String(r.model),
    speed: String(r.speed),
    bucketAtMs: new Date(r.bucket_at as string).getTime(),
    uncachedInput: Number(r.uncached_input),
    cacheRead: Number(r.cache_read),
    cacheWrite5m: Number(r.cache_write_5m),
    cacheWrite1h: Number(r.cache_write_1h),
    output: Number(r.output),
    reasoning: Number(r.reasoning),
    requests: Number(r.requests),
  }));

  return aggregateAccountsUsage({
    weeks,
    nowMs,
    prices,
    pricesFetchedAtMs,
    quotas,
    quotaMinutes,
    tokenRows,
    countedBeforeMonth: rawEarlier[0]?.earlier === true,
  });
}
