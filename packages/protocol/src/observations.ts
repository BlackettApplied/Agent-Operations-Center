/**
 * Machine observations for the Backplane Exchange router (M6.5; Exchange spec 02 §3).
 *
 * GET /api/v1/observations[?machine=<AOC machine id>]  -> ObservationsResponse
 *
 * Auth: the AOC service bearer token, which grants this route and nothing else. Owner sessions
 * and observer credentials do not grant it.
 *
 * Machine aggregates only: no per-session data, no project, branch, topic, prompt, message,
 * title or path. Times are server-clock epoch milliseconds.
 */

import type { MachineConnectivity } from "../generated/index";

export interface ObservationsResponse {
  /** Server time when this projection was built. */
  observedAt: number;
  machines: MachineObservation[];
}

export interface MachineObservation {
  machineId: string;
  name: string;
  /** `online`, `stale` (30 s without a snapshot) or `unreachable` (60 s). */
  connectivity: MachineConnectivity;
  lastHeartbeatAt: number;
  observerVersion: string | null;
  /** Active (not ended, not finished) agent sessions on the machine. */
  sessionCount: number;
  /** How those sessions split by state. Counts only. */
  sessions: MachineSessionSummary;
  /** `busy`: at least one agent is mid-turn; `idle`: none is; `unknown`: the machine is not reporting. */
  activity: "busy" | "idle" | "unknown";
  metrics: MachineObservationMetrics | null;
}

export interface MachineSessionSummary {
  working: number;
  /** Waiting on the owner (Needs you or Your move). */
  waiting: number;
  idle: number;
  /** Not observed (adapter coverage gap). */
  unknown: number;
}

export interface MachineObservationMetrics {
  cpuPct: number;
  coreMaxPct: number | null;
  memUsedMb: number;
  memTotalMb: number;
  gpuPct: number | null;
  /** When the observer sampled these. */
  at: number;
}
