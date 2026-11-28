import { readFileSync } from "node:fs";
import { and, eq, gt } from "drizzle-orm";
import type { Context, MiddlewareHandler } from "hono";
import { deleteCookie, getCookie, setCookie } from "hono/cookie";
import { db } from "../db";
import { users, webSessions } from "../db/schema";
import { encodeBase64Url, sha256Hex } from "./signature";

export const OWNER_USERNAME = "owner";
export const SESSION_COOKIE_NAME = "aoc_session";
export const SESSION_TTL_MS = Number(
  process.env.AOC_SESSION_TTL_MS ?? 7 * 24 * 60 * 60 * 1000,
);

export interface OwnerUser {
  id: string;
  username: string;
}

export interface ActiveWebSession {
  sessionId: string;
  user: OwnerUser;
  expiresAt: Date;
}

export function isDevNoAuthEnabled(): boolean {
  return process.env.AOC_DEV_NO_AUTH === "1";
}

let ownerConfigured = false;
let ownerReadyPromise: Promise<void> | null = null;

function readOwnerPasswordFromEnv(): string | null {
  const filePath = process.env.AOC_OWNER_PASSWORD_FILE;
  if (filePath) {
    const fromFile = readFileSync(filePath, "utf8").replace(/[\r\n]+$/, "");
    if (fromFile.length > 0) return fromFile;
  }
  const direct = process.env.AOC_OWNER_PASSWORD;
  if (direct && direct.length > 0) return direct;
  return null;
}

/**
 * Hashes `AOC_OWNER_PASSWORD` (or `AOC_OWNER_PASSWORD_FILE`) at startup with `Bun.password.hash`
 * (never logging it) and upserts the single owner row in `users`.
 */
async function bootstrapOwnerPassword(): Promise<void> {
  const rawPassword = readOwnerPasswordFromEnv();
  if (!rawPassword || rawPassword.length === 0) {
    ownerConfigured = false;
    console.warn(
      "[aoc-server] AOC_OWNER_PASSWORD / AOC_OWNER_PASSWORD_FILE is not set; owner login and /api/v1/admin/* will remain locked until configured.",
    );
    return;
  }

  const passwordHash = await Bun.password.hash(rawPassword);
  const now = new Date();

  await db
    .insert(users)
    .values({
      username: OWNER_USERNAME,
      passwordHash,
      updatedAt: now,
    })
    .onConflictDoUpdate({
      target: users.username,
      set: {
        passwordHash,
        updatedAt: now,
      },
    });

  ownerConfigured = true;
  console.log("[aoc-server] Owner password hashed and bootstrapped.");
}

export async function initOwnerBootstrap(): Promise<boolean> {
  if (!ownerReadyPromise) {
    ownerReadyPromise = bootstrapOwnerPassword().catch((err) => {
      console.error("[aoc-server] Failed to bootstrap owner account:", err);
    });
  }
  await ownerReadyPromise;
  return ownerConfigured;
}

export async function waitForOwnerBootstrap(): Promise<boolean> {
  return initOwnerBootstrap();
}

export function shouldUseSecureCookie(c: Context, audience: string): boolean {
  if (audience.startsWith("https://")) return true;
  if (c.req.header("x-forwarded-proto") === "https") return true;
  try {
    return new URL(c.req.url).protocol === "https:";
  } catch {
    return false;
  }
}

export async function authenticateOwnerPassword(
  password: string,
): Promise<OwnerUser | null> {
  const configured = await waitForOwnerBootstrap();
  if (!configured) return null;

  const rows = await db
    .select({
      id: users.id,
      username: users.username,
      passwordHash: users.passwordHash,
    })
    .from(users)
    .where(eq(users.username, OWNER_USERNAME))
    .limit(1);

  const row = rows[0];
  if (!row) return null;

  const ok = await Bun.password.verify(password, row.passwordHash);
  if (!ok) return null;

  return { id: row.id, username: row.username };
}

export async function createWebSession(userId: string): Promise<{
  token: string;
  expiresAt: Date;
}> {
  const rawBytes = new Uint8Array(32);
  crypto.getRandomValues(rawBytes);
  const token = encodeBase64Url(rawBytes);
  const tokenHash = await sha256Hex(token);
  const expiresAt = new Date(Date.now() + SESSION_TTL_MS);

  await db.insert(webSessions).values({
    userId,
    tokenHash,
    expiresAt,
  });

  return { token, expiresAt };
}

export async function resolveWebSessionFromRequest(
  c: Context,
): Promise<ActiveWebSession | null> {
  const token = getCookie(c, SESSION_COOKIE_NAME);
  if (!token) return null;

  const tokenHash = await sha256Hex(token);
  const now = new Date();

  const rows = await db
    .select({
      sessionId: webSessions.id,
      expiresAt: webSessions.expiresAt,
      userId: users.id,
      username: users.username,
    })
    .from(webSessions)
    .innerJoin(users, eq(webSessions.userId, users.id))
    .where(
      and(eq(webSessions.tokenHash, tokenHash), gt(webSessions.expiresAt, now)),
    )
    .limit(1);

  const row = rows[0];
  if (!row) return null;

  return {
    sessionId: row.sessionId,
    user: { id: row.userId, username: row.username },
    expiresAt: row.expiresAt,
  };
}

export async function destroyWebSessionFromRequest(c: Context): Promise<void> {
  const token = getCookie(c, SESSION_COOKIE_NAME);
  if (!token) return;
  const tokenHash = await sha256Hex(token);
  await db.delete(webSessions).where(eq(webSessions.tokenHash, tokenHash));
}

export function setSessionCookie(
  c: Context,
  token: string,
  audience: string,
): void {
  setCookie(c, SESSION_COOKIE_NAME, token, {
    httpOnly: true,
    sameSite: "Strict",
    secure: shouldUseSecureCookie(c, audience),
    path: "/",
    maxAge: Math.floor(SESSION_TTL_MS / 1000),
  });
}

export function clearSessionCookie(c: Context, audience: string): void {
  deleteCookie(c, SESSION_COOKIE_NAME, {
    httpOnly: true,
    sameSite: "Strict",
    secure: shouldUseSecureCookie(c, audience),
    path: "/",
  });
}

/**
 * Protects routes behind an authenticated `web_sessions` cookie.
 * When `allowDevNoAuth` is true AND `AOC_DEV_NO_AUTH=1`, unauthenticated reads
 * are allowed (never use `allowDevNoAuth: true` on `/api/v1/admin/*`).
 */
export function requireOwnerSession(options: {
  allowDevNoAuth: boolean;
}): MiddlewareHandler<{
  Variables: {
    ownerUser?: OwnerUser;
    ownerSessionExpiresAt?: Date;
  };
}> {
  return async (c, next) => {
    const session = await resolveWebSessionFromRequest(c);
    if (session) {
      c.set("ownerUser", session.user);
      c.set("ownerSessionExpiresAt", session.expiresAt);
      await next();
      return;
    }

    if (options.allowDevNoAuth && isDevNoAuthEnabled()) {
      await next();
      return;
    }

    return c.json(
      { error: "UNAUTHORIZED", message: "Owner login required" },
      401,
    );
  };
}
