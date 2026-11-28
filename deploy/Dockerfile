# Multi-stage build for Agent Operations Center (dashboard + server)
# Build from repository root:
#   docker build -f deploy/Dockerfile -t aoc-server:latest .

FROM oven/bun:1-slim AS deps
WORKDIR /app

COPY package.json bun.lock tsconfig.base.json ./
COPY packages/protocol/package.json ./packages/protocol/
COPY apps/server/package.json ./apps/server/
COPY apps/dashboard/package.json ./apps/dashboard/

RUN bun install --frozen-lockfile

FROM deps AS build-dashboard
COPY packages/protocol ./packages/protocol
COPY apps/dashboard ./apps/dashboard

RUN bun --filter @aoc/dashboard build

FROM oven/bun:1-slim AS runtime
WORKDIR /app

ENV NODE_ENV=production \
    HOST=0.0.0.0 \
    PORT=3001 \
    AOC_DASHBOARD_DIR=/app/apps/dashboard/dist

COPY package.json bun.lock tsconfig.base.json ./
COPY packages/protocol/package.json ./packages/protocol/
COPY apps/server/package.json ./apps/server/
COPY apps/dashboard/package.json ./apps/dashboard/

RUN bun install --frozen-lockfile --production

COPY packages/protocol/src ./packages/protocol/src
COPY packages/protocol/generated ./packages/protocol/generated
COPY apps/server/src ./apps/server/src
COPY apps/server/drizzle ./apps/server/drizzle
COPY apps/server/tsconfig.json ./apps/server/tsconfig.json
COPY --from=build-dashboard /app/apps/dashboard/dist ./apps/dashboard/dist

EXPOSE 3001

HEALTHCHECK --interval=15s --timeout=3s --start-period=15s --retries=3 \
  CMD bun -e 'fetch("http://127.0.0.1:" + (process.env.PORT || 3001) + "/api/v1/health").then(r => process.exit(r.ok ? 0 : 1)).catch(() => process.exit(1))'

WORKDIR /app/apps/server
CMD ["bun", "run", "src/index.ts"]
