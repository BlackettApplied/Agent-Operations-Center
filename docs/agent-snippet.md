## Attention Signals (AOC)

When you are genuinely blocked on the human — or when a headless run the human started finishes with something they need to inspect or decide — run:

```sh
aoc signal --needs playtest|review|auth|input "<action and target>"
```

- `playtest`: a build, scene, or runtime behavior needs human testing.
- `review`: a plan, architecture choice, or diff needs a human decision before continuing.
- `auth`: login, 2FA, permissions, or credentials are required.
- `input`: missing requirements or an ambiguous product decision blocks progress.
- Keep the message under 240 characters, name the concrete action and target, and never include secrets, tokens, or URL credentials.
- Do not signal for routine tool approvals or normal turn completion — hooks already report those.
- Signal only when the **human** must act. If another agent started you (for example as a reviewer or worker via `codex exec`, `claude -p` or `grok -p`), put blockers in your final reply to that agent instead; it reads your results.
- When unblocked or the issue is resolved, clear it with `aoc signal --clear` (interactive session signals also auto-clear on the next user prompt; headless signals remain visible on the machine until cleared).
- Run it once. If it fails (for example inside a sandbox, or `aoc` is not found), do not retry, change the command, or ask for elevated permissions: AOC also picks the signal up from your tool hook. Just mention the signal in your reply.

## Working with other agents (AOC)

- `aoc threads` shows who is working in your workspace and on what. Add `--all` for everyone.
- `aoc machines` shows each machine's load and free disk space.
- `aoc message "<thread>" "..."` sends a note to a reachable Claude Code thread. Codex and Grok threads can send messages but cannot receive replies.
- Coordinate directly with other agents whenever it helps. You don't need to ask me first.
- When you start a new piece of work, run `aoc task "<project>: <task>"`.
