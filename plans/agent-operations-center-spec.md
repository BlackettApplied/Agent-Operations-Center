# Agent Operations Center

**Product and engineering specification**  
Version 0.1 · November 27, 2026 · Proposed implementation baseline

## 1. Purpose

Agent Operations Center provides a real-time, consolidated view of development machines and the AI coding agents working on them. It lets a developer understand what is happening across their entire development environment without repeatedly connecting to individual computers.

The product does not manage, host, or orchestrate coding agents. Developers continue using their existing local workflows: VS Code, native terminals, Claude Code, Codex, local build tools, debuggers, and RustDesk. The observer reports activity without taking ownership of those workflows.

This is especially useful for development that requires direct human participation: game-client playtesting, graphics inspection, local builds, hardware access, authentication, operating-system dialogs, and local configuration. The human is a participant in the development team, not simply its supervisor.

> **Centralize awareness, not execution.**

The product should eliminate the need to check every machine manually, not the need to interact with a machine when human participation is valuable.

### 1.1 Questions the product must answer

1. Which machines are online, offline, or unreachable?
2. What projects and agent sessions are active on each machine?
3. Is work progressing, building, testing, or waiting on something?
4. Does an agent or the operating system need my attention?
5. How long has it been since the last agent turn, meaningful activity, or subprocess activity?
6. Which machine should I connect to next?
7. Can I launch my existing remote desktop client directly from that machine's dashboard entry?

### 1.2 Design principles

- **Machine-first:** A machine is the primary operational unit; it can host multiple projects, sessions, and background processes.
- **Passive integration:** Observe existing agent and system activity rather than intercepting prompts or requiring a custom launcher.
- **Outbound-only:** Observers initiate all network connections. The server cannot send operational commands, execute code, or initiate a connection to an observer. (§2.2 lists the owner's exceptions.)
- **Minimal setup:** Install the observer, provide the server URL, and approve its registration in the dashboard. No manually copied enrollment token is required.
- **Facts before inference:** Collect observable signals and distinguish confirmed events from inferred states.
- **Attention-first:** Present the items requiring human participation prominently; healthy activity should be easy to ignore.
- **Local privacy:** Minimize, filter, and sanitize information on the originating machine before transmission.
- **Deployment independence:** Support self-hosted installations on Unraid, ordinary Docker hosts, private networks, and cloud infrastructure.
- **No mandatory AI processing:** Deterministic hooks, telemetry, and state rules power the initial release. Do not require another model to summarize or interpret agent activity.

## 2. Scope

### 2.1 Initial product

- A cross-platform Rust observer for Windows, macOS, and Linux.
- A central Bun server with a PostgreSQL database.
- A React web dashboard with responsive desktop and mobile layouts.
- Dashboard-driven observer enrollment, approval, rejection, and revocation.
- Machine inventory, heartbeats, health metrics, and relevant process telemetry.
- Claude Code and Codex session adapters, subject to validation against actual installed versions.
- Session history, short optional activity excerpts, subagent and subprocess visibility where supported.
- An attention queue, state-transition notifications within the dashboard, and evidence-based stall detection.
- System attention indicators, starting with reliable, non-invasive signals; experimental UAC and desktop-dialog detection as separate capability-gated work.
- RustDesk connection shortcuts.
- Durable local event buffering and reconnection recovery.
- Docker-based deployment and an authenticated administrative interface.

### 2.2 Explicit non-goals

The application is not a remote terminal, file manager, editor, agent chat interface, prompt submission service, task scheduler, remote execution framework, agent orchestrator, or remote desktop implementation. It does not synchronize conversations between machines, move development credentials, manage AWS logins, or approve local operating-system prompts.

Do not add these features through a generic remote command channel disguised as configuration, diagnostics, or maintenance.

**Owner exception (2026-12-02): Backplane Exchange consultation answers.** The AOC may forward the owner's answer to a Backplane Exchange consultation to Exchange, and nothing else. The exception is deliberately narrow:

- **One fixed route.** `POST /api/v1/exchange/consultations/:id/answer`, owner session only, forwarded to Exchange's decision endpoint with the AOC's consult credential. Its method, path and body shape (`choice`, `guidance`, `defer` and `revision`, after Exchange spec 02 §5.2) are fixed and validated, and only a consultation id (a UUID) this server is showing can be forwarded. It is not a proxy; no other Exchange endpoint is reachable through the AOC, and a test enumerates that.
- **No command channel to machines.** An answer goes to Exchange only. Nothing travels from the AOC to any machine, observer or agent.
- **No request state.** The AOC holds open consultations in server memory to display and notify, and writes none of them, nor any request, to its database.
- **Backplane stays optional.** With Exchange not configured the AOC behaves exactly as before; with Exchange unreachable the wall is unaffected.

**Owner exception (2026-12-29): messages to agents.** The AOC may put a text message in the inbox of a Claude Code session on one of the owner's machines. This is the first step of a wider change the owner has approved: AOC acting on their machines through a short list of fixed actions. Each action is added on its own, never as a general command channel.

- **Text only.** A machine is handed a session id and a text, and writes that text to that session's own local inbox. It runs nothing and opens no listener; messages ride on the reply to the heartbeat the observer already sends.
- **Off by default, per machine.** The owner runs `aoc messages on` at each machine. A machine that hasn't is never handed one.
- **From the owner's own agents, or one of three fixed notes.** A sender signs with an approved machine's key. AOC itself only warns about low disk space, points out almost full memory and checks in on quiet threads.
- **Not the owner's voice.** Claude Code treats a message as coming from another session, so it can't approve a tool or answer a prompt.
- **In plain sight.** The wall lists the last day's messages with their outcomes, newest first, up to 50.
- **The inbox's address stays on its machine.** The server never sees a session's socket path or token.

### 2.3 Future possibilities

- Optional native desktop application using Tauri or another lightweight wrapper around the existing React UI. A native application is **not part of the initial product**.
- Menu-bar/tray status, native notifications, startup at login, and OS-specific RustDesk launching.
- Browser push notifications or installable PWA capabilities if justified by actual workflow.
- Additional coding agents, VS Code/Copilot integrations, and provider-specific capabilities.
- Historical trends, recurring failure analysis, more sophisticated state inference, configurable notification delivery, and multi-user/team deployments.
- Optional hardware-backed observer keys and attestation where supported.
- Shared instrumentation libraries with Backplane, without requiring either product to depend on the other.

## 3. System architecture

```mermaid
flowchart TD
    subgraph Dev[Development machines]
        W[Windows observer]
        M[macOS observer]
        L[Linux observer]
    end
    subgraph Host[Central server - Unraid / Docker / cloud]
        API[Bun + Hono API]
        S[Event ingestion and state engine]
        P[(PostgreSQL)]
        UI[React dashboard]
        API --> S
        S --> P
        API --> P
        API --> UI
    end
    W -->|Outbound HTTPS| API
    M -->|Outbound HTTPS| API
    L -->|Outbound HTTPS| API
    B[Browser on command console] -->|HTTPS + live event stream| API
    B -. Local URI handler .-> R[RustDesk client]
    R -. Existing remote desktop connection .-> Dev
```

The observer and RustDesk are entirely independent. The dashboard's RustDesk shortcut launches the user's existing client; no screen or remote-control traffic passes through the Operations Center server.

The central API acknowledges telemetry, enrollment status, and delivery results on observer-initiated requests. It never sends commands, scripts, executable payloads, shell arguments, or instructions for an observer to carry out. The dashboard connects separately to the central server to read data and administer enrollment.

### 3.1 Technology choices

| Component | Technology |
|---|---|
| Observer and platform adapters | Rust |
| Durable local outbox | SQLite |
| Central runtime and API | Bun + Hono (TypeScript) |
| Database | PostgreSQL |
| Schema and migrations | Drizzle ORM + SQL migrations |
| Dashboard | React + TypeScript + Vite |
| Live dashboard updates | Server-Sent Events (SSE) |
| Observer transport | HTTPS + versioned JSON |
| Deployment | Docker Compose, compatible with Unraid |
| Source control and builds | Git monorepo + GitHub Actions |
| Remote desktop | Existing RustDesk installation |
| Optional future desktop client | Tauri, to be revisited |

A standalone React application is sufficient: there is no SEO or server-rendering requirement. Build the UI into static assets and serve them from the same origin as the central API. The initial deployment should consist of one application service and one PostgreSQL service (or an existing compatible external PostgreSQL instance). A reverse proxy can terminate TLS. No Kafka, Redis, distributed queue, Kubernetes, or separate worker service is required for the initial scale.

## 4. Observer

### 4.1 Installation and lifecycle

The initial observer configuration should contain only the server URL, for example:

```shell
observer install --server https://ops.example.com
```

The command is illustrative; the installer must support a documented equivalent on each supported OS. Installation creates a persistent local identity, configures startup, and initiates registration. The operator approves the machine from the dashboard. The observer should operate without continuing manual configuration after approval.

Support status, uninstall, and an explicit re-enrollment/reset operation. Preserve identity across normal upgrades and restarts. Uninstall should offer to remove its own hook entries, local queue, and credentials without disturbing unrelated agent configuration. Moving to a different server requires explicit re-enrollment rather than silently reusing a registration.

- Windows: start automatically in the appropriate user session or service context. Use a minimal per-user companion only if needed to see interactive-session signals; avoid privileged service installation by default.
- macOS: start automatically using a suitable launch agent or equivalent; do not require Full Disk Access or Accessibility permissions for basic functionality.
- Linux: use a systemd user service where available, with a documented alternative for headless machines or systems without systemd.

System-wide inventory or multi-user observation may require platform-specific permissions or separate collectors; do not assume one process can see every user's sessions. Expose partial coverage rather than requesting blanket privileges. No inbound TCP/UDP listener is permitted. Local hook IPC, if used, must be restricted to the local user (named pipe, Unix socket, or equivalent); provide a local executable fallback for hook emitters.

### 4.2 Observer responsibilities

- Persistent machine identity, enrollment and request authentication.
- Hardware/OS capability discovery and startup inventory.
- Periodic heartbeats, resource metrics, and relevant process samples.
- Discovery of supported agent integrations and local hook configuration.
- Normalization of agent events into the shared protocol.
- Filtering and sanitization of all outgoing data.
- Durable queueing and delivery retry for significant events.
- Opportunistic local reconciliation of active sessions/processes after restart.
- Reporting capability availability and collector errors without exposing sensitive contents.

The observer reports factual signals. The central server owns the interpretation of whether a session is working, waiting, or potentially stalled. The observer may locally classify a concrete OS event or identify a compiler, but should not need to duplicate the central state engine.

### 4.3 Machine identity and inventory

Assign each installation a random persistent installation ID and a cryptographic keypair. Collect a minimal inventory: hostname/display name, OS/version, CPU architecture, CPU count, total RAM, available GPU metadata, observer version, enabled capabilities, and optional RustDesk ID. Collect no hardware serial numbers, MAC addresses, raw machine IDs, environment variables, or filesystem inventory by default.

A stable machine fingerprint, if implemented, should be a locally derived, server-scoped identifier based on suitable platform identifiers, sent only as a non-secret hint for duplicate detection and operator verification. It must not act as an authentication credential. Changes in hardware or OS identifiers should not invalidate a healthy registration automatically. Use the registered public key's fingerprint as the authoritative cryptographic identity of that observer installation.

### 4.4 Sampling and reporting defaults

| Signal | Initial frequency | Durability |
|---|---|---|
| Agent lifecycle / explicit attention | Immediately | Durable |
| OS attention transition | Immediately | Durable |
| Observer heartbeat | 10 seconds | Latest only |
| CPU, RAM, available GPU metrics | 10 seconds | Transient |
| Relevant process activity | 5–10 seconds | Transient; important lifecycle events durable |
| Disk utilization | 60 seconds | Transient |
| Hardware inventory / capabilities | Startup or change | Latest snapshot |
| Session reconciliation snapshot | Startup, reconnect, and periodically | Latest snapshot |

These are proposed starting values, not performance guarantees. Batch routine metrics, stagger collection across machines, and use exponential backoff with jitter when the server is unreachable. Avoid expensive process scans at sub-second intervals. Limit overhead so the observer does not interfere with builds or game-client testing. Measure CPU, memory, disk, and network consumption on representative Windows, macOS, and Linux hosts.

### 4.5 Local reliability

Use a small SQLite outbox for durable events. Store stable event IDs, the stream/installation identity, sequence, timestamps, sanitized payload, and retry state. Use transactions when enqueueing events. Delete acknowledged events only after the central server has committed them; retry ambiguous network failures using the same event IDs.

Routine resource samples may be dropped or coalesced during outages; significant session, permission, error, and attention transitions should survive restarts. Configure a bounded queue, retention period, and disk limit; never silently exhaust disk space. If the limit is reached, prioritize important events and report a telemetry gap when connectivity resumes. Queue storage is sensitive operational data: restrict access, do not retain raw transcripts, and document cleanup.

On reconnect, resend durable events in bounded batches and provide a current snapshot. The server must distinguish historical events from present state so an old approval request does not incorrectly re-open an already resolved alert.

## 5. Observer enrollment and security

### 5.1 Goals

The owner should be able to install an observer by supplying a server URL and then approve it visually from the dashboard. Unknown internet clients must not be able to submit trusted telemetry merely because they know the server address.

A public registration endpoint inevitably receives some unauthenticated requests. The design must bound, rate-limit, and isolate those requests from approved machine records and the telemetry pipeline. Only approved, cryptographically authenticated installations can submit telemetry.

### 5.2 Identity model

Use an asymmetric keypair (proposed: Ed25519) generated locally by the observer on first startup. The private key never leaves the machine. The observer presents its public key and proves possession during enrollment. Approval creates a unique server-issued registration ID and binds it to that public key, its key fingerprint, and the machine record.

The registration ID is a public identifier, not a reusable bearer secret. The approved observer authenticates subsequent requests with signatures generated by its private key. This fulfills the registration-key concept without requiring a shared secret to be transmitted or stored on both sides.

The key fingerprint identifies a particular installation, not necessarily a tamper-proof physical computer. A stolen or cloned software private key can impersonate that installation. Secure local storage, revocation, and future optional TPM/Secure Enclave-backed keys address this risk more directly than hardware fingerprinting alone.

### 5.3 Enrollment workflow

```mermaid
sequenceDiagram
    participant O as Observer
    participant S as Central server
    participant D as Owner dashboard
    O->>O: Generate installation ID and keypair
    O->>S: Request enrollment challenge
    S-->>O: Expiring challenge
    O->>S: Signed registration request + public key + minimal inventory
    S->>S: Verify proof of possession, rate limits, pending request
    S-->>O: Pending ID + verification code
    O->>O: Display verification code and key fingerprint locally
    D->>S: Read pending registrations
    S-->>D: Pending request + code + fingerprint + inventory
    D->>D: Compare code/fingerprint with intended machine
    D->>S: Approve pending ID and exact public key
    S->>S: Create machine and key-bound registration
    O->>S: Signed enrollment status poll
    S-->>O: Approved + registration ID
    O->>O: Persist registration
    O->>S: Authenticated inventory, heartbeat, and telemetry
```

Detailed requirements:

1. Generate a persistent random installation ID and keypair locally. Store the private key using OS-protected credential storage where practical, or tightly permissioned local storage otherwise. Do not print or transmit it.
2. Connect to the configured HTTPS server, verifying the server certificate and hostname. A private CA may be configured explicitly; do not disable certificate verification to simplify installation.
3. Obtain a short-lived server challenge. Sign a versioned enrollment message containing the challenge, server identity/audience, installation ID, public key, and minimal inventory. Validate the message and consume the challenge on the server.
4. Create a bounded pending registration record keyed to the installation and exact public key. Return a pending request ID and a short verification code (plus expiry). Repeat submissions for that identity should be idempotent and must not create a flood of duplicate rows.
5. Display the pending code and key fingerprint on the observer's local installer/status output. In headless mode, make them available through a local `observer status` command. The code is a human verification aid, not a credential or sufficient authorization.
6. The dashboard shows a **Pending Machines** page and a pending-count indicator. Each request shows the claimed machine name, OS, observer version, first-seen time, expiry, key fingerprint, and verification code. Clearly mark self-reported identity as unverified until approval.
7. An authenticated owner compares the verification code or fingerprint against the machine they intended to enroll (e.g. in their current RustDesk/terminal session). They then approve or reject the request. Do not auto-approve by hostname, source IP, or machine fingerprint; those values can be spoofed.
8. Approval atomically creates or explicitly associates an approved machine record, generates a random registration ID, binds the approved public key, and records the approving user and timestamp. The approval must refer to the precise pending request and immutable key fingerprint, preventing a key-swap race.
9. The observer polls the enrollment endpoint using proof of possession for the same key. It receives status and its registration ID after approval, persists it, and begins normal telemetry transmission. There are no inbound callbacks to the machine and no manually copied secret.
10. Rejected or expired requests cannot submit telemetry. The observer backs off and displays the state. An explicit local retry is required after rejection; expired requests may be retried with bounded backoff and fresh challenges. A revoked installation must require deliberate local re-enrollment and a fresh dashboard approval, not automatically regain access.

### 5.4 Authenticated telemetry

Use TLS in addition to application-layer authentication. An approved observer signs each request with its registered private key. Use a reviewed signing format, preferably an established standard such as HTTP Message Signatures (RFC 9421) with Content-Digest (RFC 9530), rather than inventing ambiguous canonicalization. The exact interoperability profile must be fixed in the protocol specification before implementation.

Cover the registration ID/key ID, method, target/path and relevant query, request body digest, server audience/authority, timestamp, and unique nonce or equivalent replay-protection fields. The server checks the signature against the registered public key, confirms registration status and audience, checks the freshness window, and enforces nonce uniqueness for that registration within the window. Use shared transactional replay tracking (PostgreSQL is sufficient initially). Retries use a new signed request/nonce but retain original durable event IDs.

The authenticated registration determines the allowed machine identity; the server must not trust an arbitrary machine ID inside the payload. Reject cross-machine writes, unapproved or revoked identities, malformed signatures, expired requests, oversize bodies, unsupported schema versions, and replayed requests. Allow explicit clock-skew recovery guidance; never turn off freshness verification as a workaround.

Separate observer permissions from dashboard permissions. Observer credentials grant only enrollment-status access and telemetry writes for their own registration; they do not grant administrative, cross-machine read, or database access.

### 5.5 Protection of public deployments

- The central **API and dashboard**, not PostgreSQL, are exposed through the configured URL. PostgreSQL should remain on an internal network with no public listener.
- Require owner authentication before enrollment approval, history access, configuration changes, or RustDesk metadata access. Support a secure first-run owner bootstrap, preferably through a locally supplied initial secret or CLI; never ship a default shared password or leave an unattended public setup route open.
- Use secure HTTP-only session cookies, appropriate SameSite settings, CSRF protection for state-changing dashboard requests, and login rate limits. Use established authentication/password hashing libraries; do not implement cryptographic primitives from scratch.
- Rate-limit the pre-enrollment challenge, registration, and status routes by source and claimed identity, with a global pending-request cap, short expiry (e.g. 15 minutes), small bounded request bodies, and automated cleanup. Limit polling and add backoff. Allow the owner to disable or temporarily open enrollment from the dashboard without interrupting approved observers.
- Enforce authenticated per-registration quotas, payload sizes, batch limits, schema checks, and database timeouts for telemetry. Reject unknown and revoked registrations before processing event contents. Keep rejected data out of operational tables and avoid logging full payloads.
- Record security events and administrative actions with bounded retention; expose aggregate rejection/rate-limit counters. No unauthenticated client can raise an actual operational attention item; pending requests are presented separately and aggregated to avoid alert flooding.
- Treat all observer-reported text and metadata as untrusted, even after authentication. Escape content when rendering; no HTML, shell expansion, arbitrary URL execution, or script execution from telemetry. Authentication establishes origin, not truthfulness or safety of content.
- Prefer private-network/VPN deployments when possible. A public endpoint also needs reverse-proxy rate limiting and infrastructure-level abuse protection. Application-level enrollment cannot eliminate denial-of-service risk.

### 5.6 Lifecycle and administrative controls

| State | Meaning | Telemetry allowed |
|---|---|---|
| Pending | Proof-of-possession verified; awaiting human approval | No |
| Approved | Registration is bound to an approved public key | Yes, signed and scoped |
| Rejected | Owner declined enrollment | No |
| Expired | Approval window elapsed | No |
| Revoked | Previously approved key is disabled | No |

Support listing pending and approved installations, rejecting pending requests, revoking compromised/lost installations, and explicitly enrolling replacements. Preserve historical records after revocation unless the owner requests deletion. Re-enrollment or key replacement requires a fresh approved key; do not silently replace a registered public key based on a hostname or hardware fingerprint. Detect suspicious duplicated identities/sequence streams where practical; do not claim this proves cloning or compromise.

No server-to-observer update or command mechanism is included. Observer software updates are installed through trusted release packages by the local operator or existing system management tooling.

## 6. Agent integrations

### 6.1 Adapter model

Implement adapters that translate provider-specific lifecycle signals into a versioned common event format. Begin with Claude Code and Codex. Validate CLI and VS Code extension coverage separately; a provider's CLI hooks may not be available in every integration or version. Record the available capabilities per adapter/installation and show missing coverage clearly.

Prefer native lifecycle hooks over scraping terminal output or wrapping the agent executable. Discover installed agents and known configuration locations, offer explicit local setup for hooks, and merge configuration without replacing existing hooks. Preserve user settings and other integrations, including Backplane hooks. Support idempotent installation, diagnostics, and removal. A hook should fail open for the agent's workflow: if the observer is unavailable, it must not prevent the agent from completing a turn. Keep hook runtime short, bounded, and asynchronous with respect to network delivery.

Local filesystem/session metadata can supplement hook coverage where permitted and validated. Avoid reading secrets or uploading whole transcript files; a local observer may extract limited, visible user-facing activity only when enabled. Do not capture hidden reasoning, keyboard input, screenshots, clipboard contents, or complete tool arguments/results.

### 6.2 Normalized events

Initial event families (not a promise that all providers expose all events):

| Family | Example event types |
|---|---|
| Machine | `machine.inventory`, `machine.heartbeat`, `machine.metrics` |
| Observer | `observer.started`, `observer.capabilities`, `observer.gap` |
| Session | `session.started`, `session.updated`, `session.ended`, `session.snapshot` |
| Turn | `turn.started`, `turn.activity`, `turn.completed`, `turn.failed` |
| Tool | `tool.started`, `tool.completed`, `tool.failed` |
| Subagent | `subagent.started`, `subagent.completed`, `subagent.failed` |
| Process | `process.started`, `process.sample`, `process.exited` |
| Attention | `attention.raised`, `attention.resolved` |
| Provider | `provider.rate_limited`, `provider.error`, `provider.recovered` |

Include provider and adapter version, provider session ID, turn ID when available, project/repository identity, timestamps, event source, capability and confidence information. Support independent sessions in the same repository, multiple worktrees, and simultaneous agents on a machine. Project association should use a safe local alias or repository name; absolute paths and remote URLs are optional and minimized.

Capture user-facing short activity excerpts, not full conversations. Prefer explicit session titles, normalized tool labels, or concise excerpts from visible assistant responses. Content collection defaults to metadata-only; the owner may opt in locally to sanitized excerpts and task titles. Enforce length caps and local redaction. Since redaction cannot guarantee that arbitrary text is secret-free, treat this feature as sensitive and optional. *Owner decision (2026-11-28): opted in fleet-wide. The wall is personal, so session titles, the latest prompt and the last reply's first paragraph are sent as one capped, scrubbed line each (`session.context`, protocol-v0 §10).*

### 6.3 Process correlation

Machine CPU activity alone is not proof that a particular agent is making progress. Associate subprocesses with sessions using the strongest available local evidence: process ancestry, process identity (PID plus start time, preventing PID reuse confusion), hook-provided invocation identifiers, and safe working-directory/repository matching where available. Use explicit evidence and a confidence level; do not attribute unrelated heavy workloads to an agent.

Track relevant compilers, build tools, test runners, game/demo clients, and child agents. Handle detached children and shared build daemons conservatively. A CPU-active compiler is evidence of ongoing work, not proof that a build is progressing normally. If a process is unassociated, show machine-level activity separately. Report process names and resource summaries rather than full command lines, arguments, or environment data.

## 7. Operating-system monitoring

### 7.1 Initial capabilities

Collect host connectivity, CPU and memory utilization, disk health/free space, uptime, GPU information when available, relevant process activity, and interactive desktop/lock state where safely accessible. Show unavailable metrics as unsupported or unknown rather than zero. Use OS-specific adapters behind a common Rust interface.

### 7.2 Human-interaction detection

Potential attention sources include:

- Agent permission or tool authorization requests.
- Explicit requests for manual review, playtesting, authentication, or configuration.
- Build/test failure, process crash, or a game client ready for a manual test.
- Low disk space and other actionable host resource conditions.
- OS elevation prompts, crash dialogs, authentication windows, restart prompts, or unexpected desktop changes when detectable.

Windows UAC is a specific engineering spike. Secure-desktop transitions, lock state, session events, and process signals may help indicate possible blocking interaction, but must not be treated as definitive UAC detection until validated. Test locked/unlocked sessions, remote sessions, secure desktop enabled, elevated/non-elevated contexts, and multiple user sessions. Do not disable UAC, access protected desktop content, capture prompt credentials, or require broad administrator rights solely for detection.

macOS and Linux desktop integration will also vary with OS permission models, desktop environments, and display servers. Start with reliable process and OS signals. Add explicit capability flags for unsupported detection and distinguish `possible_os_interaction` from a confirmed request. Do not block the release on perfect desktop-dialog detection.

## 8. Central server and database

### 8.1 Responsibilities

- Secure owner bootstrap and dashboard sessions.
- Observer enrollment, registration, proof verification, and revocation.
- Versioned telemetry ingestion and validation.
- Durable event persistence, idempotency, retention, and reconciliation.
- Current-state projections for machines, sessions, processes, and attention items.
- Deterministic interpretation of progress, completion, waiting, failure, and possible stalls.
- Live dashboard updates and history queries.
- Configuration of machine aliases, RustDesk IDs, alert thresholds, and retention policies.

### 8.2 Database structure

Use relational tables for identities, relationships, common filters, and current state, with JSONB for provider-specific extensibility. Suggested tables:

| Table | Purpose |
|---|---|
| `users`, `web_sessions` | Owner/admin authentication and sessions |
| `enrollment_challenges` | Short-lived proof challenges |
| `enrollment_requests` | Pending, rejected, expired and approved enrollment records |
| `machines` | Stable machine registry, display configuration, capabilities, RustDesk metadata |
| `observer_registrations` | Installation ID, registered public key, fingerprint, approval/revocation state |
| `request_nonces` | Bounded replay protection with expiry |
| `agent_sessions` | Provider/session identifiers, machine/project association, current session state |
| `session_turns` | Turn lifecycle timestamps and current status where supported |
| `telemetry_events` | Append-oriented durable event history |
| `machine_state` | Latest connectivity, resource metrics, observation times and active alerts |
| `session_state` | Current state projection and evidence |
| `process_state` | Latest relevant process summaries and association confidence |
| `metric_samples` | Bounded/downsampled time series |
| `attention_items` | Open/resolved/dismissed attention conditions and source evidence |
| `audit_events` | Owner actions, enrollment decisions, security events |
| `settings` | Application policy and retention |

Use UUIDs for entity/event IDs and UTC timestamps with time zones. Index active session lookups, pending registrations, open attention items, per-machine event history and recent timestamps. Deduplicate by authenticated registration and event ID, not by client-provided hostname or text. Keep transient metric samples separate from the durable lifecycle history; allow retention and downsampling without deleting necessary session context. Use ordinary PostgreSQL initially; introduce partitioning or additional time-series extensions only if measurements justify it.

### 8.3 Event envelope

Example illustrative event (all values fictitious):

```json
{
  "schema_version": 1,
  "event_id": "fdf781e0-1c9c-4d89-b8d6-2e25c56e7084",
  "stream_id": "bbcb9d80-78a1-4669-a629-1ef64129d217",
  "sequence": 143,
  "occurred_at": "2026-11-27T21:58:12Z",
  "type": "attention.raised",
  "source": {
    "kind": "agent_adapter",
    "provider": "claude_code",
    "adapter_version": "0.1.0"
  },
  "session_id": "provider-session-123",
  "turn_id": "provider-turn-456",
  "payload": {
    "condition_id": "permission-789",
    "reason": "manual_playtest_requested",
    "evidence": "explicit_agent_event",
    "confidence": "confirmed",
    "message": "Shoreline prototype is ready for manual playtesting."
  }
}
```

The example represents a normalized event only if the source truly supplies an explicit request. An interpretation of natural-language text alone should instead be marked inferred. The authenticated request determines the machine/registration; the server assigns `received_at`. Keep stable sequence numbers per stream for durable events, and permit recovery with a new stream after a genuine local state reset. Do not use observer timestamps alone to order events across machines. Track clock skew and use server receipt times for connectivity and stale-heartbeat decisions. Validate payloads against shared schemas and impose limits on lengths, nesting, and batch size.

### 8.4 Ingestion and state projection

```mermaid
flowchart LR
    A[Authenticated event batch] --> V[Validate and deduplicate]
    V --> E[(Durable event history)]
    E --> P[State projection]
    P --> M[Machine and session state]
    P --> Q[Attention queue]
    M --> S[SSE invalidation/update]
    Q --> S
    S --> D[React dashboard]
```

For the initial implementation, persist durable events and update the affected projections transactionally, then publish dashboard updates after commit. A periodic internal reconciliation loop handles time-based transitions and recovery. The server acknowledges only committed events; return accepted/duplicate IDs and explicit per-event permanent rejection information. Handle partial batch acceptance safely. Use bounded retry and quarantine permanently invalid local events rather than retrying indefinitely.

Replayed or late events must not regress current state. Use entity lifecycle IDs, source ordering, causal condition IDs, and reconciliation snapshots; ensure an already resolved request remains resolved when an older raise event arrives. Retain enough evidence to explain every inferred state and distinguish a true absence of activity from missing instrumentation. Support projection repair/rebuild from retained events and authoritative snapshots; document limitations when old events have expired.

### 8.5 API surface

Proposed versioned endpoints; exact names and schemas are implementation details:

| Method | Endpoint | Authentication / purpose |
|---|---|---|
| POST | `/api/v1/enrollment/challenges` | Unauthenticated, tightly rate-limited challenge |
| POST | `/api/v1/enrollment/requests` | Challenge + observer proof-of-possession |
| GET | `/api/v1/enrollment/requests/:id/status` | Signed by pending installation key |
| POST | `/api/v1/telemetry/events` | Approved observer signature; durable event batch |
| POST | `/api/v1/telemetry/snapshot` | Approved observer signature; heartbeat, metrics, state |
| GET | `/api/v1/admin/enrollment` | Owner; list pending/other statuses |
| POST | `/api/v1/admin/enrollment/:id/approve` | Owner; approve exact public key |
| POST | `/api/v1/admin/enrollment/:id/reject` | Owner; reject pending registration |
| POST | `/api/v1/admin/registrations/:id/revoke` | Owner; revoke registration |
| GET | `/api/v1/machines` | Dashboard session; current inventory and state |
| GET | `/api/v1/machines/:id` | Dashboard session; machine detail |
| PATCH | `/api/v1/machines/:id` | Owner; aliases, RustDesk ID and display settings |
| GET | `/api/v1/sessions` | Dashboard session; filterable session list |
| GET | `/api/v1/sessions/:id/events` | Dashboard session; paginated activity history |
| GET | `/api/v1/attention` | Dashboard session; current attention conditions |
| POST | `/api/v1/attention/:id/acknowledge` | Owner; acknowledge/dismiss locally in dashboard only |
| GET | `/api/v1/stream` | Dashboard session; SSE updates |

No endpoint triggers an action on the observer. Acknowledging an attention item is a dashboard bookkeeping operation, not approval of a tool call or OS dialog. Return explicit status on revoked registrations and instruct the local operator via status output, not a remotely executed action.

SSE is only for dashboard clients. On connect, the frontend loads a state snapshot and follows a cursor/revision or invalidation stream; on disconnection or a gap, it refetches state. Avoid a race between snapshot and subscription. Authentication, disconnect behavior, backpressure, and session expiry must be tested; use simple in-process publishing for a single application instance and refetch from PostgreSQL as the source of truth. Multiple application instances can be introduced later with shared change notifications and replay semantics.

## 9. State engine and attention management

### 9.1 Independent state dimensions

Keep connectivity, agent execution, and attention as separate state dimensions. A machine may be online while one agent is waiting and another is compiling. Avoid collapsing all three into a single green/red indicator.

| Dimension | Example values |
|---|---|
| Connectivity | Online, stale, unreachable, unknown |
| Session execution | Working, building, testing, waiting for provider, idle, completed, failed, unknown |
| Attention | None, permission requested, human input, manual test/review, possible OS interaction, possible stall, failure |
| Evidence | Confirmed, inferred, unavailable; source and observed time |

Display an aggregate status for scanning, but retain underlying independent conditions. A machine with an open attention item remains marked as requiring attention even when other work is active. A lost heartbeat is a connectivity condition, not proof that a machine is powered off or an agent failed.

### 9.2 State rules

| Evidence | Interpretation |
|---|---|
| Active turn with recent model/tool events | Working |
| Associated build process with resource or output-progress evidence | Building |
| Associated test runner with activity | Testing |
| Active subagent lifecycle events | Working in background |
| Explicit unresolved permission event | Awaiting permission |
| Explicit manual review/test/input request | Awaiting human |
| Provider throttling/backoff event | Waiting for provider |
| Explicit successful session/turn completion | Turn complete; idle or ready for review if evidence supports it |
| Failed build/test/turn event | Failure; attention according to policy |
| Active turn but no meaningful events or related process evidence for threshold | Possible stall, with reason |
| Observer heartbeat expired | Unreachable/stale; prior state is last known, not current |

A normal completed turn awaiting a new prompt is not a stall. A completed turn is not automatically a request for human action. A live background process does not by itself prove progress, and unrelated CPU load must not suppress stall detection for another session. Mark unknown or partial evidence when an adapter cannot report turn boundaries.

### 9.3 Timers and defaults

Maintain independently: session start and elapsed time, current/last turn start and completion, last model/assistant activity, last tool activity, last associated subprocess activity, last subagent activity, last heartbeat, and attention age. Distinguish event observation time from delivery time. Show elapsed timers only where the evidence is available.

Proposed initial defaults: heartbeat every 10 seconds, stale after 30 seconds, unreachable after 60 seconds, possible stall after 10 minutes of inactivity during an active turn with sufficient instrumentation and no contrary process evidence. Expose configurable thresholds centrally. Use grace periods and hysteresis for unstable connectivity and process sampling. Time spent in a confirmed waiting state should not produce an additional misleading stall warning.

### 9.4 Attention lifecycle

Each condition has an identity, category, severity, first/last seen time, machine/session, short message, evidence/confidence, and lifecycle status. Deduplicate repeated events for the same condition. Automatically resolve on a matching explicit resolution, a reliable updated observation, or a confirmed lifecycle transition; retain last-known open items with stale markers if instrumentation is lost. Acknowledgment silences the dashboard notification without pretending the underlying condition is resolved. A new occurrence can raise a new notification.

Prioritize actionable human requests and confirmed failures; then possible stalls and OS conditions; then connectivity issues according to user preference. Use transition-based in-app alerts rather than repeating an alert on every heartbeat. Pending enrollment is a separate administrative queue. Browser/OS notification delivery when the tab is closed is not promised by the MVP.

## 10. Dashboard experience

### 10.1 Primary view

Design a dense, calm, glanceable operations dashboard that works on the Mac command console in a normal browser window and on a dedicated monitor. The initial UI has no native shell or desktop installation requirement. A browser bookmark or optional browser-supported standalone web-app installation is sufficient.

Header: approved machines online/total, active sessions, distinct sessions/machines needing attention, possible stalls, and pending enrollment count. Clearly label counts to avoid double counting. Show live connection state and time of the last dashboard update. Sort attention-needed machines first by severity and age, then healthy active machines, then idle and unreachable machines (configurable grouping later).

```text
OPERATIONS CENTER                     Live · updated 2s ago
6 machines | 5 online | 8 active sessions | 3 need attention

ATTENTION
Windows Build   Manual playtest requested       2m   [Connect]
Mac Client      Permission required             5m   [Connect]
Linux Dev       Possible stall                 12m   [Connect]

MACHINES
Windows Build   ONLINE    CPU 74%    RAM 42/64 GB
  Claude Code · Foliage engine                   BUILDING
    Turn 18m · last tool 4m · process activity 2s
    3 subagents · 8 compiler processes
    Latest: Rebuilding renderer with instance culling.
  Codex · Water system                          NEEDS YOU
    Manual shoreline playtest requested 2m ago.
  [Details] [Connect with RustDesk]

Mac Client      ONLINE    CPU 86%    RAM 24/32 GB
  Codex · Metal rendering                        WORKING
  ...

Linux Dev       ONLINE    CPU 2%     RAM 12/64 GB
  Claude Code · Telemetry service                POSSIBLE STALL
    Active turn; no agent or associated process activity for 12m.
  ...
```

All values above are illustrative. The UI should be usable without exposing raw logs or conversation history. Include machine aliases, OS, resources, last seen, active agent sessions, latest meaningful activity, elapsed timers, current state, and clear attention evidence. Provide sorting/filtering by machine, project, provider, status, and attention. Use accessible color contrast and text/icon labels, not color alone.

### 10.2 Machine and session detail

- Machine: current/last-known health, OS and capabilities, associated sessions, relevant process summaries, alerts, observer version, last heartbeat, recent activity, and RustDesk shortcut.
- Session: provider, project, branch/worktree if safely available, current objective if enabled, latest visible excerpt if enabled, turn/session durations, last activity, subagent and process evidence, recent event timeline, and error/attention history.
- Keep excerpts concise (e.g. 240 characters as an initial limit), timeline entries normalized, and history paginated. No prompt box, conversation continuation, full transcript viewer, remote terminal, or tool-approval buttons.
- Show the reason behind a status: e.g. “Last agent event 4m ago; 8 associated compiler processes active; last process sample 2s ago.” Display confidence and uncertainty when appropriate.

### 10.3 Administrative screens

- Pending Machines: compare verification information, approve/reject, filter by status; show expiry and claimed identity.
- Machine management: edit alias, group, and validated RustDesk ID; view capabilities, registration key fingerprint and approval history; revoke registration.
- Settings: enrollment availability, threshold policy, retention, optional content visibility policy, and server/deployment status. A server-side content visibility setting can prevent displaying/storing content, but enabling collection must still be a local opt-in on the observer; no remote configuration commands.
- Audit history: enrollment decisions, revocations, and important security events without sensitive payloads.

### 10.4 RustDesk integration

Associate an approved machine with a RustDesk ID. Automatically discover it only where supported and permitted; otherwise enter it once in the dashboard. Launch the local RustDesk client through a validated, fixed URI format if the installed version and browser support it. Restrict launch input to the known identifier format; never execute an arbitrary URL, path, or shell command received from telemetry. Test the exact URI scheme on macOS and other supported browser/OS combinations.

If the browser cannot launch the client reliably, display/copy the RustDesk ID and offer instructions to open RustDesk manually. Authentication, access permissions, and passwords remain entirely in RustDesk. No RustDesk password, unattended-access secret, or remote-control traffic is stored or handled by Operations Center.

## 11. Privacy and threat model

The observer runs on machines that may hold source code, development secrets, local environment files, credentials, and cloud sessions. Its privacy boundary is as important as its network boundary.

- Collect structured, minimum-necessary telemetry through an allowlist. Never send raw `.env` contents, environment variables, authentication cookies, cloud tokens, SSH keys, raw command arguments, screenshots, clipboard contents, full transcripts, or hidden model reasoning.
- Metadata-only collection is the default. Optional text is opt-in on each observer, filtered and bounded locally, with visible configuration and a clear warning that heuristic redaction is imperfect. Avoid sensitive absolute paths and repository URLs unless explicitly enabled and needed. Do not upload secrets to run a remote redaction model.
- Use OS file permissions for the local queue/config/keys, least-privilege collectors, scoped observer credentials, separate dashboard roles, authenticated TLS, and no inbound observer network interface.
- A compromised server could expose stored metadata, misrepresent state, or deny service, but the intended protocol contains no direct remote execution path. A compromised observer/key can submit misleading telemetry for its own identity; revoke and replace it. Cryptographic authentication does not prove the integrity of the host or truth of its reports.
- Render all event text safely; sanitize link targets and apply a restrictive content security policy. Do not embed executable HTML from events.
- Minimize payload logging and apply retention to telemetry, audit data, and enrollment records. Back up PostgreSQL securely; backups contain operational metadata and require the same access controls. Avoid storing sensitive data in application logs, crash dumps, or CI artifacts.

Initial deployment is single-owner/single logical tenant. Do not advertise multi-tenant security or organization-wide visibility until isolation, authorization, and multi-user UX have been implemented and tested.

## 12. Repository layout

```text
operations-center/
  apps/
    observer/           # Rust binary, installer and runtime
    server/             # Bun + Hono API, state engine, migrations
    dashboard/          # React + Vite application
  crates/
    telemetry/          # Rust protocol and local queue primitives
    agent-adapters/     # Claude Code, Codex, future providers
    system-monitor/     # Platform-specific collectors
    observer-auth/      # Enrollment and request signing
  packages/
    protocol/           # Versioned schemas, generated types, fixtures
    api-client/         # Typed dashboard API client
    ui/                 # Shared UI components if justified
  deploy/
    docker-compose.yml
    env.example
  docs/
    specification.md
    protocol.md
    enrollment.md
    adapters.md
    deployment.md
    threat-model.md
  .github/workflows/
  Cargo.toml
  package.json
  README.md
```

No desktop app scaffold is necessary in the initial repository. Keep React components separate from server implementation and browser-specific integration code narrow so a future desktop client can reuse the frontend. Define JSON schemas as the shared protocol source of truth; generate or validate Rust and TypeScript types and use cross-language golden fixtures. Include explicit version negotiation/compatibility policy: additive optional fields can be introduced compatibly, breaking changes require a new major protocol version, and unsupported versions return a clear error without silently discarding data.

## 13. Deployment and release engineering

Central deployment: one application container (API + compiled React UI), one PostgreSQL container or external PostgreSQL service, persistent database volume, TLS termination, and documented environment variables. Support a Docker Compose installation on an Unraid NAS or ordinary Linux/cloud host. Publish a sample compose configuration, health checks, startup/migration instructions, and backup/restore guide. Use non-root containers where practical, pinned compatible dependency versions, secrets supplied outside images, and an internal-only PostgreSQL network. The database must not be exposed to observers or browsers.

Observer release: build tested binaries for Windows x64, macOS arm64/x64 where supported, and Linux x64/arm64 as required. Start with the user's actual development platforms; publish a support matrix rather than promising every OS/architecture combination. Use CI runners appropriate to each target, checksums and preferably signed packages/artifacts. Verify release provenance before installing. Document signing/notarization and OS-specific permission requirements before distributing broadly.

Upgrade behavior: schema migrations are version-controlled and tested against existing data; observer upgrades preserve identity and outbox. A compatible older observer should remain operational across additive protocol changes. No automatic remote code update feature is required. Backups and recovery tests should cover registration records, events, state, and settings.

## 14. Implementation plan and acceptance criteria

### Milestone 1 — End-to-end foundation and enrollment

Build the monorepo, shared protocol, Bun API, PostgreSQL migrations, secure owner bootstrap, Rust observer, local key generation/signing, pending registration screen, basic dashboard machine cards, heartbeat and capability reporting, and SQLite durable outbox.

Acceptance:
- A fresh Docker deployment boots with an internal-only database and an authenticated owner dashboard.
- An observer installed using just the server URL appears in Pending Machines; the owner can compare its code/fingerprint and approve it without copying credentials.
- Before approval, telemetry is rejected; after approval, correctly signed telemetry appears under the right machine.
- Wrong-key, cross-machine, replayed, tampered, expired, and revoked requests are rejected. Approval binds to the exact immutable key. Pending request spam is bounded.
- Identity survives observer restarts/upgrades. A network outage buffers important events and reconnects without duplicate history. Revocation prevents new accepted telemetry.
- At least two real machines can enroll and report simultaneously. A dashboard sees state without a page refresh.
- No observer inbound network listener or remote command endpoint exists. (Messages to agents, §2.2, are text handed over in a heartbeat reply.)

### Milestone 2 — Host and process observability

Implement CPU/RAM/disk, supported GPU information, relevant process snapshots, process ancestry, and capability flags. Add last-seen and elapsed timers, stale/unreachable status, machine aliases, machine detail, and RustDesk launch/copy fallback.

Acceptance:
- Windows, macOS, and Linux target hosts report available metrics; unavailable signals are explicitly marked.
- A disconnected host becomes stale/unreachable within configured limits, and recovers when reporting resumes.
- Build and test processes appear without exporting full command lines or environment data. Unrelated processes are not falsely attributed to a session.
- Browser-based RustDesk launch is tested on the Mac command console; copy-ID fallback works regardless of URI-handler support.
- Observer overhead is measured during a representative build/playtest and documented.

### Milestone 3 — Coding-agent observability

Implement Claude Code and Codex adapters, capability discovery, safe hook setup/removal, normalized turn/session/tool/subagent events, optional local excerpts, and process correlation. Test CLI and VS Code workflows separately.

Acceptance:
- Start an agent normally in a supported environment; a session appears without using a special launcher or terminal.
- Track multiple simultaneous sessions and repositories on one host, including overlapping builds and child agents where supported.
- Explicit permission/manual-interaction events raise attention; completing or resolving a request clears the appropriate condition. Missing provider signals are marked unavailable.
- A failed or stopped observer/hook must not prevent normal agent use. Existing hook configuration remains intact after install/update/uninstall.
- Metadata-only mode does not send prompts or responses. Optional excerpt tests cover secret-like strings and bounded output; documentation makes residual risk clear.

### Milestone 4 — Operations dashboard and attention engine

Implement attention-first sorting, machine/session summaries, independent state dimensions, deterministic timers, configurable stall rules, attention lifecycle, recent activity, history, filters, and in-app transition notifications.

Acceptance:
- A quiet agent with attributable active build/test work is not automatically marked stalled solely because the model is quiet.
- A quiet active turn with adequate evidence and no ongoing work is marked possible stall after the configured interval, with supporting evidence.
- A completed idle turn and an explicit request for playtesting display different states. Simultaneous working and waiting sessions on the same host are visible independently.
- Acknowledgment does not remotely approve a prompt or falsely resolve a condition. Duplicated/reordered events and reconnect snapshots do not resurrect resolved alerts.
- SSE disconnect/reconnect and missed-update recovery produce correct state. The UI is useful for a multi-machine workflow without exposing a chat interface.

### Milestone 5 — System attention and hardening

Investigate Windows UAC/secure desktop, crash dialogs, interactive session status, and available macOS/Linux equivalents. Add reliable capability-gated signals, public deployment hardening, retention jobs, recovery testing, and release packaging.

Acceptance:
- Confirmed and suspected OS attention events are clearly distinguished. Lock screens and ordinary idle sessions are not routinely misclassified as UAC prompts.
- No reduction in UAC, OS security, or authentication protection is required. Unsupported detection is visible; it is acceptable to defer unreliable features.
- Run adversarial enrollment, replay, malformed payload, XSS, quota, and authentication tests. Verify no unapproved client can create an operational machine or attention event.
- Validate bounded database/queue growth, retention, backup/restore, upgrades, and observer recovery.
- Complete a real multi-machine game development workflow: start local agent sessions, observe builds and human-review requests centrally, connect through RustDesk, complete manual work, and see attention resolve without changing the development workflow.

## 15. Test strategy

| Layer | Required coverage |
|---|---|
| Rust unit tests | Event normalization, signing, outbox durability, retry, PID reuse, filtering, collector capability flags |
| TypeScript unit tests | Schema validation, state transitions, deduplication, ordering, attention lifecycle, auth policy |
| Cross-language contract tests | Canonical signature fixtures, invalid signatures, versioned JSON fixtures, request retries, replay handling |
| PostgreSQL integration tests | Transactions, concurrent approvals, nonce uniqueness, idempotency, late events, retention and migrations |
| Dashboard tests | Pending approvals, state updates, timers, filters, stale data, safe rendering, RustDesk fallback, keyboard/accessibility |
| End-to-end tests | Enroll → approve → telemetry → attention → reconnect → revoke; duplicate identity and outage scenarios |
| Platform tests | Native agent hooks in target environments; permissions, startup, uninstall, secure-desktop detection, process attribution |
| Security tests | Unauthenticated telemetry, cross-machine spoofing, key swap, CSRF, replay, XSS, pending floods, revocation races |

Build a synthetic observer/event generator early so UI and state-engine development do not depend on running multiple live coding agents. Include deterministic scenario fixtures for a long compile, concurrent agents, manual testing requested, permission denied/approved locally, provider throttling, disconnected machine, and replayed historical events. Never use real credentials or production transcripts in test data.

## 16. Outstanding technical decisions and risks

The following are implementation validation tasks, not unresolved product scope:

| Topic | Decision or validation needed |
|---|---|
| Agent lifecycle coverage | Verify current installed Claude Code/Codex versions and their CLI/IDE hook contracts. Do not assume universal support. |
| Windows UAC detection | Establish safe, reliable indicators without weakening secure desktop or requiring blanket elevation. |
| Process attribution | Evaluate detached processes, shared daemons, PID reuse, and session correlation confidence across OSes. |
| Observer credential storage | Select platform-specific protected storage and unattended-start behavior. Software keys are not hardware attestation. |
| Signed request profile | Fix and test cross-language HTTP signature canonicalization, audience, freshness, and replay semantics. |
| Enrollment abuse | Validate quotas, expiry, owner verification UX, challenge storage, and deployment-level rate limits. |
| RustDesk URI integration | Validate installed client versions and browser handling; preserve the manual fallback. |
| Resource budget / retention | Benchmark real workloads and tune sampling, retention, queue capacity, and state thresholds. |

Proposed defaults in this document (sampling, timeout thresholds, enrollment expiry, libraries, endpoints, schemas, deployment shape) are engineering starting points and may be refined after prototyping. No agent integration, OS detector, or protocol implementation has been tested as part of writing this specification.

## 17. Relationship to Backplane

Backplane is long-term agent memory and context; Operations Center is near-real-time operational awareness for humans. Both can use native agent hooks and passive instrumentation, but they have independent deployments, storage, security models, users, and purposes. Operations Center must not require Backplane, read its memories, or forward full transcripts simply because it shares an integration pattern. A reusable hook/event instrumentation library may emerge later if both projects benefit.

**Exchange integration (M6.5, owner decision 2026-12-02).** Two narrow, optional links, one per direction, each with its own credential:

- **Backplane reads AOC observations.** `GET /api/v1/observations` returns machine aggregates only (connectivity, heartbeat, host metrics, session counts by state); no per-session data, project, branch, topic, prompt, message or path. It accepts only a dedicated service bearer token, which grants nothing else; owner sessions and observer credentials do not grant it.
- **The AOC shows and answers Exchange consultations.** When configured with an Exchange URL and a consult credential, the server polls open consultations, keeps them in memory, shows them in Needs you with push and chime, and forwards the owner's answer through the one route in §2.2. This is the only thing the AOC sends to Backplane.

Operations Center still does not require Backplane, read its memories, store its requests, or forward transcripts. Without the Exchange settings the integration is off and nothing changes.

## 18. Definition of initial release

The initial release is successful when an operator can deploy the server on Unraid or another Docker host, install observers by entering one server URL, approve each intended machine through the web dashboard, see trustworthy current activity and human-attention signals across their local development environments, and jump directly into their existing RustDesk workflow when needed.

The application should be valuable even when none of the agents can be controlled from it. If a feature requires taking ownership of the agent's execution or the developer's local session, it falls outside the initial product.

**Centralize awareness, not execution.**
