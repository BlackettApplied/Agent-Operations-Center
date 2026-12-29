/** What agents see of the fleet: threads and machines, read off the wall. No side effects. */
import type { DiskSpace, FleetMachine, FleetThread, SessionRow, WallSnapshot } from "@aoc/protocol";
import { cut } from "./text";

type Wall = Pick<WallSnapshot, "serverTime" | "machines" | "sessions">;

const TITLE_MAX = 80;
const clip = (text: string, max: number) => (text.length > max ? `${cut(text, 0, max - 1)}…` : text);

/** One line that names a thread: its title or first prompt, else where it works. */
export const titleOf = (s: SessionRow) =>
  clip((s.topic ?? "").replace(/\s+/g, " ").trim() || `${s.project} thread`, TITLE_MAX);
/** What the agent says it is on, as it types it. */
export const labelOf = (s: Pick<SessionRow, "label">) => s.label ? `${s.label.project}: ${s.label.task}` : null;
export const shortId = (sessionId: string) => sessionId.slice(0, 8);

const STATE: Partial<Record<SessionRow["state"], string>> = {
  working: "working", needs_you: "waiting", your_move: "waiting", idle: "idle",
};
/** A thread that stopped a while ago is still open, but listing every one buries the live ones. */
const LISTED_MS = 3 * 24 * 3600_000;

/** Threads a person or agent would talk to: not runs under a lead, not finished. */
export const leads = (wall: Pick<Wall, "sessions">) => wall.sessions.filter((s) => s.state !== "finished");

/** Whether AOC can put a message in this thread's inbox. `on`: machines that take messages. */
export const reachable = (s: SessionRow, on: ReadonlySet<string>) =>
  s.provider === "claude_code" && s.freshness === "live" && on.has(s.machineId);

export function threadOf(s: SessionRow, wall: Wall, on: ReadonlySet<string>, you?: string | null): FleetThread {
  return {
    id: shortId(s.sessionId),
    title: titleOf(s),
    machine: wall.machines.find((m) => m.machineId === s.machineId)?.name ?? "unknown",
    project: s.project,
    branch: s.branch,
    workspace: s.workspace ?? null,
    label: labelOf(s),
    state: s.freshness === "live" ? STATE[s.state] ?? "unknown" : "unknown",
    you: s.sessionId === you,
    reachable: reachable(s, on),
    last_message: s.lastMessage ? clip(s.lastMessage, 200) : null,
    last_message_age_s: s.lastMessageAt ? Math.max(0, Math.round((wall.serverTime - s.lastMessageAt) / 1000)) : null,
  };
}

const inWorkspace = (s: SessionRow, name: string) => s.workspace?.toLowerCase() === name.toLowerCase();

/** The caller's workspace first; every other one behind `all`. A caller with none sees them all. */
export function listThreads(wall: Wall, on: ReadonlySet<string>, you: SessionRow | null, all: boolean) {
  const recent = leads(wall).filter((s) =>
    s.state === "working" || wall.serverTime - (s.lastEventAt ?? s.stateSince) < LISTED_MS);
  const workspace = all ? null : you?.workspace ?? null;
  const shown = workspace === null ? recent
    : recent.filter((s) => inWorkspace(s, workspace) || s.sessionId === you?.sessionId);
  const order: Record<string, number> = { working: 0, waiting: 1, idle: 2, unknown: 3 };
  const threads = shown.map((s) => threadOf(s, wall, on, you?.sessionId))
    .sort((a, b) => order[a.state]! - order[b.state]! || (a.last_message_age_s ?? 1e9) - (b.last_message_age_s ?? 1e9));
  return { workspace, threads, hidden: recent.length - shown.length };
}

export function listMachines(wall: Wall, here: string, disks: (machineId: string) => DiskSpace[]): FleetMachine[] {
  return wall.machines.map((m) => {
    const live = m.connectivity === "online" ? m.metrics : null;
    return {
      name: m.name,
      os: m.os,
      online: m.connectivity === "online",
      here: m.machineId === here,
      cpu_pct: live?.cpuPct ?? null,
      mem_used_mb: live?.memUsedMb ?? null,
      mem_total_mb: live?.memTotalMb ?? null,
      gpu_name: live?.gpuName ?? null,
      disks: live ? disks(m.machineId) : [],
      working: leads(wall).filter((s) => s.machineId === m.machineId && s.state === "working" && s.freshness === "live")
        .map(titleOf),
    };
  });
}

/** The top-level row a session belongs to: itself, or the lead whose run it is. */
export function leadOf(wall: Pick<Wall, "sessions">, match: (s: SessionRow) => boolean): SessionRow | null {
  const holds = (s: SessionRow): boolean => match(s) || (s.agents ?? []).some(holds);
  return wall.sessions.find(holds) ?? null;
}

export type Found = { thread: SessionRow } | { matches: SessionRow[] };

/**
 * The thread an agent meant: short id, then full title or label, then part of one. `writer` is the
 * thread that last wrote to `from` under this name: it breaks a tie, and is still found under a
 * title it no longer has.
 */
export function findThread(
  wall: Pick<Wall, "sessions">, name: string, from: SessionRow | null, writer?: string | null,
): Found {
  const wanted = name.replace(/\s+/g, " ").trim().toLowerCase();
  const others = leads(wall).filter((s) => s.sessionId !== from?.sessionId);
  const title = (s: SessionRow) => titleOf(s).toLowerCase();
  const label = (s: SessionRow) => labelOf(s)?.toLowerCase() ?? "";
  const tries: ((s: SessionRow) => boolean)[] = [
    (s) => /^[0-9a-f-]{6,36}$/.test(wanted) && s.sessionId.startsWith(wanted),
    (s) => title(s) === wanted || (s.topic ?? "").trim().toLowerCase() === wanted
      || label(s) === wanted,
    (s) => s.sessionId === writer,
    (s) => wanted.length >= 3 && (title(s).includes(wanted) || label(s).includes(wanted)),
  ];
  for (const test of tries) {
    const hits = others.filter(test);
    // The same title in another workspace is not the one a teammate means.
    const home = from?.workspace;
    const near = home ? hits.filter((s) => inWorkspace(s, home)) : [];
    const known = hits.filter((s) => s.sessionId === writer);
    const pick = known.length > 0 ? known : near.length > 0 ? near : hits;
    if (pick.length === 1) return { thread: pick[0]! };
    if (pick.length > 1) return { matches: pick };
  }
  return { matches: [] };
}

/** How a reply should name this thread: its title, or its id when a shell or a namesake would trip on it. */
export function replyName(wall: Pick<Wall, "sessions">, s: SessionRow): string {
  const title = titleOf(s);
  const shared = leads(wall).filter((o) => titleOf(o).toLowerCase() === title.toLowerCase()).length > 1;
  return shared || /["`$\\!%…]/.test(title) ? shortId(s.sessionId) : title;
}
