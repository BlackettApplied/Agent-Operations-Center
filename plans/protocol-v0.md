# Protocol v0: spine freeze

**Status: FROZEN v0 (additive changes OK; renames and removals go through the lead)** · 2026-11-27

"Frozen" means the lanes build against this. Additive changes are fine; renames or removals go through the lead.

## 1. Where normalization happens

```
agent hook ─▶ aoc emit ─▶ SQLite hook_inbox ─▶ aoc run (daemon): normalize + correlate ─▶ SQLite outbox ─▶ HTTPS batch ─▶ server: validate → events → projection → SSE
```

- **`aoc emit`** stays dumb and fast. It reads hook stdin, keeps the allowlisted fields, and computes **local-only correlation hashes** (`sha256(tool_name + "\0" + command_or_input)`). It inserts one `hook_inbox` row and exits 0. Raw `tool_input` and `tool_response` never leave this step. `prompt` and `last_assistant_message` leave only as one capped, scrubbed line in `session.context` (owner opt-in, 2026-11-28: the wall is personal).
- **The daemon adapter** turns inbox rows into envelope events and does the correlation that needs local-only data (PermissionRequest → tool_use_id). It holds a small per-session state table.
- **The server** owns interpretation: state, clear rules, ages, and evidence.

## 2. Envelope (wire, JSON)

```jsonc
{
  "v": 1,
  "event_id": "uuidv7",          // stable across retries; dedupe key with the registration
  "stream_id": "uuid",           // new on local state reset
  "seq": 143,                    // per stream, durable events only
  "occurred_at": "RFC3339 UTC",  // observer clock (server also stamps received_at)
  "type": "turn.started",
  "source": { "kind": "agent_hook|observer|signal|system", "provider": "claude_code|codex|null",
              "provider_version": "2.1.330", "adapter_version": "0.1.0" },
  "session": { "provider": "claude_code", "id": "provider-session-id" } | null,
  "turn_id": "prompt_id | codex turn_id" | null,
  "payload": { ... }             // per type, below
}
```

The machine identity comes **only** from the authenticated registration.

## 3. Event types (v0)

| Type | Payload (beyond envelope) | Claude source | Codex source |
|---|---|---|---|
| `observer.started` | `observer_version`, `os`, `arch` | daemon | daemon |
| `observer.gap` | `dropped_count`, `reason` (`inbox_busy`/`outbox_full`/`reset`), `since` | emit counter / outbox cap | same |
| `session.started` | `project` (repo name), `branch?`, `host_app` (`cli`/`vscode`/`unknown`), `source` (`startup`/`resume`/...) | SessionStart (+ `CLAUDE_CODE_ENTRYPOINT`); or `source: observed` for a running session found in `~/.claude/sessions` before any hook (`claude -p` entries are skipped) | SessionStart |
| `session.ended` | `reason` | SessionEnd; or `reason: process_exited` when the observer sees the agent process gone without one | *(none; server ages it)* |
| `turn.started` | — | UserPromptSubmit | UserPromptSubmit |
| `turn.completed` | `excerpt?` (null until the M4 opt-in) | Stop | Stop (`notify` only as corroboration, never a second authority) |
| `turn.failed` | `reason?` | StopFailure | — |
| `turn.interrupted` | — | — | Interrupt |
| `tool.started` | `tool_use_id`, `tool_label` (normalized: `Bash`/`Edit`/`Read`/`Agent`/`apply_patch`/...) | PreToolUse | PreToolUse |
| `tool.completed` / `tool.failed` | `tool_use_id`, `duration_ms?` | PostToolUse / PostToolUseFailure | PostToolUse |
| `tool.batch_completed` | `tool_use_ids[]` | PostToolBatch (catches denied permissions) | — |
| `permission.requested` | `tool_label`, `tool_use_id?`, `correlation`: `exact`/`matched_pre_tool`/`ambiguous` | PermissionRequest + latest unmatched PreToolUse with the same hash | same; **duplicate identical requests dedupe on the hash** |
| `subagent.started` / `subagent.completed` | `agent_id`, `agent_type` | SubagentStart/Stop | SubagentStart/Stop |
| `signal.raised` | `kind` (`playtest`/`review`/`auth`/`input`), `message` (≤240 chars), `signal_id` | `aoc signal --needs` | same |
| `signal.cleared` | `scope: "session"` | `aoc signal --clear` | same |

## 4. Snapshot (`POST /api/v1/telemetry/snapshot`, about 10 s)

```jsonc
{ "v":1, "stream_id":"…", "reconciled_through_seq":143, "taken_at":"…",
  "heartbeat": { "uptime_s":…, "observer_version":"…" },
  "metrics": { "cpu_pct":…, "mem_used_mb":…, "mem_total_mb":…, "disk_free_mb":… } | null,  // M2
  "coverage": [ { "provider":"claude_code", "hooks_installed":true, "last_event_at":"…", "inbox_dropped":0 } ],
  "sessions": { "complete": false, "items": [ { "provider":"…", "id":"…", "last_event_at":"…" } ] },
  "outbox": { "depth": 12, "dropped_total": 0 },
  "rustdesk_id": "123456789" }   // optional: what the local RustDesk reports (`--get-id`)
```

`coverage[].inbox_dropped` counts hook events that provider lost to a busy inbox, and only while its latest drop is under 24 h old. `rustdesk_id` fills the machine's RustDesk ID on the wall when the owner hasn't entered one; an owner-entered ID wins.

`sessions.complete=false` is the v0 default, and **an incomplete snapshot never ends a session**. Snapshots are latest-only; they are not stored as history.

## 5. Server clear rules (M1 minimum condition lifecycle)

| Condition | Raised by | Cleared by (first wins) |
|---|---|---|
| **Needs you · permission** `cond = (session, turn, tool_use_id \| hash)` | `permission.requested` | `tool.completed/failed` for that tool · `tool.batch_completed` containing it · `turn.completed/failed/interrupted` · next `turn.started` · `session.ended`. When cleared by turn end, the outcome is *unknown*, never *approved*. |
| **Needs you · signal** `cond = (session, signal_id)` | `signal.raised` | `signal.cleared` (session scope) · next `turn.started` in that session · `session.ended` |
| **Your move** `cond = (session, turn)` | `turn.completed` | next `turn.started` · `session.ended` · aging: after 8 h with no events it collapses to *idle* (Codex has no SessionEnd) |
| **Working** (not attention) | `turn.started` | turn end events |
| Machine stale / unreachable | no snapshot for 30 s / 60 s, by server receipt time | the next snapshot |

Non-regression: a condition stores the highest `(stream_id, seq)` that touched it. An event older than the resolving event never reopens it.

## 6. `aoc signal`: resolving the session

1. Walk the process ancestry to the **nearest** `claude`/`codex` process.
2. Use the env var belonging to that provider: `CLAUDE_CODE_SESSION_ID`, or `CODEX_THREAD_ID` / `CODEX_SESSION_ID`.
3. Nested agents inherit each other's vars, so never choose by env var alone when both are present.
4. If neither works, raise a machine-scoped signal with `session: null`.

## 7. Hook registration (installer)

- **Claude:** append one AOC-owned group per event to `~/.claude/settings.json`. Command on Unix: `"$HOME/.aoc/bin/aoc" emit --provider claude --event X`. On **Windows the command runs under Git Bash**: `"C:/Users/<u>/.aoc/bin/aoc.exe" emit --provider claude --event X`.
- **Codex:** append one AOC-owned group per event to `$CODEX_HOME/hooks.json`, as **BOM-free UTF-8**. On **Windows the command runs under PowerShell**: `& "C:\Users\<u>\.aoc\bin\aoc.exe" emit --provider codex --event X`. New hooks go through Codex's normal trust review; we never write trust hashes. Leave `notify` untouched.
- Deduplicate by normalized command. Preserve all other groups, their order, and unknown fields. Removal deletes only AOC-owned entries.

## 8. Dashboard view-model + SSE DTOs

**Normative: [design/wall-v0-viewmodel.md](design/wall-v0-viewmodel.md)** (`WallSnapshot`, `Header`, `SessionRow`, `AttentionItem`, `Machine`, `CoverageGap`, `Evidence`, `Fact`), defined in `crates/protocol` and exported by ts-rs with camelCase field names. The reference rendering is [design/wall-v0.html](design/wall-v0.html).

Lead answers to the view-model questions:
1. **Add `alsoOpen: u32`** to `AttentionItem` (the count of other open items on the same session; the wall may show "+1").
2. **Keep `status: "open" | "stale"`.** Fable designs the stale treatment before M3.
3. **Keep `activity`** (optional, M1). The projection fills it from per-session event counts in 30 s buckets.
4. **Folding *Working* into a count** when *Needs you* overflows is client-only. No fields needed.

SSE (`GET /api/v1/stream`): event `snapshot` (a full `WallSnapshot`) on every projection change, coalesced to at most about 4/s, plus a `heartbeat` `{serverTime, seq}` every 2 s. The client treats 5 s of silence as *stream dropped*. A changed `streamId` means take the next snapshot whole. Patches and cursor recovery wait for M3.

## 9. Storage

**Postgres core (Drizzle), about 8 tables:** `users`, `web_sessions`, `enrollment_requests` (challenge inline), `observer_registrations` (pubkey, fingerprint, status), `machines` (alias, os, rustdesk_id, connectivity and last_snapshot columns, latest snapshot JSONB), `agent_sessions` (provider + provider_session_id unique per machine, projected state columns, evidence JSONB), `telemetry_events` (unique `(registration_id, event_id)`, received_at, JSONB envelope), `conditions` (attention items: id, session, kind, tier, status, since, resolved_at, resolved_by_event, high-water `(stream_id, seq)`).

**Observer SQLite (one file, WAL):** `hook_inbox(id, received_at, provider, event, fields_json, corr_hash)` written by `aoc emit` · `adapter_state(provider, session_id, json)` for correlation · `outbox(event_id PK, stream_id, seq, type, body, durable, created_at, attempts, next_attempt_at)` with a size cap · `meta(k, v)` holding installation_id, stream_id, next_seq, registration_id, dropped counters. Keys live in a separate 0600 file.

RustDesk URI: **`rustdesk://<id>`** (owner link test 2026-11-27: both `rustdesk://<id>` and `rustdesk://connection/new/<id>` launched correctly from the wall browser on the Mac console; the shorter form wins). The copy-ID fallback stays.

**→ FROZEN for M0 lanes, 2026-11-27.**

## 10. M2 additive changes (2026-11-28)

All additive and serde-defaulted, so an M1 observer and server keep working.

- **`HostApp::Desktop`**: the provider's own desktop app (Codex app).
- **`session.started.attended: bool | null`**: `false` marks a headless run. Claude: `CLAUDE_CODE_ENTRYPOINT=sdk-*` or `CLAUDE_CODE_SESSION_ATTENDED=0`. Codex: `codex exec`. `null` means unknown and is treated as attended. `source: "observed"` marks a `session.started` the adapter synthesized on first sighting of a session that started before AOC was watching.
- **Headless clear rules (amends §5 for `attended = false`):**
  - `turn.completed` raises no *Your move*.
  - On `session.ended`, open signals are **re-homed to machine scope**. They then clear on a machine-scope `signal.cleared` or after 8 h.
  - The session row stays in `sessions[]` as **`state: "finished"`** with `endedAt` for 10 min, then drops. Finished rows are not counted in `sessionCount` or any tier count.
  - Interactive sessions are unchanged.
- **View `SessionRow`:** adds `attended` (default true), `hostApp`, and `endedAt`.
- **View `Machine`:** adds `metrics {cpuPct (whole %), memUsedMb, memTotalMb, diskFreeMb, at}`, `coverage[] {provider, hooksInstalled, lastEventAt, inboxDropped}` (from the latest observer snapshot), and `observerVersion`.
- **`session.background {items: [{kind, count, oldest_started_at?}]}`** (observer-sourced, session-scoped; full replacement, sent only when it changes). It reports what a session is still running: agent CLIs it started (`agy`, `codex`, `claude`, `gemini`, ...; top-most only), Claude Bash-tool background shells that run no agent (`shell`), such shells running a dev server or watcher (`server`: `npm run dev`, `vite`, `--watch`, `tail -f`, `docker compose up`, ...; classified on the machine from local command lines, which never leave it), open subagents (`subagent`), and from Claude's own `Stop` inventory (`background_tasks`, `session_crons`) background `workflow`s, unknown background work (`task`) and scheduled wakeups (`cron`). The `Stop` inventory is classified in `aoc emit` (commands are never kept) and adds what the process walk can't see; for shells and agent CLIs the walk wins while the agent process is alive. A wake-up prompt's `<task-id>` retires that task early. The observer finds the session's agent process from its hooks (nearest non-shell ancestor of `aoc emit`), walks its children every 5 s (while those walks are slow, it rests up to a minute after each) and right after a turn ends, and sends only kinds and counts. Server rules:
  - Never creates a session; ignored once the session ended. An older report than the stored one is ignored.
  - **Busy** = any agent CLI, subagent or `shell` (Claude is notified when a background shell exits, so a build or test run is work it waits on). `workflow` and `task` are busy too. `server` (never ends on its own) and `cron` (a scheduled wakeup) are not. Label: "waiting on 1 background shell", or "1 dev server running" / "wakeup scheduled" when only those are left. A busy session with no turn open is `working` since it became busy, and its *Your move* is hidden from `attention[]` and the counts.
  - When busy drains with no new turn, the open *Your move* restarts its `since` at that moment.
  - `SessionRow.activityLabel` carries the summary (e.g. "waiting on 3 agy agents"), and the session evidence gets a `background` item with the oldest start as a duration. While a turn runs, shells, servers and subagents are left out of the label.
- **`session.context {title?, prompt?, last_message?}`** (observer-sourced, session-scoped; sent when any field changes; `null` = keep the stored value). What a session is about, one line each, capped (title 120, prompt 200, message 240 chars). `title` is the agent's own: Claude's `ai-title` / `custom-title` (rename) record from the transcript (`transcript_path` from hooks, else `~/.claude/projects/*/<session>.jsonl`), or the Codex thread `name`/`title` from `~/.codex/state_*.sqlite` (read-only). `prompt` is the latest `UserPromptSubmit` (wake-up `<task-notification>` prompts skipped); `last_message` is the first paragraph of `Stop.last_assistant_message`. Never creates a session; kept for finished rows. `SessionRow.topic` = title, else the first prompt; `lastPrompt`, `lastMessage` ride along. The wall shows the topic next to the project and, between turns, the last message on the evidence line; hover shows both.
- **`session.context.org`**: the GitHub organization of the session's folder, from the `origin` remote in its `.git/config`; for a plain folder of repositories, the one they all share. `null` = keep the stored value; a thread that never reported one takes it from a thread in a folder of the same name. The owner's `workspace_names` (by organization, or by folder name, which wins) turn it into `SessionRow.workspace`, which `aoc threads` filters by. Owner session only: `GET` and `PUT /api/v1/admin/workspaces {kind: "org" | "folder", key, name | null}`.
- **Messages (snapshot, both ways).** With messages on, a snapshot carries `message_results: [{id, delivered, error?}]`, empty when there is nothing to report; its absence means messages are off there and none are handed over. The reply's `messages: [{id, session, text}]` are the ones waiting for that machine, at most 20. One without a result is handed over again after 60 s, so the observer remembers the ids it delivered. An agent's message fails after 24 h, one of AOC's own after 10 minutes. The observer writes `text` to the session's Claude Code inbox (`CLAUDE_CODE_MESSAGING_SOCKET`), whose address and token never leave the machine.
- **`metrics.disks: [{name, free_mb, total_mb}]`**: every fixed drive of 50 GB or more. `disk_free_mb` stays the drive AOC's data is on.
- **Fleet requests** (`POST`, signed like telemetry, machines only): `/api/v1/fleet/machines`, `/fleet/threads {session, all}`, `/fleet/messages {from, to, text}`, `/fleet/messages/status {id}`, `/fleet/task {session, project?, task?}` (labels the caller's own session, `SessionRow.label`; without a project it only reads) and `/fleet/find {session, text}` (every word must match a title, label, folder, prompt or message; searches stored `session.context` events, so closed threads are found too; the caller's own is left out). `to` is a short id, a title or label, or part of one, and the sender's own workspace wins a tie. A refusal is `{error, message, matches}`; `matches` lists the candidates when a name is ambiguous. A text holds up to 8,000 characters, and a session may send 30 messages an hour.
- **`session.started.parent: SessionRef | null`**: the session that launched this run, from inherited agent env (`CLAUDE_CODE_SESSION_ID` in a Codex run, `CODEX_THREAD_ID` in a Claude run; same-provider only when the id differs from the run's own). Claude gives its hooks its own session id, so for a headless Claude run (`attended = false`) started by Claude, the observer reads that one variable from the environment the run's process was started with. While the session at the top of the chain is live on the wall, the child is listed in its parent's `SessionRow.agents` (nested to any depth, finished runs included for their 10 min): left out of `sessions[]` and the counts, and its *Your move* is hidden (the parent's background label already counts it). *Needs you* from a child still shows. A lead whose turn is over counts as `working`, with its *Your move* hidden, while one of its runs works. A session with `attended = true` is never nested. When the lead ends, the child shows normally.
- **Human-input tools (server rule, no wire change):** a `tool.started` for Claude's `AskUserQuestion` ("Question for you") or `ExitPlanMode` ("Plan ready for review") in an attended session raises *Needs you* (`kind: input`, key `question:<session>:tid:<tool_use_id>`). It clears when that tool completes or fails, or when the turn ends.
