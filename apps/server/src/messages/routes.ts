/**
 * `aoc machines`, `aoc threads` and `aoc message`: what an agent on an approved machine can ask.
 * Signed with the machine's key, like telemetry. A message is the only thing that reaches another
 * machine, and only as text in an agent's inbox.
 */
import type {
  FleetError, FleetFindRequest, FleetFindResponse, FleetMachinesResponse, FleetMessageRequest, FleetMessageResponse, FleetQuery, FleetTaskRequest, FleetTaskResponse, FleetThreadsResponse,
  SessionRef, SessionRow, WallSnapshot,
} from "@aoc/protocol";
import { and, desc, eq, gt, sql } from "drizzle-orm";
import type { Context, Hono, MiddlewareHandler } from "hono";
import { db } from "../db";
import { agentSessions, machines, messages } from "../db/schema";
import { PROVIDER_LABEL } from "../providers";
import { runtime } from "../state/runtime";
import { buildWallSnapshot } from "../wall/builder";
import { findThread, leadOf, listMachines, listThreads, reachable, replyName, threadOf, titleOf } from "./fleet";
import { findWork, setTask, wordsOf } from "./find";
import { disksOf, messagingMachines, queueMessage } from "./store";
import { agentText } from "./text";

const TEXT_MAX = 8_000;
/** Two agents thanking each other forever would burn quota all night. */
const PER_HOUR = 30;
const UUID = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;

const refuse = (c: Context, status: 400 | 403 | 404 | 409 | 429, error: string, message: string, matches: FleetError["matches"] = []) =>
  c.json({ error, message, matches } satisfies FleetError, status);

const readBody = async <T>(c: Context): Promise<Partial<T> | null> => {
  try {
    const body: unknown = await c.req.json();
    return body !== null && typeof body === "object" ? body as Partial<T> : null;
  } catch {
    return null;
  }
};

/** The thread that last wrote to `me` under this name, so a reply finds it after its title has changed. */
async function writerCalled(name: string, me: SessionRow): Promise<string | null> {
  const [row] = await db.select({ id: messages.fromSessionId }).from(messages).where(and(
    eq(messages.toSessionId, me.sessionId), sql`lower(${messages.fromTitle}) = ${name.toLowerCase()}`,
  )).orderBy(desc(messages.createdAt)).limit(1);
  return row?.id ?? null;
}

/** The caller's thread on the wall: its own, or the lead that started it. */
async function callerThread(wall: WallSnapshot, machineId: string, ref: SessionRef | null | undefined): Promise<SessionRow | null> {
  if (typeof ref?.id !== "string" || typeof ref.provider !== "string") return null;
  const [row] = await db.select({ id: agentSessions.id }).from(agentSessions).where(and(
    eq(agentSessions.machineId, machineId), eq(agentSessions.provider, ref.provider),
    eq(agentSessions.providerSessionId, ref.id),
  )).limit(1);
  return row ? leadOf(wall, (s) => s.sessionId === row.id) : null;
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export function registerFleetRoutes(app: Hono<any>, auth: MiddlewareHandler<any>, changed: () => void): void {
  const machineOf = (c: Context): string | null => {
    const reg = c.get("observerRegistration");
    return reg && reg.role !== "collector" ? reg.machineId : null;
  };
  const wallNow = () => buildWallSnapshot(runtime.currentSeq());

  app.post("/api/v1/fleet/machines", auth, async (c) => {
    const here = machineOf(c);
    if (!here) return refuse(c, 403, "FORBIDDEN", "Only machines can ask this");
    const [wall, rows] = await Promise.all([
      wallNow(), db.select({ id: machines.id, snapshot: machines.latestSnapshot }).from(machines),
    ]);
    const disks = new Map(rows.map((r) => [r.id, disksOf(r.snapshot)]));
    return c.json({ machines: listMachines(wall, here, (id) => disks.get(id) ?? []) } satisfies FleetMachinesResponse);
  });

  app.post("/api/v1/fleet/threads", auth, async (c) => {
    const here = machineOf(c);
    if (!here) return refuse(c, 403, "FORBIDDEN", "Only machines can ask this");
    const body = await readBody<FleetQuery>(c);
    if (!body) return refuse(c, 400, "BAD_REQUEST", "Invalid JSON body");
    const [wall, on] = await Promise.all([wallNow(), messagingMachines()]);
    const you = await callerThread(wall, here, body.session);
    return c.json(listThreads(wall, on, you, body.all === true) satisfies FleetThreadsResponse);
  });

  app.post("/api/v1/fleet/task", auth, async (c) => {
    const here = machineOf(c);
    if (!here) return refuse(c, 403, "FORBIDDEN", "Only machines can ask this");
    const body = await readBody<FleetTaskRequest>(c);
    const ref = body?.session;
    if (typeof ref?.id !== "string" || typeof ref.provider !== "string") return refuse(c, 400, "BAD_REQUEST", "Run this from an agent's thread");
    const part = (v: unknown) => typeof v === "string" ? v.replace(/\s+/g, " ").trim() : "";
    const project = part(body?.project), task = part(body?.task);
    if (!project !== !task) return refuse(c, 400, "BAD_REQUEST", "Give both, as `aoc task \"<project>: <task>\"`");
    if (project.length > 60 || task.length > 120) return refuse(c, 400, "TOO_LONG", "Keep the project under 60 characters and the task under 120");
    const done = await setTask(db, here, ref, project ? { project, task } : null);
    if (!done) return refuse(c, 404, "NO_THREAD", "AOC hasn't seen this thread yet; try again in a moment");
    if (project) changed();
    return c.json(done satisfies FleetTaskResponse);
  });

  app.post("/api/v1/fleet/find", auth, async (c) => {
    const here = machineOf(c);
    if (!here) return refuse(c, 403, "FORBIDDEN", "Only machines can ask this");
    const body = await readBody<FleetFindRequest>(c);
    const words = wordsOf(typeof body?.text === "string" ? body.text.slice(0, 300) : "");
    if (words.length === 0) return refuse(c, 400, "BAD_REQUEST", "Give some words to look for");
    const [wall, on] = await Promise.all([wallNow(), messagingMachines()]);
    const you = await callerThread(wall, here, body?.session ?? null);
    return c.json(await findWork(db, words, wall, on, you?.sessionId) satisfies FleetFindResponse);
  });

  app.post("/api/v1/fleet/messages", auth, async (c) => {
    const here = machineOf(c);
    if (!here) return refuse(c, 403, "FORBIDDEN", "Only machines can send messages");
    const body = await readBody<FleetMessageRequest>(c);
    const text = typeof body?.text === "string" ? body.text.trim() : "";
    const name = typeof body?.to === "string" ? body.to.trim() : "";
    if (!name || !text) return refuse(c, 400, "BAD_REQUEST", "Name a thread and give a message");
    if (text.length > TEXT_MAX) {
      return refuse(c, 400, "TOO_LONG", `Keep a message under ${TEXT_MAX} characters; put longer material in a file or issue and point to it`);
    }
    const [wall, on] = await Promise.all([wallNow(), messagingMachines()]);
    const machineName = (id: string) => wall.machines.find((m) => m.machineId === id)?.name ?? "unknown";
    const from = await callerThread(wall, here, body?.from);
    const found = findThread(wall, name, from, from && await writerCalled(name, from));
    if ("matches" in found) {
      const matches = found.matches.slice(0, 10).map((s) => threadOf(s, wall, on));
      return matches.length > 0
        ? refuse(c, 409, "AMBIGUOUS", "More than one thread matches; use its id", matches)
        : refuse(c, 404, "NO_THREAD", "No other open thread has that name; `aoc threads --all` lists them");
    }
    const to = found.thread;
    const machine = machineName(to.machineId);
    if (!reachable(to, on)) {
      const why = to.provider !== "claude_code" ? `${PROVIDER_LABEL[to.provider]} threads cannot receive AOC messages yet`
        : to.freshness !== "live" ? `${machine} is offline`
          : `Messages are off on ${machine}; its owner can turn them on there with \`aoc messages on\``;
      return refuse(c, 409, "UNREACHABLE", why);
    }
    if (from) {
      const [sent] = await db.select({ n: sql<number>`count(*)::int` }).from(messages).where(and(
        eq(messages.fromSessionId, from.sessionId), gt(messages.createdAt, new Date(Date.now() - 3600_000)),
      ));
      if ((sent?.n ?? 0) >= PER_HOUR) {
        return refuse(c, 429, "SLOW_DOWN", `This thread has sent ${PER_HOUR} messages in the last hour; wait before sending more`);
      }
    }
    const sender = from && {
      title: titleOf(from), machine: machineName(from.machineId),
      reply: reachable(from, on) ? replyName(wall, from) : null,
    };
    const id = await queueMessage(db, {
      kind: "agent", to, body: text, text: agentText(sender, machineName(here), text),
      from: { session: from, machine: machineName(here) },
    });
    changed();
    return c.json({ id, to: titleOf(to), machine, status: "queued", error: null } satisfies FleetMessageResponse);
  });

  app.post("/api/v1/fleet/messages/status", auth, async (c) => {
    if (!machineOf(c)) return refuse(c, 403, "FORBIDDEN", "Only machines can ask this");
    const body = await readBody<{ id: string }>(c);
    const [row] = typeof body?.id === "string" && UUID.test(body.id)
      ? await db.select({ m: messages, machine: machines.alias }).from(messages)
        .innerJoin(machines, eq(machines.id, messages.toMachineId)).where(eq(messages.id, body.id))
      : [];
    if (!row) return refuse(c, 404, "NO_MESSAGE", "No such message");
    return c.json({
      id: row.m.id, to: row.m.toTitle, machine: row.machine, status: row.m.status, error: row.m.error,
    } satisfies FleetMessageResponse);
  });
}
