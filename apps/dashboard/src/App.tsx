import type { Machine } from "@aoc/protocol";
import { useCallback, useEffect, useMemo, useState } from "react";
import { Wall } from "./components/Wall";
import { DEMO_FIXTURES, type FixtureName, parseFixtureParam } from "./fixtures/wallFixtures";
import { useNeedsYouChime } from "./hooks/useNeedsYouChime";
import { useTabStatus } from "./hooks/useTabStatus";
import { useWallStream } from "./hooks/useWallStream";

export function App() {
  const [fixture, setFixture] = useState<FixtureName | null>(() =>
    parseFixtureParam(window.location.search),
  );

  const selectFixture = useCallback((next: FixtureName) => {
    setFixture(next);
    const url = new URL(window.location.href);
    url.searchParams.set("fixture", next);
    window.history.replaceState(null, "", url.toString());
  }, []);

  useEffect(() => {
    const onPopState = () => setFixture(parseFixtureParam(window.location.search));
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, []);

  useEffect(() => {
    if (!fixture) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const match = DEMO_FIXTURES.find((f) => f.keyNum === e.key);
      if (match) selectFixture(match.id);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [fixture, selectFixture]);

  const stream = useWallStream(fixture);

  const machineById = useMemo<Record<string, Machine>>(() => {
    if (!stream.snapshot) return {};
    return Object.fromEntries(stream.snapshot.machines.map((m) => [m.machineId, m]));
  }, [stream.snapshot]);

  useTabStatus(stream.snapshot, stream.status, machineById);
  // M1 chime hook: callback intentionally omitted in M0 (no-op).
  useNeedsYouChime(stream.snapshot, stream.status === "live");

  return (
    <Wall
      snapshot={stream.snapshot}
      status={stream.status}
      lastMessageAt={stream.lastMessageAt}
      droppedAt={stream.droppedAt}
      reconnectAttempt={stream.reconnectAttempt}
      clientNow={stream.clientNow}
      boardNow={stream.boardNow}
      machineById={machineById}
      activeFixture={fixture}
      onSelectFixture={fixture ? selectFixture : undefined}
    />
  );
}
