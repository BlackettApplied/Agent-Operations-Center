import type { AccountQuota, Machine, MachineAccount, MachineCoverage, MetricsRange, QuotaProvider, SessionRow } from "@aoc/protocol";
import { type FormEvent, useContext, useEffect, useRef, useState } from "react";
import type { MachinePatch, PatchMachine } from "../hooks/useWallStream";
import {
  fmtAge,
  fmtClock,
  fmtDiskCompactMb,
  fmtMemoryCompactPair,
  fmtRustdeskId,
  isValidRustdeskId,
  machineConnectivityLabel,
  normalizeRustdeskInput,
  OS_LABEL,
  PROVIDER_LABEL,
  PROVIDER_SHORT_LABEL,
} from "../lib/format";
import {
  CrossIcon,
  MachineIcon,
  MachineOffIcon,
  OkIcon,
  SlidersIcon,
  WarnIcon,
} from "./Icons";
import { MachineUtilization } from "./metrics/MachineUtilization";
import { QuotaBars, QuotaContext, useQuotaFor } from "./Quota";
import { ConnectButton, CopyRustdeskButton } from "./WallRows";

async function machinePatchError(response: Response): Promise<string> {
  const fallback = `Could not save machine settings (${response.status}).`;
  try {
    const body = (await response.json()) as { message?: string; error?: string };
    return body.message || body.error || fallback;
  } catch {
    return fallback;
  }
}

function metricSeverity(pct: number): "ok" | "warn" | "high" {
  if (pct >= 92) return "high";
  if (pct >= 80) return "warn";
  return "ok";
}

// Antigravity has no hooks, so only Claude, Codex and Grok can warn about them.
const HOOK_AGENTS = ["claude_code", "codex", "grok"] as const satisfies readonly QuotaProvider[];

function coverageWarning(cov: MachineCoverage): string | null {
  const name = PROVIDER_LABEL[cov.provider];
  if (!cov.hooksInstalled) return `${name}: hooks not installed`;
  if (cov.spoolBacklog > 0) {
    return `${name}: ${cov.spoolBacklog} hook events waiting in the observer's spool for over a minute (the observer is not taking them in)`;
  }
  if (cov.inboxDropped > 0) return `${name}: hooks installed, ${cov.inboxDropped} inbox events dropped`;
  return null;
}

function accountName(quotas: AccountQuota[], provider: QuotaProvider, key: string) {
  return quotas.find(q => q.provider === provider && q.account === key)?.label ?? key.slice(0, 6);
}

function loginWarning(a: MachineAccount | undefined, quotas: AccountQuota[]) {
  if (a?.automation !== "on" || a.provider === "grok") return;
  const keys = new Set([...a.missing, ...a.expiring]);
  if (!keys.size) return;
  const lines = [...keys].map(key => {
    const reason = a.missing.includes(key) ? "login needed" : "login expires within 3 days";
    return `${accountName(quotas, a.provider, key)} · ${reason}`;
  });
  return `${lines.join("\n")}\nrun aoc accounts add ${a.provider === "claude_code" ? "claude" : "codex"}`;
}

function useMachineAgent(machine: Machine, provider: QuotaProvider, sessions: SessionRow[]) {
  const { quotas } = useContext(QuotaContext);
  const quota = useQuotaFor(provider, machine.machineId);
  const cov = machine.coverage.find((c) => c.provider === provider);
  // The observer probes hook providers even on a machine that has never run them.
  // A session can be our only evidence when hooks are missing.
  const seen = Boolean(
    quota ||
      (cov && (cov.hooksInstalled || cov.lastEventAt != null || cov.inboxDropped > 0 || cov.spoolBacklog > 0)) ||
      sessions.some((s) => s.machineId === machine.machineId && s.provider === provider),
  );
  const hook = seen && cov ? coverageWarning(cov) : null;
  const login = loginWarning(machine.accounts?.find(a => a.provider === provider), quotas);
  return { provider, cov, warning: [hook, login].filter(Boolean).join("\n") };
}

/** One warning per agent, in the bars' order. */
function MachineWarnings({ machine, sessions }: { machine: Machine; sessions: SessionRow[] }) {
  const agents = [
    useMachineAgent(machine, HOOK_AGENTS[0], sessions),
    useMachineAgent(machine, HOOK_AGENTS[1], sessions),
    useMachineAgent(machine, HOOK_AGENTS[2], sessions),
  ].filter((a) => a.warning);
  if (agents.length === 0) return null;
  return (
    <span className="ms-warnings">
      {agents.map((a) => (
        <span
          key={a.provider}
          className={`ms-warning ${a.cov?.hooksInstalled ? "dropped" : "missing"}`}
          title={a.warning ?? undefined}
        >
          <WarnIcon />
          <span>{PROVIDER_SHORT_LABEL[a.provider]}</span>
        </span>
      ))}
    </span>
  );
}

const switchReasons = { fleet: "week resets sooner", limit: "account ran low", manual: "by hand" };

export function AccountsSection({ machine, now }: { machine: Machine; now: number }) {
  const { quotas } = useContext(QuotaContext);
  const grok = useQuotaFor("grok", machine.machineId);
  const accounts = machine.accounts?.filter(a => a.provider !== "grok");
  if (!accounts?.length && !grok) return null;
  return (
    <section className="mp-section">
      <h4 className="mp-sec-title">Accounts</h4>
      {accounts?.map(a => {
        const paused = a.automation === "paused_by_hand";
        const warning = loginWarning(a, quotas);
        const name = (key: string) => accountName(quotas, a.provider, key);
        return (
          <div className="mp-account" key={a.provider}>
            <div>
              <b>{PROVIDER_LABEL[a.provider]}</b>
              {` · ${a.account ? `on ${a.label ?? name(a.account)}` : "no account reported"} · `}
              {paused ? "paused by hand" : `switching ${a.automation}`}
            </div>
            {paused && <div>Resume with <code>aoc accounts auto on {a.provider === "claude_code" ? "claude" : "codex"}</code></div>}
            {a.waiting && !(a.missing.length > 0 && a.waiting === "login needed") && <div className="mp-login">{a.waiting}</div>}
            {warning && <div className="mp-login">{warning}</div>}
            {a.switches.map(s => (
              <div className="mp-move" key={s.at}>
                {s.from && `${name(s.from)} → `}{name(s.to)} · {switchReasons[s.reason]}
                <div>{fmtAge(Math.max(0, now - s.at) / 1000)} ago ({fmtClock(s.at)})</div>
              </div>
            ))}
          </div>
        );
      })}
      {grok && (
        <div className="mp-account">
          <b data-provider={grok.provider}>{PROVIDER_LABEL[grok.provider]}</b>
          {` · on ${grok.label ?? grok.account.slice(0, 6)}${grok.plan ? ` · ${grok.plan}` : ""}`}
        </div>
      )}
    </section>
  );
}

/** Agents on a machine right now: working, and waiting on the owner. */
export interface MachineWork {
  working: number;
  waiting: number;
}

/** What the tile's color and border show, spelled out for its tooltip. */
function machineState(connectivity: string, work: MachineWork | undefined, age: string): string {
  if (connectivity !== "online") {
    return `${connectivity === "unreachable" ? "offline" : connectivity} · last heartbeat ${age} ago`;
  }
  const working = work?.working ?? 0;
  const waiting = work?.waiting ?? 0;
  if (working === 0 && waiting === 0) return "idle";
  return [working && `${working} working`, waiting && `${waiting} waiting on you`].filter(Boolean).join(", ");
}

export function MachineStrip({
  machines,
  sessions,
  work,
  boardNow,
  selectedMachineId,
  onSelectMachine,
}: {
  machines: Machine[];
  sessions: SessionRow[];
  work: Record<string, MachineWork>;
  boardNow: number;
  selectedMachineId: string | null;
  onSelectMachine: (machineId: string) => void;
}) {
  if (machines.length === 0) return null;

  const online = machines.filter((m) => m.connectivity === "online");
  const busyCount = online.filter((m) => (work[m.machineId]?.working ?? 0) > 0).length;
  const idleCount = online.length - busyCount;
  const asleepCount = machines.filter((m) => machineConnectivityLabel(m) === "asleep").length;
  const offCount = machines.length - online.length - asleepCount;

  return (
    <section className="machine-strip" aria-label="Fleet machines">
      <div className="ms-head">
        <span className="ms-title">
          <MachineIcon />
          <span>Machines</span>
        </span>
        {/* The states stack under the title, one per line, so the header stays narrow. */}
        <span className="ms-count">
          <span>{`${busyCount} busy`}</span>
          {idleCount > 0 && <b className="ms-count-idle">{`${idleCount} idle`}</b>}
          {offCount > 0 && <b className="ms-count-off">{`${offCount} off`}</b>}
          {asleepCount > 0 && <b className="ms-count-asleep">{`${asleepCount} asleep`}</b>}
        </span>
      </div>
      <div className="ms-list ms-machines">
        {machines.map((m) => {
          const connectivity = machineConnectivityLabel(m);
          const isOnline = connectivity === "online";
          const isAsleep = connectivity === "asleep";
          const isBusy = (work[m.machineId]?.working ?? 0) > 0;
          const isSelected = selectedMachineId === m.machineId;
          const tone = isOnline ? (isBusy ? "busy" : "idle") : isAsleep ? "silenced" : "bad";
          const age = fmtAge((boardNow - m.lastHeartbeatAt) / 1000);
          const title = [
            m.name,
            OS_LABEL[m.os],
            m.observerVersion && `observer v${m.observerVersion}`,
            machineState(connectivity, work[m.machineId], age),
          ]
            .filter(Boolean)
            .join(" · ");
          const mtr = isAsleep ? null : m.metrics;
          const memPct =
            mtr && mtr.memTotalMb > 0 ? Math.round((mtr.memUsedMb / mtr.memTotalMb) * 100) : null;

          return (
            <div
              key={m.machineId}
              className={`ms-card ${tone}${isSelected ? " selected" : ""}`}
            >
              <button
                type="button"
                className="ms-open ms-machine"
                onClick={() => onSelectMachine(m.machineId)}
                aria-label={`Inspect and configure ${m.name}`}
                title={title}
              >
                <span className="ms-identity">
                  <span className="ms-top">
                    <span className={`ms-dot ${connectivity}`} aria-hidden="true" />
                    <span className="ms-name" title={title}>{m.name}</span>
                  </span>
                  <span className="ms-below">
                    <QuotaBars machineId={m.machineId} now={boardNow} size="lg" />
                    <MachineWarnings machine={m} sessions={sessions} />
                  </span>
                </span>

                <span className="ms-metrics">
                  {mtr ? (
                    <>
                      <span className={`ms-stat ${metricSeverity(mtr.cpuPct)}`}>
                        C <b>{mtr.cpuPct}%</b>
                      </span>
                      <span className={`ms-stat ${memPct !== null ? metricSeverity(memPct) : "ok"}`}>
                        R <b>{fmtMemoryCompactPair(mtr.memUsedMb, mtr.memTotalMb)}</b>
                      </span>
                      <span className="ms-stat">
                        D <b>{fmtDiskCompactMb(mtr.diskFreeMb)}</b>
                      </span>
                    </>
                  ) : (
                    <>
                      <span>Heartbeat</span>
                      <span className="ms-stat"><b>{age} ago</b></span>
                      {isOnline && <span>no metrics</span>}
                    </>
                  )}
                </span>
              </button>

              <div className="ms-actions">
                {isValidRustdeskId(m.rustdeskId) ? (
                  <>
                    <ConnectButton machine={m} kind="mini" />
                    <CopyRustdeskButton machine={m} iconOnly />
                  </>
                ) : (
                  <button
                    type="button"
                    className="ms-edit-hint"
                    onClick={() => onSelectMachine(m.machineId)}
                    title={`Configure ${m.name} display name or RustDesk ID`}
                  >
                    <SlidersIcon />
                  </button>
                )}
              </div>
            </div>
          );
        })}
      </div>
    </section>
  );
}

const NO_WORK: MachineWork = { working: 0, waiting: 0 };

/** Where the fleet metrics page lives, for links that also work as plain hrefs. */
function metricsHref(fixtureMode: boolean, machineId?: string, range?: MetricsRange): string {
  const query = new URLSearchParams();
  if (machineId) query.set("machine", machineId);
  if (range) query.set("range", range);
  if (fixtureMode) query.set("fixture", "metrics");
  const qs = query.toString();
  return qs ? `/metrics?${qs}` : "/metrics";
}

export interface MachinePanelProps {
  machines: Machine[];
  selectedMachineId: string;
  boardNow: number;
  fixtureMode: boolean;
  /** Agents on each machine right now, as the wall counts them. */
  work?: Record<string, MachineWork>;
  onSelectMachine: (machineId: string) => void;
  /** Go to the fleet metrics page, optionally with one machine expanded. */
  onOpenMetrics: (machineId?: string, range?: MetricsRange) => void;
  onClose: () => void;
  onMachinePatched: PatchMachine;
  offlineAlertsSaving: boolean;
  onUnauthorized: () => void;
}

export function MachinePanel({
  machines,
  selectedMachineId,
  boardNow,
  fixtureMode,
  work: workByMachine,
  onSelectMachine,
  onOpenMetrics,
  onClose,
  onMachinePatched,
  offlineAlertsSaving,
  onUnauthorized,
}: MachinePanelProps) {
  const machine = machines.find((m) => m.machineId === selectedMachineId) ?? machines[0] ?? null;
  const work = machine ? workByMachine?.[machine.machineId] : undefined;
  const selectedTab = useRef<HTMLButtonElement>(null);
  const [range, setRange] = useState<MetricsRange>("24h");

  const [nameInput, setNameInput] = useState(machine?.name ?? "");
  const [rustdeskInput, setRustdeskInput] = useState(
    machine?.rustdeskId ? fmtRustdeskId(machine.rustdeskId) : "",
  );
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedNotice, setSavedNotice] = useState<string | null>(null);
  const [offlineAlertsError, setOfflineAlertsError] = useState<{
    machineId: string;
    message: string;
  } | null>(null);

  // Sync form fields when switching selected machine or when server updates values
  useEffect(() => {
    if (!machine) return;
    selectedTab.current?.scrollIntoView({ block: "nearest", inline: "nearest" });
    setNameInput(machine.name);
    setRustdeskInput(machine.rustdeskId ? fmtRustdeskId(machine.rustdeskId) : "");
  }, [machine?.machineId, machine?.name, machine?.rustdeskId]);

  // Clear status banners only when switching to a different machine
  useEffect(() => {
    setError(null);
    setSavedNotice(null);
  }, [machine?.machineId]);

  // Close on Escape
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  if (!machine) return null;

  const connectivity = machineConnectivityLabel(machine);
  const offlineSilenced = machine.offlineSilenced ?? false;
  const trimmedName = nameInput.trim();
  const normalizedRd = normalizeRustdeskInput(rustdeskInput);
  const nextRdValue = normalizedRd === "" ? null : normalizedRd;
  const isDirty = trimmedName !== machine.name || nextRdValue !== machine.rustdeskId;

  const toggleOfflineAlerts = async () => {
    const { machineId } = machine;
    const next = !offlineSilenced;
    setOfflineAlertsError(null);
    if (fixtureMode) {
      onMachinePatched(machineId, { offlineSilenced: next });
      return;
    }

    onMachinePatched(machineId, { offlineSilenced: next }, "optimistic");
    let saved = false;
    try {
      const res = await fetch(`/api/v1/admin/machines/${encodeURIComponent(machineId)}`, {
        method: "PATCH",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ offlineSilenced: next }),
      });
      if (res.status === 401) {
        onUnauthorized();
        return;
      }
      if (!res.ok) {
        setOfflineAlertsError({ machineId, message: await machinePatchError(res) });
        return;
      }
      const updated = (await res.json()) as MachinePatch;
      onMachinePatched(machineId, { offlineSilenced: updated.offlineSilenced ?? next });
      saved = true;
    } catch {
      setOfflineAlertsError({ machineId, message: "Network error communicating with the server." });
    } finally {
      if (!saved) onMachinePatched(machineId, {}, "rollback");
    }
  };

  const handleSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setError(null);
    setSavedNotice(null);

    if (trimmedName.length === 0 || trimmedName.length > 64) {
      setError("Display name must be 1 to 64 characters.");
      return;
    }

    if (nextRdValue !== null && !/^\d{1,32}$/.test(nextRdValue)) {
      setError("RustDesk ID must contain digits only (spaces are stripped automatically).");
      return;
    }

    setSaving(true);

    if (fixtureMode) {
      onMachinePatched(machine.machineId, {
        name: trimmedName,
        rustdeskId: nextRdValue,
      });
      setSaving(false);
      setSavedNotice("Saved (fixture preview)");
      return;
    }

    try {
      const res = await fetch(`/api/v1/admin/machines/${encodeURIComponent(machine.machineId)}`, {
        method: "PATCH",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          name: trimmedName,
          rustdeskId: nextRdValue,
        }),
      });

      if (res.status === 401) {
        onUnauthorized();
        return;
      }

      if (!res.ok) {
        setError(await machinePatchError(res));
        return;
      }

      const updated = (await res.json()) as { name?: string; rustdeskId?: string | null };
      onMachinePatched(machine.machineId, {
        name: updated.name ?? trimmedName,
        rustdeskId: updated.rustdeskId !== undefined ? updated.rustdeskId : nextRdValue,
      });
      setSavedNotice("Saved");
    } catch {
      setError("Network error communicating with the server.");
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      className="mp-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label={`Machine details: ${machine.name}`}
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <aside className="mp-drawer">
        <header className="mp-head">
          <div className="mp-head-title">
            <MachineIcon />
            <h2>Machines</h2>
            <span className="mp-count">{machines.length}</span>
          </div>
          <a
            className="mp-fleet"
            href={metricsHref(fixtureMode)}
            title="Utilization history for every machine"
            onClick={(e) => {
              e.preventDefault();
              onOpenMetrics();
            }}
          >
            <span>Fleet metrics</span>
            <span aria-hidden="true">→</span>
          </a>
          <button
            type="button"
            className="mp-close"
            onClick={onClose}
            aria-label="Close machine panel"
            title="Close (Esc)"
          >
            <CrossIcon />
          </button>
        </header>

        <nav className="mp-tabs" aria-label="Select machine">
          {machines.map((m) => {
            const status = machineConnectivityLabel(m);
            const active = m.machineId === machine.machineId;
            const tone = status === "asleep" ? " asleep" : status === "online" ? "" : " bad";
            return (
              <button
                key={m.machineId}
                type="button"
                className={`mp-tab${active ? " active" : ""}${tone}`}
                ref={active ? selectedTab : undefined}
                onClick={() => onSelectMachine(m.machineId)}
                aria-pressed={active}
              >
                <span className={`ms-dot ${status}`} aria-hidden="true" />
                <span>{m.name}</span>
              </button>
            );
          })}
        </nav>

        <div className="mp-body">
          {/* Identity & connectivity */}
          <section className="mp-section mp-identity">
            <div className="mp-id-row">
              <h3>{machine.name}</h3>
              <span className={`mp-conn ${connectivity}`}>
                {connectivity === "online" ? <OkIcon /> : <MachineOffIcon />}
                {connectivity}
              </span>
            </div>
            <div className="mp-meta-line">
              <span>{OS_LABEL[machine.os] ?? machine.os}</span>
              <span className="sepdot">·</span>
              <span>
                {`${machine.sessionCount} active ${machine.sessionCount === 1 ? "session" : "sessions"}`}
              </span>
              <span className="sepdot">·</span>
              <span>
                {`heartbeat ${fmtAge((boardNow - machine.lastHeartbeatAt) / 1000)} ago (${fmtClock(machine.lastHeartbeatAt)})`}
              </span>
            </div>
            <div className="mp-meta-line">
              <span>
                observer <b>{machine.observerVersion ? `v${machine.observerVersion}` : "unknown"}</b>
              </span>
              <span className="sepdot">·</span>
              <span className="mp-id-code" title={machine.machineId}>
                id {machine.machineId}
              </span>
            </div>
          </section>

          <AccountsSection machine={machine} now={boardNow} />

          <section className="mp-section">
            <h4 className="mp-sec-title">Offline alerts</h4>
            <button
              type="button"
              role="switch"
              aria-checked={offlineSilenced}
              aria-describedby="mp-offline-alerts-help"
              className="mp-switch"
              disabled={offlineAlertsSaving}
              onClick={toggleOfflineAlerts}
            >
              <span>Silence when offline</span>
              <span className="mp-switch-track" aria-hidden="true" />
            </button>
            <p className="mp-switch-help" id="mp-offline-alerts-help">
              {offlineSilenced
                ? "Going offline won't send a phone alert or show under Machine missing. Its agents still show as Last known."
                : "Alerts when this machine stops reporting."}
            </p>
            {offlineAlertsError?.machineId === machine.machineId && (
              <p className="mp-form-err" role="alert">{offlineAlertsError.message}</p>
            )}
          </section>

          {/* Utilization: verdict, history strips, live readouts */}
          <section className="mp-section mp-util">
            <MachineUtilization
              title="Utilization"
              machineId={machine.machineId}
              live={machine.connectivity === "online" ? machine.metrics : null}
              work={machine.connectivity === "online" ? (work ?? NO_WORK) : null}
              range={range}
              onRangeChange={setRange}
              boardNow={boardNow}
              fixtureMode={fixtureMode}
              onUnauthorized={onUnauthorized}
              footer={
                <a
                  className="mx-more"
                  href={metricsHref(fixtureMode, machine.machineId, range)}
                  onClick={(e) => {
                    e.preventDefault();
                    onOpenMetrics(machine.machineId, range);
                  }}
                >
                  Open in fleet metrics →
                </a>
              }
            />
          </section>

          {/* RustDesk quick actions */}
          <section className="mp-section">
            <h4 className="mp-sec-title">RustDesk</h4>
            {isValidRustdeskId(machine.rustdeskId) ? (
              <div className="mp-rd-actions">
                <ConnectButton machine={machine} kind="panel" />
                <CopyRustdeskButton machine={machine} />
              </div>
            ) : (
              <p className="mp-empty">
                No RustDesk ID configured. Set one below to enable one-click Connect on the wall.
              </p>
            )}
          </section>

          {/* Provider hook coverage */}
          <section className="mp-section">
            <h4 className="mp-sec-title">Hook coverage</h4>
            {machine.coverage.length > 0 ? (
              <div className="mp-cov-list">
                {machine.coverage.map((cov) => {
                  const hasDrops = cov.inboxDropped > 0;
                  const stuck = cov.spoolBacklog > 0;
                  return (
                    <div key={cov.provider} className="mp-cov-row">
                      <div className="mp-cov-prov">
                        <b data-provider={cov.provider}>{PROVIDER_LABEL[cov.provider] ?? cov.provider}</b>
                        <span
                          className={`mp-cov-badge ${cov.hooksInstalled ? "installed" : "missing"}`}
                        >
                          {cov.hooksInstalled ? <OkIcon /> : <WarnIcon />}
                          {cov.hooksInstalled ? "Installed" : "Not installed"}
                        </span>
                      </div>
                      <div className="mp-cov-meta">
                        <span>
                          {cov.lastEventAt !== null
                            ? `last event ${fmtAge((boardNow - cov.lastEventAt) / 1000)} ago`
                            : "no events yet"}
                        </span>
                        <span className="sepdot">·</span>
                        <span className={hasDrops ? "mp-drops-warn" : undefined}>
                          {hasDrops ? `${cov.inboxDropped} dropped` : "0 drops"}
                        </span>
                        {stuck && (
                          <>
                            <span className="sepdot">·</span>
                            <span className="mp-drops-warn">{`${cov.spoolBacklog} stuck in spool`}</span>
                          </>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            ) : (
              <p className="mp-empty">No per-provider hook coverage reported yet.</p>
            )}
          </section>

          {/* Machine settings form */}
          <section className="mp-section mp-form-sec">
            <h4 className="mp-sec-title">
              <SlidersIcon />
              <span>Machine settings</span>
            </h4>
            <form className="mp-form" onSubmit={handleSubmit} noValidate>
              <label className="mp-field" htmlFor="mp-machine-name">
                <span>Display name</span>
                <input
                  id="mp-machine-name"
                  type="text"
                  maxLength={64}
                  value={nameInput}
                  onChange={(e) => {
                    setNameInput(e.target.value);
                    setError(null);
                    setSavedNotice(null);
                  }}
                  disabled={saving}
                  placeholder="e.g. workstation"
                />
              </label>

              <label className="mp-field" htmlFor="mp-rustdesk-id">
                <span>RustDesk ID</span>
                <input
                  id="mp-rustdesk-id"
                  type="text"
                  inputMode="numeric"
                  maxLength={40}
                  value={rustdeskInput}
                  onChange={(e) => {
                    setRustdeskInput(e.target.value);
                    setError(null);
                    setSavedNotice(null);
                  }}
                  disabled={saving}
                  placeholder="Digits only, e.g. 100 200 301 (blank clears)"
                />
              </label>

              {error && (
                <p className="mp-form-err" role="alert">
                  {error}
                </p>
              )}

              {savedNotice && (
                <p className="mp-form-ok" role="status">
                  <OkIcon />
                  <span>{savedNotice}</span>
                </p>
              )}

              <div className="mp-form-actions">
                <button type="submit" className="mp-save" disabled={saving || !isDirty}>
                  {saving ? "Saving…" : "Save changes"}
                </button>
                {isDirty && (
                  <button
                    type="button"
                    className="mp-reset"
                    disabled={saving}
                    onClick={() => {
                      setNameInput(machine.name);
                      setRustdeskInput(machine.rustdeskId ? fmtRustdeskId(machine.rustdeskId) : "");
                      setError(null);
                      setSavedNotice(null);
                    }}
                  >
                    Reset
                  </button>
                )}
              </div>
            </form>
          </section>
        </div>
      </aside>
    </div>
  );
}
