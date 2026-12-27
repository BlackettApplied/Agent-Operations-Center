/**
 * Which account each machine should use, one provider at a time. Pure: the server's planning loop
 * and any replay of past usage run the same rules. Usage is in API-equivalent dollars, the only
 * unit that compares accounts of different sizes. Times are epoch ms and rates are per hour.
 */
import { MINUTE } from "./ranking";

const HOUR = 60 * MINUTE;
/** Machines leave one at a time. Start this long before empty for each machine still there. */
const LEAD = 10 * MINUTE;
/** Between two moves: long enough for a new reading of both accounts. */
const GAP = 4 * MINUTE;
/** An account should last this long for each machine on it, so a small one takes only a few. */
const STAY = HOUR;
/** No optional move sooner than this after a machine's last switch. */
const DWELL = HOUR;
/** Machines refuse more automatic switches than this in an hour. */
const CAP = 2;
/** A move that has not happened by now failed. Try another account for an hour. */
export const LANDING = 10 * MINUTE;
/** Resets closer together than this are no reason to move. */
const SOONER = 12 * HOUR;

export interface Window {
  /** Dollars left before machines should leave. */
  left: number;
  resetsAt: number | null;
}

export interface PlanAccount {
  account: string;
  /** When its week resets. Infinity before first use. */
  resetsAt: number;
  windows: Window[];
  out: boolean;
  /** Two fresh readings with plenty of room in every window. */
  low: boolean;
  blockedModels: string[];
  /** Use that no machine here accounts for, such as a laptop that isn't on the dashboard. */
  outside: number;
}

export interface PlanMachine {
  id: string;
  account: string;
  /** It follows this planner. Other machines only add to their account's load. */
  auto: boolean;
  /** Accounts with a working login here. */
  usable: string[];
  rate: number;
  models: string[];
  /** When its last switch was reported, and the accounts it left in the past few hours. */
  since: number;
  left: string[];
  /** Automatic switches in the past hour. */
  switches: number;
  /** Accounts it was asked to move to in the past hour and could not. */
  failed: string[];
  /** A move it was asked for and has not made yet. */
  asked?: { account: string; reason: Reason };
}

export type Reason = "limit" | "model" | "early" | "sooner";
export interface Move { machine: string; from: string; to: string; reason: Reason }

export interface Plan {
  moves: Move[];
  /** Machines whose earlier move still makes sense and is still on its way. */
  pending: Set<string>;
  /** Per machine: where it should be, then its fallbacks. */
  order: Map<string, string[]>;
  /** Hours each account lasts with the machines it now has. */
  lasts: Map<string, number>;
}

export function planMoves(
  now: number, accounts: readonly PlanAccount[], machines: readonly PlanMachine[], lastMove = 0,
): Plan {
  const known = new Map(accounts.map((a) => [a.account, a]));
  const at = new Map(machines.map((m) => [m.id, m.account]));
  const on = (account: string) => machines.filter((m) => at.get(m.id) === account);
  const load = (account: string, except?: PlanMachine) =>
    on(account).reduce((sum, m) => sum + (m === except ? 0 : m.rate), known.get(account)?.outside ?? 0);
  /** Hours until machines must leave, or Infinity if every window resets first. */
  const lasts = (a: PlanAccount, rate: number) => a.out ? 0 : Math.min(...a.windows.map((w) => {
    const hours = rate > 0 ? w.left / rate : Infinity;
    return w.resetsAt !== null && now + hours * HOUR >= w.resetsAt ? Infinity : hours;
  }));
  const lead = (count: number) => count * LEAD / HOUR;
  /** Hours an account should last to be worth moving to. */
  const need = (count: number) => Math.max(2, count) * STAY / HOUR;
  const blocked = (a: PlanAccount, m: PlanMachine) =>
    a.blockedModels.some((b) => m.models.some((name) => name.includes(b)));
  const soonest = (a: PlanAccount, b: PlanAccount) =>
    (a.resetsAt === b.resetsAt ? 0 : a.resetsAt - b.resetsAt) || a.account.localeCompare(b.account);
  const sooner = (a: PlanAccount, here: PlanAccount) => a.low && a.resetsAt < here.resetsAt - SOONER;

  /**
   * An unfinished move stands only while its reason does and its account can still take the machine.
   * Half the usual room is enough here, or a busier minute would take back a move only to ask again.
   * With less, it stands only if there is nowhere better.
   */
  function stands(m: PlanMachine): boolean {
    const here = known.get(m.account);
    const to = m.asked && known.get(m.asked.account);
    if (!here || !to || !m.auto || m.switches >= CAP || to.out || blocked(to, m) || !m.usable.includes(to.account)) return false;
    const { reason } = m.asked!;
    const next = lasts(to, load(to.account) + m.rate);
    const room = next >= need(on(to.account).length + 1) / 2;
    const best = () => place(m, [here.account])?.account === to;
    if (here.out || (reason === "model" && blocked(here, m))) return room || best();
    if (reason === "sooner") return room && sooner(to, here);
    const hours = lasts(here, load(here.account));
    return reason === "early" && hours < 2 * lead(on(here.account).length) && (room || (next >= 1.5 * hours && best()));
  }
  // A machine counts against its new account at once, before any reading can show it.
  const pending = new Set<string>();
  for (const m of [...machines].sort((a, b) => b.rate - a.rate || a.id.localeCompare(b.id))) {
    if (!stands(m)) continue;
    pending.add(m.id);
    at.set(m.id, m.asked!.account);
  }

  /**
   * The soonest-resetting account that can carry this machine, or else the one that lasts longest.
   * One it left with little room is a last resort, so machines don't bounce between nearly empty accounts.
   */
  function place(m: PlanMachine, skip: readonly string[]) {
    const options = accounts.filter((a) => !a.out && !skip.includes(a.account) && !m.failed.includes(a.account) &&
      m.usable.includes(a.account) && !blocked(a, m)).sort(soonest).map((a) => {
      const hours = lasts(a, load(a.account, m) + m.rate);
      const count = on(a.account).filter((o) => o !== m).length + 1;
      const spent = m.left.includes(a.account) && !a.low;
      return { account: a, hours, spent, fits: !spent && hours >= need(count) };
    });
    const rank = (o: typeof options[number]) => o.spent ? o.hours / 1e6 : o.hours;
    return options.find((o) => o.fits) ??
      options.reduce<typeof options[number] | undefined>((best, o) => best && rank(best) >= rank(o) ? best : o, undefined);
  }

  const moves: Move[] = [];
  function move(m: PlanMachine, to: string, reason: Move["reason"]) {
    moves.push({ machine: m.id, from: m.account, to, reason });
    at.set(m.id, to);
  }
  const heaviest = (list: readonly PlanMachine[]) =>
    list.filter((m) => m.auto).sort((a, b) => b.rate - a.rate || a.id.localeCompare(b.id));
  /** One at its cap stays put and keeps counting where it is. One already on its way is left alone. */
  const movable = (list: readonly PlanMachine[]) =>
    heaviest(list).filter((m) => m.switches < CAP && at.get(m.id) === m.account);

  // No choice: spread the machines over what is left, all at once.
  for (const a of accounts) {
    for (const m of movable(on(a.account))) {
      if (!a.out && !blocked(a, m)) continue;
      const next = place(m, [a.account]);
      if (next) move(m, next.account.account, a.out ? "limit" : "model");
    }
  }

  // Running low: the heaviest go first, and the lightest stay to use up the rest.
  const spaced = () => !pending.size && !moves.length && now - lastMove >= GAP;
  for (const a of [...accounts].sort(soonest)) {
    if (a.out) continue;
    for (const m of movable(on(a.account))) {
      const count = on(a.account).length;
      const hours = lasts(a, load(a.account));
      const urgent = hours < LEAD / HOUR;
      if (hours >= lead(count) || (!urgent && !spaced())) break;
      const next = place(m, [a.account]);
      if (!next || (!next.fits && (next.spent || next.hours < 2 * hours))) continue;
      move(m, next.account.account, "early");
    }
  }

  // Use the week that resets soonest, but never go back to an account this machine just left.
  if (spaced()) {
    for (const m of movable(machines)) {
      if (now - m.since < DWELL) continue;
      const here = known.get(at.get(m.id)!);
      if (!here) continue;
      const next = place(m, m.left);
      if (!next?.fits || !sooner(next.account, here)) continue;
      // Twice as long as a new account needs, so a busier hour doesn't send it straight back.
      if (next.hours < 2 * need(on(next.account.account).length + 1)) continue;
      move(m, next.account.account, "sooner");
      break;
    }
  }

  const order = new Map<string, string[]>();
  const settled = new Map(at);
  for (const a of new Set(at.values())) {
    // Pretend this account just ran out, so its machines have different places to go.
    for (const m of heaviest(machines.filter((x) => settled.get(x.id) === a))) {
      const next = place(m, [a])?.account.account;
      if (next) at.set(m.id, next);
      // One that failed goes last. It beats being stuck, and the machine spaces out its own retries.
      const last = (x: PlanAccount) => Number(m.failed.includes(x.account));
      const rest = accounts.filter((x) => !x.out && x.account !== a && x.account !== next)
        .sort((x, y) => last(x) - last(y) || soonest(x, y));
      order.set(m.id, [a, ...(next ? [next] : []), ...rest.map((x) => x.account)]);
    }
    for (const [id, account] of settled) at.set(id, account);
  }
  return { moves, pending, order, lasts: new Map(accounts.map((a) => [a.account, lasts(a, load(a.account))])) };
}
