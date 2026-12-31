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
import { quotaSamples } from "../src/db/schema";
import type { StoredSnapshot } from "../src/quota/accounts";
import { quotaEnabled } from "../src/quota/config";
import { currentPlan, plans, startPlanning } from "../src/quota/planning";
import { rankAccounts } from "../src/quota/ranking";
import { cleanReadings, pruneQuotas, recordQuotas, shortLimit, wallQuotas } from "../src/quota/store";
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
    role: "collector", // ignored, only the approved registration sets the role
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
    startPlanning();
    expect(currentPlan("codex")).toBeUndefined();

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

    let role = "machine";
    let revoked = false;
    let executedSql: string[] = [];
    const origSelect = db.select;
    const origTransaction = db.transaction;

    (db as unknown as Record<string, unknown>).select = () => ({
      from: () => ({ innerJoin: () => ({
        where: () => ({
          limit: async () => [{ id: regId, machineId, installationId, pubkey: pubkeyB64, role }],
        }),
      }) }),
    });

    let saved: StoredSnapshot | undefined;
    let historyError = false;
    const makeFakeTx = () => {
      let locked = false;
      const fakeTx = {
        select: () => ({ from: () => ({ where: () => ({
          for: async (mode: string) => {
            expect(mode).toBe("update");
            locked = true;
            return [{ role, previous: saved }];
          },
          limit: async () => {
            expect(locked).toBe(true);
            return revoked ? [] : [{ id: regId }];
          },
        }) }) }),
        update: () => ({
          set: (value: {latestSnapshot?: StoredSnapshot}) => ({
            where: async () => {
              if (value.latestSnapshot) saved = value.latestSnapshot;
              return [];
            },
          }),
        }),
        execute: async (q: SQL) => {
          const compiled = pgDialect.sqlToQuery(q);
          executedSql.push(compiled.sql);
          if (historyError && compiled.sql.includes("INSERT INTO account_switches")) throw new Error("unavailable");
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
      expect(onJson.role).toBe("machine");
      expect(executedSql.some((s) => s.includes("INSERT INTO machine_accounts"))).toBe(true);
      expect(executedSql.some((s) => s.includes("INSERT INTO account_quotas"))).toBe(true);
      expect(executedSql.some((s) => s.includes("INSERT INTO account_quota_minutes"))).toBe(true);
      expect(executedSql.join(" ")).not.toContain("collected_at");

      expect(onJson.account_plan).toBeUndefined();
      const entry = (provider: string) => ({
        provider, automation: "on", deferred: null,
        last_switch: { provider, from: null, to: "aaaa1111bbbb2222", at: nowIso, reason: "manual" },
      });
      const requestPlan = async (legacy = false) => {
        const account_status = legacy
          ? { automation: "on", held: [], deferred: null, last_switch: entry("claude_code").last_switch }
          : { paced: true, providers: [entry("claude_code"), entry("codex")], held: [{
              provider: "claude_code", account: "cccc1111dddd2222", in_use: true, usable: true, login_expires_at: null }] };
        const automatic = JSON.stringify({ ...JSON.parse(body), account_status });
        const response = await app.request(path, {
          method: "POST",
          headers: await signTelemetryPost({ regId, privateKey: kp.privateKey, path, audience, body: automatic }),
          body: automatic,
        });
        expect(response.status).toBe(200);
        return (await response.json() as SnapshotResponse).account_plan;
      };
      // A pre-upgrade snapshot could record a manual Codex switch.
      Object.assign(saved!, { last_account_switch_at: nowIso, account_status: entry("codex") });
      expect(await requestPlan(true)).toBeUndefined();
      expect(saved?.account_status).toBeUndefined();
      expect(saved?.last_account_switch_at).toEqual({ codex: nowIso });
      const at = Date.now();
      plans.set("claude_code", {
        at, moves: [], pending: new Set(), over: [], order: new Map([[machineId, ["aaaa1111bbbb2222"]]]), lasts: new Map(),
        from: new Map([[machineId, { account: "cccc1111dddd2222", switched: nowIso }]]), leaveAt: () => 97, sizes: new Map(), rates: new Map(),
        ranking: rankAccounts("claude_code", at, [{ provider: "claude_code", account: "aaaa1111bbbb2222",
          observedAt: at, role: "machine", figure: { used_pct: 42, resets_at: null } }]),
      });
      historyError = true;
      expect((await requestPlan())?.providers[0].provider).toBe("claude_code");
      expect(saved?.last_account_switch_at).toEqual({ codex: nowIso });
      historyError = false;
      expect((await requestPlan())?.providers[0].ranked[0].account).toBe("aaaa1111bbbb2222");
      expect(saved?.account_warnings?.claude_code?.missing).toEqual(["aaaa1111bbbb2222"]);
      expect(executedSql.filter(s => s.includes("INSERT INTO account_switches"))).toHaveLength(2);
      expect(saved?.account_status?.providers[0].automation).toBe("on");
      const startup = await app.request(path, {
        method: "POST",
        headers: await signTelemetryPost({ regId, privateKey: kp.privateKey, path, audience, body }),
        body,
      });
      expect(startup.status).toBe(200);
      expect(saved?.account_status).toBeUndefined();
      expect(saved?.last_account_switch_at).toEqual({ claude_code: nowIso, codex: nowIso });
      process.env.AOC_QUOTA = "off";
      expect(await requestPlan()).toBeUndefined();
      delete process.env.AOC_QUOTA;
      role = "collector";
      expect(await requestPlan()).toBeUndefined();
      executedSql = [];
      const collectorBody = JSON.stringify({ ...JSON.parse(body), role: "machine", metrics: { cpu_pct: 55 } });
      const collected = await app.request(path, {
        method: "POST",
        headers: await signTelemetryPost({ regId, privateKey: kp.privateKey, path, audience, body: collectorBody }),
        body: collectorBody,
      });
      expect(collected.status).toBe(200);
      expect(await collected.json()).toMatchObject({ role: "collector", quota_enabled: true });
      const sql = executedSql.join(" ");
      expect(sql).not.toContain("machine_accounts");
      expect(sql).not.toContain("machine_metric_minutes");
      expect(sql).toContain("INSERT INTO account_quotas");
      expect(sql).toContain("ON CONFLICT (collector_id, provider, account, pool)");
      expect(sql).toContain("GREATEST(l.collected_at, EXCLUDED.collected_at)");
      expect(sql).toContain("login_expires_at");
      expect(sql).toContain("signed_out");

      for (const complete of [false, true]) {
        const empty = JSON.stringify({ ...JSON.parse(body), quotas: [], quotas_complete: complete });
        executedSql = [];
        const heartbeat = await app.request(path, {
          method: "POST",
          headers: await signTelemetryPost({ regId, privateKey: kp.privateKey, path, audience, body: empty }),
          body: empty,
        });
        expect(heartbeat.status).toBe(200);
        expect(executedSql.join(" ").includes("DELETE FROM collector_logins")).toBe(complete);
      }

      // The middleware still finds the key, but revoke wins the machine lock.
      revoked = true;
      executedSql = [];
      const late = await app.request(path, {
        method: "POST",
        headers: await signTelemetryPost({ regId, privateKey: kp.privateKey, path, audience, body }),
        body,
      });
      expect(late.status).toBe(401);
      expect(executedSql).toEqual([]);

      const events = "/api/v1/telemetry/events";
      expect((await app.request(events, {
        method: "POST",
        headers: await signTelemetryPost({ regId, privateKey: kp.privateKey, path: events, audience, body }),
        body,
      })).status).toBe(403);
    } finally {
      (db as unknown as Record<string, unknown>).select = origSelect;
      (db as unknown as Record<string, unknown>).transaction = origTransaction;
    }
  });
});
test("collectors lock shared accounts in a fixed order and future-clamped figures cannot renew health", async () => {
  const rows = [
    ["codex", "aa", "z"], ["codex", "bb", null], ["claude_code", "bb", null], ["codex", "aa", "a"],
  ].map(([provider, account, pool]) => ({
    provider, account, pool, observed_at: "2030-01-01T00:00:00Z", used_pct: 12,
  }));
  for (const [i, input] of [rows, [...rows].reverse()].entries()) {
    const now = new Date(Date.UTC(2029, 11, 31, 20 + i));
    const locks: unknown[][] = [];
    const health: unknown[] = [];
    const tx = { execute: async (query: SQL) => {
      const { sql, params } = pgDialect.sqlToQuery(query);
      if (sql.includes("INSERT INTO account_quotas")) locks.push(params.slice(0, 3));
      if (sql.includes("INSERT INTO collector_logins")) health.push(params[5]);
      return [];
    }};
    await recordQuotas(tx as unknown as Parameters<typeof recordQuotas>[0],
      "fixture", cleanReadings(input, now), now, "collector");
    expect(locks).toEqual([
      ["claude_code", "bb", ""], ["codex", "aa", "a"], ["codex", "aa", "z"], ["codex", "bb", ""],
    ]);
    expect(health).toEqual([null, null, null, null]);
  }
});

test("the wall gets a plan's short limit, never a model's share of it", () => {
  const w = (kind: string, used_pct: number, resets_at: string | null = null) => ({ kind, used_pct, resets_at });
  expect(shortLimit([w("week", 70), w("5h:opus", 99), w("5h", 51.6, "2027-01-01T00:00:00Z")]))
    .toEqual({ kind: "5h", usedPct: 52, resetsAt: Date.UTC(2027, 0, 1) });
  expect([shortLimit([w("week", 70), w("session", 4)]), shortLimit(null)]).toEqual([undefined, undefined]);
});
