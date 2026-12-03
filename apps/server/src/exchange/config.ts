/**
 * Optional Backplane Exchange connection (M6.5). Off unless BOTH are set:
 *
 *   AOC_EXCHANGE_URL                  Backplane server base URL, e.g. http://100.64.0.10:8080
 *   AOC_EXCHANGE_CONSULT_TOKEN_FILE   file holding the `purpose = 'consult'` device token
 *
 * Optional: AOC_EXCHANGE_POLL_MS (default 5000, clamped 1000..60000).
 *
 * Off means off: no poller, no `consultations`/`exchange` keys on the wall, and the answer route
 * answers 404 like any unknown API path. A half-configured server is off and says why once.
 */
import { readFileSync } from "node:fs";

export interface ExchangeConfig {
  /** Origin plus optional path prefix, no trailing slash. */
  baseUrl: string;
  token: string;
  pollMs: number;
}

export type ExchangeConfigResult =
  | { enabled: true; config: ExchangeConfig }
  | { enabled: false; reason: string | null };

const DEFAULT_POLL_MS = 5_000;

export function parseExchangeBaseUrl(raw: string): string | null {
  let url: URL;
  try {
    url = new URL(raw.trim());
  } catch {
    return null;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return null;
  if (url.username || url.password || url.search || url.hash) return null;
  return `${url.origin}${url.pathname.replace(/\/+$/, "")}`;
}

export function readExchangeConfig(env: Record<string, string | undefined> = process.env): ExchangeConfigResult {
  const rawUrl = env.AOC_EXCHANGE_URL?.trim();
  const tokenFile = env.AOC_EXCHANGE_CONSULT_TOKEN_FILE?.trim();
  if (!rawUrl && !tokenFile) return { enabled: false, reason: null };
  if (!rawUrl) return { enabled: false, reason: "AOC_EXCHANGE_CONSULT_TOKEN_FILE is set but AOC_EXCHANGE_URL is not" };
  if (!tokenFile) return { enabled: false, reason: "AOC_EXCHANGE_URL is set but AOC_EXCHANGE_CONSULT_TOKEN_FILE is not" };

  const baseUrl = parseExchangeBaseUrl(rawUrl);
  if (!baseUrl) {
    return { enabled: false, reason: "AOC_EXCHANGE_URL must be a plain http(s) URL without credentials, query or fragment" };
  }
  let token: string;
  try {
    token = readFileSync(tokenFile, "utf8").trim();
  } catch {
    return { enabled: false, reason: "AOC_EXCHANGE_CONSULT_TOKEN_FILE cannot be read" };
  }
  if (!token || /\s/.test(token)) {
    return { enabled: false, reason: "AOC_EXCHANGE_CONSULT_TOKEN_FILE is empty or not a single token" };
  }

  const pollRaw = Number(env.AOC_EXCHANGE_POLL_MS);
  const pollMs = Number.isFinite(pollRaw) && pollRaw > 0
    ? Math.min(60_000, Math.max(1_000, Math.round(pollRaw)))
    : DEFAULT_POLL_MS;

  return { enabled: true, config: { baseUrl, token, pollMs } };
}
