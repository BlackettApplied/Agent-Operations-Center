import type { Os, Provider } from "@aoc/protocol";
import { Fragment, type ReactNode } from "react";

export const PROVIDER_LABEL: Record<Provider, string> = {
  claude_code: "Claude Code",
  codex: "Codex",
};

export const OS_LABEL: Record<Os, string> = {
  windows: "Windows",
  macos: "macOS",
  linux: "Linux",
};

const pad2 = (n: number): string => String(n).padStart(2, "0");

export function fmtAge(seconds: number): string {
  const s = Math.max(1, Math.floor(seconds));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  return `${Math.floor(m / 60)}h ${pad2(m % 60)}m`;
}

export function fmtPrecise(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${pad2(s % 60)}s`;
  return `${Math.floor(m / 60)}h ${pad2(m % 60)}m`;
}

export function fmtClock(epochMs: number): string {
  const d = new Date(epochMs);
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

export function isValidRustdeskId(id: string | null | undefined): id is string {
  return typeof id === "string" && /^\d{6,15}$/.test(id);
}

export function fmtRustdeskId(id: string): string {
  return id.replace(/(\d{3})(?=\d)/g, "$1 ");
}

export function formatMetaLine(provider: Provider, branch: string | null): string {
  const label = PROVIDER_LABEL[provider] ?? provider;
  return branch ? `${label} · ${branch}` : label;
}

/**
 * Safely renders plain text with inline `backticks` wrapped in <code>.
 * Uses only React text nodes and elements — never dangerouslySetInnerHTML.
 */
export function renderInlineCode(text: string): ReactNode {
  const parts = text.split(/(`[^`]+`)/g);
  if (parts.length === 1) return text;
  return parts.map((part, i) => {
    if (part.length >= 2 && part.startsWith("`") && part.endsWith("`")) {
      return <code key={i}>{part.slice(1, -1)}</code>;
    }
    return <Fragment key={i}>{part}</Fragment>;
  });
}
