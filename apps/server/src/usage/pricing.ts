/**
 * Model price table parsing, lookup, and periodic refresh from LiteLLM's public JSON.
 *
 * Rules ported from T3 Code (github.com/pingdotgg/t3code, MIT).
 *
 * Stores per-channel rates per `(model, speed)` — `standard`, `fast`, `ultrafast` — parsed from
 * `provider_specific_entry.fast`, `*_priority`, and `*_ultrafast` fields so non-uniform priority
 * rates and 3x ultrafast tiers are billed accurately.
 * Long-context tiers are out of scope: per-minute bucket aggregation loses per-request prompt
 * size, so base-context per-speed rates are used.
 * No personal data is sent when fetching the price table; it is a plain public GET.
 */

import type { UsageSpeed } from "@aoc/protocol";
import { db } from "../db";
import { modelPrices } from "../db/schema";

export const LITELLM_PRICES_URL =
  "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
export const LITELLM_PRICE_SOURCE = "litellm";

const REFRESH_OK_MS = 24 * 3_600_000;
const REFRESH_RETRY_MS = 3_600_000;
const FETCH_TIMEOUT_MS = 15_000;
const INSERT_BATCH_SIZE = 500;

export interface TokenRates {
  readonly input: number;
  readonly output: number;
  readonly cacheRead: number;
  readonly cacheWrite5m: number;
  /** Cache writes with a 1-hour TTL; falls back to the 5-minute rate when unpublished. */
  readonly cacheWrite1h: number;
}

export interface ModelPrice {
  readonly standard: TokenRates;
  readonly fast: TokenRates | null;
  readonly ultrafast: TokenRates | null;
}

export type PriceTable = ReadonlyMap<string, ModelPrice>;

type LiteLlmEntry = Readonly<Record<string, unknown>>;

function finiteNonNeg(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null;
}

/**
 * Read per-channel rates for one speed suffix (`""`, `"_priority"`, `"_ultrafast"`).
 * Missing cache rates fall back to scaling the standard tier's cache/input ratio (when present),
 * or to `input` pricing; a missing 1-hour write rate falls back to the 5-minute write rate.
 */
function readTokenRates(
  entry: LiteLlmEntry,
  suffix: string,
  standard?: TokenRates,
): TokenRates | null {
  const input = finiteNonNeg(entry[`input_cost_per_token${suffix}`]);
  const output = finiteNonNeg(entry[`output_cost_per_token${suffix}`]);
  if (input === null || output === null) return null;

  const cacheRate = (
    name: string,
    field: "cacheRead" | "cacheWrite5m" | "cacheWrite1h",
    fallback = input,
  ): number =>
    finiteNonNeg(entry[`${name}${suffix}`]) ??
    (standard !== undefined && standard.input > 0
      ? (standard[field] / standard.input) * input
      : fallback);

  const cacheWrite5m = cacheRate("cache_creation_input_token_cost", "cacheWrite5m");
  return {
    input,
    output,
    cacheRead: cacheRate("cache_read_input_token_cost", "cacheRead"),
    cacheWrite5m,
    cacheWrite1h: cacheRate(
      "cache_creation_input_token_cost_above_1hr",
      "cacheWrite1h",
      cacheWrite5m,
    ),
  };
}

function scaleTokenRates(rates: TokenRates, multiple: number): TokenRates {
  return {
    input: rates.input * multiple,
    output: rates.output * multiple,
    cacheRead: rates.cacheRead * multiple,
    cacheWrite5m: rates.cacheWrite5m * multiple,
    cacheWrite1h: rates.cacheWrite1h * multiple,
  };
}

function fastMultiplier(entry: LiteLlmEntry): number | null {
  const specific = entry["provider_specific_entry"];
  if (typeof specific !== "object" || specific === null) return null;
  const fast = finiteNonNeg((specific as Record<string, unknown>)["fast"]);
  return fast !== null && fast > 0 ? fast : null;
}

function readSpeedRates(entry: LiteLlmEntry, standard: TokenRates): ModelPrice {
  const multiple = fastMultiplier(entry);
  return {
    standard,
    fast:
      multiple === null
        ? readTokenRates(entry, "_priority", standard)
        : scaleTokenRates(standard, multiple),
    ultrafast: readTokenRates(entry, "_ultrafast", standard),
  };
}

// LiteLLM prefixes for the model makers' own APIs; their price beats a cloud's or reseller's for a bare name.
const FIRST_PARTY_PROVIDERS = new Set(["anthropic", "openai", "xai"]);

function normalizeRateKey(model: string): string {
  return model.trim().toLowerCase();
}

function bareModelName(key: string): string {
  const slash = key.lastIndexOf("/");
  return slash === -1 ? key : key.slice(slash + 1);
}

// Only Bedrock's base ID gives a bare alias; its regional (us., eu.) and GovCloud IDs carry markups.
function bedrockBaseModelName(key: string): string {
  return key.startsWith("anthropic.") ? key.slice("anthropic.".length) : key;
}

// Price Claude's bracketed context variants (e.g. `[1m]`) at the base name.
function stripVariantSuffix(key: string): string {
  const bracket = key.indexOf("[");
  return bracket === -1 ? key : key.slice(0, bracket);
}

function stripDateOrLatestSuffix(key: string): string {
  return key
    .replace(/-\d{8}$/, "")
    .replace(/-\d{4}-\d{2}-\d{2}$/, "")
    .replace(/-latest$/, "");
}

function sameTokenRates(a: TokenRates | null, b: TokenRates | null): boolean {
  if (a === null || b === null) return a === b;
  return (
    a.input === b.input &&
    a.output === b.output &&
    a.cacheRead === b.cacheRead &&
    a.cacheWrite5m === b.cacheWrite5m &&
    a.cacheWrite1h === b.cacheWrite1h
  );
}

// Resellers often omit speed tiers, so a missing tier fills from the other entry instead of conflicting.
function mergeSpeedRates(a: ModelPrice, b: ModelPrice): ModelPrice | null {
  const fast = a.fast ?? b.fast;
  const ultrafast = a.ultrafast ?? b.ultrafast;
  if (
    !sameTokenRates(a.standard, b.standard) ||
    !sameTokenRates(fast, b.fast ?? fast) ||
    !sameTokenRates(ultrafast, b.ultrafast ?? ultrafast)
  ) {
    return null;
  }
  return { standard: a.standard, fast, ultrafast };
}

/**
 * Parse LiteLLM's `model_prices_and_context_window.json` into a normalized price table.
 * Drops entries missing standard input or output rates to avoid understating cost.
 */
export function parseLiteLlmPrices(document: unknown): PriceTable {
  const table = new Map<string, ModelPrice>();
  if (typeof document !== "object" || document === null) return table;

  for (const [name, raw] of Object.entries(document as Record<string, unknown>)) {
    if (typeof raw !== "object" || raw === null) continue;
    const entry = raw as LiteLlmEntry;
    const standard = readTokenRates(entry, "");
    if (standard === null) continue;
    const key = normalizeRateKey(name);
    if (key.length === 0) continue;
    table.set(key, readSpeedRates(entry, standard));
  }

  const aliasCandidates = new Map<string, { price: ModelPrice | null; firstParty: boolean }>();
  for (const [key, price] of table) {
    const slash = key.indexOf("/");
    const alias = slash === -1 ? bedrockBaseModelName(key) : bareModelName(key);
    if (alias.length === 0 || alias === key || table.has(alias)) continue;
    const firstParty = slash !== -1 && FIRST_PARTY_PROVIDERS.has(key.slice(0, slash));
    const held = aliasCandidates.get(alias);
    if (held === undefined || (firstParty && !held.firstParty)) {
      aliasCandidates.set(alias, { price, firstParty });
    } else if (held.price !== null && firstParty === held.firstParty) {
      aliasCandidates.set(alias, { price: mergeSpeedRates(held.price, price), firstParty });
    }
  }
  for (const [alias, { price }] of aliasCandidates) {
    if (price !== null) table.set(alias, price);
  }

  return table;
}

// Synthetic messages are unbilled; bare family names are generation-ambiguous and remain unpriced.
const UNPRICEABLE_MODELS = new Set([
  "<synthetic>",
  "synthetic",
  "opus",
  "sonnet",
  "haiku",
  "fable",
]);

/**
 * Look up a model's per-speed prices with T3 Code's normalization:
 * trim/lowercase, strip bracketed variants (`[1m]`), try exact key then bare name,
 * and finally fall back to stripping trailing date (`-YYYYMMDD`, `-YYYY-MM-DD`) or `-latest`.
 */
export function lookupModelPrice(table: PriceTable, model: string): ModelPrice | null {
  const key = stripVariantSuffix(normalizeRateKey(model));
  const bare = bareModelName(key);
  if (bare.length === 0 || UNPRICEABLE_MODELS.has(bare)) return null;

  const exact = table.get(key) ?? (bare !== key ? table.get(bare) : undefined);
  if (exact !== undefined) return exact;

  const strippedKey = stripDateOrLatestSuffix(key);
  const strippedBare = bareModelName(strippedKey);
  if (strippedBare.length === 0 || UNPRICEABLE_MODELS.has(strippedBare)) return null;
  if (strippedKey !== key) {
    const found =
      table.get(strippedKey) ??
      (strippedBare !== strippedKey ? table.get(strippedBare) : undefined);
    if (found !== undefined) return found;
  }
  return null;
}

/**
 * Compute API-equivalent USD for token channels at `speed`.
 * Falls back to `standard` when the model publishes no separate rate for `fast` or `ultrafast`.
 * `reasoning` tokens are already inside `output` and are never passed or billed separately.
 */
export function priceBucketUsd(
  price: ModelPrice,
  channels: {
    uncachedInput: number;
    cacheRead: number;
    cacheWrite5m: number;
    cacheWrite1h: number;
    output: number;
  },
  speed: string,
): number {
  const rates =
    speed === "ultrafast"
      ? (price.ultrafast ?? price.standard)
      : speed === "fast"
        ? (price.fast ?? price.standard)
        : price.standard;
  return (
    channels.uncachedInput * rates.input +
    channels.cacheRead * rates.cacheRead +
    channels.cacheWrite5m * rates.cacheWrite5m +
    channels.cacheWrite1h * rates.cacheWrite1h +
    channels.output * rates.output
  );
}

// ---------------------------------------------------------------------------
// Database persistence & scheduled refresh
// ---------------------------------------------------------------------------

export interface PriceDbLike {
  transaction: <T>(
    fn: (tx: {
      delete: typeof db.delete;
      insert: typeof db.insert;
    }) => Promise<T>,
  ) => Promise<T>;
}

/**
 * Replace the entire `model_prices` table atomically in a single transaction so removed or
 * newly ambiguous aliases never linger and a partial failure never leaves a mixed generation.
 */
export async function replaceModelPrices(
  table: PriceTable,
  source = LITELLM_PRICE_SOURCE,
  fetchedAt = new Date(),
  dbConn: PriceDbLike = db,
): Promise<number> {
  const rows: Array<typeof modelPrices.$inferInsert> = [];
  for (const [model, price] of table) {
    const push = (speed: UsageSpeed, rates: TokenRates) => {
      rows.push({
        model,
        speed,
        input: String(rates.input),
        output: String(rates.output),
        cacheRead: String(rates.cacheRead),
        cacheWrite5m: String(rates.cacheWrite5m),
        cacheWrite1h: String(rates.cacheWrite1h),
        source,
        fetchedAt,
      });
    };
    push("standard", price.standard);
    if (price.fast !== null) push("fast", price.fast);
    if (price.ultrafast !== null) push("ultrafast", price.ultrafast);
  }
  if (rows.length === 0) return 0;

  await dbConn.transaction(async (tx) => {
    await tx.delete(modelPrices);
    for (let i = 0; i < rows.length; i += INSERT_BATCH_SIZE) {
      await tx.insert(modelPrices).values(rows.slice(i, i + INSERT_BATCH_SIZE));
    }
  });
  return rows.length;
}

export async function loadModelPrices(): Promise<{
  table: PriceTable;
  fetchedAtMs: number | null;
}> {
  const rows = await db.select().from(modelPrices);
  const grouped = new Map<
    string,
    { standard: TokenRates | null; fast: TokenRates | null; ultrafast: TokenRates | null }
  >();
  let latestFetchedMs: number | null = null;

  for (const r of rows) {
    const input = Number(r.input);
    const output = Number(r.output);
    const cacheRead = Number(r.cacheRead);
    const cacheWrite5m = Number(r.cacheWrite5m);
    const cacheWrite1h = Number(r.cacheWrite1h);
    if (
      !Number.isFinite(input) ||
      !Number.isFinite(output) ||
      !Number.isFinite(cacheRead) ||
      !Number.isFinite(cacheWrite5m) ||
      !Number.isFinite(cacheWrite1h)
    ) {
      continue;
    }
    const rates: TokenRates = { input, output, cacheRead, cacheWrite5m, cacheWrite1h };
    let acc = grouped.get(r.model);
    if (!acc) {
      acc = { standard: null, fast: null, ultrafast: null };
      grouped.set(r.model, acc);
    }
    if (r.speed === "standard") {
      acc.standard = rates;
    } else if (r.speed === "fast") {
      acc.fast = rates;
    } else if (r.speed === "ultrafast") {
      acc.ultrafast = rates;
    }
    const ts = r.fetchedAt.getTime();
    if (latestFetchedMs === null || ts > latestFetchedMs) {
      latestFetchedMs = ts;
    }
  }

  const table = new Map<string, ModelPrice>();
  for (const [model, acc] of grouped) {
    if (acc.standard === null) continue;
    table.set(model, {
      standard: acc.standard,
      fast: acc.fast,
      ultrafast: acc.ultrafast,
    });
  }

  return { table, fetchedAtMs: latestFetchedMs };
}

/**
 * Fetch LiteLLM's public price JSON once and atomically replace `model_prices`.
 * A failed fetch keeps the last stored table untouched and returns `false`.
 */
export async function refreshModelPricesOnce(
  fetchImpl: typeof fetch = fetch,
  dbConn: PriceDbLike = db,
): Promise<boolean> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), FETCH_TIMEOUT_MS);
  try {
    const resp = await fetchImpl(LITELLM_PRICES_URL, {
      method: "GET",
      signal: controller.signal,
    });
    if (!resp.ok) {
      console.warn(
        `[aoc-server] LiteLLM price fetch returned HTTP ${resp.status}; keeping stored prices`,
      );
      return false;
    }
    const doc: unknown = await resp.json();
    const table = parseLiteLlmPrices(doc);
    if (table.size === 0) {
      console.warn("[aoc-server] LiteLLM price table parsed empty; keeping stored prices");
      return false;
    }
    const count = await replaceModelPrices(table, LITELLM_PRICE_SOURCE, new Date(), dbConn);
    console.log(`[aoc-server] Updated ${count} model speed-tier prices from LiteLLM`);
    return true;
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    console.warn(`[aoc-server] LiteLLM price fetch failed (${msg}); keeping stored prices`);
    return false;
  } finally {
    clearTimeout(timer);
  }
}

let refreshTimer: ReturnType<typeof setTimeout> | null = null;

/** Start the background LiteLLM price refresh loop (startup + every 24h; 1h retry on failure). */
export function startPriceRefresher(): void {
  if (refreshTimer !== null) return;
  const run = async () => {
    const ok = await refreshModelPricesOnce();
    const delay = ok ? REFRESH_OK_MS : REFRESH_RETRY_MS;
    refreshTimer = setTimeout(() => {
      void run();
    }, delay);
  };
  void run();
}
