/**
 * Usage quota per agent account (contract: `QuotaReading` in, `AccountQuota` on the wall,
 * `QuotaHistory` from the metrics route).
 *
 * Several machines can be signed in to one account, each with its own copy of the figure (Claude
 * Code caches it, and some machines ask live). The most recently observed figure wins (see
 * `WINS`), a figure for a later week (by the provider's reset time) starts over, and a figure
 * whose week is already over never replaces one held. History records the winning figure at the
 * server's time, so it does not depend on machine clocks. Each
 * snapshot also says which account a machine is signed in to now, even before there is a figure
 * for it, so a row on the wall can show its own account's meter and an account switch shows up
 * at once without any setup.
 *
 * An account can have several weekly quotas, each with its own week (Antigravity: `gemini`, and
 * `3p` for Claude and GPT models). Each is a pool: everything above is per (provider, account,
 * pool). The database spells "no pool" `''` (it is part of the keys); the wire spells it null.
 * Antigravity's `3p` pool is not kept (see `IGNORED_POOLS`).
 */

import {
  METRICS_RANGE_MS,
  METRICS_RANGE_STEP_SEC,
  type AccountQuota,
  type ExtraUsage,
  type MetricsRange,
  type ObserverRole,
  type QuotaHistory,
  type QuotaHistoryAccount,
  type QuotaLimit,
  type QuotaProvider,
  type QuotaReading,
  type ShortQuota,
} from "@aoc/protocol";
import { sql, type SQL } from "drizzle-orm";
import { db } from "../db";
import type { DbTx } from "../projection/engine";
import { quotaEnabled } from "./config";
import { PROVIDER_LABEL } from "../providers";
import { FRESH_MS, isSwitchProvider } from "./ranking";

/** A machine's account counts as signed in while its snapshots keep reporting it. */
const SIGNED_IN_MS = 10 * 60_000;
/** Accounts no machine has been signed in to for this long leave the wall (history is kept). */
export const FORGET_DAYS = 30;
/** Reset times of one week can differ this much between readings (Claude's carry jitter). */
const SAME_WEEK = sql`interval '1 hour'`;
const RETENTION_DAYS = 90;
const BIN_ORIGIN = sql`TIMESTAMPTZ '2000-01-01 00:00:00+00'`;
/** Readings per snapshot taken at most (Antigravity reports one per pool). */
const MAX_READINGS = 64;
const POOL_RE = /^[a-z0-9-]{1,32}$/;
/** Pools not tracked. Antigravity's Claude + GPT pool (`3p`) is a small side allowance the owner
 *  doesn't use (it ran out on first use); only its main Gemini pool is shown, like the one
 *  quota of the other accounts. Migration 0013 removed what was already stored. */
const IGNORED_POOLS = new Set(["antigravity:3p"]);

type Row = Record<string, unknown>;

/** In the account upsert, comparing the incoming figure's week with the held one's. */
const LATER_WEEK = sql`(EXCLUDED.resets_at > q.resets_at + ${SAME_WEEK})`;
/** The incoming figure replaces the held one: none held, the held week is over, a later week,
 *  a figure that knows its week replacing one that does not, or observed later. A figure for a
 *  week already over never replaces one held. (An incoming figure without a reset time counts
 *  as the held week.)
 *
 *  Otherwise the latest observation wins, not the highest: usage can drop mid-week (the owner
 *  reset an account's limit, and its reset time stayed the same), and machines report the same
 *  account from sources of different ages (a live answer, an hours-old cache), so an older
 *  figure must never replace a newer one in either direction. A newer figure whose reset is
 *  still ahead wins even when that reset is earlier than the held one: Antigravity moves a
 *  pool's reset time by more than an hour within a week (it moved 75 min earlier as the
 *  Gemini pool ran out), and a week already over is caught by the reset being past. */
const WINS = sql`EXCLUDED.used_pct IS NOT NULL AND (
  (q.used_pct IS NULL AND NOT COALESCE(q.limits @> '[{"kind":"month"}]', false))
  OR ((EXCLUDED.resets_at IS NULL OR EXCLUDED.resets_at > now()) AND (
    q.resets_at <= now()
    OR (q.resets_at IS NULL AND EXCLUDED.resets_at IS NOT NULL AND q.used_pct IS NOT NULL)
    OR ${LATER_WEEK} IS TRUE
    OR q.observed_at IS NULL
    OR EXCLUDED.observed_at > q.observed_at
  ))
) OR (EXCLUDED.used_pct IS NULL AND EXCLUDED.observed_at IS NOT NULL
  AND (q.observed_at IS NULL OR EXCLUDED.observed_at > q.observed_at)
  AND (EXCLUDED.limits @> '[{"kind":"month"}]' OR
    (q.used_pct IS NULL AND NOT COALESCE(q.limits @> '[{"kind":"month"}]', false))))`;

async function rows(ex: { execute: (q: SQL) => Promise<unknown> }, q: SQL): Promise<Row[]> {
  return (await ex.execute(q)) as unknown as Row[];
}

function text(v: unknown, max: number): string | null {
  if (typeof v !== "string" || !v.length || v.length > max) return null;
  return /[\x00-\x1f\x7f\ud800-\udfff]/u.test(v) ? null : v;
}

function timestamp(value: unknown): number {
  const ms = Date.parse(text(value, 64) ?? "");
  return ms >= 0 && ms < Date.UTC(10000, 0, 1) ? ms : NaN;
}

function percent(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? Math.min(100, Math.max(0, value)) : null;
}

function cleanLimits(raw: unknown, used: number | null, reset: string | null): QuotaLimit[] | undefined {
  if (!Array.isArray(raw)) return;
  const limits = new Map<string, QuotaLimit>();
  const entries = raw.slice(0, 32);
  const monthly = entries.some(w => w?.kind === "month" && percent(w.used_pct) !== null)
    && !entries.some(w => w?.kind === "week" && percent(w.used_pct) !== null);
  if (used !== null && !monthly) limits.set("week", { kind: "week", used_pct: used, resets_at: reset });
  for (const w of entries) {
    if (!w || typeof w !== "object" || limits.size >= 32) continue;
    const kind = text(w.kind, 64);
    const used_pct = percent(w.used_pct);
    if (!kind || !/^[a-z0-9][a-z0-9_.:-]*$/.test(kind) || used_pct === null || limits.has(kind)) continue;
    const label = text(w.label, 100);
    const at = timestamp(w.resets_at);
    limits.set(kind, {
      kind, ...(label && { label }), used_pct,
      resets_at: Number.isFinite(at) ? new Date(at).toISOString() : null,
    });
  }
  return [...limits.values()];
}

function cleanExtra(raw: unknown): ExtraUsage | undefined {
  if (!raw || typeof raw !== "object") return;
  const { enabled, used_cents, limit_cents } = raw as Record<string, unknown>;
  if (typeof enabled !== "boolean") return;
  const cents = (v: unknown) => typeof v === "number" && v >= 0 && v <= Number.MAX_SAFE_INTEGER ? v : null;
  return { enabled, used_cents: cents(used_cents), limit_cents: cents(limit_cents) };
}

/** A pool as the database keys it: `''` for none. */
function poolKey(pool: string | null): string {
  return pool ?? "";
}

/** A pool as the wire spells it: null for none. */
function poolOf(v: unknown): string | null {
  return typeof v === "string" && v !== "" ? v : null;
}

// Internal only. A clamped wall timestamp cannot prove collector freshness.
type CleanReading = QuotaReading & { clamped?: boolean };

/** The well-formed readings of a snapshot; anything malformed is dropped. */
export function cleanReadings(raw: unknown, serverNow: Date): CleanReading[] {
  if (!Array.isArray(raw)) return [];
  const out: CleanReading[] = [];
  for (const r of raw.slice(0, MAX_READINGS)) {
    if (!r || typeof r !== "object") continue;
    const q = r as Record<string, unknown>;
    const provider = q.provider as QuotaProvider;
    const account = text(q.account, 64);
    if (!Object.hasOwn(PROVIDER_LABEL, provider) || !account || !/^[0-9a-f]+$/.test(account)) continue;
    // No pool (absent, null or empty), or a short key.
    if (q.pool !== undefined && q.pool !== null && typeof q.pool !== "string") continue;
    const pool = poolOf(q.pool);
    if (pool !== null && !POOL_RE.test(pool)) continue;
    if (pool !== null && IGNORED_POOLS.has(`${provider}:${pool}`)) continue;
    const expires = timestamp(q.login_expires_at);
    const observed = timestamp(q.observed_at);
    const planAt = timestamp(q.plan_at);
    const used = percent(q.used_pct);
    const resets = timestamp(q.resets_at);
    const reset = used !== null && Number.isFinite(resets) ? new Date(resets).toISOString() : null;
    const limits = cleanLimits(q.limits, used, reset);
    // The top-level fields are weekly, even if a reporter also copied its monthly limit there.
    const month = limits?.some(w => w.kind === "month") && !limits.some(w => w.kind === "week");
    const extra_usage = cleanExtra(q.extra_usage);
    // Without a figure the account is still signed in.
    const figure = Number.isFinite(observed) && (used !== null || !!limits?.length || !!extra_usage);
    out.push({
      provider,
      account,
      pool,
      label: text(q.label, 200),
      login_expires_at: Number.isFinite(expires) ? new Date(expires).toISOString() : null,
      signed_out: q.signed_out === true,
      plan: text(q.plan, 64),
      ...(Number.isFinite(planAt) && { plan_at: new Date(Math.min(planAt, serverNow.getTime())).toISOString() }),
      used_pct: figure && !month ? used : null,
      resets_at: figure && !month ? reset : null,
      ...(figure && limits && { limits }),
      ...(figure && extra_usage && { extra_usage }),
      ...(observed > serverNow.getTime() ? { clamped: true } : {}),
      // Shown as "as of"; a clock running ahead must not show a time from the future.
      observed_at: figure ? new Date(Math.min(observed, serverNow.getTime())).toISOString() : null,
      source: figure ? (text(q.source, 16) ?? "unknown") : "none",
    });
  }
  return out;
}

/**
 * Decide whether an `account_quota_minutes` history row should be written from the rows returned
 * by the atomic `INSERT ... ON CONFLICT DO UPDATE ... WHERE <WINS> RETURNING` upsert.
 *
 * Returns the `used_pct` to record only when the upsert returned a row (inserted or actually
 * updated by `WINS`), `used_pct` is non-null, and `resets_at` is in the future or null.
 */
export function quotaMinuteValueToRecord(
  upsertedRows: readonly Row[],
  reading: Pick<QuotaReading, "used_pct" | "resets_at">,
  serverNow: Date,
): number | null {
  if (upsertedRows.length === 0) return null;
  const used = upsertedRows[0]?.used_pct;
  if (reading.used_pct === null || used === null || used === undefined) return null;
  const resetsAtMs = reading.resets_at === null ? null : Date.parse(reading.resets_at);
  const resetsInFutureOrNull =
    resetsAtMs === null || (Number.isFinite(resetsAtMs) && resetsAtMs > serverNow.getTime());
  if (!resetsInFutureOrNull) return null;
  return Number(used);
}

/** Drop only the login association. Keep the last figure and history after removal or revocation. */
export async function retireMissingLogins(tx: DbTx, collectorId: string, readings: QuotaReading[]) {
  const keep = readings.map((r) => sql`(${r.provider}, ${r.account}, ${poolKey(r.pool)})`);
  await tx.execute(sql`
    DELETE FROM collector_logins
    WHERE collector_id = ${collectorId}
    ${keep.length ? sql`AND (provider, account, pool) NOT IN (${sql.join(keep, sql`, `)})` : sql``}
  `);
}

/** Record one snapshot's readings (inside the ingest transaction). */
export async function recordQuotas(
  tx: DbTx,
  machineId: string,
  readings: CleanReading[],
  serverNow: Date,
  role: ObserverRole = "machine",
): Promise<void> {
  if (!quotaEnabled()) return;
  const now = serverNow.toISOString();
  // Overlapping snapshots must acquire shared quota rows in the same order.
  const compare = (a: string, b: string) => a < b ? -1 : a > b ? 1 : 0;
  const ordered = [...readings].sort((a, b) => compare(a.provider, b.provider)
    || compare(a.account, b.account) || compare(poolKey(a.pool), poolKey(b.pool)));
  for (const r of ordered) {
    const pool = poolKey(r.pool);
    if (role === "machine") {
      await tx.execute(sql`
        INSERT INTO machine_accounts (machine_id, provider, pool, account, seen_at)
        VALUES (${machineId}, ${r.provider}, ${pool}, ${r.account}, ${now})
        ON CONFLICT (machine_id, provider, pool) DO UPDATE SET account = EXCLUDED.account, seen_at = EXCLUDED.seen_at
      `);
    }
    // Atomic upsert: inserts a new account or updates an existing row only when `WINS` holds
    // against the locked row. `RETURNING` yields a row iff inserted or actually updated by `WINS`.
    const held = await rows(
      tx,
      sql`
      INSERT INTO account_quotas AS q
        (provider, account, pool, label, used_pct, resets_at, observed_at, source, last_seen_at, limits, extra_usage)
      VALUES (${r.provider}, ${r.account}, ${pool}, ${r.label}, ${r.used_pct}, ${r.resets_at}, ${r.observed_at},
        ${r.source}, ${now}, ${JSON.stringify(r.limits) ?? null}::jsonb, ${JSON.stringify(r.extra_usage) ?? null}::jsonb)
      ON CONFLICT (provider, account, pool) DO UPDATE SET
        label = COALESCE(EXCLUDED.label, q.label),
        last_seen_at = EXCLUDED.last_seen_at,
        used_pct = EXCLUDED.used_pct,
        limits = EXCLUDED.limits,
        extra_usage = EXCLUDED.extra_usage,
        resets_at = COALESCE(EXCLUDED.resets_at, CASE WHEN EXCLUDED.used_pct IS NOT NULL AND q.resets_at > now() THEN q.resets_at END),
        source = EXCLUDED.source,
        observed_at = EXCLUDED.observed_at
      WHERE ${WINS}
      RETURNING q.used_pct
    `,
    );
    if (r.plan) {
      // The provider's latest word wins. A saved login can name an old plan, even beside a live
      // figure, so it only counts until the provider has named one.
      const at = r.plan_at ?? null;
      await tx.execute(sql`
        UPDATE account_quotas AS q
        SET plan = ${r.plan}, plan_at = ${at}, plan_since = CASE WHEN q.plan <> ${r.plan} THEN now() ELSE q.plan_since END
        WHERE q.provider = ${r.provider} AND q.account = ${r.account} AND q.pool = ${pool}
          AND CASE WHEN q.plan_at IS NULL THEN q.plan IS DISTINCT FROM ${r.plan} OR ${at}::timestamptz IS NOT NULL
            ELSE ${at}::timestamptz > q.plan_at END
      `);
    }
    // A later machine figure can win the wall while the collector still wins the planner.
    const fresh = !pool && isSwitchProvider(r.provider) && !r.clamped && !r.signed_out && !!r.observed_at
      && Date.parse(r.observed_at) >= serverNow.getTime() - FRESH_MS;
    if (fresh && r.used_pct !== null) {
      const { used_pct, resets_at, limits, extra_usage } = r;
      await tx.execute(sql`
        INSERT INTO quota_samples (provider, account, role, observed_at, figure)
        VALUES (${r.provider}, ${r.account}, ${role}, ${r.observed_at},
          ${JSON.stringify({ used_pct, resets_at, limits, extra_usage })}::jsonb)
        ON CONFLICT DO NOTHING
      `);
    }
    if (role === "collector") {
      // Login health is independent of the winning figure. Replaying the same cached
      // answer every heartbeat must never make a stalled collector look current.
      const collected = !r.clamped && r.observed_at && Date.parse(r.observed_at) <= serverNow.getTime()
        ? r.observed_at : null;
      await tx.execute(sql`
        INSERT INTO collector_logins AS l
          (collector_id, provider, account, pool, collector_since, collected_at, login_expires_at, signed_out)
        VALUES (${machineId}, ${r.provider}, ${r.account}, ${pool}, ${now}, ${collected}, ${r.login_expires_at}, ${r.signed_out})
        ON CONFLICT (collector_id, provider, account, pool) DO UPDATE SET
          collected_at = GREATEST(l.collected_at, EXCLUDED.collected_at),
          login_expires_at = EXCLUDED.login_expires_at,
          signed_out = EXCLUDED.signed_out
      `);
    }
    // Monthly history has its own series, outside the unpooled weekly account-value query.
    const month = r.used_pct === null && !pool ? r.limits?.find(w => w.kind === "month") : undefined;
    const used = month && held.length && (!month.resets_at || Date.parse(month.resets_at) > serverNow.getTime())
      ? month.used_pct : quotaMinuteValueToRecord(held, r, serverNow);
    if (used !== null) {
      // History: the account's figure as of this minute (the highest accepted during it).
      await tx.execute(sql`
        INSERT INTO account_quota_minutes AS m (provider, account, pool, bucket_at, used_pct_max, "full")
        VALUES (${r.provider}, ${r.account}, ${month ? "month" : pool}, date_bin('1 minute', ${now}::timestamptz, ${BIN_ORIGIN}), ${used},
          ${r.limits?.some((w) => w.used_pct >= 99) ?? null})
        ON CONFLICT (provider, account, pool, bucket_at) DO UPDATE
          SET used_pct_max = GREATEST(m.used_pct_max, EXCLUDED.used_pct_max), "full" = m."full" OR EXCLUDED."full"
        WHERE EXCLUDED.used_pct_max > m.used_pct_max OR EXCLUDED."full" IS DISTINCT FROM m."full"
      `);
    }
    // Any reading can show a limit was reached, not only the one that won or one with a weekly figure.
    if (fresh && r.limits?.some((w) => w.used_pct >= 99)) {
      await tx.execute(sql`
        UPDATE account_quota_minutes SET "full" = true
        WHERE provider = ${r.provider} AND account = ${r.account} AND pool = ${pool} AND "full" IS NOT TRUE
          AND bucket_at > ${now}::timestamptz - make_interval(secs => ${FRESH_MS / 1000})
      `);
    }
    if (held.length === 0) {
      // Presence can advance independently. The figure and its timestamp stay together.
      await tx.execute(sql`
        UPDATE account_quotas AS q
        SET
          label = COALESCE(${r.label}, q.label),
          last_seen_at = ${now}
        WHERE q.provider = ${r.provider} AND q.account = ${r.account} AND q.pool = ${pool}
      `);
    }
  }
}

export type WallQuota = AccountQuota & { month?: ShortQuota };

/** Every account (and pool) heard of recently, with the machines signed in to it now. */
export async function wallQuotas(executor: Pick<DbTx, "execute"> = db): Promise<WallQuota[]> {
  if (!quotaEnabled()) return [];
  const list = await rows(
    executor,
    sql`
      SELECT q.provider, q.account, q.pool, q.label, q.plan, q.used_pct, q.resets_at, q.observed_at, q.source, q.limits,
        best.collector_id, best.collector_since, best.collected_at, best.login_expires_at, best.signed_out,
        COALESCE(
          (SELECT array_agg(m.machine_id::text ORDER BY m.machine_id)
             FROM machine_accounts m
            WHERE m.provider = q.provider AND m.account = q.account AND m.pool = q.pool
              AND m.seen_at > now() - make_interval(secs => ${SIGNED_IN_MS / 1000})),
          '{}'
        ) AS machine_ids
      FROM account_quotas q
      -- Choose one whole login. Prefer a working collector without any wall
      -- warnings, then the most recent real reading. Never mix login fields.
      LEFT JOIN LATERAL (
        SELECT l.* FROM collector_logins l JOIN machines c ON c.id = l.collector_id
        WHERE (l.provider, l.account, l.pool) = (q.provider, q.account, q.pool)
        ORDER BY (c.connectivity = 'online') DESC,
          (l.signed_out OR COALESCE(l.login_expires_at <= now(), false)),
          (COALESCE(l.collected_at, l.collector_since) > now() - interval '30 minutes') DESC,
          (l.login_expires_at IS NULL OR l.login_expires_at > now() + interval '3 days') DESC,
          l.collected_at DESC NULLS LAST, l.collector_id
        LIMIT 1
      ) best ON true
      WHERE q.last_seen_at > now() - make_interval(days => ${FORGET_DAYS})
      ORDER BY q.provider, q.label NULLS LAST, q.account, q.pool
    `,
  );
  return list.map((r) => ({
    provider: r.provider as QuotaProvider,
    account: String(r.account),
    pool: poolOf(r.pool),
    label: (r.label as string | null) ?? null,
    plan: (r.plan as string | null) ?? null,
    usedPct: r.used_pct === null ? null : Math.round(Number(r.used_pct)),
    resetsAt: r.resets_at ? new Date(r.resets_at as string).getTime() : null,
    observedAt: r.observed_at ? new Date(r.observed_at as string).getTime() : null,
    source: String(r.source),
    machineIds: (r.machine_ids as string[]) ?? [],
    collectorId: (r.collector_id as string | null) ?? null,
    collectorSince: r.collector_since ? new Date(r.collector_since as string).getTime() : null,
    collectedAt: r.collected_at ? new Date(r.collected_at as string).getTime() : null,
    loginExpiresAt: r.login_expires_at ? new Date(r.login_expires_at as string).getTime() : null,
    signedOut: r.signed_out === true,
    short: shortLimit(r.limits as QuotaLimit[] | null),
    month: wallLimit((r.limits as QuotaLimit[] | null)?.find(l => l.kind === "month")),
  }));
}

/** A plan's 5-hour limit, or whatever short one it has instead. */
export function shortLimit(limits: readonly QuotaLimit[] | null): ShortQuota | undefined {
  return wallLimit(limits?.find((l) => /^\d+[hm]$/.test(l.kind)));
}

function wallLimit(w: QuotaLimit | undefined): ShortQuota | undefined {
  return w && { kind: w.kind, usedPct: Math.round(w.used_pct), resetsAt: w.resets_at ? Date.parse(w.resets_at) : null };
}

/** Share used over time, per account and pool (the highest reading in each bucket). */
export async function quotaHistory(range: MetricsRange): Promise<QuotaHistory> {
  const step = METRICS_RANGE_STEP_SEC[range];
  if (!quotaEnabled()) return { range, stepSec: step, accounts: [] };
  const since = new Date(Date.now() - METRICS_RANGE_MS[range]).toISOString();
  const list = await rows(
    db,
    sql`
      SELECT m.provider, m.account, m.pool, q.label,
        date_bin(make_interval(secs => ${step}), m.bucket_at, ${BIN_ORIGIN}) AS at,
        MAX(m.used_pct_max) AS used
      FROM account_quota_minutes m
      LEFT JOIN account_quotas q ON q.provider = m.provider AND q.account = m.account
        AND q.pool = CASE WHEN m.pool = 'month' THEN '' ELSE m.pool END
      WHERE m.bucket_at >= ${since}
      GROUP BY 1, 2, 3, 4, 5
      ORDER BY 1, 4 NULLS LAST, 2, 3, 5
    `,
  );
  const byAccount = new Map<string, QuotaHistoryAccount>();
  for (const r of list) {
    const key = `${r.provider}:${r.account}:${r.pool}`;
    let a = byAccount.get(key);
    if (!a) {
      a = {
        provider: r.provider as QuotaProvider,
        account: String(r.account),
        pool: poolOf(r.pool),
        label: (r.label as string | null) ?? null,
        points: [],
      };
      byAccount.set(key, a);
    }
    a.points.push({ at: new Date(r.at as string).getTime(), usedPct: Math.round(Number(r.used) * 10) / 10 });
  }
  return { range, stepSec: step, accounts: [...byAccount.values()] };
}

export async function pruneQuotas(ex: Pick<DbTx, "execute"> = db): Promise<void> {
  if (!quotaEnabled()) return;
  await ex.execute(
    sql`DELETE FROM account_quota_minutes WHERE bucket_at < now() - make_interval(days => ${RETENTION_DAYS})`,
  );
  await ex.execute(sql`DELETE FROM quota_samples WHERE observed_at < now() - interval '1 hour'`);
  await ex.execute(sql`DELETE FROM account_switches WHERE at < now() - interval '30 days'`);
  // A machine's latest decision still says where it belongs.
  await ex.execute(sql`
    DELETE FROM quota_decisions d WHERE changed_at < now() - make_interval(days => ${RETENTION_DAYS})
      AND EXISTS (SELECT 1 FROM quota_decisions newer
        WHERE newer.provider = d.provider AND newer.machine_id IS NOT DISTINCT FROM d.machine_id
          AND newer.changed_at > d.changed_at)
  `);
}
