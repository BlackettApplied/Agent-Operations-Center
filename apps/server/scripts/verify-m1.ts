#!/usr/bin/env bun
/**
 * End-to-end M1 verification script using real Rust Ed25519 signing (`sign_request` example)
 * against a live `@aoc/server` instance.
 *
 * Expects `SERVER_URL` (default `http://127.0.0.1:3101`), `AOC_AUDIENCE` (default same),
 * and `AOC_OWNER_PASSWORD` (default `m1-test-owner-secret`).
 */
import { resolve } from "node:path";

const SERVER_URL = (process.env.SERVER_URL ?? "http://127.0.0.1:3101").replace(/\/+$/, "");
const AUDIENCE = (process.env.AOC_AUDIENCE ?? SERVER_URL).replace(/\/+$/, "");
const OWNER_PASSWORD = process.env.AOC_OWNER_PASSWORD ?? "m1-test-owner-secret";
const ROOT = resolve(import.meta.dir, "../../..");
const SIGN_BIN = resolve(ROOT, "target/debug/examples/sign_request");

function assert(cond: unknown, msg: string): asserts cond {
  if (!cond) {
    throw new Error(`ASSERTION FAILED: ${msg}`);
  }
}

function runSignBin(args: string[]): any {
  const proc = Bun.spawnSync([SIGN_BIN, ...args], { cwd: ROOT });
  if (proc.exitCode !== 0) {
    throw new Error(
      `sign_request ${args[0]} failed: ${proc.stderr.toString()}`,
    );
  }
  return JSON.parse(proc.stdout.toString().trim());
}

async function req(
  method: string,
  path: string,
  opts?: {
    body?: string;
    headers?: Record<string, string>;
    cookie?: string;
  },
): Promise<{ status: number; json: any; setCookie: string | null }> {
  const headers: Record<string, string> = { ...(opts?.headers ?? {}) };
  if (opts?.body !== undefined && !headers["Content-Type"]) {
    headers["Content-Type"] = "application/json";
  }
  if (opts?.cookie) {
    headers.Cookie = opts.cookie;
  }
  const res = await fetch(`${SERVER_URL}${path}`, {
    method,
    headers,
    body: opts?.body,
  });
  const text = await res.text();
  let json: any = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = text;
  }
  return {
    status: res.status,
    json,
    setCookie: res.headers.get("set-cookie"),
  };
}

function extractCookiePair(setCookie: string | null): string {
  assert(setCookie, "Expected Set-Cookie header");
  assert(
    setCookie.includes("HttpOnly") && setCookie.includes("SameSite=Strict"),
    `Cookie must be HttpOnly + SameSite=Strict, got: ${setCookie}`,
  );
  return setCookie.split(";")[0]!;
}

async function main() {
  console.log(`[verify-m1] Testing server at ${SERVER_URL} (audience=${AUDIENCE})`);

  // 1. Health & unauthenticated blocks
  const health = await req("GET", "/api/v1/health");
  assert(health.status === 200 && health.json.status === "ok", "health 200");

  const wallUnauth = await req("GET", "/api/v1/wall");
  assert(wallUnauth.status === 401, `wall unauth expected 401, got ${wallUnauth.status}`);

  const adminUnauth = await req("GET", "/api/v1/admin/enrollment");
  assert(adminUnauth.status === 401, `admin unauth expected 401, got ${adminUnauth.status}`);

  const meUnauth = await req("GET", "/api/v1/auth/me");
  assert(meUnauth.status === 401 && meUnauth.json.authenticated === false, "auth/me unauth 401");

  // 2. Owner login
  const badLogin = await req("POST", "/api/v1/auth/login", {
    body: JSON.stringify({ password: "wrong-password" }),
  });
  assert(badLogin.status === 401, "wrong password rejected");

  const login = await req("POST", "/api/v1/auth/login", {
    body: JSON.stringify({ password: OWNER_PASSWORD }),
  });
  assert(login.status === 200 && login.json.authenticated === true, `login failed: ${JSON.stringify(login)}`);
  const cookie = extractCookiePair(login.setCookie);

  const me = await req("GET", "/api/v1/auth/me", { cookie });
  assert(me.status === 200 && me.json.authenticated === true && me.json.user.username === "owner", "auth/me 200");

  const wall0 = await req("GET", "/api/v1/wall", { cookie });
  assert(wall0.status === 200, "wall authed 200");
  assert(wall0.json.header.pendingEnrollmentCount === 0, "initial pendingEnrollmentCount == 0");
  assert(Array.isArray(wall0.json.machineAttention), "machineAttention present");
  console.log("[verify-m1] PASS: owner auth (login/me/cookie/401 protection)");

  // 3. Rust-signed enrollment flow
  const key1 = runSignBin(["keygen"]);
  const keyOther = runSignBin(["keygen"]);
  const installId = crypto.randomUUID();

  const ch1 = await req("POST", "/api/v1/enrollment/challenges");
  assert(ch1.status === 200 && typeof ch1.json.challenge === "string", "challenge issued");

  const enrollBody1 = JSON.stringify({
    v: 1,
    installation_id: installId,
    challenge: ch1.json.challenge,
    pubkey: key1.pubkey,
    inventory: {
      hostname: "workstation",
      os: "windows",
      os_version: "Windows 10 Pro",
      arch: "x86_64",
      observer_version: "0.1.0",
      rustdesk_id: null,
    },
  });
  const enrollHeaders1 = runSignBin([
    "sign-enrollment",
    key1.seed_b64,
    installId,
    "POST",
    "/api/v1/enrollment/requests",
    AUDIENCE,
    enrollBody1,
  ]);
  const enroll1 = await req("POST", "/api/v1/enrollment/requests", {
    body: enrollBody1,
    headers: enrollHeaders1,
  });
  assert(enroll1.status === 201, `enrollment request failed: ${JSON.stringify(enroll1)}`);
  assert(
    enroll1.json.key_fingerprint === key1.key_fingerprint,
    `fingerprint mismatch: server=${enroll1.json.key_fingerprint} rust=${key1.key_fingerprint}`,
  );
  assert(
    /^[A-Z2-9]{3}-[A-Z2-9]{3}$/.test(enroll1.json.verification_code),
    `unexpected verification code format: ${enroll1.json.verification_code}`,
  );
  const requestId: string = enroll1.json.request_id;
  console.log(
    `[verify-m1] Created pending enrollment ${requestId} code=${enroll1.json.verification_code} fp=${enroll1.json.key_fingerprint}`,
  );

  // Reusing consumed challenge must fail
  const reuseHeaders = runSignBin([
    "sign-enrollment",
    key1.seed_b64,
    installId,
    "POST",
    "/api/v1/enrollment/requests",
    AUDIENCE,
    enrollBody1,
  ]);
  const reuseRes = await req("POST", "/api/v1/enrollment/requests", {
    body: enrollBody1,
    headers: reuseHeaders,
  });
  assert(reuseRes.status === 400 && reuseRes.json.error === "INVALID_CHALLENGE", "consumed challenge rejected");

  // Idempotent resubmission with a fresh challenge returns same request_id & code
  const ch1b = await req("POST", "/api/v1/enrollment/challenges");
  const enrollBody1b = JSON.stringify({
    v: 1,
    installation_id: installId,
    challenge: ch1b.json.challenge,
    pubkey: key1.pubkey,
    inventory: {
      hostname: "workstation",
      os: "windows",
      os_version: "Windows 10 Pro",
      arch: "x86_64",
      observer_version: "0.1.0",
      rustdesk_id: null,
    },
  });
  const enrollHeaders1b = runSignBin([
    "sign-enrollment",
    key1.seed_b64,
    installId,
    "POST",
    "/api/v1/enrollment/requests",
    AUDIENCE,
    enrollBody1b,
  ]);
  const enroll1b = await req("POST", "/api/v1/enrollment/requests", {
    body: enrollBody1b,
    headers: enrollHeaders1b,
  });
  assert(
    enroll1b.status === 200 &&
      enroll1b.json.request_id === requestId &&
      enroll1b.json.verification_code === enroll1.json.verification_code,
    "idempotent enrollment returned same request",
  );

  // Pending count reflected on wall & admin list
  const wallPending = await req("GET", "/api/v1/wall", { cookie });
  assert(
    wallPending.json.header.pendingEnrollmentCount === 1,
    `expected pendingEnrollmentCount=1, got ${wallPending.json.header.pendingEnrollmentCount}`,
  );

  const adminList = await req("GET", "/api/v1/admin/enrollment", { cookie });
  assert(
    adminList.status === 200 &&
      Array.isArray(adminList.json) &&
      adminList.json.length === 1 &&
      adminList.json[0].requestId === requestId &&
      adminList.json[0].claimedHostname === "workstation",
    "admin enrollment list returns PendingEnrollment[]",
  );

  // Status poll with WRONG key must be 403
  const statusPath = `/api/v1/enrollment/requests/${requestId}/status`;
  const wrongPollHeaders = runSignBin([
    "sign-enrollment",
    keyOther.seed_b64,
    installId,
    "GET",
    statusPath,
    AUDIENCE,
  ]);
  const wrongPoll = await req("GET", statusPath, { headers: wrongPollHeaders });
  assert(wrongPoll.status === 403, `wrong key poll expected 403, got ${wrongPoll.status}`);

  // Status poll with SAME key returns pending
  const poll1Headers = runSignBin([
    "sign-enrollment",
    key1.seed_b64,
    installId,
    "GET",
    statusPath,
    AUDIENCE,
  ]);
  const poll1 = await req("GET", statusPath, { headers: poll1Headers });
  assert(
    poll1.status === 200 &&
      poll1.json.status === "pending" &&
      poll1.json.registration_id === null,
    "status poll pending",
  );

  // Approve with mismatched fingerprint must fail (409)
  const badApprove = await req("POST", `/api/v1/admin/enrollment/${requestId}/approve`, {
    cookie,
    body: JSON.stringify({ keyFingerprint: "0000:0000:0000:0000:0000:0000:0000:0000" }),
  });
  assert(
    badApprove.status === 409 && badApprove.json.error === "KEY_FINGERPRINT_MISMATCH",
    "mismatched key fingerprint rejected on approve",
  );

  // Approve with exact fingerprint succeeds
  const approve = await req("POST", `/api/v1/admin/enrollment/${requestId}/approve`, {
    cookie,
    body: JSON.stringify({ keyFingerprint: key1.key_fingerprint }),
  });
  assert(
    approve.status === 200 &&
      approve.json.status === "approved" &&
      approve.json.name === "workstation",
    `approve failed: ${JSON.stringify(approve)}`,
  );
  const { machineId, registrationId } = approve.json;

  // Status poll now returns registration_id & machine_id
  const poll2Headers = runSignBin([
    "sign-enrollment",
    key1.seed_b64,
    installId,
    "GET",
    statusPath,
    AUDIENCE,
  ]);
  const poll2 = await req("GET", statusPath, { headers: poll2Headers });
  assert(
    poll2.status === 200 &&
      poll2.json.status === "approved" &&
      poll2.json.registration_id === registrationId &&
      poll2.json.machine_id === machineId,
    `approved status poll mismatch: ${JSON.stringify(poll2.json)}`,
  );
  console.log("[verify-m1] PASS: full Rust-signed enrollment + fingerprint-bound approve");

  // 4. Reject flow test
  const key2 = runSignBin(["keygen"]);
  const installId2 = crypto.randomUUID();
  const ch2 = await req("POST", "/api/v1/enrollment/challenges");
  const enrollBody2 = JSON.stringify({
    v: 1,
    installation_id: installId2,
    challenge: ch2.json.challenge,
    pubkey: key2.pubkey,
    inventory: {
      hostname: "rogue-box",
      os: "linux",
      os_version: "Ubuntu 24.04",
      arch: "x86_64",
      observer_version: "0.1.0",
      rustdesk_id: null,
    },
  });
  const enrollHeaders2 = runSignBin([
    "sign-enrollment",
    key2.seed_b64,
    installId2,
    "POST",
    "/api/v1/enrollment/requests",
    AUDIENCE,
    enrollBody2,
  ]);
  const enroll2 = await req("POST", "/api/v1/enrollment/requests", {
    body: enrollBody2,
    headers: enrollHeaders2,
  });
  assert(enroll2.status === 201, "second enrollment created");
  const rejectRes = await req(
    "POST",
    `/api/v1/admin/enrollment/${enroll2.json.request_id}/reject`,
    { cookie },
  );
  assert(rejectRes.status === 200 && rejectRes.json.status === "rejected", "reject 200");
  const pollRejPath = `/api/v1/enrollment/requests/${enroll2.json.request_id}/status`;
  const pollRej = await req("GET", pollRejPath, {
    headers: runSignBin([
      "sign-enrollment",
      key2.seed_b64,
      installId2,
      "GET",
      pollRejPath,
      AUDIENCE,
    ]),
  });
  assert(pollRej.status === 200 && pollRej.json.status === "rejected", "rejected status poll");
  console.log("[verify-m1] PASS: enrollment reject flow");

  // 5. Machine rename + RustDesk validation
  const badPatch = await req("PATCH", `/api/v1/admin/machines/${machineId}`, {
    cookie,
    body: JSON.stringify({ rustdeskId: "not-digits!" }),
  });
  assert(badPatch.status === 400, "non-digit rustdeskId rejected");

  const goodPatch = await req("PATCH", `/api/v1/admin/machines/${machineId}`, {
    cookie,
    body: JSON.stringify({ name: "workstation-renamed", rustdeskId: "100200301" }),
  });
  assert(
    goodPatch.status === 200 &&
      goodPatch.json.name === "workstation-renamed" &&
      goodPatch.json.rustdeskId === "100200301",
    "machine PATCH succeeded",
  );
  console.log("[verify-m1] PASS: PATCH /api/v1/admin/machines/:id");

  // 6. Verify M0 carryover fixes via Rust-signed telemetry on the newly enrolled machine!
  const streamId = crypto.randomUUID();
  let seq = 0;

  async function sendSnapshot() {
    const body = JSON.stringify({
      v: 1,
      stream_id: streamId,
      reconciled_through_seq: seq,
      taken_at: new Date().toISOString(),
      heartbeat: { uptime_s: 12, observer_version: "0.1.0" },
      metrics: null,
      coverage: [
        {
          provider: "claude_code",
          hooks_installed: true,
          last_event_at: new Date().toISOString(),
          inbox_dropped: 0,
        },
      ],
      sessions: { complete: false, items: [] },
      outbox: { depth: 0, dropped_total: 0 },
    });
    const headers = runSignBin([
      "sign-telemetry",
      key1.seed_b64,
      registrationId,
      "POST",
      "/api/v1/telemetry/snapshot",
      AUDIENCE,
      body,
    ]);
    const r = await req("POST", "/api/v1/telemetry/snapshot", { body, headers });
    assert(r.status === 200, `snapshot failed: ${JSON.stringify(r)}`);
  }

  async function sendEvents(events: any[]) {
    const body = JSON.stringify({ v: 1, events });
    const headers = runSignBin([
      "sign-telemetry",
      key1.seed_b64,
      registrationId,
      "POST",
      "/api/v1/telemetry/events",
      AUDIENCE,
      body,
    ]);
    const r = await req("POST", "/api/v1/telemetry/events", { body, headers });
    assert(r.status === 200, `events failed: ${JSON.stringify(r)}`);
    for (const res of r.json.results) {
      assert(res.status === "accepted", `event not accepted: ${JSON.stringify(res)}`);
    }
  }

  await sendSnapshot();

  // Carryover #5: session.started -> idle (kept in sessions[], idleCount=1, sessionCount=1)
  const sessRef = { provider: "claude_code", id: "prov-sess-1" };
  const hookSrc = {
    kind: "agent_hook",
    provider: "claude_code",
    provider_version: "2.1.330",
    adapter_version: "0.1.0",
  };
  const sigSrc = {
    kind: "signal",
    provider: "claude_code",
    provider_version: null,
    adapter_version: "0.1.0",
  };

  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 180_000).toISOString(),
      source: hookSrc,
      session: sessRef,
      turn_id: null,
      type: "session.started",
      payload: {
        project: "Foliage engine",
        branch: "main",
        host_app: "cli",
        source: "startup",
      },
    },
  ]);

  const wallIdle1 = (await req("GET", "/api/v1/wall", { cookie })).json;
  assert(wallIdle1.sessions.length === 1 && wallIdle1.sessions[0].state === "idle", "session.started -> idle");
  assert(wallIdle1.header.idleCount === 1 && wallIdle1.header.workingCount === 0, "header idleCount=1 workingCount=0");
  assert(wallIdle1.machines[0].sessionCount === 1, "Machine.sessionCount == 1");
  assert(
    wallIdle1.header.coverageObserved === 1 && wallIdle1.header.coverageTotal === 1,
    "coverageObserved=1 coverageTotal=1",
  );

  // turn.started -> working; turn.failed -> idle (stays in sessions[])
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 150_000).toISOString(),
      source: hookSrc,
      session: sessRef,
      turn_id: "t-1",
      type: "turn.started",
      payload: {},
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 140_000).toISOString(),
      source: hookSrc,
      session: sessRef,
      turn_id: "t-1",
      type: "turn.failed",
      payload: { reason: "api_error" },
    },
  ]);

  const wallIdle2 = (await req("GET", "/api/v1/wall", { cookie })).json;
  assert(wallIdle2.sessions.length === 1 && wallIdle2.sessions[0].state === "idle", "turn.failed -> idle");
  console.log("[verify-m1] PASS: carryover #5 (Idle state) & #9 (server counts)");

  // Carryover #6 (request_id fallback), #7 (every open condition + longestWaitSince), #4 (machineAttention)
  const oldestCondMs = Date.now() - 120_000;
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 130_000).toISOString(),
      source: hookSrc,
      session: sessRef,
      turn_id: "t-2",
      type: "turn.started",
      payload: {},
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(oldestCondMs).toISOString(),
      source: hookSrc,
      session: sessRef,
      turn_id: "t-2",
      type: "turn.completed",
      payload: { excerpt: null },
    },
    // Ambiguous permission A with request_id = "req-a"
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 60_000).toISOString(),
      source: hookSrc,
      session: sessRef,
      turn_id: "t-2",
      type: "permission.requested",
      payload: {
        tool_label: "Bash",
        tool_use_id: null,
        correlation: "ambiguous",
        request_id: "req-a",
      },
    },
    // Duplicate of req-a (must dedupe!)
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 55_000).toISOString(),
      source: hookSrc,
      session: sessRef,
      turn_id: "t-2",
      type: "permission.requested",
      payload: {
        tool_label: "Bash",
        tool_use_id: null,
        correlation: "ambiguous",
        request_id: "req-a",
      },
    },
    // Distinct ambiguous permission B with same tool_label="Bash" and request_id = "req-b"
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 50_000).toISOString(),
      source: hookSrc,
      session: sessRef,
      turn_id: "t-2",
      type: "permission.requested",
      payload: {
        tool_label: "Bash",
        tool_use_id: null,
        correlation: "ambiguous",
        request_id: "req-b",
      },
    },
    // Machine-scoped signal (session: null)
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 40_000).toISOString(),
      source: { ...sigSrc, provider: null },
      session: null,
      turn_id: null,
      type: "signal.raised",
      payload: {
        kind: "playtest",
        message: "Machine-scoped build ready for testing",
        signal_id: "msig-1",
      },
    },
  ]);

  const wallMulti = (await req("GET", "/api/v1/wall", { cookie })).json;
  // Session should have 3 open conditions: perm req-a, perm req-b (needs_you), and turn_done (your_move)
  assert(
    wallMulti.attention.length === 3,
    `expected 3 open session conditions in attention[], got ${wallMulti.attention.length}`,
  );
  assert(wallMulti.attention[0].tier === "needs_you", "representative item is needs_you first");
  assert(wallMulti.attention[1].tier === "needs_you", "second item is needs_you");
  assert(wallMulti.attention[2].tier === "your_move", "third item is your_move");
  assert(wallMulti.attention[0].alsoOpen === 2, `expected alsoOpen=2, got ${wallMulti.attention[0].alsoOpen}`);
  assert(
    wallMulti.header.waitingCount === 1 &&
      wallMulti.header.needsYouCount === 1 &&
      wallMulti.header.yourMoveCount === 0,
    `distinct session counts wrong: ${JSON.stringify(wallMulti.header)}`,
  );
  assert(
    Math.abs(wallMulti.header.longestWaitSince - oldestCondMs) < 1000,
    `longestWaitSince should reflect oldest open condition (your_move): got ${wallMulti.header.longestWaitSince} vs ${oldestCondMs}`,
  );
  assert(
    wallMulti.machineAttention.length === 1 &&
      wallMulti.machineAttention[0].machineId === machineId &&
      wallMulti.machineAttention[0].freshness === "live" &&
      wallMulti.machineAttention[0].kind === "playtest",
    `machineAttention wrong: ${JSON.stringify(wallMulti.machineAttention)}`,
  );
  console.log(
    "[verify-m1] PASS: carryover #4 (machineAttention), #6 (request_id fallback), #7 (all open conditions + longestWaitSince)",
  );

  // 7. Logout clears session
  const logout = await req("POST", "/api/v1/auth/logout", { cookie });
  assert(logout.status === 200, "logout 200");
  const afterLogout = await req("GET", "/api/v1/auth/me", { cookie });
  assert(afterLogout.status === 401, "cookie invalid after logout");
  console.log("[verify-m1] PASS: logout invalidates web_session");

  console.log("\n[verify-m1] ALL CHECKS PASSED!");
}

await main();
