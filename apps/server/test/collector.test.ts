import { afterEach, expect, test } from "bun:test";
import { db } from "../src/db";
import { machines, observerRegistrations } from "../src/db/schema";
import { projectObservations } from "../src/observations/projection";
import { alertsFrom } from "../src/push/notifier";
import { loadApp, realWallBuilder } from "./helpers";

const app = await loadApp();
const original = db.transaction;
afterEach(() => {
  db.transaction = original;
  delete process.env.AOC_QUOTA;
});

test("the collector revoke route requires the owner", async () => {
  const response = await app.request("/api/v1/admin/collectors/unknown/revoke", { method: "POST" });
  expect(response.status).toBe(401);
});

test("collector health is separate from machines, missing alerts and Exchange, even with no machines", async () => {
  process.env.AOC_QUOTA = "off";
  const now = new Date();
  const collector = {
    id: "collector", alias: "accounts", role: "collector", connectivity: "unreachable",
    lastHeartbeatAt: now, observerVersion: "1.0", latestSnapshot: { coverage: [{ hooks_installed: false }] },
  };
  const machine = { id: "machine", alias: "desk", role: "machine", connectivity: "online", createdAt: now, lastHeartbeatAt: now };
  for (const rows of [[collector], [machine, collector]]) {
    const tx = {
      select: () => ({
        from: (table: unknown) => ({
          where: () => {
            if (table === observerRegistrations) return rows.map((r) => ({ machineId: r.id }));
            if (table === machines) return { orderBy: () => rows };
            return [];
          },
          innerJoin: () => ({ where: () => ({ orderBy: () => ({ limit: () => [] }) }) }),
          // The workspace names are read whole.
          map: () => [],
        }),
      }),
    };
    db.transaction = (async (fn: (tx: unknown) => Promise<unknown>) => fn(tx)) as typeof db.transaction;
    const wall = await realWallBuilder();
    const ids = rows.length === 1 ? [] : ["machine"];
    expect(wall.collectors).toEqual([{
      machineId: "collector", name: "accounts", connectivity: "unreachable",
      lastHeartbeatAt: now.getTime(), observerVersion: "1.0",
    }]);
    expect(wall.machines.map((m) => m.machineId)).toEqual(ids);
    expect(wall.header).toMatchObject({ machinesTotal: ids.length, machinesMissing: 0, missingMachineIds: [] });
    expect(wall.coverage).toEqual([]);
    expect(alertsFrom(wall)).toEqual([]);
    expect(projectObservations(wall).machines.map((m) => m.machineId)).toEqual(ids);
  }
});
