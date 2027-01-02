import type {
  AccountPlan, AccountQuota, AccountStatus, AccountSwitch, MachineAccount, ObserverRole,
  ProviderPlan, RecentSwitch, SwitchDeferred, TelemetrySnapshot,
} from "@aoc/protocol";
import { sql } from "drizzle-orm";
import { SESSION_PROVIDERS } from "../providers";
import type { DbTx } from "../projection/engine";
import { FRESH_MS, MINUTE, isSwitchProvider, type Assessment, type Provider } from "./ranking";
import { currentPlan, hasFilled, type CurrentPlan } from "./planning";

const key = (s: unknown) => typeof s === "string" && /^[0-9a-f]{16}$/.test(s);
const date = (s: unknown) => typeof s === "string" && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,3})?Z$/.test(s)
  && Number.isFinite(Date.parse(s));

// Rebuild the allowlist before putting a snapshot into latest_snapshot.
export function cleanStatus(raw?: AccountStatus): AccountStatus | undefined {
  if (!raw || !Array.isArray(raw.providers) || raw.providers.length > SESSION_PROVIDERS.length ||
      !Array.isArray(raw.held) || raw.held.length > 64) return;
  const providers: AccountStatus["providers"] = [];
  for (const entry of raw.providers) {
    if (entry?.provider === "grok") continue;
    if (!entry || !isSwitchProvider(entry.provider) || providers.some(p => p.provider === entry.provider)) return;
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
    if (h?.provider === "grok") continue;
    if (!h || !isSwitchProvider(h.provider) || !key(h.account) ||
        typeof h.usable !== "boolean" || typeof h.in_use !== "boolean" ||
        (h.login_expires_at !== null && !date(h.login_expires_at))) return;
    const { provider, account, usable, in_use, login_expires_at } = h;
    held.push({ provider, account, usable, in_use, login_expires_at });
  }
  return { providers, held, ...(raw.paced === true && { paced: true }) };
}

/** A plan older than this means the planning loop has stopped. */
const PLAN_MS = 3 * MINUTE;

/** When a reading stops being true: at 5 minutes old, or when one of its limits resets. */
const ends = (r: Assessment) =>
  Math.min(r.observedAt + FRESH_MS, ...r.limits.flatMap(w => w.resets_at ? Date.parse(w.resets_at) : []));

/** This machine's part of the fleet's plan: where to be now, then its own fallbacks. */
export function accountPlan(
  machine: string, now: Date, role: ObserverRole, enabled: boolean,
  status?: AccountStatus, planOf: (provider: Provider) => CurrentPlan | undefined = currentPlan,
): AccountPlan | undefined {
  // An older observer can't hold to one planned move, so it gets none until it is updated.
  if (role !== "machine" || !enabled || !status?.paced) return;
  const providers: ProviderPlan[] = [];
  let expires = now.getTime() + FRESH_MS;
  for (const { provider, automation, last_switch } of status.providers) {
    if (!isSwitchProvider(provider) || automation !== "on") continue;
    const plan = planOf(provider);
    const live = status.held.find(h => h.provider === provider && h.in_use)?.account;
    const order = plan?.order.get(machine);
    if (!plan || !order || !live || now.getTime() - plan.at > PLAN_MS) continue;
    // It has switched since, so this part of the plan is over. The next one will know.
    const from = plan.from.get(machine);
    if (live !== from?.account || (last_switch?.at ?? null) !== from.switched) continue;
    // Something here has reset since. Wait for a reading of the new window instead of leaving.
    if (plan.ranking.some(r => r.account === live && ends(r) <= now.getTime() && r.observedAt + FRESH_MS > now.getTime())) continue;
    const fresh = plan.ranking.filter(r => ends(r) > now.getTime());
    const here = fresh.find(r => r.account === live);
    const ranked = order.flatMap(account => {
      const r = fresh.find(r => r.account === account && !r.out && !(account !== live && hasFilled(provider, account, now.getTime())));
      return r ? [{ account, blocked_models: r.blockedModels, observed_at: new Date(r.observedAt).toISOString() }] : [];
    });
    if (!ranked.length) continue;
    const current_out = !!here?.out;
    // Only the account the planner chose may draw a machine away from one with room.
    const stay = ranked.findIndex(r => r.account === live);
    if (ranked[0]!.account !== order[0] && stay > 0) ranked.unshift(...ranked.splice(stay, 1));
    // An instruction to leave ends with the readings behind it.
    if (current_out || here?.blockedModels.length || ranked[0]!.account !== live) {
      for (const r of fresh) if (r === here || r.account === ranked[0]!.account) expires = Math.min(expires, ends(r));
    }
    providers.push({ provider, current_out, ranked, paced: true, leave_at: plan.leaveAt(live, "week") });
  }
  if (providers.length) return {
    version: now.getTime(), expires_at: new Date(expires).toISOString(), providers,
  };
}

export type StoredSnapshot = TelemetrySnapshot & {
  last_account_switch_at?: Partial<Record<AccountSwitch["provider"], string>>;
  account_warnings?: Partial<Record<Provider, { missing: string[]; expiring: string[] }>>;
};

export function warnings(
  status: AccountStatus | undefined, now: Date, planOf: (provider: Provider) => CurrentPlan | undefined = currentPlan,
) {
  if (!status) return;
  const result: NonNullable<StoredSnapshot["account_warnings"]> = {};
  for (const { provider, automation } of status.providers) {
    if (!isSwitchProvider(provider) || automation !== "on") continue;
    // The planner skips accounts this machine can't sign in to, so name the one it would miss first.
    const next = planOf(provider)?.ranking.find(r => !r.out)?.account;
    const held = status.held.filter(h => h.provider === provider);
    const missing = next && !held.some(h => h.account === next && h.usable) ? [next] : [];
    const expiring = held.filter(h => h.login_expires_at &&
      Date.parse(h.login_expires_at) <= now.getTime() + 3 * 24 * 60 * MINUTE).map(h => h.account);
    result[provider] = { missing, expiring };
  }
  return result;
}

export async function recordSwitch(tx: DbTx, id: string, move: AccountSwitch) {
  await tx.execute(sql`
    INSERT INTO account_switches (machine_id, provider, at, from_account, to_account, reason)
    VALUES (${id}, ${move.provider}, ${move.at}, ${move.from}, ${move.to}, ${move.reason})
    ON CONFLICT DO NOTHING
  `);
}

type History = RecentSwitch & { machine: string; provider: Provider };

export async function recentSwitches(tx: DbTx) {
  return tx.execute<History>(sql`
    SELECT machine_id AS machine, provider, from_account AS "from", to_account AS "to",
      (extract(epoch FROM at) * 1000)::float8 AS at, reason
    FROM (SELECT *, row_number() OVER (PARTITION BY machine_id ORDER BY at DESC, provider) AS n
          FROM account_switches WHERE at >= now() - interval '30 days') recent
    WHERE n <= 5 ORDER BY at DESC, provider
  `);
}

const problems: Partial<Record<SwitchDeferred, string>> = {
  login_changed: "login changed", no_login: "login needed",
  verification: "could not verify login", unavailable: "account unavailable",
};

export function machineAccounts(
  id: string, snapshot: StoredSnapshot | null, quotas: AccountQuota[], history: History[],
): MachineAccount[] | undefined {
  const status = cleanStatus(snapshot?.account_status);
  if (!status?.providers.length) return;
  return status.providers.map(({ provider, automation, deferred }) => {
    const known = quotas.filter(q => q.provider === provider);
    const account = status.held.find(h => h.provider === provider && h.in_use)?.account
      ?? known.find(q => q.machineIds.includes(id))?.account ?? null;
    const warning = automation === "on" && isSwitchProvider(provider) ? snapshot?.account_warnings?.[provider] : undefined;
    return {
      provider, account, automation, label: known.find(q => q.account === account)?.label ?? null,
      waiting: automation === "on" && deferred ? problems[deferred] ?? null : null,
      missing: warning?.missing ?? [], expiring: warning?.expiring ?? [],
      switches: history.filter(h => h.machine === id && h.provider === provider)
        .map(({ from, to, at, reason }) => ({ from, to, at, reason })),
    };
  });
}

export function switchLine(id: string, move?: AccountSwitch | null, last?: string) {
  if (!move || (last && Date.parse(last) >= Date.parse(move.at))) return;
  return `[accounts] ${move.at} ${id.slice(0, 8)} ${move.provider} ${move.from?.slice(0, 6) ?? "-"} -> ${move.to.slice(0, 6)} (${move.reason})`;
}
