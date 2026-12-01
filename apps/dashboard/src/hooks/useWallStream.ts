import type { SseHeartbeat, WallSnapshot } from "@aoc/protocol";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createFixtureBundle, type WallFixtureName } from "../fixtures/wallFixtures";

const STREAM_DROP_MS = 5_000;
const RETRY_INTERVAL_MS = 5_000;
const STREAM_URL = "/api/v1/stream";
const AUTH_ME_URL = "/api/v1/auth/me";

export type StreamStatus = "connecting" | "live" | "reconnecting";

export interface MachinePatch {
  name?: string;
  rustdeskId?: string | null;
  offlineSilenced?: boolean;
}

export type PatchMachine = (
  machineId: string,
  patch: MachinePatch,
  phase?: "optimistic" | "rollback",
) => void;

export interface WallStreamState {
  snapshot: WallSnapshot | null;
  status: StreamStatus;
  /** Client-clock timestamp of last received snapshot or heartbeat. */
  lastMessageAt: number | null;
  /** Client-clock timestamp when the stream entered dropped/reconnecting state. */
  droppedAt: number | null;
  reconnectAttempt: number;
  /** Current client wall clock (ticks every 1s). */
  clientNow: number;
  /**
   * Reference server timestamp used to compute all board ages.
   * Live: clientNow + serverOffsetMs.
   * Dropped: frozen at the server time of the last message.
   */
  boardNow: number;
  /** Server clock offset (serverTime - clientNow). */
  serverOffsetMs: number;
  /** Applies an immediate local update to a machine (fixture edits + live optimistic PATCH). */
  patchMachine: PatchMachine;
  offlineAlertsSaving: boolean;
  /** Fixture mode only: dismiss a Your move locally (the session moves to Idle), no request. */
  dismissAttentionLocal: (attentionId: string) => void;
  /**
   * Receipt number of `snapshot`: from a counter that goes up for every snapshot this tab
   * receives (in arrival order, across reconnects). Local patches keep the number. 0: none yet.
   */
  snapshotReceipt: number;
  /** The counter's current value: the receipt number of the latest snapshot received so far. */
  latestSnapshotReceipt: () => number;
}

function patchMachineInSnapshot(snap: WallSnapshot, machineId: string, patch: MachinePatch): WallSnapshot {
  const { name, rustdeskId, offlineSilenced } = patch;
  const machines = snap.machines.map((m) =>
    m.machineId === machineId
      ? {
          ...m,
          ...(name !== undefined ? { name } : {}),
          ...(rustdeskId !== undefined ? { rustdeskId } : {}),
          ...(offlineSilenced !== undefined ? { offlineSilenced } : {}),
        }
      : m,
  );
  if (offlineSilenced === undefined) return { ...snap, machines };
  const missingMachineIds = machines
    .filter((m) => m.connectivity !== "online" && !m.offlineSilenced)
    .map((m) => m.machineId);
  return {
    ...snap,
    machines,
    header: { ...snap.header, missingMachineIds, machinesMissing: missingMachineIds.length },
  };
}

/**
 * What the server does on dismiss, for fixtures: the session's open Your move items go, and with
 * nothing else open it counts as Idle. Header counts follow the server's rules.
 */
function dismissInSnapshot(snap: WallSnapshot, attentionId: string, now: number): WallSnapshot {
  const item = snap.attention.find((a) => a.id === attentionId);
  if (!item || item.tier !== "your_move") return snap;
  const attention = snap.attention.filter(
    (a) => !(a.sessionId === item.sessionId && a.tier === "your_move"),
  );
  const stillOpen = attention.filter((a) => a.sessionId === item.sessionId).length;
  const sessions = snap.sessions.map((s) =>
    s.sessionId === item.sessionId && stillOpen === 0 && s.state === "your_move"
      ? { ...s, state: "idle" as const, stateSince: now, turnStartedAt: null }
      : s,
  );
  const firstTier = new Map<string, string>();
  for (const a of attention) {
    if (a.freshness === "live" && !firstTier.has(a.sessionId)) firstTier.set(a.sessionId, a.tier);
  }
  const needsYouCount = [...firstTier.values()].filter((t) => t === "needs_you").length;
  const yourMoveCount = firstTier.size - needsYouCount;
  const idleCount = sessions.filter((s) => s.state === "idle" && s.freshness === "live").length;
  return {
    ...snap,
    attention: attention.map((a) =>
      a.sessionId === item.sessionId
        ? { ...a, alsoOpen: Math.max(0, stillOpen - 1) }
        : a,
    ),
    sessions,
    header: {
      ...snap.header,
      needsYouCount,
      yourMoveCount,
      waitingCount: needsYouCount + yourMoveCount,
      idleCount,
    },
  };
}

interface InternalLiveState {
  snapshot: WallSnapshot | null;
  snapshotReceipt: number;
  status: StreamStatus;
  lastMessageAt: number | null;
  lastServerTime: number | null;
  droppedAt: number | null;
  reconnectAttempt: number;
  serverOffsetMs: number;
  connectedAt: number;
}

export function useWallStream(
  fixture: WallFixtureName | null,
  options?: { enabled?: boolean; onUnauthorized?: () => void },
): WallStreamState {
  const enabled = options?.enabled ?? true;
  const onUnauthorizedRef = useRef(options?.onUnauthorized);
  onUnauthorizedRef.current = options?.onUnauthorized;

  const [clientNow, setClientNow] = useState<number>(() => Date.now());
  const [pendingOfflineAlerts, setPendingOfflineAlerts] = useState<{
    machineId: string;
    offlineSilenced: boolean;
  } | null>(null);

  const [fixtureState, setFixtureState] = useState<{
    name: WallFixtureName;
    bundle: ReturnType<typeof createFixtureBundle>;
  } | null>(() => (fixture ? { name: fixture, bundle: createFixtureBundle(fixture) } : null));

  useEffect(() => {
    if (!fixture) {
      setFixtureState(null);
      return;
    }
    const now = Date.now();
    setClientNow(now);
    setFixtureState({ name: fixture, bundle: createFixtureBundle(fixture, now) });
  }, [fixture]);

  const [live, setLive] = useState<InternalLiveState>(() => {
    const now = Date.now();
    return {
      snapshot: null,
      snapshotReceipt: 0,
      status: "connecting",
      lastMessageAt: null,
      lastServerTime: null,
      droppedAt: null,
      reconnectAttempt: 0,
      serverOffsetMs: 0,
      connectedAt: now,
    };
  });

  const liveRef = useRef(live);
  liveRef.current = live;

  // Bumped synchronously as each snapshot arrives, before React renders it.
  const receiptCounter = useRef(0);
  const latestSnapshotReceipt = useCallback(() => receiptCounter.current, []);

  // 1s wall clock ticker (drives live ages, clock, and 5s drop detection)
  useEffect(() => {
    if (!enabled) return;
    const id = window.setInterval(() => {
      const now = Date.now();
      setClientNow(now);

      if (fixture) {
        // Keep live fixture heartbeats fresh every 2s so "Live · updated 1s/2s ago" stays alive
        setFixtureState((prev) => {
          if (!prev || prev.bundle.streamStatus !== "live") return prev;
          if (now - prev.bundle.lastMessageAt >= 2_000) {
            return {
              ...prev,
              bundle: { ...prev.bundle, lastMessageAt: now },
            };
          }
          return prev;
        });
        return;
      }

      setLive((prev) => {
        const refTime = prev.lastMessageAt ?? prev.connectedAt;
        if (now - refTime >= STREAM_DROP_MS) {
          if (prev.status !== "reconnecting") {
            return {
              ...prev,
              status: "reconnecting",
              droppedAt: prev.droppedAt ?? now,
              reconnectAttempt: Math.max(1, prev.reconnectAttempt),
            };
          }
        }
        return prev;
      });
    }, 1000);
    return () => window.clearInterval(id);
  }, [fixture, enabled]);

  // Live SSE subscription (disabled when rendering local fixtures or when not active/authenticated)
  useEffect(() => {
    if (fixture || !enabled) return;

    let closed = false;
    let es: EventSource | null = null;
    let stallTimer: number | null = null;
    let lastAuthProbeAt = 0;

    // A new subscription never trusts a board cached from a previous one (e.g. after
    // visiting Pending Machines): show "connecting" until this stream sends a snapshot.
    setLive((prev) => ({
      ...prev,
      snapshot: null,
      status: "connecting",
      lastMessageAt: null,
      droppedAt: null,
      connectedAt: Date.now(),
    }));

    const probeAuthOnError = () => {
      const now = Date.now();
      if (now - lastAuthProbeAt < 4_000) return;
      lastAuthProbeAt = now;
      void fetch(AUTH_ME_URL, { credentials: "same-origin" })
        .then((res) => {
          if (!closed && res.status === 401) {
            onUnauthorizedRef.current?.();
          }
        })
        .catch(() => {
          // Network down — remain in reconnecting state
        });
    };

    const openStream = () => {
      if (closed) return;
      if (es) {
        es.close();
        es = null;
      }

      const source = new EventSource(STREAM_URL);
      es = source;
      // Heartbeats alone must not validate a board: only after this connection's snapshot.
      let gotSnapshot = false;

      source.addEventListener("snapshot", (event) => {
        if (closed) return;
        let next: WallSnapshot;
        try {
          next = JSON.parse((event as MessageEvent<string>).data) as WallSnapshot;
        } catch {
          return;
        }
        gotSnapshot = true;
        receiptCounter.current += 1;
        const receipt = receiptCounter.current;
        const now = Date.now();
        setClientNow(now);
        setLive((prev) => {
          const sameStream = prev.snapshot !== null && prev.snapshot.streamId === next.streamId;
          // Within the same streamId ignore older seq; a changed streamId replaces state whole.
          if (sameStream && prev.snapshot && next.seq < prev.snapshot.seq) {
            return {
              ...prev,
              status: "live",
              lastMessageAt: now,
              lastServerTime: next.serverTime,
              serverOffsetMs: next.serverTime - now,
              droppedAt: null,
              reconnectAttempt: 0,
            };
          }
          return {
            snapshot: next,
            snapshotReceipt: receipt,
            status: "live",
            lastMessageAt: now,
            lastServerTime: next.serverTime,
            serverOffsetMs: next.serverTime - now,
            droppedAt: null,
            reconnectAttempt: 0,
            connectedAt: prev.connectedAt,
          };
        });
      });

      source.addEventListener("heartbeat", (event) => {
        if (closed) return;
        let hb: SseHeartbeat;
        try {
          hb = JSON.parse((event as MessageEvent<string>).data) as SseHeartbeat;
        } catch {
          return;
        }
        const now = Date.now();
        setClientNow(now);
        setLive((prev) => ({
          ...prev,
          status: gotSnapshot && prev.snapshot ? "live" : prev.status,
          lastMessageAt: now,
          lastServerTime: hb.serverTime,
          serverOffsetMs: hb.serverTime - now,
          droppedAt: null,
          reconnectAttempt: 0,
        }));
      });

      source.onerror = () => {
        if (closed) return;
        const now = Date.now();
        setLive((prev) => ({
          ...prev,
          status: "reconnecting",
          droppedAt: prev.droppedAt ?? now,
          reconnectAttempt: prev.reconnectAttempt + 1,
        }));
        probeAuthOnError();
      };
    };

    openStream();

    // Watchdog: if the connection goes silent for >= 5s (e.g., half-open TCP or server down),
    // proactively recycle EventSource on a 5s cadence so recovery is prompt.
    stallTimer = window.setInterval(() => {
      if (closed) return;
      const cur = liveRef.current;
      const now = Date.now();
      const refTime = cur.lastMessageAt ?? cur.connectedAt;
      if (now - refTime >= RETRY_INTERVAL_MS) {
        setLive((prev) => ({
          ...prev,
          status: "reconnecting",
          droppedAt: prev.droppedAt ?? now,
          reconnectAttempt: prev.reconnectAttempt + 1,
        }));
        openStream();
      }
    }, RETRY_INTERVAL_MS);

    return () => {
      closed = true;
      if (stallTimer !== null) window.clearInterval(stallTimer);
      if (es) es.close();
    };
  }, [fixture, enabled]);

  const patchMachine = useCallback<PatchMachine>(
    (machineId, patch, phase) => {
      if (fixture) {
        setFixtureState((prev) =>
          prev
            ? {
                ...prev,
                bundle: {
                  ...prev.bundle,
                  snapshot: patchMachineInSnapshot(prev.bundle.snapshot, machineId, patch),
                },
              }
            : prev,
        );
        return;
      }

      if (phase === "optimistic" && patch.offlineSilenced !== undefined) {
        setPendingOfflineAlerts({ machineId, offlineSilenced: patch.offlineSilenced });
        return;
      }
      if (patch.offlineSilenced !== undefined || phase === "rollback") {
        setPendingOfflineAlerts((pending) => pending?.machineId === machineId ? null : pending);
      }
      if (phase === "rollback") return;
      setLive((prev) =>
        prev.snapshot
          ? { ...prev, snapshot: patchMachineInSnapshot(prev.snapshot, machineId, patch) }
          : prev,
      );
    },
    [fixture],
  );

  // Keep the pending switch visible on top of incoming snapshots until the PATCH settles.
  const liveSnapshot = useMemo(() => {
    if (!live.snapshot || !pendingOfflineAlerts) return live.snapshot;
    return patchMachineInSnapshot(live.snapshot, pendingOfflineAlerts.machineId, pendingOfflineAlerts);
  }, [live.snapshot, pendingOfflineAlerts]);

  const dismissAttentionLocal = useCallback(
    (attentionId: string) => {
      if (!fixture) return;
      setFixtureState((prev) =>
        prev
          ? {
              ...prev,
              bundle: {
                ...prev.bundle,
                snapshot: dismissInSnapshot(prev.bundle.snapshot, attentionId, Date.now()),
              },
            }
          : prev,
      );
    },
    [fixture],
  );

  if (fixture) {
    const active =
      fixtureState && fixtureState.name === fixture
        ? fixtureState.bundle
        : createFixtureBundle(fixture, clientNow);
    const boardNow =
      active.streamStatus === "live"
        ? clientNow
        : (active.droppedAt ?? active.lastMessageAt);
    return {
      snapshot: active.snapshot,
      status: active.streamStatus,
      lastMessageAt: active.lastMessageAt,
      droppedAt: active.droppedAt,
      reconnectAttempt: active.reconnectAttempt,
      clientNow,
      boardNow,
      serverOffsetMs: 0,
      patchMachine,
      offlineAlertsSaving: false,
      dismissAttentionLocal,
      snapshotReceipt: 0,
      latestSnapshotReceipt,
    };
  }

  const boardNow =
    live.status === "reconnecting"
      ? (live.lastServerTime ??
        (live.lastMessageAt !== null
          ? live.lastMessageAt + live.serverOffsetMs
          : live.droppedAt ?? clientNow))
      : clientNow + live.serverOffsetMs;

  return {
    snapshot: liveSnapshot,
    status: live.status,
    lastMessageAt: live.lastMessageAt,
    droppedAt: live.droppedAt,
    reconnectAttempt: live.reconnectAttempt,
    clientNow,
    boardNow,
    serverOffsetMs: live.serverOffsetMs,
    patchMachine,
    offlineAlertsSaving: pendingOfflineAlerts !== null,
    dismissAttentionLocal,
    snapshotReceipt: live.snapshotReceipt,
    latestSnapshotReceipt,
  };
}
