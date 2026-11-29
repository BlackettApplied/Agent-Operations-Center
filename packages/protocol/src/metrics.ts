/**
 * Machine utilization history: the read API the dashboard uses.
 *
 * GET /api/v1/metrics/machines/:machineId?range=24h|7d|30d&tz=<IANA zone>  -> MachineMetricsHistory
 * GET /api/v1/metrics/fleet?range=24h|7d|30d&tz=<IANA zone>                -> FleetMetrics
 *
 * Both need the owner session (same auth as the wall). History starts when the server first
 * recorded the machine (no backfill). The server samples each machine once per observer snapshot
 * (~10 s) into 1-minute buckets and answers from those.
 *
 * "Busy" means at least one agent was working on that machine, counted the way the wall counts it.
 * Shares are of samples, so "71% of busy time" means 71% of the busy samples.
 */

import type { QuotaProvider } from "../generated/index";

export type MetricsRange = "24h" | "7d" | "30d";

/** Bucket width per range: at most ~360 points per series. */
export const METRICS_RANGE_STEP_SEC: Record<MetricsRange, number> = {
  "24h": 300,
  "7d": 1800,
  "30d": 7200,
};

export const METRICS_RANGE_MS: Record<MetricsRange, number> = {
  "24h": 24 * 3600_000,
  "7d": 7 * 24 * 3600_000,
  "30d": 30 * 24 * 3600_000,
};

/** At or above this a resource counts as saturated (matches the panel's red threshold). */
export const SATURATED_PCT = 92;
/** At or above this a resource counts as warm (the panel's amber threshold). */
export const WARM_PCT = 80;
/** A bucket (or typical-day hour) is saturated when this share of it was at/above SATURATED_PCT. */
export const SATURATED_SHARE = 50;
/** ...and warm from this share. */
export const WARM_SHARE = 20;

/**
 * One time bucket. Buckets with no samples (machine off, observer down, before recording) are
 * omitted, so a missing step is a gap, never a zero. Percentages are 0-100. A null field means
 * the machine did not report that metric in this bucket (older observer, no GPU).
 */
export interface MetricsPoint {
  /** Bucket start, epoch ms. */
  t: number;
  samples: number;
  cpuAvg: number | null;
  cpuMax: number | null;
  /** Busiest single core, max over the bucket. */
  coreMax: number | null;
  memPctAvg: number | null;
  memPctMax: number | null;
  swapUsedMaxMb: number | null;
  gpuAvg: number | null;
  gpuMax: number | null;
  vramPctMax: number | null;
  /** Share (0-100) of this bucket's samples at or above SATURATED_PCT, per resource. The rug
   *  marks a bucket saturated at >= 50% and warm at >= 20% (same rule as the typical-day cells). */
  cpuSatPct: number | null;
  memSatPct: number | null;
  gpuSatPct: number | null;
  workingAvg: number;
  workingMax: number;
  /** Agents waiting on the owner (Needs you + Your move). */
  waitingAvg: number;
  waitingMax: number;
}

export type MetricsVerdict =
  | "cpu_bound"
  | "gpu_bound"
  | "ram_tight"
  | "running_warm"
  | "headroom"
  | "underused"
  | "collecting";

export interface MetricsSummary {
  verdict: MetricsVerdict;
  /** Short label for the chip: "CPU-bound", "RAM-tight", "Running warm", "Headroom", ... */
  label: string;
  /** The claim with its evidence: "CPU at or above 92% for 71% of busy time (27 of 38 busy h)". */
  sentence: string;
  /** Hours with samples / with at least one agent working. */
  onlineHours: number;
  busyHours: number;
  /** Share (0-100) of busy samples at or above SATURATED_PCT. Null when no busy samples. */
  cpuSatBusyPct: number | null;
  memSatBusyPct: number | null;
  gpuSatBusyPct: number | null;
  /** Share (0-100) of busy samples at or above WARM_PCT. */
  cpuWarmBusyPct: number | null;
  /** Averages and peaks over all samples in range. */
  cpuAvg: number | null;
  cpuMax: number | null;
  memPctAvg: number | null;
  memPctMax: number | null;
  memTotalMb: number | null;
  swapUsedMaxMb: number | null;
  swapTotalMb: number | null;
  gpuAvg: number | null;
  gpuMax: number | null;
  vramTotalMb: number | null;
  /** Latest reported GPU model, if any (also when the machine is offline). */
  gpuName: string | null;
  /** Agent-hours worked / spent waiting on the owner in range. */
  agentHours: number;
  waitingHours: number;
  workingAvg: number;
  workingPeak: number;
  diskFreeMinMb: number | null;
  diskFreeLatestMb: number | null;
  /** Least-squares slope over the last 7 days (whatever the range); negative means filling up.
   *  Null with < 2 days of disk readings. */
  diskTrendMbPerDay: number | null;
  /** First sample ever recorded for this machine (epoch ms), null if none yet. */
  recordingSince: number | null;
}

/** "Typical day" cell: one per hour of the viewer's day (tz param), across the range. */
export interface HourCell {
  hour: number;
  /** off: no samples. idle: busy < 10% of samples. busy: headroom. warm / saturated: by the
   *  highest of the CPU/RAM/GPU saturated shares among busy samples (>= 20% warm, >= 50% saturated). */
  state: "off" | "idle" | "busy" | "warm" | "saturated";
  busyPct: number;
  satPct: number;
}

export interface MachineMetricsHistory {
  machineId: string;
  range: MetricsRange;
  stepSec: number;
  from: number;
  to: number;
  summary: MetricsSummary;
  points: MetricsPoint[];
  hours: HourCell[];
}

export interface FleetMachineMetrics {
  machineId: string;
  name: string;
  summary: MetricsSummary;
  hours: HourCell[];
}

/** Fleet-wide agents per bucket (sums across machines). */
export interface FleetAgentsPoint {
  t: number;
  workingAvg: number;
  workingMax: number;
  waitingAvg: number;
}

export interface FleetMetrics {
  range: MetricsRange;
  stepSec: number;
  from: number;
  to: number;
  recordingSince: number | null;
  /** Most constrained first (verdict severity, then saturated share). */
  machines: FleetMachineMetrics[];
  agents: FleetAgentsPoint[];
}

/**
 * Weekly usage quota history per agent account (per pool, for an account with several).
 *
 * GET /api/v1/metrics/quotas?range=24h|7d|30d  -> QuotaHistory
 *
 * Each point is the highest weekly share used reported in that bucket (a weekly reset shows as
 * a drop). Buckets with no new reading are absent.
 */
export interface QuotaHistoryPoint {
  /** Bucket start, epoch ms. */
  at: number;
  usedPct: number;
}

export interface QuotaHistoryAccount {
  provider: QuotaProvider;
  account: string;
  /** Which of the account's weekly quotas (Antigravity: `gemini`, `3p`); null when it has one. */
  pool: string | null;
  label: string | null;
  points: QuotaHistoryPoint[];
}

export interface QuotaHistory {
  range: MetricsRange;
  stepSec: number;
  accounts: QuotaHistoryAccount[];
}
