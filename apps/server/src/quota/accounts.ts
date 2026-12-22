import type {
  AccountPlan, AccountStatus, AccountSwitch, ObserverRole, ProviderPlan, TelemetrySnapshot,
} from "@aoc/protocol";
import type { DbTx } from "../projection/engine";
import { FRESH_MS, MINUTE, PROVIDERS } from "./ranking";
import { currentRanking } from "./simulation";

const key = (s: unknown) => typeof s === "string" && /^[0-9a-f]{16}$/.test(s);
const date = (s: unknown) => typeof s === "string" && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,3})?Z$/.test(s)
  && Number.isFinite(Date.parse(s));

// Rebuild the allowlist before putting a snapshot into latest_snapshot.
export function cleanStatus(raw?: AccountStatus): AccountStatus | undefined {
  if (!raw || !["off", "on", "paused_by_hand"].includes(raw.automation) ||
      !Array.isArray(raw.held) || raw.held.length > 64) return;
  const { automation, deferred, last_switch: move } = raw;
  if (deferred !== null && !["busy", "login_changed", "no_login", "dwell", "hourly_cap",
    "delay", "verification", "unavailable", "no_plan"].includes(deferred)) return;
  const held: AccountStatus["held"] = [];
  for (const h of raw.held) {
    if (!h || !PROVIDERS.includes(h.provider) || !key(h.account) ||
        typeof h.usable !== "boolean" || typeof h.in_use !== "boolean" ||
        (h.login_expires_at !== null && !date(h.login_expires_at))) return;
    const { provider, account, usable, in_use, login_expires_at } = h;
    held.push({ provider, account, usable, in_use, login_expires_at });
  }
  let last_switch = null;
  if (move !== null) {
    if (!move || !PROVIDERS.includes(move.provider) || !key(move.to) ||
        (move.from !== null && !key(move.from)) || !date(move.at) ||
        !["manual", "fleet", "limit"].includes(move.reason)) return;
    const { provider, from, to, at, reason } = move;
    last_switch = { provider, from, to, at, reason };
  }
  return { automation, held, last_switch, deferred };
}

export async function accountPlan(
  tx: Pick<DbTx, "select">, now: Date, role: ObserverRole, enabled: boolean,
  status?: AccountStatus, rank = currentRanking,
): Promise<AccountPlan | undefined> {
  if (role !== "machine" || !enabled || status?.automation !== "on") return;
  const providers: ProviderPlan[] = [];
  for (const provider of PROVIDERS) {
    const { from, choice, ranking } = await rank(tx, provider, now);
    const live = status.held.find(h => h.provider === provider && h.in_use);
    const current_out = ranking.some(r => r.account === live?.account && !!r.out);
    const ranked = ranking.filter(r => !r.out).map(r => ({
      account: r.account, blocked_models: r.blockedModels, observed_at: new Date(r.observedAt).toISOString(),
    }));
    if (!ranked.length) continue;
    // Keep the simulation's committed choice first while it still has room.
    const first = ranked.findIndex(r => r.account === (from ?? choice));
    if (first > 0) ranked.unshift(...ranked.splice(first, 1));
    providers.push({ provider, current_out, ranked });
  }
  if (providers.length) return {
    version: now.getTime(), expires_at: new Date(now.getTime() + FRESH_MS).toISOString(), providers,
  };
}

export type StoredSnapshot = TelemetrySnapshot & {
  last_account_switch_at?: string;
  account_warnings?: { missing: string[]; expiring: string[] };
};

export function warnings(status: AccountStatus | undefined, plan: AccountPlan | undefined, now: Date) {
  if (!status) return;
  const missing = (plan?.providers ?? []).map(p => p.ranked[0].account)
    .filter(id => !status.held.some(h => h.account === id && h.usable));
  const expiring = status.held.filter(h => h.login_expires_at &&
    Date.parse(h.login_expires_at) <= now.getTime() + 3 * 24 * 60 * MINUTE).map(h => h.account);
  return { missing, expiring };
}

export function switchLine(id: string, move?: AccountSwitch | null, last?: string) {
  if (!move || (last && Date.parse(last) >= Date.parse(move.at))) return;
  return `[accounts] ${move.at} ${id.slice(0, 8)} ${move.provider} ${move.from?.slice(0, 6) ?? "-"} -> ${move.to.slice(0, 6)} (${move.reason})`;
}
