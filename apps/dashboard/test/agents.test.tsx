import { afterEach, expect, test } from "bun:test";
import type { SessionRow } from "@aoc/protocol";
import { renderToStaticMarkup } from "react-dom/server";
import { Agents, withAgents } from "../src/components/Agents";
import { createFixtureBundle } from "../src/fixtures/wallFixtures";

const now = 1_800_000_000_000;
const lead = createFixtureBundle("busy", now).snapshot.sessions.find((s) => s.agents)!;
const render = (session: SessionRow) => renderToStaticMarkup(<Agents lead={session} boardNow={now} />);
const store = (value: string | null) => {
  (globalThis as { window?: unknown }).window = { localStorage: { getItem: () => value, setItem: () => {} } };
};
afterEach(() => { delete (globalThis as { window?: unknown }).window; });

test("closed: one line with the count and what the running agents are on", () => {
  store(null);
  const html = render(lead);
  expect(html).toContain("4 agents · 1 finished");
  expect(html).toContain('aria-expanded="false"');
  expect(html).toContain("Fix the audio thread shutdown race");
  expect(html).not.toContain("Canyon map soak");
  expect(html).not.toContain("<li");
});

test("open: every agent, a worker's worker indented, and only what differs from its parent", () => {
  store(JSON.stringify([lead.sessionId]));
  const html = render(lead);
  expect(html.match(/<li/g)).toHaveLength(5);
  expect(html.match(/--depth:1/g)).toHaveLength(1);
  expect(html).toContain("game-client-audio · fix/audio-shutdown");
  expect(html).not.toContain("release/next");
  expect(html).toContain("Canyon map soak");
  expect(html).toContain('data-provider="grok"');
  expect(html).toContain("Grok threads cannot receive AOC messages yet");
});

test("nothing without agents, a singular count, and damaged storage reads as closed", () => {
  store("{");
  expect(render({ ...lead, agents: undefined })).toBe("");
  expect(render({ ...lead, agents: [lead.agents![1]] })).toContain(">1 agent<");
  expect(render({ ...lead, agents: [lead.agents![3]] })).toContain(">1 agent finished<");
});

test("withAgents lists every session once, at any depth", () => {
  expect(withAgents([lead]).map((s) => s.sessionId))
    .toEqual([lead.sessionId, "s-b-a1", "s-b-a1x", "s-b-a2", "s-b-a3", "s-b-a4"]);
});
