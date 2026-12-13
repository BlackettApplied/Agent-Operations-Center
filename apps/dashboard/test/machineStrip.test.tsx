import { describe, expect, test } from "bun:test";
import type { AccountQuota, Machine, SessionRow } from "@aoc/protocol";
import { renderToStaticMarkup } from "react-dom/server";
import { MachineStrip } from "../src/components/MachinePanel";
import { QuotaContext, quotaTitle, accountShortName } from "../src/components/Quota";
import { createFixtureBundle } from "../src/fixtures/wallFixtures";

const now = 1_800_000_000_000;
const wall = createFixtureBundle("attention", now).snapshot;
const desk = wall.machines.find((m) => m.machineId === "m-desk")!;
const gemini = wall.quotas.find((q) => q.pool === "gemini")!;

function tile(machine: Machine, quotas: AccountQuota[] = [], sessions: SessionRow[] = []) {
  return renderToStaticMarkup(
    <QuotaContext.Provider value={{ quotas, now }}>
      <MachineStrip
        machines={[machine]}
        sessions={sessions}
        work={{}}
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
    expect(html).toContain('title="workstation · Windows · observer v0.2.0"');
    for (const q of wall.quotas.filter((q) => q.machineIds.includes(desk.machineId))) {
      expect(html).toContain(`title="${quotaTitle(q, now)}"`);
    }
    expect(html).not.toContain("spare@example.com");
    expect(html).toContain("q-low");
    expect(html).toContain("q-warn");
    expect(html).toContain("q-ok");
    expect(html).not.toContain("ms-warning");
  });

  test("a quota-only agent shows the lowest readable pool, including zero", () => {
    const spent = { ...gemini, pool: "3p", usedPct: 100 };
    for (const quotas of [[gemini, spent], [spent, gemini]]) {
      const html = tile({ ...desk, coverage: [] }, quotas);
      expect(html.match(/class="ms-agent"/g)).toHaveLength(1);
      expect(html).toContain(quotaTitle(spent, now));
      expect(html).not.toContain(quotaTitle(gemini, now));
    }
    const html = tile(desk, [
      { ...spent, resetsAt: now },
      { ...spent, usedPct: null, observedAt: null },
      { ...spent, machineIds: ["elsewhere"] },
      gemini,
    ]);
    expect(html).toContain(quotaTitle(gemini, now));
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
    const html = tile(
      { ...desk, connectivity: "unreachable", offlineSilenced: true, lastHeartbeatAt: now - 120_000 },
      [{ ...gemini, observedAt: null, usedPct: null }],
    );
    expect(html).toContain("asleep");
    expect(html).toContain("2m ago");
    expect(html).toContain(">v0.2.0<");
    expect(html).toContain("work@example.com (Antigravity · Gemini): signed in; no weekly quota reading yet");
    expect(html).not.toContain("CPU");
  });

  test("an offline machine retains last metrics, heartbeat age and account", () => {
    const html = tile(
      { ...desk, connectivity: "unreachable", lastHeartbeatAt: now - 180_000 },
      [gemini],
    );
    expect(html).toContain("off · 3m");
    expect(html).toContain(">v0.2.0<");
    expect(html).toContain("CPU");
    expect(html).toContain(quotaTitle(gemini, now));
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

describe("accountShortName", () => {
  test("uses the shortest part that tells accounts apart", () => {
    expect(accountShortName("work@example.com", ["work@example.com", "spare@example.com"])).toBe("work");
    // Same name before the @: the domain tells them apart.
    const shared = ["me@example.com", "me@mail.test"];
    expect(accountShortName("me@example.com", shared)).toBe("example");
    expect(accountShortName("me@mail.test", shared)).toBe("mail");
    // Neither part is unique: the whole label.
    expect(accountShortName("me@example.com", ["me@example.com", "me@example.org"])).toBe("me@example.com");
    // The same account listed twice (two providers) is still one account.
    expect(accountShortName("me@example.com", ["me@example.com", "me@example.com"])).toBe("me");
    expect(accountShortName("no-email-label", [])).toBe("no-email-label");
    // Both parts unique: the shorter, so the tile doesn't cut it off.
    const real = ["name@company.com", "namesurname@mail.com"];
    expect(accountShortName("namesurname@mail.com", real)).toBe("mail");
    expect(accountShortName("name@company.com", real)).toBe("name");
  });
});
