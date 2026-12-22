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
  if (!raw || !Array.isArray(raw.providers) || raw.providers.length > PROVIDERS.length ||
      !Array.isArray(raw.held) || raw.held.length > 64) return;
  const providers: AccountStatus["providers"] = [];
  for (const entry of raw.providers) {
    if (!entry || !PROVIDERS.includes(entry.provider) || providers.some(p => p.provider === entry.provider)) return;
    const { provider, automation, deferred, last_switch: move } = entry;
    if (!["off", "on", "paused_by_hand"].includes(automation)) return;
    if (deferred !== null && !["busy", "login_changed", "no_login", "dwell", "hourly_cap",
      "delay", "verification", "unavailable", "no_plan"].includes(deferred)) return;
    let last_switch = null;
    if (move !== null) {
      if (!move || move.provider !== provider || !key(move.to) || (move.from !== null && !key(move.from)) ||
          !date(move.at) || !["manual", "fleet", "limit"].includes(move.reason)) return;
      const { from, to, at, reason } = move;
      last_switch = { provider, from, to, at, reason };
    }
    providers.push({ provider, automation, last_switch, deferred });
  }
  const held: AccountStatus["held"] = [];
  for (const h of raw.held) {
    if (!h || !PROVIDERS.includes(h.provider) || !key(h.account) ||
        typeof h.usable !== "boolean" || typeof h.in_use !== "boolean" ||
        (h.login_expires_at !== null && !date(h.login_expires_at))) return;
    const { provider, account, usable, in_use, login_expires_at } = h;
    held.push({ provider, account, usable, in_use, login_expires_at });
  }
  return { providers, held };
}

export async function accountPlan(
  tx: Pick<DbTx, "select" | "transaction">, now: Date, role: ObserverRole, enabled: boolean,
  status?: AccountStatus, rank?: typeof currentRanking,
): Promise<AccountPlan | undefined> {
  if (role !== "machine" || !enabled || !status) return;
  const providers: ProviderPlan[] = [];
  for (const { provider, automation } of status.providers) {
    if (automation !== "on") continue;
    // Keep each query in its own savepoint so a failure cannot abort the other plan.
    let result;
    try {
      result = rank ? await rank(tx, provider, now) : await tx.transaction(sp => currentRanking(sp, provider, now));
    } catch {
      console.error(`[accounts] ${provider} ranking unavailable`);
      continue;
    }
    const { from, choice, ranking } = result;
    const live = status.held.find(h => h.provider === provider && h.in_use);
    const current_out = ranking.some(r => r.account === live?.account && !!r.out);
    const previous = ranking.find(r => r.account === from);
    const room = ranking.filter(r => !r.out);
    const first = room.find(r => r.account === from) ?? room.find(r => r.account === choice);
    if (!room.length || (!first && !current_out)) continue;

    // Keep rejected returns behind every eligible fallback, and only for a machine that's out.
    const priority = (r: typeof room[number]) => {
      if (r === first) return 0;
      if (previous && r.resetsAt < previous.resetsAt && !r.reset && !r.twiceLow) return 2;
      return 1;
    };
    const ranked = room.filter(r => current_out || r.account === live?.account || priority(r) < 2)
      .sort((a, b) => priority(a) - priority(b)).map(r => ({
        account: r.account, blocked_models: r.blockedModels, observed_at: new Date(r.observedAt).toISOString(),
      }));
    providers.push({ provider, current_out, ranked });
  }
  if (providers.length) return {
    version: now.getTime(), expires_at: new Date(now.getTime() + FRESH_MS).toISOString(), providers,
  };
}

export type StoredSnapshot = TelemetrySnapshot & {
  last_account_switch_at?: Partial<Record<AccountSwitch["provider"], string>>;
  account_warnings?: { missing: string[]; expiring: string[] };
};

export function warnings(status: AccountStatus | undefined, plan: AccountPlan | undefined, now: Date) {
  if (!status) return;
  const on = new Set(status.providers.filter(p => p.automation === "on").map(p => p.provider));
  const missing = (plan?.providers ?? []).filter(p => on.has(p.provider) &&
    !status.held.some(h => h.provider === p.provider && h.account === p.ranked[0].account && h.usable))
    .map(p => p.ranked[0].account);
  const expiring = status.held.filter(h => on.has(h.provider) && h.login_expires_at &&
    Date.parse(h.login_expires_at) <= now.getTime() + 3 * 24 * 60 * MINUTE).map(h => h.account);
  return { missing, expiring };
}

export function switchLine(id: string, move?: AccountSwitch | null, last?: string) {
  if (!move || (last && Date.parse(last) >= Date.parse(move.at))) return;
  return `[accounts] ${move.at} ${id.slice(0, 8)} ${move.provider} ${move.from?.slice(0, 6) ?? "-"} -> ${move.to.slice(0, 6)} (${move.reason})`;
}
