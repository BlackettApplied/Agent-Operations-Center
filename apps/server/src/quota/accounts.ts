import type {
  AccountPlan, AccountQuota, AccountStatus, AccountSwitch, MachineAccount, ObserverRole, Provider,
  ProviderPlan, RecentSwitch, SwitchDeferred, TelemetrySnapshot,
} from "@aoc/protocol";
import { sql } from "drizzle-orm";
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
  account_warnings?: Partial<Record<Provider, { missing: string[]; expiring: string[] }>>;
};

export function warnings(status: AccountStatus | undefined, plan: AccountPlan | undefined, now: Date) {
  if (!status) return;
  const result: NonNullable<StoredSnapshot["account_warnings"]> = {};
  for (const { provider, automation } of status.providers) {
    if (automation !== "on") continue;
    const next = plan?.providers.find(p => p.provider === provider)?.ranked[0]?.account;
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
    const warning = automation === "on" ? snapshot?.account_warnings?.[provider] : undefined;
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
