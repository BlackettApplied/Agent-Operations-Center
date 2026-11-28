#!/usr/bin/env bash
set -euo pipefail

# One-time (idempotent) host setup for AOC on Unraid.
# Follows the appdata + dedicated bridge network pattern.

APPDATA_DIR="${AOC_APPDATA_DIR:-/mnt/user/appdata/aoc}"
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
