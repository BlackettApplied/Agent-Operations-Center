/**
 * Server entry point: builds the app (`./app`), then runs the startup sequence and serves.
 * Tests import `./app` directly, which has no startup side effects.
 */
import { existsSync } from "node:fs";
import { isDevNoAuthEnabled, initOwnerBootstrap } from "./auth/owner";
import { runStartupMigrations } from "./db/migrate";
import { app, audience, dashboardDir, dashboardIndexPath, hostname, port } from "./app";
import { startExchange } from "./exchange/service";
import { startNudges } from "./messages/nudges";
import { startMetrics } from "./metrics/store";
import { startPriceRefresher } from "./usage/pricing";
import { runConnectivityAndAgingSweep } from "./projection/engine";
import { createConsultationPusher, ensureRunning as ensurePushNotifier } from "./push/notifier";
import { quotaEnabled } from "./quota/config";
import { startPlanning } from "./quota/planning";
import { runtime } from "./state/runtime";
import { wallBroadcaster } from "./wall/sse";

// Startup sequence: migrations -> owner password bootstrap -> activity hydration -> 1 s sweep
await runStartupMigrations();
await initOwnerBootstrap();
await runtime.hydrateActivityFromDb().catch((err) => {
  console.error("[aoc-server] Failed to hydrate activity buckets:", err);
});

ensurePushNotifier();
startMetrics();
startPlanning();
startPriceRefresher();
startNudges();
const exchangeOn = startExchange(() => wallBroadcaster.notifyChange(), createConsultationPusher().offer);

let sweeping = false;
setInterval(async () => {
  if (sweeping) return;
  sweeping = true;
  try {
    const changed = await runConnectivityAndAgingSweep();
    if (changed) {
      wallBroadcaster.notifyChange();
    }
  } catch (err) {
    console.error("[aoc-server] Sweep error:", err);
  } finally {
    sweeping = false;
  }
}, 1_000);

console.log(
  `[aoc-server] listening on http://${hostname}:${port} (audience=${audience}, streamId=${runtime.streamId}, devNoAuth=${isDevNoAuthEnabled()}, dashboard=${existsSync(dashboardIndexPath) ? dashboardDir : "disabled"}, exchange=${exchangeOn ? "on" : "off"}, quota=${quotaEnabled() ? "on" : "off"})`,
);

export default {
  port,
  hostname,
  idleTimeout: 0,
  fetch: app.fetch,
};
