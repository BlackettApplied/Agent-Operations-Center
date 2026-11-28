## Attention Signals (AOC)

When you are genuinely blocked on the human, run:
`aoc signal --needs playtest|review|auth|input "<what needs attention and where>"`
- Use `playtest` to test a build/scene, `review` for a plan/diff decision, `auth` for login/2FA/secrets, and `input` for missing requirements.
- Keep messages under 240 chars, state the action and target clearly, and never include secrets or tokens.
- As soon as you are unblocked or the issue is resolved, run `aoc signal --clear`.
