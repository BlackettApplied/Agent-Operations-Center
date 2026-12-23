import type { SessionRow } from "@aoc/protocol";
import { expect, test } from "bun:test";
import { nextParent } from "../src/projection/engine";
import { buildTree, type Lineage, missingParents, nestAgents } from "../src/wall/agents";

const run = (id: string, parent?: string, over: Partial<Lineage> = {}): Lineage => ({
  id, machineId: "m1", provider: "claude_code", providerSessionId: `p-${id}`,
  parentProvider: parent ? "claude_code" : null, parentProviderSessionId: parent ? `p-${parent}` : null,
  attended: false, state: "working", endedAt: null, createdAt: new Date(0), ...over,
});
const over = { state: "finished", endedAt: new Date(1) };
const nested = (...rows: Lineage[]) => Object.fromEntries(nestAgents(rows));

test("runs nest under a live lead at any depth, on the same machine only", () => {
  expect(nested(run("lead"), run("a", "lead"), run("b", "a", { provider: "codex" })))
    .toEqual({ a: "lead", b: "a" });
  expect(nested(run("lead", undefined, { machineId: "m2" }), run("a", "lead"))).toEqual({});
  expect(nested(run("a", "gone"))).toEqual({});
});

test("a finished run keeps its place and its workers; an ended lead releases them", () => {
  expect(nested(run("lead"), run("a", "lead", over), run("b", "a"))).toEqual({ a: "lead", b: "a" });
  // The workers' own nesting is the same before and after the ended lead leaves the wall.
  const workers = [run("a", "lead"), run("b", "a")];
  expect(nested(run("lead", undefined, over), ...workers)).toEqual({ b: "a" });
  expect(nested(...workers)).toEqual({ b: "a" });
});

test("a parent that left the wall passes its runs to the next one up", () => {
  const lead = run("lead"), a = run("a", "lead", over), b = run("b", "a");
  expect(missingParents([lead, b])).toEqual(["p-a"]);
  expect(missingParents([lead, a, b])).toEqual([]);
  expect(Object.fromEntries(nestAgents([lead, b], [a]))).toEqual({ b: "lead" });
  expect(Object.fromEntries(nestAgents([b], [a, run("lead", undefined, over)]))).toEqual({});
});

test("a session with someone at the keyboard keeps its own row", () => {
  expect(nested(run("lead"), run("a", "lead", { attended: true }), run("b", "a"))).toEqual({ b: "a" });
});

test("ids that point at each other or themselves stay at the top", () => {
  expect(nested(run("a", "a"), run("b", "c"), run("c", "b"), run("d", "b"))).toEqual({ d: "b" });
  expect(nested(run("b", "c", over), run("c", "b", over), run("d", "b"))).toEqual({});
});

test("a newer start replaces or clears the parent; an older one only fills a gap", () => {
  const none = { parentProvider: null, parentProviderSessionId: null };
  const x = { parentProvider: "claude_code", parentProviderSessionId: "x" };
  const start = (id: string | null, source = "startup") =>
    ({ source, parent: id ? { provider: "claude_code" as const, id } : null });
  expect(nextParent(none, start("x"), true)).toEqual(x);
  expect(nextParent(x, start("x"), true)).toBeNull();
  expect(nextParent(x, start("y"), true)).toEqual({ ...x, parentProviderSessionId: "y" });
  expect(nextParent(x, start("y"), false)).toBeNull();
  expect(nextParent(none, start("x"), false)).toEqual(x);
  expect(nextParent(x, start(null, "resume"), true)).toEqual(none);
  expect(nextParent(x, start(null, "observed"), true)).toBeNull();
  expect(nextParent(x, start(null, "resume"), false)).toBeNull();
});

const row = (sessionId: string, state: SessionRow["state"], at = 0): SessionRow => ({
  sessionId, state, stateSince: at, turnStartedAt: state === "working" ? at : null,
  endedAt: state === "finished" ? at : null,
}) as SessionRow;

test("the tree lists running before finished and drops no row", () => {
  const rows = [row("lead", "working"), row("old", "finished", 5), row("new", "finished", 9),
    row("second", "working", 1), row("first", "idle", 8), row("other", "idle", 3)];
  const parents = new Map(["old", "new", "second", "first"].map((id) => [id, "lead"]));
  const started = new Map([["first", 1], ["second", 2]]);
  const tree = buildTree(rows, parents, started);
  expect(tree.map((r) => r.sessionId)).toEqual(["lead", "other"]);
  expect(tree[0].agents?.map((r) => r.sessionId)).toEqual(["first", "second", "new", "old"]);
  expect(tree[1]).toEqual(rows[5]);
});

test("a lead whose turn is over works while a run at any depth does", () => {
  const parents = new Map([["a", "lead"], ["b", "a"]]);
  const lead = (state: SessionRow["state"], b: SessionRow["state"]) =>
    buildTree([row("lead", state, 100), row("a", "finished", 50), row("b", b, 70)], parents, new Map())[0];
  expect(lead("idle", "working")).toMatchObject({ state: "working", stateSince: 70, turnStartedAt: null });
  expect(lead("idle", "idle")).toMatchObject({ state: "idle", stateSince: 100 });
  expect(lead("your_move", "working")).toMatchObject({ state: "working", stateSince: 70 });
  expect(lead("needs_you", "working")).toMatchObject({ state: "needs_you", stateSince: 100 });
});
