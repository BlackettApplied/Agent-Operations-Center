/**
 * Machine utilization history (`packages/protocol/src/metrics.ts` is the read contract).
 *
 * Recording happens on snapshot ingest, inside the snapshot's transaction: every accepted
 * observer snapshot (~10 s) is one sample of that machine's host metrics, paired with how many
 * agents are working / waiting on it as the wall counts them. The counts come from a per-machine
 * cache that a 10 s tick refreshes from one wall build, so they are at most seconds old. The same
 * tick records fleet-wide simultaneous totals into `fleet_metric_minutes`.
 *
 * Samples fold into 1-minute rows (`machine_metric_minutes`) keeping sums, peaks and counts of
 * samples over the warm / saturated thresholds, overall and while busy, so shares stay exact at
 * any resolution. Durations are sample-weighted (samples x the 10 s cadence): a minute with one
 * sample counts 10 s, not a minute.
 */
import {
  METRICS_RANGE_MS,
  METRICS_RANGE_STEP_SEC,
  SATURATED_PCT,
  SATURATED_SHARE,
  WARM_PCT,
  WARM_SHARE,
  type FleetAgentsPoint,
  type FleetMachineMetrics,
  type FleetMetrics,
  type HourCell,
  type MachineMetricsHistory,
  type MetricsPoint,
  type MetricsRange,
  type MetricsSummary,
  type MetricsVerdict,
  type TelemetrySnapshot,
  type WallSnapshot,
} from "@aoc/protocol";
import { sql, type SQL } from "drizzle-orm";
import { db } from "../db";
import type { DbTx } from "../projection/engine";
import { runtime } from "../state/runtime";
import { buildWallSnapshot } from "../wall/builder";
import { pruneQuotas } from "../quota/store";

/** Observer snapshot cadence; one sample stands for this much observed time. */
const SAMPLE_SEC = 10;
const TICK_MS = 10_000;
/** Agent counts older than this are rebuilt before pairing them with a sample. */
const COUNTS_MAX_AGE_MS = 30_000;
const RETENTION_DAYS = 90;
const PRUNE_MS = 3600_000;
/** Below this much measured busy time a verdict would be noise. */
const COLLECTING_BUSY_HOURS = 2;
/** Fixed bin origin, independent of the database session time zone. */
const BIN_ORIGIN = sql`TIMESTAMPTZ '2000-01-01 00:00:00+00'`;

// ---------------------------------------------------------------------------
// Agent counts (as the wall shows them)
// ---------------------------------------------------------------------------

interface AgentCounts {
  working: number;
  waiting: number;
}

/** Working agents and agents waiting on the owner (distinct live sessions) per machine. */
function agentCountsByMachine(wall: WallSnapshot): Map<string, AgentCounts> {
  const out = new Map<string, AgentCounts>();
  const get = (id: string) => {
    let c = out.get(id);
    if (!c) out.set(id, (c = { working: 0, waiting: 0 }));
    return c;
  };
  for (const s of wall.sessions) {
    if (s.state === "working" && s.freshness === "live") get(s.machineId).working += 1;
  }
  const waitingSessions = new Set<string>();
  for (const a of wall.attention) {
    if (a.freshness !== "live" || (a.tier !== "needs_you" && a.tier !== "your_move")) continue;
    const key = `${a.machineId}:${a.sessionId}`;
    if (waitingSessions.has(key)) continue;
    waitingSessions.add(key);
    get(a.machineId).waiting += 1;
  }
  return out;
}

let counts: { at: number; byMachine: Map<string, AgentCounts> } | null = null;

async function refreshCounts(): Promise<WallSnapshot> {
  const wall = await buildWallSnapshot(runtime.currentSeq());
  counts = { at: Date.now(), byMachine: agentCountsByMachine(wall) };
  return wall;
}

/** Current agent counts for a machine (refreshing the cache when it is stale). */
export async function agentCountsFor(machineId: string): Promise<AgentCounts> {
  if (!counts || Date.now() - counts.at > COUNTS_MAX_AGE_MS) {
    try {
      await refreshCounts();
    } catch (err) {
      console.error("[aoc-server] Metrics agent count refresh failed:", err);
    }
  }
  return counts?.byMachine.get(machineId) ?? { working: 0, waiting: 0 };
}

// ---------------------------------------------------------------------------
// Recording
// ---------------------------------------------------------------------------

function finite(v: unknown): number | null {
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

function pct(v: unknown): number | null {
  const n = finite(v);
  return n === null ? null : Math.min(100, Math.max(0, n));
}

function mb(v: unknown): number | null {
  const n = finite(v);
  return n === null ? null : Math.max(0, Math.round(n));
}

/** Fold one observer snapshot into its machine's minute row (call inside the ingest tx). */
export async function recordSnapshotSample(
  tx: DbTx,
  machineId: string,
  snapshot: TelemetrySnapshot,
  receivedAt: Date,
  agents: AgentCounts,
): Promise<void> {
  const metrics = snapshot.metrics;
  if (!metrics) return;
  const busy = agents.working > 0 ? 1 : 0;
  const cpu = pct(metrics.cpu_pct);
  const memTotal = mb(metrics.mem_total_mb);
  const memUsed = mb(metrics.mem_used_mb);
  const memPct = memTotal && memUsed !== null ? Math.min(100, (memUsed / memTotal) * 100) : null;
  const gpu = pct(metrics.gpu_pct);
  const vramTotal = mb(metrics.vram_total_mb);
  const vramUsed = mb(metrics.vram_used_mb);
  const vramPct = vramTotal && vramUsed !== null ? Math.min(100, (vramUsed / vramTotal) * 100) : null;
  const disk = mb(metrics.disk_free_mb);
  const n = (v: number | null) => (v === null ? 0 : 1);
  const over = (v: number | null, t: number) => (v !== null && v >= t ? 1 : 0);
  const at = receivedAt.toISOString();

  await tx.execute(sql`
    INSERT INTO machine_metric_minutes AS m (
      machine_id, bucket_at, samples, busy_samples, busy_cpu_n, busy_mem_n, busy_gpu_n,
      cpu_n, cpu_sum, cpu_max, cpu_warm, cpu_sat, busy_cpu_warm, busy_cpu_sat, core_max,
      mem_n, mem_pct_sum, mem_pct_max, mem_sat, busy_mem_sat, mem_total_mb,
      swap_used_max_mb, swap_total_mb,
      gpu_n, gpu_sum, gpu_max, gpu_sat, busy_gpu_sat, vram_pct_max, vram_total_mb,
      disk_free_min_mb, disk_free_last_mb,
      working_sum, working_max, waiting_sum, waiting_max
    ) VALUES (
      ${machineId}, date_bin('1 minute', ${at}::timestamptz, ${BIN_ORIGIN}), 1, ${busy},
      ${busy * n(cpu)}, ${busy * n(memPct)}, ${busy * n(gpu)},
      ${n(cpu)}, ${cpu ?? 0}, ${cpu}, ${over(cpu, WARM_PCT)}, ${over(cpu, SATURATED_PCT)},
      ${busy * over(cpu, WARM_PCT)}, ${busy * over(cpu, SATURATED_PCT)}, ${pct(metrics.core_max_pct)},
      ${n(memPct)}, ${memPct ?? 0}, ${memPct}, ${over(memPct, SATURATED_PCT)},
      ${busy * over(memPct, SATURATED_PCT)}, ${memTotal},
      ${mb(metrics.swap_used_mb)}, ${mb(metrics.swap_total_mb)},
      ${n(gpu)}, ${gpu ?? 0}, ${gpu}, ${over(gpu, SATURATED_PCT)}, ${busy * over(gpu, SATURATED_PCT)},
      ${vramPct}, ${vramTotal},
      ${disk}, ${disk},
      ${agents.working}, ${agents.working}, ${agents.waiting}, ${agents.waiting}
    )
    ON CONFLICT (machine_id, bucket_at) DO UPDATE SET
      samples = m.samples + 1,
      busy_samples = m.busy_samples + EXCLUDED.busy_samples,
      busy_cpu_n = m.busy_cpu_n + EXCLUDED.busy_cpu_n,
      busy_mem_n = m.busy_mem_n + EXCLUDED.busy_mem_n,
      busy_gpu_n = m.busy_gpu_n + EXCLUDED.busy_gpu_n,
      cpu_n = m.cpu_n + EXCLUDED.cpu_n,
      cpu_sum = m.cpu_sum + EXCLUDED.cpu_sum,
      cpu_max = GREATEST(m.cpu_max, EXCLUDED.cpu_max),
      cpu_warm = m.cpu_warm + EXCLUDED.cpu_warm,
      cpu_sat = m.cpu_sat + EXCLUDED.cpu_sat,
      busy_cpu_warm = m.busy_cpu_warm + EXCLUDED.busy_cpu_warm,
      busy_cpu_sat = m.busy_cpu_sat + EXCLUDED.busy_cpu_sat,
      core_max = GREATEST(m.core_max, EXCLUDED.core_max),
      mem_n = m.mem_n + EXCLUDED.mem_n,
      mem_pct_sum = m.mem_pct_sum + EXCLUDED.mem_pct_sum,
      mem_pct_max = GREATEST(m.mem_pct_max, EXCLUDED.mem_pct_max),
      mem_sat = m.mem_sat + EXCLUDED.mem_sat,
      busy_mem_sat = m.busy_mem_sat + EXCLUDED.busy_mem_sat,
      mem_total_mb = COALESCE(EXCLUDED.mem_total_mb, m.mem_total_mb),
      swap_used_max_mb = GREATEST(m.swap_used_max_mb, EXCLUDED.swap_used_max_mb),
      swap_total_mb = COALESCE(EXCLUDED.swap_total_mb, m.swap_total_mb),
      gpu_n = m.gpu_n + EXCLUDED.gpu_n,
      gpu_sum = m.gpu_sum + EXCLUDED.gpu_sum,
      gpu_max = GREATEST(m.gpu_max, EXCLUDED.gpu_max),
      gpu_sat = m.gpu_sat + EXCLUDED.gpu_sat,
      busy_gpu_sat = m.busy_gpu_sat + EXCLUDED.busy_gpu_sat,
      vram_pct_max = GREATEST(m.vram_pct_max, EXCLUDED.vram_pct_max),
      vram_total_mb = COALESCE(EXCLUDED.vram_total_mb, m.vram_total_mb),
      disk_free_min_mb = LEAST(m.disk_free_min_mb, EXCLUDED.disk_free_min_mb),
      disk_free_last_mb = COALESCE(EXCLUDED.disk_free_last_mb, m.disk_free_last_mb),
      working_sum = m.working_sum + EXCLUDED.working_sum,
      working_max = GREATEST(m.working_max, EXCLUDED.working_max),
      waiting_sum = m.waiting_sum + EXCLUDED.waiting_sum,
      waiting_max = GREATEST(m.waiting_max, EXCLUDED.waiting_max)
  `);
  await tx.execute(
    sql`UPDATE machines SET metrics_since = ${at}::timestamptz WHERE id = ${machineId} AND metrics_since IS NULL`,
  );
}

let ticking = false;

/** 10 s tick: refresh the agent-count cache and record fleet-wide simultaneous totals. */
async function tick(): Promise<void> {
  if (ticking) return;
  ticking = true;
  try {
    const wall = await refreshCounts();
    const online = new Set(wall.machines.filter((m) => m.connectivity === "online").map((m) => m.machineId));
    if (online.size === 0) return;
    let working = 0;
    let waiting = 0;
    for (const [id, c] of counts!.byMachine) {
      if (!online.has(id)) continue;
      working += c.working;
      waiting += c.waiting;
    }
    await db.execute(sql`
      INSERT INTO fleet_metric_minutes AS f (bucket_at, samples, working_sum, working_max, waiting_sum, waiting_max)
      VALUES (date_bin('1 minute', now(), ${BIN_ORIGIN}), 1, ${working}, ${working}, ${waiting}, ${waiting})
      ON CONFLICT (bucket_at) DO UPDATE SET
        samples = f.samples + 1,
        working_sum = f.working_sum + EXCLUDED.working_sum,
        working_max = GREATEST(f.working_max, EXCLUDED.working_max),
        waiting_sum = f.waiting_sum + EXCLUDED.waiting_sum,
        waiting_max = GREATEST(f.waiting_max, EXCLUDED.waiting_max)
    `);
  } catch (err) {
    console.error("[aoc-server] Metrics tick failed:", err);
  } finally {
    ticking = false;
  }
}

async function prune(): Promise<void> {
  try {
    await db.execute(
      sql`DELETE FROM machine_metric_minutes WHERE bucket_at < now() - make_interval(days => ${RETENTION_DAYS})`,
    );
    await db.execute(
      sql`DELETE FROM fleet_metric_minutes WHERE bucket_at < now() - make_interval(days => ${RETENTION_DAYS})`,
    );
    await pruneQuotas();
  } catch (err) {
    console.error("[aoc-server] Metrics retention prune failed:", err);
  }
}

let started = false;

/** Start the metrics tick and retention (call once at startup). */
export function startMetrics(): void {
  if (started) return;
  started = true;
  setInterval(() => void tick(), TICK_MS);
  setInterval(() => void prune(), PRUNE_MS);
  void tick();
  void prune();
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

export function parseRange(v: string | undefined): MetricsRange | null {
  if (v === undefined || v === "") return "24h";
  return v === "24h" || v === "7d" || v === "30d" ? v : null;
}

let zoneNames: Set<string> | null = null;

/** A time zone name Postgres knows (IANA names only), or UTC. */
export async function parseTz(v: string | undefined): Promise<string> {
  if (!v || v.length > 64 || !/^[A-Za-z][A-Za-z0-9_+\-/]*$/.test(v)) return "UTC";
  if (!zoneNames) {
    const rows = (await db.execute(sql`SELECT name FROM pg_timezone_names`)) as unknown as Row[];
    zoneNames = new Set(rows.map((r) => String(r.name)));
  }
  // Reject POSIX-style offsets ("+05:30", "UTC+3"): Postgres reads their sign backwards.
  return zoneNames.has(v) && !/[+\-]\d/.test(v) ? v : "UTC";
}

type Row = Record<string, unknown>;
type Exec = { execute: (q: SQL) => Promise<unknown> };

async function rows(ex: Exec, q: SQL): Promise<Row[]> {
  return (await ex.execute(q)) as unknown as Row[];
}

function num(v: unknown): number | null {
  if (v === null || v === undefined) return null;
  const n = typeof v === "number" ? v : Number(v);
  return Number.isFinite(n) ? n : null;
}

const num0 = (v: unknown) => num(v) ?? 0;
const round1 = (v: number | null) => (v === null ? null : Math.round(v * 10) / 10);
const share = (part: number, whole: number) => (whole > 0 ? (part / whole) * 100 : null);
/** Samples -> hours of observed time. */
const sampleHours = (n: number) => (n * SAMPLE_SEC) / 3600;

/** Minute-aligned window: up to the end of the current minute, one range back. */
function rangeWindow(range: MetricsRange) {
  const stepSec = METRICS_RANGE_STEP_SEC[range];
  const to = Math.ceil((Date.now() + 1) / 60_000) * 60_000;
  const from = to - METRICS_RANGE_MS[range];
  return { stepSec, from, to, fromIso: new Date(from).toISOString(), toIso: new Date(to).toISOString() };
}

function machineFilter(machineId: string | null): SQL {
  return machineId === null ? sql`TRUE` : sql`machine_id = ${machineId}::uuid`;
}

async function queryPoints(ex: Exec, machineId: string, fromIso: string, toIso: string, stepSec: number): Promise<MetricsPoint[]> {
  const rs = await rows(ex, sql`
    SELECT
      date_bin(make_interval(secs => ${stepSec}), bucket_at, ${BIN_ORIGIN}) AS t,
      sum(samples) AS samples,
      sum(cpu_n) AS cpu_n, sum(cpu_sum) AS cpu_sum, max(cpu_max) AS cpu_max, max(core_max) AS core_max,
      sum(mem_n) AS mem_n, sum(mem_pct_sum) AS mem_pct_sum, max(mem_pct_max) AS mem_pct_max,
      max(swap_used_max_mb) AS swap_used_max_mb,
      sum(gpu_n) AS gpu_n, sum(gpu_sum) AS gpu_sum, max(gpu_max) AS gpu_max, max(vram_pct_max) AS vram_pct_max,
      sum(cpu_sat) AS cpu_sat, sum(mem_sat) AS mem_sat, sum(gpu_sat) AS gpu_sat,
      sum(working_sum) AS working_sum, max(working_max) AS working_max,
      sum(waiting_sum) AS waiting_sum, max(waiting_max) AS waiting_max
    FROM machine_metric_minutes
    WHERE machine_id = ${machineId}::uuid AND bucket_at >= ${fromIso}::timestamptz AND bucket_at < ${toIso}::timestamptz
    GROUP BY 1
    ORDER BY 1
  `);
  return rs.map((r) => {
    const samples = num0(r.samples);
    const cpuN = num0(r.cpu_n);
    const memN = num0(r.mem_n);
    const gpuN = num0(r.gpu_n);
    return {
      t: new Date(r.t as string).getTime(),
      samples,
      cpuAvg: cpuN > 0 ? round1(num0(r.cpu_sum) / cpuN) : null,
      cpuMax: round1(num(r.cpu_max)),
      coreMax: round1(num(r.core_max)),
      memPctAvg: memN > 0 ? round1(num0(r.mem_pct_sum) / memN) : null,
      memPctMax: round1(num(r.mem_pct_max)),
      swapUsedMaxMb: num(r.swap_used_max_mb),
      gpuAvg: gpuN > 0 ? round1(num0(r.gpu_sum) / gpuN) : null,
      gpuMax: round1(num(r.gpu_max)),
      vramPctMax: round1(num(r.vram_pct_max)),
      cpuSatPct: round1(share(num0(r.cpu_sat), cpuN)),
      memSatPct: round1(share(num0(r.mem_sat), memN)),
      gpuSatPct: round1(share(num0(r.gpu_sat), gpuN)),
      workingAvg: samples > 0 ? round1(num0(r.working_sum) / samples)! : 0,
      workingMax: num0(r.working_max),
      waitingAvg: samples > 0 ? round1(num0(r.waiting_sum) / samples)! : 0,
      waitingMax: num0(r.waiting_max),
    };
  });
}

/** Range totals per machine (one row each; all machines when `machineId` is null). */
async function querySummaryRows(ex: Exec, machineId: string | null, fromIso: string, toIso: string): Promise<Map<string, Row>> {
  const rs = await rows(ex, sql`
    SELECT
      machine_id,
      sum(samples) AS samples,
      sum(busy_samples) AS busy_samples,
      sum(busy_cpu_n) AS busy_cpu_n, sum(busy_mem_n) AS busy_mem_n, sum(busy_gpu_n) AS busy_gpu_n,
      sum(working_sum) AS working_sum,
      sum(waiting_sum) AS waiting_sum,
      max(working_max) AS working_peak,
      sum(cpu_n) AS cpu_n, sum(cpu_sum) AS cpu_sum, max(cpu_max) AS cpu_max,
      sum(busy_cpu_sat) AS busy_cpu_sat, sum(busy_cpu_warm) AS busy_cpu_warm,
      sum(mem_n) AS mem_n, sum(mem_pct_sum) AS mem_pct_sum, max(mem_pct_max) AS mem_pct_max,
      sum(busy_mem_sat) AS busy_mem_sat, max(mem_total_mb) AS mem_total_mb,
      max(swap_used_max_mb) AS swap_used_max_mb, max(swap_total_mb) AS swap_total_mb,
      sum(gpu_n) AS gpu_n, sum(gpu_sum) AS gpu_sum, max(gpu_max) AS gpu_max,
      sum(busy_gpu_sat) AS busy_gpu_sat,
      max(vram_total_mb) AS vram_total_mb,
      min(disk_free_min_mb) AS disk_free_min_mb,
      (array_agg(disk_free_last_mb ORDER BY bucket_at DESC) FILTER (WHERE disk_free_last_mb IS NOT NULL))[1] AS disk_free_latest_mb,
      NULL AS _end
    FROM machine_metric_minutes
    WHERE ${machineFilter(machineId)}
      AND bucket_at >= ${fromIso}::timestamptz AND bucket_at < ${toIso}::timestamptz
    GROUP BY machine_id
  `);
  return new Map(rs.map((r) => [String(r.machine_id), r]));
}

/** Disk-fill trend per machine over the last 7 days, whatever range is being viewed. */
async function queryDiskTrend(ex: Exec, machineId: string | null): Promise<Map<string, number>> {
  const rs = await rows(ex, sql`
    SELECT machine_id,
      regr_slope(disk_free_last_mb, extract(epoch FROM bucket_at)) AS slope,
      extract(epoch FROM max(bucket_at) - min(bucket_at)) AS span_sec
    FROM machine_metric_minutes
    WHERE ${machineFilter(machineId)}
      AND disk_free_last_mb IS NOT NULL
      AND bucket_at >= now() - interval '7 days'
    GROUP BY machine_id
  `);
  const out = new Map<string, number>();
  for (const r of rs) {
    const slope = num(r.slope);
    if (slope !== null && num0(r.span_sec) >= 2 * 86400) out.set(String(r.machine_id), Math.round(slope * 86400));
  }
  return out;
}

/** Latest reported GPU model per machine (from its last snapshot). */
async function queryGpuNames(ex: Exec, machineId: string | null): Promise<Map<string, string>> {
  const rs = await rows(ex, sql`
    SELECT id AS machine_id, latest_snapshot -> 'metrics' ->> 'gpu_name' AS gpu_name FROM machines
    WHERE latest_snapshot -> 'metrics' ->> 'gpu_name' IS NOT NULL
      AND ${machineId === null ? sql`TRUE` : sql`id = ${machineId}::uuid`}
  `);
  return new Map(rs.map((r) => [String(r.machine_id), String(r.gpu_name).trim().slice(0, 80)]));
}

async function queryRecordingSince(ex: Exec, machineId: string | null): Promise<Map<string, number>> {
  const rs = await rows(ex, sql`
    SELECT id AS machine_id, metrics_since FROM machines
    WHERE metrics_since IS NOT NULL AND ${machineId === null ? sql`TRUE` : sql`id = ${machineId}::uuid`}
  `);
  return new Map(rs.map((r) => [String(r.machine_id), new Date(r.metrics_since as string).getTime()]));
}

async function queryHours(ex: Exec, machineId: string | null, fromIso: string, toIso: string, tz: string): Promise<Map<string, HourCell[]>> {
  const rs = await rows(ex, sql`
    SELECT
      machine_id,
      extract(hour FROM bucket_at AT TIME ZONE ${tz})::int AS hour,
      sum(samples) AS samples,
      sum(busy_samples) AS busy,
      sum(busy_cpu_sat) AS cpu_sat, sum(busy_cpu_n) AS cpu_n,
      sum(busy_mem_sat) AS mem_sat, sum(busy_mem_n) AS mem_n,
      sum(busy_gpu_sat) AS gpu_sat, sum(busy_gpu_n) AS gpu_n
    FROM machine_metric_minutes
    WHERE ${machineFilter(machineId)}
      AND bucket_at >= ${fromIso}::timestamptz AND bucket_at < ${toIso}::timestamptz
    GROUP BY 1, 2
  `);
  const out = new Map<string, HourCell[]>();
  for (const r of rs) {
    const id = String(r.machine_id);
    if (!out.has(id)) out.set(id, emptyHours());
    const samples = num0(r.samples);
    const busy = num0(r.busy);
    const sat = Math.max(
      share(num0(r.cpu_sat), num0(r.cpu_n)) ?? 0,
      share(num0(r.mem_sat), num0(r.mem_n)) ?? 0,
      share(num0(r.gpu_sat), num0(r.gpu_n)) ?? 0,
    );
    const busyPct = samples > 0 ? (busy / samples) * 100 : 0;
    const state: HourCell["state"] =
      samples === 0 ? "off" : busyPct < 10 ? "idle" : sat >= SATURATED_SHARE ? "saturated" : sat >= WARM_SHARE ? "warm" : "busy";
    out.get(id)![num0(r.hour)] = { hour: num0(r.hour), state, busyPct: Math.round(busyPct), satPct: Math.round(sat) };
  }
  return out;
}

function emptyHours(): HourCell[] {
  return Array.from({ length: 24 }, (_, hour) => ({ hour, state: "off", busyPct: 0, satPct: 0 }));
}

const VERDICT_LABEL: Record<MetricsVerdict, string> = {
  cpu_bound: "CPU-bound",
  gpu_bound: "GPU-bound",
  ram_tight: "RAM-tight",
  running_warm: "Running warm",
  headroom: "Headroom",
  underused: "Underused",
  collecting: "Collecting",
};

function hrs(v: number): string {
  return v >= 10 ? String(Math.round(v)) : v.toFixed(1).replace(/\.0$/, "");
}

function gb(mbv: number): string {
  return `${(mbv / 1024).toFixed(1).replace(/\.0$/, "")} GB`;
}

interface Measured {
  what: "CPU" | "RAM" | "GPU";
  sat: number | null;
  /** Busy samples that reported this resource. */
  n: number;
  satN: number;
}

interface Extras {
  recordingSince: number | null;
  diskTrendMbPerDay: number | null;
  gpuName: string | null;
}

function summarize(r: Row | undefined, x: Extras): MetricsSummary {
  const samples = num0(r?.samples);
  const busySamples = num0(r?.busy_samples);
  const onlineHours = sampleHours(samples);
  const busyHours = sampleHours(busySamples);
  const cpuN = num0(r?.cpu_n);
  const memN = num0(r?.mem_n);
  const gpuN = num0(r?.gpu_n);
  const cpu: Measured = { what: "CPU", n: num0(r?.busy_cpu_n), satN: num0(r?.busy_cpu_sat), sat: null };
  const mem: Measured = { what: "RAM", n: num0(r?.busy_mem_n), satN: num0(r?.busy_mem_sat), sat: null };
  const gpu: Measured = { what: "GPU", n: num0(r?.busy_gpu_n), satN: num0(r?.busy_gpu_sat), sat: null };
  for (const m of [cpu, mem, gpu]) m.sat = share(m.satN, m.n);
  // A resource only supports a verdict once it was measured over enough busy time.
  const enough = (m: Measured) => m.sat !== null && sampleHours(m.n) >= COLLECTING_BUSY_HOURS;
  const cpuWarm = share(num0(r?.busy_cpu_warm), cpu.n);
  const memTotalMb = num(r?.mem_total_mb);
  const swapUsedMaxMb = num(r?.swap_used_max_mb);

  const evidence = (m: Measured) =>
    `${m.what} at or above ${SATURATED_PCT}% for ${Math.round(m.sat!)}% of busy time (${hrs(sampleHours(m.satN))} of ${hrs(sampleHours(m.n))} busy h)`;
  const bound = [cpu, gpu].filter(enough).sort((a, b) => b.sat! - a.sat!)[0];

  let verdict: MetricsVerdict;
  let sentence: string;
  const busyShare = samples > 0 ? busySamples / samples : 0;
  if (samples === 0 || onlineHours < COLLECTING_BUSY_HOURS) {
    verdict = "collecting";
    sentence =
      samples === 0
        ? "No history in this range yet"
        : `${hrs(onlineHours)} of ${COLLECTING_BUSY_HOURS} observed hours so far`;
  } else if (bound && bound.sat! >= 50) {
    verdict = bound.what === "GPU" ? "gpu_bound" : "cpu_bound";
    sentence = evidence(bound);
  } else if (enough(mem) && mem.sat! >= 25) {
    verdict = "ram_tight";
    sentence = evidence(mem);
  } else if ((bound && bound.sat! >= 20) || (enough(mem) && mem.sat! >= 10)) {
    verdict = "running_warm";
    const memScore = enough(mem) ? mem.sat! / 25 : 0;
    const boundScore = bound ? bound.sat! / 50 : 0;
    sentence = evidence(memScore > boundScore ? mem : bound!);
  } else if (busyShare < 0.1) {
    verdict = "underused";
    sentence = `Agents working ${Math.round(busyShare * 100)}% of observed time (${hrs(busyHours)} of ${hrs(onlineHours)} h)`;
  } else if (busyHours < COLLECTING_BUSY_HOURS) {
    verdict = "collecting";
    sentence = `${hrs(busyHours)} of ${COLLECTING_BUSY_HOURS} busy hours needed for a verdict`;
  } else {
    verdict = "headroom";
    sentence = `CPU at or above ${SATURATED_PCT}% for ${Math.round(cpu.sat ?? 0)}% of busy time · RAM peak ${Math.round(num0(r?.mem_pct_max))}%`;
  }
  // Heavy swapping is memory pressure even when "used RAM" looks fine (macOS especially).
  if (verdict !== "collecting" && swapUsedMaxMb !== null && memTotalMb && swapUsedMaxMb >= memTotalMb * 0.25) {
    sentence += ` · swap up to ${gb(swapUsedMaxMb)}`;
  }

  return {
    verdict,
    label: VERDICT_LABEL[verdict],
    sentence,
    onlineHours: round1(onlineHours)!,
    busyHours: round1(busyHours)!,
    cpuSatBusyPct: round1(cpu.sat),
    memSatBusyPct: round1(mem.sat),
    gpuSatBusyPct: round1(gpu.sat),
    cpuWarmBusyPct: round1(cpuWarm),
    cpuAvg: cpuN > 0 ? round1(num0(r?.cpu_sum) / cpuN) : null,
    cpuMax: round1(num(r?.cpu_max)),
    memPctAvg: memN > 0 ? round1(num0(r?.mem_pct_sum) / memN) : null,
    memPctMax: round1(num(r?.mem_pct_max)),
    memTotalMb,
    swapUsedMaxMb,
    swapTotalMb: num(r?.swap_total_mb),
    gpuAvg: gpuN > 0 ? round1(num0(r?.gpu_sum) / gpuN) : null,
    gpuMax: round1(num(r?.gpu_max)),
    vramTotalMb: num(r?.vram_total_mb),
    gpuName: x.gpuName,
    agentHours: round1(sampleHours(num0(r?.working_sum)))!,
    waitingHours: round1(sampleHours(num0(r?.waiting_sum)))!,
    workingAvg: round1(samples > 0 ? num0(r?.working_sum) / samples : 0)!,
    workingPeak: num0(r?.working_peak),
    diskFreeMinMb: num(r?.disk_free_min_mb),
    diskFreeLatestMb: num(r?.disk_free_latest_mb),
    diskTrendMbPerDay: x.diskTrendMbPerDay,
    recordingSince: x.recordingSince,
  };
}

/** One consistent read: every part of a response sees the same rows. */
function consistentRead<T>(fn: (tx: DbTx) => Promise<T>): Promise<T> {
  return db.transaction(fn, { isolationLevel: "repeatable read", accessMode: "read only" });
}

export async function machineHistory(machineId: string, range: MetricsRange, tz: string): Promise<MachineMetricsHistory> {
  const w = rangeWindow(range);
  return consistentRead(async (tx) => {
    const points = await queryPoints(tx, machineId, w.fromIso, w.toIso, w.stepSec);
    const summaries = await querySummaryRows(tx, machineId, w.fromIso, w.toIso);
    const since = await queryRecordingSince(tx, machineId);
    const hours = await queryHours(tx, machineId, w.fromIso, w.toIso, tz);
    const disk = await queryDiskTrend(tx, machineId);
    const gpuNames = await queryGpuNames(tx, machineId);
    return {
      machineId,
      range,
      stepSec: w.stepSec,
      from: w.from,
      to: w.to,
      summary: summarize(summaries.get(machineId), {
        recordingSince: since.get(machineId) ?? null,
        diskTrendMbPerDay: disk.get(machineId) ?? null,
        gpuName: gpuNames.get(machineId) ?? null,
      }),
      points,
      hours: hours.get(machineId) ?? emptyHours(),
    };
  });
}

const VERDICT_RANK: Record<MetricsVerdict, number> = {
  cpu_bound: 0,
  gpu_bound: 0,
  ram_tight: 1,
  running_warm: 2,
  headroom: 3,
  underused: 4,
  collecting: 5,
};

function worstShare(s: MetricsSummary): number {
  return Math.max(s.cpuSatBusyPct ?? 0, s.gpuSatBusyPct ?? 0, (s.memSatBusyPct ?? 0) * 2);
}

export async function fleetMetrics(range: MetricsRange, tz: string): Promise<FleetMetrics> {
  const w = rangeWindow(range);
  // Membership and names as the wall shows them (approved machines).
  const wall = await buildWallSnapshot(runtime.currentSeq());
  return consistentRead(async (tx) => {
    const summaries = await querySummaryRows(tx, null, w.fromIso, w.toIso);
    const since = await queryRecordingSince(tx, null);
    const hours = await queryHours(tx, null, w.fromIso, w.toIso, tz);
    const disk = await queryDiskTrend(tx, null);
    const gpuNames = await queryGpuNames(tx, null);
    const agentRows = await rows(tx, sql`
      SELECT
        date_bin(make_interval(secs => ${w.stepSec}), bucket_at, ${BIN_ORIGIN}) AS t,
        sum(working_sum)::float8 / NULLIF(sum(samples), 0) AS working_avg,
        max(working_max) AS working_max,
        sum(waiting_sum)::float8 / NULLIF(sum(samples), 0) AS waiting_avg
      FROM fleet_metric_minutes
      WHERE bucket_at >= ${w.fromIso}::timestamptz AND bucket_at < ${w.toIso}::timestamptz
      GROUP BY 1 ORDER BY 1
    `);

    const list: FleetMachineMetrics[] = wall.machines.map((m) => ({
      machineId: m.machineId,
      name: m.name,
      summary: summarize(summaries.get(m.machineId), {
        recordingSince: since.get(m.machineId) ?? null,
        diskTrendMbPerDay: disk.get(m.machineId) ?? null,
        gpuName: gpuNames.get(m.machineId) ?? null,
      }),
      hours: hours.get(m.machineId) ?? emptyHours(),
    }));
    list.sort(
      (a, b) =>
        VERDICT_RANK[a.summary.verdict] - VERDICT_RANK[b.summary.verdict] ||
        worstShare(b.summary) - worstShare(a.summary) ||
        b.summary.agentHours - a.summary.agentHours,
    );

    const agents: FleetAgentsPoint[] = agentRows.map((r) => ({
      t: new Date(r.t as string).getTime(),
      workingAvg: round1(num0(r.working_avg))!,
      workingMax: num0(r.working_max),
      waitingAvg: round1(num0(r.waiting_avg))!,
    }));
    const sinceValues = list.map((m) => m.summary.recordingSince).filter((v): v is number => v !== null);

    return {
      range,
      stepSec: w.stepSec,
      from: w.from,
      to: w.to,
      recordingSince: sinceValues.length > 0 ? Math.min(...sinceValues) : null,
      machines: list,
      agents,
    };
  });
}
