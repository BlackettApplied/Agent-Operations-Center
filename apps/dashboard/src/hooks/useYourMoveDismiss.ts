import type { WallSnapshot } from "@aoc/protocol";
import { useCallback, useEffect, useRef, useState } from "react";

/** How long a dismissed row fades before it leaves the list (matches `.row.dismissing`). */
const FADE_MS = 220;
/** How long "Couldn't dismiss" stays in the cell after a failed request. */
const ERROR_MS = 4_000;
/** After the server accepted a dismissal, the longest we wait for a wall without the item. */
const SETTLE_MS = 15_000;

export interface YourMoveDismiss {
  /** Rows dismissed locally that the server snapshot may still list: kept off the wall. */
  hidden: ReadonlySet<string>;
  /** Rows fading out right now. */
  leaving: ReadonlySet<string>;
  /** Rows whose dismiss request just failed (shown again, with a brief error). */
  failed: ReadonlySet<string>;
  dismiss: (attentionId: string) => void;
}

/**
 * One dismissal attempt per item at a time:
 * - `inflight`: the POST runs. The row stays suppressed whatever snapshots arrive meanwhile.
 * - `accepted`: the server took it. Suppressed until a snapshot RECEIVED after that (receipt
 *   number above `acceptedAtReceipt`) no longer lists the item, or `SETTLE_MS` pass. Snapshots
 *   received while the POST ran never release it, even if React renders them after the response.
 * Further activations of the item are ignored until the attempt ends (released or failed).
 */
interface Attempt {
  attempt: number;
  phase: "inflight" | "accepted";
  acceptedAtReceipt: number;
}

function withId(set: ReadonlySet<string>, id: string): ReadonlySet<string> {
  if (set.has(id)) return set;
  const next = new Set(set);
  next.add(id);
  return next;
}

function withoutId(set: ReadonlySet<string>, id: string): ReadonlySet<string> {
  if (!set.has(id)) return set;
  const next = new Set(set);
  next.delete(id);
  return next;
}

/**
 * Dismissing a Your move from the wall: the row fades out at once (optimistic) while
 * `POST /api/v1/attention/:id/dismiss` runs; the server then pushes a wall with the session in
 * Idle. A failed request brings the row back, once, with a brief "Couldn't dismiss". In fixture
 * mode there is no request: `onLocalDismiss` moves the session to Idle in the local snapshot.
 *
 * Every timer belongs to the attempt that scheduled it: a new attempt on the item clears the
 * item's timers, and a callback whose attempt is no longer the item's latest does nothing.
 *
 * After unmount nothing runs: requests are aborted, no timer is scheduled, no state is set and
 * `onUnauthorized` is not called.
 */
export function useYourMoveDismiss({
  snapshot,
  snapshotReceipt,
  latestSnapshotReceipt,
  fixtureMode,
  onLocalDismiss,
  onUnauthorized,
}: {
  snapshot: WallSnapshot | null;
  /** Receipt number of `snapshot` (monotonic across the tab's stream). */
  snapshotReceipt: number;
  /** Receipt number of the latest snapshot received so far (rendered or not). */
  latestSnapshotReceipt: () => number;
  fixtureMode: boolean;
  onLocalDismiss?: (attentionId: string) => void;
  onUnauthorized: () => void;
}): YourMoveDismiss {
  const [hidden, setHidden] = useState<ReadonlySet<string>>(() => new Set());
  const [leaving, setLeaving] = useState<ReadonlySet<string>>(() => new Set());
  const [failed, setFailed] = useState<ReadonlySet<string>>(() => new Set());

  const pending = useRef(new Map<string, Attempt>());
  /** The item's most recent attempt id (kept after it fails, for its error timer). */
  const latestAttempt = useRef(new Map<string, number>());
  const attemptSeq = useRef(0);
  const itemTimers = useRef(new Map<string, Set<number>>());
  const requests = useRef(new Set<AbortController>());
  const alive = useRef(false);

  useEffect(() => {
    alive.current = true;
    const timerMap = itemTimers.current;
    const requestSet = requests.current;
    const pendingMap = pending.current;
    const attemptMap = latestAttempt.current;
    return () => {
      alive.current = false;
      for (const set of timerMap.values()) for (const t of set) window.clearTimeout(t);
      timerMap.clear();
      for (const ctrl of requestSet) ctrl.abort();
      requestSet.clear();
      pendingMap.clear();
      attemptMap.clear();
    };
  }, []);

  const clearItemTimers = useCallback((id: string) => {
    const set = itemTimers.current.get(id);
    if (!set) return;
    for (const t of set) window.clearTimeout(t);
    itemTimers.current.delete(id);
  }, []);

  /**
   * setTimeout owned by attempt `attempt` of item `id`: never scheduled or run after unmount,
   * and a no-op once a newer attempt on the item started.
   */
  const laterFor = useCallback(
    (id: string, attempt: number, fn: () => void, ms: number): void => {
      if (!alive.current) return;
      const t = window.setTimeout(() => {
        const set = itemTimers.current.get(id);
        set?.delete(t);
        if (set && set.size === 0) itemTimers.current.delete(id);
        if (!alive.current || latestAttempt.current.get(id) !== attempt) return;
        fn();
      }, ms);
      let set = itemTimers.current.get(id);
      if (!set) {
        set = new Set();
        itemTimers.current.set(id, set);
      }
      set.add(t);
    },
    [],
  );

  /** The attempt is over: stop suppressing the row and accept new activations. */
  const release = useCallback(
    (id: string, attempt: number) => {
      if (pending.current.get(id)?.attempt !== attempt) return;
      pending.current.delete(id);
      clearItemTimers(id);
      if (!alive.current) return;
      setLeaving((prev) => withoutId(prev, id));
      setHidden((prev) => withoutId(prev, id));
    },
    [clearItemTimers],
  );

  const accept = useCallback(
    (id: string, attempt: number) => {
      const entry = pending.current.get(id);
      if (!alive.current || entry?.attempt !== attempt || entry.phase !== "inflight") return;
      // Only snapshots received from now on can show the dismissal.
      pending.current.set(id, {
        attempt,
        phase: "accepted",
        acceptedAtReceipt: latestSnapshotReceipt(),
      });
      laterFor(id, attempt, () => release(id, attempt), SETTLE_MS);
    },
    [latestSnapshotReceipt, laterFor, release],
  );

  // A snapshot received after the server accepted the dismissal that no longer lists the item
  // ends it. Snapshots received earlier (while the POST ran) change nothing, whenever they render.
  useEffect(() => {
    if (!snapshot || pending.current.size === 0) return;
    const listed = new Set(snapshot.attention.map((a) => a.id));
    for (const [id, entry] of [...pending.current]) {
      if (
        entry.phase === "accepted" &&
        snapshotReceipt > entry.acceptedAtReceipt &&
        !listed.has(id)
      ) {
        release(id, entry.attempt);
      }
    }
  }, [snapshot, snapshotReceipt, release]);

  const dismiss = useCallback(
    (id: string) => {
      if (!alive.current || pending.current.has(id)) return; // one attempt per item at a time
      attemptSeq.current += 1;
      const attempt = attemptSeq.current;
      latestAttempt.current.set(id, attempt);
      clearItemTimers(id); // e.g. the previous attempt's error timer
      pending.current.set(id, { attempt, phase: "inflight", acceptedAtReceipt: 0 });
      setFailed((prev) => withoutId(prev, id));
      setLeaving((prev) => withId(prev, id));

      laterFor(
        id,
        attempt,
        () => {
          if (pending.current.get(id)?.attempt !== attempt) return; // failed during the fade
          setLeaving((prev) => withoutId(prev, id));
          if (fixtureMode) {
            // The local snapshot drops the item in the same render: nothing left to suppress.
            pending.current.delete(id);
            onLocalDismiss?.(id);
            return;
          }
          setHidden((prev) => withId(prev, id));
        },
        FADE_MS,
      );

      if (fixtureMode) return;

      const fail = () => {
        const entry = pending.current.get(id);
        if (!alive.current || entry?.attempt !== attempt || entry.phase !== "inflight") return;
        pending.current.delete(id);
        clearItemTimers(id); // this attempt's fade
        setLeaving((prev) => withoutId(prev, id));
        setHidden((prev) => withoutId(prev, id));
        setFailed((prev) => withId(prev, id));
        laterFor(id, attempt, () => setFailed((prev) => withoutId(prev, id)), ERROR_MS);
      };

      const ctrl = new AbortController();
      requests.current.add(ctrl);
      void fetch(`/api/v1/attention/${encodeURIComponent(id)}/dismiss`, {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({}),
        signal: ctrl.signal,
      })
        .then((res) => {
          if (!alive.current) return;
          // 404: already resolved (a new turn started, it aged out, another tab or a sibling
          // dismissal on the same session took it).
          if (res.ok || res.status === 404) {
            accept(id, attempt);
            return;
          }
          if (res.status === 401) onUnauthorized();
          fail();
        })
        .catch(fail)
        .finally(() => {
          requests.current.delete(ctrl);
        });
    },
    [fixtureMode, onLocalDismiss, onUnauthorized, laterFor, accept, clearItemTimers],
  );

  return { hidden, leaving, failed, dismiss };
}
