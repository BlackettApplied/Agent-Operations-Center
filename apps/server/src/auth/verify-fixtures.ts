import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  encodeBase64Url,
  HEADER_NONCE,
  HEADER_PUBKEY,
  HEADER_TS,
  NonceCache,
  verifySignedRequest,
} from "./signature";

interface SigningFixture {
  kind: "telemetry" | "enrollment";
  method: string;
  path: string;
  audience: string;
  ts: number;
  nonce: string;
  body: string;
  headers: Record<string, string>;
  pubkey: string;
}

interface CheckRow {
  fixture: string;
  check: string;
  expected: string;
  actual: string;
  passed: boolean;
}

async function generateWrongPubkey(): Promise<string> {
  const kp = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, [
    "sign",
    "verify",
  ])) as CryptoKeyPair;
  const raw = new Uint8Array(await crypto.subtle.exportKey("raw", kp.publicKey));
  return encodeBase64Url(raw);
}

function loadFixture(name: string): SigningFixture {
  const root = resolve(import.meta.dir, "../../../..");
  const filePath = resolve(root, "fixtures/signing", name);
  return JSON.parse(readFileSync(filePath, "utf8")) as SigningFixture;
}

async function runFixtureSuite(
  fixture: SigningFixture,
  wrongPubkey: string,
): Promise<CheckRow[]> {
  const rows: CheckRow[] = [];
  const baseNonceCache = new NonceCache();
  const basePubkey = fixture.kind === "telemetry" ? fixture.pubkey : undefined;

  // 1. Valid signature
  const valid = await verifySignedRequest({
    mode: fixture.kind,
    method: fixture.method,
    path: fixture.path,
    audience: fixture.audience,
    headers: fixture.headers,
    body: fixture.body,
    pubkey: basePubkey,
    nowSec: fixture.ts,
    nonceCache: baseNonceCache,
  });
  rows.push({
    fixture: fixture.kind,
    check: "valid signature",
    expected: "ACCEPT",
    actual: valid.ok ? "ACCEPT" : `REJECT(${valid.code})`,
    passed: valid.ok,
  });

  // 2. Replayed nonce
  const replay = await verifySignedRequest({
    mode: fixture.kind,
    method: fixture.method,
    path: fixture.path,
    audience: fixture.audience,
    headers: fixture.headers,
    body: fixture.body,
    pubkey: basePubkey,
    nowSec: fixture.ts + 1,
    nonceCache: baseNonceCache,
  });
  rows.push({
    fixture: fixture.kind,
    check: "replayed nonce",
    expected: "REJECT(REPLAYED_NONCE)",
    actual: replay.ok ? "ACCEPT" : `REJECT(${replay.code})`,
    passed: !replay.ok && replay.code === "REPLAYED_NONCE",
  });

  // 3. Tampered body
  const tamperedBody = await verifySignedRequest({
    mode: fixture.kind,
    method: fixture.method,
    path: fixture.path,
    audience: fixture.audience,
    headers: fixture.headers,
    body: `${fixture.body} `,
    pubkey: basePubkey,
    nowSec: fixture.ts,
  });
  rows.push({
    fixture: fixture.kind,
    check: "tampered body",
    expected: "REJECT(SIGNATURE_MISMATCH)",
    actual: tamperedBody.ok ? "ACCEPT" : `REJECT(${tamperedBody.code})`,
    passed: !tamperedBody.ok && tamperedBody.code === "SIGNATURE_MISMATCH",
  });

  // 4. Tampered path
  const tamperedPath = await verifySignedRequest({
    mode: fixture.kind,
    method: fixture.method,
    path: `${fixture.path}&tampered=1`,
    audience: fixture.audience,
    headers: fixture.headers,
    body: fixture.body,
    pubkey: basePubkey,
    nowSec: fixture.ts,
  });
  rows.push({
    fixture: fixture.kind,
    check: "tampered path",
    expected: "REJECT(SIGNATURE_MISMATCH)",
    actual: tamperedPath.ok ? "ACCEPT" : `REJECT(${tamperedPath.code})`,
    passed: !tamperedPath.ok && tamperedPath.code === "SIGNATURE_MISMATCH",
  });

  // 5. Tampered ts (header changed without re-signing)
  const tamperedTs = await verifySignedRequest({
    mode: fixture.kind,
    method: fixture.method,
    path: fixture.path,
    audience: fixture.audience,
    headers: { ...fixture.headers, [HEADER_TS]: String(fixture.ts + 1) },
    body: fixture.body,
    pubkey: basePubkey,
    nowSec: fixture.ts + 1,
  });
  rows.push({
    fixture: fixture.kind,
    check: "tampered ts",
    expected: "REJECT(SIGNATURE_MISMATCH)",
    actual: tamperedTs.ok ? "ACCEPT" : `REJECT(${tamperedTs.code})`,
    passed: !tamperedTs.ok && tamperedTs.code === "SIGNATURE_MISMATCH",
  });

  // 6. Expired ts (outside ±120s freshness window)
  const expiredTs = await verifySignedRequest({
    mode: fixture.kind,
    method: fixture.method,
    path: fixture.path,
    audience: fixture.audience,
    headers: fixture.headers,
    body: fixture.body,
    pubkey: basePubkey,
    nowSec: fixture.ts + 121,
  });
  rows.push({
    fixture: fixture.kind,
    check: "expired ts (>120s)",
    expected: "REJECT(EXPIRED_TS)",
    actual: expiredTs.ok ? "ACCEPT" : `REJECT(${expiredTs.code})`,
    passed: !expiredTs.ok && expiredTs.code === "EXPIRED_TS",
  });

  // 7. Tampered nonce
  const otherNonce = encodeBase64Url(new Uint8Array(16).fill(0xaa));
  const tamperedNonce = await verifySignedRequest({
    mode: fixture.kind,
    method: fixture.method,
    path: fixture.path,
    audience: fixture.audience,
    headers: { ...fixture.headers, [HEADER_NONCE]: otherNonce },
    body: fixture.body,
    pubkey: basePubkey,
    nowSec: fixture.ts,
  });
  rows.push({
    fixture: fixture.kind,
    check: "tampered nonce",
    expected: "REJECT(SIGNATURE_MISMATCH)",
    actual: tamperedNonce.ok ? "ACCEPT" : `REJECT(${tamperedNonce.code})`,
    passed: !tamperedNonce.ok && tamperedNonce.code === "SIGNATURE_MISMATCH",
  });

  // 8. Wrong key
  const wrongKeyHeaders =
    fixture.kind === "enrollment"
      ? { ...fixture.headers, [HEADER_PUBKEY]: wrongPubkey }
      : fixture.headers;
  const wrongKey = await verifySignedRequest({
    mode: fixture.kind,
    method: fixture.method,
    path: fixture.path,
    audience: fixture.audience,
    headers: wrongKeyHeaders,
    body: fixture.body,
    pubkey: fixture.kind === "telemetry" ? wrongPubkey : undefined,
    nowSec: fixture.ts,
  });
  rows.push({
    fixture: fixture.kind,
    check: "wrong key",
    expected: "REJECT(SIGNATURE_MISMATCH)",
    actual: wrongKey.ok ? "ACCEPT" : `REJECT(${wrongKey.code})`,
    passed: !wrongKey.ok && wrongKey.code === "SIGNATURE_MISMATCH",
  });

  return rows;
}

function printTable(rows: CheckRow[]): void {
  const headers = ["Fixture", "Check", "Expected", "Actual", "Result"];
  const data = rows.map((r) => [
    r.fixture,
    r.check,
    r.expected,
    r.actual,
    r.passed ? "PASS" : "FAIL",
  ]);
  const widths = headers.map((h, i) =>
    Math.max(h.length, ...data.map((row) => row[i]!.length)),
  );
  const fmtRow = (cols: string[]) =>
    cols.map((c, i) => c.padEnd(widths[i]!)).join(" | ");

  console.log(fmtRow(headers));
  console.log(widths.map((w) => "-".repeat(w)).join("-+-"));
  for (const row of data) {
    console.log(fmtRow(row));
  }
}

const telemetry = loadFixture("telemetry.json");
const enrollment = loadFixture("enrollment.json");
const wrongPubkey = await generateWrongPubkey();

const allRows = [
  ...(await runFixtureSuite(telemetry, wrongPubkey)),
  ...(await runFixtureSuite(enrollment, wrongPubkey)),
];

printTable(allRows);

const passedCount = allRows.filter((r) => r.passed).length;
console.log(`\n${passedCount}/${allRows.length} checks passed.`);

if (passedCount !== allRows.length) {
  process.exit(1);
}
