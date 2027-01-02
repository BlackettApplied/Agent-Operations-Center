/** Feeds the planner from the database once a minute and records the moves it asks for. */
import type { QuotaLimit, QuotaReading } from "@aoc/protocol";
import { and, eq, gt, gte, inArray, isNotNull, ne, sql } from "drizzle-orm";
import { db } from "../db";
import { accountQuotas, accountSwitches, machines, quotaDecisions, quotaSamples } from "../db/schema";
import type { DbTx } from "../projection/engine";
import { loadModelPrices, lookupModelPrice, priceBucketUsd, type ModelPrice, type PriceTable } from "../usage/pricing";
import { cleanStatus } from "./accounts";
import { quotaEnabled } from "./config";
import { LANDING, planMoves, type Move, type Plan, type PlanAccount, type PlanMachine, type Reason } from "./planner";
import {
  FRESH_MS, LEAVE_PCT, MINUTE, model, PROVIDERS, rankAccounts, type Assessment, type LeaveAt, type Provider, type Sample,
} from "./ranking";

const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
/** Rough API-equivalent dollars in 1% of a week, until an account's own usage says. Unknown plans
 *  count as the smallest, so a new small account never gets the whole fleet. */
const STARTING_SIZE: Record<string, number> = {
  free: 0.3, go: 0.5, plus: 1.5, prolite: 7, promax: 50, pro: 1.5, "max 5x": 7, "max 20x": 30, ultra: 30,
};
const SMALLEST = Math.min(...Object.values(STARTING_SIZE));
/** A 5-hour window holds about this share of the week. */
const SHORT_WINDOW = 0.2;
/** One machine's busiest pace, dollars an hour. */
const BURST = 60;
/** Dollars per token for a model without a known price: too high beats free. */
const UNPRICED: ModelPrice = {
  standard: { input: 5e-6, output: 25e-6, cacheRead: 0.5e-6, cacheWrite5m: 6.25e-6, cacheWrite1h: 10e-6 },
  fast: null, ultrafast: null,
};
/** Even an idle machine can start work at any moment. */
const IDLE_RATE = 1;

type Tx = Pick<DbTx, "select" | "execute">;
type Decision = typeof quotaDecisions.$inferInsert;
type Outcome = NonNullable<Decision["outcome"]>;

export interface CurrentPlan extends Plan {
  at: number;
  ranking: Assessment[];
  leaveAt: LeaveAt;
  /** Earlier moves that are over, by when they were asked for. */
  over: { at: Date; outcome: Outcome }[];
  /** Where each machine was when this was worked out, and its last switch by its own clock. */
  from: Map<string, { account: string; switched: string | null }>;
  /** For the report: dollars in 1% of each account, and each machine's dollars an hour. */
  sizes: Map<string, number>;
  rates: Map<string, number>;
}

/** The latest plans. Losing them in a restart costs nothing: the loop starts by making new ones. */
export const plans = new Map<Provider, CurrentPlan>();
export const currentPlan = (provider: Provider) => plans.get(provider);

/**
 * Windows the collector has just seen reach their leave point. That holds until they reset, the
 * collector sees room in the same windows, or 5 minutes pass. A reading that leaves them out says nothing.
 */
const filled = new Map<string, { at: number; until: number; kinds: string[] }>();

/** Between two passes, or in an answer without a weekly figure, a full window must still count. */
export function noteReadings(readings: readonly QuotaReading[], now: number) {
  for (const r of readings) {
    const provider = PROVIDERS.find((p) => p === r.provider);
    const at = Date.parse(r.observed_at ?? "");
    if (!provider || r.pool || r.signed_out || !(at > now - FRESH_MS)) continue;
    const ends = (w: QuotaLimit) => w.resets_at ? Date.parse(w.resets_at) : Infinity;
    const full = (r.limits ?? []).filter((w) => !model(w.kind) && ends(w) > now &&
      w.used_pct >= (plans.get(provider)?.leaveAt(r.account, w.kind) ?? LEAVE_PCT));
    const key = `${provider} ${r.account}`;
    const seen = filled.get(key);
    if (seen && seen.at > at) continue;
    if (full.length) {
      filled.set(key, { at, until: Math.min(at + FRESH_MS, ...full.map(ends)), kinds: full.map((w) => w.kind) });
    } else if (seen?.kinds.every((kind) => r.limits?.some((w) => w.kind === kind))) filled.delete(key);
  }
}

export function hasFilled(provider: Provider, account: string, now: number): boolean {
  return (filled.get(`${provider} ${account}`)?.until ?? 0) > now;
}

/** A 5-hour window is a small account of its own. */
const windowSize = (kind: string, size: number) => kind === "5h" || /^\d+m$/.test(kind) ? size * SHORT_WINDOW : size;

/**
 * Where machines leave an account. The last few percent are worth using, but one busy machine must
 * not run past the end between two readings. Paid extra usage keeps one more percent spare.
 */
export function leavePoint(provider: Provider, size: number, billed: boolean): number {
  const reading = provider === "claude_code" ? 2 : 1;
  return Math.min(billed ? 98 : 99, Math.max(80, 100 - 2 * BURST * (2 * reading) / 60 / size));
}

/** Dollars in 1% of a week. Use elsewhere only makes an account look smaller, so take a high day. */
export function accountSize(days: { usd: number; pct: number }[], start: number): number {
  const points = days.filter((d) => d.pct >= 2 && d.usd > 0)
    .map((d) => ({ size: d.usd / d.pct, pct: d.pct })).sort((a, b) => a.size - b.size);
  const total = points.reduce((sum, p) => sum + p.pct, 0);
  let seen = 0;
  const high = points.find((p) => (seen += p.pct) >= total * 0.75);
  return high ? (high.size * total + start * 5) / (total + 5) : start;
}

export async function recentSamples(ex: Pick<DbTx, "select">, provider: Provider, now: Date): Promise<Sample[]> {
  const rows = await ex.select().from(quotaSamples).where(and(
    eq(quotaSamples.provider, provider), gte(quotaSamples.observedAt, new Date(now.getTime() - HOUR)),
  ));
  return rows.map((s) => ({ ...s, observedAt: s.observedAt.getTime() }));
}

/** Every account's state, with the leave points everything else must agree on. */
export async function currentRanking(tx: Tx, provider: Provider, now: Date) {
  const { prices, known } = await accountSizes(tx, now.getTime());
  const sizeOf = (account: string) => known.get(`${provider} ${account}`)?.size ?? SMALLEST;
  const samples = await recentSamples(tx, provider, now);
  const billed = new Set(samples.filter((s) => s.figure.extra_usage?.enabled).map((s) => s.account));
  const leaveAt: LeaveAt = (account, kind) => {
    const safe = known.get(`${provider} ${account}`)?.safe;
    return safe ? leavePoint(provider, windowSize(kind, safe), billed.has(account)) : LEAVE_PCT;
  };
  return { ranking: rankAccounts(provider, now.getTime(), samples, leaveAt), leaveAt, samples, sizeOf, prices };
}

type TokenRow = Record<"machine" | "account" | "model" | "speed", string> & Record<string, unknown>;

function usd(price: ModelPrice, row: TokenRow, span = ""): number {
  const n = (key: string) => Number(row[key + span] ?? 0);
  return priceBucketUsd(price, {
    uncachedInput: n("uncached_input"), cacheRead: n("cache_read"), output: n("output"),
    cacheWrite5m: n("cache_write_5m"), cacheWrite1h: n("cache_write_1h"),
  }, row.speed);
}

const channels = ["uncached_input", "cache_read", "cache_write_5m", "cache_write_1h", "output"];
const sums = (span = "", since?: Date) => sql.join(channels.map((c) => {
  const when = since ? sql`FILTER (WHERE bucket_at >= ${since.toISOString()})` : sql``;
  return sql`sum(${sql.identifier(c)}) ${when} AS ${sql.identifier(c + span)}`;
}), sql`, `);

type Spent = TokenRow & { provider: string; hour: string };
type Climb = { provider: string; account: string; hour: string; day: string; pct: number };
type SizedAccount = { provider: string; account: string; plan: string | null };

/**
 * Two weeks of usage and how far each account climbed, by the hour. Both cover exactly the same
 * intervals between readings: at most 5 minutes long, with room in every window at both ends. Past
 * a limit, paid extra usage adds dollars without adding percent, and a gap can hide that.
 */
export async function usageHistory(tx: Pick<DbTx, "execute">, now: number) {
  const since = sql`greatest(now() - interval '14 days', coalesce(q.plan_since, '-infinity'))`;
  const readings = sql`
    SELECT *, coalesce(room AND step >= 0, false) AS good FROM (
      SELECT m.provider, m.account, m.bucket_at AS at, m.used_pct_max - lag(m.used_pct_max) OVER readings AS step,
        NOT (m."full" OR lag(m."full") OVER readings)
          AND m.bucket_at - lag(m.bucket_at) OVER readings <= interval '5 minutes' AS room
      FROM account_quota_minutes m JOIN account_quotas q USING (provider, account, pool)
      WHERE m.provider IN ${PROVIDERS} AND m.pool = '' AND m.bucket_at >= ${since}
      WINDOW readings AS (PARTITION BY m.provider, m.account ORDER BY m.bucket_at)) steps`;
  const all = sql.join(channels.map((c) => sql.identifier(c)), sql`, `);
  // Each minute of usage belongs to the first reading after it. One pass over both lists in order:
  // joining them by time instead can take minutes.
  const spent = await tx.execute<Spent>(sql`
    SELECT provider, account, model, speed, date_trunc('hour', next, 'UTC')::text AS hour, ${sums()}
    FROM (
      SELECT *, min(reading) OVER later AS next, min(reading) FILTER (WHERE good) OVER later AS next_good FROM (
        SELECT t.provider, t.account, t.bucket_at AS at, t.model, t.speed, ${all}, NULL::timestamptz AS reading, false AS good
        FROM token_usage_minutes t JOIN account_quotas q ON q.provider = t.provider AND q.account = t.account AND q.pool = ''
        WHERE t.provider IN ${PROVIDERS} AND t.bucket_at >= ${since} AND t.bucket_at < ${new Date(now + MINUTE).toISOString()}
        UNION ALL
        SELECT provider, account, at, NULL, NULL, ${sql.join(channels.map(() => sql`NULL::bigint`), sql`, `)}, at, good
        FROM (${readings}) r
      ) both_lists
      WINDOW later AS (PARTITION BY provider, account ORDER BY at DESC, reading NULLS LAST ROWS UNBOUNDED PRECEDING)
    ) matched
    WHERE reading IS NULL AND next = next_good GROUP BY 1, 2, 3, 4, 5`);
  const climbs = await tx.execute<Climb>(sql`
    SELECT provider, account, date_trunc('hour', at, 'UTC')::text AS hour,
      min(date_trunc('day', at, 'UTC'))::text AS day, sum(step)::float8 AS pct
    FROM (${readings}) r WHERE good GROUP BY 1, 2, 3`);
  return { spent: [...spent], climbs: [...climbs] };
}

/** Dollars in 1% of an account. A leave point uses the safe one: never above what its plan starts with. */
interface Size { size: number; safe: number }

/** The size of each account. One with an unknown plan and no usage yet is left out. */
export function learnSizes(
  accounts: readonly SizedAccount[], { spent, climbs }: { spent: readonly Spent[]; climbs: readonly Climb[] }, prices: PriceTable,
): Map<string, Size> {
  const hourly = new Map<string, number>();
  for (const row of spent) {
    const key = `${row.provider} ${row.account} ${row.hour}`;
    const price = lookupModelPrice(prices, row.model);
    // A guessed price would make the account look bigger or smaller than it is: skip the hour.
    hourly.set(key, (hourly.get(key) ?? 0) + (price ? usd(price, row) : NaN));
  }
  const measured = accounts.map((a) => {
    const days = new Map<string, { usd: number; pct: number }>();
    for (const c of climbs) {
      const spending = hourly.get(`${c.provider} ${c.account} ${c.hour}`) ?? 0;
      if (c.provider !== a.provider || c.account !== a.account || Number.isNaN(spending)) continue;
      const day = days.get(c.day) ?? { usd: 0, pct: 0 };
      day.pct += c.pct;
      day.usd += spending;
      days.set(c.day, day);
    }
    return { ...a, days: [...days.values()] };
  });
  return new Map(measured.flatMap((a) => {
    const start = STARTING_SIZE[a.plan?.toLowerCase() ?? ""] ?? 0;
    // Accounts on the same plan are the same size, so a new one can borrow from its peers.
    const peers = measured.filter((p) => p !== a && p.provider === a.provider && a.plan && p.plan === a.plan);
    const guess = accountSize(peers.flatMap((p) => p.days), start);
    const size = accountSize(a.days, guess || SMALLEST);
    // A pure guess must not set a leave point.
    return guess || size !== SMALLEST ? [[`${a.provider} ${a.account}`, { size, safe: Math.min(size, start || size) }] as const] : [];
  }));
}

let history: { at: number; plans: string; accounts: SizedAccount[]; usage: Awaited<ReturnType<typeof usageHistory>> } | undefined;
let sizes: { from: typeof history; prices: PriceTable; known: Map<string, Size> } | undefined;

/** Sizes move slowly, so ten minutes old is fine unless a plan has changed. */
async function accountSizes(tx: Tx, now: number) {
  const q = accountQuotas;
  const accounts = await tx.select({ provider: q.provider, account: q.account, plan: q.plan, planSince: q.planSince })
    .from(q).where(and(inArray(q.provider, PROVIDERS), eq(q.pool, ""))).orderBy(q.provider, q.account);
  const plans = JSON.stringify(accounts);
  if (history?.plans !== plans || now - history.at >= 10 * MINUTE) {
    history = { at: now, plans, accounts, usage: await usageHistory(tx, now) };
  }
  // Before the first price fetch, ask for prices again without reading the two weeks again.
  if (sizes?.from !== history || !sizes.prices.size) {
    const { table: prices } = await loadModelPrices();
    sizes = { from: history, prices, known: learnSizes(accounts, history.usage, prices) };
  }
  return sizes;
}

interface MachineUse { rate: number; models: Set<string> }

/** Each machine's pace, and what this fleet spent on each account over the past hour. */
async function usage(tx: Tx, provider: Provider, now: Date, prices: PriceTable) {
  const ago = (ms: number) => new Date(now.getTime() - ms);
  const rows = await tx.execute<TokenRow & { active: boolean }>(sql`
    SELECT machine_id AS machine, account, model, speed, bool_or(bucket_at >= ${ago(5 * MINUTE).toISOString()}) AS active,
      ${sums("_day")}, ${sums("_half", ago(30 * MINUTE))}, ${sums("_hour", ago(HOUR))}
    FROM token_usage_minutes WHERE provider = ${provider}
      AND bucket_at >= ${ago(DAY).toISOString()} AND bucket_at < ${ago(-MINUTE).toISOString()}
    GROUP BY 1, 2, 3, 4`);
  const spending = new Map<string, MachineUse & { day: number; half: number }>();
  const spent = new Map<string, number>();
  for (const row of rows) {
    const m = spending.get(row.machine) ?? { day: 0, half: 0, rate: 0, models: new Set<string>() };
    const price = lookupModelPrice(prices, row.model) ?? UNPRICED;
    m.day += usd(price, row, "_day");
    m.half += usd(price, row, "_half");
    if (row.active) m.models.add(row.model);
    spending.set(row.machine, m);
    spent.set(row.account, (spent.get(row.account) ?? 0) + usd(price, row, "_hour"));
  }
  for (const m of spending.values()) m.rate = Math.max(m.day / 24, m.half * 2);
  return { machines: spending as Map<string, MachineUse>, spent };
}

/** Use this fleet's own tokens cannot explain, in dollars an hour. */
export function outsideUse(samples: readonly Sample[], latest: Assessment, size: number, spentLastHour: number): number {
  const first = samples.filter((s) => s.account === latest.account && s.role === latest.role && s.figure.used_pct !== null &&
    s.figure.used_pct <= latest.limits[0]!.used_pct).sort((a, b) => a.observedAt - b.observedAt)[0];
  const hours = first ? (latest.observedAt - first.observedAt) / HOUR : 0;
  if (hours < 0.5) return 0;
  // Percentages are rounded, so the first point of a climb may not be real.
  const climb = latest.limits[0]!.used_pct - first!.figure.used_pct! - 1;
  return Math.max(0, (climb * size - spentLastHour) / hours);
}

function planWindow(w: QuotaLimit, size: number, leaveAt: number) {
  return {
    left: Math.max(0, leaveAt - w.used_pct) * windowSize(w.kind, size),
    resetsAt: w.resets_at ? Date.parse(w.resets_at) : null,
  };
}

export const moveLine = (provider: Provider, m: Move) =>
  `[accounts] plan ${provider} ${m.machine.slice(0, 8)} ${m.from.slice(0, 6)} -> ${m.to.slice(0, 6)} (${m.reason})`;

/** Work out one provider's plan. Writes nothing. */
export async function makePlan(tx: Tx, provider: Provider, now: Date): Promise<CurrentPlan> {
  const time = now.getTime();
  const { ranking, leaveAt, samples, sizeOf, prices } = await currentRanking(tx, provider, now);
  for (const r of ranking) if (hasFilled(provider, r.account, time)) r.out ??= "limit";
  const use = await usage(tx, provider, now, prices);

  const fleet = await tx.select({ id: machines.id, snapshot: machines.latestSnapshot }).from(machines)
    .where(and(eq(machines.role, "machine"), ne(machines.connectivity, "unreachable")));
  // Everything below goes by when this server heard of a switch. Machine clocks can be off.
  const switches = await tx.select().from(accountSwitches)
    .where(and(eq(accountSwitches.provider, provider), gt(accountSwitches.receivedAt, new Date(time - 6 * HOUR))));
  const d = quotaDecisions;
  const asked = await tx.select({
    machine: d.machineId, from: d.fromAccount, to: d.toAccount, reason: d.reason, at: d.changedAt, outcome: d.outcome,
  }).from(d).where(and(eq(d.provider, provider), isNotNull(d.machineId), gt(d.changedAt, new Date(time - HOUR - LANDING))))
    .orderBy(d.changedAt);

  const accounts: PlanAccount[] = ranking.map((r) => ({
    account: r.account, resetsAt: r.resetsAt, out: !!r.out, low: r.twiceLow, blockedModels: r.blockedModels,
    windows: r.limits.filter((w) => !model(w.kind)).map((w) => planWindow(w, sizeOf(r.account), leaveAt(r.account, w.kind))),
    outside: outsideUse(samples, r, sizeOf(r.account), use.spent.get(r.account) ?? 0),
  }));
  const list: PlanMachine[] = [];
  const over: CurrentPlan["over"] = [];
  const from: CurrentPlan["from"] = new Map();
  for (const { id, snapshot } of fleet) {
    const status = cleanStatus(snapshot?.account_status);
    const held = status?.held.filter((h) => h.provider === provider) ?? [];
    const live = held.find((h) => h.in_use);
    const state = status?.providers.find((p) => p.provider === provider);
    if (!live || !state) continue;
    from.set(id, { account: live.account, switched: state.last_switch?.at ?? null });
    const mine = switches.filter((s) => s.machineId === id);
    const requests = asked.filter((r) => r.machine === id);
    for (const r of requests) {
      if (r.outcome) continue;
      const since = mine.filter((s) => s.receivedAt > r.at);
      // Once it has moved, by request or not, the request is done. Coming back does not revive it.
      r.outcome = live.account === r.to || since.some((s) => s.toAccount === r.to) ? "landed"
        : since.length || live.account !== r.from ? "changed" : time - r.at.getTime() >= LANDING ? "failed" : null;
      if (r.outcome) over.push({ at: r.at, outcome: r.outcome });
    }
    const open = requests.filter((r) => !r.outcome).at(-1);
    list.push({
      id, account: live.account, auto: state.automation === "on" && live.usable && !!status?.paced,
      usable: held.filter((h) => h.usable).map((h) => h.account),
      rate: Math.max(IDLE_RATE, use.machines.get(id)?.rate ?? 0), models: [...use.machines.get(id)?.models ?? []],
      since: Math.max(0, ...mine.map((s) => s.receivedAt.getTime())),
      left: mine.flatMap((s) => s.fromAccount ?? []),
      switches: mine.filter((s) => s.reason !== "manual" && s.receivedAt.getTime() > time - HOUR).length,
      failed: requests.filter((r) => r.outcome === "failed" && r.to !== live.account &&
        !mine.some((s) => s.toAccount === r.to && s.receivedAt > r.at)).map((r) => r.to),
      ...(open && { asked: { account: open.to, reason: open.reason as Reason } }),
    });
  }
  const last = Math.max(0, ...switches.map((s) => s.receivedAt.getTime()), ...asked.map((r) => r.at.getTime()));
  const plan = planMoves(time, accounts, list, last);
  for (const r of asked) {
    if (!r.outcome && list.some((m) => m.id === r.machine) && !plan.pending.has(r.machine!)) over.push({ at: r.at, outcome: "withdrawn" });
  }
  return {
    ...plan, at: time, ranking, leaveAt, over, from,
    sizes: new Map(ranking.map((r) => [r.account, sizeOf(r.account)])), rates: new Map(list.map((m) => [m.id, m.rate])),
  };
}

/** Plan one provider and record its moves. */
export async function plan(tx: DbTx, provider: Provider, now: Date): Promise<CurrentPlan> {
  // Serialize the read and append even if server processes overlap during restart.
  await tx.execute(sql`SELECT pg_advisory_xact_lock(hashtext(${"quota:" + provider}))`);
  const next = await makePlan(tx, provider, now);
  const figures = next.ranking.map((r) => ({ ...r, lasts: next.lasts.get(r.account) }));
  const rows: Decision[] = next.moves.map((m, i) => ({
    provider, machineId: m.machine, changedAt: new Date(now.getTime() + i),
    fromAccount: m.from, toAccount: m.to, reason: m.reason, figures,
  }));
  for (const { at, outcome } of next.over) {
    await tx.update(quotaDecisions).set({ outcome })
      .where(and(eq(quotaDecisions.provider, provider), eq(quotaDecisions.changedAt, at)));
  }
  if (rows.length) await tx.insert(quotaDecisions).values(rows);
  return next;
}

export function startPlanning() {
  if (!quotaEnabled()) return;
  async function tick() {
    for (const provider of PROVIDERS) {
      try {
        const next = await db.transaction((tx) => plan(tx, provider, new Date()));
        plans.set(provider, next);
        for (const m of next.moves) console.log(moveLine(provider, m));
      } catch (err) {
        console.error(`[accounts] planning ${provider} failed:`, err instanceof Error ? err.message : err);
      }
    }
    setTimeout(tick, MINUTE);
  }
  void tick();
}
