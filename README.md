# Agent Operations Center

**A real-time dashboard for every AI coding agent on every machine you own.**

Running AI agents on more than one machine? Want to be at the keyboard for the decisions that matter, and not babysitting every screen in between? Then Agent Operations Center is for you: reliable alerts and an at-a-glance view of your whole fleet.

AOC watches Claude Code, Codex, Grok and Antigravity across your machines and tells you the moment one needs you: a permission prompt, a finished turn, a build ready to playtest. One click opens that machine in RustDesk. When you're away, your phone buzzes.

![The wall: agents that need you on top, finished turns and working agents below, machines and accounts along the bottom](docs/images/wall.png)

## What you get

- **Needs you, at a glance.** Permission prompts and agents asking for you rise to the top. Finished turns wait under *Your move*; everything else is *Working*.
- **Agents under agents.** Headless Claude, Codex and Grok runs that an agent starts sit in its card. The closed line names what they're on; click it to see each one.
- **Jump straight there.** *Connect* opens the machine in RustDesk.
- **Alerts on your phone.** Install the wall as an app and get a push when an agent needs you, a machine goes missing, or an account runs out of quota.
- **Every account's week.** How much of each Claude Code, Codex, Grok and Antigravity account's weekly quota is left, its history, and what the week was worth at API prices.
- **Fleet health.** CPU, RAM and GPU per machine, and which machines are holding your agents back.
- **Agents can call you.** `aoc signal --needs review "Check the migration plan"` puts a card on the wall.
- **Agents can reach each other.** `aoc threads` shows them who is on what, and `aoc message` puts a note in another Claude thread's inbox, on any machine and any account. AOC uses the same path to ask for a cleanup when a disk runs low, and to check in on a thread that has gone quiet. [Off until you turn it on.](#messages-between-agents)

![Fleet metrics: findings, agents over time, weekly quota per account](docs/images/metrics.png)

## Private by design

- **Yours, on your network.** AOC runs on your machines, inside your own [Tailscale](https://tailscale.com) network. There is no AOC cloud, account or telemetry, and the wall is never meant to face the internet. Your prompts and your agents' messages stay at home.
- **For one person.** It's built for an individual running their own fleet, not a team.
- **Run it from source.** Clone it, build it, run it. You don't have to trust anyone's binaries, and when you or your agents improve something, send it back.

The server downloads public model prices from [LiteLLM](https://github.com/BerriAI/litellm). End-to-end encrypted phone alerts go through your browser's push service. Each machine asks Anthropic for its Claude Code quota using its existing login and reads Codex and Antigravity quota locally. The optional [account collector](#account-collector) uses Claude Code and Codex to sign in, renew logins and read quota from Anthropic and OpenAI. The [account commands](#switch-accounts) use those same two CLIs. On machines with Grok and in the collector, Grok’s own CLI asks for the plan’s usage and renews its login. For device sign-in, the collector’s Grok CLI contacts `api2.cursor.sh` and gives you a link on `cursor.com`. With automatic switching enabled, the observer checks parked logins through each provider's CLI. These are AOC's only outside connections.

## How it works

- **Observer** (`aoc`, Rust): a small service on each machine. It reads agent hooks, transcripts and processes, and reports to the server with a signed key.
- **Server** (Bun + PostgreSQL, in Docker): one always-on machine on your tailnet. It keeps the state and serves the wall.
- **Wall** (React): open it in any browser on your tailnet, or install it on your phone.

## Set it up

You need Tailscale on every machine, Docker on the server, RustDesk on the machines you want to reach, and Rust and [Bun](https://bun.sh) to build. Observers run daily on macOS and Windows; Linux should work but hasn't been tried yet.

**Tip: set up every machine from one keyboard.** Add your SSH public key to GitHub (*Settings → SSH and GPG keys*). GitHub publishes it at `https://github.com/<you>.keys`, so one line on each new machine lets you SSH in from your main one, anywhere on your tailnet:

```sh
mkdir -p ~/.ssh && curl -fsS https://github.com/<you>.keys >> ~/.ssh/authorized_keys
```

On Windows, turn on OpenSSH Server first ([how](docs/onboarding-a-machine.md#working-over-ssh)). The repo is public, so cloning it needs no key.

1. **Server.** On an always-on machine in your tailnet, follow [deploy/server](deploy/server/README.md). Note the wall's address, `http://<tailscale-ip>:3001`.
2. **Each machine.** Clone the repo and build the observer:
   ```sh
   cargo build --release -p aoc-observer
   ./target/release/aoc install                       # puts aoc on your PATH (Windows: open a new terminal)
   aoc service install --server http://<tailscale-ip>:3001
   aoc hooks install --provider claude
   aoc hooks install --provider codex
   aoc hooks install --provider grok                   # if installed, in trusted folders only
   aoc status                                         # shows a verification code
   ```
3. **Approve it.** Open *Pending* on the wall, check the code matches, approve.
4. **Optional.** Add [agent-snippet.md](docs/agent-snippet.md) to your agents' global instructions so they know when to `aoc signal` you. For phone alerts, serve the wall over HTTPS with `tailscale serve` and add it to your home screen.

More detail: [Onboarding a machine](docs/onboarding-a-machine.md).

## Messages between agents

Messages are off on each machine until you turn them on there:

```sh
aoc messages on                # also: off, status
```

This sets `crossSessionInbound` to `accept` in that machine's Claude Code user settings, so a thread reads its messages without asking you each time. `off` puts the setting back. Your agents can then use:

```sh
aoc machines                   # load and free disk space
aoc threads                    # who is working in your workspace; --all for everyone
aoc message "Build fixes" "The new build is on the test server."
aoc task "Weather: storm swell" # say what this thread is on
aoc find "shader cache"        # the thread, open or closed, where that was worked on
```

A workspace is the GitHub organization a thread's folder belongs to. Click a folder's name on the wall to put it in another workspace or give the organization a friendlier name. The wall groups threads by workspace, and shows the project and task an agent names with `aoc task`.

Claude reads a message as a note from another agent, never as you, so it can't approve anything. Only Claude Code threads can receive one. *Messages*, at the bottom of the wall, lists the last day's, newest first, up to 50.

AOC writes three messages itself, and only to threads that are working:

- **Low disk:** at 25 GB free, and again at 10 GB.
- **Low memory:** when less than 1 GB has been free for about a minute, in case a script is running away. It's only a note: nothing on the wall changes, and your phone stays quiet.
- **Check-in:** after 55 minutes without a word. If three in a row change nothing, the wall marks the thread and your phone gets an alert.

## Switch accounts

Set up each machine from a terminal. Manual switching works without the daemon. Check your plan's terms before using several subscriptions.

```sh
aoc accounts add claude
aoc accounts add codex         # optionally add --device-auth
aoc accounts list
aoc accounts use claude-2      # also accepts a label or a unique part of it
```

Record your current login, then answer **yes** to sign in to another account. Choose the next account in the browser. Repeat `add` for each additional login. Signing in by hand over the live login can lose the previous one. AOC keeps each additional login in a private folder under `<data>/logins` or in the macOS login Keychain. Use the same `CLAUDE_CONFIG_DIR` and `CODEX_HOME` for your terminal and the daemon.

If you sign in by hand, `list` flags the change. Run `add` to record the live login and retire its older parked copy. Run `add` for a login that needs a fresh sign-in, too. AOC checks parked logins online through the provider's CLI before switching. A temporary failure leaves the current login in place. After an interruption, run `list` to recover and see whether a replacement is waiting for `use`.

Claude switches enable `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1` in user settings so conversations can continue across your accounts. Claude may re-read the conversation at full cost.

Codex needs one ChatGPT login in a regular `auth.json` file. AOC refuses symlinks, multiple saved sessions, API keys and keyring storage. Near a token renewal, wait a few minutes and try again.

New Codex commands use the new login. Running processes keep their old login and can fail at renewal. Reload existing VS Code windows to change the panel's account. AOC never restarts Codex. After a switch, only sessions started since that switch supply local Codex quota.

### Automatic switching

Automation starts off on each machine. Record a live login and add a second usable login for each provider you want to enable. Run the observer on an approved machine.

```sh
aoc accounts auto on codex
aoc accounts auto status
aoc accounts auto off claude
aoc accounts auto on           # enable each provider that qualifies
```

Each command accepts `claude` or `codex` after the action. Omit the provider for both. Enabling Claude sets the user setting above. A manual `use` pauses only that provider until the next `auto on`. Both `list` and `auto status` show the states.

If `auto status` says it cannot read `auto.json`, automation is off. Manual commands and switch recovery still work. Run `aoc accounts auto off` to replace a damaged settings file before enabling automation again.

The observer follows the server's quota ranking, skipping unavailable logins and limits for models in use. It normally stays at least 30 minutes, then waits up to five more minutes to stagger moves across machines. Running out skips both waits. Each provider has a cap of two automatic switches per hour. Without a fresh plan or with `AOC_QUOTA=off`, it stays put. Paid extra usage never counts as available quota. If every account is out, continuing to work can still incur charges.

Click a machine to see its accounts and last five switches. A warning on the tile tells you when to sign in again. If every Claude or Codex account AOC can read is nearly out, the wall shows the next weekly reset and where extra usage can bill. Turn on quota alerts to get the warning on your phone too.

## Account collector

An optional Linux container keeps weekly quota visible for up to 64 Claude Code, Codex and Grok accounts, even when no dashboard machine is signed in. It uses its own logins. Machine rings still show the accounts in use on each machine. The Accounts row warns when a reading is late, a login needs attention or the collector goes offline.

[Set up the collector](deploy/collector/README.md) on the server host. Approve it on the wall, then add accounts from a terminal. You can revoke it in Settings.

## Quota sources

AOC checks Grok 2.0 or later with `grok usage --json` at most once every five minutes. The server shows only weekly usage, so a monthly Grok plan shows no figure. AOC counts Grok tokens from local session usage files, once per turn and model across forks and resumes. It attributes them to the account signed in when it reads them. Account switching is limited to Claude Code and Codex.

Other quota figures come from places the providers don't document: Claude Code's own login and usage endpoint, Codex's session logs, and Antigravity's local service. They can change or break at any time. To pause quota collection on all machines and collectors, set `AOC_QUOTA=off` in the server's `aoc.env` ([deploy/server](deploy/server/README.md)) and restart the server. Account cards disappear and token usage keeps working.

## Development

```sh
docker compose -f deploy/docker-compose.yml up -d db   # PostgreSQL on 127.0.0.1:5434
bun install && bun run dev                             # API on :3001, wall on :5173
cargo build                                            # observer and simulator
```

`?fixture=attention` (and the other demo scenes) shows the wall with made-up data, no server needed. The spec, protocol and design notes are in [plans/](plans/).

## Contributing

Fixes and improvements are welcome, especially the ones your agents make while running AOC. Open a pull request against `dev`. [AGENTS.md](AGENTS.md) has the build, the tests and the ground rules, for you and your agents. To report a security problem privately, use *Report a vulnerability* on the Security tab.

**Keeping your setup private.** Nothing personal needs to live in tracked files:
- Server settings go in `<data>/aoc.env`, and each machine's observer settings in `~/.aoc`.
- Your agents' notes go in `.claude/` or `CLAUDE.local.md`, and your own scripts in `.aoc-dev/`. All of these are gitignored.

A GitHub fork of a public repo is always public. If you want a private copy, clone the repo and push it to a private repository of your own. When you have something to send back, push that branch to a public fork and open the pull request from there. Check the diff for anything personal first.

## License

[Apache License 2.0](LICENSE). See [NOTICE](NOTICE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
