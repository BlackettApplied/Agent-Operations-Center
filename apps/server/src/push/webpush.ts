/**
 * Self-contained Web Push client using WebCrypto (no third-party crypto or push packages).
 *
 * Implements:
 * - RFC 8291 + RFC 8188: single-record `aes128gcm` payload encryption (ECDH P-256 + HKDF-SHA-256)
 * - RFC 8292: VAPID ES256 authentication header (`Authorization: vapid t=..., k=...`)
 */

const RECORD_SIZE = 4096;
/** Push services accept a body of at most 4096 bytes: header (86) + plaintext + delimiter (1) +
 * GCM tag (16). That also keeps the record strictly under `rs`, as RFC 8291 requires. */
const MAX_PLAINTEXT_BYTES = 4096 - 86 - 1 - 16;
const VAPID_EXPIRY_SECS = 12 * 60 * 60;
const DEFAULT_TTL_SECS = 60 * 60;

const utf8Encoder = new TextEncoder();
const WEBPUSH_INFO_PREFIX = utf8Bytes("WebPush: info\0");
const CEK_INFO = utf8Bytes("Content-Encoding: aes128gcm\0");
const NONCE_INFO = utf8Bytes("Content-Encoding: nonce\0");
const FINAL_RECORD_DELIMITER = new Uint8Array([0x02]);

export interface VapidKeys {
  publicKey: string;
  privateKey: string;
}

export interface VapidDetails extends VapidKeys {
  subject: string;
}

export interface PushSubscription {
  endpoint: string;
  keys: {
    p256dh: string;
    auth: string;
  };
}

export type PushUrgency = "very-low" | "low" | "normal" | "high";

export interface SendOptions {
  vapidDetails: VapidDetails;
  TTL?: number;
  urgency?: PushUrgency;
  timeout?: number;
}

export interface EncryptParams {
  salt?: Uint8Array;
  ephemeral?: {
    publicKey: Uint8Array;
    privateKey: Uint8Array;
  };
}

/** Non-2xx response from a push service, carrying its HTTP status and response text. */
export class WebPushError extends Error {
  override name = "WebPushError";
  readonly statusCode: number;
  readonly body: string;

  constructor(statusCode: number, body: string) {
    super(`Push service returned HTTP ${statusCode}`);
    this.statusCode = statusCode;
    this.body = body;
  }
}

function utf8Bytes(text: string): Uint8Array<ArrayBuffer> {
  const encoded = utf8Encoder.encode(text);
  const out = new Uint8Array(encoded.byteLength);
  out.set(encoded);
  return out;
}

function copyBytes(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(bytes.byteLength);
  out.set(bytes);
  return out;
}

function toBase64Url(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString("base64url");
}

function fromBase64Url(input: string): Uint8Array<ArrayBuffer> {
  const normalized = input.trim().replace(/-/g, "+").replace(/_/g, "/");
  const buf = Buffer.from(normalized, "base64");
  const out = new Uint8Array(buf.byteLength);
  out.set(buf);
  return out;
}

function padLeft(bytes: Uint8Array, length: number, label: string): Uint8Array<ArrayBuffer> {
  if (bytes.byteLength === 0 || bytes.byteLength > length) {
    throw new Error(`${label} must be 1..${length} bytes (got ${bytes.byteLength})`);
  }
  const out = new Uint8Array(length);
  out.set(bytes, length - bytes.byteLength);
  return out;
}

function concat(...parts: Uint8Array[]): Uint8Array<ArrayBuffer> {
  let total = 0;
  for (const part of parts) total += part.byteLength;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.byteLength;
  }
  return out;
}

function parseUncompressedP256(bytes: Uint8Array, label: string): { x: string; y: string } {
  if (bytes.byteLength !== 65 || bytes[0] !== 0x04) {
    throw new Error(`${label} must be a 65-byte uncompressed P-256 public key`);
  }
  return {
    x: toBase64Url(bytes.subarray(1, 33)),
    y: toBase64Url(bytes.subarray(33, 65)),
  };
}

async function importP256PrivateKey(
  publicBytes: Uint8Array,
  privateBytes: Uint8Array,
  algorithm: "ECDSA" | "ECDH",
  usages: KeyUsage[],
): Promise<CryptoKey> {
  const { x, y } = parseUncompressedP256(publicBytes, `${algorithm} public key`);
  const d = toBase64Url(padLeft(privateBytes, 32, `${algorithm} private key`));
  return crypto.subtle.importKey(
    "jwk",
    { kty: "EC", crv: "P-256", x, y, d },
    { name: algorithm, namedCurve: "P-256" },
    false,
    usages,
  );
}

async function hkdf(
  ikm: Uint8Array<ArrayBuffer>,
  salt: Uint8Array<ArrayBuffer>,
  info: Uint8Array<ArrayBuffer>,
  length: number,
): Promise<Uint8Array<ArrayBuffer>> {
  const key = await crypto.subtle.importKey("raw", ikm, "HKDF", false, ["deriveBits"]);
  const bits = await crypto.subtle.deriveBits(
    { name: "HKDF", hash: "SHA-256", salt, info },
    key,
    length * 8,
  );
  return new Uint8Array(bits);
}

/** Generate a P-256 VAPID key pair in base64url (65-byte uncompressed public, 32-byte private). */
export async function generateVapidKeys(): Promise<VapidKeys> {
  const pair = await crypto.subtle.generateKey(
    { name: "ECDSA", namedCurve: "P-256" },
    true,
    ["sign", "verify"],
  );
  const publicBytes = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
  const jwk = await crypto.subtle.exportKey("jwk", pair.privateKey);
  if (!jwk.d) throw new Error("Exported P-256 JWK is missing private scalar d");
  const privateBytes = padLeft(fromBase64Url(jwk.d), 32, "VAPID private key");
  return {
    publicKey: toBase64Url(publicBytes),
    privateKey: toBase64Url(privateBytes),
  };
}

/** Build an RFC 8292 ES256 VAPID JWT for the push endpoint's origin. */
export async function buildVapidJwt(
  endpoint: string,
  vapid: VapidDetails,
  nowSeconds = Math.floor(Date.now() / 1000),
): Promise<string> {
  const aud = new URL(endpoint).origin;
  const header = toBase64Url(utf8Bytes(JSON.stringify({ typ: "JWT", alg: "ES256" })));
  const claims = toBase64Url(
    utf8Bytes(JSON.stringify({ aud, exp: nowSeconds + VAPID_EXPIRY_SECS, sub: vapid.subject })),
  );
  const signingInput = utf8Bytes(`${header}.${claims}`);
  const signingKey = await importP256PrivateKey(
    fromBase64Url(vapid.publicKey),
    fromBase64Url(vapid.privateKey),
    "ECDSA",
    ["sign"],
  );
  // WebCrypto ECDSA returns IEEE P1363 raw r||s, which is the exact JWS ES256 format.
  const sig = new Uint8Array(
    await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, signingKey, signingInput),
  );
  return `${header}.${claims}.${toBase64Url(sig)}`;
}

/** Encrypt a push payload using RFC 8291 + RFC 8188 (`aes128gcm`, single record). */
export async function encryptPayload(
  payload: string | Uint8Array,
  keys: PushSubscription["keys"],
  params?: EncryptParams,
): Promise<Uint8Array<ArrayBuffer>> {
  const uaPublic = fromBase64Url(keys.p256dh);
  parseUncompressedP256(uaPublic, "Subscription p256dh");

  const authSecret = fromBase64Url(keys.auth);
  if (authSecret.byteLength !== 16) {
    throw new Error(`Subscription auth secret must be 16 bytes (got ${authSecret.byteLength})`);
  }

  const plaintext = typeof payload === "string" ? utf8Bytes(payload) : copyBytes(payload);
  if (plaintext.byteLength > MAX_PLAINTEXT_BYTES) {
    throw new Error(`Push payload exceeds single-record limit (${plaintext.byteLength} > ${MAX_PLAINTEXT_BYTES})`);
  }

  let asPublic: Uint8Array<ArrayBuffer>;
  let asPrivateKey: CryptoKey;
  if (params?.ephemeral) {
    asPublic = copyBytes(params.ephemeral.publicKey);
    asPrivateKey = await importP256PrivateKey(asPublic, params.ephemeral.privateKey, "ECDH", [
      "deriveBits",
    ]);
  } else {
    const pair = await crypto.subtle.generateKey(
      { name: "ECDH", namedCurve: "P-256" },
      true,
      ["deriveBits"],
    );
    asPublic = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
    asPrivateKey = pair.privateKey;
  }

  const salt = params?.salt ? copyBytes(params.salt) : crypto.getRandomValues(new Uint8Array(16));
  if (salt.byteLength !== 16) {
    throw new Error(`Encryption salt must be 16 bytes (got ${salt.byteLength})`);
  }

  const uaPublicKey = await crypto.subtle.importKey(
    "raw",
    uaPublic,
    { name: "ECDH", namedCurve: "P-256" },
    false,
    [],
  );
  const sharedSecret = new Uint8Array(
    await crypto.subtle.deriveBits({ name: "ECDH", public: uaPublicKey }, asPrivateKey, 256),
  );

  // RFC 8291 §3.3-3.4: bind ECDH secret with auth secret and both public keys, then derive CEK and nonce.
  const keyInfo = concat(WEBPUSH_INFO_PREFIX, uaPublic, asPublic);
  const ikm = await hkdf(sharedSecret, authSecret, keyInfo, 32);
  const cek = await hkdf(ikm, salt, CEK_INFO, 16);
  const nonce = await hkdf(ikm, salt, NONCE_INFO, 12);

  // RFC 8188 §2: single record with 0x02 final-record delimiter and AES-128-GCM tag.
  const padded = concat(plaintext, FINAL_RECORD_DELIMITER);
  const aesKey = await crypto.subtle.importKey("raw", cek, "AES-GCM", false, ["encrypt"]);
  const ciphertext = new Uint8Array(
    await crypto.subtle.encrypt({ name: "AES-GCM", iv: nonce }, aesKey, padded),
  );

  // RFC 8188 §2.1 header: salt(16) || rs(uint32 BE) || idlen(65) || as_public(65).
  const header = new Uint8Array(16 + 4 + 1 + asPublic.byteLength);
  header.set(salt, 0);
  new DataView(header.buffer).setUint32(16, RECORD_SIZE, false);
  header[20] = asPublic.byteLength;
  header.set(asPublic, 21);

  return concat(header, ciphertext);
}

/** Encrypt and POST one Web Push message with VAPID authentication. */
export async function sendNotification(
  subscription: PushSubscription,
  payload: string,
  options: SendOptions,
): Promise<void> {
  const body = await encryptPayload(payload, subscription.keys);
  const jwt = await buildVapidJwt(subscription.endpoint, options.vapidDetails);
  const publicKey = toBase64Url(fromBase64Url(options.vapidDetails.publicKey));

  const headers: Record<string, string> = {
    "Content-Encoding": "aes128gcm",
    "Content-Type": "application/octet-stream",
    TTL: String(options.TTL ?? DEFAULT_TTL_SECS),
    Authorization: `vapid t=${jwt}, k=${publicKey}`,
  };
  if (options.urgency) {
    headers.Urgency = options.urgency;
  }

  const signal =
    options.timeout && options.timeout > 0 ? AbortSignal.timeout(options.timeout) : undefined;

  const res = await fetch(subscription.endpoint, {
    method: "POST",
    headers,
    body,
    signal,
    // A redirect is not delivery: report it like any other refusal.
    redirect: "manual",
  });

  if (res.status < 200 || res.status >= 300) {
    const responseBody = await res.text().catch(() => "");
    throw new WebPushError(res.status, responseBody);
  }
  await res.body?.cancel().catch(() => {});
}
