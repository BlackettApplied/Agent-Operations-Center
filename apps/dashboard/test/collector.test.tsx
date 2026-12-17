import { expect, test } from "bun:test";
import type { AccountQuota, Collector } from "@aoc/protocol";
import { renderToStaticMarkup } from "react-dom/server";
import { AccountStrip } from "../src/components/Quota";
import { createFixtureBundle } from "../src/fixtures/wallFixtures";

const now = 1_800_000_000_000;
const account = createFixtureBundle("attention", now).snapshot.quotas[0]!;
const collector: Collector = {
  name: "Collector", machineId: "c", lastHeartbeatAt: now, connectivity: "online", observerVersion: null,
};

function card(fields: Partial<AccountQuota>, collectors = [collector]) {
  return renderToStaticMarkup(
    <AccountStrip boardNow={now} collectors={collectors}
      quotas={[{ ...account, machineIds: [], collectorId: "c", collectedAt: now, ...fields }]} />,
  );
}

test("uses collector age even if the machine figure is newer, keeping unsigned tiles dashed", () => {
  const stale = now - 30 * 60_000;
  expect(card({ collectedAt: stale + 1 })).not.toContain("acct-warning");
  expect(card({ collectedAt: stale, observedAt: now })).toContain("No collector reading in 30 min");
  expect(card({ collectedAt: null, collectorSince: stale })).toContain("No collector reading");
  expect(card({})).toContain("acct-card idle");
  expect(card({ collectorId: null, collectedAt: stale })).not.toContain("acct-warning");
});

test("warns three days before expiry, then asks for sign-in on expiry or logout", () => {
  const end = now + 3 * 86_400_000;
  expect(card({ loginExpiresAt: end + 1 })).not.toContain("acct-warning");
  expect(card({ loginExpiresAt: end })).toContain("Login ends within 3 days");
  expect(card({ loginExpiresAt: now })).toContain("Sign in again");
  expect(card({ signedOut: true, loginExpiresAt: end })).toContain("Sign in again");
  expect(card({ signedOut: true, loginExpiresAt: end })).not.toContain("Login ends");
});

test("warns only for this account's offline collector", () => {
  const down = { ...collector, connectivity: "unreachable" as const };
  expect(card({}, [{ ...down, machineId: "other" }, collector])).not.toContain("Collector offline");
  expect(card({}, [down, { ...collector, machineId: "other" }])).toContain("Collector offline");
});
