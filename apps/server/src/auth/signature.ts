/**
 * Observer request signature canonicalization and verification (plan §2).
 *
 * Canonical string (7 lines, LF-separated, no trailing newline):
 *   v1\n{METHOD}\n{PATH}\n{AUDIENCE}\n{TS}\n{NONCE}\n{hex(SHA256(body))}
 *
 * Telemetry headers:
 *   X-AOC-Reg, X-AOC-Ts, X-AOC-Nonce, X-AOC-Sig
 *
 * Enrollment headers:
 *   X-AOC-Install, X-AOC-Pubkey, X-AOC-Ts, X-AOC-Nonce, X-AOC-Sig
 */

import type { ObserverRole } from "@aoc/protocol";
import type { MiddlewareHandler } from "hono";

export const SIGNATURE_VERSION = "v1";
export const HEADER_REG = "X-AOC-Reg";
export const HEADER_INSTALL = "X-AOC-Install";
export const HEADER_PUBKEY = "X-AOC-Pubkey";
export const HEADER_TS = "X-AOC-Ts";
export const HEADER_NONCE = "X-AOC-Nonce";
export const HEADER_SIG = "X-AOC-Sig";

export const FRESHNESS_WINDOW_SECS = 120;
export const NONCE_BYTES = 16;
export const PUBKEY_BYTES = 32;
export const SIG_BYTES = 64;

export type VerifyErrorCode =
  | "MISSING_HEADER"
  | "INVALID_TS"
  | "EXPIRED_TS"
  | "INVALID_NONCE"
  | "REPLAYED_NONCE"
  | "INVALID_PUBKEY"
  | "INVALID_SIG"
  | "SIGNATURE_MISMATCH"
  | "PUBKEY_NOT_FOUND";

export type ObserverIdentity =
  | { mode: "telemetry"; regId: string; pubkey: string }
  | { mode: "enrollment"; installId: string; pubkey: string };

export type VerifyResult =
  | { ok: true; identity: ObserverIdentity }
  | { ok: false; code: VerifyErrorCode; reason: string };

export interface CanonicalParams {
  method: string;
  path: string;
  audience: string;
  ts: number | string;
  nonce: string;
  body: Uint8Array | string;
}

export interface VerifyRequestOptions {
  mode: "telemetry" | "enrollment";
  method: string;
  path: string;
  audience: string;
  headers: Headers | Record<string, string | undefined>;
  body: Uint8Array | string;
  /** Base64url raw 32-byte Ed25519 pubkey. Required for telemetry; optional override for enrollment. */
  pubkey?: string;
  /** Override current Unix timestamp in seconds (for deterministic verification). */
  nowSec?: number;
  /** Maximum clock skew / age in seconds (default 120). */
  freshnessWindowSec?: number;
  /** Optional in-memory nonce replay cache. */
  nonceCache?: NonceCache;
}

const textEncoder = new TextEncoder();
const BASE64URL_RE = /^[A-Za-z0-9_-]+$/;
const INT_RE = /^-?\d+$/;

function toBytes(input: Uint8Array | string): Uint8Array<ArrayBuffer> {
  if (typeof input === "string") {
    return textEncoder.encode(input);
  }
  const copy = new Uint8Array(new ArrayBuffer(input.byteLength));
  copy.set(input);
  return copy;
}

export async function sha256Hex(body: Uint8Array | string): Promise<string> {
  const bytes = toBytes(body);
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  const view = new Uint8Array(digest);
  let hex = "";
  for (let i = 0; i < view.length; i++) {
    hex += view[i]!.toString(16).padStart(2, "0");
  }
  return hex;
}

/**
 * Human-verifiable key fingerprint of a raw 32-byte Ed25519 public key:
 * SHA-256 of the raw pubkey bytes, first 16 bytes lowercase hex grouped in 4s (`xxxx:xxxx:...`).
 * Matches `aoc_protocol::signing::key_fingerprint`.
 */
export async function computeKeyFingerprint(
  rawPubkeyBytes: Uint8Array,
): Promise<string> {
  const fullHex = await sha256Hex(rawPubkeyBytes);
  const first16Hex = fullHex.slice(0, 32);
  const groups: string[] = [];
  for (let i = 0; i < 32; i += 4) {
    groups.push(first16Hex.slice(i, i + 4));
  }
  return groups.join(":");
}

export async function canonicalString(params: CanonicalParams): Promise<string> {
  const methodUpper = params.method.toUpperCase();
  const bodyHash = await sha256Hex(params.body);
  return `${SIGNATURE_VERSION}\n${methodUpper}\n${params.path}\n${params.audience}\n${params.ts}\n${params.nonce}\n${bodyHash}`;
}

export function decodeBase64Url(encoded: string): Uint8Array<ArrayBuffer> | null {
  if (!encoded || !BASE64URL_RE.test(encoded)) {
    return null;
  }
  const mod = encoded.length % 4;
  if (mod === 1) {
    return null;
  }
  const padded =
    encoded.replace(/-/g, "+").replace(/_/g, "/") +
    (mod === 0 ? "" : "=".repeat(4 - mod));
  const buf = Buffer.from(padded, "base64");
  const out = new Uint8Array(new ArrayBuffer(buf.byteLength));
  out.set(buf);
  return out;
}

export function encodeBase64Url(bytes: Uint8Array): string {
  return Buffer.from(bytes)
    .toString("base64")
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
}

function getHeader(
  headers: Headers | Record<string, string | undefined>,
  name: string,
): string | undefined {
  if (headers instanceof Headers) {
    return headers.get(name) ?? undefined;
  }
  const lower = name.toLowerCase();
  for (const [k, v] of Object.entries(headers)) {
    if (k.toLowerCase() === lower) {
      return v;
    }
  }
  return undefined;
}

/**
 * In-memory TTL nonce set for single-instance replay protection (plan §2).
 * Defaults to a TTL wider than 2x the freshness window so a nonce cannot be
 * replayed while its timestamp remains valid.
 */
export class NonceCache {
  private readonly entries = new Map<string, number>();
  private readonly ttlSecs: number;

  constructor(ttlSecs: number = FRESHNESS_WINDOW_SECS * 2 + 30) {
    this.ttlSecs = ttlSecs;
  }

  private key(scope: string, nonce: string): string {
    return `${scope}\0${nonce}`;
  }

  prune(nowSec: number = Math.floor(Date.now() / 1000)): void {
    for (const [k, expiresAt] of this.entries) {
      if (expiresAt <= nowSec) {
        this.entries.delete(k);
      }
    }
  }

  has(
    scope: string,
    nonce: string,
    nowSec: number = Math.floor(Date.now() / 1000),
  ): boolean {
    const k = this.key(scope, nonce);
    const expiresAt = this.entries.get(k);
    if (expiresAt === undefined) {
      return false;
    }
    if (expiresAt <= nowSec) {
      this.entries.delete(k);
      return false;
    }
    return true;
  }

  /**
   * Returns true if the nonce was not seen (and records it), or false if replayed.
   */
  checkAndRecord(
    scope: string,
    nonce: string,
    nowSec: number = Math.floor(Date.now() / 1000),
  ): boolean {
    if (this.entries.size > 4096) {
      this.prune(nowSec);
    }
    if (this.has(scope, nonce, nowSec)) {
      return false;
    }
    this.entries.set(this.key(scope, nonce), nowSec + this.ttlSecs);
    return true;
  }

  clear(): void {
    this.entries.clear();
  }
}

export async function verifySignedRequest(
  options: VerifyRequestOptions,
): Promise<VerifyResult> {
  const {
    mode,
    method,
    path,
    audience,
    headers,
    body,
    nowSec = Math.floor(Date.now() / 1000),
    freshnessWindowSec = FRESHNESS_WINDOW_SECS,
    nonceCache,
  } = options;

  const tsRaw = getHeader(headers, HEADER_TS);
  const nonce = getHeader(headers, HEADER_NONCE);
  const sigRaw = getHeader(headers, HEADER_SIG);

  if (!tsRaw || !nonce || !sigRaw) {
    return {
      ok: false,
      code: "MISSING_HEADER",
      reason: `Missing required header(s): ${HEADER_TS}, ${HEADER_NONCE}, ${HEADER_SIG}`,
    };
  }

  let identity: ObserverIdentity;
  let pubkeyEncoded: string;
  let nonceScope: string;

  if (mode === "telemetry") {
    const regId = getHeader(headers, HEADER_REG);
    if (!regId) {
      return {
        ok: false,
        code: "MISSING_HEADER",
        reason: `Missing required header: ${HEADER_REG}`,
      };
    }
    if (!options.pubkey) {
      return {
        ok: false,
        code: "PUBKEY_NOT_FOUND",
        reason: `No registered public key for registration ${regId}`,
      };
    }
    pubkeyEncoded = options.pubkey;
    nonceScope = `telemetry:${regId}`;
    identity = { mode: "telemetry", regId, pubkey: pubkeyEncoded };
  } else {
    const installId = getHeader(headers, HEADER_INSTALL);
    const headerPubkey = getHeader(headers, HEADER_PUBKEY);
    if (!installId || !headerPubkey) {
      return {
        ok: false,
        code: "MISSING_HEADER",
        reason: `Missing required header(s): ${HEADER_INSTALL}, ${HEADER_PUBKEY}`,
      };
    }
    pubkeyEncoded = options.pubkey ?? headerPubkey;
    nonceScope = `enrollment:${installId}`;
    identity = { mode: "enrollment", installId, pubkey: pubkeyEncoded };
  }

  if (!INT_RE.test(tsRaw)) {
    return {
      ok: false,
      code: "INVALID_TS",
      reason: `${HEADER_TS} must be an integer Unix timestamp in seconds`,
    };
  }
  const ts = Number(tsRaw);
  if (!Number.isSafeInteger(ts)) {
    return {
      ok: false,
      code: "INVALID_TS",
      reason: `${HEADER_TS} is out of safe integer range`,
    };
  }
  if (Math.abs(nowSec - ts) > freshnessWindowSec) {
    return {
      ok: false,
      code: "EXPIRED_TS",
      reason: `Timestamp ${ts} outside ±${freshnessWindowSec}s window (now=${nowSec})`,
    };
  }

  const nonceBytes = decodeBase64Url(nonce);
  if (!nonceBytes || nonceBytes.byteLength !== NONCE_BYTES) {
    return {
      ok: false,
      code: "INVALID_NONCE",
      reason: `${HEADER_NONCE} must be ${NONCE_BYTES} random bytes encoded as base64url`,
    };
  }

  if (nonceCache?.has(nonceScope, nonce, nowSec)) {
    return {
      ok: false,
      code: "REPLAYED_NONCE",
      reason: "Nonce has already been used within the replay window",
    };
  }

  const pubkeyBytes = decodeBase64Url(pubkeyEncoded);
  if (!pubkeyBytes || pubkeyBytes.byteLength !== PUBKEY_BYTES) {
    return {
      ok: false,
      code: "INVALID_PUBKEY",
      reason: `Public key must be ${PUBKEY_BYTES} bytes encoded as base64url`,
    };
  }

  const sigBytes = decodeBase64Url(sigRaw);
  if (!sigBytes || sigBytes.byteLength !== SIG_BYTES) {
    return {
      ok: false,
      code: "INVALID_SIG",
      reason: `${HEADER_SIG} must be ${SIG_BYTES} bytes encoded as base64url`,
    };
  }

  let cryptoKey: CryptoKey;
  try {
    cryptoKey = await crypto.subtle.importKey(
      "raw",
      pubkeyBytes,
      { name: "Ed25519" },
      false,
      ["verify"],
    );
  } catch {
    return {
      ok: false,
      code: "INVALID_PUBKEY",
      reason: "Failed to import Ed25519 public key",
    };
  }

  const canonical = await canonicalString({
    method,
    path,
    audience,
    ts: tsRaw,
    nonce,
    body,
  });

  let valid = false;
  try {
    valid = await crypto.subtle.verify(
      "Ed25519",
      cryptoKey,
      sigBytes,
      textEncoder.encode(canonical),
    );
  } catch {
    valid = false;
  }

  if (!valid) {
    return {
      ok: false,
      code: "SIGNATURE_MISMATCH",
      reason: "Ed25519 signature verification failed",
    };
  }

  if (nonceCache && !nonceCache.checkAndRecord(nonceScope, nonce, nowSec)) {
    return {
      ok: false,
      code: "REPLAYED_NONCE",
      reason: "Nonce has already been used within the replay window",
    };
  }

  return { ok: true, identity };
}

export interface ResolvedRegistration {
  role: ObserverRole;
  registrationId: string;
  machineId: string;
  installationId: string;
  pubkey: string;
}

export interface SignatureMiddlewareOptions {
  mode: "telemetry" | "enrollment";
  audience: string;
  nonceCache?: NonceCache;
  /**
   * Look up the approved registration (including machineId and Ed25519 pubkey) for a registration ID.
   */
  resolveRegistration?: (regId: string) => Promise<ResolvedRegistration | null>;
  /**
   * Look up the approved Ed25519 public key (base64url) for a registration ID.
   */
  resolvePubkey?: (regId: string) => Promise<string | null>;
}

const defaultNonceCache = new NonceCache();

/**
 * Hono middleware that verifies signed observer requests and attaches
 * `observerIdentity` (and `observerRegistration` in telemetry mode) to the request context.
 */
export function requireObserverSignature(
  options: SignatureMiddlewareOptions,
): MiddlewareHandler<{
  Variables: {
    observerIdentity: ObserverIdentity;
    observerRegistration?: ResolvedRegistration;
  };
}> {
  const nonceCache = options.nonceCache ?? defaultNonceCache;

  return async (c, next) => {
    const url = new URL(c.req.url);
    const path = `${url.pathname}${url.search}`;
    const body = new Uint8Array(await c.req.raw.clone().arrayBuffer());

    let pubkey: string | undefined;
    let resolvedReg: ResolvedRegistration | undefined;
    if (options.mode === "telemetry") {
      const regId = c.req.header(HEADER_REG);
      if (!regId) {
        return c.json(
          { error: "MISSING_HEADER", message: `Missing ${HEADER_REG}` },
          401,
        );
      }
      if (options.resolveRegistration) {
        const reg = await options.resolveRegistration(regId);
        if (!reg) {
          return c.json(
            {
              error: "PUBKEY_NOT_FOUND",
              message: "Unknown or unapproved registration",
            },
            401,
          );
        }
        resolvedReg = reg;
        pubkey = reg.pubkey;
      } else if (options.resolvePubkey) {
        const resolved = await options.resolvePubkey(regId);
        if (!resolved) {
          return c.json(
            {
              error: "PUBKEY_NOT_FOUND",
              message: "Unknown or unapproved registration",
            },
            401,
          );
        }
        pubkey = resolved;
      } else {
        return c.json(
          {
            error: "PUBKEY_NOT_FOUND",
            message: "Registration lookup is not configured",
          },
          401,
        );
      }
    }

    const result = await verifySignedRequest({
      mode: options.mode,
      method: c.req.method,
      path,
      audience: options.audience,
      headers: c.req.raw.headers,
      body,
      pubkey,
      nonceCache,
    });

    if (!result.ok) {
      return c.json({ error: result.code, message: result.reason }, 401);
    }

    c.set("observerIdentity", result.identity);
    if (resolvedReg) {
      c.set("observerRegistration", resolvedReg);
    }
    await next();
  };
}
