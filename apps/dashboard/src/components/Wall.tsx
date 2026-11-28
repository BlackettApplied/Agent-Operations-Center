import type { Machine, WallSnapshot } from "@aoc/protocol";
import { Fragment, useLayoutEffect, useRef, type ReactNode } from "react";
import { DEMO_FIXTURES, type FixtureName } from "../fixtures/wallFixtures";
import type { StreamStatus } from "../hooks/useWallStream";
import { fmtAge, fmtClock, fmtPrecise } from "../lib/format";
import {
  BeaconIcon,
  EyeOffIcon,
  LastKnownIcon,
  MachineOffIcon,
  OkIcon,
  StreamOffIcon,
  TurnDoneIcon,
  WarnIcon,
  WorkingIcon,
} from "./Icons";
import {
  ConfBadge,
  HeartbeatRail,
  MachineMissingRow,
  NeedsYouRow,
  SessionRowView,
  TierSection,
  YourMoveRow,
} from "./WallRows";

type VisualState = "calm" | "attention" | "missing" | "dropped";

const FALLBACK_MACHINE = (machineId: string, now: number): Machine => ({
  machineId,
  name: machineId,
  os: "linux",
  connectivity: "online",
  lastHeartbeatAt: now,
  rustdeskId: null,
});

function deriveVisualState(snapshot: WallSnapshot | null, status: StreamStatus): VisualState {
  if (status === "reconnecting") return "dropped";
  if (!snapshot) return "calm";
  if (snapshot.header.needsYouCount > 0) return "attention";
  if (snapshot.header.machinesMissing > 0) return "missing";
  return "calm";
}

function joinDotSep(parts: Array<ReactNode | null | undefined | false>): ReactNode {
  const valid = parts.filter((p): p is ReactNode => p !== null && p !== undefined && p !== false);
  return valid.map((part, idx) => (
    <Fragment key={idx}>
      {idx > 0 && <span className="dotsep">·</span>}
      {part}
    </Fragment>
  ));
}

export interface WallProps {
  snapshot: WallSnapshot | null;
  status: StreamStatus;
  lastMessageAt: number | null;
  droppedAt: number | null;
  reconnectAttempt: number;
  clientNow: number;
  boardNow: number;
  machineById: Record<string, Machine>;
  activeFixture: FixtureName | null;
  onSelectFixture?: (name: FixtureName) => void;
}

export function Wall({
  snapshot,
  status,
  lastMessageAt,
  droppedAt,
  reconnectAttempt,
  clientNow,
  boardNow,
  machineById,
  activeFixture,
  onSelectFixture,
}: WallProps) {
  const boardRef = useRef<HTMLElement | null>(null);
  const visualState = deriveVisualState(snapshot, status);

  // One row per session: items on a non-reporting machine render only in the Last known tier.
  const ny = snapshot ? snapshot.attention.filter((a) => a.tier === "needs_you" && a.freshness === "live") : [];
  const ym = snapshot ? snapshot.attention.filter((a) => a.tier === "your_move" && a.freshness === "live") : [];
  const missing = snapshot ? snapshot.machines.filter((m) => m.connectivity !== "online") : [];
  const working = snapshot
    ? snapshot.sessions.filter((s) => s.state === "working" && s.freshness === "live")
    : [];
  const lastKnown = snapshot
    ? snapshot.sessions.filter((s) => s.freshness === "last_known")
    : [];
  const unknown = snapshot
    ? snapshot.sessions.filter((s) => s.state === "unknown" && s.freshness === "live")
    : [];

  // Density stepping: d0 comfortable -> d1 compact -> d2 drop plain Working evidence ->
  // d3 drop Your move evidence -> d4 fold Working rows into a single count summary.
  // Needs you rows are never reduced.
  const layoutKey = snapshot
    ? `${visualState}:${ny.length}:${ym.length}:${working.length}:${lastKnown.length}:${unknown.length}:${missing.length}:${snapshot.coverage.length}`
    : `empty:${status}`;

  useLayoutEffect(() => {
    const el = boardRef.current;
    if (!el) return;

    const fit = () => {
      el.classList.remove("d1", "d2", "d3", "d4");
      const steps: Array<"d1" | "d2" | "d3" | "d4"> =
        working.length > 0 ? ["d1", "d2", "d3", "d4"] : ["d1", "d2", "d3"];
      let applied = "d0";
      for (const step of steps) {
        if (el.scrollHeight <= el.clientHeight + 1) break;
        el.classList.add(step);
        applied = step;
      }
      el.dataset.density = applied;
    };

    fit();
    const ro = new ResizeObserver(fit);
    ro.observe(el);
    window.addEventListener("resize", fit);
    return () => {
      ro.disconnect();
      window.removeEventListener("resize", fit);
    };
  }, [layoutKey, working.length]);

  const getMachine = (id: string): Machine => machineById[id] ?? FALLBACK_MACHINE(id, boardNow);

  const droppedSinceSec =
    droppedAt !== null ? Math.max(0, Math.floor((clientNow - droppedAt) / 1000)) : 0;
  const displayedAttempt =
    activeFixture === "dropped"
      ? reconnectAttempt + Math.floor(droppedSinceSec / 5)
      : Math.max(1, reconnectAttempt);
  const nextTryInSec = 5 - (droppedSinceSec % 5);

  const renderHeadline = () => {
    if (status === "reconnecting") {
      return (
        <>
          <h1>
            <StreamOffIcon />
            <span>
              Stream dropped <span className="sep">·</span> <em>this wall is stale</em>
            </span>
          </h1>
          <p>
            {lastMessageAt !== null ? (
              <>
                Last update{" "}
                <b>
                  <span>{fmtPrecise((clientNow - lastMessageAt) / 1000)}</span> ago
                </b>
                <span className="dotsep">·</span>
                {`showing state as of ${fmtClock(lastMessageAt)}`}
                <span className="dotsep">·</span>
                <span>
                  {`reconnecting, attempt ${displayedAttempt} · next try in ${nextTryInSec}s`}
                </span>
              </>
            ) : (
              <>
                No snapshot received from server
                <span className="dotsep">·</span>
                <span>
                  {`reconnecting, attempt ${displayedAttempt} · next try in ${nextTryInSec}s`}
                </span>
              </>
            )}
          </p>
        </>
      );
    }

    if (!snapshot) {
      return (
        <>
          <h1>
            <span>Connecting to stream…</span>
          </h1>
          <p>Waiting for initial fleet snapshot</p>
        </>
      );
    }

    const h = snapshot.header;

    if (h.waitingCount > 0) {
      return (
        <>
          <h1>
            <span>
              <b>{h.waitingCount}</b>
              {` of ${h.sessionCount} ${h.sessionCount === 1 ? "agent" : "agents"} waiting on you`}
              {h.longestWaitSince !== null && (
                <>
                  {" "}
                  <span className="sep">·</span> longest{" "}
                  <b>{fmtAge((boardNow - h.longestWaitSince) / 1000)}</b>
                </>
              )}
            </span>
          </h1>
          <p>
            {joinDotSep([
              h.needsYouCount > 0 && (
                <span key="ny" className="tag t-ny">
                  <BeaconIcon />
                  {`${h.needsYouCount} need you now`}
                </span>
              ),
              h.yourMoveCount > 0 && (
                <span key="ym" className="tag t-ym">
                  <TurnDoneIcon />
                  {`${h.yourMoveCount} finished, your move`}
                </span>
              ),
              h.workingCount > 0 && <span key="wk">{`${h.workingCount} working`}</span>,
              h.lastKnownCount > 0 && <span key="lk">{`${h.lastKnownCount} last known`}</span>,
              h.unobservedCount > 0 && (
                <span key="unk">{`${h.unobservedCount} not observed`}</span>
              ),
            ])}
          </p>
        </>
      );
    }

    if (h.machinesMissing > 0) {
      const firstMissingId = h.missingMachineIds[0] ?? missing[0]?.machineId;
      const m = firstMissingId ? getMachine(firstMissingId) : null;
      const inView = Math.max(0, h.sessionCount - h.lastKnownCount);
      return (
        <>
          <h1>
            <span>
              <b>{h.machinesTotal - h.machinesMissing}</b>
              {` of ${h.machinesTotal} machines reporting`}
              {m && (
                <>
                  {" "}
                  <span className="sep">·</span> <b>{m.name}</b> unseen for{" "}
                  <b>{fmtAge((boardNow - m.lastHeartbeatAt) / 1000)}</b>
                </>
              )}
            </span>
          </h1>
          <p>
            {joinDotSep([
              <span key="inview">
                {`Nothing needs you from the ${inView} ${inView === 1 ? "agent" : "agents"} still in view`}
              </span>,
              h.lastKnownCount > 0 && m && (
                <span key="lk" className="tag t-inf">
                  <LastKnownIcon />
                  {`${h.lastKnownCount} ${h.lastKnownCount === 1 ? "agent" : "agents"} on ${m.name} shown as last known`}
                </span>
              ),
            ])}
          </p>
        </>
      );
    }

    return (
      <>
        <h1>
          <span>Nothing needs you</span>
        </h1>
        <p>
          {h.sessionCount === 0
            ? "No active agent sessions"
            : joinDotSep([
                h.workingCount > 0 && (
                  <span key="wk">
                    {`${h.workingCount} ${h.workingCount === 1 ? "agent" : "agents"} working`}
                  </span>
                ),
                h.longestTurnSince !== null && (
                  <span key="lt">
                    {`longest turn ${fmtAge((boardNow - h.longestTurnSince) / 1000)}`}
                  </span>
                ),
                h.unobservedCount > 0 && (
                  <span key="unk">{`${h.unobservedCount} not observed`}</span>
                ),
              ])}
        </p>
      </>
    );
  };

  const renderCoverage = () => {
    if (!snapshot) return null;
    const observed = snapshot.sessions.filter((s) => s.state !== "unknown").length;
    if (snapshot.coverage.length > 0) {
      const firstGap = snapshot.coverage[0];
      const gapMachine = getMachine(firstGap.machineId);
      return (
        <>
          <WarnIcon />
          <span>
            Coverage <b>{`${observed} of ${snapshot.sessions.length}`}</b>
            {" · "}
            <b>{firstGap.text}</b>
            {` on ${gapMachine.name}`}
          </span>
        </>
      );
    }
    return (
      <>
        <OkIcon />
        <span>
          Coverage <b>{`${observed} of ${snapshot.sessions.length}`}</b> agents observed
        </span>
      </>
    );
  };

  const longestWorkingTurn = working.reduce<number | null>((oldest, s) => {
    const ts = s.turnStartedAt ?? s.stateSince;
    return oldest === null || ts < oldest ? ts : oldest;
  }, null);

  return (
    <div data-state={visualState}>
      <div className="ambient" />
      <div className="edge" />

      <div className="wall">
        <header className="top">
          <div className="brand">
            <BeaconIcon />
            <b>AOC</b>
            <span>Agent Operations Center</span>
          </div>
          <div className="link">
            <div className="stream" role="status">
              {status === "reconnecting" ? (
                <>
                  <StreamOffIcon />
                  <span>
                    Stream dropped
                    {lastMessageAt !== null && (
                      <>
                        {" · last update "}
                        <span>{fmtPrecise((clientNow - lastMessageAt) / 1000)}</span> ago
                      </>
                    )}
                  </span>
                </>
              ) : status === "live" ? (
                <>
                  <i className="dot" />
                  <span>
                    Live · updated{" "}
                    <span>
                      {fmtAge(lastMessageAt !== null ? (clientNow - lastMessageAt) / 1000 : 1)}
                    </span>{" "}
                    ago
                  </span>
                </>
              ) : (
                <>
                  <i className="dot" />
                  <span>Connecting…</span>
                </>
              )}
            </div>
            <time className="clock">{fmtClock(clientNow)}</time>
          </div>
        </header>

        <section className="headline" role="status" aria-live="polite">
          {renderHeadline()}
        </section>

        <main className="board" ref={boardRef}>
          {snapshot && missing.length > 0 && (
            <TierSection
              className="t-mm"
              icon={<MachineOffIcon />}
              label="Machine missing"
              count={`${missing.length} of ${snapshot.machines.length}`}
              extra={<HeartbeatRail machines={snapshot.machines} boardNow={boardNow} />}
            >
              {missing.map((m) => (
                <MachineMissingRow
                  key={m.machineId}
                  machine={m}
                  sessionCount={snapshot.sessions.filter((s) => s.machineId === m.machineId).length}
                  boardNow={boardNow}
                />
              ))}
            </TierSection>
          )}

          {ny.length > 0 && (
            <TierSection
              className="t-ny"
              icon={<BeaconIcon />}
              label="Needs you"
              count={ny.length}
              hint="blocked mid-turn"
            >
              {ny.map((item) => (
                <NeedsYouRow
                  key={item.id}
                  item={item}
                  machine={getMachine(item.machineId)}
                  boardNow={boardNow}
                />
              ))}
            </TierSection>
          )}

          {ym.length > 0 && (
            <TierSection
              className="t-ym"
              icon={<TurnDoneIcon />}
              label="Your move"
              count={ym.length}
              hint="turn done, waiting for your prompt"
            >
              {ym.map((item) => (
                <YourMoveRow
                  key={item.id}
                  item={item}
                  machine={getMachine(item.machineId)}
                  boardNow={boardNow}
                />
              ))}
            </TierSection>
          )}

          {working.length > 0 && (
            <TierSection
              className="t-wk"
              icon={<WorkingIcon />}
              label="Working"
              count={working.length}
              hint="turn in progress"
            >
              {working.map((s) => (
                <SessionRowView
                  key={s.sessionId}
                  session={s}
                  machine={getMachine(s.machineId)}
                  gap={undefined}
                  boardNow={boardNow}
                />
              ))}
              <div className="wk-folded" aria-label="Working sessions folded summary">
                <b>
                  {`${working.length} ${working.length === 1 ? "agent" : "agents"} working`}
                </b>
                {longestWorkingTurn !== null && (
                  <>
                    <span className="sepdot">·</span>
                    <span>{`longest turn ${fmtAge((boardNow - longestWorkingTurn) / 1000)}`}</span>
                  </>
                )}
                <span className="sepdot">·</span>
                <span>folded while Needs you fills the wall</span>
              </div>
            </TierSection>
          )}

          {lastKnown.length > 0 && (
            <TierSection
              className="t-lk"
              icon={<LastKnownIcon />}
              label="Last known"
              count={lastKnown.length}
              hint="machine not reporting; state may be out of date"
            >
              {lastKnown.map((s) => (
                <SessionRowView
                  key={s.sessionId}
                  session={s}
                  machine={getMachine(s.machineId)}
                  gap={undefined}
                  boardNow={boardNow}
                />
              ))}
            </TierSection>
          )}

          {unknown.length > 0 && (
            <TierSection
              className="t-unk"
              icon={<EyeOffIcon />}
              label="Not observed"
              count={unknown.length}
              hint="adapter coverage gap; state unknown, not idle"
            >
              {unknown.map((s) => (
                <SessionRowView
                  key={s.sessionId}
                  session={s}
                  machine={getMachine(s.machineId)}
                  gap={snapshot?.coverage.find((c) => c.sessionId === s.sessionId)}
                  boardNow={boardNow}
                />
              ))}
            </TierSection>
          )}
        </main>

        <footer className="foot">
          <div className="cov">{renderCoverage()}</div>
          <div className="legend">
            <ConfBadge kind="confirmed" />
            <span>hook or signal</span>
            <ConfBadge kind="inferred" />
            <span>timing or process</span>
            <ConfBadge kind="last_known" />
            <span>machine silent</span>
          </div>
          {activeFixture && onSelectFixture && (
            <nav className="demo" aria-label="Fixture state">
              <span>demo</span>
              {DEMO_FIXTURES.map((f) => (
                <button
                  key={f.id}
                  type="button"
                  aria-pressed={activeFixture === f.id}
                  onClick={() => onSelectFixture(f.id)}
                >
                  <kbd>{f.keyNum}</kbd>
                  {f.label}
                </button>
              ))}
            </nav>
          )}
        </footer>
      </div>
    </div>
  );
}
