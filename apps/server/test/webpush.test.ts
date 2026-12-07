/** Tests for self-contained Web Push (RFC 8291 aes128gcm, RFC 8292 VAPID, HTTP delivery). */
import { afterAll, describe, expect, test } from "bun:test";
import {
  buildVapidJwt,
  encryptPayload,
  generateVapidKeys,
  sendNotification,
  WebPushError,
} from "../src/push/webpush";

function b64uDecode(input: string): Uint8Array<ArrayBuffer> {
  const buf = Buffer.from(input, "base64url");
  const out = new Uint8Array(buf.byteLength);
  out.set(buf);
  return out;
}

function b64uEncode(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString("base64url");
}

function concatBytes(...parts: Uint8Array[]): Uint8Array<ArrayBuffer> {
  let len = 0;
  for (const p of parts) len += p.byteLength;
  const out = new Uint8Array(len);
  let off = 0;
  for (const p of parts) {
    out.set(p, off);
    off += p.byteLength;
  }
  return out;
}

/** Test-only RFC 8291 aes128gcm decryptor to verify round-trip encryption end to end. */
async function decryptAes128Gcm(
  body: Uint8Array,
  uaPublic: Uint8Array<ArrayBuffer>,
  uaPrivate: Uint8Array<ArrayBuffer>,
  authSecret: Uint8Array<ArrayBuffer>,
): Promise<string> {
  const salt = new Uint8Array(body.subarray(0, 16));
  const rs = new DataView(body.buffer, body.byteOffset, body.byteLength).getUint32(16, false);
  expect(rs).toBe(4096);
  const idlen = body[20]!;
  expect(idlen).toBe(65);
  const asPublic = new Uint8Array(body.subarray(21, 21 + idlen));
  const ciphertext = new Uint8Array(body.subarray(21 + idlen));

  const uaPrivKey = await crypto.subtle.importKey(
    "jwk",
    {
      kty: "EC",
      crv: "P-256",
      x: b64uEncode(uaPublic.subarray(1, 33)),
      y: b64uEncode(uaPublic.subarray(33, 65)),
      d: b64uEncode(uaPrivate),
    },
    { name: "ECDH", namedCurve: "P-256" },
    false,
    ["deriveBits"],
  );
  const asPubKey = await crypto.subtle.importKey(
    "raw",
    asPublic,
    { name: "ECDH", namedCurve: "P-256" },
    false,
    [],
  );
  const shared = new Uint8Array(
    await crypto.subtle.deriveBits({ name: "ECDH", public: asPubKey }, uaPrivKey, 256),
  );

  const enc = new TextEncoder();
  const hkdf = async (
    ikm: Uint8Array<ArrayBuffer>,
    s: Uint8Array<ArrayBuffer>,
    info: Uint8Array<ArrayBuffer>,
    n: number,
  ) => {
    const k = await crypto.subtle.importKey("raw", ikm, "HKDF", false, ["deriveBits"]);
    return new Uint8Array(
      await crypto.subtle.deriveBits({ name: "HKDF", hash: "SHA-256", salt: s, info }, k, n * 8),
    );
  };

  const keyInfo = concatBytes(enc.encode("WebPush: info\0"), uaPublic, asPublic);
  const ikm = await hkdf(shared, authSecret, keyInfo, 32);
  const cek = await hkdf(ikm, salt, concatBytes(enc.encode("Content-Encoding: aes128gcm\0")), 16);
  const nonce = await hkdf(ikm, salt, concatBytes(enc.encode("Content-Encoding: nonce\0")), 12);

  const aesKey = await crypto.subtle.importKey("raw", cek, "AES-GCM", false, ["decrypt"]);
  const padded = new Uint8Array(
    await crypto.subtle.decrypt({ name: "AES-GCM", iv: nonce }, aesKey, ciphertext),
  );
  // Strip trailing 0x00 padding (if any) and the 0x02 final-record delimiter.
  let end = padded.byteLength - 1;
  while (end >= 0 && padded[end] === 0x00) end--;
  expect(padded[end]).toBe(0x02);
  return new TextDecoder().decode(padded.subarray(0, end));
}

async function verifyEs256Jwt(
  jwt: string,
  publicKeyB64u: string,
): Promise<{ header: Record<string, unknown>; payload: Record<string, unknown> }> {
  const parts = jwt.split(".");
  expect(parts).toHaveLength(3);
  const [headerB64, payloadB64, sigB64] = parts as [string, string, string];
  const sig = b64uDecode(sigB64);
  expect(sig.byteLength).toBe(64);

  const pubKey = await crypto.subtle.importKey(
    "raw",
    b64uDecode(publicKeyB64u),
    { name: "ECDSA", namedCurve: "P-256" },
    false,
    ["verify"],
  );
  const signingInput = new TextEncoder().encode(`${headerB64}.${payloadB64}`);
  const ok = await crypto.subtle.verify(
    { name: "ECDSA", hash: "SHA-256" },
    pubKey,
    sig,
    signingInput,
  );
  expect(ok).toBe(true);

  return {
    header: JSON.parse(Buffer.from(headerB64, "base64url").toString("utf8")),
    payload: JSON.parse(Buffer.from(payloadB64, "base64url").toString("utf8")),
  };
}

// RFC 8291 §5 (Appendix A in draft) test vector.
const RFC8291 = {
  plaintext: "When I grow up, I want to be a watermelon",
  uaPrivate: "q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94",
  uaPublic:
    "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
  authSecret: "BTBZMqHH6r4Tts7J_aSIgg",
  asPrivate: "yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw",
  asPublic:
    "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
  salt: "DGv6ra1nlYgDCS1FRnbzlw",
  expectedBody:
    "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml" +
    "mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT" +
    "pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN",
};

describe("RFC 8291 payload encryption", () => {
  test("matches the RFC 8291 Appendix A test vector byte-for-byte", async () => {
    const encrypted = await encryptPayload(
      RFC8291.plaintext,
      { p256dh: RFC8291.uaPublic, auth: RFC8291.authSecret },
      {
        salt: b64uDecode(RFC8291.salt),
        ephemeral: {
          publicKey: b64uDecode(RFC8291.asPublic),
          privateKey: b64uDecode(RFC8291.asPrivate),
        },
      },
    );

    expect(encrypted.byteLength).toBe(144);
    expect(b64uEncode(encrypted)).toBe(RFC8291.expectedBody);
    expect(encrypted).toEqual(b64uDecode(RFC8291.expectedBody));
  });

  test("encrypts with fresh ephemeral key and salt and decrypts back to plaintext", async () => {
    const payload = JSON.stringify({
      title: "Needs you · Permission: bash",
      body: "workstation · aoc — run tests",
      tag: "a:123",
      url: "/",
    });
    const a = await encryptPayload(payload, { p256dh: RFC8291.uaPublic, auth: RFC8291.authSecret });
    const b = await encryptPayload(payload, { p256dh: RFC8291.uaPublic, auth: RFC8291.authSecret });

    expect(a).not.toEqual(b);
    const decrypted = await decryptAes128Gcm(
      a,
      b64uDecode(RFC8291.uaPublic),
      b64uDecode(RFC8291.uaPrivate),
      b64uDecode(RFC8291.authSecret),
    );
    expect(decrypted).toBe(payload);
  });

  test("the largest accepted payload makes a 4096-byte body", async () => {
    const body = await encryptPayload("x".repeat(3993), {
      p256dh: RFC8291.uaPublic,
      auth: RFC8291.authSecret,
    });
    expect(body.byteLength).toBe(4096);
  });

  test("rejects payloads larger than a single 4096-byte record", async () => {
    const oversized = "x".repeat(3994);
    await expect(
      encryptPayload(oversized, { p256dh: RFC8291.uaPublic, auth: RFC8291.authSecret }),
    ).rejects.toThrow(/single-record limit/);
  });
});

describe("RFC 8292 VAPID keys and JWT", () => {
  test("generateVapidKeys produces valid P-256 base64url keys that round-trip", async () => {
    const keys = await generateVapidKeys();
    expect(keys.publicKey).not.toContain("=");
    expect(keys.privateKey).not.toContain("=");

    const pubBytes = b64uDecode(keys.publicKey);
    const privBytes = b64uDecode(keys.privateKey);
    expect(pubBytes.byteLength).toBe(65);
    expect(pubBytes[0]).toBe(0x04);
    expect(privBytes.byteLength).toBe(32);

    const now = 1_750_000_000;
    const jwt = await buildVapidJwt(
      "https://web.push.apple.com/QSomeSubscriptionToken",
      { ...keys, subject: "https://wall.example.ts.net" },
      now,
    );
    const { header, payload } = await verifyEs256Jwt(jwt, keys.publicKey);
    expect(header).toEqual({ typ: "JWT", alg: "ES256" });
    expect(payload).toEqual({
      aud: "https://web.push.apple.com",
      exp: now + 12 * 60 * 60,
      sub: "https://wall.example.ts.net",
    });
  });

  test("signs with existing stored keys without re-generating them", async () => {
    // Use the RFC 8291 key pair as a pre-existing stored key pair.
    const now = 1_750_000_000;
    const jwt = await buildVapidJwt(
      "https://fcm.googleapis.com/fcm/send/abc123",
      {
        publicKey: RFC8291.uaPublic,
        privateKey: RFC8291.uaPrivate,
        subject: "mailto:owner@example.com",
      },
      now,
    );
    const { payload } = await verifyEs256Jwt(jwt, RFC8291.uaPublic);
    expect(payload).toEqual({
      aud: "https://fcm.googleapis.com",
      exp: now + 12 * 60 * 60,
      sub: "mailto:owner@example.com",
    });
  });
});

describe("sendNotification HTTP delivery", () => {
  interface RecordedRequest {
    method: string;
    path: string;
    headers: Headers;
    body: Uint8Array<ArrayBuffer>;
  }

  let lastRequest: RecordedRequest | null = null;
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req) {
      const url = new URL(req.url);
      const raw = new Uint8Array(await req.arrayBuffer());
      lastRequest = { method: req.method, path: url.pathname, headers: req.headers, body: raw };

      if (url.pathname === "/ok") return new Response(null, { status: 201 });
      if (url.pathname === "/gone") return new Response("subscription expired", { status: 410 });
      if (url.pathname === "/missing") return new Response("not found", { status: 404 });
      if (url.pathname === "/apple-err") {
        return new Response(JSON.stringify({ reason: "BadJwtToken" }), { status: 403 });
      }
      if (url.pathname === "/server-err") return new Response("upstream failure", { status: 500 });
      if (url.pathname === "/redirect") {
        return new Response("moved", { status: 302, headers: { Location: "/ok" } });
      }
      if (url.pathname === "/slow") {
        await Bun.sleep(300);
        return new Response(null, { status: 201 });
      }
      return new Response("unexpected", { status: 400 });
    },
  });

  afterAll(() => {
    server.stop(true);
  });

  const baseUrl = `http://127.0.0.1:${server.port}`;

  test("POSTs RFC 8291 body and RFC 8292 headers on 201", async () => {
    const vapid = await generateVapidKeys();
    const payload = JSON.stringify({ title: "Needs you", body: "Check build", tag: "a:1", url: "/" });

    await sendNotification(
      {
        endpoint: `${baseUrl}/ok`,
        keys: { p256dh: RFC8291.uaPublic, auth: RFC8291.authSecret },
      },
      payload,
      {
        vapidDetails: { subject: "https://wall.example.ts.net", ...vapid },
        TTL: 3600,
        urgency: "high",
        timeout: 5_000,
      },
    );

    expect(lastRequest).not.toBeNull();
    const req = lastRequest!;
    expect(req.method).toBe("POST");
    expect(req.path).toBe("/ok");
    expect(req.headers.get("content-encoding")).toBe("aes128gcm");
    expect(req.headers.get("content-type")).toBe("application/octet-stream");
    expect(req.headers.get("content-length")).toBe(String(req.body.byteLength));
    expect(req.headers.get("ttl")).toBe("3600");
    expect(req.headers.get("urgency")).toBe("high");

    const authHeader = req.headers.get("authorization") ?? "";
    const match = /^vapid t=([^,]+), k=(.+)$/.exec(authHeader);
    expect(match).not.toBeNull();
    expect(match![2]).toBe(vapid.publicKey);
    const verified = await verifyEs256Jwt(match![1]!, vapid.publicKey);
    expect(verified.payload.aud).toBe(baseUrl);
    expect(verified.payload.sub).toBe("https://wall.example.ts.net");

    const decrypted = await decryptAes128Gcm(
      req.body,
      b64uDecode(RFC8291.uaPublic),
      b64uDecode(RFC8291.uaPrivate),
      b64uDecode(RFC8291.authSecret),
    );
    expect(decrypted).toBe(payload);
  });

  test.each([
    ["/gone", 410, "subscription expired"],
    ["/missing", 404, "not found"],
    ["/apple-err", 403, '{"reason":"BadJwtToken"}'],
    ["/server-err", 500, "upstream failure"],
    ["/redirect", 302, "moved"],
  ])("throws WebPushError with statusCode and body for %s (%i)", async (path, status, body) => {
    const vapid = await generateVapidKeys();
    let caught: unknown;
    try {
      await sendNotification(
        {
          endpoint: `${baseUrl}${path}`,
          keys: { p256dh: RFC8291.uaPublic, auth: RFC8291.authSecret },
        },
        '{"title":"t"}',
        {
          vapidDetails: { subject: "https://wall.example.ts.net", ...vapid },
          TTL: 3600,
          urgency: "normal",
          timeout: 5_000,
        },
      );
    } catch (err) {
      caught = err;
    }

    expect(caught).toBeInstanceOf(WebPushError);
    expect((caught as WebPushError).statusCode).toBe(status);
    expect((caught as WebPushError).body).toBe(body);
  });

  test("throws a plain error without statusCode on timeout", async () => {
    const vapid = await generateVapidKeys();
    let caught: unknown;
    try {
      await sendNotification(
        {
          endpoint: `${baseUrl}/slow`,
          keys: { p256dh: RFC8291.uaPublic, auth: RFC8291.authSecret },
        },
        '{"title":"t"}',
        {
          vapidDetails: { subject: "https://wall.example.ts.net", ...vapid },
          TTL: 3600,
          timeout: 50,
        },
      );
    } catch (err) {
      caught = err;
    }

    expect(caught).toBeInstanceOf(Error);
    expect((caught as { statusCode?: number }).statusCode).toBeUndefined();
  });
});
