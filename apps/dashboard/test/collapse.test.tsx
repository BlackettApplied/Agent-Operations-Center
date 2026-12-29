import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { TierSection } from "../src/components/WallRows";
import {
  type AlertIds,
  isCollapsed,
  parseCollapse,
  TIERS,
  toggleCollapse,
} from "../src/hooks/useCollapsedTiers";

const fresh = parseCollapse(null, null);

const none: AlertIds = { quota: [], missing: [], needsYou: [] };
const needs = (...needsYou: string[]): AlertIds => ({ ...none, needsYou });

describe("collapsed sections", () => {
  test("only Idle and Messages start collapsed, and older stored choices still count", () => {
    expect(TIERS.filter((t) => fresh.collapsed[t])).toEqual(["idle", "messages"]);
    const old = parseCollapse('{"idle":false,"finished":true,"gone":true}', null);
    expect(TIERS.filter((t) => old.collapsed[t])).toEqual(["finished", "messages"]);
    expect(Object.keys(old.collapsed)).not.toContain("gone");
  });

  test("damaged storage falls back to the defaults", () => {
    for (const bad of ["{", "null", "[]", "7", '{"needsYou":"yes"}']) {
      expect(parseCollapse(bad, bad)).toEqual(fresh);
    }
  });

  test("a choice survives being stored", () => {
    const closed = toggleCollapse(fresh, "needsYou", needs("a"));
    expect(parseCollapse(JSON.stringify(closed.collapsed), JSON.stringify(closed.seen))).toEqual(closed);
  });

  test("a collapsed alert section opens again once everything put away is gone", () => {
    const closed = toggleCollapse(fresh, "needsYou", needs("a", "b"));
    expect(isCollapsed(closed, "needsYou", needs("a", "b"))).toBe(true);
    // One more arrives, one clears: still put away.
    expect(isCollapsed(closed, "needsYou", needs("b", "c"))).toBe(true);
    // Only the new one is left, even if the wall never showed the section empty.
    expect(isCollapsed(closed, "needsYou", needs("c"))).toBe(false);
    // It is on screen now, so the next click collapses it rather than opening it.
    const again = toggleCollapse(closed, "needsYou", needs("c"));
    expect(isCollapsed(again, "needsYou", needs("c"))).toBe(true);
    expect(isCollapsed(toggleCollapse(again, "needsYou", needs("c")), "needsYou", needs("c"))).toBe(false);
  });

  test("other sections stay as they were left, whatever comes and goes", () => {
    const closed = toggleCollapse(fresh, "working", needs("a"));
    expect(isCollapsed(closed, "working", none)).toBe(true);
    expect(isCollapsed(closed, "working", needs("z"))).toBe(true);
    expect(isCollapsed(closed, "needsYou", needs("a"))).toBe(false);
  });
});

function section(collapsed: boolean, keepMounted = false) {
  return renderToStaticMarkup(
    <TierSection
      className="t-ny"
      icon={null}
      label="Needs you"
      count={3}
      hint="blocked mid-turn"
      summary="Alpha · Beta"
      newCount={2}
      keepMounted={keepMounted}
      collapsed={collapsed}
      onToggle={() => {}}
    >
      <p>row</p>
    </TierSection>,
  );
}

describe("TierSection", () => {
  test("open: rows and hint, no summary or new count", () => {
    const html = section(false);
    expect(html).toContain('aria-expanded="true"');
    expect(html).toContain("<p>row</p>");
    expect(html).toContain("blocked mid-turn");
    expect(html).not.toContain("Alpha");
    expect(html).not.toContain("2 new");
  });

  test("collapsed: count, what is inside and what is new, without the rows", () => {
    const html = section(true);
    expect(html).toContain('class="tier t-ny collapsed"');
    expect(html).toContain('aria-expanded="false"');
    expect(html).toContain('<span class="n">3</span>');
    expect(html).toContain("2 new");
    expect(html).toContain("Alpha · Beta");
    expect(html).not.toContain("blocked mid-turn");
    expect(html).not.toContain("<p>row</p>");
  });

  test("keepMounted keeps the rows, so a typed answer is not lost", () => {
    expect(section(true, true)).toContain("<p>row</p>");
  });
});
