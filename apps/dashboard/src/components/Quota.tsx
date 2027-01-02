import type { AccountQuota, Collector, QuotaProvider, ShortQuota } from "@aoc/protocol";
import { createContext, useContext } from "react";
import { fmtAge, PROVIDER_LABEL, quotaPoolLabel, quotaPoolRank, quotaProviderLabel } from "../lib/format";

export type WallQuota = AccountQuota & { month?: ShortQuota };

function monthly(q: WallQuota) {
  return q.provider === "grok" && q.usedPct === null ? q.month : undefined;
}

/** A reading older than this is shown dimmed: the account may have been used since. */
const STALE_MS = 6 * 3600_000;

/** Quotas on the wall, for rows to find their own account's. */
export const QuotaContext = createContext<{ quotas: WallQuota[]; now: number }>({ quotas: [], now: 0 });

/** Choose the signed-in pool with the least quota left. Keep a reset or unread
 *  account for its label when no pool has a figure. */
export function useQuotaFor(provider: QuotaProvider, machineId: string | undefined): WallQuota | undefined {
  const { quotas, now } = useContext(QuotaContext);
  if (!machineId) return undefined;
  let lowest: WallQuota | undefined;
  for (const q of quotas) {
    if (q.provider !== provider || !q.machineIds.includes(machineId)) continue;
    if (!lowest || (left(q, now).pct ?? Infinity) < (left(lowest, now).pct ?? Infinity)) lowest = q;
  }
  return lowest;
}

/** One card per account, in the order given; an account with several pools (Antigravity's
 *  Gemini and Claude + GPT) keeps them together on its card, in pool order. */
function byAccount(quotas: WallQuota[]): WallQuota[][] {
  const cards = new Map<string, WallQuota[]>();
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
  /** Share of the week or month left; `null` with no figure yet (just signed in). */
  pct: number | null;
  /** Too old to trust: the account may have been used since. */
  stale: boolean;
  /** The quota reset after the figure was read. */
  reset: boolean;
}

/** Weekly or monthly share left (unknown after a reset until a new figure arrives). */
function left(q: WallQuota, now: number): Left {
  const { usedPct, resetsAt } = monthly(q) ?? q;
  if (usedPct === null || q.observedAt === null) return { pct: null, stale: true, reset: false };
  if (resetsAt !== null && resetsAt <= now) return { pct: null, stale: true, reset: true };
  return { pct: Math.max(0, 100 - usedPct), stale: now - q.observedAt > STALE_MS, reset: false };
}

/** What is left of the plan's short limit, e.g. "5h 48% left". Nothing until it is in use, or once it has reset. */
export function shortLeft(q: AccountQuota, now: number): { pct: number; text: string; resets: string | null } | null {
  const s = q.short;
  if (!s || s.usedPct === 0 || (s.resetsAt !== null && s.resetsAt <= now) || left(q, now).stale) return null;
  const pct = Math.max(0, 100 - s.usedPct);
  return { pct, text: `${s.kind} ${pct}% left`, resets: fmtResets(s.resetsAt, now) };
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

function quotaResets(q: WallQuota, now: number): string | null {
  const month = monthly(q);
  if (!month) return fmtResets(q.resetsAt, now);
  if (month.resetsAt === null || month.resetsAt - now < 7 * 86_400_000) return fmtResets(month.resetsAt, now);
  const d = new Date(month.resetsAt);
  return `resets ${d.toLocaleDateString([], { month: "short", day: "numeric" })} ${d.toLocaleTimeString([], { hour: "numeric" })}`;
}

export function quotaTitle(q: WallQuota | undefined, now: number): string {
  if (!q) return "No weekly quota reported";
  const l = left(q, now);
  // A pool's title says whose pool it is in full (its tag may be cut short on the card).
  const name = q.label ?? `${PROVIDER_LABEL[q.provider]} account`;
  const who = q.pool == null ? name : `${name} (${quotaProviderLabel(q.provider, q.pool)})`;
  const month = monthly(q);
  const period = month ? "monthly" : "weekly";
  const { usedPct } = month ?? q;
  if (l.reset) return `${who}: ${period} quota reset; no reading since`;
  if (l.pct === null || usedPct === null || q.observedAt === null) {
    return `${who}: ${q.machineIds.length > 0 ? "signed in; " : ""}no ${period} quota reading yet`;
  }
  const parts = [`${who}: ${Math.round(l.pct)}% of the ${period} quota left (${usedPct}% used)`];
  const r = quotaResets(q, now);
  if (r) parts.push(r);
  const s = shortLeft(q, now);
  if (s) parts.push([s.text, s.resets].filter(Boolean).join(", "));
  parts.push(`as of ${fmtAge(Math.max(0, (now - q.observedAt) / 1000))} ago (${q.source})`);
  return parts.join(" · ");
}

/** A ring that drains as the week's or month's quota is used. */
export function QuotaRing({
  quota,
  now,
  size = "sm",
}: {
  quota: WallQuota | undefined;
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

/** Every meter keeps the first three slots. Grok adds a fourth only where signed in. */
export const METER_PROVIDERS = ["claude_code", "codex", "antigravity", "grok"] as const satisfies readonly QuotaProvider[];

const PROVIDER_SHORT_NAME: Record<QuotaProvider, string> = {
  claude_code: "Claude",
  codex: "Codex",
  antigravity: "Antigravity",
  grok: "Grok",
};

export function barTitle(provider: QuotaProvider, q: WallQuota | undefined, now: number): string {
  if (!q) return `${PROVIDER_LABEL[provider]}: no account on this machine`;
  return `${PROVIDER_LABEL[provider]} · ${quotaTitle(q, now)}`;
}

/** A machine's accounts as bars that drain as each quota is used. A slot with no
 *  account keeps a faint track so the order holds; no accounts at all shows nothing. */
export function QuotaBars({
  machineId,
  now,
  size = "sm",
}: {
  machineId: string | undefined;
  /** Defaults to the wall's clock. */
  now?: number;
  size?: "sm" | "lg";
}) {
  const ctx = useContext(QuotaContext);
  const at = now ?? ctx.now;
  const quotas = [
    useQuotaFor(METER_PROVIDERS[0], machineId),
    useQuotaFor(METER_PROVIDERS[1], machineId),
    useQuotaFor(METER_PROVIDERS[2], machineId),
    useQuotaFor(METER_PROVIDERS[3], machineId),
  ];
  if (!quotas.some(Boolean)) return null;
  const providers = METER_PROVIDERS.filter((p, i) => p !== "grok" || quotas[i]);
  const titles = providers.map((p, i) => barTitle(p, quotas[i], at));
  // On hover, only the share left per agent; the full detail stays for screen readers.
  const short = providers.map((p, i) => {
    const q = quotas[i];
    const l = q && left(q, at);
    const pct = !l ? "–" : l.reset ? "reset" : l.pct === null ? "no reading" : `${Math.round(l.pct)}%`;
    return `${PROVIDER_SHORT_NAME[p]}${q && monthly(q) ? " monthly" : ""} ${pct}`;
  });
  return (
    <span className={`q-bars q-${size}`} role="img" aria-label={titles.join("; ")} title={short.join("\n")}>
      {providers.map((p, i) => {
        const q = quotas[i];
        const l = q && left(q, at);
        const cls = l ? `q-${level(l.pct)}${l.stale ? " q-stale" : ""}` : "q-absent";
        return (
          <span key={p} className={`q-bar ${cls}`}>
            {l?.pct != null && <i style={{ height: `${l.pct}%` }} />}
          </span>
        );
      })}
    </span>
  );
}

const STAT_CLASS = { none: "muted", low: "high", warn: "warn", ok: "ok" } as const;

function pctText(l: Left): string {
  return l.reset ? "reset" : l.pct === null ? "no reading yet" : `${Math.round(l.pct)}% left`;
}

function collectorWarnings(q: AccountQuota, collectors: Collector[], now: number): string[] {
  if (!q.collectorId) return [];
  const warnings: string[] = [];
  if (q.signedOut || (q.loginExpiresAt !== null && q.loginExpiresAt <= now)) {
    warnings.push("Sign in again");
  } else if (q.loginExpiresAt !== null && q.loginExpiresAt - now <= 3 * 86_400_000) {
    const days = Math.ceil((q.loginExpiresAt - now) / 86_400_000);
    warnings.push(days === 1 ? "Login ends within a day" : `Login ends within ${days} days`);
  }
  const since = q.collectedAt ?? q.collectorSince;
  if (since !== null && now - since >= 30 * 60_000) {
    warnings.push("No collector reading in 30 min");
  }
  if (collectors.find((c) => c.machineId === q.collectorId)?.connectivity !== "online") {
    warnings.push("Collector offline");
  }
  return warnings;
}

/** Every account the system has seen and what is left of each: where to switch a machine to.
 *  (Not signed in anywhere now: dashed.) An account with several pools shows a small ring and
 *  figure per pool; it reads as low only when every pool is. */
export function AccountStrip({
  quotas,
  collectors = [],
  boardNow,
  onOpenAccount,
}: {
  quotas: WallQuota[];
  collectors?: Collector[];
  boardNow: number;
  /** Open this account's value on the Metrics page. */
  onOpenAccount?: (provider: QuotaProvider, account: string) => void;
}) {
  if (quotas.length === 0) return null;
  const cards = byAccount(quotas);
  const isLow = (pools: WallQuota[]) => pools.every((q) => level(left(q, boardNow).pct) === "low");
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
          const warnings = collectorWarnings(q, collectors, boardNow);
          const idle = pools.every((p) => p.machineIds.length === 0);
          const l = left(q, boardNow);
          const resets = quotaResets(q, boardNow);
          const short = shortLeft(q, boardNow);
          return (
            <button
              type="button"
              key={`${q.provider}:${q.account}`}
              className={`ms-card acct-card${pooled ? " pooled" : ""}${idle ? " idle" : ""}${isLow(pools) ? " bad" : ""}`}
              title={[...pools.map((p) => quotaTitle(p, boardNow)), ...warnings, "Open in Metrics"].join("\n")}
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
                  <span className="acct-prov" data-provider={q.provider}>{PROVIDER_LABEL[q.provider] ?? q.provider}{monthly(q) && " · Monthly"}</span>
                </div>
                <div className="ms-stats">
                  {pooled ? (
                    pools.map((p, i) => {
                      const pl = left(p, boardNow);
                      const pr = quotaResets(p, boardNow);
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
                          <span>{short ? resets.replace("resets ", "") : resets}</span>
                        </>
                      )}
                      {short && (
                        <>
                          <span className="sepdot">·</span>
                          <span className={`ms-stat ${STAT_CLASS[level(short.pct)]}`}>
                            <b>{short.text.replace(" left", "")}</b>
                          </span>
                        </>
                      )}
                    </>
                  )}
                </div>
                {warnings.length > 0 && <span className="acct-warning">{warnings.join(" · ")}</span>}
              </div>
            </button>
          );
        })}
      </div>
    </section>
  );
}
