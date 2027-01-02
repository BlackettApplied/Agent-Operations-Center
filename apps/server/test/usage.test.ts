/**
 * Token usage feature tests (phase 1):
 * - LiteLLM per-speed price table parsing, lookup, and atomic table replacement (fixture only, no network calls)
 * - End-to-end signed `POST /api/v1/telemetry/events` route test for `usage.tokens` (`session: null`)
 *   and explicit per-event rejection of out-of-bounds / malformed payloads
 * - `usage.tokens` ingest replace-semantics
 * - `recordQuotas` history guard (expired or WINS-rejected readings never write `account_quota_minutes`)
 * - Weekly quota-aligned window math, USD/pct ratios, unattributed group, and route auth/validation
 */
import { describe, expect, test } from "bun:test";
import type { EventBatchResponse, EventEnvelope, QuotaReading } from "@aoc/protocol";
import type { SQL } from "drizzle-orm";
import { PgDialect } from "drizzle-orm/pg-core";
import {
  canonicalString,
  encodeBase64Url,
  HEADER_NONCE,
  HEADER_REG,
  HEADER_SIG,
  HEADER_TS,
} from "../src/auth/signature";
import { db } from "../src/db";
import { applyEventInTx, createBatchRuntimeScratch, type DbTx } from "../src/projection/engine";
import { quotaMinuteValueToRecord, recordQuotas } from "../src/quota/store";
import {
  lookupModelPrice,
  parseLiteLlmPrices,
  priceBucketUsd,
  refreshModelPricesOnce,
  replaceModelPrices,
  type PriceDbLike,
} from "../src/usage/pricing";
import {
  aggregateAccountsUsage,
  buildWeeklyWindows,
  cleanTokenBuckets,
  ingestTokenUsageBuckets,
  MAX_PG_INT32,
  parseWeeksParam,
  validateUsageTokensPayload,
  WEEK_MS,
  type SqlExecutor,
} from "../src/usage/store";
import { loadApp, OWNER_COOKIE } from "./helpers";

const app = await loadApp();
const pgDialect = new PgDialect();

const LITELLM_FIXTURE = {
  // Reseller listed before first-party: first-party must still win the bare alias.
  "openrouter/claude-sonnet-4-5": {
    input_cost_per_token: 0.000009,
    output_cost_per_token: 0.000045,
  },
  "anthropic/claude-sonnet-4-5": {
    input_cost_per_token: 0.000003,
    output_cost_per_token: 0.000015,
    cache_read_input_token_cost: 0.0000003,
    cache_creation_input_token_cost: 0.00000375,
    cache_creation_input_token_cost_above_1hr: 0.000006,
    provider_specific_entry: { fast: 6 },
  },
  // OpenAI model with 2x priority (`_priority`) and 3x ultrafast (`_ultrafast`) rates.
  "openai/gpt-6.2-sol": {
    input_cost_per_token: 0.000002,
    output_cost_per_token: 0.00001,
    cache_read_input_token_cost: 0.0000001,
    input_cost_per_token_priority: 0.000004,
    output_cost_per_token_priority: 0.00002,
    cache_read_input_token_cost_priority: 0.0000002,
    input_cost_per_token_ultrafast: 0.000006,
    output_cost_per_token_ultrafast: 0.00003,
    cache_read_input_token_cost_ultrafast: 0.0000003,
  },
  // OpenAI model with priority tier (non-uniform output multiplier) and missing 1h write rate.
  "openai/gpt-5.4": {
    input_cost_per_token: 0.0000025,
    output_cost_per_token: 0.000015,
    cache_read_input_token_cost: 0.00000025,
    input_cost_per_token_priority: 0.000005,
    output_cost_per_token_priority: 0.00003,
  },
  // Model with missing cache rates (must fall back to input rate).
  "gpt-5-mini": {
    input_cost_per_token: 0.000001,
    output_cost_per_token: 0.000004,
  },
  // Bedrock base ID yields bare alias; regional markup does not.
  "anthropic.claude-haiku-4-5": {
    input_cost_per_token: 0.000001,
    output_cost_per_token: 0.000005,
  },
  "us.anthropic.claude-regional-only": {
    input_cost_per_token: 0.000002,
    output_cost_per_token: 0.00001,
  },
  // Incomplete entry (missing output) must be dropped.
  "broken-model": {
    input_cost_per_token: 0.000001,
  },
};

/** Simulates Postgres `token_usage_minutes` ON CONFLICT (installation_id, ...) DO UPDATE semantics. */
function createFakeTokenTable() {
  const rows = new Map<string, Record<string, unknown>>();
  const queries: string[] = [];
  const executor: SqlExecutor = {
    async execute(q: SQL) {
      const compiled = pgDialect.sqlToQuery(q);
      queries.push(compiled.sql);
      if (compiled.sql.includes("INSERT INTO token_usage_minutes")) {
        const [
          installationId,
          machineId,
          provider,
          account,
          model,
          speed,
          bucketAt,
          uncachedInput,
          cacheRead,
          cacheWrite5m,
          cacheWrite1h,
          output,
          reasoning,
          requests,
          updatedAt,
        ] = compiled.params;
        const pk = `${installationId}|${provider}|${account}|${model}|${speed}|${bucketAt}`;
        // Replace on conflict (matching SQL DO UPDATE SET col = EXCLUDED.col, updating machine_id).
        rows.set(pk, {
          installationId,
          machineId,
          provider,
          account,
          model,
          speed,
          bucketAt,
          uncachedInput,
          cacheRead,
          cacheWrite5m,
          cacheWrite1h,
          output,
          reasoning,
          requests,
          updatedAt,
        });
      }
      return [];
    },
  };
  return { rows, queries, executor };
}

describe("LiteLLM per-speed price parsing, lookup, and atomic refresh", () => {
  const table = parseLiteLlmPrices(LITELLM_FIXTURE);

  test("prefers first-party Anthropic/OpenAI over resellers and parses standard/fast/ultrafast rates", () => {
    const sonnet = lookupModelPrice(table, "claude-sonnet-4-5");
    expect(sonnet).toEqual({
      standard: {
        input: 0.000003,
        output: 0.000015,
        cacheRead: 0.0000003,
        cacheWrite5m: 0.00000375,
        cacheWrite1h: 0.000006,
      },
      fast: {
        input: 0.000003 * 6,
        output: 0.000015 * 6,
        cacheRead: 0.0000003 * 6,
        cacheWrite5m: 0.00000375 * 6,
        cacheWrite1h: 0.000006 * 6,
      },
      ultrafast: null,
    });

    // 2x fast (_priority) and 3x ultrafast (_ultrafast) per-channel rates.
    const sol = lookupModelPrice(table, "gpt-6.2-sol");
    expect(sol).toEqual({
      standard: {
        input: 0.000002,
        output: 0.00001,
        cacheRead: 0.0000001,
        cacheWrite5m: 0.000002,
        cacheWrite1h: 0.000002,
      },
      fast: {
        input: 0.000004,
        output: 0.00002,
        cacheRead: 0.0000002,
        cacheWrite5m: 0.000004,
        cacheWrite1h: 0.000004,
      },
      ultrafast: {
        input: 0.000006,
        output: 0.00003,
        cacheRead: 0.0000003,
        cacheWrite5m: 0.000006,
        cacheWrite1h: 0.000006,
      },
    });

    // Priority tier scales missing cache_read proportionally from standard.
    const gpt54 = lookupModelPrice(table, "gpt-5.4");
    expect(gpt54).toEqual({
      standard: {
        input: 0.0000025,
        output: 0.000015,
        cacheRead: 0.00000025,
        cacheWrite5m: 0.0000025,
        cacheWrite1h: 0.0000025,
      },
      fast: {
        input: 0.000005,
        output: 0.00003,
        cacheRead: 0.0000005,
        cacheWrite5m: 0.000005,
        cacheWrite1h: 0.000005,
      },
      ultrafast: null,
    });

    const mini = lookupModelPrice(table, "gpt-5-mini");
    expect(mini).toEqual({
      standard: {
        input: 0.000001,
        output: 0.000004,
        cacheRead: 0.000001,
        cacheWrite5m: 0.000001,
        cacheWrite1h: 0.000001,
      },
      fast: null,
      ultrafast: null,
    });

    // Incomplete entry is dropped.
    expect(lookupModelPrice(table, "broken-model")).toBeNull();
  });

  test("Grok uses xAI's bare alias and the same Claude and GPT prices as other agents", () => {
    const prices = parseLiteLlmPrices({
      ...LITELLM_FIXTURE,
      "reseller/grok-4.6": { input_cost_per_token: 0.00002, output_cost_per_token: 0.00008 },
      "xai/grok-4.6": { input_cost_per_token: 0.000002, output_cost_per_token: 0.000006, cache_read_input_token_cost: 0.0000005 },
    });
    const nowMs = Date.parse("2026-12-09T12:00:00Z");
    const usage = aggregateAccountsUsage({
      prices, pricesFetchedAtMs: null, nowMs, weeks: 1, quotas: [], quotaMinutes: [],
      tokenRows: ["grok-4.6", "grok-4.7", "claude-sonnet-4-5", "gpt-5-mini"].map(model => ({
        provider: "grok", account: "aaaa", model, speed: "standard", bucketAtMs: nowMs - 60000,
        uncachedInput: 1e6, cacheRead: 1e6, cacheWrite5m: 0, cacheWrite1h: 0, output: 1e6, reasoning: 100, requests: 1,
      })),
    });
    const week = usage.accounts[0].windows[0];
    expect(week.totals.totalTokens).toBe(12e6);
    expect(week.unpricedTokens).toBe(3e6);
    expect(Object.fromEntries(week.models.map(m => [m.model, m.usd]))).toEqual({
      "grok-4.6": 8.5, "grok-4.7": null, "claude-sonnet-4-5": 18.3, "gpt-5-mini": 6,
    });
    expect(usage.last30Days.unpricedTokens).toBe(3e6);
  });

  test("normalizes bare names, bracketed variants, date suffixes, Bedrock base IDs, and unpriceable names", () => {
    expect(lookupModelPrice(table, "  Claude-Sonnet-4-5[1m] ")?.standard.input).toBe(0.000003);
    expect(lookupModelPrice(table, "claude-sonnet-4-5-20250929")?.standard.input).toBe(0.000003);
    expect(lookupModelPrice(table, "gpt-5.4-2026-03-01")?.standard.input).toBe(0.0000025);
    expect(lookupModelPrice(table, "gpt-5-mini-latest")?.standard.input).toBe(0.000001);
    expect(lookupModelPrice(table, "claude-haiku-4-5")?.standard.input).toBe(0.000001);
    expect(lookupModelPrice(table, "claude-regional-only")).toBeNull();
    expect(lookupModelPrice(table, "<synthetic>")).toBeNull();
    expect(lookupModelPrice(table, "opus")).toBeNull();
    expect(lookupModelPrice(table, "sonnet")).toBeNull();
    expect(lookupModelPrice(table, "haiku")).toBeNull();
  });

  test("priceBucketUsd bills standard, 2x fast, and 3x ultrafast rates accurately", () => {
    const sol = lookupModelPrice(table, "gpt-6.2-sol")!;
    const channels = {
      uncachedInput: 1_000_000,
      cacheRead: 1_000_000,
      cacheWrite5m: 0,
      cacheWrite1h: 0,
      output: 1_000_000,
    };
    // standard: 2 + 0.1 + 10 = $12.10
    expect(priceBucketUsd(sol, channels, "standard")).toBeCloseTo(12.1, 6);
    // fast (2x): 4 + 0.2 + 20 = $24.20
    expect(priceBucketUsd(sol, channels, "fast")).toBeCloseTo(24.2, 6);
    // ultrafast (3x): 6 + 0.3 + 30 = $36.30
    expect(priceBucketUsd(sol, channels, "ultrafast")).toBeCloseTo(36.3, 6);

    // Model without ultrafast falls back to standard for ultrafast, while fast uses 6x.
    const sonnet = lookupModelPrice(table, "claude-sonnet-4-5")!;
    const sonnetChannels = {
      uncachedInput: 1_000_000,
      cacheRead: 1_000_000,
      cacheWrite5m: 1_000_000,
      cacheWrite1h: 1_000_000,
      output: 1_000_000,
    };
    expect(priceBucketUsd(sonnet, sonnetChannels, "standard")).toBeCloseTo(28.05, 6);
    expect(priceBucketUsd(sonnet, sonnetChannels, "fast")).toBeCloseTo(28.05 * 6, 6);
    expect(priceBucketUsd(sonnet, sonnetChannels, "ultrafast")).toBeCloseTo(28.05, 6);
  });

  test("replaceModelPrices atomically deletes and replaces all rows in one transaction", async () => {
    let txCount = 0;
    let stored: Array<{ model: string; speed: string }> = [
      { model: "stale-removed-model", speed: "standard" },
    ];
    const fakeDb: PriceDbLike = {
      async transaction(fn) {
        txCount += 1;
        const next: Array<{ model: string; speed: string }> = [...stored];
        const tx = {
          delete: () => {
            next.length = 0;
            return Promise.resolve();
          },
          insert: () => ({
            values: (batch: Array<{ model: string; speed: string }>) => {
              next.push(...batch);
              return Promise.resolve();
            },
          }),
        };
        const out = await fn(tx as unknown as Parameters<typeof fn>[0]);
        stored = next;
        return out;
      },
    };

    const smallTable = parseLiteLlmPrices({
      "openai/gpt-6.2-sol": LITELLM_FIXTURE["openai/gpt-6.2-sol"],
    });
    const written = await replaceModelPrices(smallTable, "litellm", new Date(), fakeDb);
    expect(txCount).toBe(1);
    // Both "openai/gpt-6.2-sol" and its bare alias "gpt-6.2-sol", x3 speeds each = 6 rows.
    expect(written).toBe(6);
    expect(stored.some((r) => r.model === "stale-removed-model")).toBe(false);
    expect(
      stored.filter((r) => r.model === "gpt-6.2-sol").map((r) => r.speed).sort(),
    ).toEqual(["fast", "standard", "ultrafast"]);
  });

  test("refreshModelPricesOnce returns false gracefully on fetch failure", async () => {
    const ok = await refreshModelPricesOnce((async () =>
      new Response("upstream down", { status: 503 })) as unknown as typeof fetch);
    expect(ok).toBe(false);
  });
});

describe("signed POST /api/v1/telemetry/events end-to-end for usage.tokens", () => {
  async function signTelemetryPost(params: {
    regId: string;
    privateKey: CryptoKey;
    path: string;
    audience: string;
    body: string;
  }): Promise<Record<string, string>> {
    const ts = Math.floor(Date.now() / 1000);
    const nonceBytes = new Uint8Array(16);
    crypto.getRandomValues(nonceBytes);
    const nonce = encodeBase64Url(nonceBytes);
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

  test("accepts signed usage.tokens with session: null into token_usage_minutes and rejects out-of-bounds rows per-event", async () => {
    const kp = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, [
      "sign",
      "verify",
    ])) as CryptoKeyPair;
    const rawPub = new Uint8Array(await crypto.subtle.exportKey("raw", kp.publicKey));
    const pubkeyB64 = encodeBase64Url(rawPub);
    const regId = "11111111-1111-4111-8111-111111111111";
    const machineId = "22222222-2222-4222-8222-222222222222";
    const installationId = "33333333-3333-4333-8333-333333333333";
    const path = "/api/v1/telemetry/events";
    const { audience } = await import("../src/app");

    const fakeTokens = createFakeTokenTable();
    const seenEventIds = new Set<string>();
    const origSelect = db.select;
    const origTransaction = db.transaction;

    (db as unknown as Record<string, unknown>).select = () => ({
      from: () => ({ innerJoin: () => ({
        where: () => ({
          limit: async () => [{ id: regId, machineId, installationId, pubkey: pubkeyB64 }],
        }),
      }) }),
    });
    (db as unknown as Record<string, unknown>).transaction = async (
      fn: (tx: unknown) => Promise<unknown>,
    ) => {
      const fakeTx = {
        insert: () => ({
          values: (v: { eventId?: string }) => ({
            onConflictDoNothing: () => ({
              returning: async () => {
                if (v.eventId && seenEventIds.has(v.eventId)) return [];
                if (v.eventId) seenEventIds.add(v.eventId);
                return [{ id: "row-1" }];
              },
            }),
          }),
        }),
        update: () => ({
          set: () => ({
            where: async () => [],
          }),
        }),
        execute: fakeTokens.executor.execute,
      };
      return await fn(fakeTx);
    };

    try {
      const nowIso = new Date().toISOString();
      const validEnvelope: EventEnvelope = {
        v: 1,
        event_id: "ev-usage-ok-1",
        stream_id: "st-e2e-1",
        seq: 1,
        occurred_at: nowIso,
        source: {
          kind: "observer",
          provider: null,
          provider_version: null,
          adapter_version: "0.1.0",
        },
        session: null,
        turn_id: null,
        type: "usage.tokens",
        payload: {
          buckets: [
            {
              bucket_at: "2026-12-06T10:15:30.000Z",
              provider: "codex",
              account: "abcdef0123456789",
              model: "gpt-6.2-sol",
              speed: "ultrafast",
              uncached_input: 1200,
              cache_read: 4000,
              cache_write_5m: 0,
              cache_write_1h: 0,
              output: 500,
              reasoning: 200,
              requests: 3,
            },
          ],
        },
      };

      const overflowRequestsEnvelope = {
        ...validEnvelope,
        event_id: "ev-usage-bad-req",
        seq: 2,
        payload: {
          buckets: [
            {
              ...validEnvelope.payload.buckets[0],
              requests: MAX_PG_INT32 + 1,
            },
          ],
        },
      };

      const overflowChannelEnvelope = {
        ...validEnvelope,
        event_id: "ev-usage-bad-chan",
        seq: 3,
        payload: {
          buckets: [
            {
              ...validEnvelope.payload.buckets[0],
              uncached_input: 1e20, // > 2^63 - 1
            },
          ],
        },
      };

      const negativeAndFloatEnvelope = {
        ...validEnvelope,
        event_id: "ev-usage-bad-neg",
        seq: 4,
        payload: {
          buckets: [
            {
              ...validEnvelope.payload.buckets[0],
              output: -5,
            },
          ],
        },
      };

      const body = JSON.stringify({
        v: 1,
        events: [
          validEnvelope,
          overflowRequestsEnvelope,
          overflowChannelEnvelope,
          negativeAndFloatEnvelope,
        ],
      });
      const headers = await signTelemetryPost({
        regId,
        privateKey: kp.privateKey,
        path,
        audience,
        body,
      });

      const resp = await app.request(path, { method: "POST", headers, body });
      expect(resp.status).toBe(200);
      const parsed = (await resp.json()) as EventBatchResponse;
      expect(parsed.results).toHaveLength(4);
      expect(parsed.results[0]).toEqual({
        event_id: "ev-usage-ok-1",
        status: "accepted",
        reason: null,
      });
      expect(parsed.results[1]?.status).toBe("rejected");
      expect(parsed.results[1]?.reason).toContain("requests");
      expect(parsed.results[2]?.status).toBe("rejected");
      expect(parsed.results[2]?.reason).toContain("channel");
      expect(parsed.results[3]?.status).toBe("rejected");
      expect(parsed.results[3]?.reason).toContain("channel");

      // Valid event landed in token_usage_minutes with installation_id from registration and minute-floored bucket_at.
      expect(fakeTokens.rows.size).toBe(1);
      const landed = [...fakeTokens.rows.values()][0]!;
      expect(landed).toMatchObject({
        installationId,
        machineId,
        provider: "codex",
        account: "abcdef0123456789",
        model: "gpt-6.2-sol",
        speed: "ultrafast",
        bucketAt: "2026-12-06T10:15:00.000Z",
        uncachedInput: 1200,
        cacheRead: 4000,
        output: 500,
        reasoning: 200,
        requests: 3,
      });
    } finally {
      (db as unknown as Record<string, unknown>).select = origSelect;
      (db as unknown as Record<string, unknown>).transaction = origTransaction;
    }
  });

  test("same installation re-enrolled under two machine ids replaces the same bucket row instead of creating two", async () => {
    const kp1 = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, [
      "sign",
      "verify",
    ])) as CryptoKeyPair;
    const kp2 = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, [
      "sign",
      "verify",
    ])) as CryptoKeyPair;
    const pub1 = encodeBase64Url(new Uint8Array(await crypto.subtle.exportKey("raw", kp1.publicKey)));
    const pub2 = encodeBase64Url(new Uint8Array(await crypto.subtle.exportKey("raw", kp2.publicKey)));

    const installationId = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    const reg1 = "11111111-1111-4111-8111-111111111112";
    const reg2 = "11111111-1111-4111-8111-111111111113";
    const machine1 = "22222222-2222-4222-8222-222222222223";
    const machine2 = "22222222-2222-4222-8222-222222222224";
    const path = "/api/v1/telemetry/events";
    const { audience } = await import("../src/app");

    const fakeTokens = createFakeTokenTable();
    const seenEventIds = new Set<string>();
    const origSelect = db.select;
    const origTransaction = db.transaction;

    let activeReg = { id: reg1, machineId: machine1, installationId, pubkey: pub1 };
    (db as unknown as Record<string, unknown>).select = () => ({
      from: () => ({ innerJoin: () => ({
        where: () => ({
          limit: async () => [activeReg],
        }),
      }) }),
    });
    (db as unknown as Record<string, unknown>).transaction = async (
      fn: (tx: unknown) => Promise<unknown>,
    ) => {
      const fakeTx = {
        insert: () => ({
          values: (v: { eventId?: string }) => ({
            onConflictDoNothing: () => ({
              returning: async () => {
                if (v.eventId && seenEventIds.has(v.eventId)) return [];
                if (v.eventId) seenEventIds.add(v.eventId);
                return [{ id: "row-1" }];
              },
            }),
          }),
        }),
        update: () => ({
          set: () => ({
            where: async () => [],
          }),
        }),
        execute: fakeTokens.executor.execute,
      };
      return await fn(fakeTx);
    };

    try {
      const nowIso = new Date().toISOString();
      const postBucket = async (
        regId: string,
        privateKey: CryptoKey,
        eventId: string,
        output: number,
        requests: number,
      ) => {
        const body = JSON.stringify({
          v: 1,
          events: [
            {
              v: 1,
              event_id: eventId,
              stream_id: `st-${regId}`,
              seq: 1,
              occurred_at: nowIso,
              source: {
                kind: "observer",
                provider: null,
                provider_version: null,
                adapter_version: "0.1.0",
              },
              session: null,
              turn_id: null,
              type: "usage.tokens",
              payload: {
                // Even if a rogue field tried to spoof installation_id in payload, server ignores it.
                installation_id: "spoofed-install-id",
                buckets: [
                  {
                    bucket_at: "2026-12-06T10:15:00.000Z",
                    provider: "claude_code",
                    account: "abcdef0123456789",
                    model: "claude-opus-5-5",
                    speed: "standard",
                    uncached_input: 500,
                    cache_read: 2000,
                    cache_write_5m: 0,
                    cache_write_1h: 100,
                    output,
                    reasoning: 0,
                    requests,
                  },
                ],
              },
            },
          ],
        });
        const headers = await signTelemetryPost({
          regId,
          privateKey,
          path,
          audience,
          body,
        });
        const resp = await app.request(path, { method: "POST", headers, body });
        expect(resp.status).toBe(200);
        const parsed = (await resp.json()) as EventBatchResponse;
        expect(parsed.results[0]?.status).toBe("accepted");
      };

      await postBucket(reg1, kp1.privateKey, "ev-reenroll-1", 100, 1);
      expect(fakeTokens.rows.size).toBe(1);
      expect([...fakeTokens.rows.values()][0]).toMatchObject({
        installationId,
        machineId: machine1,
        output: 100,
        requests: 1,
      });

      // Same installation re-enrolls under a new registration & machine_id and re-sends the bucket
      // (with grown totals): must replace the single installation row and update machine_id.
      activeReg = { id: reg2, machineId: machine2, installationId, pubkey: pub2 };
      await postBucket(reg2, kp2.privateKey, "ev-reenroll-2", 250, 2);

      expect(fakeTokens.rows.size).toBe(1);
      expect([...fakeTokens.rows.values()][0]).toMatchObject({
        installationId,
        machineId: machine2,
        output: 250,
        requests: 2,
      });
    } finally {
      (db as unknown as Record<string, unknown>).select = origSelect;
      (db as unknown as Record<string, unknown>).transaction = origTransaction;
    }
  });
});

describe("usage.tokens ingest validation and replace semantics", () => {
  test("validateUsageTokensPayload rejects out-of-range, negative, and non-integer numbers", () => {
    const baseBucket = {
      bucket_at: "2026-12-06T10:15:00.000Z",
      provider: "claude_code",
      account: "0123456789abcdef",
      model: "claude-sonnet-4-5",
      speed: "standard",
      uncached_input: 10,
      cache_read: 20,
      cache_write_5m: 30,
      cache_write_1h: 40,
      output: 50,
      reasoning: 0,
      requests: 1,
    };
    expect(validateUsageTokensPayload({ buckets: [baseBucket] }).ok).toBe(true);
    expect(
      validateUsageTokensPayload({ buckets: [{ ...baseBucket, requests: MAX_PG_INT32 }] }).ok,
    ).toBe(true);
    expect(
      validateUsageTokensPayload({ buckets: [{ ...baseBucket, requests: MAX_PG_INT32 + 1 }] }).ok,
    ).toBe(false);
    expect(
      validateUsageTokensPayload({ buckets: [{ ...baseBucket, requests: 1.5 }] }).ok,
    ).toBe(false);
    expect(
      validateUsageTokensPayload({ buckets: [{ ...baseBucket, cache_read: 9_223_372_036_854_776_000 }] })
        .ok,
    ).toBe(false);
    expect(
      validateUsageTokensPayload({ buckets: [{ ...baseBucket, output: 12.34 }] }).ok,
    ).toBe(false);
    expect(
      validateUsageTokensPayload({ buckets: [{ ...baseBucket, reasoning: -1 }] }).ok,
    ).toBe(false);
  });

  test("cleanTokenBuckets validates fields, floors bucket_at to minute, and keeps last duplicate", () => {
    const cleaned = cleanTokenBuckets([
      {
        bucket_at: "2026-12-06T10:15:42.789Z",
        provider: "claude_code",
        account: "0123456789abcdef",
        model: "claude-sonnet-4-5",
        speed: "standard",
        uncached_input: 10,
        cache_read: 20,
        cache_write_5m: 30,
        cache_write_1h: 40,
        output: 50,
        reasoning: 0,
        requests: 1,
      },
      // Same key later in batch replaces earlier entry
      {
        bucket_at: "2026-12-06T10:15:01.000Z",
        provider: "claude_code",
        account: "0123456789abcdef",
        model: "claude-sonnet-4-5",
        speed: "standard",
        uncached_input: 99,
        cache_read: 20,
        cache_write_5m: 30,
        cache_write_1h: 40,
        output: 75,
        reasoning: 0,
        requests: 2,
      },
      // Unattributed (empty account) is allowed
      {
        bucket_at: "2026-12-06T10:16:00.000Z",
        provider: "codex",
        account: "",
        model: "gpt-5.4",
        speed: "fast",
        uncached_input: 5,
        cache_read: 0,
        cache_write_5m: 0,
        cache_write_1h: 0,
        output: 10,
        reasoning: 4,
        requests: 1,
      },
      // Invalid provider, bad account, negative count, overflowing requests -> dropped
      {
        bucket_at: "2026-12-06T10:16:00.000Z",
        provider: "antigravity",
        account: "abcd",
        model: "gemini",
        speed: "standard",
        uncached_input: 1,
        cache_read: 0,
        cache_write_5m: 0,
        cache_write_1h: 0,
        output: 1,
        reasoning: 0,
        requests: 1,
      },
      {
        bucket_at: "2026-12-06T10:16:00.000Z",
        provider: "codex",
        account: "not-hex!",
        model: "gpt-5.4",
        speed: "standard",
        uncached_input: 1,
        cache_read: 0,
        cache_write_5m: 0,
        cache_write_1h: 0,
        output: 1,
        reasoning: 0,
        requests: 1,
      },
      {
        bucket_at: "2026-12-06T10:16:00.000Z",
        provider: "codex",
        account: "",
        model: "gpt-5.4",
        speed: "standard",
        uncached_input: -5,
        cache_read: 0,
        cache_write_5m: 0,
        cache_write_1h: 0,
        output: 1,
        reasoning: 0,
        requests: 1,
      },
      {
        bucket_at: "2026-12-06T10:16:00.000Z",
        provider: "codex",
        account: "",
        model: "gpt-5.4",
        speed: "standard",
        uncached_input: 1,
        cache_read: 0,
        cache_write_5m: 0,
        cache_write_1h: 0,
        output: 1,
        reasoning: 0,
        requests: MAX_PG_INT32 + 1,
      },
    ]);

    expect(cleaned).toHaveLength(2);
    expect(cleaned[0]).toMatchObject({
      bucketAtIso: "2026-12-06T10:15:00.000Z",
      uncachedInput: 99,
      output: 75,
      requests: 2,
    });
    expect(cleaned[1]).toMatchObject({
      bucketAtIso: "2026-12-06T10:16:00.000Z",
      account: "",
      speed: "fast",
    });
  });

  test("ingestTokenUsageBuckets issues ON CONFLICT (installation_id, ...) DO UPDATE replacing totals and updating machine_id", async () => {
    const fake = createFakeTokenTable();
    const installationId = "99999999-9999-4999-8999-999999999999";
    const machineId1 = "11111111-1111-4111-8111-111111111111";
    const machineId2 = "22222222-2222-4222-8222-222222222222";
    const t1 = new Date("2026-12-06T10:16:00.000Z");
    const t2 = new Date("2026-12-06T10:17:00.000Z");

    const count1 = await ingestTokenUsageBuckets(
      fake.executor,
      installationId,
      machineId1,
      [
        {
          bucket_at: "2026-12-06T10:15:00.000Z",
          provider: "claude_code",
          account: "aaaa1111bbbb2222",
          model: "claude-sonnet-4-5",
          speed: "standard",
          uncached_input: 100,
          cache_read: 500,
          cache_write_5m: 0,
          cache_write_1h: 200,
          output: 50,
          reasoning: 0,
          requests: 1,
        },
      ],
      t1,
    );
    expect(count1).toBe(1);
    expect(fake.queries[0]).toContain(
      "ON CONFLICT (installation_id, provider, account, model, speed, bucket_at) DO UPDATE SET",
    );
    expect(fake.queries[0]).toContain("machine_id = EXCLUDED.machine_id");
    expect(fake.queries[0]).toContain("uncached_input = EXCLUDED.uncached_input");
    expect(fake.queries[0]).not.toContain("+ EXCLUDED.");

    const env: EventEnvelope = {
      v: 1,
      event_id: "ev-2",
      stream_id: "st-1",
      seq: 2,
      occurred_at: t2.toISOString(),
      source: {
        kind: "observer",
        provider: null,
        provider_version: null,
        adapter_version: "0.1.0",
      },
      session: null,
      turn_id: null,
      type: "usage.tokens",
      payload: {
        buckets: [
          {
            bucket_at: "2026-12-06T10:15:00.000Z",
            provider: "claude_code",
            account: "aaaa1111bbbb2222",
            model: "claude-sonnet-4-5",
            speed: "standard",
            uncached_input: 250,
            cache_read: 900,
            cache_write_5m: 0,
            cache_write_1h: 200,
            output: 120,
            reasoning: 0,
            requests: 2,
          },
        ],
      },
    };
    await applyEventInTx(
      fake.executor as unknown as DbTx,
      machineId2,
      env,
      t2,
      createBatchRuntimeScratch(),
      installationId,
    );

    expect(fake.rows.size).toBe(1);
    const row = [...fake.rows.values()][0]!;
    expect(row.installationId).toBe(installationId);
    expect(row.machineId).toBe(machineId2);
    expect(row.uncachedInput).toBe(250);
    expect(row.cacheRead).toBe(900);
    expect(row.output).toBe(120);
    expect(row.requests).toBe(2);
  });
});

describe("recordQuotas atomic WINS upsert and history guard", () => {
  interface HeldQuota {
    usedPct: number | null;
    resetsAtMs: number | null;
    observedAtMs: number | null;
  }

  test("quotaMinuteValueToRecord records only when upsert returned a row and resets_at is future or null", () => {
    const serverNow = new Date("2026-12-03T00:05:00.000Z");
    // Empty RETURNING (conflict rejected by WHERE <WINS>) -> never record.
    expect(
      quotaMinuteValueToRecord(
        [],
        { used_pct: 50, resets_at: "2026-12-10T00:00:00.000Z" },
        serverNow,
      ),
    ).toBeNull();
    // Returned row with null used_pct -> never record.
    expect(
      quotaMinuteValueToRecord(
        [{ used_pct: null }],
        { used_pct: null, resets_at: "2026-12-10T00:00:00.000Z" },
        serverNow,
      ),
    ).toBeNull();
    // Returned row with expired resets_at -> never record.
    expect(
      quotaMinuteValueToRecord(
        [{ used_pct: 95 }],
        { used_pct: 95, resets_at: "2026-12-03T00:00:00.000Z" },
        serverNow,
      ),
    ).toBeNull();
    // Returned row with resets_at == serverNow -> not strictly in future -> never record.
    expect(
      quotaMinuteValueToRecord(
        [{ used_pct: 95 }],
        { used_pct: 95, resets_at: serverNow.toISOString() },
        serverNow,
      ),
    ).toBeNull();
    // Returned row with future resets_at -> record.
    expect(
      quotaMinuteValueToRecord(
        [{ used_pct: 18 }],
        { used_pct: 18, resets_at: "2026-12-10T00:00:00.000Z" },
        serverNow,
      ),
    ).toBe(18);
    // Returned row with null resets_at -> record.
    expect(
      quotaMinuteValueToRecord(
        [{ used_pct: 12 }],
        { used_pct: 12, resets_at: null },
        serverNow,
      ),
    ).toBe(12);
  });

  /** Simulates Postgres `INSERT ... ON CONFLICT DO UPDATE ... WHERE <WINS> RETURNING q.used_pct`. */
  function createFakeQuotaTx(nowMs: number) {
    const held = new Map<string, HeldQuota>();
    const historyWrites: Array<{ account: string; usedPct: number; at: string }> = [];
    const metadataUpdates: string[] = [];
    const upsertSqls: string[] = [];
    const SAME_WEEK_MS = 3_600_000;

    const tx = {
      async execute(q: SQL) {
        const compiled = pgDialect.sqlToQuery(q);
        if (compiled.sql.includes("INSERT INTO account_quotas")) {
          upsertSqls.push(compiled.sql);
          const [
            provider,
            account,
            pool,
            _label,
            rawUsed,
            rawResets,
            rawObserved,
          ] = compiled.params as [
            string,
            string,
            string,
            string | null,
            number | null,
            string | null,
            string | null,
          ];
          const key = `${provider}|${account}|${pool}`;
          const prev = held.get(key);
          const incUsed = rawUsed;
          const incResets = rawResets ? Date.parse(rawResets) : null;
          const incObs = rawObserved ? Date.parse(rawObserved) : null;

          if (!prev) {
            held.set(key, { usedPct: incUsed, resetsAtMs: incResets, observedAtMs: incObs });
            return [{ used_pct: incUsed }];
          }

          // Exact mirror of `WINS` in apps/server/src/quota/store.ts.
          const laterWeek =
            incResets !== null &&
            prev.resetsAtMs !== null &&
            incResets > prev.resetsAtMs + SAME_WEEK_MS;
          const wins =
            incUsed !== null &&
            (prev.usedPct === null ||
              ((incResets === null || incResets > nowMs) &&
                ((prev.resetsAtMs !== null && prev.resetsAtMs <= nowMs) ||
                  (prev.resetsAtMs === null && incResets !== null) ||
                  laterWeek ||
                  prev.observedAtMs === null ||
                  (incObs !== null && incObs > prev.observedAtMs))));

          if (!wins) {
            // `ON CONFLICT DO UPDATE ... WHERE <WINS> RETURNING` returns 0 rows when WHERE fails.
            return [];
          }
          held.set(key, {
            usedPct: incUsed,
            resetsAtMs:
              incResets ?? (prev.resetsAtMs !== null && prev.resetsAtMs > nowMs ? prev.resetsAtMs : null),
            observedAtMs: incObs,
          });
          return [{ used_pct: incUsed }];
        }
        // The plan has its own update, whether or not the figure wins.
        if (compiled.sql.includes("UPDATE account_quotas") && !compiled.sql.includes("SET plan =")) {
          metadataUpdates.push(compiled.sql);
          return [];
        }
        if (compiled.sql.includes("INSERT INTO account_quota_minutes")) {
          const [_provider, account, _pool, at, usedPct] = compiled.params as [
            string,
            string,
            string,
            string,
            number,
          ];
          historyWrites.push({ account, usedPct, at });
        }
        return [];
      },
    };
    return { tx: tx as unknown as DbTx, held, historyWrites, metadataUpdates, upsertSqls };
  }

  test("uses atomic WHERE <WINS> RETURNING upsert (no pre-read CTE) and writes history only when accepted and resets_at is future or null", async () => {
    const serverNow = new Date("2026-12-03T00:05:00.000Z"); // 5 minutes into the new week
    const fake = createFakeQuotaTx(serverNow.getTime());
    const machineId = "11111111-1111-4111-8111-111111111111";

    const mkReading = (over: Partial<QuotaReading>): QuotaReading => ({
      signed_out: false,
      login_expires_at: null,
      provider: "claude_code",
      account: "aaaa1111bbbb2222",
      pool: null,
      label: "alice@example.test",
      plan: "Max",
      used_pct: 95,
      resets_at: "2026-12-03T00:00:00.000Z", // expired 5 min ago
      observed_at: "2026-12-02T23:55:00.000Z",
      source: "cache",
      ...over,
    });

    // 1. Expired cached reading arriving on a fresh account -> MUST NOT land in new week's history.
    await recordQuotas(fake.tx, machineId, [mkReading({})], serverNow);
    expect(fake.historyWrites).toHaveLength(0);
    expect(fake.upsertSqls[0]).toContain("WHERE EXCLUDED.used_pct IS NOT NULL");
    expect(fake.upsertSqls[0]).toContain("RETURNING q.used_pct");
    expect(fake.upsertSqls[0]).not.toContain("prev AS");

    // 2. Second expired cached reading -> WINS is false -> 0 rows returned -> metadata updated, no history.
    await recordQuotas(fake.tx, machineId, [mkReading({ used_pct: 96 })], serverNow);
    expect(fake.historyWrites).toHaveLength(0);
    expect(fake.metadataUpdates).toHaveLength(1);

    // 3. New week's live reading (resets_at in future) -> WINS is true -> written to history (5%).
    await recordQuotas(
      fake.tx,
      machineId,
      [
        mkReading({
          used_pct: 5,
          resets_at: "2026-12-10T00:00:00.000Z",
          observed_at: "2026-12-03T00:05:00.000Z",
          source: "live",
        }),
      ],
      serverNow,
    );
    expect(fake.historyWrites).toHaveLength(1);
    expect(fake.historyWrites[0]?.usedPct).toBe(5);

    // 4. Stale reading for the same future week (older observed_at, higher used_pct=80) -> WINS is false -> NOT written.
    await recordQuotas(
      fake.tx,
      machineId,
      [
        mkReading({
          used_pct: 80,
          resets_at: "2026-12-10T00:00:00.000Z",
          observed_at: "2026-12-03T00:01:00.000Z",
          source: "cache",
        }),
      ],
      serverNow,
    );
    expect(fake.historyWrites).toHaveLength(1);
    expect(fake.metadataUpdates).toHaveLength(2);

    // 5. Accepted reading with resets_at = null -> written to history.
    await recordQuotas(
      fake.tx,
      machineId,
      [
        mkReading({
          account: "bbbb2222cccc3333",
          used_pct: 12,
          resets_at: null,
          observed_at: "2026-12-03T00:05:00.000Z",
          source: "live",
        }),
      ],
      serverNow,
    );
    expect(fake.historyWrites).toHaveLength(2);
    expect(fake.historyWrites[1]).toMatchObject({ account: "bbbb2222cccc3333", usedPct: 12 });
  });
});

describe("accounts usage windows, ratios, and route validation", () => {
  test("parseWeeksParam handles defaults, clamping, and invalid inputs", () => {
    expect(parseWeeksParam(undefined)).toBe(8);
    expect(parseWeeksParam("")).toBe(8);
    expect(parseWeeksParam("4")).toBe(4);
    expect(parseWeeksParam("26")).toBe(26);
    expect(parseWeeksParam("50")).toBe(26);
    expect(parseWeeksParam("0")).toBeNull();
    expect(parseWeeksParam("-3")).toBeNull();
    expect(parseWeeksParam("abc")).toBeNull();
    expect(parseWeeksParam("4.5")).toBeNull();
  });

  test("a week without a reset retains its reading, a monthly plan ignores prior weekly figures", () => {
    const nowMs = Date.parse("2026-12-09T12:00:00Z");
    const account = { provider: "grok", account: "aaaa", pool: "" };
    const usage = (monthly: boolean) => aggregateAccountsUsage({
      weeks: 1, nowMs, prices: new Map(), pricesFetchedAtMs: null, tokenRows: [],
      quotas: [{ ...account, label: null, plan: null, resetsAtMs: null, monthly }],
      quotaMinutes: [{ ...account, bucketAtMs: nowMs - 60000, usedPctMax: 23 }],
    }).accounts[0].windows[0];
    expect(usage(false).peakUsedPct).toBe(23);
    expect(usage(true).peakUsedPct).toBeNull();
  });

  test("buildWeeklyWindows aligns to quota resets_at and falls back to UTC Monday weeks", () => {
    const nowMs = Date.parse("2026-12-06T12:00:00.000Z"); // Sunday
    const resetsAtMs = Date.parse("2026-12-10T03:00:00.000Z"); // Thursday 03:00 UTC

    const quotaWins = buildWeeklyWindows(3, nowMs, resetsAtMs);
    expect(quotaWins).toHaveLength(3);
    expect(quotaWins[2]).toEqual({
      start: resetsAtMs - WEEK_MS,
      end: resetsAtMs,
    });
    expect(quotaWins[1]).toEqual({
      start: resetsAtMs - 2 * WEEK_MS,
      end: resetsAtMs - WEEK_MS,
    });
    expect(quotaWins[0]).toEqual({
      start: resetsAtMs - 3 * WEEK_MS,
      end: resetsAtMs - 2 * WEEK_MS,
    });

    const staleResetsMs = resetsAtMs - 2 * WEEK_MS;
    expect(buildWeeklyWindows(3, nowMs, staleResetsMs)).toEqual(quotaWins);

    const utcWins = buildWeeklyWindows(2, nowMs, null);
    expect(utcWins[1]).toEqual({
      start: Date.parse("2026-11-30T00:00:00.000Z"),
      end: Date.parse("2026-12-07T00:00:00.000Z"),
    });
    expect(utcWins[0]).toEqual({
      start: Date.parse("2026-11-23T00:00:00.000Z"),
      end: Date.parse("2026-11-30T00:00:00.000Z"),
    });
  });

  test("aggregateAccountsUsage computes per-window USD (including 2x fast & 3x ultrafast), unpriced tokens, peak used_pct, ratios, and ignores pooled/Antigravity rows", () => {
    const prices = parseLiteLlmPrices(LITELLM_FIXTURE);
    const nowMs = Date.parse("2026-12-06T12:00:00.000Z");
    const claudeResets = Date.parse("2026-12-10T00:00:00.000Z");

    const res = aggregateAccountsUsage({
      weeks: 2,
      nowMs,
      prices,
      pricesFetchedAtMs: nowMs - 10_000,
      quotas: [
        {
          provider: "claude_code",
          account: "aaaa1111bbbb2222",
          pool: "",
          label: "alice@example.test",
          plan: "Max",
          resetsAtMs: claudeResets,
        },
        {
          provider: "antigravity",
          account: "cccc3333dddd4444",
          pool: "gemini",
          label: "agy@example.test",
          plan: "Pro",
          resetsAtMs: claudeResets,
        },
        {
          provider: "codex",
          account: "eeee5555ffff6666",
          pool: "",
          label: "idle@example.test",
          plan: "Plus",
          resetsAtMs: null,
        },
      ],
      quotaMinutes: [
        {
          provider: "claude_code",
          account: "aaaa1111bbbb2222",
          pool: "",
          bucketAtMs: Date.parse("2026-11-28T00:00:00.000Z"),
          usedPctMax: 25,
        },
        {
          provider: "claude_code",
          account: "aaaa1111bbbb2222",
          pool: "",
          bucketAtMs: Date.parse("2026-12-01T12:00:00.000Z"),
          usedPctMax: 40,
        },
        {
          provider: "claude_code",
          account: "aaaa1111bbbb2222",
          pool: "",
          bucketAtMs: Date.parse("2026-12-05T12:00:00.000Z"),
          usedPctMax: 0.5,
        },
        {
          provider: "claude_code",
          account: "aaaa1111bbbb2222",
          pool: "3p",
          bucketAtMs: Date.parse("2026-12-05T12:00:00.000Z"),
          usedPctMax: 99,
        },
      ],
      tokenRows: [
        // Previous Claude window: 1M uncached input ($3) + 1M output ($15) = $18 std, plus 1M input fast ($3*6=$18) => $36 total
        {
          provider: "claude_code",
          account: "aaaa1111bbbb2222",
          model: "claude-sonnet-4-5",
          speed: "standard",
          bucketAtMs: Date.parse("2026-11-30T10:00:00.000Z"),
          uncachedInput: 1_000_000,
          cacheRead: 0,
          cacheWrite5m: 0,
          cacheWrite1h: 0,
          output: 1_000_000,
          reasoning: 0,
          requests: 10,
        },
        {
          provider: "claude_code",
          account: "aaaa1111bbbb2222",
          model: "claude-sonnet-4-5",
          speed: "fast",
          bucketAtMs: Date.parse("2026-12-02T10:00:00.000Z"),
          uncachedInput: 1_000_000,
          cacheRead: 0,
          cacheWrite5m: 0,
          cacheWrite1h: 0,
          output: 0,
          reasoning: 0,
          requests: 5,
        },
        // Current Claude window: unpriced model (500k tokens)
        {
          provider: "claude_code",
          account: "aaaa1111bbbb2222",
          model: "claude-future-99",
          speed: "standard",
          bucketAtMs: Date.parse("2026-12-05T10:00:00.000Z"),
          uncachedInput: 300_000,
          cacheRead: 0,
          cacheWrite5m: 0,
          cacheWrite1h: 0,
          output: 200_000,
          reasoning: 0,
          requests: 3,
        },
        // Token-only Codex account (no quota row -> UTC weeks):
        // gpt-6.2-sol fast (2x): 1M input ($4) + 1M output ($20) = $24
        // gpt-6.2-sol ultrafast (3x): 1M input ($6) + 1M output ($30) = $36 => $60 total, 4M tokens (reasoning excluded)
        {
          provider: "codex",
          account: "1234567890abcdef",
          model: "gpt-6.2-sol",
          speed: "fast",
          bucketAtMs: Date.parse("2026-12-04T10:00:00.000Z"),
          uncachedInput: 1_000_000,
          cacheRead: 0,
          cacheWrite5m: 0,
          cacheWrite1h: 0,
          output: 1_000_000,
          reasoning: 400_000,
          requests: 4,
        },
        {
          provider: "codex",
          account: "1234567890abcdef",
          model: "gpt-6.2-sol",
          speed: "ultrafast",
          bucketAtMs: Date.parse("2026-12-04T11:00:00.000Z"),
          uncachedInput: 1_000_000,
          cacheRead: 0,
          cacheWrite5m: 0,
          cacheWrite1h: 0,
          output: 1_000_000,
          reasoning: 300_000,
          requests: 2,
        },
        // Unattributed row (empty account)
        {
          provider: "claude_code",
          account: "",
          model: "gpt-5-mini",
          speed: "standard",
          bucketAtMs: Date.parse("2026-12-05T08:00:00.000Z"),
          uncachedInput: 1_000_000,
          cacheRead: 0,
          cacheWrite5m: 0,
          cacheWrite1h: 0,
          output: 0,
          reasoning: 0,
          requests: 2,
        },
      ],
    });

    expect(res.accounts).toHaveLength(3);
    expect(res.accounts.some((a) => (a.provider as string) === "antigravity")).toBe(false);

    const claude = res.accounts.find((a) => a.account === "aaaa1111bbbb2222")!;
    expect(claude.label).toBe("alice@example.test");
    expect(claude.plan).toBe("Max");
    expect(claude.windowAlignedTo).toBe("quota");

    const prevWin = claude.windows[0]!;
    expect(prevWin.totalUsd).toBeCloseTo(36, 6);
    expect(prevWin.unpricedTokens).toBe(0);
    expect(prevWin.totals.totalTokens).toBe(3_000_000);
    expect(prevWin.totals.requests).toBe(15);
    expect(prevWin.peakUsedPct).toBe(40);
    expect(prevWin.usdPerPct).toBeCloseTo(0.9, 6);
    expect(prevWin.tokensPerPct).toBeCloseTo(75_000, 6);

    const curWin = claude.windows[1]!;
    expect(curWin.totalUsd).toBe(0);
    expect(curWin.unpricedTokens).toBe(500_000);
    expect(curWin.models[0]?.usd).toBeNull();
    expect(curWin.peakUsedPct).toBe(0.5);
    expect(curWin.usdPerPct).toBeNull();
    expect(curWin.tokensPerPct).toBeNull();

    const codexTok = res.accounts.find((a) => a.account === "1234567890abcdef")!;
    expect(codexTok.windowAlignedTo).toBe("utc_week");
    expect(codexTok.label).toBeNull();
    const codexCur = codexTok.windows[1]!;
    expect(codexCur.start).toBe(Date.parse("2026-11-30T00:00:00.000Z"));
    expect(codexCur.totals.totalTokens).toBe(4_000_000);
    expect(codexCur.totals.reasoning).toBe(700_000);
    expect(codexCur.totalUsd).toBeCloseTo(60, 6);
    expect(codexCur.peakUsedPct).toBeNull();
    expect(codexCur.usdPerPct).toBeNull();

    const unattrCur = res.unattributed.windows[1]!;
    expect(unattrCur.start).toBe(Date.parse("2026-11-30T00:00:00.000Z"));
    expect(unattrCur.totalUsd).toBeCloseTo(1, 6);
    expect(unattrCur.totals.totalTokens).toBe(1_000_000);
    expect(unattrCur.peakUsedPct).toBeNull();

    // Counting began under 30 days ago: the monthly span starts at the fleet's first minute.
    const since = Date.parse("2026-11-30T10:00:00.000Z");
    expect(claude.last30Days).toEqual({
      start: since,
      end: nowMs,
      totalTokens: 3_500_000,
      totalUsd: expect.closeTo(36, 6),
      unpricedTokens: 500_000,
    });
    expect(codexTok.last30Days.totalUsd).toBeCloseTo(60, 6);
    expect(res.accounts.find((a) => a.account === "eeee5555ffff6666")!.last30Days.totalTokens).toBe(0);
    expect(res.unattributed.last30Days.totalUsd).toBeCloseTo(1, 6);
    expect(res.last30Days.start).toBe(since);
    expect(res.last30Days.totalUsd).toBeCloseTo(97, 6);
    expect(res.last30Days.totalTokens).toBe(8_500_000);
    expect(res.last30Days.unpricedTokens).toBe(500_000);
  });

  test("aggregateAccountsUsage's monthly span is the trailing 30 days, whatever the quota weeks", () => {
    const prices = parseLiteLlmPrices(LITELLM_FIXTURE);
    const nowMs = Date.parse("2026-12-06T12:00:00.000Z");
    const day = 86_400_000;
    // 1M uncached input of claude-sonnet-4-5 is $3.
    const row = (daysAgo: number) => ({
      provider: "claude_code",
      account: "aaaa1111bbbb2222",
      model: "claude-sonnet-4-5",
      speed: "standard",
      bucketAtMs: nowMs - daysAgo * day,
      uncachedInput: 1_000_000,
      cacheRead: 0,
      cacheWrite5m: 0,
      cacheWrite1h: 0,
      output: 0,
      reasoning: 0,
      requests: 1,
    });
    const res = aggregateAccountsUsage({
      weeks: 1,
      nowMs,
      prices,
      pricesFetchedAtMs: null,
      quotas: [],
      quotaMinutes: [],
      tokenRows: [row(31), row(29), row(1)],
    });
    const month = res.accounts[0]!.last30Days;
    expect(month.start).toBe(nowMs - 30 * day);
    expect(month.end).toBe(nowMs);
    expect(month.totalTokens).toBe(2_000_000);
    expect(month.totalUsd).toBeCloseTo(6, 6);
    // One week on screen holds only the last row; the month holds two.
    expect(res.accounts[0]!.windows[0]!.totalUsd).toBeCloseTo(3, 6);
    expect(res.last30Days.totalUsd).toBeCloseTo(6, 6);

    // Usage long before, then a quiet gap: the span is still the whole 30 days, not "since" the
    // first row it holds.
    const gap = aggregateAccountsUsage({
      weeks: 1,
      nowMs,
      prices,
      pricesFetchedAtMs: null,
      quotas: [],
      quotaMinutes: [],
      tokenRows: [row(1)],
      countedBeforeMonth: true,
    });
    expect(gap.last30Days.start).toBe(nowMs - 30 * day);
    // Without earlier usage it starts at the first counted minute.
    const fresh = aggregateAccountsUsage({
      weeks: 1,
      nowMs,
      prices,
      pricesFetchedAtMs: null,
      quotas: [],
      quotaMinutes: [],
      tokenRows: [row(1)],
    });
    expect(fresh.last30Days.start).toBe(nowMs - day);
    expect(fresh.accounts[0]!.last30Days.start).toBe(nowMs - day);
  });

  test("GET /api/v1/usage/accounts requires owner auth and validates weeks", async () => {
    const unauth = await app.request("/api/v1/usage/accounts");
    expect(unauth.status).toBe(401);

    const badZero = await app.request("/api/v1/usage/accounts?weeks=0", {
      headers: { cookie: OWNER_COOKIE },
    });
    expect(badZero.status).toBe(400);

    const badStr = await app.request("/api/v1/usage/accounts?weeks=nope", {
      headers: { cookie: OWNER_COOKIE },
    });
    expect(badStr.status).toBe(400);
  });
});
