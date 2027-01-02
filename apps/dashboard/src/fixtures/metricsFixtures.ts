/**
 * Seeded utilization history so the metrics views render without a server.
 *
 * Everything is a pure function of (machine, absolute minute): 24h, 7d and 30d agree with each
 * other, and a reload draws the same history. The fleet covers each verdict the views have to
 * show: a CPU-bound mini, a RAM-tight 32 GB laptop that is off at night, a GPU box running warm,
 * a laptop with headroom, an underused workstation, and a machine enrolled a few hours ago.
 */
import type {
  AccountsUsageResponse,
  AccountUsageModel,
  AccountUsageWindow,
  FleetAgentsPoint,
  FleetMachineMetrics,
  FleetMetrics,
  HourCell,
  Machine,
  MachineMetrics,
  MachineMetricsHistory,
  MetricsPoint,
  MetricsRange,
  MetricsSummary,
  MetricsVerdict,
  Os,
  Provider,
  QuotaHistory,
  TokenChannelTotals,
  UsageSpan,
} from "@aoc/protocol";
import {
  METRICS_RANGE_MS,
  METRICS_RANGE_STEP_SEC,
  SATURATED_PCT,
  WARM_PCT,
} from "@aoc/protocol";

const MIN_MS = 60_000;
const DAY_MS = 86_400_000;
/** The server needs this many busy hours before it gives a verdict. */
const VERDICT_MIN_BUSY_HOURS = 2;
const SAMPLES_PER_MINUTE = 6;

interface Profile {
  id: string;
  name: string;
  os: Os;
  seed: number;
  memTotalMb: number;
  swapTotalMb: number;
  /** Swap that stays in use regardless of pressure (macOS keeps it once written). */
  swapBaseMb: number;
  gpu: { name: string; vramTotalMb: number } | null;
  /** Most agents working at once. */
  peak: number;
  /** Expected activity (0-1) for each local hour. */
  day: number[];
  weekend: number;
  cpuIdle: number;
  cpuPerAgent: number;
  memBase: number;
  memPerAgent: number;
  /** Share of busy time a GPU job is running (0 = never). */
  gpuJob: number;
  /** Laptops sleep at night: no samples, so a gap. */
  sleepsAtNight: boolean;
  /** How long the server has been recording this machine. */
  recordingDays: number;
  diskFreeMb: number;
  /** Negative means the disk is filling up. */
  diskMbPerDay: number;
}

const WORKDAY = [
  0.04, 0.02, 0.02, 0.02, 0.02, 0.03, 0.06, 0.18, 0.5, 0.82, 0.9, 0.9, 0.78, 0.86, 0.92, 0.9, 0.86,
  0.8, 0.66, 0.5, 0.42, 0.34, 0.2, 0.08,
];
const EVENINGS = [
  0.02, 0.01, 0.01, 0.01, 0.01, 0.01, 0.02, 0.05, 0.16, 0.34, 0.46, 0.5, 0.4, 0.46, 0.56, 0.6, 0.56,
  0.5, 0.52, 0.62, 0.64, 0.5, 0.26, 0.06,
];
const RARELY = [
  0, 0, 0, 0, 0, 0, 0, 0, 0.02, 0.08, 0.17, 0.2, 0.12, 0.17, 0.21, 0.21, 0.17, 0.1, 0.04, 0.02, 0.01,
  0, 0, 0,
];

const PROFILES: Profile[] = [
  {
    id: "m-mini",
    name: "mini",
    os: "macos",
    seed: 101,
    memTotalMb: 16_384,
    swapTotalMb: 9_216,
    swapBaseMb: 5_600,
    gpu: null,
    peak: 4,
    day: WORKDAY,
    weekend: 0.8,
    cpuIdle: 7,
    cpuPerAgent: 46,
    memBase: 56,
    memPerAgent: 7.5,
    gpuJob: 0,
    sleepsAtNight: false,
    recordingDays: 22.4,
    diskFreeMb: 217_088,
    diskMbPerDay: -1_840,
  },
  {
    id: "m-mbp",
    name: "MacBook Pro",
    os: "macos",
    seed: 202,
    memTotalMb: 32_768,
    swapTotalMb: 8_192,
    swapBaseMb: 900,
    gpu: null,
    peak: 4,
    day: WORKDAY,
    weekend: 0.95,
    cpuIdle: 6,
    cpuPerAgent: 17,
    memBase: 52,
    memPerAgent: 13.5,
    gpuJob: 0,
    sleepsAtNight: true,
    recordingDays: 22.4,
    diskFreeMb: 143_360,
    diskMbPerDay: -310,
  },
  {
    id: "m-desk",
    name: "workstation",
    os: "windows",
    seed: 303,
    memTotalMb: 65_536,
    swapTotalMb: 16_384,
    swapBaseMb: 600,
    gpu: { name: "NVIDIA GeForce RTX 4080", vramTotalMb: 16_384 },
    peak: 5,
    day: WORKDAY,
    weekend: 0.9,
    cpuIdle: 5,
    cpuPerAgent: 13,
    memBase: 34,
    memPerAgent: 6,
    gpuJob: 0.36,
    sleepsAtNight: false,
    recordingDays: 22.4,
    diskFreeMb: 201_728,
    diskMbPerDay: -5_900,
  },
  {
    id: "m-air",
    name: "air",
    os: "macos",
    seed: 404,
    memTotalMb: 24_576,
    swapTotalMb: 2_048,
    swapBaseMb: 300,
    gpu: null,
    peak: 3,
    day: EVENINGS,
    weekend: 1.15,
    cpuIdle: 5,
    cpuPerAgent: 16,
    memBase: 38,
    memPerAgent: 8,
    gpuJob: 0,
    sleepsAtNight: true,
    recordingDays: 11.6,
    diskFreeMb: 90_112,
    diskMbPerDay: 40,
  },
  {
    id: "m-rip",
    name: "buildbox",
    os: "windows",
    seed: 505,
    memTotalMb: 131_072,
    swapTotalMb: 32_768,
    swapBaseMb: 0,
    gpu: { name: "NVIDIA GeForce RTX 3090", vramTotalMb: 24_576 },
    peak: 2,
    day: RARELY,
    weekend: 0.8,
    cpuIdle: 3,
    cpuPerAgent: 9,
    memBase: 14,
    memPerAgent: 3,
    gpuJob: 0.05,
    sleepsAtNight: false,
    recordingDays: 22.4,
    diskFreeMb: 1_258_291,
    diskMbPerDay: -120,
  },
  {
    id: "m-nuc",
    name: "nuc",
    os: "linux",
    seed: 606,
    memTotalMb: 16_384,
    swapTotalMb: 4_096,
    swapBaseMb: 0,
    gpu: null,
    peak: 2,
    day: new Array<number>(24).fill(0.3),
    weekend: 1,
    cpuIdle: 6,
    cpuPerAgent: 24,
    memBase: 31,
    memPerAgent: 11,
    gpuJob: 0,
    sleepsAtNight: false,
    recordingDays: 2.7 / 24,
    diskFreeMb: 402_432,
    diskMbPerDay: 0,
  },
];

function profileFor(machineId: string): Profile {
  const known = PROFILES.find((p) => p.id === machineId);
  if (known) return known;
  // Any other fixture machine gets an unremarkable history of its own.
  let seed = 7;
  for (let i = 0; i < machineId.length; i += 1) seed = (seed * 31 + machineId.charCodeAt(i)) >>> 0;
  return { ...PROFILES[3], id: machineId, name: machineId, seed: 1000 + (seed % 9000), recordingDays: 22.4 };
}

// --- deterministic noise ------------------------------------------------------------------

function hash(seed: number, i: number): number {
  let x = (Math.imul(seed, 0x27d4eb2d) ^ Math.imul(i | 0, 0x9e3779b1)) >>> 0;
  x = Math.imul(x ^ (x >>> 16), 0x85ebca6b);
  x = Math.imul(x ^ (x >>> 13), 0xc2b2ae35);
  x ^= x >>> 16;
  return (x >>> 0) / 4_294_967_296;
}

/** Smooth noise in 0-1 that changes about once per `period` minutes. */
function vnoise(seed: number, minute: number, period: number): number {
  const x = minute / period;
  const i = Math.floor(x);
  const f = x - i;
  const s = f * f * (3 - 2 * f);
  return hash(seed, i) * (1 - s) + hash(seed, i + 1) * s;
}

const clamp = (v: number, lo: number, hi: number): number => Math.min(hi, Math.max(lo, v));

// --- per-minute simulation ----------------------------------------------------------------

interface Sim {
  fromMin: number;
  count: number;
  online: Uint8Array;
  working: Uint8Array;
  waiting: Uint8Array;
  cpu: Float32Array;
  cpuPeak: Float32Array;
  core: Float32Array;
  mem: Float32Array;
  memPeak: Float32Array;
  swap: Float32Array;
  gpu: Float32Array;
  gpuPeak: Float32Array;
  vram: Float32Array;
  disk: Float32Array;
  hour: Uint8Array;
  recordingSince: number;
}

const WARMUP_MIN = 20;
const simCache = new Map<string, Sim>();

function simulate(p: Profile, fromMin: number, toMin: number, now: number): Sim {
  const key = `${p.id}|${p.seed}|${fromMin}|${toMin}`;
  const hit = simCache.get(key);
  if (hit) return hit;

  const start = fromMin - WARMUP_MIN;
  const total = toMin - start + 1;
  const count = toMin - fromMin + 1;
  const recordingSince = Math.floor((now - p.recordingDays * DAY_MS) / MIN_MS) * MIN_MS;

  const rawWorking = new Uint8Array(total);
  const sim: Sim = {
    fromMin,
    count,
    online: new Uint8Array(count),
    working: new Uint8Array(count),
    waiting: new Uint8Array(count),
    cpu: new Float32Array(count),
    cpuPeak: new Float32Array(count),
    core: new Float32Array(count),
    mem: new Float32Array(count),
    memPeak: new Float32Array(count),
    swap: new Float32Array(count),
    gpu: new Float32Array(count),
    gpuPeak: new Float32Array(count),
    vram: new Float32Array(count),
    disk: new Float32Array(count),
    hour: new Uint8Array(count),
    recordingSince,
  };

  const s = p.seed;
  for (let k = 0; k < total; k += 1) {
    const m = start + k;
    const ms = m * MIN_MS;
    const d = new Date(ms);
    const h = d.getHours() + d.getMinutes() / 60;
    const dayIdx = Math.floor((ms - d.getTimezoneOffset() * MIN_MS) / DAY_MS);
    const dow = d.getDay();

    let online = ms >= recordingSince;
    if (online && p.sleepsAtNight) {
      const wake = 8.1 + (hash(s + 20, dayIdx) - 0.5) * 1.3;
      const sleep = Math.min(23.95, 23.2 + (hash(s + 21, dayIdx) - 0.5) * 1.5);
      online = h >= wake && h < sleep;
    }
    // One observer outage a few days back on always-on machines, so a gap is not only "night".
    if (online && !p.sleepsAtNight && p.recordingDays > 5) {
      const outageStart = Math.floor((now - 3.3 * DAY_MS) / MIN_MS) + (s % 97);
      if (m >= outageStart && m < outageStart + 260 + (s % 60)) online = false;
    }

    const h0 = Math.floor(h);
    const expect =
      (p.day[h0] + (p.day[(h0 + 1) % 24] - p.day[h0]) * (h - h0)) *
      (dow === 0 || dow === 6 ? p.weekend : 1);
    const wave = 0.6 * vnoise(s + 1, m, 110) + 0.4 * vnoise(s + 2, m, 31);
    const level = expect * (1 + (wave - 0.5) * 1.1) + (wave - 0.5) * 0.25;
    const working = online ? clamp(Math.round(level * p.peak), 0, p.peak) : 0;
    rawWorking[k] = working;
    if (k < WARMUP_MIN) continue;

    const i = k - WARMUP_MIN;
    sim.hour[i] = h0;
    if (!online) continue;
    sim.online[i] = 1;
    sim.working[i] = working;

    // Waiting on the owner: comes and goes by day, and a finished turn often sits all night.
    const wn = vnoise(s + 3, m, 45);
    if (expect > 0.06) sim.waiting[i] = wn > 0.9 ? 2 : wn > 0.7 ? 1 : 0;
    else sim.waiting[i] = hash(s + 4, dayIdx) > 0.55 ? 1 : 0;

    const jitter = hash(s + 6, m);
    let cpu = p.cpuIdle + p.cpuPerAgent * working + (vnoise(s + 5, m, 7) - 0.5) * 14 + (jitter - 0.5) * 6;
    if (jitter > 0.985) cpu += 35;
    if (cpu > 100) cpu = 100 - jitter * 5;
    cpu = clamp(cpu, 1, 100);
    sim.cpu[i] = cpu;
    sim.cpuPeak[i] = clamp(cpu + 3 + hash(s + 7, m) * (working > 0 ? 22 : 9), cpu, 100);
    sim.core[i] = clamp(cpu + (working > 0 ? 22 + hash(s + 8, m) * 45 : hash(s + 8, m) * 18), cpu, 100);

    // Memory follows the agents with a lag, on top of a slow drift.
    let recent = 0;
    for (let b = 0; b <= WARMUP_MIN; b += 5) recent += rawWorking[k - b];
    recent /= WARMUP_MIN / 5 + 1;
    const mem = clamp(
      p.memBase + p.memPerAgent * recent + (vnoise(s + 9, m, 480) - 0.5) * 8 + (hash(s + 10, m) - 0.5) * 1.5,
      5,
      99.4,
    );
    sim.mem[i] = mem;
    sim.memPeak[i] = Math.min(99.8, mem + 0.6 + hash(s + 13, m) * 2.4);
    sim.swap[i] =
      p.swapTotalMb > 0
        ? Math.min(
            p.swapTotalMb,
            p.swapBaseMb + clamp((mem - 82) / 17, 0, 1) ** 1.3 * (p.swapTotalMb - p.swapBaseMb) * 0.9,
          )
        : 0;

    if (p.gpu) {
      const job = working > 0 && vnoise(s + 11, m, 70) > 1 - p.gpuJob;
      const g = hash(s + 12, m);
      const gpu = job ? (g < 0.12 ? 84 + g * 60 : 93 + g * 7) : working > 0 ? 6 + vnoise(s + 14, m, 12) * 26 : 1 + g * 4;
      sim.gpu[i] = gpu;
      sim.gpuPeak[i] = clamp(gpu + 2 + g * 9, gpu, 100);
      sim.vram[i] = job ? 76 + vnoise(s + 15, m, 40) * 17 : working > 0 ? 28 + vnoise(s + 15, m, 40) * 20 : 11 + g * 3;
    }

    sim.disk[i] = Math.max(
      2_048,
      p.diskFreeMb + (p.diskMbPerDay * (ms - now)) / DAY_MS + (vnoise(s + 16, m, 360) - 0.5) * 900,
    );
  }

  if (simCache.size > 40) simCache.clear();
  simCache.set(key, sim);
  return sim;
}

// --- aggregation ----------------------------------------------------------------------------

const r1 = (v: number): number => Math.round(v * 10) / 10;

function buildPoints(p: Profile, sim: Sim, stepMin: number): MetricsPoint[] {
  const points: MetricsPoint[] = [];
  let i = 0;
  while (i < sim.count) {
    const bucket = Math.floor((sim.fromMin + i) / stepMin);
    const end = Math.min(sim.count, (bucket + 1) * stepMin - sim.fromMin);
    let n = 0;
    let cpu = 0;
    let cpuMax = 0;
    let core = 0;
    let mem = 0;
    let memMax = 0;
    let swap = 0;
    let gpu = 0;
    let gpuMax = 0;
    let vram = 0;
    let work = 0;
    let workMax = 0;
    let wait = 0;
    let waitMax = 0;
    let cpuSat = 0;
    let memSat = 0;
    let gpuSat = 0;
    for (let j = i; j < end; j += 1) {
      if (!sim.online[j]) continue;
      n += 1;
      if (sim.cpu[j] >= SATURATED_PCT) cpuSat += 1;
      if (sim.mem[j] >= SATURATED_PCT) memSat += 1;
      if (sim.gpu[j] >= SATURATED_PCT) gpuSat += 1;
      cpu += sim.cpu[j];
      cpuMax = Math.max(cpuMax, sim.cpuPeak[j]);
      core = Math.max(core, sim.core[j]);
      mem += sim.mem[j];
      memMax = Math.max(memMax, sim.memPeak[j]);
      swap = Math.max(swap, sim.swap[j]);
      gpu += sim.gpu[j];
      gpuMax = Math.max(gpuMax, sim.gpuPeak[j]);
      vram = Math.max(vram, sim.vram[j]);
      work += sim.working[j];
      workMax = Math.max(workMax, sim.working[j]);
      wait += sim.waiting[j];
      waitMax = Math.max(waitMax, sim.waiting[j]);
    }
    if (n > 0) {
      points.push({
        t: bucket * stepMin * MIN_MS,
        samples: n * SAMPLES_PER_MINUTE,
        cpuAvg: r1(cpu / n),
        cpuMax: Math.round(cpuMax),
        coreMax: Math.round(core),
        memPctAvg: r1(mem / n),
        memPctMax: r1(memMax),
        swapUsedMaxMb: p.swapTotalMb > 0 ? Math.round(swap) : null,
        gpuAvg: p.gpu ? r1(gpu / n) : null,
        gpuMax: p.gpu ? Math.round(gpuMax) : null,
        vramPctMax: p.gpu ? r1(vram) : null,
        cpuSatPct: r1((cpuSat / n) * 100),
        memSatPct: r1((memSat / n) * 100),
        gpuSatPct: p.gpu ? r1((gpuSat / n) * 100) : null,
        workingAvg: Math.round((work / n) * 100) / 100,
        workingMax: workMax,
        waitingAvg: Math.round((wait / n) * 100) / 100,
        waitingMax: waitMax,
      });
    }
    i = end;
  }
  return points;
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

const hrs = (minutes: number): string => {
  const h = minutes / 60;
  return h >= 10 ? String(Math.round(h)) : String(r1(h));
};

function buildSummary(p: Profile, sim: Sim): MetricsSummary {
  let online = 0;
  let busy = 0;
  let cpuSat = 0;
  let cpuWarm = 0;
  let memSat = 0;
  let gpuSat = 0;
  let cpu = 0;
  let cpuMax = 0;
  let mem = 0;
  let memMax = 0;
  let swapMax = 0;
  let gpu = 0;
  let gpuMax = 0;
  let work = 0;
  let workPeak = 0;
  let wait = 0;
  let diskMin = Number.POSITIVE_INFINITY;
  let diskLatest: number | null = null;
  let firstOnline = -1;
  let lastOnline = -1;
  // least squares of disk free against time (days)
  let sx = 0;
  let sy = 0;
  let sxx = 0;
  let sxy = 0;

  for (let i = 0; i < sim.count; i += 1) {
    if (!sim.online[i]) continue;
    online += 1;
    if (firstOnline < 0) firstOnline = i;
    lastOnline = i;
    cpu += sim.cpu[i];
    cpuMax = Math.max(cpuMax, sim.cpuPeak[i]);
    mem += sim.mem[i];
    memMax = Math.max(memMax, sim.memPeak[i]);
    swapMax = Math.max(swapMax, sim.swap[i]);
    gpu += sim.gpu[i];
    gpuMax = Math.max(gpuMax, sim.gpuPeak[i]);
    work += sim.working[i];
    workPeak = Math.max(workPeak, sim.working[i]);
    wait += sim.waiting[i];
    diskMin = Math.min(diskMin, sim.disk[i]);
    diskLatest = sim.disk[i];
    const x = i / 1440;
    sx += x;
    sy += sim.disk[i];
    sxx += x * x;
    sxy += x * sim.disk[i];
    if (sim.working[i] > 0) {
      busy += 1;
      if (sim.cpu[i] >= SATURATED_PCT) cpuSat += 1;
      if (sim.cpu[i] >= WARM_PCT) cpuWarm += 1;
      if (sim.mem[i] >= SATURATED_PCT) memSat += 1;
      if (sim.gpu[i] >= SATURATED_PCT) gpuSat += 1;
    }
  }

  const share = (n: number): number | null => (busy > 0 ? r1((n / busy) * 100) : null);
  const cpuSatPct = share(cpuSat);
  const memSatPct = share(memSat);
  const gpuSatPct = p.gpu ? share(gpuSat) : null;
  const cpuWarmPct = share(cpuWarm);
  const busyHours = busy / 60;

  let verdict: MetricsVerdict;
  let sentence: string;
  const of = (n: number): string => `(${hrs(n)} of ${hrs(busy)} busy h)`;
  const at = `at or above ${SATURATED_PCT}%`;
  if (busyHours < VERDICT_MIN_BUSY_HOURS) {
    verdict = "collecting";
    sentence = `${hrs(busy)} of ${VERDICT_MIN_BUSY_HOURS} busy hours needed for a verdict`;
  } else if ((cpuSatPct ?? 0) >= 50) {
    verdict = "cpu_bound";
    sentence = `CPU ${at} for ${Math.round(cpuSatPct ?? 0)}% of busy time ${of(cpuSat)}`;
  } else if ((gpuSatPct ?? 0) >= 50) {
    verdict = "gpu_bound";
    sentence = `GPU ${at} for ${Math.round(gpuSatPct ?? 0)}% of busy time ${of(gpuSat)}`;
  } else if ((memSatPct ?? 0) >= 25) {
    verdict = "ram_tight";
    sentence = `RAM ${at} for ${Math.round(memSatPct ?? 0)}% of busy time ${of(memSat)}`;
  } else if ((cpuSatPct ?? 0) >= 20 || (gpuSatPct ?? 0) >= 20 || (memSatPct ?? 0) >= 10) {
    verdict = "running_warm";
    if ((gpuSatPct ?? 0) >= 20 && (gpuSatPct ?? 0) >= (cpuSatPct ?? 0)) {
      sentence = `GPU ${at} for ${Math.round(gpuSatPct ?? 0)}% of busy time ${of(gpuSat)}`;
    } else if ((cpuSatPct ?? 0) >= 20) {
      sentence = `CPU ${at} for ${Math.round(cpuSatPct ?? 0)}% of busy time ${of(cpuSat)}`;
    } else {
      sentence = `RAM ${at} for ${Math.round(memSatPct ?? 0)}% of busy time ${of(memSat)}`;
    }
  } else if (busy < online * 0.1) {
    verdict = "underused";
    sentence = `Agents working ${Math.round((busy / online) * 100)}% of online time (${hrs(busy)} of ${hrs(online)} online h)`;
  } else {
    verdict = "headroom";
    sentence = `CPU under ${WARM_PCT}% for ${Math.round(100 - (cpuWarmPct ?? 0))}% of busy time (${hrs(busy - cpuWarm)} of ${hrs(busy)} busy h)`;
  }

  let trend: number | null = null;
  if (online > 0 && lastOnline - firstOnline >= 2 * 1440) {
    const denom = online * sxx - sx * sx;
    if (denom !== 0) trend = Math.round((online * sxy - sx * sy) / denom);
  }

  return {
    verdict,
    label: VERDICT_LABEL[verdict],
    sentence,
    onlineHours: r1(online / 60),
    busyHours: r1(busyHours),
    cpuSatBusyPct: cpuSatPct,
    memSatBusyPct: memSatPct,
    gpuSatBusyPct: gpuSatPct,
    cpuWarmBusyPct: cpuWarmPct,
    cpuAvg: online > 0 ? r1(cpu / online) : null,
    cpuMax: online > 0 ? Math.round(cpuMax) : null,
    memPctAvg: online > 0 ? r1(mem / online) : null,
    memPctMax: online > 0 ? r1(memMax) : null,
    memTotalMb: p.memTotalMb,
    swapUsedMaxMb: p.swapTotalMb > 0 && online > 0 ? Math.round(swapMax) : null,
    swapTotalMb: p.swapTotalMb > 0 ? p.swapTotalMb : null,
    gpuAvg: p.gpu && online > 0 ? r1(gpu / online) : null,
    gpuMax: p.gpu && online > 0 ? Math.round(gpuMax) : null,
    vramTotalMb: p.gpu ? p.gpu.vramTotalMb : null,
    gpuName: p.gpu ? p.gpu.name : null,
    agentHours: r1(work / 60),
    waitingHours: r1(wait / 60),
    workingAvg: online > 0 ? Math.round((work / online) * 100) / 100 : 0,
    workingPeak: workPeak,
    diskFreeMinMb: online > 0 ? Math.round(diskMin) : null,
    diskFreeLatestMb: diskLatest === null ? null : Math.round(diskLatest),
    diskTrendMbPerDay: trend,
    recordingSince: sim.recordingSince,
  };
}

function buildHours(p: Profile, sim: Sim): HourCell[] {
  const n = new Float64Array(24);
  const busy = new Float64Array(24);
  const cpuSat = new Float64Array(24);
  const memSat = new Float64Array(24);
  const gpuSat = new Float64Array(24);
  for (let i = 0; i < sim.count; i += 1) {
    if (!sim.online[i]) continue;
    const h = sim.hour[i];
    n[h] += 1;
    if (sim.working[i] === 0) continue;
    busy[h] += 1;
    if (sim.cpu[i] >= SATURATED_PCT) cpuSat[h] += 1;
    if (sim.mem[i] >= SATURATED_PCT) memSat[h] += 1;
    if (p.gpu && sim.gpu[i] >= SATURATED_PCT) gpuSat[h] += 1;
  }
  const cells: HourCell[] = [];
  for (let h = 0; h < 24; h += 1) {
    const busyPct = n[h] > 0 ? (busy[h] / n[h]) * 100 : 0;
    const satPct = busy[h] > 0 ? (Math.max(cpuSat[h], memSat[h], gpuSat[h]) / busy[h]) * 100 : 0;
    let state: HourCell["state"];
    if (n[h] === 0) state = "off";
    else if (busyPct < 10) state = "idle";
    else if (satPct >= 50) state = "saturated";
    else if (satPct >= 20) state = "warm";
    else state = "busy";
    cells.push({ hour: h, state, busyPct: Math.round(busyPct), satPct: Math.round(satPct) });
  }
  return cells;
}

interface Window {
  from: number;
  to: number;
  fromMin: number;
  toMin: number;
  stepSec: number;
  stepMin: number;
}

function windowFor(range: MetricsRange, now: number): Window {
  const stepSec = METRICS_RANGE_STEP_SEC[range];
  const toMin = Math.floor(now / MIN_MS);
  const fromMin = toMin - METRICS_RANGE_MS[range] / MIN_MS;
  return { from: fromMin * MIN_MS, to: now, fromMin, toMin, stepSec, stepMin: stepSec / 60 };
}

// --- what the views ask for -----------------------------------------------------------------

export function createMachineHistoryFixture(
  machineId: string,
  range: MetricsRange,
  now = Date.now(),
): MachineMetricsHistory {
  const p = profileFor(machineId);
  const w = windowFor(range, now);
  const sim = simulate(p, w.fromMin, w.toMin, now);
  return {
    machineId,
    range,
    stepSec: w.stepSec,
    from: w.from,
    to: w.to,
    summary: buildSummary(p, sim),
    points: buildPoints(p, sim, w.stepMin),
    hours: buildHours(p, sim),
  };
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

const worstShare = (s: MetricsSummary): number =>
  Math.max(s.cpuSatBusyPct ?? 0, s.memSatBusyPct ?? 0, s.gpuSatBusyPct ?? 0);

export function createFleetMetricsFixture(range: MetricsRange, now = Date.now()): FleetMetrics {
  const w = windowFor(range, now);
  const sims = PROFILES.map((p) => ({ p, sim: simulate(p, w.fromMin, w.toMin, now) }));

  const machines: FleetMachineMetrics[] = sims
    .map(({ p, sim }) => ({
      machineId: p.id,
      name: p.name,
      summary: buildSummary(p, sim),
      hours: buildHours(p, sim),
    }))
    .sort(
      (a, b) =>
        VERDICT_RANK[a.summary.verdict] - VERDICT_RANK[b.summary.verdict] ||
        worstShare(b.summary) - worstShare(a.summary),
    );

  const agents: FleetAgentsPoint[] = [];
  const count = w.toMin - w.fromMin + 1;
  let i = 0;
  while (i < count) {
    const bucket = Math.floor((w.fromMin + i) / w.stepMin);
    const end = Math.min(count, (bucket + 1) * w.stepMin - w.fromMin);
    let n = 0;
    let work = 0;
    let workMax = 0;
    let wait = 0;
    for (let j = i; j < end; j += 1) {
      let anyOnline = false;
      let wk = 0;
      let wt = 0;
      for (const { sim } of sims) {
        if (!sim.online[j]) continue;
        anyOnline = true;
        wk += sim.working[j];
        wt += sim.waiting[j];
      }
      if (!anyOnline) continue;
      n += 1;
      work += wk;
      workMax = Math.max(workMax, wk);
      wait += wt;
    }
    if (n > 0) {
      agents.push({
        t: bucket * w.stepMin * MIN_MS,
        workingAvg: Math.round((work / n) * 100) / 100,
        workingMax: workMax,
        waitingAvg: Math.round((wait / n) * 100) / 100,
      });
    }
    i = end;
  }

  return {
    range,
    stepSec: w.stepSec,
    from: w.from,
    to: w.to,
    recordingSince: Math.min(...sims.map(({ sim }) => sim.recordingSince)),
    machines,
    agents,
  };
}

/** The fixture fleet as wall machines, with live values taken from the same simulation. */
export function createMetricsFixtureMachines(now = Date.now()): Machine[] {
  const toMin = Math.floor(now / MIN_MS);
  return PROFILES.map((p, idx) => {
    const sim = simulate(p, toMin - 1, toMin, now);
    const i = sim.count - 1;
    const on = sim.online[i] === 1;
    const metrics: MachineMetrics | null = on
      ? {
          cpuPct: Math.round(sim.cpu[i]),
          memUsedMb: Math.round((sim.mem[i] / 100) * p.memTotalMb),
          memTotalMb: p.memTotalMb,
          diskFreeMb: Math.round(sim.disk[i]),
          coreMaxPct: Math.round(sim.core[i]),
          swapUsedMb: p.swapTotalMb > 0 ? Math.round(sim.swap[i]) : null,
          swapTotalMb: p.swapTotalMb > 0 ? p.swapTotalMb : null,
          gpuPct: p.gpu ? Math.round(sim.gpu[i]) : null,
          vramUsedMb: p.gpu ? Math.round((sim.vram[i] / 100) * p.gpu.vramTotalMb) : null,
          vramTotalMb: p.gpu ? p.gpu.vramTotalMb : null,
          gpuName: p.gpu ? p.gpu.name : null,
          at: now - 3_000 - idx * 1_000,
        }
      : null;
    return {
      machineId: p.id,
      name: p.name,
      os: p.os,
      connectivity: on ? "online" : "unreachable",
      offlineSilenced: false,
      lastHeartbeatAt: on ? now - 2_000 - idx * 1_000 : now - 5 * 3_600_000,
      rustdeskId: idx === 3 ? null : String(412_880_137 + idx * 36_612_911),
      sessionCount: on ? sim.working[i] + sim.waiting[i] : 0,
      metrics,
      coverage: [
        { provider: "claude_code", hooksInstalled: true, lastEventAt: now - 6_000, inboxDropped: 0, spoolBacklog: 0 },
        { provider: "codex", hooksInstalled: true, lastEventAt: now - 40_000, inboxDropped: 0, spoolBacklog: 0 },
        ...(p.id === "m-mbp" ? [{ provider: "grok" as const, hooksInstalled: true, lastEventAt: now - 7_000, inboxDropped: 0, spoolBacklog: 0 }] : []),
      ],
      observerVersion: "0.3.0",
    };
  });
}

/** Weekly quota used per account: a week's climb that drops back at each reset. */
export function createQuotaHistoryFixture(range: MetricsRange, now = Date.now()): QuotaHistory {
  const step = METRICS_RANGE_STEP_SEC[range] * 1000;
  const to = Math.floor(now / step) * step;
  const from = to - METRICS_RANGE_MS[range];
  const week = 7 * 86_400_000;
  const accounts: QuotaHistory["accounts"] = [
    { provider: "claude_code", account: "b6ce100a1f2e3d4c", pool: null, label: "work@example.com", points: [] },
    { provider: "claude_code", account: "5e1a9c0b7d3f2a10", pool: null, label: "spare@example.com", points: [] },
    { provider: "codex", account: "c0de5a11e7a3b9f0", pool: null, label: "work@example.com", points: [] },
    { provider: "grok", account: "beef103ac0ffee42", pool: null, label: "Primary", points: [] },
    // Antigravity: a series per pool of the account, each with its own week.
    { provider: "antigravity", account: "a9e7c3b1d5f20864", pool: "gemini", label: "work@example.com", points: [] },
    { provider: "antigravity", account: "a9e7c3b1d5f20864", pool: "3p", label: "work@example.com", points: [] },
  ];
  const pace = [1.15, 0.25, 0.8, 0.89, 1.6, 0.1];
  const phase = [2 * 86_400_000, 5 * 86_400_000, 3 * 86_400_000, 3 * DAY_MS - to, 4 * 86_400_000, 1 * 86_400_000];
  for (let t = from; t <= to; t += step) {
    accounts.forEach((a, i) => {
      const into = (((t + phase[i]) % week) + week) % week;
      const used = Math.min(100, (into / week) * 100 * pace[i]);
      a.points.push({ at: t, usedPct: Math.round(used * 10) / 10 });
    });
  }
  return { range, stepSec: step / 1000, accounts };
}

// --- account value: tokens and API-equivalent dollars per quota week -------------------------

const WEEK_MS = 7 * DAY_MS;

/** One model's week: name, tokens in millions, API-equivalent USD (null = no list price). */
type UsageModelSpec = [model: string, tokensM: number, usd: number | null];

interface UsageWeekSpec {
  /** Peak share of the weekly quota used; null when no quota figure was read that week. */
  pct: number | null;
  models: UsageModelSpec[];
}

/** Agent traffic is nearly all cache reads, which is why tokens are huge and dollars modest. */
function usageChannels(totalTokens: number): TokenChannelTotals {
  const cacheRead = Math.round(totalTokens * 0.957);
  const cacheWrite1h = Math.round(totalTokens * 0.021);
  const cacheWrite5m = Math.round(totalTokens * 0.003);
  const output = Math.round(totalTokens * 0.007);
  return {
    uncachedInput: totalTokens - cacheRead - cacheWrite1h - cacheWrite5m - output,
    cacheRead,
    cacheWrite5m,
    cacheWrite1h,
    output,
    reasoning: Math.round(output * 0.35),
    totalTokens,
    requests: Math.round(totalTokens / 92_000),
  };
}

function usageWindow(start: number, spec: UsageWeekSpec | undefined): AccountUsageWindow {
  const models: AccountUsageModel[] = (spec?.models ?? [])
    .map(([model, tokensM, usd]) => ({ model, ...usageChannels(Math.round(tokensM * 1e6)), usd }))
    .sort((a, b) => (b.usd ?? -1) - (a.usd ?? -1) || b.totalTokens - a.totalTokens);
  const totals = usageChannels(0);
  let totalUsd = 0;
  let unpricedTokens = 0;
  for (const m of models) {
    for (const k of Object.keys(totals) as (keyof TokenChannelTotals)[]) totals[k] += m[k];
    if (m.usd === null) unpricedTokens += m.totalTokens;
    else totalUsd += m.usd;
  }
  const peakUsedPct = spec?.pct ?? null;
  const rated = peakUsedPct !== null && peakUsedPct >= 1 ? peakUsedPct : null;
  return {
    start,
    end: start + WEEK_MS,
    totals,
    models,
    totalUsd,
    unpricedTokens,
    peakUsedPct,
    usdPerPct: rated !== null ? totalUsd / rated : null,
    tokensPerPct: rated !== null ? totals.totalTokens / rated : null,
  };
}

/** `weeks` windows ending at `currentEnd`, oldest first; `specs` are newest first. */
function usageWindows(weeks: number, currentEnd: number, specs: UsageWeekSpec[]): AccountUsageWindow[] {
  return Array.from({ length: weeks }, (_, i) => {
    const back = weeks - 1 - i;
    return usageWindow(currentEnd - (back + 1) * WEEK_MS, specs[back]);
  });
}

interface UsageAccountSpec {
  provider: Provider;
  account: string;
  label: string;
  plan: string;
  /** Where the account's week resets, as in the quota history fixture. */
  phase: number;
  weeks: UsageWeekSpec[];
}

/**
 * The same three accounts as the quota history, in the three states the section has to carry:
 * Codex with six weeks behind it and a plan upgrade four weeks ago (the step in $ per 1%), a
 * Claude account with a month of history and one week without a quota figure, and a spare
 * Claude account that has only just started. This week's figures are the fleet's real ones.
 */
const USAGE_ACCOUNTS: UsageAccountSpec[] = [
  {
    provider: "claude_code",
    account: "5e1a9c0b7d3f2a10",
    label: "spare@example.com",
    plan: "Ultra",
    phase: 5 * DAY_MS,
    weeks: [
      { pct: 7, models: [["claude-opus-5-5", 506, 175], ["claude-fable-5-2", 22, 23]] },
      { pct: 0.6, models: [["claude-opus-5-5", 31, 12]] },
    ],
  },
  {
    provider: "claude_code",
    account: "b6ce100a1f2e3d4c",
    label: "work@example.com",
    plan: "Ultra",
    phase: 2 * DAY_MS,
    weeks: [
      { pct: 24, models: [["claude-opus-5-5", 517, 215], ["claude-fable-5-2", 62, 57]] },
      { pct: 96, models: [["claude-opus-5-5", 2140, 902], ["claude-fable-5-2", 148, 139]] },
      { pct: null, models: [["claude-opus-5-5", 890, 371], ["claude-fable-5-2", 40, 37]] },
      { pct: 71, models: [["claude-opus-5-5", 1620, 668], ["claude-fable-5-2", 201, 186]] },
    ],
  },
  {
    provider: "codex",
    account: "c0de5a11e7a3b9f0",
    label: "work@example.com",
    plan: "promax",
    phase: 3 * DAY_MS,
    weeks: [
      { pct: 81, models: [["gpt-6.1-sol", 7206, 1153], ["gpt-6.2-sol", 352, 58], ["gpt-6-astra", 1.8, 4]] },
      { pct: 100, models: [["gpt-6.1-sol", 9480, 1498], ["gpt-6.2-sol", 96, 17], ["gpt-6-astra", 3.1, 7]] },
      { pct: 64, models: [["gpt-6.1-sol", 5890, 948], ["gpt-6-astra", 12, 27]] },
      { pct: 92, models: [["gpt-6.1-sol", 8410, 1371], ["gpt-6-astra", 5.2, 12]] },
      // Before the upgrade: the smaller plan's whole week bought about $900.
      { pct: 100, models: [["gpt-6.1-sol", 5720, 921], ["gpt-6-astra", 2, 5]] },
      { pct: 100, models: [["gpt-6.1-sol", 5510, 893]] },
    ],
  },
  {
    provider: "grok",
    account: "beef103ac0ffee42",
    label: "Primary",
    plan: "Ultra",
    phase: 3 * DAY_MS,
    weeks: [
      { pct: 38, models: [["grok-4.6", 47, 64], ["grok-preview", 2.5, null]] },
      { pct: 65, models: [["grok-4.6", 80, 113], ["gpt-5-mini", 6, 3]] },
      { pct: 15, models: [["grok-preview", 14, null]] },
    ],
  },
];

/**
 * Sessions with no account on record: a little, and one model the price list does not know.
 * This week is part priced (a lower bound); three weeks back nothing was (value unknown).
 */
const USAGE_UNATTRIBUTED: UsageWeekSpec[] = [
  { pct: null, models: [["claude-opus-5-5", 21, 8.6], ["gpt-6.3-sol-preview", 3.2, null]] },
  { pct: null, models: [["claude-opus-5-5", 64, 27]] },
  { pct: null, models: [["gpt-6.3-sol-preview", 1.4, null]] },
];

/** The last 30 days from the weeks, each counted in proportion to the part of it inside them. */
function usageMonth(windows: readonly AccountUsageWindow[], now: number): UsageSpan {
  const start = now - 30 * DAY_MS;
  const span: UsageSpan = { start, end: now, totalTokens: 0, totalUsd: 0, unpricedTokens: 0 };
  for (const w of windows) {
    const end = Math.min(w.end, now);
    const inside = Math.max(0, end - Math.max(w.start, start));
    const share = end > w.start ? inside / (end - w.start) : 0;
    span.totalTokens += Math.round(w.totals.totalTokens * share);
    span.totalUsd += w.totalUsd * share;
    span.unpricedTokens += Math.round(w.unpricedTokens * share);
  }
  return span;
}

function addSpan(into: UsageSpan, s: UsageSpan): void {
  into.totalTokens += s.totalTokens;
  into.totalUsd += s.totalUsd;
  into.unpricedTokens += s.unpricedTokens;
}

/** Per-account usage by quota week, for `GET /api/v1/usage/accounts`. */
export function createAccountsUsageFixture(weeks = 8, now = Date.now()): AccountsUsageResponse {
  // UTC calendar weeks start on Monday; the epoch was a Thursday.
  const utcWeekEnd = Math.floor((now - 4 * DAY_MS) / WEEK_MS) * WEEK_MS + 4 * DAY_MS + WEEK_MS;
  // Enough weeks behind every figure for a whole month, whatever `weeks` is on screen.
  const monthWeeks = Math.max(weeks, 6);
  const accounts = USAGE_ACCOUNTS.map((a) => {
      const hour = Math.floor(now / 3_600_000) * 3_600_000;
      const resetsAt = a.provider === "grok" ? now + 4 * DAY_MS : hour - (((hour + a.phase) % WEEK_MS) + WEEK_MS) % WEEK_MS + WEEK_MS;
      return {
        provider: a.provider,
        account: a.account,
        label: a.label,
        plan: a.plan,
        windowAlignedTo: "quota" as const,
        resetsAt,
        windows: usageWindows(weeks, resetsAt, a.weeks),
        last30Days: usageMonth(usageWindows(monthWeeks, resetsAt, a.weeks), now),
      };
    });
  const unattributed = {
    windows: usageWindows(weeks, utcWeekEnd, USAGE_UNATTRIBUTED),
    last30Days: usageMonth(usageWindows(monthWeeks, utcWeekEnd, USAGE_UNATTRIBUTED), now),
  };
  const fleet = { ...unattributed.last30Days };
  for (const a of accounts) addSpan(fleet, a.last30Days);
  return {
    weeks,
    generatedAt: now,
    pricesFetchedAt: now - 2 * DAY_MS,
    accounts,
    unattributed,
    last30Days: fleet,
  };
}
