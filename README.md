# Agent Operations Center

Real-time awareness across development machines and AI coding agents.

## Dev-Loop Quickstart

### Prerequisites
- Rust toolchain (`cargo` / `rustc`)
- [Bun](https://bun.sh) (v1.4+)
- Docker / OrbStack (for local PostgreSQL 17)

### 1. Start local PostgreSQL 17

```bash
docker compose -f deploy/docker-compose.yml up -d db
```

Postgres binds to `127.0.0.1:5434` by default (override via `AOC_DB_PORT`). Default connection string:
`postgres://aoc:aoc@127.0.0.1:5434/aoc`

### 2. Install JS dependencies and start the dev loop

```bash
bun install
bun run dev
```

This runs both:
- **Hono API server** on `http://127.0.0.1:3001` (`bun --watch`):
  - `GET /api/v1/health`
  - `GET /api/v1/stream` (SSE heartbeat comment every 15s)
- **Vite React dashboard** on `http://127.0.0.1:5173` (HMR, proxies `/api` to Hono)

### 3. Build Rust workspace

```bash
cargo build
```

Binaries built:
- `aoc` (`apps/observer`) — observer CLI (`run`, `status`, `doctor`, `hooks`, `emit`, `signal`)
- `aoc-sim` (`crates/sim`) — synthetic fleet generator

### 4. Protocol TypeScript export & fixtures

```bash
# Re-export ts-rs bindings from crates/protocol into packages/protocol/generated/
bun run codegen:protocol

# Generate protocol v0 fixtures (Rust -> fixtures/protocol/*.json)
bun run fixtures:protocol

# Generate golden signing fixtures (Rust -> fixtures/signing/*.json)
bun run fixtures:generate

# Verify golden signing fixtures and tamper-rejection checks in Bun
bun run verify:fixtures
```

### 5. Database migrations (Drizzle / PostgreSQL)

```bash
# Generate SQL migrations from apps/server/src/db/schema.ts into apps/server/drizzle/
bun run db:generate

# Apply pending migrations to the dev PostgreSQL database (127.0.0.1:5434)
bun run db:migrate

# Or push schema changes directly during rapid local iteration
bun run db:push
```
