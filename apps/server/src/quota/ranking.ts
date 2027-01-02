import type { ObserverRole, QuotaLimit, QuotaReading } from "@aoc/protocol";

export const PROVIDERS = ["claude_code", "codex"] as const;
export type Provider = typeof PROVIDERS[number];
export const isSwitchProvider = (value: unknown): value is Provider => PROVIDERS.some(p => p === value);
export const MINUTE = 60_000;
export const FRESH_MS = 5 * MINUTE;
/** Machines leave an account here unless the planner has worked out a better point. */
export const LEAVE_PCT = 97;
export type LeaveAt = (account: string, kind: string) => number;
/** A failed read backs off for 10 minutes; that alone is no reason to leave an account. */
export const UNREAD_MS = 30 * MINUTE;

export interface Sample {
  provider: string;
  account: string;
  role: ObserverRole;
  observedAt: number;
  figure: Pick<QuotaReading, "used_pct" | "resets_at" | "limits" | "extra_usage">;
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

/** Codex gives an unused account a reset seven days from now, which slides until the first use. */
function unstarted({ figure, observedAt }: Sample) {
  if (!figure.resets_at) return true;
  return !figure.used_pct && Date.parse(figure.resets_at) - observedAt >= 7 * 24 * 60 * MINUTE - 2 * MINUTE;
}

function assess(history: Sample[], now: number, leaveAt: LeaveAt) {
  history.sort((a, b) => b.observedAt - a.observedAt);
  const fresh = history.filter((s) => s.observedAt >= now - FRESH_MS && usable(s, now));
  const latest = fresh.find((s) => s.role === "collector") ?? fresh[0];
  if (!latest) return;
  // A cached replay is not a second reading.
  const previous = fresh.find((s) => s.role === latest.role && s.observedAt < latest.observedAt);
  const prior = previous ? windows(previous) : [];
  const blocked = new Set<string>();
  let out = null as "limit" | "pace" | null;

  const elapsed = previous ? latest.observedAt - previous.observedAt : 0;
  // Until the next reading. Claude is read every two minutes.
  const ahead = latest.provider === "claude_code" ? 2 * MINUTE : MINUTE;
  const limits = windows(latest).map(({ kind, used_pct, resets_at }) => {
    const before = prior.find((p) => p.kind === kind);
    const horizon = resets_at ? Math.min(ahead, Date.parse(resets_at) - latest.observedAt) : ahead;
    const projected = before ? used_pct + Math.max(0, used_pct - before.used_pct) * horizon / elapsed : null;
    const scope = model(kind);
    const reason = used_pct >= (scope ? LEAVE_PCT : leaveAt(latest.account, kind)) ? "limit"
      : projected !== null && projected > 100 ? "pace" : null;
    if (reason) {
      if (scope) blocked.add(scope);
      else out ??= reason;
    }
    return { kind, used_pct, resets_at, previousPct: before?.used_pct, projected };
  });

  const low = (w: QuotaLimit) => w.used_pct < 80;
  const twiceLow = !!previous && prior.every(low) && limits.every(low);
  return {
    account: latest.account, role: latest.role, observedAt: latest.observedAt,
    // An unused account can have no reset time yet: its week starts on first use, so it comes last.
    resetsAt: unstarted(latest) ? Infinity : Date.parse(latest.figure.resets_at!),
    limits, previousAt: previous?.observedAt, extraUsage: latest.figure.extra_usage,
    blockedModels: [...blocked].sort(), out, twiceLow,
  };
}

export type Assessment = NonNullable<ReturnType<typeof assess>>;

/** Accounts with a fresh reading: those with room first, then by weekly reset. Times are epoch ms. */
export function rankAccounts(
  provider: Provider, now: number, samples: readonly Sample[], leaveAt: LeaveAt = () => LEAVE_PCT,
): Assessment[] {
  if (!isSwitchProvider(provider)) return [];
  const groups = new Map<string, Sample[]>();
  for (const s of samples) {
    if (s.provider !== provider) continue;
    const group = groups.get(s.account) ?? [];
    group.push(s);
    groups.set(s.account, group);
  }
  return [...groups.values()]
    .map((group) => assess(group, now, leaveAt))
    .filter((a) => a !== undefined)
    .sort((a, b) => Number(!!a.out) - Number(!!b.out) ||
      (a.resetsAt === b.resetsAt ? 0 : a.resetsAt - b.resetsAt) || a.account.localeCompare(b.account));
}
