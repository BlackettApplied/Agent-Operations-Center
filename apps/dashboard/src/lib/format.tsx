import type { HostApp, Machine, Os, Provider, QuotaProvider } from "@aoc/protocol";
import { Fragment, type ReactNode } from "react";

/** Keyed by quota provider, which covers every session provider too. */
export const PROVIDER_LABEL: Record<QuotaProvider, string> = {
  claude_code: "Claude Code",
  codex: "Codex",
  grok: "Grok",
  antigravity: "Antigravity",
};

/** Antigravity's weekly quota pools, by key; another key is shown as it is. */
const QUOTA_POOL_LABEL: Record<string, string> = {
  gemini: "Gemini",
  "3p": "Claude + GPT",
};

export function quotaPoolLabel(pool: string): string {
  return QUOTA_POOL_LABEL[pool] ?? pool;
}

/** Order of an account's pools: the known ones first, as Antigravity lists them. */
export function quotaPoolRank(pool: string | null): number {
  if (pool == null) return 0;
  const known = Object.keys(QUOTA_POOL_LABEL).indexOf(pool);
  return known >= 0 ? 1 + known : 1 + Object.keys(QUOTA_POOL_LABEL).length;
}

/** "Claude Code", or "Antigravity · Gemini" for one of an account's pools. */
export function quotaProviderLabel(provider: QuotaProvider, pool: string | null): string {
  const name = PROVIDER_LABEL[provider] ?? provider;
  if (provider === "grok" && pool === "month") return `${name} · Monthly`;
  return pool == null ? name : `${name} · ${quotaPoolLabel(pool)}`;
}

export const PROVIDER_SHORT_LABEL: Record<QuotaProvider, string> = {
  claude_code: "Claude",
  codex: "Codex",
  grok: "Grok",
  antigravity: "Anti-G",
};

export const OS_LABEL: Record<Os, string> = {
  windows: "Windows",
  macos: "macOS",
  linux: "Linux",
};

export function machineConnectivityLabel(machine: Machine): Machine["connectivity"] | "asleep" {
  return machine.offlineSilenced && machine.connectivity !== "online" ? "asleep" : machine.connectivity;
}

export const HOST_APP_LABEL: Record<Exclude<HostApp, "unknown">, string> = {
  cli: "CLI",
  vscode: "VS Code",
  desktop: "App",
};

export function formatHostApp(hostApp: HostApp | null | undefined): string | null {
  if (!hostApp || hostApp === "unknown") return null;
  return HOST_APP_LABEL[hostApp] ?? null;
}

const pad2 = (n: number): string => String(n).padStart(2, "0");

export function fmtAge(seconds: number): string {
  const s = Math.max(1, Math.floor(seconds));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  return `${Math.floor(m / 60)}h ${pad2(m % 60)}m`;
}

export function fmtFinishedAgo(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const m = Math.floor(s / 60);
  if (m < 1) return "finished <1 min ago";
  if (m < 60) return `finished ${m} min ago`;
  return `finished ${Math.floor(m / 60)}h ${pad2(m % 60)}m ago`;
}

export function fmtMemoryMb(mb: number): string {
  if (mb >= 1024) {
    const gb = mb / 1024;
    return `${gb >= 100 ? Math.round(gb) : gb.toFixed(1)} GB`;
  }
  return `${Math.round(mb)} MB`;
}

export function fmtMemoryCompactPair(usedMb: number, totalMb: number): string {
  if (totalMb >= 1024) {
    const usedGb = usedMb / 1024;
    const totalGb = totalMb / 1024;
    const u = usedGb >= 10 ? Math.round(usedGb) : usedGb.toFixed(1);
    const t = Math.round(totalGb);
    return `${u}/${t}G`;
  }
  return `${Math.round(usedMb)}/${Math.round(totalMb)}M`;
}

export function fmtDiskMb(mb: number): string {
  if (mb >= 1024 * 1024) {
    return `${(mb / (1024 * 1024)).toFixed(1)} TB`;
  }
  if (mb >= 1024) {
    return `${Math.round(mb / 1024)} GB`;
  }
  return `${Math.round(mb)} MB`;
}

export function fmtDiskCompactMb(mb: number): string {
  if (mb >= 1024 * 1024) {
    return `${(mb / (1024 * 1024)).toFixed(1)}T`;
  }
  if (mb >= 1024) {
    return `${Math.round(mb / 1024)}G`;
  }
  return `${Math.round(mb)}M`;
}

export function fmtPrecise(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${pad2(s % 60)}s`;
  return `${Math.floor(m / 60)}h ${pad2(m % 60)}m`;
}

/** 1,215 -> "1.2k", 7_206_000_000 -> "7.2B": one decimal under ten of a unit, none above. */
function compactNumber(v: number): string {
  if (v < 1000) return String(Math.round(v));
  const units: [number, string][] = [
    [1e3, "k"],
    [1e6, "M"],
    [1e9, "B"],
    [1e12, "T"],
  ];
  for (let i = 0; i < units.length; i++) {
    const n = v / units[i][0];
    const text = n < 9.95 ? n.toFixed(1).replace(/\.0$/, "") : String(Math.round(n));
    // 999.6k rounds to "1000k": hand it to the next unit up.
    if (Number(text) < 1000 || i === units.length - 1) return `${text}${units[i][1]}`;
  }
  return String(Math.round(v));
}

/** Dollars in full: "$1,215", "$58", "$4.20". Cents only under $10; compact from $100,000. */
export function fmtUsd(v: number): string {
  if (!(v > 0)) return "$0";
  if (v < 0.01) return "<$0.01";
  if (v < 10) return `$${v.toFixed(2)}`;
  if (v < 100_000) return `$${Math.round(v).toLocaleString("en-US")}`;
  return `$${compactNumber(v)}`;
}

/** Dollars at a glance: "$1.2k", "$58", "$1.5M". */
export function fmtUsdCompact(v: number): string {
  return v < 1000 ? fmtUsd(v) : `$${compactNumber(v)}`;
}

/** A token count: "7.2B", "517M", "1.8M", "850k". */
export function fmtTokens(v: number): string {
  return compactNumber(Math.max(0, v));
}

export function fmtClock(epochMs: number): string {
  const d = new Date(epochMs);
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

export function isValidRustdeskId(id: string | null | undefined): id is string {
  return typeof id === "string" && /^\d{1,32}$/.test(id);
}

export function normalizeRustdeskInput(raw: string): string {
  return raw.replace(/\s+/g, "");
}

export function fmtRustdeskId(id: string): string {
  return id.replace(/(\d{3})(?=\d)/g, "$1 ");
}

export function ProviderName({ provider }: { provider: Provider }) {
  const label = PROVIDER_LABEL[provider] ?? provider;
  if (provider !== "grok") return label;
  return <span data-provider={provider} title="Grok threads cannot receive AOC messages yet">{label}</span>;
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
