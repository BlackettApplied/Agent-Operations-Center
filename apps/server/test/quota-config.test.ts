import { afterEach, describe, expect, test } from "bun:test";
import type { QuotaHistory, SnapshotResponse } from "@aoc/protocol";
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
import { quotaEnabled } from "../src/quota/config";
import { pruneQuotas, wallQuotas } from "../src/quota/store";
import { getAccountsUsage } from "../src/usage/store";
import { loadApp, OWNER_COOKIE } from "./helpers";

const app = await loadApp();
const pgDialect = new PgDialect();

async function signTelemetryPost(params: {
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

function makeSnapshotBody(nowIso: string): string {
  return JSON.stringify({
    v: 1,
    stream_id: "st-quota-test",
    reconciled_through_seq: 1,
    taken_at: nowIso,
    heartbeat: { uptime_s: 12, observer_version: "0.1.0" },
    metrics: null,
    coverage: [],
    sessions: { complete: false, items: [] },
    outbox: { depth: 0, dropped_total: 0 },
    quotas: [
      {
        provider: "claude_code",
        account: "aaaa1111bbbb2222",
        pool: null,
        label: "dev@example.test",
        plan: "Max",
        used_pct: 42,
        resets_at: new Date(Date.parse(nowIso) + 3 * 86_400_000).toISOString(),
        observed_at: nowIso,
        source: "live",
      },
    ],
  });
}

afterEach(() => {
  delete process.env.AOC_QUOTA;
});

describe("AOC_QUOTA config helper", () => {
  test("defaults to enabled and disables on off/false/0 case-insensitively", () => {
    expect(quotaEnabled({})).toBe(true);
    expect(quotaEnabled({ AOC_QUOTA: "" })).toBe(true);
    expect(quotaEnabled({ AOC_QUOTA: "on" })).toBe(true);
    expect(quotaEnabled({ AOC_QUOTA: "true" })).toBe(true);
    expect(quotaEnabled({ AOC_QUOTA: "1" })).toBe(true);
    expect(quotaEnabled({ AOC_QUOTA: "yes" })).toBe(true);

    expect(quotaEnabled({ AOC_QUOTA: "off" })).toBe(false);
    expect(quotaEnabled({ AOC_QUOTA: "OFF" })).toBe(false);
    expect(quotaEnabled({ AOC_QUOTA: "  Off  " })).toBe(false);
    expect(quotaEnabled({ AOC_QUOTA: "false" })).toBe(false);
    expect(quotaEnabled({ AOC_QUOTA: "FALSE" })).toBe(false);
    expect(quotaEnabled({ AOC_QUOTA: "0" })).toBe(false);
  });
});

describe("AOC_QUOTA=off server read and prune gating", () => {
  test("wallQuotas, quotaHistory route, and pruneQuotas short-circuit without touching DB", async () => {
    process.env.AOC_QUOTA = "off";

    expect(await wallQuotas()).toEqual([]);
    await pruneQuotas();

    const resp = await app.request("/api/v1/metrics/quotas?range=24h", {
      headers: { cookie: OWNER_COOKIE },
    });
    expect(resp.status).toBe(200);
    const body = (await resp.json()) as QuotaHistory;
    expect(body).toEqual({ range: "24h", stepSec: 300, accounts: [] });
  });

  test("getAccountsUsage skips quota tables when AOC_QUOTA=off and still aggregates token usage", async () => {
    process.env.AOC_QUOTA = "off";

    const executedSql: string[] = [];
    const origExecute = db.execute;
    const origSelect = db.select;
    (db as unknown as Record<string, unknown>).select = () => ({
      from: async () => [],
    });
    (db as unknown as Record<string, unknown>).execute = async (q: SQL) => {
      const compiled = pgDialect.sqlToQuery(q);
      executedSql.push(compiled.sql);
      if (compiled.sql.includes("FROM token_usage_minutes")) {
        return [
          {
            provider: "claude_code",
            account: "aaaa1111bbbb2222",
            model: "claude-sonnet-4-5",
            speed: "standard",
            bucket_at: "2026-12-06T10:00:00.000Z",
            uncached_input: "1000",
            cache_read: "2000",
            cache_write_5m: "0",
            cache_write_1h: "0",
            output: "500",
            reasoning: "0",
            requests: "2",
          },
        ];
      }
      throw new Error(`Unexpected SQL when AOC_QUOTA=off: ${compiled.sql}`);
    };

    try {
      const res = await getAccountsUsage(2, new Date("2026-12-06T12:00:00.000Z"));
      expect(executedSql.some((s) => s.includes("account_quotas"))).toBe(false);
      expect(executedSql.some((s) => s.includes("account_quota_minutes"))).toBe(false);
      expect(res.accounts).toHaveLength(1);
      expect(res.accounts[0]).toMatchObject({
        provider: "claude_code",
        account: "aaaa1111bbbb2222",
        label: null,
        plan: null,
        windowAlignedTo: "utc_week",
        resetsAt: null,
      });
      const current = res.accounts[0]!.windows[1]!;
      expect(current.totals.totalTokens).toBe(3500);
      expect(current.peakUsedPct).toBeNull();
    } finally {
      (db as unknown as Record<string, unknown>).execute = origExecute;
      (db as unknown as Record<string, unknown>).select = origSelect;
    }
  });
});

describe("POST /api/v1/telemetry/snapshot quota_enabled and ingest gating", () => {
  test("returns quota_enabled per AOC_QUOTA and ignores incoming quota readings when off", async () => {
    const kp = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, [
      "sign",
      "verify",
    ])) as CryptoKeyPair;
    const rawPub = new Uint8Array(await crypto.subtle.exportKey("raw", kp.publicKey));
    const pubkeyB64 = encodeBase64Url(rawPub);
    const regId = "44444444-4444-4444-8444-444444444444";
    const machineId = "55555555-5555-4555-8555-555555555555";
    const installationId = "66666666-6666-4666-8666-666666666666";
    const path = "/api/v1/telemetry/snapshot";
    const { audience } = await import("../src/app");

    let executedSql: string[] = [];
    const origSelect = db.select;
    const origTransaction = db.transaction;

    (db as unknown as Record<string, unknown>).select = () => ({
      from: () => ({
        where: () => ({
          limit: async () => [{ id: regId, machineId, installationId, pubkey: pubkeyB64 }],
        }),
      }),
    });

    const makeFakeTx = () => {
      const fakeTx = {
        update: () => ({
          set: () => ({
            where: async () => [],
          }),
        }),
        execute: async (q: SQL) => {
          const compiled = pgDialect.sqlToQuery(q);
          executedSql.push(compiled.sql);
          if (compiled.sql.includes("INSERT INTO account_quotas")) {
            return [{ used_pct: 42 }];
          }
          return [];
        },
        transaction: async (spFn: (sp: unknown) => Promise<unknown>) => spFn(fakeTx),
      };
      return fakeTx;
    };

    (db as unknown as Record<string, unknown>).transaction = async (
      fn: (tx: unknown) => Promise<unknown>,
    ) => fn(makeFakeTx());

    try {
      const nowIso = new Date().toISOString();
      const body = makeSnapshotBody(nowIso);

      // 1. Disabled: response reports quota_enabled: false and writes no quota tables.
      process.env.AOC_QUOTA = "off";
      executedSql = [];
      const offResp = await app.request(path, {
        method: "POST",
        headers: await signTelemetryPost({ regId, privateKey: kp.privateKey, path, audience, body }),
        body,
      });
      expect(offResp.status).toBe(200);
      const offJson = (await offResp.json()) as SnapshotResponse;
      expect(offJson.quota_enabled).toBe(false);
      expect(executedSql.some((s) => s.includes("machine_accounts"))).toBe(false);
      expect(executedSql.some((s) => s.includes("account_quotas"))).toBe(false);
      expect(executedSql.some((s) => s.includes("account_quota_minutes"))).toBe(false);

      // 2. Enabled (unset): response reports quota_enabled: true and records readings.
      delete process.env.AOC_QUOTA;
      executedSql = [];
      const onResp = await app.request(path, {
        method: "POST",
        headers: await signTelemetryPost({ regId, privateKey: kp.privateKey, path, audience, body }),
        body,
      });
      expect(onResp.status).toBe(200);
      const onJson = (await onResp.json()) as SnapshotResponse;
      expect(onJson.quota_enabled).toBe(true);
      expect(executedSql.some((s) => s.includes("INSERT INTO machine_accounts"))).toBe(true);
      expect(executedSql.some((s) => s.includes("INSERT INTO account_quotas"))).toBe(true);
      expect(executedSql.some((s) => s.includes("INSERT INTO account_quota_minutes"))).toBe(true);
    } finally {
      (db as unknown as Record<string, unknown>).select = origSelect;
      (db as unknown as Record<string, unknown>).transaction = origTransaction;
    }
  });
});
