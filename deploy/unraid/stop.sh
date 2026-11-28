#!/usr/bin/env bash
set -euo pipefail

# Stops and removes AOC containers without touching /mnt/user/appdata/aoc data or secrets.

SERVER_CONTAINER="${AOC_SERVER_CONTAINER:-aoc-server}"
DB_CONTAINER="${AOC_DB_CONTAINER:-aoc-postgres}"

echo "[aoc-stop] Stopping ${SERVER_CONTAINER} and ${DB_CONTAINER}..."
docker rm -f "${SERVER_CONTAINER}" >/dev/null 2>&1 || true
docker rm -f "${DB_CONTAINER}" >/dev/null 2>&1 || true
echo "[aoc-stop] Stopped. Persistent data remains in /mnt/user/appdata/aoc."
