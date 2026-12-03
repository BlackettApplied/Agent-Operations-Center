/**
 * Exchange consultation cards (M6.5): the dashboard-side rules, kept free of React so
 * `bun test` covers them.
 */
import type { ConsultationCandidate, ConsultationItem, WallSnapshot } from "@aoc/protocol";

/** Matches the server's bound on guidance (`LIMITS.guidance`). */
export const GUIDANCE_MAX = 1_000;

export const answerUrl = (id: string) => `/api/v1/exchange/consultations/${encodeURIComponent(id)}/answer`;

/** Cards to show: not expired by the board clock. */
export function visibleConsultations(snapshot: WallSnapshot | null, boardNow: number): ConsultationItem[] {
  return (snapshot?.consultations ?? []).filter((c) => c.expiresAt > boardNow);
}

/** Cards that count toward Needs you (tab title, favicon, chime): shown and answerable. */
export function liveConsultations(snapshot: WallSnapshot | null, boardNow: number): ConsultationItem[] {
  return visibleConsultations(snapshot, boardNow).filter((c) => !c.stale);
}

/** Exchange is configured on the server and its last poll failed. */
export function exchangeUnreachable(snapshot: WallSnapshot | null): boolean {
  const ex = snapshot?.exchange;
  return Boolean(ex && !ex.reachable && ex.unreachableSince !== null);
}

/** Chime/notification identity: a re-ask or a new revision is new. */
export const consultationKey = (c: Pick<ConsultationItem, "id" | "revision">) => `c:${c.id}:${c.revision}`;

/** "14:32 left", "1h 05m left", "expired". */
export function fmtCountdown(ms: number): string {
  if (ms <= 0) return "expired";
  const total = Math.ceil(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m left`;
  return `${m}:${String(s).padStart(2, "0")} left`;
}

/** One line of what the router saw about a candidate: checkout state, then load. */
export function candidateSummary(c: ConsultationCandidate): string {
  const parts: string[] = [];
  if (c.freshness === "current") parts.push("current revision");
  else if (c.freshness === "behind") parts.push(c.behindBy ? `${c.behindBy} commits behind` : "older revision");
  else if (c.freshness) parts.push(c.freshness);
  if (c.cpuPct !== null) parts.push(`CPU ${c.cpuPct}%`);
  if (c.sessionCount !== null) parts.push(`${c.sessionCount} active session${c.sessionCount === 1 ? "" : "s"}`);
  if (c.activity && c.activity !== "unknown") parts.push(c.activity);
  if (parts.length === 0) parts.push("no observation");
  return parts.join(" · ");
}

export type AnswerResult =
  | { kind: "answered" }
  /** Already answered differently, or the card changed: shown, then the card refreshes. */
  | { kind: "conflict"; message: string }
  /** Expired, cancelled or superseded: the card goes away. */
  | { kind: "gone"; message: string }
  | { kind: "unauthorized" }
  /** Not delivered (Exchange unreachable, invalid, server error): the card stays open. */
  | { kind: "error"; message: string };

export function classifyAnswerResponse(status: number, body: unknown): AnswerResult {
  const message =
    body && typeof body === "object" && typeof (body as { message?: unknown }).message === "string"
      ? ((body as { message: string }).message as string)
      : `HTTP ${status}`;
  if (status === 200) return { kind: "answered" };
  if (status === 401) return { kind: "unauthorized" };
  if (status === 409) return { kind: "conflict", message: `Not accepted: ${message}. Refreshed from Exchange.` };
  if (status === 410 || status === 404) return { kind: "gone", message };
  if (status === 503) return { kind: "error", message: "Exchange is unreachable; try again when it is back." };
  return { kind: "error", message: `Couldn't send: ${message}` };
}
