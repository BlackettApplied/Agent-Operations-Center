#!/usr/bin/env bun
/** Run against a migrated development database. All test writes roll back. */
import assert from "node:assert/strict";
import { eq } from "drizzle-orm";
import { db, sql } from "../src/db";
import { machines } from "../src/db/schema";
import { cleanReadings, recordQuotas, retireMissingLogins, wallQuotas } from "../src/quota/store";

const rollback = new Error("rollback");
try {
  await db.transaction(async (tx) => {
    const [a, b] = [crypto.randomUUID(), crypto.randomUUID()] as const;
    await tx.insert(machines).values([a, b].map((id) => ({
      id, alias: "fixture", role: "collector" as const, os: "linux", connectivity: "online",
    })));
    const account = crypto.randomUUID().replaceAll("-", "");
    const now = new Date();
    const first = new Date(now.getTime() - 60_000);
    const report = async (id: string, observed: Date | null, signedOut = false, at = now) => {
      const readings = cleanReadings([{
        account, provider: "codex", used_pct: observed ? 35 : null, observed_at: observed?.toISOString(),
        signed_out: signedOut, login_expires_at: id === b ? first.toISOString() : null,
      }], at);
      await recordQuotas(tx, id, readings, at, "collector");
    };
    const health = async () => (await wallQuotas(tx)).find((q) => q.account === account)!;
    await report(a, first);
    await report(b, now);
    await report(b, null, true);
    const best = await health();
    assert.equal(best.collectorId, a);
    assert.equal(best.collectedAt, first.getTime());
    assert.equal(best.signedOut, false);
    assert.equal(best.loginExpiresAt, null);
    assert.equal(best.observedAt, now.getTime());

    await report(b, now);
    // Both logins are in the three-day warning window. Only b is expired.
    const [expiring] = cleanReadings([{
      account, provider: "codex", login_expires_at: new Date(now.getTime() + 3600000).toISOString(),
    }], now);
    await recordQuotas(tx, a, [expiring!], now, "collector");
    assert.equal((await health()).collectorId, a);
    await tx.update(machines).set({ connectivity: "unreachable" }).where(eq(machines.id, a));
    assert.equal((await health()).collectorId, b);
    await retireMissingLogins(tx, b, []);
    assert.equal((await health()).collectorId, a);
    const future = new Date(now.getTime() + 86400000);
    for (const at of [now, new Date(now.getTime() + 3600000)]) {
      await report(a, future, false, at);
      assert.equal((await health()).collectedAt, first.getTime());
    }
    await report(a, now);
    assert.equal((await health()).collectedAt, now.getTime());
    await retireMissingLogins(tx, a, []);
    assert.equal((await health()).collectorId, null);
    assert.equal((await health()).usedPct, 35);
    throw rollback;
  });
} catch (e) {
  if (e !== rollback) throw e;
  // Exercise opposite folder orders in simultaneous transactions. Each
  // collector rolls back its own writes so the other can acquire the rows.
  const now = new Date();
  const pair = cleanReadings([1, 2].map(() => ({
    account: crypto.randomUUID().replaceAll("-", ""), provider: "codex",
    observed_at: now.toISOString(), used_pct: 10,
  })), now);
  await Promise.all([pair, [...pair].reverse()].map(async (readings) => {
    const id = crypto.randomUUID();
    await assert.rejects(db.transaction(async (tx) => {
      await tx.insert(machines).values({ id, alias: "fixture", role: "collector", os: "linux" });
      await recordQuotas(tx, id, readings, now, "collector");
      assert.equal((await wallQuotas(tx)).filter((q) => q.collectorId === id).length, 2);
      throw rollback;
    }), (err) => err === rollback);
  }));
  console.log("Verified overlapping collectors, login selection and observation freshness.");
} finally {
  await sql.end();
}
