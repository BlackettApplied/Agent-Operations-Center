FROM rust:1-trixie AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY apps/observer apps/observer
RUN cargo build --locked --release -p aoc-observer --bin aoc

# Extract the native Linux binaries. Running them directly lets aoc close the
# app server's pipes and reap the actual process, without a Node wrapper.
FROM node:24-trixie-slim AS providers
WORKDIR /cli
RUN npm install --ignore-scripts --no-audit --no-fund \
      @anthropic-ai/claude-code@2.1.351 @openai/codex@0.178.0 \
 && cp "$(find node_modules/@anthropic-ai/claude-code-linux-* -type f -name claude)" /cli/claude \
 && cp "$(find node_modules/@openai/codex-linux-* -type f -name codex)" /cli/codex \
 && chmod 755 /cli/claude /cli/codex
# No ADD --checksum: it needs BuildKit, which Unraid's Docker doesn't have.
RUN node --input-type=module -e ' \
      import { createHash } from "node:crypto"; import { writeFileSync } from "node:fs"; \
      const [url, want] = process.argv.slice(1); \
      const res = await fetch(url); if (!res.ok) throw new Error(`HTTP ${res.status}`); \
      const file = Buffer.from(await res.arrayBuffer()); \
      const got = createHash("sha256").update(file).digest("hex"); \
      if (got !== want) throw new Error(`checksum ${got}`); \
      writeFileSync("/cli/grok", file, { mode: 0o755 });' \
      https://x.ai/cli/unified/agent-host-2.0.31-linux-x86_64 \
      096dcc26c625c745dc045761b5ca3025c2c95b954f049af1de4b4af6ec6287fc

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends bubblewrap ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --uid 10001 collector \
 && install -d -m 0700 -o collector -g collector /data \
 && mkdir -p /etc/codex \
 && printf 'check_for_update_on_startup = false\n[features]\nplugins = false\n[analytics]\nenabled = false\n' > /etc/codex/config.toml
COPY --from=builder /src/target/release/aoc /usr/local/bin/
COPY --from=providers /cli/claude /cli/codex /cli/grok /usr/local/bin/
ENV AOC_DATA_DIR=/data \
    DISABLE_TELEMETRY=1 DISABLE_ERROR_REPORTING=1 \
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 DISABLE_AUTOUPDATER=1 \
    GROK_TELEMETRY_ENABLED=false GROK_ERROR_REPORTING=false GROK_TELEMETRY_TRACE_UPLOAD=false \
    GROK_REMOTE_FETCH=false GROK_EXTERNAL_OTEL=false GROK_DISABLE_AUTOUPDATER=1 GROK_DISABLE_EXPERIMENTS=1
USER collector
WORKDIR /data
ENTRYPOINT ["aoc", "collect", "run"]
