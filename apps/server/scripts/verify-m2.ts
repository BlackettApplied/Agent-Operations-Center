#!/usr/bin/env bun
/**
 * End-to-end M2 verification script using real Rust Ed25519 signing (`sign_request` example)
 * against a live `@aoc/server` instance.
 *
 * Covers:
 * 1. Built dashboard static serving + SPA fallback (/ and /pending) + /api/* 404 JSON
 * 2. Machine view data: metrics (CPU rounded to whole %), coverage, observerVersion
 * 3. Headless rules (protocol §10):
 *    - attended=false: turn.completed raises NO Your move
 *    - session.ended re-homes open signals to machineAttention[] and keeps row as `finished`
 *    - finished rows have endedAt, attended=false, hostApp, and are excluded from EVERY count
 *    - machine-scoped signal.cleared clears the re-homed signal
 * 4. Interactive HostApp::Desktop session: Your move raised normally, session.ended drops row
 * 5. Replay reconciliation (M0 carryover #1):
 *    - older session.ended never hides a session with newer events
 *    - older turn.completed(T1) never clobbers newer turn.started(T2) or opens stale Your move
 * 6. Replay reconciliation (M0 carryover #2 — tombstones):
 *    - turn.completed before permission.requested suppresses the older raise
 *    - tool.completed(toolA) before permission.requested(toolA) suppresses toolA, allows toolB
 *    - signal.cleared before signal.raised suppresses the older signal, allows a newer signal
 * 7. Mid-turn adoption consistency:
 *    - permission.requested adopting an unseen turn clears old Your move AND opens itself
 */
import { resolve } from "node:path";

const SERVER_URL = (process.env.SERVER_URL ?? "http://127.0.0.1:3111").replace(
  /\/+$/,
  "",
);
const AUDIENCE = (process.env.AOC_AUDIENCE ?? SERVER_URL).replace(/\/+$/, "");
const OWNER_PASSWORD = process.env.AOC_OWNER_PASSWORD ?? "m2-test-owner-secret";
const EXPECT_DASHBOARD = process.env.EXPECT_DASHBOARD !== "0";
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
): Promise<{
  status: number;
  json: any;
  text: string;
  contentType: string;
  setCookie: string | null;
}> {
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
    json = null;
  }
  return {
    status: res.status,
    json,
    text,
    contentType: res.headers.get("content-type") ?? "",
    setCookie: res.headers.get("set-cookie"),
  };
}

function extractCookiePair(setCookie: string | null): string {
  assert(setCookie, "Expected Set-Cookie header");
  return setCookie.split(";")[0]!;
}

async function main() {
  console.log(`[verify-m2] Testing server at ${SERVER_URL} (audience=${AUDIENCE})`);

  // 1. Health + static dashboard + SPA fallback + /api 404 JSON
  const health = await req("GET", "/api/v1/health");
  assert(health.status === 200 && health.json?.status === "ok", "health 200");

  const api404 = await req("GET", "/api/v1/does-not-exist");
  assert(
    api404.status === 404 && api404.json?.error === "NOT_FOUND",
    `expected JSON 404 for unknown /api route, got ${api404.status} ${api404.text}`,
  );

  if (EXPECT_DASHBOARD) {
    const rootHtml = await req("GET", "/");
    assert(
      rootHtml.status === 200 &&
        rootHtml.contentType.includes("text/html") &&
        rootHtml.text.includes('<div id="root">'),
      `expected built dashboard HTML at /, got status=${rootHtml.status} ct=${rootHtml.contentType}`,
    );

    const pendingHtml = await req("GET", "/pending");
    assert(
      pendingHtml.status === 200 &&
        pendingHtml.contentType.includes("text/html") &&
        pendingHtml.text.includes('<div id="root">'),
      `expected SPA index.html fallback at /pending, got status=${pendingHtml.status}`,
    );

    const assetMatch = rootHtml.text.match(/src="(\/assets\/[^"]+\.js)"/);
    assert(assetMatch, "expected hashed JS asset link in index.html");
    const assetRes = await req("GET", assetMatch[1]!);
    assert(
      assetRes.status === 200 && assetRes.text.length > 100,
      `expected 200 for ${assetMatch[1]}, got ${assetRes.status}`,
    );

    const missingAsset = await req("GET", "/assets/nonexistent-deadbeef.js");
    assert(
      missingAsset.status === 404,
      `expected 404 for missing /assets/* file, got ${missingAsset.status}`,
    );
    console.log("[verify-m2] PASS: built dashboard serving, SPA fallback, and /api 404 JSON");
  }

  // 2. Owner login & enroll a fresh test machine
  const login = await req("POST", "/api/v1/auth/login", {
    body: JSON.stringify({ password: OWNER_PASSWORD }),
  });
  assert(login.status === 200 && login.json?.authenticated === true, `login failed: ${login.text}`);
  const cookie = extractCookiePair(login.setCookie);

  const key = runSignBin(["keygen"]);
  const installId = crypto.randomUUID();
  const ch = await req("POST", "/api/v1/enrollment/challenges");
  assert(ch.status === 200, "challenge issued");

  const enrollBody = JSON.stringify({
    v: 1,
    installation_id: installId,
    challenge: ch.json.challenge,
    pubkey: key.pubkey,
    inventory: {
      hostname: "m2-verify-box",
      os: "macos",
      os_version: "macOS 15.3",
      arch: "aarch64",
      observer_version: "0.2.0-m2",
      rustdesk_id: "100200304",
    },
  });
  const enroll = await req("POST", "/api/v1/enrollment/requests", {
    body: enrollBody,
    headers: runSignBin([
      "sign-enrollment",
      key.seed_b64,
      installId,
      "POST",
      "/api/v1/enrollment/requests",
      AUDIENCE,
      enrollBody,
    ]),
  });
  assert(enroll.status === 201, `enroll failed: ${enroll.text}`);

  const approve = await req("POST", `/api/v1/admin/enrollment/${enroll.json.request_id}/approve`, {
    cookie,
    body: JSON.stringify({ keyFingerprint: key.key_fingerprint, name: "mini-m2" }),
  });
  assert(approve.status === 200, `approve failed: ${approve.text}`);
  const { machineId, registrationId } = approve.json;

  const streamId = crypto.randomUUID();
  let seq = 0;

  async function sendSnapshot(overrides?: Partial<any>) {
    const nowIso = new Date().toISOString();
    const body = JSON.stringify({
      v: 1,
      stream_id: streamId,
      reconciled_through_seq: seq,
      taken_at: nowIso,
      heartbeat: { uptime_s: 420, observer_version: "0.2.1" },
      metrics: {
        cpu_pct: 42.6,
        mem_used_mb: 12_288,
        mem_total_mb: 32_768,
        disk_free_mb: 256_000,
      },
      coverage: [
        {
          provider: "claude_code",
          hooks_installed: true,
          last_event_at: new Date(Date.now() - 5_000).toISOString(),
          inbox_dropped: 0,
        },
        {
          provider: "codex",
          hooks_installed: true,
          last_event_at: new Date(Date.now() - 12_000).toISOString(),
          inbox_dropped: 2,
        },
      ],
      sessions: { complete: false, items: [] },
      outbox: { depth: 0, dropped_total: 0 },
      ...overrides,
    });
    const r = await req("POST", "/api/v1/telemetry/snapshot", {
      body,
      headers: runSignBin([
        "sign-telemetry",
        key.seed_b64,
        registrationId,
        "POST",
        "/api/v1/telemetry/snapshot",
        AUDIENCE,
        body,
      ]),
    });
    assert(r.status === 200, `snapshot failed: ${r.text}`);
  }

  async function sendEvents(events: any[]) {
    const body = JSON.stringify({ v: 1, events });
    const r = await req("POST", "/api/v1/telemetry/events", {
      body,
      headers: runSignBin([
        "sign-telemetry",
        key.seed_b64,
        registrationId,
        "POST",
        "/api/v1/telemetry/events",
        AUDIENCE,
        body,
      ]),
    });
    assert(r.status === 200, `events failed: ${r.text}`);
    for (const res of r.json.results) {
      assert(res.status === "accepted", `event rejected: ${JSON.stringify(res)}`);
    }
  }

  async function getWall() {
    const w = await req("GET", "/api/v1/wall", { cookie });
    assert(w.status === 200, `wall failed: ${w.text}`);
    return w.json;
  }

  // 3. Machine metrics, coverage, observerVersion
  await sendSnapshot();
  const wallSnap = await getWall();
  const m = wallSnap.machines.find((x: any) => x.machineId === machineId);
  assert(m, "enrolled machine present in wall");
  assert(m.observerVersion === "0.2.1", `expected observerVersion=0.2.1, got ${m.observerVersion}`);
  assert(m.metrics !== null, "expected Machine.metrics to be populated");
  assert(m.metrics.cpuPct === 43, `expected rounded cpuPct=43, got ${m.metrics.cpuPct}`);
  assert(
    m.metrics.memUsedMb === 12_288 &&
      m.metrics.memTotalMb === 32_768 &&
      m.metrics.diskFreeMb === 256_000 &&
      typeof m.metrics.at === "number",
    `unexpected metrics: ${JSON.stringify(m.metrics)}`,
  );
  assert(
    Array.isArray(m.coverage) &&
      m.coverage.length === 2 &&
      m.coverage[0].provider === "claude_code" &&
      m.coverage[0].hooksInstalled === true &&
      typeof m.coverage[0].lastEventAt === "number" &&
      m.coverage[1].provider === "codex" &&
      m.coverage[1].inboxDropped === 2,
    `unexpected Machine.coverage: ${JSON.stringify(m.coverage)}`,
  );
  console.log("[verify-m2] PASS: Machine.metrics (rounded CPU), Machine.coverage, observerVersion");

  const hookSrc = {
    kind: "agent_hook",
    provider: "claude_code",
    provider_version: "2.1.330",
    adapter_version: "0.2.0",
  };
  const codexSrc = {
    kind: "agent_hook",
    provider: "codex",
    provider_version: "0.172.0",
    adapter_version: "0.2.0",
  };
  const sigSrc = {
    kind: "signal",
    provider: "claude_code",
    provider_version: null,
    adapter_version: "0.2.0",
  };

  // 4. Headless rules (attended: false)
  const headlessSess = { provider: "claude_code", id: `headless-${crypto.randomUUID()}` };
  const t0 = Date.now() - 60_000;
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(t0).toISOString(),
      source: hookSrc,
      session: headlessSess,
      turn_id: null,
      type: "session.started",
      payload: {
        project: "nightly-bake",
        branch: "main",
        host_app: "cli",
        source: "startup",
        attended: false,
      },
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(t0 + 2_000).toISOString(),
      source: hookSrc,
      session: headlessSess,
      turn_id: "ht-1",
      type: "turn.started",
      payload: {},
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(t0 + 5_000).toISOString(),
      source: hookSrc,
      session: headlessSess,
      turn_id: "ht-1",
      type: "turn.completed",
      payload: { excerpt: null },
    },
  ]);

  const wallH1 = await getWall();
  const hRow1 = wallH1.sessions.find((s: any) => s.project === "nightly-bake");
  assert(hRow1, "headless session row present");
  assert(hRow1.attended === false, `expected attended=false, got ${hRow1.attended}`);
  assert(hRow1.hostApp === "cli", `expected hostApp=cli, got ${hRow1.hostApp}`);
  assert(hRow1.state === "idle", `expected headless turn.completed -> idle (no your_move), got ${hRow1.state}`);
  assert(wallH1.header.yourMoveCount === 0 && wallH1.attention.length === 0, "headless turn.completed raises NO your_move");

  // Raise a signal + permission in headless run, then end session -> signal re-homes, row becomes finished & excluded from counts
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(t0 + 6_000).toISOString(),
      source: hookSrc,
      session: headlessSess,
      turn_id: "ht-2",
      type: "turn.started",
      payload: {},
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(t0 + 7_000).toISOString(),
      source: sigSrc,
      session: headlessSess,
      turn_id: "ht-2",
      type: "signal.raised",
      payload: {
        kind: "playtest",
        message: "Headless build ready for shoreline smoke test",
        signal_id: "hsig-1",
      },
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(t0 + 8_000).toISOString(),
      source: hookSrc,
      session: headlessSess,
      turn_id: "ht-2",
      type: "permission.requested",
      payload: {
        tool_label: "Bash",
        tool_use_id: "toolu-h1",
        correlation: "exact",
        request_id: "hreq-1",
      },
    },
  ]);

  const wallH2 = await getWall();
  const preEndSignal = wallH2.attention.find((a: any) => a.kind === "playtest");
  assert(preEndSignal, "headless signal present in attention[] before session.ended");
  assert(
    !wallH2.attention.some((a: any) => a.kind === "permission"),
    "headless permission.requested raises NO Needs you (no one can answer it)",
  );

  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 2_000).toISOString(),
      source: hookSrc,
      session: headlessSess,
      turn_id: null,
      type: "session.ended",
      payload: { reason: "exit" },
    },
  ]);

  const wallH3 = await getWall();
  const finishedRow = wallH3.sessions.find((s: any) => s.project === "nightly-bake");
  assert(finishedRow, "ended headless session lingers as finished");
  assert(
    finishedRow.state === "finished" &&
      finishedRow.attended === false &&
      finishedRow.hostApp === "cli" &&
      typeof finishedRow.endedAt === "number",
    `unexpected finished row: ${JSON.stringify(finishedRow)}`,
  );
  // Excluded from EVERY count
  const mAfterFinish = wallH3.machines.find((x: any) => x.machineId === machineId);
  assert(
    wallH3.header.sessionCount === 0 &&
      wallH3.header.waitingCount === 0 &&
      wallH3.header.needsYouCount === 0 &&
      wallH3.header.yourMoveCount === 0 &&
      wallH3.header.workingCount === 0 &&
      wallH3.header.idleCount === 0 &&
      wallH3.header.lastKnownCount === 0 &&
      wallH3.header.coverageTotal === 0 &&
      wallH3.header.coverageObserved === 0 &&
      mAfterFinish.sessionCount === 0,
    `finished row must be excluded from every count: header=${JSON.stringify(wallH3.header)} machineSessionCount=${mAfterFinish.sessionCount}`,
  );
  // Permission cleared, signal re-homed to machineAttention with same id & since!
  assert(wallH3.attention.length === 0, "no session attention after headless session.ended");
  const rehomed = wallH3.machineAttention.find((a: any) => a.id === preEndSignal.id);
  assert(
    rehomed &&
      rehomed.machineId === machineId &&
      rehomed.kind === "playtest" &&
      rehomed.since === preEndSignal.since &&
      rehomed.detail === "Headless build ready for shoreline smoke test",
    `expected signal re-homed to machineAttention with same id/since, got ${JSON.stringify(wallH3.machineAttention)}`,
  );

  // Machine-scoped signal.cleared clears the re-homed signal
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date().toISOString(),
      source: { ...sigSrc, provider: null },
      session: null,
      turn_id: null,
      type: "signal.cleared",
      payload: { scope: "session" },
    },
  ]);
  const wallH4 = await getWall();
  assert(
    wallH4.machineAttention.filter((a: any) => a.machineId === machineId).length === 0,
    "machine-scoped signal.cleared resolved re-homed signal",
  );
  console.log("[verify-m2] PASS: headless rules (no Your move, signal re-home, finished linger, excluded from counts)");

  // 5. Interactive Codex Desktop session (host_app: "desktop")
  const desktopSess = { provider: "codex", id: `desktop-${crypto.randomUUID()}` };
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 20_000).toISOString(),
      source: codexSrc,
      session: desktopSess,
      turn_id: null,
      type: "session.started",
      payload: {
        project: "codex-app-proj",
        branch: "feat/m2",
        host_app: "desktop",
        source: "startup",
        attended: null,
      },
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 18_000).toISOString(),
      source: codexSrc,
      session: desktopSess,
      turn_id: "dt-1",
      type: "turn.started",
      payload: {},
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 15_000).toISOString(),
      source: codexSrc,
      session: desktopSess,
      turn_id: "dt-1",
      type: "turn.completed",
      payload: { excerpt: null },
    },
  ]);
  const wallDesk = await getWall();
  const deskRow = wallDesk.sessions.find((s: any) => s.project === "codex-app-proj");
  assert(
    deskRow &&
      deskRow.attended === true &&
      deskRow.hostApp === "desktop" &&
      deskRow.endedAt === null &&
      deskRow.state === "your_move",
    `expected interactive desktop session in your_move, got ${JSON.stringify(deskRow)}`,
  );
  assert(wallDesk.header.sessionCount === 1 && wallDesk.header.yourMoveCount === 1, "desktop session counted");

  // Mid-turn adoption via permission.requested on unseen turn dt-2: clears dt-1 your_move AND opens itself
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 10_000).toISOString(),
      source: codexSrc,
      session: desktopSess,
      turn_id: "dt-2",
      type: "permission.requested",
      payload: {
        tool_label: "apply_patch",
        tool_use_id: "toolu-adopt",
        correlation: "exact",
        request_id: "req-adopt",
      },
    },
  ]);
  const wallAdopt = await getWall();
  const deskAtt = wallAdopt.attention.filter((a: any) => a.project === "codex-app-proj");
  assert(
    deskAtt.length === 1 && deskAtt[0].kind === "permission" && deskAtt[0].toolName === "apply_patch",
    `mid-turn adoption by permission.requested should clear old your_move and open itself, got ${JSON.stringify(deskAtt)}`,
  );

  // End interactive desktop session -> dropped completely (no finished linger)
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: ++seq,
      occurred_at: new Date(Date.now() - 5_000).toISOString(),
      source: codexSrc,
      session: desktopSess,
      turn_id: null,
      type: "session.ended",
      payload: { reason: "exit" },
    },
  ]);
  const wallDeskEnd = await getWall();
  assert(
    !wallDeskEnd.sessions.find((s: any) => s.project === "codex-app-proj"),
    "ended interactive session must not linger",
  );
  console.log("[verify-m2] PASS: HostApp::Desktop + mid-turn adoption by permission.requested + interactive end");

  // 6. Replay reconciliation #1: older lifecycle events never overwrite newer session/turn state
  const replaySess1 = { provider: "claude_code", id: `replay1-${crypto.randomUUID()}` };
  const baseSeq = seq + 10; // leave lower seq numbers free for out-of-order replays
  seq = baseSeq + 20;

  // Receive newer permission at baseSeq + 10, then older session.ended at baseSeq + 5
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: baseSeq + 1,
      occurred_at: new Date(Date.now() - 50_000).toISOString(),
      source: hookSrc,
      session: replaySess1,
      turn_id: null,
      type: "session.started",
      payload: {
        project: "replay-guard",
        branch: "main",
        host_app: "vscode",
        source: "startup",
        attended: true,
      },
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: baseSeq + 10,
      occurred_at: new Date(Date.now() - 30_000).toISOString(),
      source: hookSrc,
      session: replaySess1,
      turn_id: "rt-2",
      type: "turn.started",
      payload: {},
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: baseSeq + 11,
      occurred_at: new Date(Date.now() - 29_000).toISOString(),
      source: hookSrc,
      session: replaySess1,
      turn_id: "rt-2",
      type: "permission.requested",
      payload: {
        tool_label: "Edit",
        tool_use_id: "toolu-r1",
        correlation: "exact",
        request_id: "rreq-1",
      },
    },
  ]);

  // Now replay older session.ended (seq baseSeq + 5) and older turn.completed(rt-1, seq baseSeq + 8)
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: baseSeq + 5,
      occurred_at: new Date(Date.now() - 40_000).toISOString(),
      source: hookSrc,
      session: replaySess1,
      turn_id: null,
      type: "session.ended",
      payload: { reason: "stale" },
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: baseSeq + 8,
      occurred_at: new Date(Date.now() - 35_000).toISOString(),
      source: hookSrc,
      session: replaySess1,
      turn_id: "rt-1",
      type: "turn.completed",
      payload: { excerpt: null },
    },
  ]);

  const wallR1 = await getWall();
  const r1Row = wallR1.sessions.find((s: any) => s.project === "replay-guard");
  assert(
    r1Row && r1Row.state === "needs_you" && r1Row.endedAt === null && r1Row.hostApp === "vscode",
    `older session.ended / turn.completed must not overwrite active needs_you session: ${JSON.stringify(r1Row)}`,
  );
  const r1Att = wallR1.attention.filter((a: any) => a.project === "replay-guard");
  assert(
    r1Att.length === 1 && r1Att[0].kind === "permission",
    `expected only the newer permission open (no stale your_move), got ${JSON.stringify(r1Att)}`,
  );
  console.log("[verify-m2] PASS: replay reconciliation #1 (older session.ended & turn.completed ignored)");

  // 7. Replay reconciliation #2: clear-before-raise tombstones
  const replaySess2 = { provider: "claude_code", id: `replay2-${crypto.randomUUID()}` };
  const tBase = seq + 10;
  seq = tBase + 50;

  // 7a. turn.started(tBase+1) -> turn.completed(tBase+4) -> delayed permission.requested(tBase+3)
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 1,
      occurred_at: new Date(Date.now() - 45_000).toISOString(),
      source: hookSrc,
      session: replaySess2,
      turn_id: null,
      type: "session.started",
      payload: {
        project: "tombstone-test",
        branch: "main",
        host_app: "cli",
        source: "startup",
        attended: true,
      },
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 2,
      occurred_at: new Date(Date.now() - 44_000).toISOString(),
      source: hookSrc,
      session: replaySess2,
      turn_id: "tt-1",
      type: "turn.started",
      payload: {},
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 4,
      occurred_at: new Date(Date.now() - 42_000).toISOString(),
      source: hookSrc,
      session: replaySess2,
      turn_id: "tt-1",
      type: "turn.completed",
      payload: { excerpt: null },
    },
    // Delayed permission from seq tBase + 3 (before turn.completed at tBase + 4)
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 3,
      occurred_at: new Date(Date.now() - 43_000).toISOString(),
      source: hookSrc,
      session: replaySess2,
      turn_id: "tt-1",
      type: "permission.requested",
      payload: {
        tool_label: "Bash",
        tool_use_id: "toolu-ghost",
        correlation: "exact",
        request_id: "req-ghost",
      },
    },
  ]);

  const wallT1 = await getWall();
  const t1Att = wallT1.attention.filter((a: any) => a.project === "tombstone-test");
  assert(
    t1Att.length === 1 && t1Att[0].kind === "turn_done",
    `delayed permission before turn.completed must stay cleared, got ${JSON.stringify(t1Att)}`,
  );

  // 7b. tool.completed(toolA, tBase+15) before permission.requested(toolA, tBase+13) -> toolA suppressed, toolB(tBase+14) opens!
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 10,
      occurred_at: new Date(Date.now() - 30_000).toISOString(),
      source: hookSrc,
      session: replaySess2,
      turn_id: "tt-2",
      type: "turn.started",
      payload: {},
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 15,
      occurred_at: new Date(Date.now() - 25_000).toISOString(),
      source: hookSrc,
      session: replaySess2,
      turn_id: "tt-2",
      type: "tool.completed",
      payload: { tool_use_id: "toolA", duration_ms: 100 },
    },
    // Delayed permission for toolA (seq tBase+13 < tBase+15) -> must stay cleared
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 13,
      occurred_at: new Date(Date.now() - 27_000).toISOString(),
      source: hookSrc,
      session: replaySess2,
      turn_id: "tt-2",
      type: "permission.requested",
      payload: {
        tool_label: "Bash",
        tool_use_id: "toolA",
        correlation: "exact",
        request_id: "req-toolA",
      },
    },
    // Concurrent permission for toolB (seq tBase+14, NOT completed) -> MUST open!
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 14,
      occurred_at: new Date(Date.now() - 26_000).toISOString(),
      source: hookSrc,
      session: replaySess2,
      turn_id: "tt-2",
      type: "permission.requested",
      payload: {
        tool_label: "Edit",
        tool_use_id: "toolB",
        correlation: "exact",
        request_id: "req-toolB",
      },
    },
  ]);

  const wallT2 = await getWall();
  const t2Att = wallT2.attention.filter((a: any) => a.project === "tombstone-test");
  assert(
    t2Att.length === 1 && t2Att[0].toolName === "Edit",
    `expected toolA suppressed and toolB open, got ${JSON.stringify(t2Att)}`,
  );

  // 7c. signal.cleared(tBase+25) before signal.raised(tBase+22) -> suppressed; newer signal.raised(tBase+26) -> opens!
  await sendEvents([
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 25,
      occurred_at: new Date(Date.now() - 10_000).toISOString(),
      source: sigSrc,
      session: replaySess2,
      turn_id: "tt-2",
      type: "signal.cleared",
      payload: { scope: "session" },
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 22,
      occurred_at: new Date(Date.now() - 12_000).toISOString(),
      source: sigSrc,
      session: replaySess2,
      turn_id: "tt-2",
      type: "signal.raised",
      payload: {
        kind: "review",
        message: "Stale signal raised before clear",
        signal_id: "sig-old",
      },
    },
    {
      v: 1,
      event_id: crypto.randomUUID(),
      stream_id: streamId,
      seq: tBase + 26,
      occurred_at: new Date(Date.now() - 9_000).toISOString(),
      source: sigSrc,
      session: replaySess2,
      turn_id: "tt-2",
      type: "signal.raised",
      payload: {
        kind: "auth",
        message: "Fresh signal after clear",
        signal_id: "sig-new",
      },
    },
  ]);

  const wallT3 = await getWall();
  const t3Signals = wallT3.attention.filter(
    (a: any) => a.project === "tombstone-test" && a.kind !== "permission",
  );
  assert(
    t3Signals.length === 1 && t3Signals[0].kind === "auth" && t3Signals[0].detail === "Fresh signal after clear",
    `expected old signal suppressed and fresh signal open, got ${JSON.stringify(t3Signals)}`,
  );
  console.log("[verify-m2] PASS: replay reconciliation #2 (turn, tool, and signal clear-before-raise tombstones)");

  // 8. A turn an agent started (by_agent) leaves the owner's signal up; the owner's next prompt clears it.
  const wakeSess = { provider: "claude_code", id: `wake-${crypto.randomUUID()}` };
  const tw = Date.now() - 30_000;
  const wakeEv = (dt: number, turn_id: string | null, type: string, payload: unknown) => ({
    v: 1,
    event_id: crypto.randomUUID(),
    stream_id: streamId,
    seq: ++seq,
    occurred_at: new Date(tw + dt).toISOString(),
    source: type === "signal.raised" ? sigSrc : hookSrc,
    session: wakeSess,
    turn_id,
    type,
    payload,
  });
  await sendEvents([
    wakeEv(0, null, "session.started", { project: "wake-test", branch: "main", host_app: "vscode", source: "startup", attended: true }),
    wakeEv(1_000, "w-1", "turn.started", {}),
    wakeEv(2_000, "w-1", "signal.raised", { kind: "review", message: "Paused: approve the plan", signal_id: "wsig-1" }),
    wakeEv(3_000, "w-1", "turn.completed", { excerpt: null }),
    wakeEv(4_000, "w-2", "turn.started", { by_agent: true }),
    wakeEv(5_000, "w-2", "turn.completed", { excerpt: null }),
  ]);
  const wallW1 = await getWall();
  assert(
    wallW1.attention.some((a: any) => a.project === "wake-test" && a.kind === "review"),
    "a turn an agent started leaves the session's signal up",
  );
  await sendEvents([wakeEv(6_000, "w-3", "turn.started", {})]);
  const wallW2 = await getWall();
  assert(
    !wallW2.attention.some((a: any) => a.project === "wake-test" && a.kind === "review"),
    "the owner's next prompt clears the signal",
  );
  console.log("[verify-m2] PASS: agent-started turns keep signals; the owner's prompt clears them");

  console.log("\n[verify-m2] ALL CHECKS PASSED!");
}

await main();
