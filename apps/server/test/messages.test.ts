import { expect, test } from "bun:test";
import type { SessionRow, WallSnapshot } from "@aoc/protocol";
import { eq, sql } from "drizzle-orm";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import * as schema from "../src/db/schema";
import { findThread, leadOf, listThreads, replyName } from "../src/messages/fleet";
import { diskLevel, gotMoving, nextCheckIn, quietSince } from "../src/messages/nudges";
import { disksOf, exchangeMessages, expireMessages, queueMessage } from "../src/messages/store";
import { agentText, checkInText, diskText } from "../src/messages/text";
import { emptyWall, fakeWall, loadApp } from "./helpers";

const GB = 1024, MIN = 60_000;
const NOW = Date.UTC(2026, 11, 29, 12);

const row = (id: string, topic: string | null, over: Partial<SessionRow> = {}): SessionRow => ({
  sessionId: `${id}-0000-4000-8000-000000000000`, provider: "claude_code", project: "game", branch: null, machineId: "m1",
  state: "working", stateSince: NOW, turnStartedAt: null, lastEventAt: NOW, freshness: "live", attended: true,
  topic, lastMessage: null, lastMessageAt: null, org: "acme", ...over,
}) as SessionRow;
const wallOf = (...sessions: SessionRow[]): WallSnapshot => ({ ...emptyWall(NOW), sessions });

test("a thread is found by id, title, then part of a title, in the sender's workspace first", () => {
  const me = row("aaaaaaaa", "Lead one");
  const build = row("bbbbbbbb", "Mountain build"), fix = row("cccccccc", "Mountain build fixes");
  const other = row("dddddddd", "Mountain build", { org: "other" });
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
  expect(findThread(wallOf(me, row("bbbbbbbb", "x", { org: "ACME" }), row("cccccccc", "x", { org: "other" })), "x", me))
    .toMatchObject({ thread: { org: "ACME" } });
  // Not itself, and not something that isn't there.
  expect(found("Lead one")).toEqual({ matches: [] });
  expect(replyName(wall, build)).toBe("bbbbbbbb");
  expect(replyName(wall, fix)).toBe("Mountain build fixes");
  expect(replyName(wall, row("eeeeeeee", 'Fix `make "all"`'))).toBe("eeeeeeee");
});

test("threads default to the caller's workspace, and a nested run speaks as its lead", () => {
  const run = row("ffffffff", "Review", { attended: false });
  const me = row("aaaaaaaa", "Lead one", { agents: [run] });
  const wall = wallOf(row("bbbbbbbb", "Idle one", { state: "idle" }), me, row("cccccccc", "Elsewhere", { org: "other" }),
    row("dddddddd", "Old", { state: "idle", lastEventAt: NOW - 9 * 24 * 60 * MIN }));
  const on = new Set(["m1"]);
  const mine = listThreads(wall, on, me, false);
  expect(mine).toMatchObject({ workspace: "acme", hidden: 1 });
  expect(mine.threads.map((t) => [t.title, t.you])).toEqual([["Lead one", true], ["Idle one", false]]);
  expect(listThreads(wall, on, me, true)).toMatchObject({ workspace: null, hidden: 0 });
  expect(leadOf(wall, (s) => s.sessionId === run.sessionId)).toBe(me);
});

test("messages use the wording the owner approved", () => {
  expect(diskText("box", 13.9 * GB, null, ["Mountain build"])).toBe(
    'AOC: box is down to 13 GB of free disk space. Please clean up what you no longer need, such as old worktrees, scratch folders and review files. "Mountain build" is working on this machine too.');
  expect(diskText("box", 9 * GB, "C:", ["a", "b", "c"])).toEndWith('"a", "b" and "c" are working on this machine too.');
  expect(checkInText(55)).toBe("AOC: it's been 55 minutes since your last turn. Check in on your tasks and make sure they're still making progress.");
  expect(agentText({ title: "Build", machine: "box", reply: "Build" }, "box", "hi")).toBe(
    'AOC message from "Build" on box:\n\nhi\n\nReply with `aoc message "Build" "..."`');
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
  for (const path of ["machines", "threads", "messages", "messages/status"]) {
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
