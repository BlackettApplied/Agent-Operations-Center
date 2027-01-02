import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { AccountsSection, MachineStrip } from "../src/components/MachinePanel";
import { AccountStrip, QuotaContext, quotaTitle, type WallQuota } from "../src/components/Quota";
import { SessionRowView } from "../src/components/WallRows";
import { AccountValue, accountBandId } from "../src/components/metrics/AccountValue";
import { createAccountsUsageFixture, createQuotaHistoryFixture } from "../src/fixtures/metricsFixtures";
import { createFixtureBundle } from "../src/fixtures/wallFixtures";
import { quotaProviderLabel } from "../src/lib/format";

const now = 1_800_000_000_000;
const wall = createFixtureBundle("attention", now).snapshot;
const thread = wall.sessions.find(s => s.provider === "grok")!;
const machine = wall.machines.find(m => m.machineId === thread.machineId)!;
const grok = wall.quotas.find(q => q.provider === "grok")!;

test("the live thread names Grok and explains message availability", () => {
  expect(thread.state).toBe("working");
  const row = renderToStaticMarkup(
    <SessionRowView session={thread} machine={machine} gap={undefined} boardNow={now} />
  );
  expect(row).toContain('data-provider="grok"');
  expect(row).toContain("Grok threads cannot receive AOC messages yet");
  expect(row).not.toContain("Codex");
});

function strip(quotas: WallQuota[], active = false) {
  const probe = { ...machine.coverage.find(c => c.provider === "grok")!, hooksInstalled: false, lastEventAt: null };
  return renderToStaticMarkup(
    <QuotaContext.Provider value={{ quotas, now }}>
      <MachineStrip machines={[{ ...machine, coverage: [probe] }]} sessions={active ? [thread] : []}
        work={{}} boardNow={now} selectedMachineId={null} onSelectMachine={() => {}} />
    </QuotaContext.Provider>
  );
}

test("only machines with Grok show its meter or hook warning", () => {
  const others = wall.quotas.filter(q => q.provider !== "grok");
  expect(strip(others)).not.toContain("Grok");
  expect(strip([], true)).toContain("Grok: hooks not installed");
  const html = strip(wall.quotas);
  expect(html.match(/class="q-bar /g)).toHaveLength(4);
  expect(html).toContain("Grok 62%");
  expect(html).toContain("Grok: hooks not installed");
  expect(html).toContain("62% of the weekly quota left (38% used)");
  expect(html).toContain("resets");
});

test("the machine names the Grok account without offering switching", () => {
  const html = renderToStaticMarkup(
    <QuotaContext.Provider value={{ quotas: [grok], now }}>
      <AccountsSection machine={{ ...machine, accounts: undefined }} now={now} />
    </QuotaContext.Provider>
  );
  expect(html).toContain("Grok");
  expect(html).toContain("Primary · Ultra");
  expect(html).not.toContain("switching");
  expect(html).not.toContain("aoc accounts");
});

test("a monthly reading has its own meter, reset and collector warning without weekly pace", () => {
  const month = { kind: "month", usedPct: 28, resetsAt: now + 14 * 86_400_000 };
  const q = { ...grok, usedPct: null, resetsAt: null, month };
  const card = renderToStaticMarkup(<AccountStrip quotas={[q]} collectors={wall.collectors} boardNow={now} />);
  expect(card).toContain("Grok · Monthly");
  expect(card).toContain("72% of the monthly quota left");
  expect(card).toContain("resets");
  expect(card).toContain("Sign in again");
  expect(card).not.toContain("week");
  expect(strip([q])).toContain("Grok monthly 72%");
  expect(quotaTitle({ ...q, month: { ...month, resetsAt: now } }, now)).toContain("monthly quota reset");
  expect(quotaProviderLabel("grok", "month")).toBe("Grok · Monthly");
});

test("quota history and per-account value share the Grok account, including unpriced tokens", () => {
  const history = createQuotaHistoryFixture("7d", now).accounts.find(a => a.provider === "grok")!;
  expect(history.account).toBe(grok.account);
  expect(history.points.at(-1)?.usedPct).toBeCloseTo(grok.usedPct!, 0);
  const usage = createAccountsUsageFixture(8, now);
  const account = usage.accounts.find(a => a.provider === "grok")!;
  expect(account.account).toBe(grok.account);
  expect(account.windows.at(-1)?.unpricedTokens).toBe(2_500_000);
  const html = renderToStaticMarkup(<AccountValue usage={{ ...usage, accounts: [account] }} now={now} />);
  expect(html).toContain(accountBandId("grok", grok.account));
  expect(html).toContain("Grok");
  expect(html).toContain("Ultra");
  expect(html).toContain("grok-4.6");
  expect(html.replace(/<[^>]+>/g, "")).toContain("≥$64");
  expect(html).toContain("grok-preview");
  expect(html).toContain("no price");
});
