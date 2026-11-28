import type { Machine } from "@aoc/protocol";
import { useCallback, useEffect, useMemo, useState } from "react";
import { BeaconIcon } from "./components/Icons";
import { LoginPage } from "./components/LoginPage";
import { PendingPage } from "./components/PendingPage";
import { Wall } from "./components/Wall";
import {
  DEMO_FIXTURES,
  type FixtureName,
  isWallFixture,
  parseFixtureParam,
} from "./fixtures/wallFixtures";
import { useNeedsYouChime } from "./hooks/useNeedsYouChime";
import { useTabStatus } from "./hooks/useTabStatus";
import { useWallStream } from "./hooks/useWallStream";

type Route = "wall" | "pending";
type AuthState = "checking" | "authenticated" | "unauthenticated" | "error";

function parseRoute(pathname: string): Route {
  return pathname.replace(/\/+$/, "") === "/pending" ? "pending" : "wall";
}

export function App() {
  const [route, setRoute] = useState<Route>(() => parseRoute(window.location.pathname));
  const [fixture, setFixture] = useState<FixtureName | null>(() =>
    parseFixtureParam(window.location.search),
  );
  const [authState, setAuthState] = useState<AuthState>(() =>
    parseFixtureParam(window.location.search) ? "authenticated" : "checking",
  );

  const checkAuth = useCallback(async () => {
    setAuthState("checking");
    try {
      const res = await fetch("/api/v1/auth/me", { credentials: "same-origin" });
      if (res.ok) {
        setAuthState("authenticated");
      } else if (res.status === 401) {
        setAuthState("unauthenticated");
      } else {
        setAuthState("error");
      }
    } catch {
      setAuthState("error");
    }
  }, []);

  useEffect(() => {
    if (fixture) {
      setAuthState("authenticated");
      return;
    }
    void checkAuth();
  }, [fixture, checkAuth]);

  const navigate = useCallback((nextRoute: Route, nextFixture?: FixtureName | null) => {
    const url = new URL(window.location.href);
    url.pathname = nextRoute === "pending" ? "/pending" : "/";
    if (nextFixture !== undefined) {
      if (nextFixture === null) {
        url.searchParams.delete("fixture");
      } else {
        url.searchParams.set("fixture", nextFixture);
      }
      setFixture(nextFixture);
    }
    window.history.pushState(null, "", url.toString());
    setRoute(nextRoute);
  }, []);

  const selectFixture = useCallback(
    (next: FixtureName) => {
      const nextRoute: Route = next === "pending" ? "pending" : "wall";
      navigate(nextRoute, next);
    },
    [navigate],
  );

  useEffect(() => {
    const onPopState = () => {
      setRoute(parseRoute(window.location.pathname));
      setFixture(parseFixtureParam(window.location.search));
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, []);

  useEffect(() => {
    if (!fixture) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const target = e.target as HTMLElement | null;
      if (target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA")) return;
      const match = DEMO_FIXTURES.find((f) => f.keyNum === e.key);
      if (match) selectFixture(match.id);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [fixture, selectFixture]);

  const handleUnauthorized = useCallback(() => {
    if (!fixture) {
      setAuthState("unauthenticated");
    }
  }, [fixture]);

  const showingLogin = fixture === "login" || (!fixture && authState === "unauthenticated");
  const showingPending =
    !showingLogin &&
    (fixture === "pending" || (!fixture && authState === "authenticated" && route === "pending"));
  const showingWall =
    !showingLogin &&
    !showingPending &&
    (isWallFixture(fixture) || (!fixture && authState === "authenticated" && route === "wall"));

  const wallFixture = isWallFixture(fixture) ? fixture : null;
  const stream = useWallStream(wallFixture, {
    enabled: showingWall,
    onUnauthorized: handleUnauthorized,
  });

  const machineById = useMemo<Record<string, Machine>>(() => {
    if (!stream.snapshot) return {};
    return Object.fromEntries(stream.snapshot.machines.map((m) => [m.machineId, m]));
  }, [stream.snapshot]);

  useTabStatus(stream.snapshot, stream.status, machineById, showingWall);
  const chime = useNeedsYouChime(stream.snapshot, showingWall && stream.status === "live");

  if (!fixture && authState === "checking") {
    return (
      <div className="auth-shell">
        <div className="auth-checking">
          <BeaconIcon />
          <span>Checking session…</span>
        </div>
      </div>
    );
  }

  if (!fixture && authState === "error") {
    return (
      <div className="auth-shell">
        <div className="auth-panel">
          <div className="auth-brand">
            <BeaconIcon />
            <b>AOC</b>
            <span>Agent Operations Center</span>
          </div>
          <div className="auth-card">
            <h1>Server unreachable</h1>
            <p className="auth-sub">Could not verify your session with the AOC server.</p>
            <button type="button" className="auth-submit" onClick={() => void checkAuth()}>
              Retry
            </button>
          </div>
        </div>
      </div>
    );
  }

  if (showingLogin) {
    return (
      <LoginPage
        fixtureMode={fixture === "login"}
        onSuccess={() => {
          if (fixture === "login") {
            navigate("wall", "attention");
          } else {
            setAuthState("authenticated");
          }
        }}
      />
    );
  }

  if (showingPending) {
    return (
      <PendingPage
        fixtureMode={fixture === "pending"}
        onBackToWall={() => {
          if (fixture === "pending") {
            navigate("wall", "attention");
          } else {
            navigate("wall");
          }
        }}
        onUnauthorized={handleUnauthorized}
      />
    );
  }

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
      chime={chime}
      onOpenPending={() => {
        if (fixture) {
          navigate("pending", "pending");
        } else {
          navigate("pending");
        }
      }}
      activeFixture={fixture}
      onSelectFixture={fixture ? selectFixture : undefined}
      onPatchMachine={stream.patchMachine}
      onUnauthorized={handleUnauthorized}
    />
  );
}
