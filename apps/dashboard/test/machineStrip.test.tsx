import { describe, expect, test } from "bun:test";
import type { AccountQuota, Machine, SessionRow } from "@aoc/protocol";
import { renderToStaticMarkup } from "react-dom/server";
import { AccountsSection, type MachineWork, MachineStrip } from "../src/components/MachinePanel";
import { QuotaAlertRow } from "../src/components/WallRows";
import { AccountStrip, barTitle, QuotaContext, quotaTitle, shortLeft } from "../src/components/Quota";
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

describe("machine quota bars and warnings", () => {
  test("three bars in a fixed order: Claude, Codex, Antigravity, with every account in the tooltip", () => {
    const html = tile(desk, wall.quotas);
    expect(html).toContain('title="workstation · Windows · observer v0.2.0 · idle"');
    const bars = html.match(/class="q-bar [^"]*"/g)!;
    expect(bars).toHaveLength(3);
    expect(bars[0]).toContain("q-low");
    expect(bars[1]).toContain("q-warn");
    const linked = wall.quotas.filter((q) => q.machineIds.includes(desk.machineId));
    for (const q of linked) {
      if (q.provider === "antigravity" && q.pool !== "gemini") continue;
      expect(html).toContain(barTitle(q.provider, q, now));
    }
    expect(html).not.toContain("spare@example.com");
    expect(html).not.toContain("ms-warning");
    expect(html).toContain('title="Claude 3%\nCodex 22%\nAntigravity 54%"');
  });

  test("a bar shows the lowest readable account, including zero; missing agents keep their slot", () => {
    const spent = { ...codex, accountId: "spent", usedPct: 100 };
    for (const quotas of [[codex, spent], [spent, codex]]) {
      const html = tile({ ...desk, coverage: [] }, quotas);
      const bars = html.match(/class="q-bar [^"]*"/g)!;
      expect(bars).toEqual(['class="q-bar q-absent"', 'class="q-bar q-low"', 'class="q-bar q-absent"']);
      expect(html).toContain(barTitle("codex", spent, now));
      expect(html).toContain("Claude Code: no account on this machine");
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

  test("quota off shows no bars but keeps hook warnings for agents seen on the machine", () => {
    const machine = wall.machines.find((m) => m.machineId === "m-rip")!;
    const quiet = tile(machine, [], wall.sessions.filter((s) => s.machineId !== machine.machineId));
    expect(quiet).not.toContain("q-bars");
    expect(quiet).not.toContain("hooks not installed");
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
    expect(html).not.toContain("C <b>");
  });

  test("a plan's 5-hour limit shows next to its week while it is in use", () => {
    const busy = (usedPct: number, resetsAt: number | null = now + 3_600_000) => ({ ...codex, observedAt: now - 60_000, short: { kind: "5h", usedPct, resetsAt } });
    const card = (q: AccountQuota) => renderToStaticMarkup(<AccountStrip quotas={[q]} boardNow={now} />);
    expect(card(busy(52))).toContain('<span class="ms-stat ok"><b>5h 48%</b></span>');
    expect(card(busy(92))).toContain('<span class="ms-stat high"><b>5h 8%</b></span>');
    expect(quotaTitle(busy(52), now)).toMatch(/ · 5h 48% left, resets [^·]+ · as of /);
    // Not in use, already reset, read too long ago, or a plan without one.
    for (const q of [busy(0, null), busy(80, now - 1), { ...busy(80), observedAt: now - 7 * 3_600_000 }, codex]) {
      expect(shortLeft(q, now)).toBeNull();
      expect(card(q)).not.toContain("5h");
    }
  });

  test("an offline machine retains last metrics, heartbeat age and account", () => {
    const html = tile(
      { ...desk, connectivity: "unreachable", lastHeartbeatAt: now - 180_000 },
      [codex],
    );
    expect(html).toContain("ms-card bad");
    expect(html).toContain("offline · last heartbeat 3m ago");
    expect(html).toContain("C <b>");
    expect(html).toContain(quotaTitle(codex, now));
    expect(html).not.toContain("ms-work");
  });

  test("an older observer without metrics or coverage shows neither bars nor warnings", () => {
    const html = tile({ ...desk, metrics: null, coverage: [] }, [], wall.sessions);
    expect(html).toContain("no metrics");
    expect(html).not.toContain("q-bars");
    expect(html).not.toContain("ms-warning");
  });
});

describe("account switching", () => {
  const panel = (machine: Machine) => renderToStaticMarkup(
    <QuotaContext.Provider value={{ quotas: wall.quotas, now }}>
      <AccountsSection machine={machine} now={now} />
    </QuotaContext.Provider>,
  );

  test("only the details show switches, labels, and the command to resume", () => {
    expect(panel({ ...desk, accounts: undefined })).toBe("");
    expect(panel(desk)).toContain("spare@example.com → work@example.com · account ran low");
    expect(panel(desk)).toContain("build@example.com → work@example.com · week resets sooner");
    expect(panel(desk)).toContain("switching on");
    expect(tile(desk, wall.quotas)).not.toContain("switching on");
    expect(tile(desk, wall.quotas)).not.toContain("account ran low");
    const paused = panel(wall.machines.find(m => m.machineId === "m-mbp")!);
    expect(paused).toContain("paused by hand");
    expect(paused).toContain("aoc accounts auto on claude");
  });

  test("a missing or expiring login shares the hook warning and is readable in the panel", () => {
    const mini = wall.machines.find(m => m.machineId === "m-mini")!;
    const account = mini.accounts![0];
    expect(panel(mini)).toContain("work@example.com · login needed\nrun aoc accounts add codex");
    const both = tile({ ...wall.machines[1], accounts: [account] }, wall.quotas);
    expect(both.match(/class="ms-warning /g)).toHaveLength(1);
    expect(both).toContain("Codex: hooks not installed\nwork@example.com · login needed");
    expect(both).toContain("run aoc accounts add codex");
    const expiring = { ...account, missing: [], expiring: account.missing };
    expect(tile({ ...mini, accounts: [expiring] }, wall.quotas)).toContain("login expires within 3 days");
    for (const automation of ["off", "paused_by_hand"] as const) {
      expect(tile({ ...mini, accounts: [{ ...expiring, automation }] }, wall.quotas)).not.toContain("accounts add");
    }
  });

  test("all-out row includes the next reset, unread count and possible billing without a Connect action", () => {
    const row = renderToStaticMarkup(<QuotaAlertRow alert={wall.quotaAlerts![0]} now={now} />);
    expect(row).toContain("All Claude accounts are nearly out");
    expect(row).toContain("work@example.com resets");
    expect(row).toContain("read 2 accounts");
    expect(row).toContain("Extra usage can bill on: workstation, buildbox");
    expect(row).not.toContain("Connect");
  });
});
