import type {
  FleetMachineMetrics,
  FleetMetrics,
  Machine,
  MetricsRange,
  MetricsSummary,
  QuotaHistory,
} from "@aoc/protocol";
import { SATURATED_PCT } from "@aoc/protocol";
import { type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { setStaticTabStatus } from "../hooks/useTabStatus";
import { fmtClock, machineConnectivityLabel, quotaProviderLabel } from "../lib/format";
import { parseMetricsRange, useAccountsUsage, useFleetMetrics, useQuotaHistory } from "../lib/metricsApi";
import { ArrowLeftIcon, BeaconIcon, WarnIcon } from "./Icons";
import { AccountValue, accountBandId, hasAccountValue, monthUsd, monthWhen } from "./metrics/AccountValue";
import {
  type AgentsSample,
  AgentsPlot,
  agentsCeiling,
  buildTicks,
  DayStrip,
  DayStripScale,
  fmtDay,
  fmtHourMinute,
  type PctSample,
  PctPlot,
  RangeControl,
  sparseRanges,
  Strip,
  TimeAxis,
  type TimeDomain,
  useScrub,
  VerdictChip,
  verdictTone,
} from "./metrics/charts";
import { claimText, MachineUtilization } from "./metrics/MachineUtilization";

export interface MetricsPageProps {
  fixtureMode: boolean;
  /** Live machines from the wall stream; empty until its first snapshot. */
  machineById: Record<string, Machine>;
  boardNow: number;
  onBackToWall: () => void;
  onUnauthorized: () => void;
}

/** Quota weeks of account value on the page: enough to see a plan change as a step. */
const USAGE_WEEKS = 8;

const pct = (v: number | null): string => (v === null ? "–" : `${Math.round(v)}`);
const count = (v: number): string => (Number.isInteger(v) ? String(v) : v.toFixed(1));
const hours = (v: number): string => (v >= 10 ? String(Math.round(v)) : String(Math.round(v * 10) / 10));

/** When an answer was computed: the time, with the day once it is no longer today's. */
function fmtAsOf(epochMs: number): string {
  const sameDay = new Date(epochMs).toDateString() === new Date().toDateString();
  return sameDay ? fmtHourMinute(epochMs) : `${fmtDay(epochMs)} ${fmtHourMinute(epochMs)}`;
}

/** The resource most often saturated while busy: the number the ranking turns on. */
function worstShare(s: MetricsSummary): { name: string; pct: number } | null {
  const shares: [string, number | null][] = [
    ["CPU", s.cpuSatBusyPct],
    ["RAM", s.memSatBusyPct],
    ["GPU", s.gpuSatBusyPct],
  ];
  let best: { name: string; pct: number } | null = null;
  for (const [name, value] of shares) {
    if (value !== null && (best === null || value > best.pct)) best = { name, pct: value };
  }
  return best;
}

function Clock() {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, []);
  return <time className="clock">{fmtClock(now)}</time>;
}

/** Agents across the fleet: the one series that sums across machines. */
function FleetAgents({ fleet }: { fleet: FleetMetrics }) {
  const domain = useMemo<TimeDomain>(
    () => ({ from: fleet.from, to: fleet.to, stepMs: fleet.stepSec * 1000 }),
    [fleet],
  );
  const ticks = useMemo(() => buildTicks(domain, fleet.range), [domain, fleet.range]);
  const { samples, times, peak, avg } = useMemo(() => {
    const out: AgentsSample[] = [];
    let top = 0;
    let sum = 0;
    for (const a of fleet.agents) {
      out.push({ t: a.t, working: a.workingAvg, waiting: a.waitingAvg });
      top = Math.max(top, a.workingMax);
      sum += a.workingAvg;
    }
    return {
      samples: out,
      times: out.map((s) => s.t),
      peak: top,
      avg: out.length > 0 ? sum / out.length : 0,
    };
  }, [fleet]);
  const yMax = agentsCeiling(samples, peak);
  const scrub = useScrub(domain, times);
  const hovered = scrub.hover && scrub.hover.index >= 0 ? fleet.agents[scrub.hover.index] : null;
  const latest = fleet.agents.length > 0 ? fleet.agents[fleet.agents.length - 1] : null;
  const shown = hovered ?? latest;

  let readout: ReactNode = <span className="quiet">no data yet</span>;
  if (scrub.hover && !hovered) readout = <span className="quiet">no samples</span>;
  else if (shown) {
    readout = (
      <>
        <em>{hovered ? "avg" : "latest"}</em>
        <span className="mx-key">
          <i className="k-work" />
          working <b>{count(shown.workingAvg)}</b>
        </span>
        <span className="mx-key">
          <i className="k-wait" />
          waiting on you <b>{count(shown.waitingAvg)}</b>
        </span>
        {hovered && hovered.workingMax > hovered.workingAvg && (
          <span>{`· peak ${hovered.workingMax}`}</span>
        )}
      </>
    );
  }

  return (
    <div className="mx-strips mxp-agents" role="group" aria-label="Agents across the fleet" {...scrub.bind}>
      <Strip
        name="Agents"
        note="all machines"
        stat={samples.length > 0 && `${fleet.range} peak ${peak} · avg ${avg.toFixed(1)} working`}
        readout={readout}
        scale={[
          { at: 0, label: "0" },
          { at: 50, label: count(yMax / 2) },
          { at: 100, label: String(yMax) },
        ]}
        plot={<AgentsPlot domain={domain} ticks={ticks} samples={samples} yMax={yMax} />}
        hover={scrub.hover}
      />
      <TimeAxis
        domain={domain}
        ticks={ticks}
        hover={scrub.hover}
        range={fleet.range}
        trackRef={scrub.trackRef}
      />
    </div>
  );
}

/** Weekly or monthly quota used per account (a series per pool, for an account with several) over the
 *  range, on the fleet chart's time axis. A drop is a reset (or a switch to a fresh
 *  account's figures). */
function QuotaTrends({ fleet, quotas, monthly }: { fleet: FleetMetrics; quotas: QuotaHistory; monthly: boolean }) {
  const domain = useMemo<TimeDomain>(
    () => ({ from: fleet.from, to: fleet.to, stepMs: quotas.stepSec * 1000 }),
    [fleet.from, fleet.to, quotas.stepSec],
  );
  const ticks = useMemo(() => buildTicks(domain, fleet.range), [domain, fleet.range]);
  const series = useMemo(
    () =>
      quotas.accounts.map((a) => ({
        a,
        samples: a.points.map<PctSample>((p) => ({ t: p.at, avg: p.usedPct, max: p.usedPct, sat: null })),
      })),
    [quotas],
  );
  const times = useMemo(() => {
    const all = new Set<number>();
    for (const s of series) for (const p of s.samples) all.add(p.t);
    return [...all].sort((x, y) => x - y);
  }, [series]);
  const scrub = useScrub(domain, times);
  const at = scrub.hover && scrub.hover.index >= 0 ? times[scrub.hover.index] : null;

  return (
    <div className="mx-strips mxp-quotas" role="group" aria-label={monthly ? "Quota by account" : "Weekly quota by account"} {...scrub.bind}>
      {series.map(({ a, samples }) => {
        const last = samples.length > 0 ? samples[samples.length - 1] : null;
        const hovered = at === null ? null : (samples.find((p) => p.t === at) ?? null);
        const shown = scrub.hover ? hovered : last;
        const peak = samples.reduce((m, p) => Math.max(m, p.avg ?? 0), 0);
        return (
          <Strip
            key={`${a.provider}:${a.account}:${a.pool ?? ""}`}
            name={a.label ?? a.account}
            note={<span data-provider={a.provider}>{quotaProviderLabel(a.provider, a.pool)}</span>}
            stat={samples.length > 0 && `${fleet.range} peak ${Math.round(peak)}% used`}
            readout={
              shown && shown.avg !== null ? (
                <>
                  <em>{scrub.hover ? "used" : "latest"}</em>
                  <b>{`${Math.round(shown.avg)}%`}</b>
                </>
              ) : (
                <span className="quiet">no reading</span>
              )
            }
            scale={[
              { at: 0, label: "0" },
              { at: 50, label: "50" },
              { at: 100, label: "100" },
            ]}
            plot={<PctPlot domain={domain} ticks={ticks} samples={samples} notBefore={null} />}
            hover={scrub.hover}
            dot={shown?.avg ?? null}
            short
          />
        );
      })}
      <TimeAxis
        domain={domain}
        ticks={ticks}
        hover={scrub.hover}
        range={fleet.range}
        trackRef={scrub.trackRef}
      />
    </div>
  );
}

function MachineRow({
  row,
  machine,
  open,
  onToggle,
  children,
}: {
  row: FleetMachineMetrics;
  machine: Machine | undefined;
  open: boolean;
  onToggle: () => void;
  children: ReactNode;
}) {
  const s = row.summary;
  const worst = worstShare(s);
  const tone = verdictTone(s.verdict);
  return (
    <div className={`mxp-row tone-${tone}${open ? " open" : ""}`} id={`mxp-${row.machineId}`}>
      <button type="button" className="mxp-row-btn" aria-expanded={open} onClick={onToggle}>
        <span className="mxp-name">
          {machine && <span className={`ms-dot ${machineConnectivityLabel(machine)}`} aria-hidden="true" />}
          <span>{row.name}</span>
        </span>
        <span className="mxp-verdict">
          <VerdictChip verdict={s.verdict} label={s.label} />
        </span>
        <span className="mxp-nums">
          <span className="mxp-num" data-label="saturated">
            {worst && s.busyHours > 0 && worst.pct >= 0.5 ? (
              <>
                {worst.name} <b>{`${Math.round(worst.pct)}%`}</b>
              </>
            ) : (
              <i>{s.busyHours > 0 ? "0%" : "–"}</i>
            )}
          </span>
          <span className="mxp-num" data-label="CPU avg/max">
            {s.cpuAvg === null ? "–" : `${pct(s.cpuAvg)} / ${pct(s.cpuMax)}%`}
          </span>
          <span className="mxp-num" data-label="RAM avg/max">
            {s.memPctAvg === null ? "–" : `${pct(s.memPctAvg)} / ${pct(s.memPctMax)}%`}
            {s.memTotalMb !== null && <i>{` of ${Math.round(s.memTotalMb / 1024)} GB`}</i>}
          </span>
          <span className="mxp-num" data-label="agent-h">
            {hours(s.agentHours)}
          </span>
        </span>
        <span className="mxp-daycell">
          <DayStrip hours={row.hours} />
        </span>
        <span className="mxp-chev" aria-hidden="true">
          {open ? "–" : "+"}
        </span>
      </button>
      {open && <div className="mxp-expand">{children}</div>}
    </div>
  );
}

function readLink(): { range: MetricsRange; machine: string | null; account: string | null } {
  const params = new URLSearchParams(window.location.search);
  return {
    range: parseMetricsRange(params.get("range")) ?? "7d",
    machine: params.get("machine"),
    // `provider:account`, from an account card on the wall.
    account: params.get("account"),
  };
}

export function MetricsPage({
  fixtureMode,
  machineById,
  boardNow,
  onBackToWall,
  onUnauthorized,
}: MetricsPageProps) {
  const [range, setRange] = useState<MetricsRange>(() => readLink().range);
  const [openId, setOpenId] = useState<string | null>(() => readLink().machine);
  const query = useFleetMetrics(range, { fixtureMode, onUnauthorized });
  const fleet = query.data;
  const quotaQuery = useQuotaHistory(range, { fixtureMode, onUnauthorized });
  const quotas = quotaQuery.data;
  const monthly = quotas?.accounts.some(a => a.provider === "grok" && a.pool === "month") ?? false;
  const usageQuery = useAccountsUsage(USAGE_WEEKS, { fixtureMode, onUnauthorized });
  const usage = usageQuery.data;

  useEffect(() => {
    setStaticTabStatus("Fleet metrics · AOC");
  }, []);

  // Keep the address a deep link to what is on screen: /metrics?machine=<id>&range=7d
  useEffect(() => {
    const url = new URL(window.location.href);
    url.searchParams.set("range", range);
    if (openId) url.searchParams.set("machine", openId);
    else url.searchParams.delete("machine");
    if (url.toString() !== window.location.href) window.history.replaceState(null, "", url.toString());
  }, [range, openId]);

  // Arriving on a deep link, or picking a finding: bring that machine's row into view.
  const scrollTo = useRef<string | null>(openId);
  const hasFleet = fleet !== null;
  useEffect(() => {
    if (!hasFleet || !scrollTo.current) return;
    document.getElementById(`mxp-${scrollTo.current}`)?.scrollIntoView({ block: "nearest" });
    scrollTo.current = null;
  }, [hasFleet, openId]);

  // Arriving from an account card: bring that account's value into view and mark it briefly.
  // An account with no token usage (Antigravity) has no band; its weekly quota chart stands in.
  const accountTo = useRef<string | null>(readLink().account);
  const hasUsage = usage !== null;
  const usageFailed = usageQuery.error;
  const hasQuotas = quotas !== null;
  useEffect(() => {
    const target = accountTo.current;
    if (!target || !hasFleet) return;
    const sep = target.indexOf(":");
    const band =
      sep > 0 ? document.getElementById(accountBandId(target.slice(0, sep), target.slice(sep + 1))) : null;
    if (band) {
      band.scrollIntoView({ block: "start" });
      band.classList.add("arrived");
      window.setTimeout(() => band.classList.remove("arrived"), 2_400);
    } else if (!((hasUsage || usageFailed) && hasQuotas)) {
      return; // still loading: try again when the next piece arrives
    } else {
      document.getElementById("mxp-quota")?.scrollIntoView({ block: "start" });
    }
    accountTo.current = null;
    const url = new URL(window.location.href);
    url.searchParams.delete("account");
    window.history.replaceState(null, "", url.toString());
  }, [hasFleet, hasUsage, usageFailed, hasQuotas]);

  const findings = fleet
    ? fleet.machines.filter((m) => {
        const tone = verdictTone(m.summary.verdict);
        return tone === "high" || tone === "warn";
      })
    : [];

  const sub: string[] = [];
  if (fleet) {
    sub.push(`${fleet.machines.length} ${fleet.machines.length === 1 ? "machine" : "machines"}`);
    if (fleet.recordingSince !== null) {
      const sameDay = new Date(fleet.recordingSince).toDateString() === new Date().toDateString();
      sub.push(
        `recording since ${sameDay ? fmtHourMinute(fleet.recordingSince) : fmtDay(fleet.recordingSince)}`,
      );
    }
    sub.push("busy = 1+ agent working");
  }

  return (
    <div className="pending-shell" data-state="calm">
      <div className="ambient" />
      <div className="edge" />

      <div className="pending-page mxp">
        <header className="top">
          <div className="top-left">
            <div className="brand">
              <BeaconIcon />
              <b>AOC</b>
            </div>
            <a
              href={fixtureMode ? "/?fixture=metrics" : "/"}
              className="back-link"
              onClick={(e) => {
                e.preventDefault();
                onBackToWall();
              }}
            >
              <ArrowLeftIcon />
              <span>Back to wall</span>
            </a>
          </div>
          <div className="link">
            <RangeControl
              value={range}
              onChange={setRange}
              sparse={fleet ? sparseRanges(fleet.recordingSince, boardNow) : undefined}
            />
            <Clock />
          </div>
        </header>

        <div className="mxp-title">
          <h1>Fleet metrics</h1>
          <p>{fleet ? sub.join(" · ") : query.error ? "" : "Loading history…"}</p>
        </div>

        {query.error && (
          <div className="pending-banner-err mxp-err" role="alert">
            <WarnIcon />
            <span>
              {fleet
                ? "Could not refresh fleet history; showing the last answer."
                : "Fleet history unavailable."}
            </span>
            <button type="button" onClick={query.retry}>
              Retry
            </button>
          </div>
        )}

        {fleet && fleet.machines.length === 0 && (
          <div className="pending-empty">
            No utilization recorded yet. History starts when the server first hears from a machine.
          </div>
        )}

        {fleet && fleet.machines.length > 0 && (
          <main className={`mxp-main${query.stale ? " stale" : ""}`} aria-busy={query.loading}>
            <section className="mxp-sec">
              <h2>
                Findings
                <span className="n">{findings.length}</span>
                <span className="hint">machines held back by CPU, RAM or GPU while agents worked</span>
              </h2>
              {findings.length > 0 ? (
                <div className="mxp-findings">
                  {findings.map((m) => (
                    <button
                      key={m.machineId}
                      type="button"
                      className={`mxp-finding tone-${verdictTone(m.summary.verdict)}`}
                      onClick={() => {
                        scrollTo.current = m.machineId;
                        setOpenId(m.machineId);
                      }}
                      title={`Show ${m.name}'s history`}
                    >
                      <i className="mxp-mark" aria-hidden="true" />
                      <span className="mxp-finding-name">{m.name}</span>
                      <VerdictChip verdict={m.summary.verdict} label={m.summary.label} />
                      <span className="mxp-finding-claim">{claimText(m.summary)}</span>
                    </button>
                  ))}
                </div>
              ) : (
                <p className="mxp-none">
                  {`No machine was held back over the last ${range}. Every one with enough history had room to spare.`}
                </p>
              )}
            </section>

            <section className="mxp-sec">
              <FleetAgents fleet={fleet} />
            </section>

            {quotas && quotas.range === fleet.range && quotas.accounts.length > 0 && (
              <section className="mxp-sec" id="mxp-quota">
                <h2>
                  {monthly ? "Account quota" : "Weekly quota"}
                  <span className="n">{quotas.accounts.length}</span>
                  <span className="hint">
                    {monthly ? "share used by account · a drop is a reset" : "share of each account's week used; a drop is a reset"}
                  </span>
                </h2>
                <QuotaTrends fleet={fleet} quotas={quotas} monthly={monthly} />
              </section>
            )}

            {usage && hasAccountValue(usage) ? (
              <section className="mxp-sec">
                <h2>
                  Account value
                  <span className="n">{usage.accounts.length}</span>
                  <span className="hint">
                    {`what each quota week bought, at API list prices · last ${usage.weeks} weeks`}
                  </span>
                  <span className="av-total" title="Every account, plus usage with no account">
                    {"all accounts "}
                    <b>{monthUsd(usage.last30Days)}</b>
                    {`, ${monthWhen(usage.last30Days)}`}
                  </span>
                </h2>
                {usageQuery.error && (
                  <p className="av-stale">
                    <span className="mx-status err" role="status">
                      <WarnIcon />
                      <span>{`as of ${fmtAsOf(usage.generatedAt)}, couldn't refresh`}</span>
                      <button type="button" onClick={usageQuery.retry}>
                        retry
                      </button>
                    </span>
                  </p>
                )}
                <AccountValue usage={usage} now={boardNow} order={quotas?.accounts} />
              </section>
            ) : (
              usageQuery.error && (
                <section className="mxp-sec">
                  <h2>Account value</h2>
                  <p className="mxp-none">
                    <span className="mx-status err" role="status">
                      <WarnIcon />
                      <span>account usage unavailable</span>
                      <button type="button" onClick={usageQuery.retry}>
                        retry
                      </button>
                    </span>
                  </p>
                </section>
              )
            )}

            <section className="mxp-sec">
              <h2>
                Machines
                <span className="n">{fleet.machines.length}</span>
                <span className="hint">most constrained first</span>
              </h2>
              <div className="mxp-table">
                <div className="mxp-cols" aria-hidden="true">
                  <span>Machine</span>
                  <span>Verdict</span>
                  <span>{`At or above ${SATURATED_PCT}% while busy`}</span>
                  <span>CPU avg / max</span>
                  <span>RAM avg / max</span>
                  <span>Agent-hours</span>
                  <span className="mxp-daycol">
                    <em>Typical day</em>
                    <DayStripScale />
                  </span>
                  <span />
                </div>
                {fleet.machines.map((m) => {
                  const machine = machineById[m.machineId];
                  const open = openId === m.machineId;
                  return (
                    <MachineRow
                      key={m.machineId}
                      row={m}
                      machine={machine}
                      open={open}
                      onToggle={() => setOpenId(open ? null : m.machineId)}
                    >
                      <MachineUtilization
                        machineId={m.machineId}
                        live={machine?.connectivity === "online" ? machine.metrics : null}
                        work={null}
                        range={range}
                        boardNow={boardNow}
                        fixtureMode={fixtureMode}
                        onUnauthorized={onUnauthorized}
                      />
                    </MachineRow>
                  );
                })}
              </div>
              <div className="mxp-daykey" aria-hidden="true">
                <span>typical day, by hour:</span>
                <span>
                  <i className="mx-day-key idle" />
                  idle
                </span>
                <span>
                  <i className="mx-day-key busy" />
                  busy, headroom
                </span>
                <span>
                  <i className="mx-day-key warm" />
                  warm
                </span>
                <span>
                  <i className="mx-day-key saturated" />
                  saturated
                </span>
                <span>blank = off</span>
              </div>
            </section>
          </main>
        )}
      </div>
    </div>
  );
}
