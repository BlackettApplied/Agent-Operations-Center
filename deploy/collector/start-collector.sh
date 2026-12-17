#!/usr/bin/env bash
set -euo pipefail

# Use the server's site settings, but share neither its secrets nor its volume.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${AOC_APPDATA_DIR:-}" && "$(basename "$SCRIPT_DIR")" != "scripts" ]]; then
  echo "Copy this script to <data dir>/scripts/ or set AOC_APPDATA_DIR." >&2
  exit 1
fi
APPDATA_DIR="${AOC_APPDATA_DIR:-$(dirname "$SCRIPT_DIR")}"
ENV_FILE="${AOC_ENV_FILE:-${APPDATA_DIR}/aoc.env}"
if [[ -f "$ENV_FILE" ]]; then
  # shellcheck source=/dev/null
  source "$ENV_FILE"
fi

NETWORK="${AOC_NETWORK:-aoc-net}"
SERVER="${AOC_SERVER_CONTAINER:-aoc-server}"
NAME="${AOC_COLLECTOR_CONTAINER:-aoc-collector}"
IMAGE="${AOC_COLLECTOR_IMAGE:-aoc-collector:latest}"
DATA="${APPDATA_DIR}/collector"
: "${AOC_AUDIENCE:?Set AOC_AUDIENCE to the server signing audience in aoc.env}"
if [[ "$NAME" != aoc-* || "$NAME" == "$SERVER" || "$NAME" == "${AOC_DB_CONTAINER:-aoc-postgres}" ]]; then
  echo "Choose a separate collector container name starting with aoc-." >&2
  exit 1
fi
docker network inspect "$NETWORK" >/dev/null
docker image inspect "$IMAGE" >/dev/null
if [[ -L "$DATA" ]]; then
  echo "Refusing a symlink for the collector data directory." >&2
  exit 1
fi
(umask 077 && mkdir -p "$DATA")
if docker container inspect "$NAME" >/dev/null 2>&1; then
  if [[ "$(docker inspect -f '{{index .Config.Labels "aoc.role"}}' "$NAME")" != collector ]]; then
    echo "Refusing to replace an unrelated container." >&2
    exit 1
  fi
  docker stop --time 90 "$NAME" >/dev/null
  docker rm "$NAME" >/dev/null
fi
# Restrict the mount before adopting any copied CLI homes. Do not follow
# links or give the running collector root privileges.
docker run --rm --network none --user 0:0 --entrypoint sh \
  --mount "type=bind,src=$DATA,dst=/data" "$IMAGE" -ec '
    chmod 0700 /data
    chown -hR 10001:10001 /data
  '
docker run -d --name "$NAME" --label aoc.role=collector \
  --network "$NETWORK" --restart unless-stopped --stop-timeout 90 --init \
  --mount "type=bind,src=$DATA,dst=/data" \
  -e AOC_AUDIENCE="$AOC_AUDIENCE" \
  "$IMAGE" --server "http://${SERVER}:3001"

echo "Check docker logs $NAME for the enrollment code and fingerprint."
