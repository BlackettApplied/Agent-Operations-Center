/**
 * Hand-rolled SVG chart pieces for utilization history.
 *
 * The SVG holds geometry only: a 1000 x 100 viewBox stretched to the plot box
 * (`preserveAspectRatio="none"`, non-scaling strokes). Every label is HTML in rem, so charts
 * scale with the rest of the wall. Charts carry the `mx-svg` class because the base layer styles
 * a bare `svg` as a 1em icon.
 */
import type { HourCell, MetricsRange, MetricsVerdict } from "@aoc/protocol";
import { SATURATED_PCT, SATURATED_SHARE, WARM_PCT, WARM_SHARE } from "@aoc/protocol";
import {
  type KeyboardEvent,
  memo,
  type PointerEvent,
  type ReactNode,
  type RefObject,
  useCallback,
  useMemo,
  useRef,
  useState,
} from "react";
import { METRICS_RANGES } from "../../lib/metricsApi";

const VB_W = 1000;
const VB_H = 100;

const pad2 = (n: number): string => String(n).padStart(2, "0");
const WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

export function fmtDay(epochMs: number): string {
  const d = new Date(epochMs);
  return `${MONTHS[d.getMonth()]} ${d.getDate()}`;
}

export function fmtHourMinute(epochMs: number): string {
  const d = new Date(epochMs);
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

/** The time a hovered bucket starts, as precise as the range needs. */
export function fmtBucketTime(epochMs: number, range: MetricsRange): string {
  const d = new Date(epochMs);
  const clock = fmtHourMinute(epochMs);
  return range === "30d" ? `${fmtDay(epochMs)} ${clock}` : `${WEEKDAYS[d.getDay()]} ${clock}`;
}

// --- time domain, ticks -------------------------------------------------------------------

export interface TimeDomain {
  from: number;
  to: number;
  /** Bucket width. */
  stepMs: number;
}

export interface Tick {
  t: number;
  label: string;
  /** Minor ticks keep their gridline but lose their label on a phone. */
  minor: boolean;
}

/** Ticks on viewer-local boundaries: every 3 h, every midnight, or every Monday. */
export function buildTicks(domain: TimeDomain, range: MetricsRange): Tick[] {
  const ticks: Tick[] = [];
  const d = new Date(domain.from);
  if (range === "24h") {
    d.setMinutes(0, 0, 0);
    while (d.getTime() <= domain.to) {
      const h = d.getHours();
      if (d.getTime() >= domain.from && h % 3 === 0) {
        ticks.push({
          t: d.getTime(),
          label: h === 0 ? WEEKDAYS[d.getDay()] : `${pad2(h)}:00`,
          minor: h % 6 !== 0,
        });
      }
      d.setHours(h + 1);
    }
    return ticks;
  }
  d.setHours(0, 0, 0, 0);
  while (d.getTime() <= domain.to) {
    if (d.getTime() >= domain.from) {
      if (range === "7d") {
        ticks.push({ t: d.getTime(), label: WEEKDAYS[d.getDay()], minor: false });
      } else if (d.getDay() === 1) {
        ticks.push({ t: d.getTime(), label: fmtDay(d.getTime()), minor: false });
      }
    }
    d.setDate(d.getDate() + 1);
  }
  return ticks;
}

const frac = (domain: TimeDomain, t: number): number =>
  Math.min(1, Math.max(0, (t - domain.from) / (domain.to - domain.from)));

const n1 = (v: number): string => (Math.round(v * 10) / 10).toString();

/** Split a series into runs of adjacent buckets; a missing bucket (machine off) ends a run. */
function runsOf<T extends { t: number }>(points: readonly T[], stepMs: number): T[][] {
  const runs: T[][] = [];
  let run: T[] = [];
  for (const p of points) {
    if (run.length > 0 && p.t - run[run.length - 1].t > stepMs * 1.5) {
      runs.push(run);
      run = [];
    }
    run.push(p);
  }
  if (run.length > 0) runs.push(run);
  return runs;
}

// --- scrubbing: one hairline for a group of strips ------------------------------------------

export interface Hover {
  /** Index into the group's points, or -1 over a gap (no samples there). */
  index: number;
  /** Where the hairline sits, as a fraction of the plot width. */
  x: number;
  /** Bucket start, or the raw time over a gap. */
  t: number;
}

export interface Scrub {
  hover: Hover | null;
  /** Put on an element that spans exactly the plots' width. */
  trackRef: RefObject<HTMLDivElement | null>;
  bind: {
    tabIndex: number;
    onPointerMove: (e: PointerEvent<HTMLElement>) => void;
    onPointerDown: (e: PointerEvent<HTMLElement>) => void;
    onPointerLeave: (e: PointerEvent<HTMLElement>) => void;
    onKeyDown: (e: KeyboardEvent<HTMLElement>) => void;
    onBlur: () => void;
  };
}

/**
 * Pointer and keyboard scrubbing over a shared time axis. `times` are the bucket starts of the
 * group's points, ascending. A mouse clears on leave; a touch keeps its hairline until the next
 * tap, so the readout can be read after the finger lifts.
 */
export function useScrub(domain: TimeDomain, times: readonly number[]): Scrub {
  const trackRef = useRef<HTMLDivElement | null>(null);
  const [hover, setHover] = useState<Hover | null>(null);

  const at = useCallback(
    (index: number): Hover => ({
      index,
      x: frac(domain, times[index] + domain.stepMs / 2),
      t: times[index],
    }),
    [domain, times],
  );

  const locate = useCallback(
    (clientX: number): Hover | null => {
      const el = trackRef.current;
      if (!el) return null;
      const rect = el.getBoundingClientRect();
      if (rect.width <= 0) return null;
      const f = (clientX - rect.left) / rect.width;
      if (f < 0 || f > 1) return null;
      const t = domain.from + f * (domain.to - domain.from);
      let lo = 0;
      let hi = times.length - 1;
      let idx = -1;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        if (times[mid] <= t) {
          idx = mid;
          lo = mid + 1;
        } else {
          hi = mid - 1;
        }
      }
      if (idx >= 0 && t < times[idx] + domain.stepMs) return at(idx);
      return { index: -1, x: Math.round(f * 500) / 500, t };
    },
    [domain, times, at],
  );

  const update = useCallback((next: Hover | null) => {
    setHover((prev) => {
      if (prev === next) return prev;
      // `t` too: when the buckets roll over, the same index and x can name a different bucket.
      if (prev && next && prev.index === next.index && prev.x === next.x && prev.t === next.t) return prev;
      return next;
    });
  }, []);

  // A hover from a previous range points into an array that is gone.
  const live = hover && (hover.index < 0 || times[hover.index] === hover.t) ? hover : null;

  return {
    hover: live,
    trackRef,
    bind: {
      tabIndex: 0,
      onPointerMove: (e) => {
        if (e.pointerType === "touch" && e.buttons === 0) return;
        update(locate(e.clientX));
      },
      onPointerDown: (e) => {
        if (e.pointerType !== "touch") return;
        const next = locate(e.clientX);
        update(next && live && next.index === live.index && next.index >= 0 ? null : next);
      },
      onPointerLeave: (e) => {
        if (e.pointerType !== "touch") update(null);
      },
      onKeyDown: (e) => {
        if (e.key === "Escape" && live) {
          e.stopPropagation();
          update(null);
          return;
        }
        if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
        if (times.length === 0) return;
        e.preventDefault();
        const from = live && live.index >= 0 ? live.index : times.length;
        const next = Math.min(times.length - 1, Math.max(0, from + (e.key === "ArrowLeft" ? -1 : 1)));
        update(at(next));
      },
      onBlur: () => update(null),
    },
  };
}

// --- plots ----------------------------------------------------------------------------------

function Grid({ domain, ticks }: { domain: TimeDomain; ticks: readonly Tick[] }) {
  return (
    <>
      {ticks.map((tick) => {
        const x = n1(frac(domain, tick.t) * VB_W);
        return <line key={tick.t} className="mx-grid" x1={x} x2={x} y1={0} y2={VB_H} />;
      })}
    </>
  );
}

export interface PctSample {
  t: number;
  avg: number | null;
  max: number | null;
  /** Share of the bucket's samples at or above SATURATED_PCT (drives the rug). */
  sat: number | null;
}

/**
 * Percent strip: the bucket average as a line, average-to-peak as a band, on a fixed 0-100
 * scale so strips compare across machines. `notBefore` shades the part of the range from before
 * recording started.
 */
export const PctPlot = memo(function PctPlot({
  domain,
  ticks,
  samples,
  notBefore,
}: {
  domain: TimeDomain;
  ticks: readonly Tick[];
  samples: readonly PctSample[];
  notBefore: number | null;
}) {
  const paths = useMemo(() => {
    const y = (v: number): string => n1(VB_H - Math.min(100, Math.max(0, v)));
    const x = (t: number): string => n1(frac(domain, t) * VB_W);
    let line = "";
    let area = "";
    let band = "";
    const present = samples.filter((s): s is PctSample & { avg: number } => s.avg !== null);
    for (const run of runsOf(present, domain.stepMs)) {
      const x0 = x(run[0].t);
      const x1 = x(run[run.length - 1].t + domain.stepMs);
      const mids = run.map((s) => x(s.t + domain.stepMs / 2));
      const last = run[run.length - 1];
      const avgLine = `${x0},${y(run[0].avg)} ${run.map((s, i) => `${mids[i]},${y(s.avg)}`).join(" ")} ${x1},${y(last.avg)}`;
      line += `M${avgLine.replace(/ /g, "L")}`;
      area += `M${avgLine.replace(/ /g, "L")}L${x1},${VB_H}L${x0},${VB_H}Z`;
      const top = (s: PctSample & { avg: number }): string => y(Math.max(s.avg, s.max ?? s.avg));
      const back = [
        `${x1},${y(last.avg)}`,
        ...run.map((s, i) => `${mids[i]},${y(s.avg)}`).reverse(),
        `${x0},${y(run[0].avg)}`,
      ].join("L");
      band += `M${x0},${top(run[0])}L${run.map((s, i) => `${mids[i]},${top(s)}`).join("L")}L${x1},${top(last)}L${back}Z`;
    }
    return { line, area, band };
  }, [domain, samples]);

  const before = notBefore !== null && notBefore > domain.from ? frac(domain, notBefore) * VB_W : 0;

  return (
    <svg
      className="mx-svg"
      viewBox={`0 0 ${VB_W} ${VB_H}`}
      preserveAspectRatio="none"
      aria-hidden="true"
    >
      {before > 0 && <rect className="mx-before" x={0} y={0} width={n1(before)} height={VB_H} />}
      <Grid domain={domain} ticks={ticks} />
      <line className="mx-grid" x1={0} x2={VB_W} y1={50} y2={50} />
      <path className="mx-area" d={paths.area} />
      <path className="mx-band" d={paths.band} />
      <line className="mx-thr warm" x1={0} x2={VB_W} y1={VB_H - WARM_PCT} y2={VB_H - WARM_PCT} />
      <line
        className="mx-thr sat"
        x1={0}
        x2={VB_W}
        y1={VB_H - SATURATED_PCT}
        y2={VB_H - SATURATED_PCT}
      />
      <path className="mx-line" d={paths.line} />
    </svg>
  );
});

/**
 * Saturation rug, from the per-sample counts (not the bucket average, which understates long
 * buckets): full-height coral when at least half the bucket was at/above 92%, half-height amber
 * from a fifth. Height carries the level for anyone who cannot split the two hues.
 */
export const Rug = memo(function Rug({
  domain,
  samples,
}: {
  domain: TimeDomain;
  samples: readonly PctSample[];
}) {
  const rects = useMemo(() => {
    const out: { key: number; x: number; w: number; sat: boolean }[] = [];
    for (const s of samples) {
      if (s.sat === null || s.sat < WARM_SHARE) continue;
      const x0 = frac(domain, s.t) * VB_W;
      const x1 = frac(domain, s.t + domain.stepMs) * VB_W;
      if (x1 <= x0) continue;
      const sat = s.sat >= SATURATED_SHARE;
      const prev = out[out.length - 1];
      // Merge neighbours of the same level: fewer nodes, and no hairline seams between them.
      if (prev && prev.sat === sat && Math.abs(prev.x + prev.w - x0) < 0.01) prev.w = x1 - prev.x;
      else out.push({ key: s.t, x: x0, w: x1 - x0, sat });
    }
    return out;
  }, [domain, samples]);

  return (
    <svg className="mx-svg" viewBox={`0 0 ${VB_W} 10`} preserveAspectRatio="none" aria-hidden="true">
      {rects.map((r) => (
        <rect
          key={r.key}
          className={r.sat ? "mx-rug-sat" : "mx-rug-warm"}
          x={n1(r.x)}
          width={n1(r.w)}
          y={r.sat ? 0 : 5}
          height={r.sat ? 10 : 5}
        />
      ))}
    </svg>
  );
});

export interface AgentsSample {
  t: number;
  working: number;
  waiting: number;
}

/** A round y-maximum for agent counts, never below 2. */
export function agentsCeiling(samples: readonly AgentsSample[], peak = 0): number {
  let max = Math.max(2, peak);
  for (const s of samples) max = Math.max(max, s.working + s.waiting);
  const top = Math.ceil(max);
  if (top <= 8) return top + (top % 2);
  if (top <= 20) return Math.ceil(top / 4) * 4;
  return Math.ceil(top / 10) * 10;
}

/** Agents as steps, stacked by state: working (blue) with waiting-on-you (amber) on top. */
export const AgentsPlot = memo(function AgentsPlot({
  domain,
  ticks,
  samples,
  yMax,
}: {
  domain: TimeDomain;
  ticks: readonly Tick[];
  samples: readonly AgentsSample[];
  yMax: number;
}) {
  const paths = useMemo(() => {
    const y = (v: number): string => n1(VB_H - (Math.min(yMax, Math.max(0, v)) / yMax) * VB_H);
    const x = (t: number): string => n1(frac(domain, t) * VB_W);
    let work = "";
    let workTop = "";
    let wait = "";
    for (const run of runsOf(samples, domain.stepMs)) {
      const x0 = x(run[0].t);
      const x1 = x(run[run.length - 1].t + domain.stepMs);
      let top = "";
      for (const s of run) top += `${top ? "L" : "M"}${x(s.t)},${y(s.working)}L${x(s.t + domain.stepMs)},${y(s.working)}`;
      workTop += top;
      work += `${top}L${x1},${VB_H}L${x0},${VB_H}Z`;
      for (const s of run) {
        if (s.waiting <= 0) continue;
        const a = x(s.t);
        const b = x(s.t + domain.stepMs);
        wait += `M${a},${y(s.working)}L${a},${y(s.working + s.waiting)}L${b},${y(s.working + s.waiting)}L${b},${y(s.working)}Z`;
      }
    }
    return { work, workTop, wait };
  }, [domain, samples, yMax]);

  return (
    <svg
      className="mx-svg"
      viewBox={`0 0 ${VB_W} ${VB_H}`}
      preserveAspectRatio="none"
      aria-hidden="true"
    >
      <Grid domain={domain} ticks={ticks} />
      <line className="mx-grid" x1={0} x2={VB_W} y1={50} y2={50} />
      <path className="mx-wait" d={paths.wait} />
      <path className="mx-work" d={paths.work} />
      <path className="mx-line step" d={paths.workTop} />
    </svg>
  );
});

// --- strip chrome ---------------------------------------------------------------------------

export interface AxisMark {
  /** Position from the bottom, 0-100. */
  at: number;
  label: string;
}

/**
 * One strip: a heading row (name, range stats, readout), the plot between a left scale and a
 * right gutter for threshold labels, and an optional rug under the plot.
 */
export function Strip({
  name,
  note,
  stat,
  readout,
  scale,
  marks,
  plot,
  rug,
  hover,
  dot,
  short,
}: {
  name: string;
  note?: string | null;
  stat?: ReactNode;
  readout: ReactNode;
  scale: readonly AxisMark[];
  marks?: readonly AxisMark[];
  plot: ReactNode;
  rug?: ReactNode;
  hover: Hover | null;
  /** Height (0-100) of the hovered value, to pin a dot on the line. */
  dot?: number | null;
  short?: boolean;
}) {
  const left = hover ? `${hover.x * 100}%` : undefined;
  return (
    <div className={`mx-strip${short ? " short" : ""}`}>
      <div className="mx-head">
        <span className="mx-name">{name}</span>
        {note && <span className="mx-note">{note}</span>}
        {stat && <span className="mx-stat">{stat}</span>}
        <span className="mx-read" aria-live="off">
          {readout}
        </span>
      </div>
      <div className="mx-scale" aria-hidden="true">
        {scale.map((m) => (
          <span key={m.at} style={{ bottom: `${m.at}%` }}>
            {m.label}
          </span>
        ))}
      </div>
      <div className="mx-plot">
        {plot}
        {hover && <i className="mx-hair" style={{ left }} />}
        {hover && dot != null && (
          <i className="mx-dot" style={{ left, bottom: `${Math.min(100, Math.max(0, dot))}%` }} />
        )}
      </div>
      <div className="mx-marks" aria-hidden="true">
        {marks?.map((m) => (
          <span key={m.at} className={`at-${m.at}`} style={{ bottom: `${m.at}%` }}>
            {m.label}
          </span>
        ))}
      </div>
      {rug && (
        <div className="mx-rug">
          {rug}
          {hover && <i className="mx-hair" style={{ left }} />}
        </div>
      )}
    </div>
  );
}

/** The shared x axis under a group of strips; the hovered bucket's time rides on it. */
export function TimeAxis({
  domain,
  ticks,
  hover,
  range,
  trackRef,
}: {
  domain: TimeDomain;
  ticks: readonly Tick[];
  hover: Hover | null;
  range: MetricsRange;
  trackRef: RefObject<HTMLDivElement | null>;
}) {
  return (
    <div className={`mx-axis${hover ? " hovering" : ""}`}>
      <div className="mx-axis-track" ref={trackRef}>
        {ticks.map((tick) => (
          <span
            key={tick.t}
            className={tick.minor ? "minor" : undefined}
            style={{ left: `${frac(domain, tick.t) * 100}%` }}
          >
            {tick.label}
          </span>
        ))}
        {hover && (
          <b style={{ left: `clamp(3.4rem, ${hover.x * 100}%, calc(100% - 3.4rem))` }}>
            {fmtBucketTime(hover.t, range)}
          </b>
        )}
      </div>
    </div>
  );
}

// --- small pieces ---------------------------------------------------------------------------

/** 24h / 7d / 30d. `sparse` ranges reach back past the start of recording and are dimmed. */
export function RangeControl({
  value,
  onChange,
  sparse,
}: {
  value: MetricsRange;
  onChange: (range: MetricsRange) => void;
  sparse?: readonly MetricsRange[];
}) {
  return (
    <div className="mx-range" role="group" aria-label="Time range">
      {METRICS_RANGES.map((r) => {
        const dim = sparse?.includes(r) ?? false;
        return (
          <button
            key={r}
            type="button"
            className={dim ? "sparse" : undefined}
            aria-pressed={value === r}
            title={dim ? "Recording started more recently than this range goes back" : undefined}
            onClick={() => onChange(r)}
          >
            {r}
          </button>
        );
      })}
    </div>
  );
}

/** Ranges whose shorter neighbour already shows all recorded history. */
export function sparseRanges(recordingSince: number | null, now: number): MetricsRange[] {
  if (recordingSince === null) return ["7d", "30d"];
  const age = now - recordingSince;
  const out: MetricsRange[] = [];
  if (age < 24 * 3_600_000) out.push("7d");
  if (age < 7 * 24 * 3_600_000) out.push("30d");
  return out;
}

export type VerdictTone = "high" | "warn" | "ok" | "low" | "none";

export function verdictTone(verdict: MetricsVerdict): VerdictTone {
  switch (verdict) {
    case "cpu_bound":
    case "gpu_bound":
    case "ram_tight":
      return "high";
    case "running_warm":
      return "warn";
    case "headroom":
      return "ok";
    case "underused":
      return "low";
    default:
      return "none";
  }
}

/** The verdict chip. A level mark (full, half, none) backs the color up. */
export function VerdictChip({ verdict, label }: { verdict: MetricsVerdict; label: string }) {
  const tone = verdictTone(verdict);
  return (
    <span className={`mx-chip ${tone}`}>
      {(tone === "high" || tone === "warn") && <i aria-hidden="true" />}
      {label}
    </span>
  );
}

const CELL_WORD: Record<HourCell["state"], string> = {
  off: "off",
  idle: "idle",
  busy: "busy, headroom",
  warm: "busy, running warm",
  saturated: "busy, saturated",
};

/** "Typical day": one cell per local hour, four discrete states, taller as it gets worse. */
export function DayStrip({ hours }: { hours: readonly HourCell[] }) {
  const byHour = new Map(hours.map((c) => [c.hour, c]));
  const cells = Array.from({ length: 24 }, (_, h) => byHour.get(h) ?? null);
  const worst = cells.filter((c) => c && (c.state === "saturated" || c.state === "warm"));
  const summary =
    worst.length > 0
      ? `Typical day: warm or saturated in ${worst.length} of 24 hours`
      : "Typical day: no warm or saturated hours";
  return (
    <span className="mx-day" role="img" aria-label={summary}>
      {cells.map((c, h) => {
        const state = c?.state ?? "off";
        const detail =
          !c || state === "off"
            ? "no samples"
            : `${CELL_WORD[state]} · agents working ${c.busyPct}% of the hour${
                c.busyPct > 0 ? ` · saturated ${c.satPct}% of that` : ""
              }`;
        return <i key={h} className={state} title={`${pad2(h)}:00 · ${detail}`} />;
      })}
    </span>
  );
}

/** Hour labels for the column above a list of day strips. */
export function DayStripScale() {
  return (
    <div className="mx-day-scale" aria-hidden="true">
      <span style={{ gridColumn: "1 / span 6" }}>0h</span>
      <span style={{ gridColumn: "7 / span 6" }}>6</span>
      <span style={{ gridColumn: "13 / span 6" }}>12</span>
      <span style={{ gridColumn: "19 / span 6" }}>18</span>
    </div>
  );
}
