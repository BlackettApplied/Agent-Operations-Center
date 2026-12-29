import { useEffect, useState } from "react";

/** The wall's sections. Each header row shows or hides its rows. */
export const TIERS = [
  "quota",
  "missing",
  "needsYou",
  "yourMove",
  "working",
  "idle",
  "finished",
  "lastKnown",
  "unobserved",
  "messages",
] as const;

export type Tier = (typeof TIERS)[number];

/** Sections whose rows are alerts. */
export const ALERT_TIERS = ["quota", "missing", "needsYou"] as const satisfies readonly Tier[];

export type AlertTier = (typeof ALERT_TIERS)[number];

/** Ids of the alerts in each alert section, each unique to one occurrence. */
export type AlertIds = Record<AlertTier, readonly string[]>;

export interface TierCollapse {
  collapsed: Record<Tier, boolean>;
  /** What each alert section held when the owner collapsed it. */
  seen: AlertIds;
}

const COLLAPSED_KEY = "aoc.wall.collapsed";
const SEEN_KEY = "aoc.wall.collapsedAlerts";

function isAlertTier(tier: Tier): tier is AlertTier {
  return (ALERT_TIERS as readonly Tier[]).includes(tier);
}

function parse(raw: string | null): Record<string, unknown> {
  try {
    const value: unknown = raw ? JSON.parse(raw) : null;
    return value && typeof value === "object" ? (value as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

/** What storage holds, whatever an older version (or anything else) left there. */
export function parseCollapse(collapsedRaw: string | null, seenRaw: string | null): TierCollapse {
  const storedCollapsed = parse(collapsedRaw);
  const storedSeen = parse(seenRaw);
  // Idle and Messages start collapsed: the header keeps the count, and a click brings the rows back.
  const collapsed = Object.fromEntries(
    TIERS.map((t) => {
      const v = storedCollapsed[t];
      return [t, typeof v === "boolean" ? v : t === "idle" || t === "messages"];
    }),
  ) as Record<Tier, boolean>;
  const seen = Object.fromEntries(
    ALERT_TIERS.map((t) => {
      const v = storedSeen[t];
      return [t, Array.isArray(v) ? v.filter((id) => typeof id === "string") : []];
    }),
  ) as unknown as AlertIds;
  return { collapsed, seen };
}

/**
 * Whether a section is collapsed now. Collapsing an alert section puts away the alerts it held,
 * not whatever comes up next: once all of those are gone, a new one shows in full.
 */
export function isCollapsed(state: TierCollapse, tier: Tier, alerts: AlertIds): boolean {
  if (!state.collapsed[tier]) return false;
  if (!isAlertTier(tier) || alerts[tier].length === 0) return true;
  return alerts[tier].some((id) => state.seen[tier].includes(id));
}

export function toggleCollapse(state: TierCollapse, tier: Tier, alerts: AlertIds): TierCollapse {
  const closing = !isCollapsed(state, tier, alerts);
  return {
    collapsed: { ...state.collapsed, [tier]: closing },
    seen: isAlertTier(tier) ? { ...state.seen, [tier]: closing ? alerts[tier] : [] } : state.seen,
  };
}

function read(): TierCollapse {
  try {
    return parseCollapse(
      window.localStorage.getItem(COLLAPSED_KEY),
      window.localStorage.getItem(SEEN_KEY),
    );
  } catch {
    // Blocked storage: fall back to the defaults.
    return parseCollapse(null, null);
  }
}

function write(state: TierCollapse): void {
  try {
    window.localStorage.setItem(COLLAPSED_KEY, JSON.stringify(state.collapsed));
    window.localStorage.setItem(SEEN_KEY, JSON.stringify(state.seen));
  } catch {
    // Ignore storage errors (private browsing, etc.)
  }
}

/** Which sections are collapsed, remembered in this browser. */
export function useCollapsedTiers(alerts: AlertIds) {
  const [state, setState] = useState(read);
  useEffect(() => write(state), [state]);
  return {
    collapsed: Object.fromEntries(
      TIERS.map((t) => [t, isCollapsed(state, t, alerts)]),
    ) as Record<Tier, boolean>,
    /** Came up since its section was collapsed. */
    isNew: (tier: AlertTier, id: string) => !state.seen[tier].includes(id),
    toggle: (tier: Tier) => setState((s) => toggleCollapse(s, tier, alerts)),
  };
}
