# Wall v0: dashboard view-model

Fields the wall in [wall-v0.html](wall-v0.html) reads, for the M0 spine freeze (`crates/protocol` dashboard view-model + SSE DTOs). The fake snapshots in that file use these names, so the HTML is a worked example of the types below. Two shortcuts in the mock: it omits `serverTime`, `streamId` and `seq`, and it carries the client-derived stream state on the snapshot as `stream`.

**Needed** column: the milestone at which the design first needs a real value. `M0` means aoc-sim must emit it. A later milestone means the field should exist in the frozen type now (nullable or defaulted) and be filled later. `client` means derived in the browser, not sent.

## Conventions

- **Timestamps, not ages.** Every time is `u64` epoch milliseconds on the server clock (`Ts`). The client ticks ages itself, corrected by `serverTime` on each message. No preformatted "2m" strings.
- **Text is plain and escaped.** `title`, `detail`, `text`, `project`, `branch`, `name` are rendered as text. The mock styles `` `backticks` `` as code after escaping; that is cosmetic and optional.
- **The server orders, the client renders.** Arrays arrive in display order. The client never sorts or recomputes counts.
  - `attention[]`: `needs_you` before `your_move`; inside a tier, oldest `since` first.
  - `sessions[]`: by machine (in `machines[]` order), then project. Stable, so rows do not shuffle.
- **One row per session.** A session sits in exactly one tier on the wall. If a session has several open attention items, the server lists the highest-priority one first and the wall shows only that one.
- **IDs** are opaque strings and stable across snapshots (the chime and row animation key on them).

## 1. Snapshot and stream

`WallSnapshot` is the SSE `snapshot` payload and the body of the stub read route.

| Field | Type | Example | Needed |
|---|---|---|---|
| `serverTime` | `Ts` | `1795806166000` | M0 |
| `streamId` | `string` | `"st_7f3a"` | M0 |
| `seq` | `u64` | `4812` | M0 |
| `header` | `Header` | see §2 | M0 |
| `attention` | `AttentionItem[]` | see §4 | M0 |
| `sessions` | `SessionRow[]` | see §3 | M0 |
| `machines` | `Machine[]` | see §5 | M0 |
| `coverage` | `CoverageGap[]` | see §6 | M0 (empty until M2) |

SSE messages: `snapshot` (full `WallSnapshot`) and `heartbeat` `{ serverTime: Ts, seq: u64 }` about every 2 s. Full snapshots are enough for the wall at this fleet size; patches and cursor recovery are M3.

Stream state is **client-derived** and drives the "stream dropped" screen:

| Field | Type | Example | Needed |
|---|---|---|---|
| `status` | `"live" \| "reconnecting"` | `"reconnecting"` | client, M0 |
| `lastMessageAt` | `Ts` (client clock) | time of last `snapshot` or `heartbeat` | client, M0 |
| `reconnectAttempt` | `u32` | `3` | client, M0 |

Rule: no message for 5 s means dropped. The board greys and hatches, all ages freeze at `lastMessageAt`, and only "last update Ns ago" and the clock keep ticking. A changed `streamId` means discard local state and take the next snapshot whole.

## 2. Header

The server computes every count. "Agents" means sessions. **Lead ruling (M0 close):** the waiting/tier counts and `longestWaitSince` cover *live* open conditions only; conditions on non-reporting machines are counted in `lastKnownCount`, so the header always matches the tiers.

| Field | Type | Example | Needed | Notes |
|---|---|---|---|---|
| `sessionCount` | `u32` | `8` | M0 | Active sessions (not ended). The "of 8". |
| `waitingCount` | `u32` | `5` | M0 | Distinct sessions with an open attention item. Not an item count. |
| `needsYouCount` | `u32` | `2` | M0 | Distinct sessions in *Needs you*. Also the tab title and favicon badge. |
| `yourMoveCount` | `u32` | `3` | M0 | Distinct sessions in *Your move*. |
| `longestWaitSince` | `Ts \| null` | 14m ago | M0 | Oldest open `since` across both tiers. "longest 14m". |
| `workingCount` | `u32` | `2` | M0 | |
| `longestTurnSince` | `Ts \| null` | 41m ago | M0 | Calm headline only ("longest turn 41m"). |
| `lastKnownCount` | `u32` | `2` | M0 | Sessions on machines that are not reporting. |
| `unobservedCount` | `u32` | `1` | M2 | Sessions with `state: "unknown"`. `0` until coverage exists. |
| `machinesTotal` | `u32` | `5` | M0 | Rendered only when `machinesMissing > 0`. |
| `machinesMissing` | `u32` | `1` | M0 | Stale or unreachable. |
| `missingMachineIds` | `string[]` | `["m-air"]` | M0 | Names the machine in the headline. |

Headline choice (client): stream dropped, else `waitingCount > 0` ("5 of 8 agents waiting on you · longest 14m"), else `machinesMissing > 0` ("4 of 5 machines reporting · air unseen for 3m"), else "Nothing needs you".

## 3. Session row (`SessionRow`)

One per active session. Metadata-only mode: no excerpts anywhere in v0.

| Field | Type | Example | Needed | Notes |
|---|---|---|---|---|
| `sessionId` | `string` | `"s-foliage"` | M0 | |
| `provider` | `"claude_code" \| "codex"` | `"claude_code"` | M0 | |
| `project` | `string` | `"Foliage engine"` | M0 | Repo name, derived locally. |
| `branch` | `string \| null` | `"feat/instance-culling"` | M1 | |
| `machineId` | `string` | `"m-desk"` | M0 | Joins to `machines[]`. |
| `state` | `"working" \| "needs_you" \| "your_move" \| "unknown"` | `"working"` | M0 | The wall tier. `unknown` means not observed, never "idle". Ended sessions are not sent. |
| `stateSince` | `Ts` | 31m ago | M0 | Shown as the age for `unknown` rows. |
| `turnStartedAt` | `Ts \| null` | 18m ago | M0 | Age column for Working rows ("18m turn"). |
| `lastEventAt` | `Ts \| null` | 4s ago | M0 | |
| `freshness` | `"live" \| "last_known"` | `"live"` | M0 | `last_known` when the machine is stale or unreachable. The row moves to the *Last known* tier and keeps its old `state`. |
| `lastReportedAt` | `Ts \| null` | 3m ago | M0 | Set when `last_known`. |
| `confidence` | `"confirmed" \| "inferred"` | `"confirmed"` | M0 | Of the evidence line. `inferred` values appear in M4. |
| `evidence` | `Evidence[]` | "Last agent event 4s ago; 3 subagents active" | M0 | See §7. Rendered as-is, joined with "; ". |
| `subagentsActive` | `u32` | `3` | M1 | Count only. |
| `facts` | `Fact[]` | `Quiet 12m` (inferred) | M4 | Chips on the main line. Empty until quiet-time facts ship. |
| `activity` | `u8[30] \| null` | `[0,3,1,…]` | M1, optional | Agent events per 30 s bucket, oldest first, last 15 min. The trace. `null` draws a dashed line; the layout works without it. |
| `coverage` | `"full" \| "none"` | `"none"` | M2 | `none` pairs with a `CoverageGap` for this session. |
| `activityLabel` | `string \| null` | `"Building"` | M4 | Reserved for Building/Testing. Not drawn in v0. |

## 4. Attention item (`AttentionItem`)

One per open condition. Session and machine fields are repeated on the item so an attention row renders without a join (the phone layout shows only this list).

| Field | Type | Example | Needed | Notes |
|---|---|---|---|---|
| `id` | `string` | `"c-perm-1"` | M0 | Stable condition ID. A new `needs_you` ID triggers the chime (M1). |
| `tier` | `"needs_you" \| "your_move"` | `"needs_you"` | M0 | |
| `kind` | `"permission" \| "playtest" \| "review" \| "auth" \| "input" \| "turn_done"` | `"playtest"` | M0 | Picks the icon. M0 sim needs `permission`, `playtest`, `turn_done`. Unknown kinds fall back to a generic icon. |
| `title` | `string` | `"Approve Bash"` | M0 | Verb-first, server-composed, about 20 characters. The across-the-room text. |
| `detail` | `string \| null` | `"Metal 4 port ready, fly the shoreline at dusk"` | M0 | The `aoc signal` message. Truncates with an ellipsis; keep under about 80 characters. |
| `toolName` | `string \| null` | `"Bash"` | M1 | Already inside `title`; kept for filtering. |
| `sessionId` | `string` | `"s-foliage"` | M0 | |
| `project` | `string` | `"Foliage engine"` | M0 | |
| `provider` | as §3 | `"claude_code"` | M0 | |
| `branch` | `string \| null` | `"feat/instance-culling"` | M1 | |
| `machineId` | `string` | `"m-desk"` | M0 | |
| `since` | `Ts` | 2m ago | M0 | First seen. The big age. |
| `confidence` | `"confirmed" \| "inferred"` | `"confirmed"` | M0 | Hook and `aoc signal` items are confirmed. Inferred items get the dashed label; none exist before M4. |
| `sourceLabel` | `string` | `"permission hook"`, `"aoc signal"`, `"turn-end hook"` | M0 | Shown after the Confirmed/Inferred label. |
| `evidence` | `Evidence[]` | "turn running 20m; 3 subagents active" | M0 | May be empty. |
| `clearsOn` | `string \| null` | ``"clears on your next prompt or `--clear`"`` | M1, optional | The clear rule in words. Shown for signals. |
| `status` | `"open" \| "stale"` | `"open"` | M1 | `stale` is an item that aged out without a clear. Not drawn in v0; needs a treatment before M3. |
| `freshness` | `"live" \| "last_known"` | `"live"` | M0 | Machine stopped reporting while the item was open. The item stays, marked *Last known*. |
| `acknowledgedAt` | `Ts \| null` | `null` | M3 | Dashboard-only acknowledge. Not drawn in v0. |

## 5. Machine

Sent for every approved machine. The wall draws machines only when one is missing (the top row and the heartbeat rail) and to label rows.

| Field | Type | Example | Needed | Notes |
|---|---|---|---|---|
| `machineId` | `string` | `"m-air"` | M0 | From the registration, never from payload. |
| `name` | `string` | `"workstation"` | M0 | Owner alias, not the hostname. Under about 14 characters reads best. |
| `os` | `"windows" \| "macos" \| "linux"` | `"windows"` | M0 | |
| `connectivity` | `"online" \| "stale" \| "unreachable"` | `"unreachable"` | M0 | M0 can ship `online`/`stale` only. |
| `lastHeartbeatAt` | `Ts` | 3m 12s ago | M0 | |
| `rustdeskId` | `string \| null` | `"100200301"` | M2 | Digits only, validated server-side. Drives Connect (`rustdesk://<id>`, exact form pending the link spike) and the copy-ID fallback. `null` hides both. aoc-sim should seed it so the M0 wall shows the button. |

Not on the wall in v0: CPU, RAM, disk, observer version, hostname. They belong to machine detail (M2/M3). If "abnormal resource" ever needs to surface here, add it as a `Fact` on the machine instead of raw numbers.

## 6. Coverage gap (`CoverageGap`)

Kept apart from session state so "hooks not delivering" never reads as "agent idle".

| Field | Type | Example | Needed | Notes |
|---|---|---|---|---|
| `id` | `string` | `"cg-1"` | M2 | |
| `machineId` | `string` | `"m-rip"` | M2 | |
| `provider` | as §3, or `null` | `"codex"` | M2 | `null` for observer-level gaps. |
| `sessionId` | `string \| null` | `"s-asset"` | M2 | Set when the gap blinds a known session; that row goes to *Not observed*. |
| `text` | `string` | `"Codex hooks not delivering"` | M2 | Also used for `observer.gap`, for example "12 events dropped" (M1). |
| `since` | `Ts` | 31m ago | M2 | |

The footer shows "Coverage 7 of 8" plus the first gap's `text` and machine.

## 7. Shared types

**`Evidence`**: one clause of the reason line.

| Field | Type | Example | Needed | Notes |
|---|---|---|---|---|
| `code` | `string` | `"last_agent_event"` | M0 | Stable key, for tests and later styling. Open set. |
| `text` | `string` | `"Last agent event"` | M0 | Rendered as-is. |
| `at` | `Ts \| null` | 4s ago | M0 | If set, the client appends a live age. |
| `atStyle` | `"ago" \| "duration"` | `"ago"` | M0 | `ago` gives "Last agent event 4s ago"; `duration` gives "Bash running 12m". Default `ago`. |

**`Fact`**: a chip on a session's main line (M4).

| Field | Type | Example |
|---|---|---|
| `code` | `string` | `"quiet"` |
| `text` | `string` | `"Quiet"` |
| `since` | `Ts` | 12m ago |
| `confidence` | `"confirmed" \| "inferred"` | `"inferred"` |

## 8. Questions for the freeze

1. **Second attention item on one session.** The wall shows one row per session. Is a count of the others ("+1 more") worth a field (`alsoOpen: u32` on `AttentionItem`), or is it rare enough to leave to session detail?
2. **Stale attention items** (`status: "stale"`) have no visual yet. I will design that state before M3; the field should be in the type now.
3. **`activity` buckets** cost one small array per session per snapshot. If that is awkward for the projection, drop the field and the trace goes; nothing else depends on it.
4. **More than about four *Needs you* rows** overflow a 16:9 wall. The mock tightens lower tiers in steps but never shrinks *Needs you*. The next step (fold *Working* into a count) needs no new fields.
