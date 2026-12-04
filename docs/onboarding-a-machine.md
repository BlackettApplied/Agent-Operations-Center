# Onboarding a machine

How to add a machine to the fleet so its agents show up on the wall. It takes about ten minutes. The steps are run from the command console (a machine with the repo checked out and SSH access to the fleet).

**Before you start**, the new machine needs:

- Tailscale, connected to the tailnet.
- SSH from the console, key-based (`ssh -o BatchMode=yes <host> hostname` succeeds).
- RustDesk installed (for Connect on the wall).
- The agents it will run (Claude Code, Codex, Antigravity), installed and signed in.

Throughout, `<server>` is the wall's observer URL, i.e. the `server_url` in `~/.aoc/config.toml` on any enrolled machine.

## 1. Look at the machine

```sh
ssh <host> 'uname -a 2>/dev/null || ver'
```

Then check for `cargo`, `git`, `claude`, `codex` and `agy`, and whether `~/.claude/CLAUDE.md` and `~/.codex/AGENTS.md` already exist.

- **macOS:** use `zsh -lc "command -v …"` so `~/.local/bin` is on PATH.
- **Windows:** the SSH shell is usually `cmd.exe`, so use PowerShell through `-EncodedCommand` for anything non-trivial. Some machines have PowerShell 7 set as OpenSSH's default shell instead (`HKLM:\SOFTWARE\OpenSSH` `DefaultShell`); check which before running commands, because `cd /d` and `&` mean different things there.
- **Windows without SSH:** have someone at the machine run, in an elevated PowerShell, `Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0`, then `Set-Service sshd -StartupType Automatic; Start-Service sshd`, and add the console's public key to `C:\ProgramData\ssh\administrators_authorized_keys` (for an admin account) with `icacls <file> /inheritance:r /grant Administrators:F /grant SYSTEM:F`.

## 2. Get the observer binary onto it

- **Has Rust:** copy the source and build there. The fleet deploy script does the same on every update.
  ```sh
  git archive --format=tar HEAD Cargo.toml Cargo.lock apps/observer crates | ssh <host> "mkdir -p ~/aoc-src && tar -xf - -C ~/aoc-src"
  ssh <host> "zsh -lc 'cd ~/aoc-src && cargo build --release -p aoc-observer'"
  ```
- **No Rust (preferred over installing a toolchain):** build on a fleet machine with the same OS and CPU, and copy the result into `~/aoc-bin`.
  - **macOS:** copy `aoc` from an Apple Silicon Mac. Its minimum macOS is 11, so a newer builder is fine.
  - **Windows:** copy both `aoc.exe` and `aocw.exe` from a Windows builder. `aocw.exe` is the windowless service binary.

## 3. Install the binary and the service

macOS (from `~/aoc-src/target/release/aoc` or `~/aoc-bin/aoc`):

```sh
ssh <host> 'zsh -lc "~/aoc-bin/aoc install; ~/.aoc/bin/aoc service install --server <server>; sleep 6; ~/.aoc/bin/aoc status"'
```

What each part does:

- `aoc install` copies the binary to `~/.aoc/bin`, and on macOS links it into `~/.local/bin` so agents can run `aoc signal`.
- `service install` writes the config and starts the background service. That is a LaunchAgent `com.aoc.observer` on macOS, or a Scheduled Task "AOC Observer" on Windows.
- On Windows, run `aoc.exe install` twice if a service is already running, because the first run can't replace a binary that is in use.

`aoc status` prints the enrollment **verification code** and **key fingerprint**. Write them down for step 6.

## 4. Install the agent hooks

```sh
ssh <host> 'zsh -lc "~/.aoc/bin/aoc hooks install --provider claude; ~/.aoc/bin/aoc hooks install --provider codex"'
```

The hooks are appended next to the user's existing hooks, and nothing else is changed.

**Codex asks to trust the new hooks the first time it starts. Someone at the machine accepts that.** Never write Codex hook-trust entries for it, and never use `--dangerously-bypass-hook-trust` or `--trust`.

## 5. Add the attention-signal instructions

The global agent instructions tell agents when to run `aoc signal`. The text is [agent-snippet.md](agent-snippet.md).

- **If `~/.claude/CLAUDE.md` or `~/.codex/AGENTS.md` doesn't exist:** copy the snippet in as that file.
- **If it exists:** append the snippet to it. Never overwrite someone's instructions.

```sh
scp docs/agent-snippet.md <host>:.claude/CLAUDE.md
scp docs/agent-snippet.md <host>:.codex/AGENTS.md
```

## 6. Approve it on the wall (owner)

1. Open **Pending** on the wall.
2. Check that the request's code and fingerprint match step 3, then approve it. A request lasts 15 minutes. After that the observer files a new one by itself, with a new code; run `aoc status` on the machine again to get it.
3. Optionally, give it a short display name in its machine drawer.

## 7. Check it

```sh
ssh <host> 'zsh -lc "~/.aoc/bin/aoc doctor"'
```

Expect each of these:

- hooks `installed` for both agents;
- server `reachable`, with clock skew OK;
- service `running`;
- registration approved.

On the wall, the machine appears in the strip, online. Its RustDesk ID is read from the local install, so Connect works without entering it. For the agents, start one turn in each and watch it appear.

## 8. Fleet bookkeeping (console)

- Add an SSH alias for the host in `~/.ssh/config`.
- Add the machine to the fleet deploy script (`.aoc-dev/deploy-all.sh`, gitignored), so observer updates reach it. Machines without Rust get the copied binary there too.
