import type { AccountQuota, Machine, Provider } from "@aoc/protocol";
import { createContext, useContext } from "react";
import { fmtAge, PROVIDER_LABEL } from "../lib/format";

/** A reading older than this is shown dimmed: the account may have been used since. */
const STALE_MS = 6 * 3600_000;

/** Quotas on the wall, for rows to find their own account's. */
export const QuotaContext = createContext<{ quotas: AccountQuota[]; now: number }>({ quotas: [], now: 0 });

/** The account signed in on `machineId` for `provider`, if it reports one. */
export function useQuotaFor(provider: Provider, machineId: string | undefined): AccountQuota | undefined {
  const { quotas } = useContext(QuotaContext);
  if (!machineId) return undefined;
  return quotas.find((q) => q.provider === provider && q.machineIds.includes(machineId));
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

function fmtResets(at: number | null, now: number): string | null {
  if (at === null) return null;
  const d = new Date(at);
  const days = (at - now) / 86_400_000;
  if (days < 1) return `resets ${d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}`;
  return `resets ${d.toLocaleDateString([], { weekday: "short" })} ${d.toLocaleTimeString([], { hour: "numeric" })}`;
}

export function quotaTitle(q: AccountQuota, now: number): string {
  const l = left(q, now);
  const who = q.label ?? `${PROVIDER_LABEL[q.provider]} account`;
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
export function QuotaRing({ quota, now, size = "sm" }: { quota: AccountQuota; now: number; size?: "sm" | "lg" }) {
  const l = left(quota, now);
  const r = 7;
  const c = 2 * Math.PI * r;
  return (
    <svg
      className={`q-ring q-${level(l.pct)}${l.stale ? " q-stale" : ""} q-${size}`}
      viewBox="0 0 18 18"
      role="img"
      aria-label={quotaTitle(quota, now)}
    >
      <title>{quotaTitle(quota, now)}</title>
      <circle className="q-track" cx="9" cy="9" r={r} />
      <circle
        className="q-fill"
        cx="9"
        cy="9"
        r={r}
        strokeDasharray={`${(c * (l.pct ?? 0)) / 100} ${c}`}
        transform="rotate(-90 9 9)"
      />
    </svg>
  );
}

/** The meter on a session row: its machine's account for that agent. */
export function RowQuota({ provider, machineId }: { provider: Provider; machineId: string | undefined }) {
  const q = useQuotaFor(provider, machineId);
  const { now } = useContext(QuotaContext);
  return q ? <QuotaRing quota={q} now={now} /> : null;
}

/** Every account the system has seen: what is left of each, and where it is signed in. */
export function AccountStrip({
  quotas,
  machines,
  boardNow,
}: {
  quotas: AccountQuota[];
  machines: Machine[];
  boardNow: number;
}) {
  if (quotas.length === 0) return null;
  const name = new Map(machines.map((m) => [m.machineId, m.name]));
  const lowCount = quotas.filter((q) => level(left(q, boardNow).pct) === "low").length;
  return (
    <section className="machine-strip account-strip" aria-label="Agent accounts">
      <div className="ms-head">
        <span className="ms-title">
          <span>Accounts</span>
          <span className="ms-count">
            {`${quotas.length}`}
            {lowCount > 0 && <b className="ms-count-off">{` · ${lowCount} low`}</b>}
          </span>
        </span>
      </div>
      <div className="ms-list">
        {quotas.map((q) => {
          const l = left(q, boardNow);
          const where = q.machineIds.map((id) => name.get(id)).filter(Boolean);
          const resets = fmtResets(q.resetsAt, boardNow);
          return (
            <div
              key={`${q.provider}:${q.account}`}
              className={`ms-card acct-card${where.length === 0 ? " idle" : ""}${level(l.pct) === "low" ? " bad" : ""}`}
              title={quotaTitle(q, boardNow)}
            >
              <QuotaRing quota={q} now={boardNow} size="lg" />
              <div className="ms-open">
                <div className="ms-top">
                  <span className="ms-name">{q.label ?? q.account}</span>
                  <span className="acct-prov">{PROVIDER_LABEL[q.provider]}</span>
                </div>
                <div className="ms-stats">
                  <span className={`ms-stat ${({ none: "muted", low: "high", warn: "warn", ok: "ok" } as const)[level(l.pct)]}`}>
                    <b>{l.reset ? "reset" : l.pct === null ? "no reading yet" : `${Math.round(l.pct)}% left`}</b>
                  </span>
                  {resets && l.pct !== null && (
                    <>
                      <span className="sepdot">·</span>
                      <span>{resets}</span>
                    </>
                  )}
                  <span className="sepdot">·</span>
                  <span className={where.length === 0 ? "ms-stat muted" : undefined}>
                    {where.length > 0 ? where.join(", ") : "not signed in"}
                  </span>
                </div>
              </div>
            </div>
          );
        })}
      </div>
    </section>
  );
}
