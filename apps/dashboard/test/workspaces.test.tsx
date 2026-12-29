import { expect, test } from "bun:test";
import type { SessionRow } from "@aoc/protocol";
import { renderToStaticMarkup } from "react-dom/server";
import { byWorkspace, NO_WORKSPACE, WorkspaceRows } from "../src/components/Workspaces";

const row = (sessionId: string, workspace?: string, project?: string) =>
  ({ sessionId, workspace, label: project ? { project, task: "t" } : undefined }) as SessionRow;
const same = (s: SessionRow) => s;

test("rows sit under their workspace, projects together, the rest last", () => {
  const rows = [row("1"), row("2", "Beta", "Fog"), row("3", "alpha"), row("4", "beta", "Rain"), row("5", "Beta", "fog"), row("6", "Beta")];
  expect(byWorkspace(rows, same).map((g) => [g.name, g.rows.map((r) => r.sessionId).join("")])).toEqual([
    ["alpha", "3"], ["Beta", "2546"], [NO_WORKSPACE, "1"],
  ]);
  // Longest wait first, as given.
  expect(byWorkspace(rows, same, true).map((g) => g.rows.map((r) => r.sessionId).join(""))).toEqual(["1", "2456", "3"]);
});

test("one workspace needs no heading", () => {
  const html = (rows: SessionRow[]) => renderToStaticMarkup(
    <WorkspaceRows rows={rows} sessionOf={same}>{(s) => <i key={s.sessionId}>{s.sessionId}</i>}</WorkspaceRows>);
  expect(html([row("1", "Beta"), row("2", "Beta")])).toBe("<i>1</i><i>2</i>");
  expect(html([row("1", "Beta"), row("2")])).toContain("Beta</h3><i>1</i>");
});
