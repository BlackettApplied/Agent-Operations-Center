import type {
  MachineMetrics,
  MachineMetricsHistory,
  MetricsPoint,
  MetricsRange,
  MetricsSummary,
} from "@aoc/protocol";
import { METRICS_RANGE_MS, METRICS_RANGE_STEP_SEC, SATURATED_PCT, WARM_PCT } from "@aoc/protocol";
import { type ReactNode, useMemo } from "react";
import { fmtAge, fmtDiskMb, fmtMemoryMb } from "../../lib/format";
import { useMachineHistory } from "../../lib/metricsApi";
import { WarnIcon } from "../Icons";
import {
  type AgentsSample,
  AgentsPlot,
  agentsCeiling,
  type AxisMark,
  buildTicks,
  fmtDay,
  fmtHourMinute,
  type Hover,
  type PctSample,
  PctPlot,
  RangeControl,
  Rug,
  sparseRanges,
  Strip,
  TimeAxis,
  type TimeDomain,
  useScrub,
  VerdictChip,
} from "./charts";

const PCT_SCALE: readonly AxisMark[] = [
  { at: 0, label: "0" },
  { at: 50, label: "50" },
  { at: 100, label: "100" },
];
const PCT_MARKS: readonly AxisMark[] = [
  { at: SATURATED_PCT, label: String(SATURATED_PCT) },
  { at: WARM_PCT, label: String(WARM_PCT) },
];

function severity(pct: number): "ok" | "warn" | "high" {
  if (pct >= SATURATED_PCT) return "high";
  if (pct >= WARM_PCT) return "warn";
  return "ok";
}

const pct = (v: number): string => `${Math.round(v)}%`;
const count = (v: number): string => (Number.isInteger(v) ? String(v) : v.toFixed(1));
const hours = (v: number): string => (v >= 10 ? String(Math.round(v)) : String(Math.round(v * 10) / 10));

/** "14.2 / 16 GB" */
function gbPair(usedMb: number, totalMb: number): string {
  const used = usedMb / 1024;
  return `${used >= 100 ? Math.round(used) : used.toFixed(1)} / ${Math.round(totalMb / 1024)} GB`;
}

/** Swap worth a mention: a few stray megabytes are not. */
const notableSwap = (mb: number | null | undefined): mb is number => mb != null && mb >= 100;

function shortGpuName(name: string | null | undefined): string | null {
  if (!name) return null;
  return name.replace(/^NVIDIA\s+/i, "").replace(/^GeForce\s+/i, "");
}

/** The server's sentence, minus a leading "Label:" that would repeat the chip beside it. */
export function claimText(summary: MetricsSummary): string {
  const prefix = `${summary.label}:`;
  if (!summary.sentence.toLowerCase().startsWith(prefix.toLowerCase())) return summary.sentence;
  const rest = summary.sentence.slice(prefix.length).trim();
  return rest.charAt(0).toUpperCase() + rest.slice(1);
}

function since(epochMs: number, now: number): string {
  const sameDay = new Date(epochMs).toDateString() === new Date(now).toDateString();
  return sameDay ? fmtHourMinute(epochMs) : fmtDay(epochMs);
}

/** "212 GB free · -1.8 GB/day · full in ~4 months" */
function DiskLine({
  freeMb,
  summary,
  range,
}: {
  freeMb: number | null;
  summary: MetricsSummary | null;
  range: MetricsRange;
}) {
  if (freeMb === null) return null;
  const trend = summary?.diskTrendMbPerDay ?? null;
  let tail: ReactNode;
  if (!summary) {
    tail = null;
  } else if (trend === null) {
    // The trend is fitted over the range, so a day is always too short for one.
    tail = (
      <span className="quiet">
        {range === "24h" ? "trend shows on 7d and 30d" : "trend needs 2 days of history"}
      </span>
    );
  } else if (Math.abs(trend) < 50) {
    tail = <span>steady</span>;
  } else {
    const rate = Math.abs(trend);
    const perDay = `${trend < 0 ? "−" : "+"}${
      rate >= 1024 ? `${(rate / 1024).toFixed(1)} GB` : `${Math.round(rate)} MB`
    }/day`;
    const days = trend < 0 ? freeMb / -trend : null;
    let full: string | null = null;
    if (days !== null) {
      if (days < 60) full = `full in ~${Math.max(1, Math.round(days))} days`;
      else if (days < 365 * 3) full = `full in ~${Math.round(days / 30)} months`;
    }
    tail = (
      <>
        <span>{perDay}</span>
        {full && (
          <>
            <span className="sepdot">·</span>
            <span className={days !== null && days < 30 ? "soon" : undefined}>{full}</span>
          </>
        )}
      </>
    );
  }
  return (
    <div className="mx-disk">
      <span className="mx-name">Disk</span>
      <span>
        <b>{fmtDiskMb(freeMb)}</b> free
      </span>
      {tail && <span className="sepdot">·</span>}
      {tail}
    </div>
  );
}

function Legend() {
  return (
    <div className="mx-legend" aria-hidden="true">
      <span>
        <i className="k-line" />
        average
      </span>
      <span>
        <i className="k-band" />
        up to the peak
      </span>
      <span>
        <i className="k-sat" />
        {`${SATURATED_PCT}%+ for half the time`}
      </span>
      <span>
        <i className="k-warm" />
        {`${SATURATED_PCT}%+ for a fifth`}
      </span>
      <span>gap = no samples (machine off)</span>
    </div>
  );
}

export interface MachineUtilizationProps {
  machineId: string;
  /** The machine's live values from the wall stream; null when it reports none or we have none. */
  live: MachineMetrics | null;
  /** Agents on it right now, counted as the wall counts them. Null when this view cannot know. */
  work: { working: number; waiting: number } | null;
  range: MetricsRange;
  /** Given, the section shows its own range control (the drawer); the fleet page owns its own. */
  onRangeChange?: (range: MetricsRange) => void;
  /** Section heading. */
  title?: string;
  boardNow: number;
  fixtureMode: boolean;
  onUnauthorized: () => void;
  footer?: ReactNode;
}

/**
 * A machine's utilization over a range: the server's verdict first, then CPU / RAM / GPU /
 * Agents strips on one time axis as the evidence, then disk as a line of text.
 */
export function MachineUtilization({
  machineId,
  live,
  work,
  range,
  onRangeChange,
  title,
  boardNow,
  fixtureMode,
  onUnauthorized,
  footer,
}: MachineUtilizationProps) {
  const query = useMachineHistory(machineId, range, { fixtureMode, onUnauthorized });
  const data: MachineMetricsHistory | null = query.data;
  const summary = data?.summary ?? null;

  // Before the first answer, the empty frame covers the asked-for range ending now.
  const frameEnd = Math.floor(boardNow / 60_000) * 60_000;
  const domain = useMemo<TimeDomain>(
    () =>
      data
        ? { from: data.from, to: data.to, stepMs: data.stepSec * 1000 }
        : {
            from: frameEnd - METRICS_RANGE_MS[range],
            to: frameEnd,
            stepMs: METRICS_RANGE_STEP_SEC[range] * 1000,
          },
    [data, frameEnd, range],
  );
  const shownRange = data?.range ?? range;
  const ticks = useMemo(() => buildTicks(domain, shownRange), [domain, shownRange]);

  const points: readonly MetricsPoint[] = data?.points ?? NO_POINTS;
  const series = useMemo(() => {
    const cpu: PctSample[] = [];
    const mem: PctSample[] = [];
    const gpu: PctSample[] = [];
    const agents: AgentsSample[] = [];
    let hasGpu = false;
    for (const p of points) {
      cpu.push({ t: p.t, avg: p.cpuAvg, max: p.cpuMax, sat: p.cpuSatPct });
      mem.push({ t: p.t, avg: p.memPctAvg, max: p.memPctMax, sat: p.memSatPct });
      gpu.push({ t: p.t, avg: p.gpuAvg, max: p.gpuMax, sat: p.gpuSatPct });
      agents.push({ t: p.t, working: p.workingAvg, waiting: p.waitingAvg });
      if (p.gpuAvg !== null) hasGpu = true;
    }
    return { cpu, mem, gpu, agents, hasGpu, times: points.map((p) => p.t) };
  }, [points]);

  const scrub = useScrub(domain, series.times);
  const hover: Hover | null = scrub.hover;
  const hovered = hover && hover.index >= 0 ? points[hover.index] : null;
  const overGap = hover !== null && hovered === null;
  const latest = points.length > 0 ? points[points.length - 1] : null;

  const showGpu = live?.gpuPct != null || series.hasGpu;
  const agentsMax = agentsCeiling(series.agents, summary?.workingPeak ?? 0);
  const notBefore = summary?.recordingSince ?? null;

  const gap = <span className="quiet">no samples</span>;
  const none = <span className="quiet">no data yet</span>;

  // CPU
  let cpuRead: ReactNode = none;
  if (overGap) cpuRead = gap;
  else if (hovered) {
    cpuRead =
      hovered.cpuAvg === null ? (
        gap
      ) : (
        <>
          <em>avg</em>
          <b>{pct(hovered.cpuAvg)}</b>
          {hovered.cpuMax !== null && <span>{`· peak ${pct(hovered.cpuMax)}`}</span>}
          {hovered.coreMax !== null && <span>{`· core ${pct(hovered.coreMax)}`}</span>}
        </>
      );
  } else if (live) {
    cpuRead = (
      <>
        <em>now</em>
        <b className={severity(live.cpuPct)}>{pct(live.cpuPct)}</b>
        {live.coreMaxPct != null && <span>{`· core ${pct(live.coreMaxPct)}`}</span>}
      </>
    );
  } else if (latest?.cpuAvg != null) {
    cpuRead = (
      <>
        <em>latest</em>
        <b>{pct(latest.cpuAvg)}</b>
      </>
    );
  }

  // RAM
  let memRead: ReactNode = none;
  if (overGap) memRead = gap;
  else if (hovered) {
    memRead =
      hovered.memPctAvg === null ? (
        gap
      ) : (
        <>
          <em>avg</em>
          <b>{pct(hovered.memPctAvg)}</b>
          {hovered.memPctMax !== null && <span>{`· peak ${pct(hovered.memPctMax)}`}</span>}
          {notableSwap(hovered.swapUsedMaxMb) && (
            <span>{`· swap ${fmtMemoryMb(hovered.swapUsedMaxMb)}`}</span>
          )}
        </>
      );
  } else if (live && live.memTotalMb > 0) {
    memRead = (
      <>
        <em>now</em>
        <b className={severity((live.memUsedMb / live.memTotalMb) * 100)}>
          {gbPair(live.memUsedMb, live.memTotalMb)}
        </b>
        {notableSwap(live.swapUsedMb) && <span>{`· swap ${fmtMemoryMb(live.swapUsedMb)}`}</span>}
      </>
    );
  } else if (latest?.memPctAvg != null) {
    memRead = (
      <>
        <em>latest</em>
        <b>{pct(latest.memPctAvg)}</b>
      </>
    );
  }

  // GPU
  let gpuRead: ReactNode = none;
  if (overGap) gpuRead = gap;
  else if (hovered) {
    gpuRead =
      hovered.gpuAvg === null ? (
        gap
      ) : (
        <>
          <em>avg</em>
          <b>{pct(hovered.gpuAvg)}</b>
          {hovered.gpuMax !== null && <span>{`· peak ${pct(hovered.gpuMax)}`}</span>}
          {hovered.vramPctMax !== null && <span>{`· VRAM ${pct(hovered.vramPctMax)}`}</span>}
        </>
      );
  } else if (live?.gpuPct != null) {
    gpuRead = (
      <>
        <em>now</em>
        <b className={severity(live.gpuPct)}>{pct(live.gpuPct)}</b>
        {live.vramUsedMb != null && live.vramTotalMb != null && live.vramTotalMb > 0 && (
          <span>{`· VRAM ${gbPair(live.vramUsedMb, live.vramTotalMb)}`}</span>
        )}
      </>
    );
  } else if (latest?.gpuAvg != null) {
    gpuRead = (
      <>
        <em>latest</em>
        <b>{pct(latest.gpuAvg)}</b>
      </>
    );
  }

  // Agents. The two swatches double as the strip's legend.
  const agentsNow = hovered
    ? { tag: "avg", working: hovered.workingAvg, waiting: hovered.waitingAvg, peak: hovered.workingMax }
    : work
      ? { tag: "now", working: work.working, waiting: work.waiting, peak: null }
      : latest
        ? { tag: "latest", working: latest.workingAvg, waiting: latest.waitingAvg, peak: null }
        : null;
  const agentsRead: ReactNode = overGap ? (
    gap
  ) : agentsNow ? (
    <>
      <em>{agentsNow.tag}</em>
      <span className="mx-key">
        <i className="k-work" />
        working <b>{count(agentsNow.working)}</b>
      </span>
      <span className="mx-key">
        <i className="k-wait" />
        waiting on you <b>{count(agentsNow.waiting)}</b>
      </span>
      {agentsNow.peak !== null && agentsNow.peak > agentsNow.working && (
        <span>{`· peak ${agentsNow.peak}`}</span>
      )}
    </>
  ) : (
    none
  );

  const rangeWord = shownRange;
  const stat = (avg: number | null, max: number | null, extra?: string | null): ReactNode =>
    avg === null || max === null ? null : (
      <>
        {`${rangeWord} avg ${pct(avg)} · max ${pct(max)}`}
        {extra ? ` · ${extra}` : ""}
      </>
    );

  const evidence: string[] = [];
  if (summary) {
    evidence.push(`${hours(summary.busyHours)} busy h of ${hours(summary.onlineHours)} online h`);
    evidence.push("busy = 1+ agent working");
    if (summary.recordingSince !== null && data && summary.recordingSince > data.from) {
      evidence.push(`recording since ${since(summary.recordingSince, boardNow)}`);
    }
  }

  const status: ReactNode = query.error ? (
    <span className="mx-status err" role="status">
      <WarnIcon />
      <span>history unavailable</span>
      <button type="button" onClick={query.retry}>
        retry
      </button>
    </span>
  ) : live ? (
    <span className="mx-status">{`sampled ${fmtAge((boardNow - live.at) / 1000)} ago`}</span>
  ) : null;

  return (
    <div className="mx-util">
      {(title || onRangeChange || status) && (
        <div className="mx-util-head">
          {title && <h4 className="mp-sec-title">{title}</h4>}
          {status}
          {onRangeChange && (
            <RangeControl
              value={range}
              onChange={onRangeChange}
              sparse={summary ? sparseRanges(summary.recordingSince, boardNow) : undefined}
            />
          )}
        </div>
      )}

      <div className={`mx-body${query.stale ? " stale" : ""}`} aria-busy={query.loading}>
        <div className="mx-verdict">
          {summary ? (
            <>
              <VerdictChip verdict={summary.verdict} label={summary.label} />
              <div className="mx-claim">
                <p>{claimText(summary)}</p>
                <p className="mx-evidence">{evidence.join(" · ")}</p>
              </div>
            </>
          ) : (
            <div className="mx-claim">
              <p className="quiet">
                {query.error
                  ? "No history to judge from. Live values below keep updating."
                  : "Loading history…"}
              </p>
            </div>
          )}
        </div>

        <div className="mx-strips" role="group" aria-label="Utilization history" {...scrub.bind}>
          <Strip
            name="CPU"
            stat={summary && stat(summary.cpuAvg, summary.cpuMax)}
            readout={cpuRead}
            scale={PCT_SCALE}
            marks={PCT_MARKS}
            plot={<PctPlot domain={domain} ticks={ticks} samples={series.cpu} notBefore={notBefore} />}
            rug={<Rug domain={domain} samples={series.cpu} />}
            hover={hover}
            dot={hovered?.cpuAvg}
          />
          <Strip
            name="RAM"
            stat={
              summary &&
              stat(
                summary.memPctAvg,
                summary.memPctMax,
                notableSwap(summary.swapUsedMaxMb)
                  ? `swap up to ${fmtMemoryMb(summary.swapUsedMaxMb)}`
                  : null,
              )
            }
            readout={memRead}
            scale={PCT_SCALE}
            marks={PCT_MARKS}
            plot={<PctPlot domain={domain} ticks={ticks} samples={series.mem} notBefore={notBefore} />}
            rug={<Rug domain={domain} samples={series.mem} />}
            hover={hover}
            dot={hovered?.memPctAvg}
          />
          {showGpu && (
            <Strip
              name="GPU"
              note={shortGpuName(live?.gpuName ?? data?.summary.gpuName)}
              stat={summary && stat(summary.gpuAvg, summary.gpuMax)}
              readout={gpuRead}
              scale={PCT_SCALE}
              marks={PCT_MARKS}
              plot={<PctPlot domain={domain} ticks={ticks} samples={series.gpu} notBefore={notBefore} />}
              rug={<Rug domain={domain} samples={series.gpu} />}
              hover={hover}
              dot={hovered?.gpuAvg}
            />
          )}
          <Strip
            name="Agents"
            stat={
              summary &&
              `${rangeWord} ${hours(summary.agentHours)} agent-h · peak ${summary.workingPeak} working`
            }
            readout={agentsRead}
            scale={[
              { at: 0, label: "0" },
              { at: 50, label: count(agentsMax / 2) },
              { at: 100, label: String(agentsMax) },
            ]}
            plot={<AgentsPlot domain={domain} ticks={ticks} samples={series.agents} yMax={agentsMax} />}
            hover={hover}
            short
          />
          <TimeAxis
            domain={domain}
            ticks={ticks}
            hover={hover}
            range={shownRange}
            trackRef={scrub.trackRef}
          />
        </div>

        <Legend />
        <DiskLine
          freeMb={live?.diskFreeMb ?? summary?.diskFreeLatestMb ?? null}
          summary={summary}
          range={shownRange}
        />
      </div>

      {footer}
    </div>
  );
}

const NO_POINTS: readonly MetricsPoint[] = [];
