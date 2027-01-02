import { expect, test } from "bun:test";
import type { SessionRow, WallSnapshot } from "@aoc/protocol";
import { eq, sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import * as schema from "../src/db/schema";
import { findThread, leadOf, listThreads, replyName } from "../src/messages/fleet";
import { diskLevel, gotMoving, memoryCheck, nextCheckIn, quietSince, type MemorySeen } from "../src/messages/nudges";
import { disksOf, exchangeMessages, expireMessages, freeMemoryOf, queueMessage } from "../src/messages/store";
import { excerpt, findWork, setTask, wordsOf } from "../src/messages/find";
import { shareOrg } from "../src/projection/engine";
import { workspaceOf } from "../src/workspaces";
import { agentText, checkInText, diskText, memoryText } from "../src/messages/text";
import { emptyWall, fakeWall, loadApp } from "./helpers";

const GB = 1024, MIN = 60_000;
const NOW = Date.UTC(2026, 11, 29, 12);

const row = (id: string, topic: string | null, over: Partial<SessionRow> = {}): SessionRow => ({
  sessionId: `${id}-0000-4000-8000-000000000000`, provider: "claude_code", project: "game", branch: null, machineId: "m1",
  state: "working", stateSince: NOW, turnStartedAt: null, lastEventAt: NOW, freshness: "live", attended: true,
  topic, lastMessage: null, lastMessageAt: null, workspace: "acme", ...over,
}) as SessionRow;
const wallOf = (...sessions: SessionRow[]): WallSnapshot => ({ ...emptyWall(NOW), sessions });

test("a thread is found by id, title, then part of a title, in the sender's workspace first", () => {
  const me = row("aaaaaaaa", "Lead one");
  const build = row("bbbbbbbb", "Mountain build"), fix = row("cccccccc", "Mountain build fixes");
  const other = row("dddddddd", "Mountain build", { workspace: "other" });
  const wall = wallOf(me, build, fix, other);
  const found = (name: string, from: SessionRow | null = me) => findThread(wall, name, from);
  expect(found("cccccccc")).toEqual({ thread: fix });
  expect(found("mountain  BUILD")).toEqual({ thread: build });
  expect(found("fixes")).toEqual({ thread: fix });
  expect(found("Mountain")).toEqual({ matches: [build, fix] });
  expect(found("Mountain build", null)).toEqual({ matches: [build, other] });
  // A reply reaches the thread that wrote, under the title it had then, unless another has it now.
  expect(findThread(wall, "Mountain", me, build.sessionId)).toEqual({ thread: build });
  expect(findThread(wall, "Mountain build", me, fix.sessionId)).toEqual({ thread: build });
  expect(findThread(wallOf(me, row("bbbbbbbb", "x", { workspace: "ACME" }), row("cccccccc", "x", { workspace: "other" })), "x", me))
    .toMatchObject({ thread: { workspace: "ACME" } });
  const labelled = row("ffffffff", "Stale title", { label: { project: "Weather", task: "storm swell" } });
  expect(findThread(wallOf(me, labelled), "weather: storm swell", me)).toEqual({ thread: labelled });
  expect(findThread(wallOf(me, labelled), "swell", me)).toEqual({ thread: labelled });
  // Not itself, and not something that isn't there.
  expect(found("Lead one")).toEqual({ matches: [] });
  expect(replyName(wall, build)).toBe("bbbbbbbb");
  expect(replyName(wall, fix)).toBe("Mountain build fixes");
  expect(replyName(wall, row("eeeeeeee", 'Fix `make "all"`'))).toBe("eeeeeeee");
});

test("threads default to the caller's workspace, and a nested run speaks as its lead", () => {
  const run = row("ffffffff", "Review", { attended: false });
  const me = row("aaaaaaaa", "Lead one", { agents: [run] });
  const wall = wallOf(row("bbbbbbbb", "Idle one", { state: "idle" }), me, row("cccccccc", "Elsewhere", { workspace: "other" }),
    row("dddddddd", "Old", { state: "idle", lastEventAt: NOW - 9 * 24 * 60 * MIN }));
  const on = new Set(["m1"]);
  const mine = listThreads(wall, on, me, false);
  expect(mine).toMatchObject({ workspace: "acme", hidden: 1 });
  expect(mine.threads.map((t) => [t.title, t.you])).toEqual([["Lead one", true], ["Idle one", false]]);
  expect(listThreads(wall, on, me, true)).toMatchObject({ workspace: null, hidden: 0 });
  expect(leadOf(wall, (s) => s.sessionId === run.sessionId)).toBe(me);
});

test("a folder's own workspace beats its organization's name, and that beats the organization", () => {
  const names = new Map([["org:acme-inc", "Acme"], ["folder:side-project", "Fun"]]);
  expect(workspaceOf(names, "game", "Acme-Inc")).toBe("Acme");
  expect(workspaceOf(names, "Side-Project", "acme-inc")).toBe("Fun");
  expect(workspaceOf(names, "game", "other")).toBe("other");
  expect(workspaceOf(names, "notes", null)).toBeNull();
});

test("a search takes words, and shows the part that matched", () => {
  expect(wordsOf("  Paid   worlds paid ")).toEqual(["paid", "worlds"]);
  expect(excerpt("short\ntext", ["text"])).toBe("short text");
  const long = `${"a ".repeat(200)}needle${" b".repeat(200)}`;
  expect(excerpt(long, ["needle"])).toMatch(/^….*needle.*…$/);
  expect(excerpt(long, ["needle"]).length).toBeLessThan(185);
  // Half an emoji would make the whole answer unreadable to the observer.
  for (const pad of ["", "a"]) expect(excerpt(`${pad}${"🌊".repeat(200)}needle${"🌊".repeat(200)}`, ["needle"])).not.toMatch(/\p{Surrogate}/u);
});

test("messages use the wording the owner approved", () => {
  expect(diskText("box", 13.9 * GB, null, ["Mountain build"])).toBe(
    'AOC: box is down to 13 GB of free disk space. Please clean up what you no longer need, such as old worktrees, scratch folders and review files. "Mountain build" is working on this machine too.');
  expect(diskText("box", 9 * GB, "C:", ["a", "b", "c"])).toEndWith('"a", "b" and "c" are working on this machine too.');
  expect(memoryText("box", 611.6)).toBe(
    "AOC: box is down to 612 MB of free memory. That's fine if you expect it, for example during a big build. If not, check whether one of your scripts keeps using more and more.");
  expect(checkInText(55)).toBe("AOC: it's been 55 minutes since your last turn. Check in on your tasks and make sure they're still making progress.");
  expect(agentText({ title: "Build", machine: "box", reply: "Build" }, "box", "hi")).toBe(
    'AOC message from "Build" on box:\n\nhi\n\nReply with `aoc message "Build" "..."`');
});

test("messages still identify a sender that cannot receive replies", () => {
  expect(agentText({ title: "Terrain", machine: "box", reply: null }, "box", "hi")).toBe(
    'AOC message from "Terrain" on box:\n\nhi');
});

test("a drive is warned about at 25 GB and at 10, and again only after space came back", () => {
  let warned: number | undefined;
  const sent = [40, 24, 26, 24, 9, 11, 9, 16, 9, 31, 24].filter((free) => {
    const { level, send } = diskLevel(free * GB, warned);
    warned = level;
    return send;
  });
  expect(sent).toEqual([24, 9, 9, 24]);
});

test("almost full memory is noted once, and again only after space came back and two hours passed", () => {
  let seen: MemorySeen | undefined;
  // One check a minute. A single dip says nothing.
  const at = (minute: number, freeMb: number) => {
    const r = memoryCheck(freeMb, seen, minute * MIN);
    seen = r.due ? { ...r.seen, told: true, at: minute * MIN } : r.seen;
    return r.due;
  };
  expect([[0, 500], [1, 3000], [2, 900], [3, 200], [4, 100]].map(([m, f]) => at(m!, f!))).toEqual([false, false, false, true, false]);
  // Never really free again, so nothing new to say however long it lasts.
  expect([[5, 2000], [200, 500], [201, 500]].map(([m, f]) => at(m!, f!))).toEqual([false, false, false]);
  expect([[202, 9000], [203, 500], [204, 500]].map(([m, f]) => at(m!, f!))).toEqual([false, false, true]);
  // Free in between, but the last note is too recent. If it lasts, say it once the time is up.
  expect([[205, 9000], [206, 500], [207, 500], [324, 500]].map(([m, f]) => at(m!, f!))).toEqual([false, false, false, true]);

  const free = (metrics: object | null) => freeMemoryOf(metrics && { metrics } as never);
  expect([free({ mem_used_mb: 900, mem_total_mb: 1000 }), free({ mem_used_mb: 1001, mem_total_mb: 1000 }), free({ mem_total_mb: 0, mem_used_mb: 0 }), free({}), free(null)])
    .toEqual([100, 0, null, null, null]);
});

test("a quiet lead is asked three times, then handed to the owner", () => {
  const quiet = NOW - 56 * MIN;
  const last = (minutes: number, streak: number) => ({ at: NOW - minutes * MIN, streak });
  expect(nextCheckIn(NOW, NOW - 54 * MIN, null, true)).toBeNull();
  expect(nextCheckIn(NOW, quiet, null, true)).toEqual({ ask: 1 });
  expect(nextCheckIn(NOW, quiet, last(20, 1), false)).toBeNull();
  expect(nextCheckIn(NOW, quiet, last(56, 1), false)).toEqual({ ask: 2 });
  expect(nextCheckIn(NOW, quiet, last(56, 3), true)).toEqual({ ask: 1 });
  expect(nextCheckIn(NOW, quiet, last(56, 3), false)).toEqual({ stuck: 3 });
  // The check-in starts one turn itself; the owner's prompt or a second turn is progress.
  expect([{ total: 1, byOwner: 0 }, { total: 2, byOwner: 0 }, { total: 1, byOwner: 1 }].map(gotMoving)).toEqual([false, true, true]);
  // Between turns, the last message counts; during one, anything it does.
  expect(quietSince(row("a", null, { lastMessageAt: 5, lastEventAt: 9 }))).toBe(5);
  expect(quietSince(row("a", null, { turnStartedAt: 5, lastEventAt: 9 }))).toBe(9);
  expect(quietSince(row("a", null, { turnStartedAt: 5, lastEventAt: 9, lastMessageAt: 12 }))).toBe(12);
});

test("drives are read from new and old observers", () => {
  const of = (metrics: object) => disksOf({ metrics } as never);
  expect(of({ disk_free_mb: 5, disks: [{ name: "C:", free_mb: 5, total_mb: 9 }, { name: "D:", free_mb: -1, total_mb: 9 }] }))
    .toEqual([{ name: "C:", free_mb: 5, total_mb: 9 }]);
  expect(of({ disk_free_mb: 5 })).toEqual([{ name: "disk", free_mb: 5, total_mb: 0 }]);
  expect(disksOf(null)).toEqual([]);
});

test("only an approved machine can look things up or send", async () => {
  const app = await loadApp();
  fakeWall.snapshot = wallOf(row("aaaaaaaa", "Lead one"));
  for (const path of ["machines", "threads", "messages", "messages/status", "task", "find"]) {
    const res = await app.request(`/api/v1/fleet/${path}`, { method: "POST", body: "{}", headers: { cookie: "aoc_session=test-owner-session-cookie" } });
    expect(res.status).toBe(401);
  }
  fakeWall.snapshot = emptyWall();
});

// Opt in with a migrated development database. Temporary tables isolate the whole fleet.
const url = process.env.AOC_TEST_DATABASE_URL;
test.skipIf(!url)("a message is handed over once, retried without an answer, and settled once", async () => {
  const client = postgres(url!, { max: 1 });
  try {
    await drizzle(client, { schema }).transaction(async (tx) => {
      for (const name of ["machines", "agent_sessions", "conditions", "messages"]) {
        const table = sql.identifier(name);
        await tx.execute(sql`CREATE TEMP TABLE ${table} (LIKE public.${table} INCLUDING ALL) ON COMMIT DROP`);
      }
      const [m] = await tx.insert(schema.machines).values({ alias: "one", os: "linux", connectivity: "online" }).returning();
      const [s] = await tx.insert(schema.agentSessions).values({
        machineId: m!.id, provider: "claude_code", providerSessionId: "native-1", project: "game",
      } as typeof schema.agentSessions.$inferInsert).returning();
      const id = await queueMessage(tx, { kind: "disk", to: row("x", "T", { sessionId: s!.id, machineId: m!.id }), body: "b", text: "t" });
      const at = (seconds: number) => new Date(Date.now() + seconds * 1000);
      // A machine with messages off neither gets nor loses it.
      expect((await exchangeMessages(tx, m!.id, undefined, at(0))).messages).toBeUndefined();
      const handed = [{ id, session: { provider: "claude_code", id: "native-1" }, text: "t" }];
      expect((await exchangeMessages(tx, m!.id, [], at(1))).messages as unknown).toEqual(handed);
      expect((await exchangeMessages(tx, m!.id, [], at(10))).messages).toEqual([]);
      expect((await exchangeMessages(tx, m!.id, [], at(70))).messages as unknown).toEqual(handed);
      // Another machine can't settle it.
      expect((await exchangeMessages(tx, crypto.randomUUID(), [{ id, delivered: true }], at(71))).settled).toBe(0);
      expect(await exchangeMessages(tx, m!.id, [{ id, delivered: true }, { id: "junk", delivered: true }], at(72)))
        .toEqual({ messages: [], settled: 1 });
      expect((await exchangeMessages(tx, m!.id, [{ id, delivered: false, error: "late" }], at(73))).settled).toBe(0);
      const [stored] = await tx.select().from(schema.messages).where(eq(schema.messages.id, id));
      expect(stored).toMatchObject({ status: "delivered", error: null });
      // AOC's own note expires within minutes, an agent's message after a day.
      for (const kind of ["disk", "agent"] as const) {
        await queueMessage(tx, { kind, to: row("x", "T", { sessionId: s!.id, machineId: m!.id }), body: "b", text: kind });
      }
      expect(await expireMessages(tx, at(9 * 60))).toBe(0);
      expect(await expireMessages(tx, at(11 * 60))).toBe(1);
      expect((await exchangeMessages(tx, m!.id, [], at(11 * 60))).messages?.map((x) => x.text)).toEqual(["agent"]);
      expect(await expireMessages(tx, at(25 * 3600))).toBe(1);

      // The thread began waiting on the owner: AOC's note is dropped, an agent's still goes.
      for (const kind of ["check_in", "agent"] as const) {
        await queueMessage(tx, { kind, to: row("x", "T", { sessionId: s!.id, machineId: m!.id }), body: "b", text: kind });
      }
      await tx.insert(schema.conditions).values({
        machineId: m!.id, sessionId: s!.id, dedupeKey: "k", kind: "permission", tier: "needs_you", title: "t",
        sourceLabel: "x", since: at(0), highWaterStreamId: "st", highWaterSeq: 1,
      });
      const waiting = await exchangeMessages(tx, m!.id, [], at(1));
      expect([waiting.settled, waiting.messages?.map((x) => x.text)]).toEqual([1, ["agent"]]);
    });
  } finally {
    await client.end();
  }
});

test.skipIf(!url)("agents share one spelling of a project, and find closed threads by what was said", async () => {
  const client = postgres(url!, { max: 1 });
  try {
    await drizzle(client, { schema }).transaction(async (tx) => {
      for (const name of ["machines", "agent_sessions", "workspace_names", "telemetry_events"]) {
        const table = sql.identifier(name);
        await tx.execute(sql`CREATE TEMP TABLE ${table} (LIKE public.${table} INCLUDING ALL) ON COMMIT DROP`);
      }
      const [m] = await tx.insert(schema.machines).values({ alias: "one", os: "linux", connectivity: "online" }).returning();
      const at = new Date();
      const session = async (id: string, over: Partial<typeof schema.agentSessions.$inferInsert> = {}) => (await tx.insert(schema.agentSessions).values({
        machineId: m!.id, provider: "claude_code", providerSessionId: id, project: "game", org: "acme-inc", attended: true, lastEventAt: at, ...over,
      } as typeof schema.agentSessions.$inferInsert).returning())[0]!;
      await tx.insert(schema.workspaceNames).values([
        { kind: "org", key: "acme-inc", name: "Acme" }, { kind: "folder", key: "notes", name: "Home" },
      ]);
      await session("one"); await session("two"); await session("elsewhere", { project: "notes" });
      const task = (id: string, project?: string) => setTask(tx, m!.id, { provider: "claude_code", id }, project ? { project, task: "swell" } : null);
      expect(await task("one", "Weather")).toEqual({ label: "Weather: swell", workspace: "Acme", new_project: true, projects: [] });
      // The first spelling wins, and another workspace's projects stay out of it.
      expect(await task("two", "weather")).toMatchObject({ label: "Weather: swell", new_project: false, projects: [] });
      expect(await task("elsewhere", "weather")).toMatchObject({ label: "weather: swell", workspace: "Home", new_project: true, projects: [] });
      expect(await task("two")).toMatchObject({ label: "Weather: swell", new_project: false });
      expect(await task("one", "Rain")).toMatchObject({ new_project: true, projects: ["Weather"] });
      expect(await task("one", "Rain")).toMatchObject({ new_project: false });
      await task("one", "Weather");
      expect(await task("nobody", "Weather")).toBeNull();

      const old = await session("old", { title: "Stale title", lastEventAt: new Date(at.getTime() - 5 * 24 * 3600_000) });
      await session("worker", { attended: false, title: "shader cache worker" });
      await tx.insert(schema.telemetryEvents).values(["Fix the SHADER cache at 100%", "something else"].map((prompt, seq) => ({
        registrationId: crypto.randomUUID(), machineId: m!.id, eventId: `e${seq}`, streamId: "s", seq, eventType: "session.context", occurredAt: at,
        envelope: { session: { provider: "claude_code", id: "old" }, payload: { type: "session.context", prompt } } as never,
      })));
      const find = async (text: string) => (await findWork(tx, wordsOf(text), wallOf(), new Set())).found;
      const [hit, ...rest] = await find("cache shader");
      expect(rest).toEqual([]);
      expect(hit).toMatchObject({
        thread: { id: old.id.slice(0, 8), title: "Stale title", machine: "one", workspace: "Acme", state: "closed" },
        session: { provider: "claude_code", id: "old" }, excerpt: "Fix the SHADER cache at 100%",
      });
      expect((await findWork(tx, ["shader"], wallOf(), new Set(), old.id)).found).toEqual([]);
      // A thread that never reported its organization takes its folder's; one that did keeps its own.
      const quiet = await session("quiet", { org: null }), notes = await session("quiet-notes", { project: "notes", org: null });
      await shareOrg(tx, "game", "other-inc");
      const orgs = new Map((await tx.select().from(schema.agentSessions)).map((s) => [s.id, s.org]));
      expect([orgs.get(quiet.id), orgs.get(notes.id), orgs.get(old.id)]).toEqual(["other-inc", null, "acme-inc"]);
      // Labels count, and a wildcard is only a character.
      expect((await find("weather swell")).length).toBe(3);
      expect((await find("Weather: swell")).length).toBe(3);
      expect((await find("100%")).length).toBe(1);
      // The words may be in different places, and what was said most recently is shown.
      expect((await find("stale something cache"))[0]).toMatchObject({ excerpt: "something else", thread: { title: "Stale title" } });
      expect(await find("sh%er")).toEqual([]);
    });
  } finally {
    await client.end();
  }
});
