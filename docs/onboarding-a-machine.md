# Onboarding a machine

How to add a machine so its agents show up on the wall. It takes about ten minutes. Run the steps on the machine itself, or over SSH from your main machine (see [Working over SSH](#working-over-ssh)).

**Before you start**, the machine needs:

- Tailscale, connected to your tailnet.
- RustDesk, if you want *Connect* on the wall to open it.
- The agents it will run (Claude Code, Codex, Grok, Antigravity), installed and signed in.
- Git, [Rust](https://rustup.rs) and a C toolchain to build the observer. Without them, see [No Rust on the machine](#no-rust-on-the-machine).

Throughout, `<server>` is your wall's address, `http://<tailscale-ip>:3001`.

## 1. Build and install the observer

```sh
git clone https://github.com/BlackettApplied/Agent-Operations-Center.git && cd Agent-Operations-Center
cargo build --release -p aoc-observer
./target/release/aoc install
aoc service install --server <server>
aoc status
```

- `aoc install` copies the binary to `~/.aoc/bin` and puts `aoc` on your PATH, so agents can run `aoc signal`. On Windows, open a new terminal afterwards.
- `aoc service install` saves the server address and starts the observer in the background: a LaunchAgent (`com.aoc.observer`) on macOS, a Scheduled Task ("AOC Observer") on Windows. It starts again at every logon.
- `aoc status` prints a **verification code** and **key fingerprint**. You'll check them in step 4.

## 2. Install the agent hooks

Run the commands for the agents you use.

```sh
aoc hooks install --provider claude
aoc hooks install --provider codex
aoc hooks install --provider grok
```

The hooks are added alongside any hooks you already have, and nothing else is changed. The first time Codex starts after this, it asks you to trust the new hooks: accept it.

Grok runs hooks only in trusted folders. AOC owns `$GROK_HOME/hooks/aoc.json`. The default home is `~/.grok` or `%USERPROFILE%\.grok` on Windows. If you set `GROK_HOME`, use the same folder for the service. Grok also runs Claude hooks. AOC counts each event once under Grok. To remove its own hook file, run `aoc hooks remove --provider grok`.

## 3. Tell your agents about signals (optional)

[agent-snippet.md](agent-snippet.md) tells agents when to call you with `aoc signal`. Add it to their global instructions:

- **Claude Code:** `~/.claude/CLAUDE.md`
- **Codex:** `~/.codex/AGENTS.md`
- **Grok** reads `~/.grok/rules/aoc.md`. Skip this if Grok already loads the snippet from Claude’s instructions.

If the file already exists, append the snippet rather than replacing what's there.

## 4. Approve it on the wall

1. Open **Pending** on the wall.
2. Check that the code and fingerprint match `aoc status`, then approve. A request lasts 15 minutes. After that the observer files a new one with a new code; run `aoc status` again to see it.
3. Optionally, give the machine a short name in its drawer.

## 5. Check it

```sh
aoc doctor
```

Expect hooks `installed` for each configured agent, the server `reachable` with clock skew OK, the service `running`, and the registration approved. The machine appears on the wall, online. Its RustDesk ID is read automatically, so *Connect* works without entering it. Start a turn in each agent and watch it appear.

## Getting it back after a reboot

The observer starts when you log in, and so do your agents. Set the machine up so you can reach its login screen from somewhere else:

- **Windows:** Tailscale waits for a login too, unless you turn on *Run unattended*. In an elevated terminal, run `tailscale set --unattended=true`. Then connect with RustDesk and log in.
- **macOS with FileVault:** nothing but SSH runs until the disk is unlocked. From macOS 26, with Remote Login on, `ssh <user>@<mac>` takes your account password (not your key) and unlocks it. Tailscale isn't up yet, so do this from the same local network, or through a machine on it: `ssh -J <always-on-host> <user>@<mac-name>.local`. SSH disconnects while the Mac finishes starting. For a reboot you plan, `sudo fdesetup authrestart` skips the unlock.
- **After a power cut:** set the machine to turn itself back on. On a PC it's a BIOS setting, usually *Restore on AC Power Loss*. On a Mac, run `sudo pmset -a autorestart 1`.

## Updating

```sh
git pull && cargo build --release -p aoc-observer
./target/release/aoc service remove
./target/release/aoc install
./target/release/aoc service install
```

The server address, the machine's key and its approval are kept.

## No Rust on the machine

Build on another machine with the same OS and CPU, copy the result over, and run step 1 from `aoc install` on:

- **macOS:** copy `aoc`. A build from a newer macOS runs on macOS 11 or later.
- **Windows:** copy both `aoc.exe` and `aocw.exe` (the windowless service binary).

## Working over SSH

You can set up every machine from one keyboard. Put your SSH key on each machine first: the README's tip does it with one line. Then run the steps as `ssh <host> '<command>'`.

- **macOS:** use `ssh <host> 'zsh -lc "<command>"'` so your PATH (`~/.local/bin`, cargo) is loaded.
- **Windows:** the SSH shell is usually `cmd.exe`. Some machines have PowerShell 7 instead (`DefaultShell` under `HKLM:\SOFTWARE\OpenSSH`). Check which before running commands: `cd /d` and `&` mean different things in each.
- **Turning on SSH on Windows:** in an elevated PowerShell on the machine, run:
  ```powershell
  Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0
  Set-Service sshd -StartupType Automatic; Start-Service sshd
  ```
  For an administrator account, your public key goes in `C:\ProgramData\ssh\administrators_authorized_keys` rather than `~\.ssh\authorized_keys`. Restrict that file with `icacls <file> /inheritance:r /grant Administrators:F /grant SYSTEM:F`, or sshd ignores it.
