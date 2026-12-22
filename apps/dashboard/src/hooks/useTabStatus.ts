import type { Machine, WallSnapshot } from "@aoc/protocol";
import { useEffect } from "react";

function setFavicon(color: string, count: number): void {
  const link = document.getElementById("favicon") as HTMLLinkElement | null;
  if (!link) return;
  const label = count > 99 ? "99" : String(count);
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">` +
    `<rect width="32" height="32" rx="7" fill="#0b0e12"/>` +
    `<circle cx="16" cy="16" r="${count ? 11 : 5}" fill="${color}"/>` +
    (count
      ? `<text x="16" y="22" font-family="Arial" font-weight="700" font-size="${count > 9 ? 14 : 17}" text-anchor="middle" fill="#111">${label}</text>`
      : "") +
    `</svg>`;
  link.href = `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

/**
 * Everything that is Needs you right now, as the Needs you tier counts it: session attention,
 * live machine attention, and answerable Exchange consultations (M6.5). Each adds; none hides
 * another.
 */
export function tabNeedsYouCount(snapshot: WallSnapshot): number {
  const liveMachineAttn = (snapshot.machineAttention ?? []).filter((item) => item.freshness === "live").length;
  const liveConsults = (snapshot.consultations ?? []).filter(
    (c) => !c.stale && c.expiresAt > snapshot.serverTime,
  ).length;
  return snapshot.header.needsYouCount + liveMachineAttn + liveConsults;
}

export function useTabStatus(
  snapshot: WallSnapshot | null,
  streamStatus: "connecting" | "live" | "reconnecting",
  machineById: Record<string, Machine>,
  enabled = true,
): void {
  useEffect(() => {
    if (!enabled) return;

    if (streamStatus === "reconnecting") {
      document.title = "STALE · stream dropped · AOC";
      setFavicon("#ff7566", 0);
      return;
    }

    if (!snapshot) {
      document.title = "Connecting · AOC";
      setFavicon("#727d89", 0);
      return;
    }

    const h = snapshot.header;
    const needsYou = tabNeedsYouCount(snapshot);

    if (needsYou > 0) {
      document.title =
        h.yourMoveCount > 0
          ? `(${needsYou}) Needs you · ${h.yourMoveCount} your move · AOC`
          : `(${needsYou}) Needs you · AOC`;
      setFavicon("#ffb62e", needsYou);
    } else if (snapshot.quotaAlerts?.length) {
      document.title = "Account quota low · AOC";
      setFavicon("#ff7566", snapshot.quotaAlerts.length);
    } else if (h.yourMoveCount > 0) {
      document.title = `(${h.yourMoveCount}) Your move · AOC`;
      setFavicon("#8cc8ff", h.yourMoveCount);
    } else if (h.machinesMissing > 0) {
      const firstId = h.missingMachineIds[0];
      const missingMachine = firstId ? machineById[firstId] : undefined;
      const name = missingMachine?.name ?? firstId ?? "Machine";
      const verb = missingMachine?.connectivity === "stale" ? "stale" : "unreachable";
      document.title = `${name} ${verb} · AOC`;
      setFavicon("#ff7566", 0);
    } else {
      document.title = "All quiet · AOC";
      setFavicon("#727d89", 0);
    }
  }, [snapshot, streamStatus, machineById, enabled]);
}

export function setStaticTabStatus(title: string, color = "#727d89", count = 0): void {
  document.title = title;
  setFavicon(color, count);
}
