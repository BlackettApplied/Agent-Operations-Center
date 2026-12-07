#!/usr/bin/env bash
set -euo pipefail

# Starts (or recreates) the PostgreSQL 17 container for AOC on the server.
# Postgres is NOT published on any host port; it is reachable only inside aoc-net.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${AOC_APPDATA_DIR:-}" && "$(basename "$SCRIPT_DIR")" != "scripts" ]]; then
  echo "[aoc-db] Refusing to derive data directory from '${SCRIPT_DIR}' (expected a 'scripts' directory)." >&2
  echo "[aoc-db] Copy these scripts to <data dir>/scripts/ or set AOC_APPDATA_DIR." >&2
  exit 1
fi
APPDATA_DIR="${AOC_APPDATA_DIR:-$(dirname "$SCRIPT_DIR")}"
PGDATA_DIR="${APPDATA_DIR}/pgdata"
SECRETS_DIR="${APPDATA_DIR}/secrets"
NETWORK_NAME="${AOC_NETWORK:-aoc-net}"
CONTAINER_NAME="${AOC_DB_CONTAINER:-aoc-postgres}"
PG_IMAGE="${AOC_PG_IMAGE:-postgres:17}"

if [[ ! -f "${SECRETS_DIR}/db_password" ]]; then
  echo "[aoc-db] Missing ${SECRETS_DIR}/db_password. Run setup.sh first." >&2
  exit 1
fi

if ! docker network inspect "${NETWORK_NAME}" >/dev/null 2>&1; then
  echo "[aoc-db] Network ${NETWORK_NAME} missing. Run setup.sh first." >&2
  exit 1
fi

case "${CONTAINER_NAME}" in aoc-*) ;; *) echo "[aoc-db] refusing to manage container '${CONTAINER_NAME}': AOC only touches names starting with aoc-" >&2; exit 1 ;; esac
docker rm -f "${CONTAINER_NAME}" >/dev/null 2>&1 || true

echo "[aoc-db] Starting ${CONTAINER_NAME} (${PG_IMAGE})..."
docker run -d \
  --name "${CONTAINER_NAME}" \
  --network "${NETWORK_NAME}" \
  --restart unless-stopped \
  -v "${PGDATA_DIR}:/var/lib/postgresql/data" \
  -v "${SECRETS_DIR}:/run/secrets:ro" \
  -e POSTGRES_USER=aoc \
  -e POSTGRES_DB=aoc \
  -e POSTGRES_PASSWORD_FILE=/run/secrets/db_password \
  "${PG_IMAGE}"

echo "[aoc-db] Waiting for Postgres to become ready..."
for i in $(seq 1 30); do
  if docker exec "${CONTAINER_NAME}" pg_isready -U aoc -d aoc >/dev/null 2>&1; then
    echo "[aoc-db] ${CONTAINER_NAME} is ready."
    exit 0
  fi
  sleep 1
done

echo "[aoc-db] Timed out waiting for ${CONTAINER_NAME}; check \`docker logs ${CONTAINER_NAME}\`." >&2
exit 1
