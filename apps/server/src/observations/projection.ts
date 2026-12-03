/**
 * `GET /api/v1/observations` (M6.5): a filtered projection of the wall snapshot for the
 * Backplane Exchange router. Machine aggregates only (Exchange spec 02 §3).
 *
 * Built by allowlist: every output field is copied by name from `Machine`/`MachineMetrics`, and
 * sessions contribute nothing but counts. No project, branch, topic, prompt, message, title,
 * evidence or path can reach the output, whatever the wall snapshot carries.
 */
import type {
  MachineObservation,
  ObservationsResponse,
  WallSnapshot,
} from "@aoc/protocol";

export function projectObservations(
  snapshot: Pick<WallSnapshot, "serverTime" | "machines" | "sessions">,
  machineFilter?: string | null,
): ObservationsResponse {
  const machines: MachineObservation[] = [];
  for (const m of snapshot.machines) {
    if (machineFilter && m.machineId !== machineFilter) continue;
    const sessions = { working: 0, waiting: 0, idle: 0, unknown: 0 };
    for (const s of snapshot.sessions) {
      if (s.machineId !== m.machineId) continue;
      switch (s.state) {
        case "working":
          sessions.working += 1;
          break;
        case "needs_you":
        case "your_move":
          sessions.waiting += 1;
          break;
        case "idle":
          sessions.idle += 1;
          break;
        case "unknown":
          sessions.unknown += 1;
          break;
        // `finished` headless runs are over: not counted, as on the wall.
      }
    }
    const metrics = m.metrics
      ? {
          cpuPct: m.metrics.cpuPct,
          coreMaxPct: m.metrics.coreMaxPct,
          memUsedMb: m.metrics.memUsedMb,
          memTotalMb: m.metrics.memTotalMb,
          gpuPct: m.metrics.gpuPct,
          at: m.metrics.at,
        }
      : null;
    machines.push({
      machineId: m.machineId,
      name: m.name,
      connectivity: m.connectivity,
      lastHeartbeatAt: m.lastHeartbeatAt,
      observerVersion: m.observerVersion,
      sessionCount: m.sessionCount,
      sessions,
      activity: m.connectivity !== "online" ? "unknown" : sessions.working > 0 ? "busy" : "idle",
      metrics,
    });
  }
  return { observedAt: snapshot.serverTime, machines };
}
