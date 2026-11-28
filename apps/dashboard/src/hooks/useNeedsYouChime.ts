import type { AttentionItem, WallSnapshot } from "@aoc/protocol";
import { useEffect, useRef } from "react";

export type NeedsYouChimeCallback = (newItems: AttentionItem[]) => void;

/**
 * M1 hook: detects newly appeared `needs_you` condition IDs on a live stream.
 * Does not fire on initial mount, streamId reset, or dropped streams.
 * In M0 the default callback is a no-op; M1 wires Web Audio chime playback here.
 */
export function useNeedsYouChime(
  snapshot: WallSnapshot | null,
  streamLive: boolean,
  onNewNeedsYou?: NeedsYouChimeCallback,
): void {
  const seenRef = useRef<{ streamId: string | null; ids: Set<string> }>({
    streamId: null,
    ids: new Set(),
  });

  useEffect(() => {
    if (!snapshot || !streamLive) return;

    const currentNeedsYou = snapshot.attention.filter((item) => item.tier === "needs_you");
    const currentIds = new Set(currentNeedsYou.map((item) => item.id));

    if (seenRef.current.streamId !== snapshot.streamId) {
      seenRef.current = { streamId: snapshot.streamId, ids: currentIds };
      return;
    }

    const newlyOpened = currentNeedsYou.filter((item) => !seenRef.current.ids.has(item.id));
    seenRef.current.ids = currentIds;

    if (newlyOpened.length > 0 && onNewNeedsYou) {
      onNewNeedsYou(newlyOpened);
    }
  }, [snapshot, streamLive, onNewNeedsYou]);
}
