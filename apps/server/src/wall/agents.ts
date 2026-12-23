import type { SessionRow } from "@aoc/protocol";

/** What nesting needs from a stored session. */
export interface Lineage {
  id: string;
  machineId: string;
  provider: string;
  providerSessionId: string;
  parentProvider: string | null;
  parentProviderSessionId: string | null;
  attended: boolean;
  state: string;
  endedAt: Date | null;
  createdAt: Date;
}

const isOver = (s: Lineage) => s.endedAt !== null || s.state === "finished";
const keyOf = (machine: string, provider: string, id: string) => `${machine}|${provider}|${id}`;
const parentKey = (s: Lineage) => s.parentProvider && s.parentProviderSessionId
  ? keyOf(s.machineId, s.parentProvider, s.parentProviderSessionId) : null;

/** Provider session ids of parents not among these rows (their time on the wall is over). */
export function missingParents(rows: readonly Lineage[]): string[] {
  const have = new Set(rows.map((s) => keyOf(s.machineId, s.provider, s.providerSessionId)));
  return [...new Set(rows.flatMap((s) => {
    const key = parentKey(s);
    return !s.attended && key && !have.has(key) ? [s.parentProviderSessionId!] : [];
  }))];
}

/**
 * Which row each agent-spawned run (`claude -p` or `codex exec` from an agent's shell) is listed
 * under: run id to parent id. A live parent holds its runs; a finished one only while it is itself
 * listed under a live lead. `gone` are parents no longer on the wall: their runs go to the next one
 * up. A session with someone at the keyboard always keeps its own row.
 */
export function nestAgents(rows: readonly Lineage[], gone: readonly Lineage[] = []): Map<string, string> {
  const all = [...rows, ...gone];
  const byKey = new Map(all.map((s) => [keyOf(s.machineId, s.provider, s.providerSessionId), s]));
  const parentOf = (s: Lineage) => {
    const key = s.attended ? null : parentKey(s);
    return key ? byKey.get(key) : undefined;
  };
  // Ids that point at each other have no lead between them.
  const inLoop = (s: Lineage) => {
    const seen = new Set<string>();
    for (let p = parentOf(s); p && !seen.has(p.id); p = parentOf(p)) {
      if (p.id === s.id) return true;
      seen.add(p.id);
    }
    return false;
  };
  const nests = (s: Lineage): boolean => {
    const parent = parentOf(s);
    return parent !== undefined && !inLoop(s) && (!isOver(parent) || nests(parent));
  };
  const visible = new Set(rows.map((s) => s.id));
  const out = new Map<string, string>();
  for (const row of rows) {
    if (!nests(row)) continue;
    let parent = parentOf(row);
    while (parent && !visible.has(parent.id)) parent = parentOf(parent);
    if (parent) out.set(row.id, parent.id);
  }
  return out;
}

/** When the work now under this row began: its longest-running working run, at any depth. */
export function workingSince(row: SessionRow): number | null {
  const times = (row.agents ?? []).flatMap((a) => {
    const below = workingSince(a);
    const own = a.state === "working" ? [a.turnStartedAt ?? a.stateSince] : [];
    return below === null ? own : [...own, below];
  });
  return times.length ? Math.min(...times) : null;
}

/**
 * Put each run into its parent's `agents` and return the rows left at the top. Runs still going
 * come first in the order they started, then the finished ones, latest first. A session whose turn
 * is over counts as working while one of its runs is, as it does for its own background jobs.
 */
export function buildTree(rows: SessionRow[], parents: Map<string, string>, started: Map<string, number>): SessionRow[] {
  const children = new Map<string, SessionRow[]>();
  for (const row of rows) {
    const parent = parents.get(row.sessionId);
    if (parent) children.set(parent, [...(children.get(parent) ?? []), row]);
  }
  const at = (r: SessionRow) => started.get(r.sessionId) ?? 0;
  const grow = (row: SessionRow): SessionRow => {
    const agents = children.get(row.sessionId)?.map(grow).sort((a, b) => {
      const over = Number(a.state === "finished") - Number(b.state === "finished");
      if (over !== 0) return over;
      const time = a.state === "finished" ? (b.endedAt ?? 0) - (a.endedAt ?? 0) : at(a) - at(b);
      return time || a.sessionId.localeCompare(b.sessionId);
    });
    if (!agents) return row;
    const next = { ...row, agents };
    const since = row.state === "idle" || row.state === "your_move" ? workingSince(next) : null;
    return since === null ? next : { ...next, state: "working", stateSince: since };
  };
  return rows.filter((r) => !parents.has(r.sessionId)).map(grow);
}
