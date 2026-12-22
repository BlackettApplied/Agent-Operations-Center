import type { ObserverRole, QuotaLimit, QuotaReading } from "@aoc/protocol";

export const PROVIDERS = ["claude_code", "codex"] as const;
export type Provider = typeof PROVIDERS[number];
export const MINUTE = 60_000;
export const FRESH_MS = 5 * MINUTE;
/** A failed read backs off for 10 minutes; that alone is no reason to leave an account. */
export const UNREAD_MS = 30 * MINUTE;

export interface Sample {
  provider: string;
  account: string;
  role: ObserverRole;
  observedAt: number;
  figure: Pick<QuotaReading, "used_pct" | "resets_at" | "limits" | "extra_usage">;
}

export interface Follower {
  account: string;
  since: number;
  switches: number[];
}

interface SessionLimit {
  account: string;
  kind: "stop" | "throttle";
  model?: string;
}

function windows({ figure: f }: Sample): QuotaLimit[] {
  if (f.used_pct === null) return [];
  return [
    { kind: "week", used_pct: f.used_pct, resets_at: f.resets_at },
    ...(f.limits ?? []).filter((w) => w.kind !== "week"),
  ];
}

export function model(kind: string): string | undefined {
  return /^(?:week|5h|\d+m):(.+)$/.exec(kind)?.[1];
}

function usable(sample: Sample, now: number) {
  const limits = windows(sample);
  return sample.observedAt <= now && limits.length > 0 && limits.every((w) =>
    Number.isFinite(w.used_pct) && w.used_pct >= 0 && w.used_pct <= 100 &&
    (w.resets_at === null || Date.parse(w.resets_at) > now));
}

// Only the last estimate before a reset counts. Providers can move a deadline.
function lastReset(history: Sample[], latest: Sample, since: number) {
  let after = latest;
  for (const before of history) {
    if (before.role !== latest.role || before.observedAt >= after.observedAt) continue;
    if (!usable(before, before.observedAt)) continue;
    for (const w of windows(before)) {
      if (model(w.kind) || !w.resets_at) continue;
      const at = Date.parse(w.resets_at);
      if (at > since && at <= after.observedAt &&
          windows(after).some((l) => l.kind === w.kind && l.resets_at && Date.parse(l.resets_at) > at)) {
        return { kind: w.kind, at };
      }
    }
    if (before.observedAt <= since) break;
    after = before;
  }
  return null;
}

function assess(history: Sample[], now: number, since: number, stops: readonly SessionLimit[]) {
  history.sort((a, b) => b.observedAt - a.observedAt);
  const fresh = history.filter((s) => s.observedAt >= now - FRESH_MS && usable(s, now));
  const latest = fresh.find((s) => s.role === "collector") ?? fresh[0];
  if (!latest) return;
  // A cached replay is not a second reading.
  const previous = fresh.find((s) => s.role === latest.role && s.observedAt < latest.observedAt);
  const prior = previous ? windows(previous) : [];
  const blocked = new Set<string>();
  let out: "stop" | "limit" | "pace" | null = null;
  for (const stop of stops) {
    if (stop.account !== latest.account || stop.kind !== "stop") continue;
    if (stop.model) blocked.add(stop.model);
    else out = "stop";
  }

  const elapsed = previous ? latest.observedAt - previous.observedAt : 0;
  // Until the next reading. Claude is read every two minutes.
  const ahead = latest.provider === "claude_code" ? 2 * MINUTE : MINUTE;
  const limits = windows(latest).map(({ kind, used_pct, resets_at }) => {
    const before = prior.find((p) => p.kind === kind);
    const horizon = resets_at ? Math.min(ahead, Date.parse(resets_at) - latest.observedAt) : ahead;
    const projected = before ? used_pct + Math.max(0, used_pct - before.used_pct) * horizon / elapsed : null;
    const reason = used_pct >= 97 ? "limit" : projected !== null && projected > 100 ? "pace" : null;
    if (reason) {
      const scope = model(kind);
      if (scope) blocked.add(scope);
      else out ??= reason;
    }
    return { kind, used_pct, resets_at, previousPct: before?.used_pct, projected };
  });

  const reset = lastReset(history, latest, since);
  const low = (w: QuotaLimit) => w.used_pct < 80;
  const twiceLow = !!previous && prior.every(low) && limits.every(low);
  return {
    account: latest.account, role: latest.role, observedAt: latest.observedAt, 
    // An unused account can have no reset time yet: its week starts on first use, so it comes last.
    resetsAt: latest.figure.resets_at ? Date.parse(latest.figure.resets_at) : Infinity,
    limits, previousAt: previous?.observedAt, extraUsage: latest.figure.extra_usage,
    blockedModels: [...blocked].sort(), out, reset, twiceLow,
  };
}

/** Simulate one follower. Scoped stops exclude only the indicated models. Times are epoch ms. */
export function rankAccounts(
  provider: Provider, now: number, samples: readonly Sample[], current: Follower | null,
  stops: readonly SessionLimit[] = [],
) {
  const groups = new Map<string, Sample[]>();
  for (const s of samples) {
    if (s.provider !== provider) continue;
    const group = groups.get(s.account) ?? [];
    group.push(s);
    groups.set(s.account, group);
  }
  const ranking = [...groups.values()]
    .map((group) => assess(group, now, current?.since ?? now, stops))
    .filter((a) => a !== undefined)
    .sort((a, b) => Number(!!a.out) - Number(!!b.out) || a.resetsAt - b.resetsAt ||
      a.account.localeCompare(b.account));

  const held = ranking.find((a) => a.account === current?.account);
  const stay = (reason: string) => ({ choice: current?.account ?? null, reason, ranking });
  const best = ranking.find((a) => !a.out);
  if (!best) return stay("no room");
  if (!current) return { choice: best.account, reason: "start", ranking };
  if (held && !held.out && held.resetsAt <= best.resetsAt) return stay("soonest");
  const stopped = stops.some((s) => s.account === current.account && s.kind === "stop" && !s.model);
  if (!held && !stopped && (groups.get(current.account) ?? []).some((s) =>
    s.observedAt <= now && s.observedAt > now - UNREAD_MS)) return stay("waiting for a reading");
  if (!held?.out && !stopped && now - current.since < 30 * MINUTE) return stay("minimum stay");
  if (current.switches.filter((at) => at > now - 60 * MINUTE).length >= 2) return stay("hourly cap");

  const next = ranking.find((a) => {
    if (a.out) return false;
    if (!held) return true;
    if (a.resetsAt >= held.resetsAt) return !!held.out;
    return a.reset || a.twiceLow;
  });
  if (!next) return stay("awaiting reset or two low readings");
  const leaving = held ? held.out : stopped ? "stop" : "no fresh reading";
  const reason = leaving ?? (next.reset ? "reset" : "resets sooner");
  return { choice: next.account, reason, ranking };
}
