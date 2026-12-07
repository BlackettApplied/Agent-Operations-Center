#!/usr/bin/env bash
set -euo pipefail

# One-time (idempotent) host setup for AOC on the server.
# Follows the appdata + dedicated bridge network pattern.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${AOC_APPDATA_DIR:-}" && "$(basename "$SCRIPT_DIR")" != "scripts" ]]; then
  echo "[aoc-setup] Refusing to derive data directory from '${SCRIPT_DIR}' (expected a 'scripts' directory)." >&2
  echo "[aoc-setup] Copy these scripts to <data dir>/scripts/ or set AOC_APPDATA_DIR." >&2
  exit 1
fi
APPDATA_DIR="${AOC_APPDATA_DIR:-$(dirname "$SCRIPT_DIR")}"
PGDATA_DIR="${APPDATA_DIR}/pgdata"
SECRETS_DIR="${APPDATA_DIR}/secrets"
NETWORK_NAME="${AOC_NETWORK:-aoc-net}"

echo "[aoc-setup] Ensuring directories under ${APPDATA_DIR}..."
mkdir -p "${PGDATA_DIR}" "${SECRETS_DIR}"
chmod 700 "${SECRETS_DIR}"

echo "[aoc-setup] Ensuring Docker network ${NETWORK_NAME}..."
if ! docker network inspect "${NETWORK_NAME}" >/dev/null 2>&1; then
  docker network create "${NETWORK_NAME}"
  echo "[aoc-setup] Created network ${NETWORK_NAME}."
else
  echo "[aoc-setup] Network ${NETWORK_NAME} already exists."
fi

DB_PW_FILE="${SECRETS_DIR}/db_password"
if [[ ! -f "${DB_PW_FILE}" ]]; then
  # Alphanumeric 32-char password avoids URL-escaping surprises
  openssl rand -base64 48 | tr -dc 'A-Za-z0-9' | head -c 32 > "${DB_PW_FILE}"
  chmod 600 "${DB_PW_FILE}"
  echo "[aoc-setup] Generated ${DB_PW_FILE} (0600)."
else
  echo "[aoc-setup] Keeping existing ${DB_PW_FILE}."
fi

OWNER_PW_FILE="${SECRETS_DIR}/owner_password"
if [[ ! -f "${OWNER_PW_FILE}" ]]; then
  echo ""
  echo "[aoc-setup] ACTION REQUIRED: create the owner dashboard password file:"
  echo "  printf '%s' 'YOUR_STRONG_PASSWORD' > ${OWNER_PW_FILE} && chmod 600 ${OWNER_PW_FILE}"
else
  echo "[aoc-setup] Found existing ${OWNER_PW_FILE}."
fi

echo "[aoc-setup] Done."
