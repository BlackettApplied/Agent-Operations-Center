import type { AccountQuota, Provider, QuotaProvider } from "@aoc/protocol";
import { createContext, useContext } from "react";
import { fmtAge, PROVIDER_LABEL, quotaPoolLabel, quotaPoolRank, quotaProviderLabel } from "../lib/format";

/** A reading older than this is shown dimmed: the account may have been used since. */
const STALE_MS = 6 * 3600_000;

/** Quotas on the wall, for rows to find their own account's. */
export const QuotaContext = createContext<{ quotas: AccountQuota[]; now: number }>({ quotas: [], now: 0 });

/** Choose the signed-in pool with the least quota left. Keep a reset or unread
 *  account for its label when no pool has a figure. */
export function useQuotaFor(provider: QuotaProvider, machineId: string | undefined): AccountQuota | undefined {
  const { quotas, now } = useContext(QuotaContext);
  if (!machineId) return undefined;
  let lowest: AccountQuota | undefined;
  for (const q of quotas) {
    if (q.provider !== provider || !q.machineIds.includes(machineId)) continue;
    if (!lowest || (left(q, now).pct ?? Infinity) < (left(lowest, now).pct ?? Infinity)) lowest = q;
  }
  return lowest;
}

/** A short name for an account that still tells it apart from the others on the wall: the
 *  shorter of the part before the @ ("work") and the domain ("gmail" for name@gmail.com),
 *  of those no other account shares; else the whole label. */
export function accountShortName(label: string, labels: readonly string[]): string {
  const at = label.indexOf("@");
  if (at <= 0) return label;
  const parts = (l: string): [string, string] => {
    const i = l.indexOf("@");
    return i <= 0 ? [l, ""] : [l.slice(0, i), l.slice(i + 1).split(".")[0]];
  };
  const others = [...new Set(labels)].filter((l) => l !== label).map(parts);
  const [local, domain] = parts(label);
  const unique = [
    !others.some(([l]) => l === local) && local,
    domain && !others.some(([, d]) => d === domain) && domain,
  ].filter((n): n is string => !!n);
  return unique.sort((a, b) => a.length - b.length)[0] ?? label;
}

/** Every account label on the wall, for `accountShortName`. */
export function useAccountLabels(): string[] {
  const { quotas } = useContext(QuotaContext);
  return quotas.flatMap((q) => (q.label ? [q.label] : []));
}

/** One card per account, in the order given; an account with several pools (Antigravity's
 *  Gemini and Claude + GPT) keeps them together on its card, in pool order. */
function byAccount(quotas: AccountQuota[]): AccountQuota[][] {
  const cards = new Map<string, AccountQuota[]>();
  for (const q of quotas) {
    const k = `${q.provider}:${q.account}`;
    const card = cards.get(k);
    if (card) card.push(q);
    else cards.set(k, [q]);
  }
  return [...cards.values()].map((pools) =>
    pools.sort((a, b) => quotaPoolRank(a.pool) - quotaPoolRank(b.pool)),
  );
}

interface Left {
  /** Share of the week left; `null` with no figure yet (just signed in). */
  pct: number | null;
  /** Too old to trust: the account may have been used since. */
  stale: boolean;
  /** The week reset after the figure was read. */
  reset: boolean;
}

/** Weekly share left (unknown after a reset until a new figure arrives). */
function left(q: AccountQuota, now: number): Left {
  if (q.usedPct === null || q.observedAt === null) return { pct: null, stale: true, reset: false };
  if (q.resetsAt !== null && q.resetsAt <= now) return { pct: null, stale: true, reset: true };
  return { pct: Math.max(0, 100 - q.usedPct), stale: now - q.observedAt > STALE_MS, reset: false };
}

function level(pct: number | null): "none" | "ok" | "warn" | "low" {
  if (pct === null) return "none";
  return pct <= 10 ? "low" : pct <= 25 ? "warn" : "ok";
}

/** "resets Mon 9 AM", or just the time when the reset is within a day. */
export function fmtResets(at: number | null, now: number): string | null {
  if (at === null) return null;
  const d = new Date(at);
  const days = (at - now) / 86_400_000;
  if (days < 1) return `resets ${d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}`;
  return `resets ${d.toLocaleDateString([], { weekday: "short" })} ${d.toLocaleTimeString([], { hour: "numeric" })}`;
}

export function quotaTitle(q: AccountQuota | undefined, now: number): string {
  if (!q) return "No weekly quota reported";
  const l = left(q, now);
  // A pool's title says whose pool it is in full (its tag may be cut short on the card).
  const name = q.label ?? `${PROVIDER_LABEL[q.provider]} account`;
  const who = q.pool == null ? name : `${name} (${quotaProviderLabel(q.provider, q.pool)})`;
  if (l.reset) return `${who}: weekly quota reset; no reading since`;
  if (l.pct === null || q.usedPct === null || q.observedAt === null) {
    return `${who}: ${q.machineIds.length > 0 ? "signed in; " : ""}no weekly quota reading yet`;
  }
  const parts = [`${who}: ${Math.round(l.pct)}% of the weekly quota left (${q.usedPct}% used)`];
  const r = fmtResets(q.resetsAt, now);
  if (r) parts.push(r);
  parts.push(`as of ${fmtAge(Math.max(0, (now - q.observedAt) / 1000))} ago (${q.source})`);
  return parts.join(" · ");
}

/** A ring that drains as the week's quota is used. */
export function QuotaRing({
  quota,
  now,
  size = "sm",
}: {
  quota: AccountQuota | undefined;
  now: number;
  size?: "sm" | "lg";
}) {
  const l = quota && left(quota, now);
  const title = quotaTitle(quota, now);
  const r = 7;
  const c = 2 * Math.PI * r;
  return (
    <svg
      className={`q-ring q-${level(l?.pct ?? null)}${l?.stale ? " q-stale" : ""} q-${size}`}
      viewBox="0 0 18 18"
      role="img"
      aria-label={title}
    >
      <title>{title}</title>
      <circle className="q-track" cx="9" cy="9" r={r} />
      {l?.pct != null && (
        <circle
          className="q-fill"
          cx="9"
          cy="9"
          r={r}
          strokeDasharray={`${(c * l.pct) / 100} ${c}`}
          transform="rotate(-90 9 9)"
        />
      )}
    </svg>
  );
}

/** The meter on a session row: its machine's account for that agent. */
export function RowQuota({ provider, machineId }: { provider: Provider; machineId: string | undefined }) {
  const q = useQuotaFor(provider, machineId);
  const { now } = useContext(QuotaContext);
  return q ? <QuotaRing quota={q} now={now} /> : null;
}

const STAT_CLASS = { none: "muted", low: "high", warn: "warn", ok: "ok" } as const;

function pctText(l: Left): string {
  return l.reset ? "reset" : l.pct === null ? "no reading yet" : `${Math.round(l.pct)}% left`;
}

/** Every account the system has seen and what is left of each: where to switch a machine to.
 *  (Not signed in anywhere now: dashed.) An account with several pools shows a small ring and
 *  figure per pool; it reads as low only when every pool is. */
export function AccountStrip({
  quotas,
  boardNow,
  onOpenAccount,
}: {
  quotas: AccountQuota[];
  boardNow: number;
  /** Open this account's value on the Metrics page. */
  onOpenAccount?: (provider: QuotaProvider, account: string) => void;
}) {
  if (quotas.length === 0) return null;
  const cards = byAccount(quotas);
  const isLow = (pools: AccountQuota[]) => pools.every((q) => level(left(q, boardNow).pct) === "low");
  const lowCount = cards.filter(isLow).length;
  return (
    <section className="machine-strip account-strip" aria-label="Agent accounts">
      <div className="ms-head">
        <span className="ms-title">
          <span>Accounts</span>
        </span>
        <span className="ms-count">
          <span>{`${cards.length}`}</span>
          {lowCount > 0 && <b className="ms-count-off">{`${lowCount} low`}</b>}
        </span>
      </div>
      <div className="ms-list">
        {cards.map((pools) => {
          const q = pools[0];
          // One pool (Antigravity tracks only Gemini now) gets the single account's large ring.
          const pooled = pools.length > 1;
          const idle = pools.every((p) => p.machineIds.length === 0);
          const l = left(q, boardNow);
          const resets = fmtResets(q.resetsAt, boardNow);
          return (
            <button
              type="button"
              key={`${q.provider}:${q.account}`}
              className={`ms-card acct-card${pooled ? " pooled" : ""}${idle ? " idle" : ""}${isLow(pools) ? " bad" : ""}`}
              title={[...pools.map((p) => quotaTitle(p, boardNow)), "Open in Metrics"].join("\n")}
              onClick={onOpenAccount ? () => onOpenAccount(q.provider, q.account) : undefined}
              disabled={!onOpenAccount}
            >
              {pooled ? (
                <span className="acct-rings">
                  {pools.map((p) => (
                    <QuotaRing key={p.pool ?? ""} quota={p} now={boardNow} />
                  ))}
                </span>
              ) : (
                <QuotaRing quota={q} now={boardNow} size="lg" />
              )}
              <div className="ms-open">
                <div className="ms-top">
                  <span className="ms-name">{q.label ?? q.account}</span>
                  <span className="acct-prov">{PROVIDER_LABEL[q.provider] ?? q.provider}</span>
                </div>
                <div className="ms-stats">
                  {pooled ? (
                    pools.map((p, i) => {
                      const pl = left(p, boardNow);
                      const pr = fmtResets(p.resetsAt, boardNow);
                      return (
                        <span key={p.pool ?? ""} className="acct-pool-stat">
                          {i > 0 && <span className="sepdot">·</span>}
                          <span className="acct-pool">{quotaPoolLabel(p.pool ?? "")}</span>
                          <span className={`ms-stat ${STAT_CLASS[level(pl.pct)]}`}>
                            <b>{pctText(pl).replace(" left", "")}</b>
                          </span>
                          {pr && pl.pct !== null && pl.pct < 100 && (
                            <span className="acct-pool-reset">{pr.replace("resets ", "")}</span>
                          )}
                        </span>
                      );
                    })
                  ) : (
                    <>
                      <span className={`ms-stat ${STAT_CLASS[level(l.pct)]}`}>
                        <b>{pctText(l)}</b>
                      </span>
                      {resets && l.pct !== null && (
                        <>
                          <span className="sepdot">·</span>
                          <span>{resets}</span>
                        </>
                      )}
                    </>
                  )}
                </div>
              </div>
            </button>
          );
        })}
      </div>
    </section>
  );
}
