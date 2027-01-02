import type {
  AttentionItem,
  Machine,
  MetricsRange,
  Provider,
  QuotaProvider,
  SessionRow,
  WallSnapshot,
} from "@aoc/protocol";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { DEMO_FIXTURES, type FixtureName } from "../fixtures/wallFixtures";
import type { ChimeControls } from "../hooks/useNeedsYouChime";
import { useSaidFit } from "../hooks/useSaidFit";
import type { PatchMachine, StreamStatus } from "../hooks/useWallStream";
import { useYourMoveDismiss } from "../hooks/useYourMoveDismiss";
import { WorkspaceMenu, WorkspaceMenuContext, WorkspaceRows } from "./Workspaces";
import { TIERS, type Tier, useCollapsedTiers } from "../hooks/useCollapsedTiers";
import { useConsultationAnswer } from "../hooks/useConsultationAnswer";
import { consultationKey, exchangeUnreachable, visibleConsultations } from "../lib/consultations";
import { ConsultationCard, ConsultationNotices } from "./ConsultationCard";
import { fmtAge, fmtClock, fmtPrecise, PROVIDER_LABEL } from "../lib/format";
import { withAgents } from "./Agents";
import {
  BeaconIcon,
  EyeOffIcon,
  FinishedIcon,
  IdleIcon,
  InputIcon,
  LastKnownIcon,
  MachineIcon,
  MachineOffIcon,
  OkIcon,
  PendingMachineIcon,
  SoundOffIcon,
  SoundOnIcon,
  StreamOffIcon,
  TurnDoneIcon,
  WarnIcon,
  WorkingIcon,
} from "./Icons";
import { type MachineWork, MachinePanel, MachineStrip } from "./MachinePanel";
import { CollectorSettings } from "./CollectorSettings";
import { AccountStrip, QuotaContext } from "./Quota";
import { NotifyControl } from "./NotifyControl";
import {
  ConfBadge,
  HeartbeatRail,
  MachineMissingRow,
  MessageRow,
  MachineNeedsYouRow,
  NeedsYouRow,
  QuotaAlertRow,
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
  offlineSilenced: false,
  lastHeartbeatAt: now,
  rustdeskId: null,
  sessionCount: 0,
  metrics: null,
  coverage: [],
  observerVersion: null,
});

function deriveVisualState(
  snapshot: WallSnapshot | null,
  status: StreamStatus,
  hasLiveMachineAttention: boolean,
): VisualState {
  if (status === "reconnecting") return "dropped";
  if (!snapshot) return "calm";
  if (snapshot.header.needsYouCount > 0 || hasLiveMachineAttention || snapshot.quotaAlerts?.length) return "attention";
  if (snapshot.header.machinesMissing > 0) return "missing";
  return "calm";
}

/**
 * M1: `attention[]` may carry multiple open items per session (server-ordered,
 * representative item first with `alsoOpen`). Render ONE row per session using
 * the first live item for that session.
 */
function selectRepresentativeAttention(items: AttentionItem[]): {
  ny: AttentionItem[];
  ym: AttentionItem[];
} {
  const ny: AttentionItem[] = [];
  const ym: AttentionItem[] = [];
  const seenSessions = new Set<string>();

  for (const item of items) {
    if (item.freshness !== "live") continue;
    if (seenSessions.has(item.sessionId)) continue;
    seenSessions.add(item.sessionId);
    if (item.tier === "needs_you") {
      ny.push(item);
    } else {
      ym.push(item);
    }
  }

  return { ny, ym };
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
  chime: ChimeControls;
  onOpenPending: () => void;
  onOpenMetrics: (machineId?: string, range?: MetricsRange) => void;
  /** Go to one account's value on the metrics page. */
  onOpenAccount: (provider: QuotaProvider, account: string) => void;
  activeFixture: FixtureName | null;
  onSelectFixture?: (name: FixtureName) => void;
  onPatchMachine: PatchMachine;
  offlineAlertsSaving: boolean;
  /** Fixture mode: dismiss a Your move in the local snapshot (no request). */
  onLocalDismiss?: (attentionId: string) => void;
  onUnauthorized: () => void;
  /** Receipt order of `snapshot` (see `WallStreamState.snapshotReceipt`). */
  snapshotReceipt: number;
  latestSnapshotReceipt: () => number;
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
  chime,
  onOpenPending,
  onOpenMetrics,
  onOpenAccount,
  activeFixture,
  onSelectFixture,
  onPatchMachine,
  offlineAlertsSaving,
  onLocalDismiss,
  onUnauthorized,
  snapshotReceipt,
  latestSnapshotReceipt,
}: WallProps) {
  const boardRef = useRef<HTMLElement | null>(null);
  const [workspaceFor, setWorkspaceFor] = useState<SessionRow | null>(null);
  const closeWorkspaceMenu = useCallback(() => setWorkspaceFor(null), []);
  const [selectedMachineId, setSelectedMachineId] = useState<string | null>(() => {
    const params = new URLSearchParams(window.location.search);
    const explicit = params.get("machine");
    if (explicit) return explicit;
    if (params.get("panel") === "machines" || activeFixture === "machines") {
      return "m-desk";
    }
    if (activeFixture === "metrics") return "m-mini";
    return null;
  });

  // Sync panel default when switching between demo fixtures
  const firstMachineId = snapshot?.machines[0]?.machineId;
  useEffect(() => {
    if (activeFixture === "machines" || activeFixture === "metrics") {
      setSelectedMachineId((prev) => prev ?? firstMachineId ?? "m-desk");
    } else if (activeFixture) {
      const params = new URLSearchParams(window.location.search);
      if (params.get("panel") !== "machines" && !params.get("machine")) {
        setSelectedMachineId(null);
      }
    }
  }, [activeFixture, firstMachineId]);

  const sessionById = useMemo<Record<string, SessionRow>>(() => {
    if (!snapshot) return {};
    return Object.fromEntries(withAgents(snapshot.sessions).map((s) => [s.sessionId, s]));
  }, [snapshot]);

  const [provider, setProvider] = useState<Provider | "">("");
  const providers = [...new Set(snapshot?.sessions.map(s => s.provider))].sort();
  const filter = provider && providers.includes(provider) ? provider : "";
  const sessions = (snapshot?.sessions ?? []).filter(s => !filter || s.provider === filter);
  const { ny: needs, ym: ymAll } = snapshot
    ? selectRepresentativeAttention(snapshot.attention)
    : { ny: [], ym: [] };

  // Dismissed Your move rows leave at once; the server's next wall shows the session in Idle.
  const ymDismiss = useYourMoveDismiss({
    snapshot,
    snapshotReceipt,
    latestSnapshotReceipt,
    fixtureMode: Boolean(activeFixture),
    onLocalDismiss,
    onUnauthorized,
  });
  const ny = needs.filter(a => !filter || a.provider === filter);
  const moves = ymAll.filter(a => !ymDismiss.hidden.has(a.id));
  const ym = moves.filter(a => !filter || a.provider === filter);

  // M6.5 Exchange consultations: shown until they expire or Exchange says they're gone; only
  // answerable ones (not stale) count as Needs you.
  const allConsultations = useMemo(() => snapshot?.consultations ?? [], [snapshot]);
  const consultAnswers = useConsultationAnswer({
    consultations: allConsultations,
    fixtureMode: Boolean(activeFixture),
    onUnauthorized,
  });
  const consultations = visibleConsultations(snapshot, boardNow).filter(
    (c) => !consultAnswers.hidden.has(c.id),
  );
  const liveConsultationCount = consultations.filter((c) => !c.stale).length;
  // Just answered or deferred: shown briefly as resolved (not counted), then gone.
  const shownConsultations = [
    ...consultations,
    ...[...consultAnswers.resolved.values()]
      .map((r) => r.card)
      .filter((c) => !consultations.some((o) => o.id === c.id)),
  ].sort((a, b) => a.since - b.since || a.id.localeCompare(b.id));
  const exchangeDown = exchangeUnreachable(snapshot);

  const machineAttention = snapshot?.machineAttention ?? [];
  const quotaAlerts = snapshot?.quotaAlerts?.filter(a => a.provider !== "grok") ?? [];
  const liveMachineAttention = machineAttention.filter((m) => m.freshness === "live");
  const lastKnownMachineAttention = machineAttention.filter((m) => m.freshness === "last_known");

  const missing = snapshot
    ? snapshot.machines.filter((m) => snapshot.header.missingMachineIds.includes(m.machineId))
    : [];
  const working = sessions.filter((s) => s.state === "working" && s.freshness === "live");
  const idle = sessions.filter((s) => s.state === "idle" && s.freshness === "live");
  const finished = sessions.filter((s) => s.state === "finished" && s.freshness === "live");
  const lastKnown = sessions.filter((s) => s.freshness === "last_known");
  const unknown = sessions.filter((s) => s.state === "unknown" && s.freshness === "live");

  // Per machine: agents working and agents waiting on the owner. An online machine with
  // nothing working is idle, which the strip and the pill call out.
  const machineWork: Record<string, MachineWork> = {};
  for (const s of snapshot?.sessions ?? []) {
    if (s.state !== "working" || s.freshness !== "live") continue;
    (machineWork[s.machineId] ??= { working: 0, waiting: 0 }).working += 1;
  }
  for (const a of [...needs, ...moves]) {
    (machineWork[a.machineId] ??= { working: 0, waiting: 0 }).waiting += 1;
  }
  const idleMachines = snapshot
    ? snapshot.machines.filter(
        (m) => m.connectivity === "online" && !(machineWork[m.machineId]?.working > 0),
      )
    : [];

  const hasNeedsYouRows =
    ny.length > 0 ||
    liveMachineAttention.length > 0 ||
    shownConsultations.length > 0 ||
    consultAnswers.notices.length > 0;
  const hasLastKnownRows = lastKnown.length > 0 || lastKnownMachineAttention.length > 0;

  const messages = snapshot?.messages ?? [];
  // Every open request counts, not one per session: a second one on a card is news too.
  const needsYouItems = [
    ...(snapshot?.attention ?? [])
      .filter((a) => (!filter || a.provider === filter) && a.tier === "needs_you" && a.freshness === "live")
      .map((a) => ({ id: a.id, name: a.project })),
    ...liveMachineAttention.map((a) => ({
      id: a.id,
      name: machineById[a.machineId]?.name ?? a.machineId,
    })),
    ...consultations.map((c) => ({ id: consultationKey(c), name: c.origin ?? "Exchange" })),
  ];
  const { collapsed, isNew, toggle } = useCollapsedTiers({
    quota: quotaAlerts.map((a) => `${a.provider}:${a.since}`),
    missing: missing.map((m) => `${m.machineId}:${m.lastHeartbeatAt}`),
    needsYou: needsYouItems.map((n) => n.id),
  });
  // An answer that failed says so on its card for a few seconds: show the card meanwhile.
  if ([...consultAnswers.state.values()].some((p) => p.phase === "error")) collapsed.needsYou = false;
  const tierProps = (tier: Tier) => ({ collapsed: collapsed[tier], onToggle: () => toggle(tier) });

  // What the collapsed Needs you bar names, newest arrivals first.
  const newNeedsYou = needsYouItems.filter((n) => isNew("needsYou", n.id));
  const needsYouNames = [...new Set([...newNeedsYou, ...needsYouItems].map((n) => n.name))];

  const visualState = deriveVisualState(
    snapshot,
    status,
    liveMachineAttention.length > 0 || liveConsultationCount > 0,
  );

  // Density on desktop (>600px): comfortable spacing, then one tighter-spacing step (d1) when the
  // board would overflow, then it scrolls. Nothing is ever hidden or folded to make room; only
  // the owner collapses a tier. On phone (<=600px) the whole page scrolls in a single column.
  const layoutKey = snapshot
    ? `${visualState}:${shownConsultations.length}:${consultAnswers.notices.length}:${ny.length}:${liveMachineAttention.length}:${ym.length}:${working.length}:${idle.length}:${finished.length}:${lastKnown.length}:${lastKnownMachineAttention.length}:${unknown.length}:${missing.length}:${quotaAlerts.length}:${messages.length}:${snapshot.coverage.length}:${snapshot.machines.length}:${TIERS.filter((t) => collapsed[t]).join()}`
    : `empty:${status}`;

  useLayoutEffect(() => {
    const el = boardRef.current;
    if (!el) return;

    const fit = () => {
      el.classList.remove("d1");
      if (window.innerWidth <= 600) {
        el.dataset.density = "mobile";
        return;
      }
      let applied = "d0";
      if (el.scrollHeight > el.clientHeight + 1) {
        el.classList.add("d1");
        applied = el.scrollHeight > el.clientHeight + 1 ? "scroll" : "d1";
      }
      el.dataset.density = applied;
    };

    fit();
    // Re-fit on the next frame, not inside ResizeObserver delivery (fit resizes what it observes).
    let frame = 0;
    const schedule = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(fit);
    };
    // The tiers are watched too: a message that grows to a second line changes the height
    // without changing any count in `layoutKey`.
    const ro = new ResizeObserver(schedule);
    ro.observe(el);
    for (const tier of el.children) ro.observe(tier);
    window.addEventListener("resize", schedule);
    return () => {
      cancelAnimationFrame(frame);
      ro.disconnect();
      window.removeEventListener("resize", schedule);
    };
  }, [layoutKey]);

  useSaidFit(boardRef);

  const openMachinePanel = (machineId?: string) => {
    if (!snapshot || snapshot.machines.length === 0) return;
    if (machineId) {
      setSelectedMachineId(machineId);
      return;
    }
    const preferred = missing[0]?.machineId ?? snapshot.machines[0].machineId;
    setSelectedMachineId(preferred);
  };

  const getMachine = (id: string): Machine => machineById[id] ?? FALLBACK_MACHINE(id, boardNow);

  const droppedSinceSec =
    droppedAt !== null ? Math.max(0, Math.floor((clientNow - droppedAt) / 1000)) : 0;
  const displayedAttempt =
    activeFixture === "dropped"
      ? reconnectAttempt + Math.floor(droppedSinceSec / 5)
      : Math.max(1, reconnectAttempt);
  const nextTryInSec = 5 - (droppedSinceSec % 5);

  // Only a dropped stream gets a banner: then the wall itself is stale, which nothing below
  // shows. Everything else the old headline said is already in the tiers and the top bar.
  const renderStaleBanner = () => {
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

    return null;
  };

  const renderCoverage = () => {
    if (!snapshot) return null;
    const h = snapshot.header;
    if (snapshot.coverage.length > 0) {
      const firstGap = snapshot.coverage[0];
      const gapMachine = getMachine(firstGap.machineId);
      return (
        <>
          <WarnIcon />
          <span>
            Coverage <b>{`${h.coverageObserved} of ${h.coverageTotal}`}</b>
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
          Coverage <b>{`${h.coverageObserved} of ${h.coverageTotal}`}</b> agents observed
        </span>
      </>
    );
  };

  const h = snapshot?.header;
  const pendingCount = h?.pendingEnrollmentCount ?? 0;

  return (
    <QuotaContext.Provider value={{ quotas: snapshot?.quotas ?? [], now: boardNow }}>
    <WorkspaceMenuContext.Provider value={setWorkspaceFor}>
    <div data-state={visualState}>
      <div className="ambient" />
      <div className="edge" />

      <div className="wall">
        <header className="top">
          <div className="top-left">
            <div className="brand">
              <BeaconIcon />
              <b>AOC</b>
              <span>Agent Operations Center</span>
            </div>
            {snapshot && snapshot.machines.length > 0 && (
              <button
                type="button"
                className={`machines-pill${missing.length > 0 ? " has-missing" : ""}`}
                onClick={() => openMachinePanel()}
                aria-expanded={selectedMachineId !== null}
                title="Open machine metrics, coverage, and RustDesk settings"
              >
                <MachineIcon />
                <span>
                  {missing.length > 0
                    ? `${snapshot.machines.length - missing.length}/${snapshot.machines.length} machines`
                    : `${snapshot.machines.length} ${snapshot.machines.length === 1 ? "machine" : "machines"}`}
                </span>
                {idleMachines.length > 0 && (
                  <span className="pill-idle">{`${idleMachines.length} idle`}</span>
                )}
              </button>
            )}
            {providers.length > 1 && (
              <select
                className="provider-filter"
                aria-label="Filter threads by agent"
                data-provider={filter}
                value={filter}
                onChange={e => setProvider(e.target.value as Provider | "")}
              >
                <option value="">All agents</option>
                {providers.map(p => <option key={p} value={p}>{PROVIDER_LABEL[p]}</option>)}
              </select>
            )}
            {needs.length > ny.length && (
              <button type="button" className="pending-pill" onClick={() => setProvider("")}>
                {needs.length - ny.length} {needs.length - ny.length === 1 ? "needs" : "need"} you · Show all
              </button>
            )}
            {pendingCount > 0 && (
              <a
                href={activeFixture ? "/pending?fixture=pending" : "/pending"}
                className="pending-pill"
                onClick={(e) => {
                  e.preventDefault();
                  onOpenPending();
                }}
              >
                <PendingMachineIcon />
                <span className="pending-full">
                  {`${pendingCount} ${pendingCount === 1 ? "request" : "requests"} waiting for approval`}
                </span>
                <span className="pending-short">{`${pendingCount} pending`}</span>
              </a>
            )}
            {exchangeDown && (
              <span
                className="exchange-pill"
                role="status"
                title="The AOC can't reach Backplane Exchange. Consultation cards are stale and can't be answered until it's back."
              >
                <StreamOffIcon />
                <span className="exchange-full">Exchange unreachable</span>
                <span className="exchange-short">Exchange down</span>
              </span>
            )}
          </div>

          <div className="link">
            {snapshot && snapshot.collectors?.length > 0 && (
              <CollectorSettings collectors={snapshot.collectors} now={boardNow}
                fixture={Boolean(activeFixture)} onUnauthorized={onUnauthorized} />
            )}
            <NotifyControl />
            {chime.audioSupported && (
              <div className="sound-ctrl">
                {!chime.muted && !chime.audioUnlocked && (
                  <button
                    type="button"
                    className="sound-hint"
                    onClick={chime.enableSound}
                    title="Browsers require a click before playing alert audio"
                  >
                    click to enable sound
                  </button>
                )}
                <button
                  type="button"
                  className={`sound-btn${chime.muted ? " muted" : ""}`}
                  onClick={chime.toggleMute}
                  aria-pressed={chime.muted}
                  aria-label={chime.muted ? "Unmute Needs-you chime" : "Mute Needs-you chime"}
                  title={chime.muted ? "Unmute Needs-you chime" : "Mute Needs-you chime"}
                >
                  {chime.muted ? <SoundOffIcon /> : <SoundOnIcon />}
                  {chime.muted && <span>muted</span>}
                </button>
              </div>
            )}

            <div
              className="stream"
              role="status"
              title={
                status === "live" && lastMessageAt !== null
                  ? `Updated ${fmtAge((clientNow - lastMessageAt) / 1000)} ago`
                  : undefined
              }
            >
              {status === "reconnecting" ? (
                <>
                  <StreamOffIcon />
                  {/* The banner under the bar carries the last-update detail. */}
                  <span>Stream dropped</span>
                </>
              ) : status === "live" ? (
                <>
                  <i className="dot live" />
                  <span>Live</span>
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

        {status === "reconnecting" && (
          <section className="headline" role="status" aria-live="polite">
            {renderStaleBanner()}
          </section>
        )}

        <main className="board" ref={boardRef}>
          {quotaAlerts.length > 0 && (
            <TierSection className="t-mm" icon={<WarnIcon />} label="Account quota" count={quotaAlerts.length} {...tierProps("quota")}>
              {quotaAlerts.map(a => <QuotaAlertRow key={a.provider} alert={a} now={boardNow} />)}
            </TierSection>
          )}
          {snapshot && h && missing.length > 0 && (
            <TierSection
              className="t-mm"
              icon={<MachineOffIcon />}
              label="Machine missing"
              count={`${h.machinesMissing} of ${h.machinesTotal}`}
              extra={
                <HeartbeatRail
                  machines={snapshot.machines}
                  boardNow={boardNow}
                  onSelectMachine={openMachinePanel}
                />
              }
              {...tierProps("missing")}
            >
              {missing.map((m) => (
                <MachineMissingRow
                  key={m.machineId}
                  machine={m}
                  sessionCount={m.sessionCount}
                  boardNow={boardNow}
                  onSelectMachine={openMachinePanel}
                />
              ))}
            </TierSection>
          )}

          {h && hasNeedsYouRows && (
            <TierSection
              className="t-ny"
              icon={<BeaconIcon />}
              label="Needs you"
              count={ny.length + liveMachineAttention.length + liveConsultationCount}
              hint="blocked mid-turn"
              summary={needsYouNames.join(" · ")}
              newCount={newNeedsYou.length}
              keepMounted
              {...tierProps("needsYou")}
            >
              <ConsultationNotices notices={consultAnswers.notices} onDismiss={consultAnswers.dismissNotice} />
              {shownConsultations.map((card) => (
                <ConsultationCard
                  key={card.id}
                  card={card}
                  boardNow={boardNow}
                  phase={consultAnswers.state.get(card.id)}
                  onAnswer={consultAnswers.answer}
                />
              ))}
              {ny.map((item) => (
                <NeedsYouRow
                  key={item.id}
                  item={item}
                  machine={getMachine(item.machineId)}
                  session={sessionById[item.sessionId]}
                  boardNow={boardNow}
                  onSelectMachine={openMachinePanel}
                />
              ))}
              {liveMachineAttention.map((item) => (
                <MachineNeedsYouRow
                  key={item.id}
                  item={item}
                  machine={getMachine(item.machineId)}
                  boardNow={boardNow}
                  onSelectMachine={openMachinePanel}
                />
              ))}
            </TierSection>
          )}

          {h && ym.length > 0 && (
            <TierSection
              className="t-ym"
              icon={<TurnDoneIcon />}
              label="Your move"
              count={ym.length}
              hint="turn done, waiting for your prompt"
              {...tierProps("yourMove")}
            >
              <WorkspaceRows rows={ym} inOrder sessionOf={(item) => sessionById[item.sessionId]}>
                {(item) => (
                  <YourMoveRow
                    key={item.id}
                    item={item}
                    machine={getMachine(item.machineId)}
                    session={sessionById[item.sessionId]}
                    boardNow={boardNow}
                    onSelectMachine={openMachinePanel}
                    dismissing={ymDismiss.leaving.has(item.id)}
                    dismissFailed={ymDismiss.failed.has(item.id)}
                    onDismiss={ymDismiss.dismiss}
                  />
                )}
              </WorkspaceRows>
            </TierSection>
          )}

          {h && working.length > 0 && (
            <TierSection
              className="t-wk"
              icon={<WorkingIcon />}
              label="Working"
              count={working.length}
              hint="turn in progress"
              {...tierProps("working")}
            >
              <WorkspaceRows rows={working} sessionOf={(s) => s}>
                {(s) => (
                  <SessionRowView
                    key={s.sessionId}
                    session={s}
                    machine={getMachine(s.machineId)}
                    gap={undefined}
                    boardNow={boardNow}
                    onSelectMachine={openMachinePanel}
                  />
                )}
              </WorkspaceRows>
            </TierSection>
          )}

          {h && idle.length > 0 && (
            <TierSection
              className="t-idle"
              icon={<IdleIcon />}
              label="Idle"
              count={idle.length}
              hint="observed, no active turn"
              {...tierProps("idle")}
            >
              <WorkspaceRows rows={idle} sessionOf={(s) => s}>
                {(s) => (
                  <SessionRowView
                    key={s.sessionId}
                    session={s}
                    machine={getMachine(s.machineId)}
                    gap={undefined}
                    boardNow={boardNow}
                    onSelectMachine={openMachinePanel}
                  />
                )}
              </WorkspaceRows>
            </TierSection>
          )}

          {h && finished.length > 0 && (
            <TierSection
              className="t-fin"
              icon={<FinishedIcon />}
              label="Finished"
              count={finished.length}
              hint="headless runs, shown for 10 min"
              {...tierProps("finished")}
            >
              {finished.map((s) => (
                <SessionRowView
                  key={s.sessionId}
                  session={s}
                  machine={getMachine(s.machineId)}
                  gap={undefined}
                  boardNow={boardNow}
                  onSelectMachine={openMachinePanel}
                />
              ))}
            </TierSection>
          )}

          {h && hasLastKnownRows && (
            <TierSection
              className="t-lk"
              icon={<LastKnownIcon />}
              label="Last known"
              count={lastKnown.length + lastKnownMachineAttention.length}
              hint="machine not reporting; state may be out of date"
              {...tierProps("lastKnown")}
            >
              {lastKnownMachineAttention.map((item) => (
                <MachineNeedsYouRow
                  key={item.id}
                  item={item}
                  machine={getMachine(item.machineId)}
                  boardNow={boardNow}
                  onSelectMachine={openMachinePanel}
                />
              ))}
              {lastKnown.map((s) => (
                <SessionRowView
                  key={s.sessionId}
                  session={s}
                  machine={getMachine(s.machineId)}
                  gap={undefined}
                  boardNow={boardNow}
                  onSelectMachine={openMachinePanel}
                />
              ))}
            </TierSection>
          )}

          {h && unknown.length > 0 && (
            <TierSection
              className="t-unk"
              icon={<EyeOffIcon />}
              label="Not observed"
              count={unknown.length}
              hint="adapter coverage gap; state unknown, not idle"
              {...tierProps("unobserved")}
            >
              {unknown.map((s) => (
                <SessionRowView
                  key={s.sessionId}
                  session={s}
                  machine={getMachine(s.machineId)}
                  gap={snapshot?.coverage.find((c) => c.sessionId === s.sessionId)}
                  boardNow={boardNow}
                  onSelectMachine={openMachinePanel}
                />
              ))}
            </TierSection>
          )}

          {messages.length > 0 && (
            <TierSection
              className="t-msg"
              icon={<InputIcon />}
              label="Messages"
              count={messages.length}
              hint="sent to agents in the last day"
              {...tierProps("messages")}
            >
              {messages.map((m) => (
                <MessageRow key={m.id} message={m} boardNow={boardNow} />
              ))}
            </TierSection>
          )}
        </main>

        {snapshot && snapshot.machines.length > 0 && (
          <MachineStrip
            machines={snapshot.machines}
            sessions={snapshot.sessions}
            work={machineWork}
            boardNow={boardNow}
            selectedMachineId={selectedMachineId}
            onSelectMachine={(id) => setSelectedMachineId(id)}
          />
        )}

        {snapshot && (snapshot.quotas?.length ?? 0) > 0 && (
          <AccountStrip quotas={snapshot.quotas} collectors={snapshot.collectors} boardNow={boardNow} onOpenAccount={onOpenAccount} />
        )}

        <footer className="foot">
          <div className="cov">{renderCoverage()}</div>
          <div className="legend">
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

      {snapshot && selectedMachineId !== null && snapshot.machines.length > 0 && (
        <MachinePanel
          machines={snapshot.machines}
          selectedMachineId={selectedMachineId}
          boardNow={boardNow}
          fixtureMode={Boolean(activeFixture)}
          work={machineWork}
          onSelectMachine={(id) => setSelectedMachineId(id)}
          onOpenMetrics={onOpenMetrics}
          onClose={() => setSelectedMachineId(null)}
          onMachinePatched={onPatchMachine}
          offlineAlertsSaving={offlineAlertsSaving}
          onUnauthorized={onUnauthorized}
        />
      )}
      {workspaceFor && (
        <WorkspaceMenu
          key={workspaceFor.sessionId}
          session={workspaceFor}
          inUse={[...new Set((snapshot?.sessions ?? []).flatMap((s) => s.workspace ?? []))]}
          fixture={Boolean(activeFixture)}
          onClose={closeWorkspaceMenu}
          onUnauthorized={onUnauthorized}
        />
      )}
    </div>
    </WorkspaceMenuContext.Provider>
    </QuotaContext.Provider>
  );
}
