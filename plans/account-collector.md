# Account collector

Status: reviewed by the council (Claude, Codex, Antigravity); sign-in tests done for both; building.

## Problem

Weekly quota for an account is read only by a machine that is signed in to it. Switch every
dashboard machine to one account and the others go dark, even though they are still in use on
machines that are not on the dashboard. The owner has more accounts than dashboard machines and
needs every account's remaining week visible all the time.

The per-machine rings stay. They are how the owner sees which machine needs its account
changed. The collector adds readings for accounts; it does not replace machine readings.

## What exists

- `apps/observer/src/core/quota.rs` reads Claude through `api.anthropic.com/api/oauth/profile`
  and `/api/oauth/usage` with the token Claude Code keeps in `.credentials.json`, every two minutes.
  It never renews that token, because renewing replaces the refresh token and signs Claude
  Code out on that machine.
- Codex is read from the newest `rate_limits` record in session transcripts; there is no live
  call.
- Readings go to the server in each snapshot (`QuotaReading`), keyed by an opaque account key.
  The server keeps `account_quotas` (one row per provider, account, pool) and
  `machine_accounts` (which machine is signed in to which account, used for the tile rings).
- `quota_enabled` from the server (`AOC_QUOTA=off`) pauses all quota reading on every machine.

There is no documented API for subscription quota from either provider. Claude's
`setup-token` tokens carry only `user:inference` and the usage endpoint refuses them, so a
long-lived CI token does not work. A normal `claude auth login` grant includes `user:profile`.

## Proposal

A collector is the observer running in a mode that only reads quota, for any number of
accounts, each with its own sign-in that belongs to the collector alone. It runs in a small
Linux container on the always-on server host (or any always-on machine; several collectors may
exist).

Because each sign-in is the collector's own grant, the collector may keep it alive by renewing
it. Renewing it does not touch the logins on any other machine.

### Adding an account

From a shell on the host:

```sh
docker exec -it aoc-collector aoc collect add claude   # runs `claude auth login`
docker exec -it aoc-collector aoc collect add codex    # runs `codex login --device-auth`
docker exec -it aoc-collector aoc collect list
docker exec -it aoc-collector aoc collect remove <account>
```

`add` makes a new folder under the collector's data volume
(`/data/accounts/<provider>-<n>`), runs the provider's own CLI login with
`CLAUDE_CONFIG_DIR` or `CODEX_HOME` pointed at it, prints the sign-in link for the owner to
open on any device, then confirms which account it is. A second `add` for an account already
present is refused.

### Reading

The collector reads each account folder on the same one-minute schedule, staggered across the
minute, with one backoff shared by every folder (they all call from one address):

- **Claude:** the same profile and usage calls the machines make, through `ClaudeLive::read_with`
  with the folder's paths and a cache of its own (never the global `CLAUDE_ACCOUNT_CACHE`).
- **Codex:** the documented [Codex app server](https://developers.openai.com/codex/app-server/)
  (`codex app-server`, JSON-RPC over stdio) with `CODEX_HOME` set to the folder:
  `account/read` for the account and `account/rateLimits/read` for the figure. The weekly
  window is picked by its length (7 days), never by its position, as `last_weekly` does.
- **Antigravity:** not collected (one account; it needs a running `agy`).

Account keys are made exactly as on machines (`account_key` over the Claude account UUID or the
Codex account id), so a collector reading and a machine reading for the same account land on
the same row.

### Keeping sign-ins alive

Only the provider's own CLI renews a login. AOC never calls a provider's sign-in service and
never writes a token.

- **Codex:** the app server renews its own login. Tested 2026-12-17 with Codex 0.178.0 and a
  collector login: `initialize`, then `initialized`, `account/read` (gives the plan and the
  `chatgptAccountId`, the same id machines key Codex accounts by) and
  `account/rateLimits/read`, whose `rateLimitsByLimitId.codex.primary` carried the weekly
  window (`windowDurationMins: 10080`, `usedPercent`, `resetsAt` in Unix seconds). Pick the
  window whose duration is 10080 from `primary` or `secondary`, never by position. The image
  installs `bubblewrap` so the app server does not warn.
- **Claude:** `claude -p "/usage"` (run in the folder with `CLAUDE_CONFIG_DIR` set) renews an
  expired access token: tested 2026-12-17 on a collector login with Claude Code 2.1.351. It
  is a local command (no model call, no quota spent; the session file records it as
  `local_command`), and the renewed token reads usage. It does not print the figures, and it
  writes a small session file under the folder's `projects/`, which the collector deletes.
  `claude auth status` does not renew. The collector runs `/usage` only when the stored
  `expiresAt` is within 30 minutes (about once every 8 hours per account).
- **Sign-ins end after about four weeks.** Renewal does not move it:
  `claude auth status --json` reports `loginExpiresAt` about 29 days after sign-in, unchanged
  by renewal. The collector reports it, and the Accounts row warns 3 days before, so the owner
  runs `aoc collect reauth`. Codex's sign-in lifetime is to be checked the same way.
- Still to confirm with a real account in use: that a dashboard machine signed in to the same
  account stays signed in while the collector renews (each sign-in is its own grant, so it
  should).
- Not done: AOC renewing a token itself (Anthropic's credential rules), and a tiny model prompt
  to trigger renewal (spends quota, writes transcripts).

A folder whose login stops working is reported as signed out: the account keeps its last figure
on the wall with a "sign in again" warning, and `aoc collect reauth <account>` signs it in again
in place, checking it is the same account.

### Server and wall

- **Role at enrollment.** The collector enrolls with `role: "collector"` in its signed enrollment
  request; the approval card shows it, and approval stores it on the machine row
  (`machines.role`, default `machine`). A snapshot cannot change it, so no machine can hide
  itself.
- **Kept off machine surfaces.** The wall builder splits machines by role. Collectors are left
  out of machine tiles and counts, the missing-machine banner, push alerts, fleet metrics and
  Exchange observations. Settings still lists them so they can be revoked.
- **Readings.** Collector readings update `account_quotas` like any other (newest
  `observed_at` wins) but never `machine_accounts`, so the tile rings and the Accounts row's
  "no machine signed in" look keep their meaning.
- **Health.** The server records, per account, when a collector last read a real figure
  (`collected_at`, advanced only by a figure newer than the last one, never by a repeated
  cached one) and whether the collector reports it signed out. The Accounts row warns when a
  collected account has not been read for 30 minutes, needs signing in again, or its collector
  is offline.
- The 16-reading cap per snapshot (`MAX_READINGS`) is raised to fit a collector's accounts;
  `collect add` refuses past the new cap.
- `AOC_QUOTA=off` pauses collectors, including their CLI calls.

### Deploy

`deploy/collector/`: a Dockerfile (Rust build stage for `aoc`; runtime Debian slim with pinned
Claude Code and Codex CLIs) and a start script like `start-server.sh`. The CLIs run with
auto-update, telemetry, error reporting and analytics turned off. The container runs as a
non-root user, and its data volume (observer key and account folders, private to that user)
is never mounted into the server container. It needs only outbound HTTPS to the two providers
and the server.

In collector mode the observer runs none of the machine work: no process, transcript or token
scanners, no hooks inbox, metrics, coverage or RustDesk.

### Privacy

- The owner chose to add the collector to the README's list of outside connections: its Claude
  Code and Codex CLIs sign in and read quota from Anthropic and OpenAI. AGENTS.md's rule
  changes to match.
- Tokens never leave the collector's volume; only `QuotaReading`s are sent, as from machines.
- Deleting a folder does not end the sign-in at the provider; `collect remove` says to sign it
  out in the provider's settings.
- No personal data in tracked files: folder names are numbered, not named by email.

## Settled in review

- Observer mode, not the server: reuses the readers and the signed channel, keeps logins out of
  the server container.
- Role set at enrollment, not per snapshot.
- No token renewal by AOC.
- Codex through the documented app server, not the private usage endpoint.

## Shipped

Three review rounds (Codex and Antigravity, then Codex alone) found defects, each fixed with a
regression test: crash points in the folder swap, Unraid's `/mnt/user` lacking
`RENAME_EXCHANGE` (falls back to ordered renames), shutdown during enrollment and renewal,
and recovery that never deletes a backup on matching account IDs alone.

Live on the owner's server: one collector, six accounts (three identities, Claude and Codex
each). All six read live on the first pass and merged with the accounts machines report, so
the Accounts row shows one tile per account whether or not a machine is signed in.
