# Automatic account switching

Status: approved by the owner on 2026-12-22, with sign-ins kept on each machine and only the
providers' own tools used to sign in. The simulation runs (`bun run quota:simulation` in the server
container) and `aoc accounts` is built. Next: the pilot by hand, step 2 below.

## Problem

The owner has several Claude and several Codex subscriptions and signs machines in and out by
hand as each week runs down. Machines should move themselves to the right account. To protect
priority work the owner pauses other machines by hand; AOC does not ration.

## Rule

Per provider, the fleet uses **the account whose week resets soonest and still has room**.

- **Every limit counts**, not only the week: the per-model and 5-hour windows where a plan has
  them. Claude's Ultra plans report a week for all models and a second week for one model, and no
  5-hour window. AOC reads only the first today, so the readers, protocol and storage grow first.
- **Leave** at 97% of any window, or earlier when the fleet's recent pace would pass 100% before
  the next reading. A limit stop from a session counts as out at once; a brief throttle does not.
  A stop on one model moves only machines working with that model.
- **Go back** to a sooner-resetting account only after a real reset or when its fullest window is
  under 80%, from two fresh readings, and after at least 30 minutes on the current account.
  Running out overrides the 30 minutes.
- **Readings:** the collector's win over a machine's. One older than 5 minutes is skipped, and so is
  one from before a reset that has passed. One bad reading must not freeze the rest, and a missing one is
  no reason to leave: stay until the current account has gone unread for 30 minutes.
- **Unused accounts** can have no reset time yet, because the week starts on first use. They come last.
- **Nothing has room:** stay put, alert once, move when the first account resets. Staying put can
  spend paid extra usage where it is on. The owner keeps that for emergencies only, so the alert
  says when an account that would bill is the one in use, and AOC never counts it as room.
- Machines move a few at a time, at most two automatic switches an hour each.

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
panel's app server has to be restarted.

Not yet tested: Windows, the macOS Keychain, the real extension (one report says a long-running
one kept its old login for hours), running subagents, and restarting Codex's app server.

## Design

**Logins stay on the machine.** Each machine has its own sign-in for every account, made by the
provider's own CLI:

```sh
aoc accounts add claude      # `claude auth login` in a private folder
aoc accounts add codex       # `codex login`
aoc accounts list
aoc accounts use <account>   # switch by hand
```

Some machines have no `claude` or `codex` command, only the copy inside each VS Code extension.
AOC uses that copy when there is no other.

Parked logins live in `<data>/logins/<provider>-<n>`, one private folder each (on macOS Claude
Code keeps them in the Keychain under that folder's own entry). This reuses the collector's
staged sign-in, locks and recovery. AOC moves logins between the parked and live places. It
does not send, print or renew them, and proxies nothing.

**The server ranks, the machine acts.** `SnapshotResponse` carries a ranked list of opaque account
keys per provider, with a version and an expiry. The machine takes the first one it holds a
login for and has not itself been limited on, and reports what it did. A stale list, a server
outage, revocation or `AOC_QUOTA=off` cancels a pending switch. Auto-switch is turned on at the
machine; the wall can only pause it. A manual switch pauses automation there until resumed.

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

**Switching Codex:** the same with `auth.json`, never `codex logout` or a bare `codex login`, which
revoke the outgoing login. Codex has no lock to share, so re-read just before writing. New runs use
the new login. For the VS Code panel, AOC first only tells the owner that a window reload is
needed. Restarting its app server automatically comes later, if the pilot shows it is safe:
match only the server under VS Code's extension host, require no turn, approval or subagent in
any of its threads, never force-kill, and confirm the account after it returns.

**Setup:** `aoc hooks install` adds `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1` to the user-level
`~/.claude/settings.json`, only on machines with auto-switch on. It tells Claude Code that sharing
a conversation between these accounts is fine, which is the owner's choice to make.

**Wall:** pause and resume per machine; a warning when a machine lacks a login
for the chosen account or one expires within 3 days; a note of each switch and why; one alert
when every account of a provider is out.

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

1. Read every window. Simulate the rule on the server and log what it would do, through at least
   one weekly reset. This touches no login.
2. Pilot by hand (`aoc accounts add/list/use`) on one Windows machine, then one Mac.
3. Automatic switching on the pilot machines.
4. Codex.
5. The fleet, one machine at a time.
6. Use up what is left. When every account of a provider is past 97%, go round them again, soonest
   reset first, and work through the last few percent. Accounts without paid extra usage can run
   until the provider stops them. Those with it must be left before 100%, by projected pace, because
   going over bills the owner. One pass only, so machines do not bounce between nearly empty accounts.

**The pilot passes when**, in the real VS Code extension with subagents, several windows and a
session over 4 hours old:

- the next turn is served by the new account, and still is after a reload;
- repeated A, B, A switches across real renewals lose no login and no turn, and leave the
  collector signed in;
- killing AOC at every step, switching by hand meanwhile, a locked file or Keychain, and a server
  outage all recover;
- there are no Keychain prompts and no paid extra usage;
- the setting still works after a Claude Code update.
