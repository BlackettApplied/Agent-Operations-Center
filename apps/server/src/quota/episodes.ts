import type { AccountQuota, Machine, QuotaAlert } from "@aoc/protocol";
import { isDeepStrictEqual } from "node:util";
import { and, eq, gt, inArray, sql } from "drizzle-orm";
import { accountQuotas, quotaEpisodes } from "../db/schema";
import type { DbTx } from "../projection/engine";
import { quotaEnabled } from "./config";
import { FRESH_MS, LEAVE_PCT, isSwitchProvider, model, PROVIDERS, UNREAD_MS, type Assessment, type LeaveAt } from "./ranking";
import { currentRanking } from "./planning";
import { FORGET_DAYS } from "./store";

type Row = typeof quotaEpisodes.$inferSelect;
type Known = Pick<typeof accountQuotas.$inferSelect,
  "account" | "extraUsage" | "usedPct" | "resetsAt" | "limits" | "observedAt">;

// A cleared row (since = null) suppresses a repeat until there is real room.
export interface Episode {
  since: number | null;
  /** No reading for too long: off the wall, but the same warning if they are still out. */
  hidden?: true;
  holdUntil: number;
  rearmAt: number | null;
  account: string;
  resetsAt: number | null;
  unread: number;
  paid: string[];
}

/** A missed reading or two doesn't use up an account that had room a moment ago. */
function hadRoom(q: Known, now: number, leaveAt: LeaveAt) {
  if (q.usedPct === null || !q.observedAt || q.observedAt.getTime() < now - UNREAD_MS) return false;
  const limits = [{ kind: "week", used_pct: q.usedPct, resets_at: q.resetsAt?.toISOString() ?? null },
    ...(q.limits ?? []).filter(w => w.kind !== "week" && !model(w.kind))];
  return limits.every(w => w.used_pct < leaveAt(q.account, w.kind) || (w.resets_at !== null && Date.parse(w.resets_at) <= now));
}

export function nextEpisode(
  last: Episode | undefined, ranking: Assessment[], known: Known[], now: number,
  leaveAt: LeaveAt = () => LEAVE_PCT,
): Episode | undefined {
  const reset = last?.rearmAt != null && last.rearmAt <= now;
  const paid = known.filter(q => {
    const fresh = ranking.find(r => r.account === q.account);
    return (fresh ? fresh.extraUsage : q.extraUsage)?.enabled;
  }).map(q => q.account).sort();
  if (!ranking.length) {
    if (!last || !known.length) return;
    if (last.since === null) return reset ? undefined : last;
    if (now < last.holdUntil) {
      const resetsAt = last.resetsAt !== null && last.resetsAt > now ? last.resetsAt : null;
      return { ...last, resetsAt, unread: known.length, paid };
    }
    return reset ? undefined : { ...last, hidden: true };
  }

  const room = ranking.filter(r => !r.out);
  if (room.length) {
    if (!last || reset || room.some(r => r.limits.every(w => model(w.kind) || w.used_pct < Math.min(95, leaveAt(r.account, w.kind) - 2)))) return;
    return { ...last, since: null };
  }
  if (last?.since === null && !reset) return last;
  const unread = known.filter(q => !ranking.some(r => r.account === q.account));
  if (last?.since == null && unread.some(q => hadRoom(q, now, leaveAt))) return last;

  // With every account out, currentRanking already orders by weekly reset, unknown last.
  const first = ranking[0];
  // An account is back when the last limit holding it up resets. Pace and stops wait for the week.
  const back = ranking.map(r => {
    const full = r.limits.filter(w => !model(w.kind) && w.used_pct >= leaveAt(r.account, w.kind));
    return Math.max(...(full.length ? full : r.limits.filter(w => w.kind === "week"))
      .map(w => w.resets_at ? Date.parse(w.resets_at) : Infinity));
  }).filter(Number.isFinite);
  const freshUntil = Math.max(...ranking.map(r => Math.min(r.observedAt + FRESH_MS,
    ...r.limits.filter(w => w.resets_at).map(w => Date.parse(w.resets_at!)))));
  return {
    since: last?.since ?? now, holdUntil: freshUntil + UNREAD_MS,
    rearmAt: back.length ? Math.min(...back) : null,
    account: first.account, resetsAt: Number.isFinite(first.resetsAt) ? first.resetsAt : null,
    unread: unread.length, paid,
  };
}

export async function refreshEpisodes(tx: DbTx, now: Date, subscribers: string[]) {
  const deliveries: Row[] = [];
  let changed = false;
  if (!quotaEnabled()) return { changed, deliveries };
  await tx.execute(sql`SELECT pg_advisory_xact_lock(hashtext('quota episodes'))`);
  const previous = await tx.select().from(quotaEpisodes).for("update");
  const q = accountQuotas;
  const accounts = await tx.select({
    provider: q.provider, account: q.account, extraUsage: q.extraUsage,
    usedPct: q.usedPct, resetsAt: q.resetsAt, limits: q.limits, observedAt: q.observedAt,
  }).from(q).where(and(inArray(q.provider, PROVIDERS), eq(q.pool, ""),
      gt(q.lastSeenAt, new Date(now.getTime() - FORGET_DAYS * 86_400_000))));
  for (const provider of PROVIDERS) {
    const prior = previous.find(p => p.provider === provider);
    const known = accounts.filter(q => q.provider === provider);
    if (!prior && !known.length) continue;
    const { ranking, leaveAt } = await currentRanking(tx, provider, now);
    const fresh = ranking.filter(r => known.some(q => q.account === r.account));
    const state = nextEpisode(prior?.state, fresh, known, now.getTime(), leaveAt);
    if (!isDeepStrictEqual(state, prior?.state)) changed = true;
    if (!state) {
      if (prior) await tx.delete(quotaEpisodes).where(eq(quotaEpisodes.provider, provider));
      continue;
    }
    // Only devices subscribed at the start get the alert. Keep failed sends across restarts.
    const pending = state.since === null ? [] : prior?.state.since === state.since
      ? prior.pending.filter(id => subscribers.includes(id)) : subscribers;
    const row = { provider, state, pending };
    if (!isDeepStrictEqual(row, prior)) {
      await tx.insert(quotaEpisodes).values(row)
        .onConflictDoUpdate({ target: quotaEpisodes.provider, set: { state, pending } });
    }
    if (pending.length && !state.hidden) deliveries.push(row);
  }
  return { changed, deliveries };
}

export function acknowledge(tx: Pick<DbTx, "update">, alert: QuotaAlert, id: string) {
  return tx.update(quotaEpisodes).set({ pending: sql`array_remove(${quotaEpisodes.pending}, ${id}::uuid)` })
    .where(and(eq(quotaEpisodes.provider, alert.provider),
      sql`${quotaEpisodes.state}->>'since' = ${String(alert.since)}`));
}

export function quotaAlerts(rows: Pick<Row, "state" | "provider">[], quotas: AccountQuota[], machines: Machine[]): QuotaAlert[] {
  return rows.flatMap(({ provider, state }) => {
    const { since, account, resetsAt, unread, paid } = state;
    if (!isSwitchProvider(provider) || since === null || state.hidden) return [];
    const known = quotas.filter(q => q.provider === provider);
    const label = known.find(q => q.account === account)?.label ?? null;
    const billingMachines = machines.filter(m => {
      const key = m.accounts?.find(a => a.provider === provider)?.account
        ?? known.find(q => q.machineIds.includes(m.machineId))?.account;
      return m.connectivity !== "unreachable" && key && paid.includes(key);
    }).map(m => m.name);
    return [{ provider, since, account, label, resetsAt, unread, billingMachines }];
  });
}
