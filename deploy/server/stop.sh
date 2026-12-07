#!/usr/bin/env bash
set -euo pipefail

# Stops and removes AOC containers without touching persistent data or secrets.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${AOC_APPDATA_DIR:-}" && "$(basename "$SCRIPT_DIR")" != "scripts" ]]; then
  echo "[aoc-stop] Refusing to derive data directory from '${SCRIPT_DIR}' (expected a 'scripts' directory)." >&2
  echo "[aoc-stop] Copy these scripts to <data dir>/scripts/ or set AOC_APPDATA_DIR." >&2
  exit 1
fi
APPDATA_DIR="${AOC_APPDATA_DIR:-$(dirname "$SCRIPT_DIR")}"

SERVER_CONTAINER="${AOC_SERVER_CONTAINER:-aoc-server}"
DB_CONTAINER="${AOC_DB_CONTAINER:-aoc-postgres}"

echo "[aoc-stop] Stopping ${SERVER_CONTAINER} and ${DB_CONTAINER}..."
case "${SERVER_CONTAINER}" in aoc-*) ;; *) echo "[aoc-stop] refusing to manage container '${SERVER_CONTAINER}': AOC only touches names starting with aoc-" >&2; exit 1 ;; esac
case "${DB_CONTAINER}" in aoc-*) ;; *) echo "[aoc-stop] refusing to manage container '${DB_CONTAINER}': AOC only touches names starting with aoc-" >&2; exit 1 ;; esac
docker rm -f "${SERVER_CONTAINER}" >/dev/null 2>&1 || true
docker rm -f "${DB_CONTAINER}" >/dev/null 2>&1 || true
echo "[aoc-stop] Stopped. Persistent data remains in ${APPDATA_DIR}."
