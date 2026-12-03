/**
 * Service bearer token (M6.5): the Backplane server's read-only credential for
 * `GET /api/v1/observations`, and for nothing else.
 *
 *   AOC_SERVICE_TOKEN_FILE   file holding the token (at least 32 characters, no whitespace)
 *   AOC_SERVICE_TOKEN        the token itself (dev convenience; the file wins)
 *
 * Not configured: the route answers 503 and no bearer is accepted anywhere. The token is
 * compared in constant time (SHA-256 of both sides, then timingSafeEqual). It never becomes an
 * owner session, and owner sessions and observer signatures never satisfy this check.
 */
import { createHash, timingSafeEqual } from "node:crypto";
import { readFileSync } from "node:fs";
import type { MiddlewareHandler } from "hono";

export const MIN_SERVICE_TOKEN_LENGTH = 32;

export type ServiceTokenSource = () => string | null;

function digest(s: string): Buffer {
  return createHash("sha256").update(s, "utf8").digest();
}

/** Reads the configured token, or null (with the reason logged once) when absent or unusable. */
export function readServiceTokenFromEnv(env: Record<string, string | undefined> = process.env): string | null {
  let token: string | null = null;
  const file = env.AOC_SERVICE_TOKEN_FILE?.trim();
  if (file) {
    try {
      token = readFileSync(file, "utf8").trim();
    } catch {
      console.warn("[aoc-server] AOC_SERVICE_TOKEN_FILE cannot be read; /api/v1/observations is off");
      return null;
    }
  } else if (env.AOC_SERVICE_TOKEN) {
    token = env.AOC_SERVICE_TOKEN.trim();
  }
  if (!token) return null;
  if (token.length < MIN_SERVICE_TOKEN_LENGTH || /\s/.test(token)) {
    console.warn(
      `[aoc-server] The service token must be at least ${MIN_SERVICE_TOKEN_LENGTH} characters with no whitespace; /api/v1/observations is off`,
    );
    return null;
  }
  return token;
}

/** Constant-time equality of a presented bearer against the configured token. */
export function serviceTokenMatches(presented: string, expected: string): boolean {
  return timingSafeEqual(digest(presented), digest(expected));
}

let cached: { token: string | null } | null = null;

export function envServiceToken(): string | null {
  if (!cached) cached = { token: readServiceTokenFromEnv() };
  return cached.token;
}

/** Tests: forget the cached env read. */
export function resetServiceTokenCacheForTests(): void {
  cached = null;
}

/**
 * Requires `Authorization: Bearer <service token>`. Cookies and observer signature headers are
 * ignored: nothing but the bearer can pass, and the bearer passes nowhere else.
 */
export function requireServiceToken(source: ServiceTokenSource = envServiceToken): MiddlewareHandler {
  return async (c, next) => {
    const expected = source();
    if (!expected) {
      return c.json(
        { error: "NOT_CONFIGURED", message: "The service token is not configured on this server" },
        503,
      );
    }
    const header = c.req.header("authorization") ?? "";
    const m = /^Bearer ([^\s]+)$/i.exec(header.trim());
    if (!m || !serviceTokenMatches(m[1]!, expected)) {
      c.header("WWW-Authenticate", 'Bearer realm="aoc-observations"');
      return c.json({ error: "UNAUTHORIZED", message: "Service token required" }, 401);
    }
    c.header("Cache-Control", "no-store");
    await next();
  };
}
