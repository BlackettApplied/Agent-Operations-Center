## Attention Signals (AOC)

When you are genuinely blocked on the human — or when a headless run finishes with something the human needs to inspect or decide — run:

```sh
aoc signal --needs playtest|review|auth|input "<action and target>"
```

- `playtest`: a build, scene, or runtime behavior needs human testing.
- `review`: a plan, architecture choice, or diff needs a human decision before continuing.
- `auth`: login, 2FA, permissions, or credentials are required.
- `input`: missing requirements or an ambiguous product decision blocks progress.
- Keep the message under 240 characters, name the concrete action and target, and never include secrets, tokens, or URL credentials.
- Do not signal for routine tool approvals or normal turn completion — hooks already report those.
- When unblocked or the issue is resolved, clear it with `aoc signal --clear` (interactive session signals also auto-clear on the next user prompt; headless signals remain visible on the machine until cleared).
- Run it once. If it fails (for example inside a sandbox, or `aoc` is not found), do not retry, change the command, or ask for elevated permissions: AOC also picks the signal up from your tool hook. Just mention the signal in your reply.
