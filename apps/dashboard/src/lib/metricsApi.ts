import type {
  AccountsUsageResponse,
  FleetMetrics,
  MachineMetricsHistory,
  MetricsRange,
  QuotaHistory,
} from "@aoc/protocol";
import { useEffect, useRef, useState } from "react";
import {
  createAccountsUsageFixture,
  createFleetMetricsFixture,
  createMachineHistoryFixture,
  createQuotaHistoryFixture,
} from "../fixtures/metricsFixtures";

/** History is refetched at most this often while a view is open. */
const REFRESH_MS = 60_000;
/** Account value is a weekly figure and moves slowly: five minutes is current enough. */
const USAGE_REFRESH_MS = 5 * 60_000;

export const METRICS_RANGES: readonly MetricsRange[] = ["24h", "7d", "30d"];

export function parseMetricsRange(raw: string | null): MetricsRange | null {
  return raw === "24h" || raw === "7d" || raw === "30d" ? raw : null;
}

class UnauthorizedError extends Error {}

function viewerTimeZone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
}

function getJson<T>(path: string, range: MetricsRange, signal: AbortSignal): Promise<T> {
  return fetchJson<T>(path, new URLSearchParams({ range, tz: viewerTimeZone() }), signal);
}

async function fetchJson<T>(path: string, query: URLSearchParams, signal: AbortSignal): Promise<T> {
  const res = await fetch(`${path}?${query.toString()}`, { credentials: "same-origin", signal });
  if (res.status === 401) throw new UnauthorizedError();
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return (await res.json()) as T;
}

/** Fixture answers arrive a beat later, like the real ones, so loading states get exercised. */
function fromFixture<T>(build: () => T): Promise<T> {
  return new Promise((resolve, reject) => {
    window.setTimeout(() => {
      // `?metricsFail` previews the "history unavailable" state.
      if (new URLSearchParams(window.location.search).has("metricsFail")) {
        reject(new Error("fixture failure"));
      } else {
        resolve(build());
      }
    }, 160);
  });
}

interface CacheEntry {
  at: number;
  data: unknown;
}
const cache = new Map<string, CacheEntry>();

export interface MetricsQuery<T> {
  /** Latest answer for this subject. While `stale`, it is the previous range's answer. */
  data: T | null;
  stale: boolean;
  loading: boolean;
  error: boolean;
  retry: () => void;
}

interface QueryState<T> {
  data: T | null;
  dataKey: string | null;
  subject: string;
  loading: boolean;
  error: boolean;
}

/**
 * One metrics request kept current: cached for a minute, refetched each minute while mounted
 * and visible (or every `refreshMs`). A new range keeps the old answer on screen (flagged stale)
 * until the new one lands; a new subject (another machine) drops it. `range` is whatever varies
 * the answer for a subject: a time range, or a count of weeks.
 */
function useMetricsQuery<T>(
  subject: string,
  range: string,
  load: (signal: AbortSignal) => Promise<T>,
  onUnauthorized: () => void,
  refreshMs = REFRESH_MS,
): MetricsQuery<T> {
  const key = `${subject}|${range}`;
  const loadRef = useRef(load);
  loadRef.current = load;
  const onUnauthorizedRef = useRef(onUnauthorized);
  onUnauthorizedRef.current = onUnauthorized;

  const [state, setState] = useState<QueryState<T>>(() => {
    const hit = cache.get(key);
    return {
      data: hit ? (hit.data as T) : null,
      dataKey: hit ? key : null,
      subject,
      loading: !hit,
      error: false,
    };
  });
  const [retryCount, setRetryCount] = useState(0);
  const handledRetry = useRef(0);

  useEffect(() => {
    let cancelled = false;
    const ctrl = new AbortController();

    const run = (force: boolean) => {
      const hit = cache.get(key);
      if (!force && hit && Date.now() - hit.at < refreshMs) {
        setState({ data: hit.data as T, dataKey: key, subject, loading: false, error: false });
        return;
      }
      setState((prev) => {
        const keep = prev.subject === subject;
        return {
          data: keep ? prev.data : null,
          dataKey: keep ? prev.dataKey : null,
          subject,
          loading: true,
          error: keep ? prev.error : false,
        };
      });
      loadRef
        .current(ctrl.signal)
        .then((data) => {
          cache.set(key, { at: Date.now(), data });
          if (!cancelled) setState({ data, dataKey: key, subject, loading: false, error: false });
        })
        .catch((err: unknown) => {
          if (cancelled) return;
          if (err instanceof UnauthorizedError) onUnauthorizedRef.current();
          setState((prev) => ({ ...prev, loading: false, error: true }));
        });
    };

    run(retryCount !== handledRetry.current);
    handledRetry.current = retryCount;
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") run(true);
    }, refreshMs);

    return () => {
      cancelled = true;
      ctrl.abort();
      window.clearInterval(timer);
    };
    // retryCount re-runs the effect; `load` is read through a ref.
  }, [key, subject, retryCount, refreshMs]);

  const current = state.subject === subject;
  const data = current ? state.data : null;
  return {
    data,
    stale: data !== null && state.dataKey !== key,
    loading: current ? state.loading : true,
    error: current ? state.error : false,
    retry: () => setRetryCount((n) => n + 1),
  };
}

export interface MetricsQueryOptions {
  fixtureMode: boolean;
  onUnauthorized: () => void;
}

export function useMachineHistory(
  machineId: string,
  range: MetricsRange,
  { fixtureMode, onUnauthorized }: MetricsQueryOptions,
): MetricsQuery<MachineMetricsHistory> {
  return useMetricsQuery(
    `${fixtureMode ? "fixture:" : ""}machine:${machineId}`,
    range,
    (signal) =>
      fixtureMode
        ? fromFixture(() => createMachineHistoryFixture(machineId, range))
        : getJson<MachineMetricsHistory>(
            `/api/v1/metrics/machines/${encodeURIComponent(machineId)}`,
            range,
            signal,
          ),
    onUnauthorized,
  );
}

export function useFleetMetrics(
  range: MetricsRange,
  { fixtureMode, onUnauthorized }: MetricsQueryOptions,
): MetricsQuery<FleetMetrics> {
  return useMetricsQuery(
    fixtureMode ? "fixture:fleet" : "fleet",
    range,
    (signal) =>
      fixtureMode
        ? fromFixture(() => createFleetMetricsFixture(range))
        : getJson<FleetMetrics>("/api/v1/metrics/fleet", range, signal),
    onUnauthorized,
  );
}

export function useQuotaHistory(
  range: MetricsRange,
  { fixtureMode, onUnauthorized }: MetricsQueryOptions,
): MetricsQuery<QuotaHistory> {
  return useMetricsQuery(
    fixtureMode ? "fixture:quotas" : "quotas",
    range,
    (signal) =>
      fixtureMode
        ? fromFixture(() => createQuotaHistoryFixture(range))
        : getJson<QuotaHistory>("/api/v1/metrics/quotas", range, signal),
    onUnauthorized,
  );
}

/** Tokens and API-equivalent dollars per account, by quota week, for the last `weeks` weeks. */
export function useAccountsUsage(
  weeks: number,
  { fixtureMode, onUnauthorized }: MetricsQueryOptions,
): MetricsQuery<AccountsUsageResponse> {
  return useMetricsQuery(
    fixtureMode ? "fixture:usage" : "usage",
    `${weeks}w`,
    (signal) =>
      fixtureMode
        ? fromFixture(() => createAccountsUsageFixture(weeks))
        : fetchJson<AccountsUsageResponse>(
            "/api/v1/usage/accounts",
            new URLSearchParams({ weeks: String(weeks) }),
            signal,
          ),
    onUnauthorized,
    USAGE_REFRESH_MS,
  );
}
