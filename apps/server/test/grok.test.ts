import { expect, test } from "bun:test";
import { sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import { encodeBase64Url } from "../src/auth/signature";
import { db } from "../src/db";
import * as schema from "../src/db/schema";
import { queueMessage } from "../src/messages/store";
import { backgroundSummary } from "../src/projection/engine";
import { quotaOutAlerts } from "../src/push/notifier";
import { usageHistory } from "../src/quota/planning";
import { cleanReadings, quotaHistory, wallQuotas } from "../src/quota/store";
import { getAccountsUsage } from "../src/usage/store";
import { fakeWall, loadApp, realWallBuilder, signTelemetryPost } from "./helpers";

const app = await loadApp();
const url = process.env.AOC_TEST_DATABASE_URL;

test("a Grok worker is named in its lead's activity", () => {
  expect(backgroundSummary({
    items: [{ kind: "grok", count: 1, oldestStartedAt: null }], busySince: null, at: 1,
  }, true)?.text).toBe("waiting on 1 Grok agent");
});

test("quota provider validation rejects non-string keys", () => {
  expect(cleanReadings([{ provider: ["grok"], account: "aaaa" }], new Date())).toEqual([]);
});

test("a monthly limit never populates the weekly figure, even when repeated at the top level", () => {
  const now = new Date();
  const month = { kind: "month", used_pct: 42, resets_at: new Date(now.getTime() + 864000000).toISOString() };
  for (const used_pct of [null, 42]) {
    const [reading] = cleanReadings([{ provider: "grok", account: "aaaa", observed_at: now.toISOString(),
      used_pct, resets_at: month.resets_at, limits: [month] }], now);
    expect(reading).toMatchObject({ used_pct: null, resets_at: null, limits: [month] });
  }
});

test.skipIf(!url)("signed Grok telemetry reaches the wall, fleet and metrics without enabling switching or delivery", async () => {
  const client = postgres(url!, { max: 1 });
  const original = { transaction: db.transaction, select: db.select, execute: db.execute };
  const before = fakeWall.snapshot;
  try {
    await drizzle(client, { schema }).transaction(async tx => {
      for (const name of ["machines", "enrollment_requests", "observer_registrations", "agent_sessions", "telemetry_events",
        "conditions", "condition_tombstones", "workspace_names", "account_quotas", "machine_accounts", "collector_logins",
        "account_quota_minutes", "quota_samples", "quota_episodes", "account_switches", "token_usage_minutes", "model_prices", "messages"]) {
        const table = sql.identifier(name);
        await tx.execute(sql`CREATE TEMP TABLE ${table} (LIKE public.${table} INCLUDING ALL) ON COMMIT DROP`);
      }
      // Keep the routes and wall builder on this transaction's temporary tables.
      db.transaction = tx.transaction.bind(tx);
      db.select = tx.select.bind(tx);
      db.execute = tx.execute.bind(tx);
      const { audience } = await import("../src/app");
      const register = async (role: "machine" | "collector") => {
        const keys = await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"]) as CryptoKeyPair;
        const pubkey = encodeBase64Url(new Uint8Array(await crypto.subtle.exportKey("raw", keys.publicKey)));
        const machineId = crypto.randomUUID(), regId = crypto.randomUUID();
        await tx.insert(schema.machines).values({ id: machineId, role, alias: role, os: "linux" });
        await tx.insert(schema.observerRegistrations).values({
          id: regId, machineId, installationId: crypto.randomUUID(), pubkey, keyFingerprint: crypto.randomUUID(),
        });
        const post = async (route: string, data: unknown, status = 200) => {
          const body = JSON.stringify(data), path = `/api/v1/${route}`;
          const headers = await signTelemetryPost({ regId, privateKey: keys.privateKey, path, audience, body });
          const response = await app.request(path, { method: "POST", body, headers });
          expect(response.status).toBe(status);
          return response.json();
        };
        return { machineId, post };
      };
      const { machineId, post } = await register("machine");
      const collector = await register("collector");
      const now = new Date().toISOString(), stream_id = "st-test", provider = "grok", account = "abcdef0123456789";
      const snapshot = {
        v: 1, stream_id, reconciled_through_seq: 0, taken_at: now, heartbeat: { uptime_s: 1, observer_version: "1" },
        metrics: null, coverage: [], sessions: { complete: false, items: [] }, outbox: { depth: 0, dropped_total: 0 },
      };
      const heartbeat = "telemetry/snapshot";
      expect(JSON.stringify(await post(heartbeat, snapshot))).not.toContain("grok");
      const coverage = [{ provider, hooks_installed: false, last_event_at: null, inbox_dropped: 0, spool_backlog: 0 }];
      await post(heartbeat, { ...snapshot, coverage });
      const empty = await realWallBuilder();
      expect(empty.machines[0].coverage).toEqual([]);
      expect(empty.coverage).toEqual([]);

      const session = { provider, id: "native-1" };
      const events = [
        { type: "session.started", payload: { project: "game", source: "startup", host_app: "cli", attended: true } },
        { type: "turn.started", payload: {} },
        { type: "session.context", payload: { title: "Terrain", last_message: "Checking shadows" } },
        { type: "usage.tokens", session: null, payload: { buckets: [{
          provider, account, bucket_at: now, model: "grok-4.6", speed: "standard", uncached_input: 20,
          cache_read: 80, cache_write_5m: 0, cache_write_1h: 0, output: 12, reasoning: 4, requests: 1,
        }] } },
      ].map((event, i) => ({
        v: 1, event_id: `ev-${i}`, stream_id, seq: i + 1, occurred_at: now, source: { kind: "observer" },
        session, turn_id: "turn", ...event,
      }));
      expect(await post("telemetry/events", { v: 1, events })).toMatchObject({
        results: events.map(() => ({ status: "accepted" })),
      });
      const quota = { provider, account, label: "Primary", plan: "Ultra", used_pct: 100, observed_at: now,
        source: "live", resets_at: new Date(Date.now() + 86400000).toISOString() };
      const response = await post(heartbeat, { ...snapshot, coverage, quotas: [quota], message_results: [],
        sessions: { complete: true, items: [{ ...session, last_event_at: now }] },
        account_status: { paced: true, providers: [{ provider, automation: "on", deferred: null, last_switch: null }], held: [] },
      });
      expect(JSON.stringify(response)).not.toContain("grok");
      await collector.post(heartbeat, { ...snapshot, quotas_complete: true, quotas: [{ ...quota, signed_out: true }] });
      const wall = await realWallBuilder();
      expect(wall.sessions[0]).toMatchObject({ provider, state: "working", topic: "Terrain", freshness: "live" });
      expect(wall.coverage[0].text).toBe("Grok hooks not installed");
      expect(wall.quotas[0]).toMatchObject({
        provider, account, usedPct: 100, machineIds: [machineId], collectorId: collector.machineId, signedOut: true,
      });
      expect(quotaOutAlerts(wall.quotas, Date.now(), new Map()).alerts[0].body).toContain("Grok weekly quota used up");
      expect(await tx.select().from(schema.quotaSamples)).toEqual([]);
      expect(await usageHistory(tx, Date.now())).toEqual({ spent: [], climbs: [] });
      expect((await quotaHistory("24h")).accounts[0]).toMatchObject({ provider, account, points: [{ usedPct: 100 }] });
      const usage = await getAccountsUsage(1);
      expect(usage.accounts[0]).toMatchObject({
        provider, account, plan: "Ultra", windowAlignedTo: "quota", windows: [{ peakUsedPct: 100, totals: { totalTokens: 112 } }],
      });
      fakeWall.snapshot = wall;
      expect(await post("fleet/threads", {})).toMatchObject({ threads: [{ title: "Terrain", reachable: false }] });
      expect(await post("fleet/find", { text: "shadows" })).toMatchObject({ found: [{ session, thread: { reachable: false } }] });
      expect(await post("fleet/task", { session, project: "Scene", task: "lighting" })).toMatchObject({ label: "Scene: lighting" });
      expect(await post("fleet/messages", { to: "Terrain", text: "hello" }, 409))
        .toMatchObject({ error: "UNREACHABLE", message: "Grok threads cannot receive AOC messages yet" });
      expect(await tx.select().from(schema.messages)).toEqual([]);

      // Even a stray queued message must not put a new provider in an older observer's response.
      await queueMessage(tx, { kind: "agent", to: wall.sessions[0], text: "hello", body: "hello" });
      const legacy = await post(heartbeat, { ...snapshot, message_results: [] });
      expect(legacy).toMatchObject({ messages: [] });
      expect(JSON.stringify(legacy)).not.toContain("grok");

      const resets = Date.now() + 15 * 86400000;
      const monthly = { ...quota, used_pct: null, resets_at: null, observed_at: new Date().toISOString(),
        limits: [{ kind: "month", used_pct: 100, resets_at: new Date(resets).toISOString() }] };
      await post(heartbeat, { ...snapshot, quotas: [monthly] });
      await post(heartbeat, { ...snapshot, quotas: [quota] }); // replay of the previous plan
      const [card] = await wallQuotas(tx);
      expect(card).toMatchObject({ usedPct: null, resetsAt: null, month: { kind: "month", usedPct: 100, resetsAt: resets } });
      expect(quotaOutAlerts([card], Date.now(), new Map()).alerts[0].body).toContain("Grok monthly quota used up");
      const history = await quotaHistory("24h");
      expect(history.accounts.find(a => a.pool === "month")).toMatchObject({ provider, label: "Primary", points: [{ usedPct: 100 }] });
      expect((await getAccountsUsage(1)).accounts[0]).toMatchObject({
        windowAlignedTo: "utc_week", resetsAt: null, windows: [{ peakUsedPct: null, usdPerPct: null }],
      });
    });
  } finally {
    Object.assign(db, original);
    fakeWall.snapshot = before;
    await client.end();
  }
});
