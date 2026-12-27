# Automatic account switching

Status: approved by the owner on 2026-12-22, with sign-ins kept on each machine and only the
providers' own tools used to sign in. Running on the fleet for Claude and Codex. Since 2026-12-27 the
server plans each machine separately (`bun run quota:plan` in the server container shows the plan).

## Problem

The owner has several Claude and several Codex subscriptions and signs machines in and out by
hand as each week runs down. Machines should move themselves to the right account. To protect
priority work the owner pauses other machines by hand; AOC does not ration.

## Rule

Per provider, the server gives **each machine its own account** and spaces the moves out, so the
fleet never lands on one account at once. That matters most for small plans, which nine machines can empty
in a few hours.

- **Soonest reset first**, as long as the account can carry the machine: it should last an hour for
  each machine on it, and at least 2. A small account takes a few light machines, never the whole
  fleet. If none can, the one that lasts longest.
- **Dollars, not percent.** 1% of a small plan is a small fraction of 1% of a large one. The server learns
  what 1% of each account is worth (API-equivalent dollars) from two weeks of the fleet's usage,
  and each machine's pace from its last 30 minutes and last day. A new or changed plan starts from others on
  the same plan, or a cautious guess. Unknown plans count as the smallest. It learns
  only between readings at most 5 minutes apart, with room in every window and known prices: past a
  limit, paid extra usage would make the account look bigger than it is. Learning never raises the point where
  machines leave.
- **Leaving.** When an account has less than 10 minutes left per machine on it, the busiest
  machine moves, then the next at least 4 minutes later. The lightest stay and use up the rest. With
  under 10 minutes left, as many leave at once as it takes. An account whose week resets first is
  never left early.
- **A move counts at once** against the new account, before any reading shows it. Readings then
  correct the estimate, including use by machines that are not on the dashboard.
- **Out** is 99%, or 98% where paid extra usage is on, and lower for small accounts (one busy machine
  must not run past the end between two readings) and their 5-hour windows, or earlier when the recent pace would pass 100%
  before the next reading. Then all its machines move, spread over what is left. A limit stop from a
  session counts as out at once; a brief throttle does not. A model's own limit is out at 97% and
  moves only machines working with that model.
- **Moving to a sooner reset** without need: one machine at a time, only if the reset is at least 12 hours
  sooner, the account is under 80% in two fresh readings and would last twice as long as a new
  machine needs, and the machine has not switched in the past hour or left that account in the past 6 hours.
- **Every limit counts**, not only the week: the per-model and 5-hour windows where a plan has
  them. Claude's Ultra plans report a week for all models and a second week for one model, and no
  5-hour window. AOC reads both weeks.
- **Readings:** the collector's win over a machine's. One older than 5 minutes is skipped, and so is
  one from before a reset that has passed. One bad reading must not freeze the rest, and a missing one is
  no reason to leave: stay until the current account has gone unread for 30 minutes.
- **Unused accounts** come last, because the week starts on first use. Codex gives them a reset
  time seven days ahead that slides until then; AOC ignores it.
- **Nothing has room:** stay put, alert once, move when the first account resets. Staying put can
  spend paid extra usage where it is on. The owner keeps that for emergencies only, so the alert
  says when an account that would bill is the one in use, and AOC never counts it as room.
- At most two automatic switches an hour for each machine. One at that cap is not asked to move, and
  still counts where it is.
- **Server down:** after 5 minutes of silence a machine stays where it is until its own reading
  reaches 97% or a session is stopped, then goes down the list of fallbacks the server last gave it,
  up to 12 hours old, never back to one it has left. The lists spread the fleet the same way moves do. Being
  turned away by the server is not an outage and drops the list at once.

## What was tested (2026-12-22)

Claude Code 2.1.351 and 2.1.355 on Linux, driven as the VS Code extension drives it, with the
saved login replaced under a running session. The week-reset time that came back with each
reply shows which account served it.

| Case | Result |
|---|---|
| Swap `.credentials.json` and `oauthAccount` mid-session | Next message uses the new account; same session, no restart |
| Same, as the VS Code extension with rollouts on, no setting | Blocked: "can't continue on your current sign-in ... /fork" |
| `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1` in the environment or `~/.claude/settings.json` | Continues, live and on resume |
| The setting added to `~/.claude/settings.json` after the session started | Continues |
| The setting in a repo's `.claude/settings.json` or `settings.local.json` | Ignored; blocked |
| `--allow-account-switch` alone | Blocked |

After a switch Claude cannot reuse its earlier thinking and re-reads the conversation once at
full cost (documented by Anthropic), so switches should be few.

**Codex** (from its source): a running process keeps the login it loaded. After the file
changes it goes on with the old account, and at its next renewal fails with "signed in to
another account". New processes (`codex exec`, a new CLI) use the new login. The VS Code
panel keeps the old account until the owner reloads the window.

The Windows pilot switched a running Claude session in the VS Code extension by hand and
continued on the new account. The Mac pilot and automatic Codex switching still need testing.

## Design

**Logins stay on the machine.** Each machine has its own sign-in for every account, made by the
provider's own CLI:

```sh
aoc accounts add claude      # `claude auth login` in a private folder
aoc accounts add codex       # `codex login`
aoc accounts list
aoc accounts use <account>   # pause this provider
aoc accounts auto on codex   # omit the provider for both
aoc accounts auto status
aoc accounts auto off
```

Record the live login with `add` and accept the offer to sign in to another account privately.
A later hand sign-in can displace a login. Recording it retires its older parked copy and
identifies any displaced account that needs another sign-in.

Some machines have no `claude` or `codex` command, only the copy inside each VS Code extension.
AOC uses that copy when there is no other.

Parked logins live in `<data>/logins/<provider>-<n>`, one private folder each (on macOS Claude
Code keeps them in the Keychain under that folder's own entry). This reuses the collector's
staged sign-in, locks and recovery. AOC moves logins between the parked and live places. It
does not send, print or renew them, and proxies nothing.

**The server plans, the machine acts.** Once a minute the server plans each provider
(`quota/planner.ts`, a pure function) and records the moves it asks for and what came of each, so a restart neither repeats nor
forgets one. Every pass checks an unfinished move again and takes it back if its reason has gone
(a limit reset, say) or its account can no longer take the machine. Once a machine has switched, by request
or not, the request is done. The server times all this by its own clock, from when it heard of a switch. An approved machine reporting automation on gets its part as an optional `account_plan` in
`SnapshotResponse`, for enabled providers only: the account it should be on, then its fallbacks, with
blocked models, observation times, whether its live account is out and where to leave it. `paced`
says the server has timed the move, so the machine acts at once, but unless its account is out it goes
only to the first one. If that one has no fresh reading, the machine's own account takes its place, so
a gap never sends it somewhere the planner did not choose. An instruction to leave expires with the readings
or the limit behind it, and any switch since the plan was made voids it. A plan without it (from an older server) waits out the older 30-minute stay and stable delay. An older
observer can't follow a planned move, so it gets no plan and stays put until it is updated. The plan's version is the server receipt time in milliseconds and it expires
after five minutes. A move that has not happened in 10 minutes is given up, and that account goes to the end of the
machine's list for an hour. The machine uses
the server receipt time to put the plan on its own clock and discards replies for a previous login.

The machine worker takes the first usable login for each enabled provider. It considers
models used with that provider in the past five minutes. Stale or missing plans,
revocation or `AOC_QUOTA=off` cancel pending work, including during verification.
The worker uses the manual lock and recovers each provider's journal at startup. It checks the login
inventory every three minutes, on changes and before switching. The machine persists
the switch times, highest plan version and local stops. Failed checks back off per slot from one
minute to 16 minutes. Confirming a refusal requires a second refusal for that login between
one and 30 minutes later. A cancelled move adds no backoff.

Claude's [StopFailure](https://code.claude.com/docs/en/hooks#stopfailure) reports a category
and optional text. Clear subscription-limit stops exclude the account until its known reset
or a newer reading with room. A generic rate limit requests a fresh reading. Overloads are
ignored. Only the classification enters the local switching logic.

The optional `account_status` in `TelemetrySnapshot` carries opaque keys, login availability
and deadlines. Each provider reports its automation state, last switch and reason for waiting. The server
records missing choices and sign-ins expiring within three days alongside the machine snapshot.

**One renewable copy.** A renewal token works once, so two copies of a login will break each other.
A login is either parked or live, never both. The slot is marked checked out while its login is
live, and the private recovery copy a switch makes is deleted once the switch is verified.

**Switching Claude**, as a journaled transaction (prepared, outgoing saved, installed, verified,
committed; the journal holds ids, never tokens) that can resume from a crash at any step:

1. Have the CLI check and renew the parked login in its own folder, and confirm that it worked.
   If not, ask for a sign-in; the live login is untouched.
2. Take Claude Code's own locks in its order, and re-read the live login.
3. Save the live login to its own slot, by verified account id. If the live login is unknown,
   changed by hand, or not a subscription, stop and ask; never adopt or overwrite it.
4. Write the login, then only `oauthAccount` in `~/.claude.json`. Read both back.
5. If a step fails, put the outgoing login back, unless it was renewed meanwhile.

- **Windows:** a file held open cannot be replaced. Retry briefly, then put the switch off.
- **macOS:** use the system `security` tool, as Claude Code does, so reads raise no prompt. If the
  Keychain is locked, put the switch off. Parked folders keep a fixed path, because the Keychain
  entry is named after it.

**Switching Codex.** AOC supports one ChatGPT session in a regular `auth.json` file. It
refuses symlinks and nonempty `other_sessions`. AOC never logs Codex out or signs in
inside the live home. It checks the parked login before locking the live home. It takes
exclusive file locks on `auth.lock` then `auth.json.lock` and leaves both files in place.

Codex can renew outside these locks. AOC defers from six minutes before access token expiry
through two minutes after expiry. It checks again under the locks. This wait leaves the
slot's retry history alone.

Running processes keep their old login. At renewal Codex checks the account again and can
fail. New processes use the new login. AOC never kills or restarts Codex. The owner reloads
open VS Code windows. A resumed session keeps its creator's ID, so after a switch only
sessions started after the last switch supply local figures. A switch also invalidates
cached Codex readings.

**Setup.** Automation starts off for each provider. `auto on`, `auto off` and `auto status`
accept an optional `claude` or `codex`. Without a provider, `on` enables each provider with
a recorded live login and another usable login. Enabling Claude and switching Claude by
hand set `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1` in user settings. Manual `use` pauses only
its provider. Each provider has its own timing, cap, stops, plan version and retry history.
The old flat `auto.json` supplies Claude's state. Codex starts off. Only Claude uses hook
stops. Codex relies on quota readings.

**Wall.** Open a machine to see its accounts, whether switching is on, and its last five
reported switches. AOC keeps 30 days of history. If two switches happen between heartbeats,
only the last one is reported. A tile warns when switching is on and the next login is missing
or unusable, or a login expires within three days. Pause and resume from the machine's terminal.

When every fresh Claude or Codex reading is out, the wall shows one warning for that provider.
An account that had room at its last reading, up to 30 minutes ago, holds the warning back.
It names the next weekly reset, counts unread accounts and lists machines where extra usage
can bill. A model limit alone does not trigger it. Devices with quota alerts on get a separate
push, even when other alerts are grouped. A restart preserves the warning and pending pushes.

Any fresh account with room clears the warning. Another warning needs a reading below 95%
on all general limits or a passed reset. With no fresh readings, AOC starts no warning
and keeps an existing one for 30 minutes. It returns without another push if they are
still out. Turning quota collection off hides the warning.

## Costs and risks

- **Sign-ins.** A Claude sign-in lasts about 29 days, so accounts x machines browser sign-ins a
  month. Alternative, declined: one holder (the collector) renews and hands each machine a short-lived access
  token, so accounts x 1. It works in the test above (the copies had no renewal token), but
  credentials would cross the tailnet, against AOC's ground rule, and an outage of the holder
  longer than a token's life (about 8 hours) signs the fleet out. Both reviewers and the owner chose per-machine sign-ins.
- **Provider limits.** OpenAI limits paid accounts per device (number not published) and its terms
  bar circumventing rate limits; Anthropic's rules target resale, proxying and tools that collect
  other people's logins. The README should tell users to check their own plan's terms.
- **The setting is new** (2.1.339) and missing from the environment-variable reference. If a Claude
  Code update breaks it, sessions stop until forked. The pilot checks it after updates.

## Alternative considered

[claude-swap](https://github.com/realiti4/claude-swap) (MIT) does the Claude half per machine, with a
`consume-first` strategy that matches the rule above. It polls usage from every machine for every
account, has no Codex, and does not know about the fleet. Its lock handling is a useful reference.

## Order of work

1. Read every window. Simulate the rule on the server and log what it would do. This touches no login.
2. Pilot by hand (`aoc accounts add/list/use`) on one Windows machine, then one Mac.
3. Automatic switching on the pilot machines.
4. Codex.
5. The fleet, one machine at a time.
6. Plan each machine on the server. Replayed against two weeks of the fleet's usage first: the same
   accounts were used up without the fleet moving together. With two small accounts in the mix there
   were about a quarter of the switches, and at most 2 machines joined an account within 5 minutes instead of all.

**The pilot passes when**, in the real VS Code extension with subagents, several windows and a
session over 4 hours old:

- the next Claude turn uses the new account, and still does after a reload;
- new Codex commands use the new account. The VS Code panel follows after a reload;
- repeated A, B, A switches across real renewals lose no login and no turn, and leave the
  collector signed in;
- killing AOC at every step, switching by hand meanwhile, a locked file or Keychain, and a server
  outage all recover;
- there are no Keychain prompts and no paid extra usage;
- the setting still works after a Claude Code update.
