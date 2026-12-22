# AGENTS.md

Agent Operations Center (AOC) is a real-time dashboard for one person's AI coding agents across their own machines. It runs from source on the owner's Tailscale network. See [README.md](README.md) for what it does.

## Layout

- `apps/observer`: `aoc`, the Rust service on each machine. `adapters/` reads agent hooks, transcripts and processes; `core/` has the daemon, enrollment, metrics, quota and service install; `outbox/` signs and sends events.
- `apps/server`: Bun + Hono + Drizzle on PostgreSQL. It stores state, serves the wall and sends push alerts. Migrations live in `apps/server/drizzle` and run on startup.
- `apps/dashboard`: the React wall. `?fixture=<scene>` shows demo data without a server.
- `crates/protocol`: the wire types. TypeScript bindings in `packages/protocol` and test vectors in `fixtures/` are generated from it.
- `crates/sim`: a simulator for development.
- `deploy/`: the Dockerfile and `deploy/server` scripts. `plans/`: the spec, protocol and design notes.

## Build and test

```sh
docker compose -f deploy/docker-compose.yml up -d db   # PostgreSQL for development
bun install && bun run dev                             # API on :3001, wall on :5173
cargo build --workspace --locked && cargo test --workspace --locked
(cd apps/server && bun run typecheck && bun test)
(cd apps/dashboard && bun run typecheck && bun test && bun run build)
bun run verify:fixtures
```

CI runs the same commands, and all of them must pass.

- **Changing the protocol:** edit `crates/protocol`, then run `bun run codegen:protocol` and `bun run fixtures:protocol`. Commit the generated files.
- **Changing the database:** edit `apps/server/src/db/schema.ts`, then run `bun run db:generate`. Commit the new migration.

## Ground rules

- **Private by design.** AOC never talks to an AOC cloud and has no telemetry. The README lists every connection AOC makes outside the network, including the Claude Code and Codex sign-ins and quota checks with Anthropic and OpenAI that the optional collector and `aoc accounts` make. Don't add to that list. Observers send only what the wall shows. Command lines, environment variables, file contents and provider credentials stay local.
- **Tailnet only.** The deploy publishes the server on the Tailscale IP only, never every interface, and it isn't built to face the internet.
- **One owner.** Don't add multi-user or team features.
- **Cross-platform.** Observers run on macOS and Windows (Linux should work). Handle Windows paths, shells and process trees too.
- **Unofficial quota lookups.** Weekly quota comes from undocumented provider sources and must stay optional. `AOC_QUOTA=off` on the server turns it off on every machine and collector.
- **No personal data in tracked files.** That means hostnames, IPs, tailnet names, user paths and accounts. Site settings go in the untracked `<data>/aoc.env`. Your own agent notes go in gitignored places: `.claude/` or `CLAUDE.local.md` (the tracked `CLAUDE.md` only imports this file).

## Contribute back

If you fix a bug or improve something while running AOC, send it upstream: open a pull request against `dev` on [BlackettApplied/Agent-Operations-Center](https://github.com/BlackettApplied/Agent-Operations-Center). Keep each pull request focused, include tests, and explain why the change is needed. Check the diff for anything personal before you push.

For a bug you can't fix, open an issue saying what happened and what you expected. Include the steps to reproduce, the machine's OS, the agents involved, and `aoc doctor` output. Leave out anything personal.
