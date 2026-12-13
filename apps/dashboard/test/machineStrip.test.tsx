import { describe, expect, test } from "bun:test";
import type { AccountQuota, Machine, SessionRow } from "@aoc/protocol";
import { renderToStaticMarkup } from "react-dom/server";
import { type MachineWork, MachineStrip } from "../src/components/MachinePanel";
import { QuotaContext, quotaTitle } from "../src/components/Quota";
import { createFixtureBundle } from "../src/fixtures/wallFixtures";

const now = 1_800_000_000_000;
const wall = createFixtureBundle("attention", now).snapshot;
const desk = wall.machines.find((m) => m.machineId === "m-desk")!;
const codex = { ...wall.quotas.find((q) => q.provider === "codex")!, machineIds: [desk.machineId] };

function tile(
  machine: Machine,
  quotas: AccountQuota[] = [],
  sessions: SessionRow[] = [],
  work: Record<string, MachineWork> = {},
) {
  return renderToStaticMarkup(
    <QuotaContext.Provider value={{ quotas, now }}>
      <MachineStrip
        machines={[machine]}
        sessions={sessions}
        work={work}
        boardNow={now}
        selectedMachineId={null}
        onSelectMachine={() => {}}
      />
    </QuotaContext.Provider>,
  );
}

describe("machine agent rows", () => {
  test("links accounts by machine, with the full quota and machine tooltips", () => {
    const html = tile(desk, wall.quotas);
    expect(html).toContain('title="workstation · Windows · observer v0.2.0 · idle"');
    const linked = wall.quotas.filter((q) => q.machineIds.includes(desk.machineId));
    for (const q of linked.filter((q) => q.provider !== "antigravity")) {
      expect(html).toContain(`title="${quotaTitle(q, now)}"`);
    }
    // One Antigravity account covers the fleet, so its ring stays off the tiles.
    expect(linked.some((q) => q.provider === "antigravity")).toBe(true);
    expect(html).not.toContain("Anti-G");
    expect(html).not.toContain("Antigravity");
    expect(html).not.toContain("spare@example.com");
    expect(html).toContain("q-low");
    expect(html).toContain("q-warn");
    expect(html).not.toContain("ms-warning");
  });

  test("an agent seen only by its quota shows the lowest readable account, including zero", () => {
    const spent = { ...codex, accountId: "spent", usedPct: 100 };
    for (const quotas of [[codex, spent], [spent, codex]]) {
      const html = tile({ ...desk, coverage: [] }, quotas);
      expect(html.match(/class="ms-agent"/g)).toHaveLength(1);
      expect(html).toContain(quotaTitle(spent, now));
      expect(html).not.toContain(quotaTitle(codex, now));
    }
    const html = tile(desk, [
      { ...spent, resetsAt: now },
      { ...spent, usedPct: null, observedAt: null },
      { ...spent, machineIds: ["elsewhere"] },
      codex,
    ]);
    expect(html).toContain(quotaTitle(codex, now));
    expect(html).not.toContain("q-low");
  });

  test("quota off keeps installed and seen agents but hides empty hook probes", () => {
    const machine = wall.machines.find((m) => m.machineId === "m-rip")!;
    const html = tile(machine, [], wall.sessions.filter((s) => s.machineId !== machine.machineId));
    expect(html).toContain("q-none");
    expect(html).toContain("Claude");
    expect(html).not.toContain("Codex");
    expect(html).not.toContain("Anti-G");
    expect(tile(machine, [], wall.sessions)).toContain('title="Codex: hooks not installed"');
    expect(tile(machine, wall.quotas)).toContain('title="Codex: hooks not installed"');
    const prior = { ...machine.coverage[1], lastEventAt: now - 60_000 };
    expect(tile({ ...machine, coverage: [prior] })).toContain("Codex: hooks not installed");
  });

  test("the tile's color carries busy and idle; the tooltip spells them out", () => {
    const base = "workstation · Windows · observer v0.2.0";
    const busy = tile(desk, [], [], { [desk.machineId]: { working: 3, waiting: 1 } });
    expect(busy).toContain("ms-card busy");
    expect(busy).toContain(`title="${base} · 3 working, 1 waiting on you"`);
    const waiting = tile(desk, [], [], { [desk.machineId]: { working: 0, waiting: 2 } });
    expect(waiting).toContain("ms-card idle");
    expect(waiting).toContain(`title="${base} · 2 waiting on you"`);
    expect(tile(desk)).toContain(`title="${base} · idle"`);
    expect(busy).not.toContain("ms-work");
  });

  test("hook drops and stuck spool entries keep their warning text", () => {
    const cov = desk.coverage[0];
    expect(tile({ ...desk, coverage: [{ ...cov, inboxDropped: 4 }] })).toContain(
      "Claude Code: hooks installed, 4 inbox events dropped",
    );
    expect(tile({ ...desk, coverage: [{ ...cov, spoolBacklog: 2 }] })).toContain(
      "Claude Code: 2 hook events waiting in the observer&#x27;s spool for over a minute",
    );
  });

  test("an unread account is still identified, even on a sleeping machine", () => {
    const unread = { ...codex, observedAt: null, usedPct: null };
    const html = tile(
      { ...desk, connectivity: "unreachable", offlineSilenced: true, lastHeartbeatAt: now - 120_000 },
      [unread],
    );
    expect(html).toContain("ms-card silenced");
    expect(html).toContain("asleep · last heartbeat 2m ago");
    expect(html).toContain("observer v0.2.0");
    expect(html).toContain(quotaTitle(unread, now));
    expect(quotaTitle(unread, now)).toContain("no weekly quota reading yet");
    expect(html).not.toContain("CPU");
  });

  test("an offline machine retains last metrics, heartbeat age and account", () => {
    const html = tile(
      { ...desk, connectivity: "unreachable", lastHeartbeatAt: now - 180_000 },
      [codex],
    );
    expect(html).toContain("ms-card bad");
    expect(html).toContain("offline · last heartbeat 3m ago");
    expect(html).toContain("CPU");
    expect(html).toContain(quotaTitle(codex, now));
    expect(html).not.toContain("ms-work");
  });

  test("an older observer without metrics or coverage still shows sessions", () => {
    const html = tile({ ...desk, metrics: null, coverage: [] }, [], wall.sessions);
    expect(html).toContain("no metrics");
    expect(html).toContain("Claude");
    expect(html).toContain("Codex");
    expect(html).not.toContain("ms-warning");
  });
});

