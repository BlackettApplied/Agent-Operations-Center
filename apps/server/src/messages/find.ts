/** `aoc task` and `aoc find`: what a thread is on, and where something was worked on. */
import type { FleetFindResponse, FleetFound, FleetTaskResponse, SessionRef, SessionRow, WallSnapshot } from "@aoc/protocol";
import { and, desc, eq, gt, inArray, isNotNull, sql, type SQL } from "drizzle-orm";
import { agentSessions, machines, telemetryEvents } from "../db/schema";
import type { DbTx } from "../projection/engine";
import { workspaceNamesOf, workspaceOf } from "../workspaces";
import { labelOf, shortId, threadOf } from "./fleet";
import { cut } from "./text";

const DAY = 24 * 3600_000;
/** A project nobody touched for this long is no longer offered. */
const IN_USE_MS = 30 * DAY;
const PROJECTS_MAX = 30;
const FOUND_MAX = 10;
/** What was said is searched this far back. Names, labels and the last words always are. */
const HISTORY_DAYS = 90;
const EXCERPT_MAX = 180;

const oneLine = (text: string) => text.replace(/\s+/g, " ").trim();
const same = (a: string | null, b: string | null) => a?.toLowerCase() === b?.toLowerCase();

/** Label the caller's own session: a run under a lead never relabels its lead. */
export async function setTask(
  tx: Pick<DbTx, "select" | "update">, machineId: string, ref: SessionRef, wanted: { project: string; task: string } | null, now = new Date(),
): Promise<FleetTaskResponse | null> {
  const [me] = await tx.select().from(agentSessions).where(and(
    eq(agentSessions.machineId, machineId), eq(agentSessions.provider, ref.provider), eq(agentSessions.providerSessionId, ref.id),
  )).limit(1);
  if (!me) return null;
  const names = await workspaceNamesOf(tx);
  const workspace = workspaceOf(names, me.project, me.org);
  const rows = await tx.select({
    id: agentSessions.id, project: agentSessions.labelProject, folder: agentSessions.project, org: agentSessions.org,
  }).from(agentSessions).where(and(
    isNotNull(agentSessions.labelProject), gt(agentSessions.lastEventAt, new Date(now.getTime() - IN_USE_MS)),
  )).orderBy(desc(agentSessions.lastEventAt));
  const projects: string[] = [];
  for (const r of rows) {
    if (r.id === me.id || !r.project || !same(workspace, workspaceOf(names, r.folder, r.org))) continue;
    if (!projects.some((p) => same(p, r.project))) projects.push(r.project);
  }
  // Two spellings of one name would be two projects on the wall.
  const known = wanted && projects.find((p) => same(p, wanted.project));
  const label = wanted ? { project: known ?? wanted.project, task: wanted.task }
    : me.labelProject && me.labelTask ? { project: me.labelProject, task: me.labelTask } : null;
  if (wanted) {
    await tx.update(agentSessions).set({ labelProject: label!.project, labelTask: label!.task }).where(eq(agentSessions.id, me.id));
  }
  return {
    label: label && `${label.project}: ${label.task}`, workspace, new_project: wanted !== null && !known && !same(me.labelProject, wanted.project),
    projects: projects.filter((p) => !label || !same(p, label.project)).slice(0, PROJECTS_MAX),
  };
}

/** The part of a text around the first word that matched. */
export function excerpt(text: string, words: readonly string[]): string {
  const line = oneLine(text), lower = line.toLowerCase();
  if (line.length <= EXCERPT_MAX) return line;
  const at = Math.min(...words.map((w) => lower.indexOf(w)).filter((i) => i >= 0), line.length);
  const start = Math.max(0, Math.min(at - 60, line.length - EXCERPT_MAX));
  const part = cut(line, start, start + EXCERPT_MAX).trim();
  return `${start > 0 ? "…" : ""}${part}${start + EXCERPT_MAX < line.length ? "…" : ""}`;
}

export const wordsOf = (text: string) => [...new Set(oneLine(text).toLowerCase().split(" "))].filter(Boolean).slice(0, 8);

/** Threads where every word was used, best first: named so, then said together, then most recent. */
export async function findWork(
  tx: Pick<DbTx, "select" | "execute">, words: string[], wall: WallSnapshot, on: ReadonlySet<string>, you?: string,
): Promise<FleetFindResponse> {
  const likes = words.map((w) => `%${w.replace(/[\\%_]/g, "\\$&")}%`);
  const each = (join: " and " | " or ", test: (like: string, i: number) => SQL) => sql`(${sql.join(likes.map(test), sql.raw(join))})`;
  const payload = sql`${telemetryEvents.envelope}->'payload'`;
  const said = sql`lower(concat_ws(' ', ${payload}->>'title', ${payload}->>'prompt', ${payload}->>'last_message'))`;
  const together = each(" and ", (l) => sql`${said} like ${l}`);
  const name = sql`lower(concat_ws(' ', ${agentSessions.title}, ${agentSessions.labelProject} || ': ' || ${agentSessions.labelTask}, ${agentSessions.project}, ${agentSessions.branch}))`;
  const text = sql`lower(concat_ws(' ', ${agentSessions.firstPrompt}, ${agentSessions.lastPrompt}, ${agentSessions.lastMessage}))`;
  const word = (i: number) => sql.raw(`word${i}`);
  const top = await tx.execute<{ id: string; total: number; at: string | null; title: string | null; prompt: string | null; said: string | null }>(sql`
    with spoken as (
      select ${telemetryEvents.machineId} as machine_id, ${telemetryEvents.envelope}->'session'->>'provider' as provider,
        ${telemetryEvents.envelope}->'session'->>'id' as session, count(*) filter (where ${together}) as hits,
        ${sql.join(likes.map((l, i) => sql`bool_or(${said} like ${l}) as ${word(i)}`), sql`, `)},
        (array_agg(${telemetryEvents.id} order by ${together} desc, ${telemetryEvents.occurredAt} desc, ${telemetryEvents.seq} desc))[1] as best
      from ${telemetryEvents} where ${telemetryEvents.eventType} = 'session.context'
        and ${telemetryEvents.receivedAt} > now() - make_interval(days => ${HISTORY_DAYS}) and ${each(" or ", (l) => sql`${said} like ${l}`)}
      group by 1, 2, 3
    )
    select ${agentSessions.id} as id, (count(*) over ())::int as total, ${telemetryEvents.occurredAt} as at,
      ${payload}->>'title' as title, ${payload}->>'prompt' as prompt, ${payload}->>'last_message' as said
    from ${agentSessions} left join spoken on spoken.machine_id = ${agentSessions.machineId}
      and spoken.provider = ${agentSessions.provider} and spoken.session = ${agentSessions.providerSessionId}
    left join ${telemetryEvents} on ${telemetryEvents.id} = spoken.best
    where ${agentSessions.attended} ${you ? sql`and ${agentSessions.id} <> ${you}::uuid` : sql``}
      and ${each(" and ", (l, i) => sql`(coalesce(spoken.${word(i)}, false) or ${name} like ${l} or ${text} like ${l})`)}
    order by ${each(" and ", (l) => sql`${name} like ${l}`)} desc, least(coalesce(spoken.hits, 0), 20) desc, ${agentSessions.lastEventAt} desc nulls last
    limit ${FOUND_MAX}`);
  if (top.length === 0) return { found: [], more: 0 };
  const names = await workspaceNamesOf(tx);
  const stored = await tx.select({ s: agentSessions, machine: machines.alias }).from(agentSessions)
    .innerJoin(machines, eq(machines.id, agentSessions.machineId)).where(inArray(agentSessions.id, top.map((r) => r.id)));
  const found = top.flatMap((r): FleetFound[] => {
    const hit = stored.find((x) => x.s.id === r.id);
    if (!hit) return [];
    const { s, machine } = hit;
    const live = wall.sessions.find((x) => x.sessionId === s.id);
    const label = s.labelProject && s.labelTask ? { project: s.labelProject, task: s.labelTask } : undefined;
    const closed = {
      id: shortId(s.id), title: cut(oneLine(s.title ?? s.firstPrompt ?? `${s.project} thread`), 0, 80), machine,
      project: s.project, branch: s.branch, workspace: workspaceOf(names, s.project, s.org), label: labelOf({ label }),
      state: "closed", you: false, reachable: false, last_message: null, last_message_age_s: null,
    };
    const matched = [r.said, r.prompt, r.title].find((t) => t && words.some((w) => t.toLowerCase().includes(w)));
    const ago = (at: Date | string) => Math.max(0, Math.round((wall.serverTime - new Date(at).getTime()) / 1000));
    return [{
      thread: live ? { ...threadOf(live as SessionRow, wall, on), last_message: null, last_message_age_s: null } : closed,
      session: { provider: s.provider as SessionRef["provider"], id: s.providerSessionId },
      last_active_s: ago(s.lastEventAt ?? s.updatedAt),
      excerpt: matched ? excerpt(matched, words) : null,
      excerpt_age_s: matched && r.at ? ago(r.at) : null,
    }];
  });
  return { found, more: top[0]!.total - top.length };
}
