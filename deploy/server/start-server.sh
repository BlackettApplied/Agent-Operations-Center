#!/usr/bin/env bash
set -euo pipefail

# Starts (or recreates) the AOC server + dashboard container on the server.
# Publishes on the Tailscale IP (AOC_BIND_IP) and optionally on a home LAN IP
# (AOC_LAN_IP) so devices at home without Tailscale can open the wall.
# Leave AOC_LAN_IP unset/empty to publish on Tailscale only. Observers always use
# the Tailscale address (AOC_AUDIENCE); the LAN address is for the wall in a browser.
# Migrations run automatically on startup.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${AOC_APPDATA_DIR:-}" && "$(basename "$SCRIPT_DIR")" != "scripts" ]]; then
  echo "[aoc-server] Refusing to derive data directory from '${SCRIPT_DIR}' (expected a 'scripts' directory)." >&2
  echo "[aoc-server] Copy these scripts to <data dir>/scripts/ or set AOC_APPDATA_DIR." >&2
  exit 1
fi
APPDATA_DIR="${AOC_APPDATA_DIR:-$(dirname "$SCRIPT_DIR")}"
ENV_FILE="${AOC_ENV_FILE:-${APPDATA_DIR}/aoc.env}"
if [[ -f "$ENV_FILE" ]]; then
  set -a
  # shellcheck source=/dev/null
  source "$ENV_FILE"
  set +a
fi

SECRETS_DIR="${APPDATA_DIR}/secrets"
NETWORK_NAME="${AOC_NETWORK:-aoc-net}"
CONTAINER_NAME="${AOC_SERVER_CONTAINER:-aoc-server}"
DB_HOST="${AOC_DB_CONTAINER:-aoc-postgres}"
IMAGE="${AOC_IMAGE:-aoc-server:latest}"
BIND_IP="${AOC_BIND_IP:-}"
PORT="${AOC_PORT:-3001}"
LAN_IP="${AOC_LAN_IP:-}"
AUDIENCE="${AOC_AUDIENCE:-}"
# Optional HTTPS address for the wall. Web Push sends it as the VAPID contact;
# Apple rejects pushes whose contact is not a real https: or mailto: address.
PUBLIC_URL="${AOC_PUBLIC_URL:-}"
EXCHANGE_URL="${AOC_EXCHANGE_URL:-}"
QUOTA="${AOC_QUOTA:-}"

if [[ -z "${BIND_IP}" ]]; then
  echo "[aoc-server] Missing required AOC_BIND_IP. Set it in ${ENV_FILE} (see aoc.env.example) or in the environment." >&2
  exit 1
fi

if [[ -z "${AUDIENCE}" ]]; then
  echo "[aoc-server] Missing required AOC_AUDIENCE. Set it in ${ENV_FILE} (see aoc.env.example) or in the environment." >&2
  exit 1
fi

if [[ ! -f "${SECRETS_DIR}/db_password" ]]; then
  echo "[aoc-server] Missing ${SECRETS_DIR}/db_password. Run setup.sh first." >&2
  exit 1
fi

if [[ ! -f "${SECRETS_DIR}/owner_password" ]]; then
  echo "[aoc-server] Missing ${SECRETS_DIR}/owner_password. Create it before starting:" >&2
  echo "  printf '%s' 'YOUR_STRONG_PASSWORD' > ${SECRETS_DIR}/owner_password && chmod 600 ${SECRETS_DIR}/owner_password" >&2
  exit 1
fi

if [[ -f "${SECRETS_DIR}/exchange_consult_token" && -z "${EXCHANGE_URL}" ]]; then
  echo "[aoc-server] ${SECRETS_DIR}/exchange_consult_token exists, so AOC_EXCHANGE_URL is required. Set it in ${ENV_FILE} (see aoc.env.example) or in the environment." >&2
  exit 1
fi

if ! docker network inspect "${NETWORK_NAME}" >/dev/null 2>&1; then
  echo "[aoc-server] Network ${NETWORK_NAME} missing. Run setup.sh first." >&2
  exit 1
fi

case "${CONTAINER_NAME}" in aoc-*) ;; *) echo "[aoc-server] refusing to manage container '${CONTAINER_NAME}': AOC only touches names starting with aoc-" >&2; exit 1 ;; esac
docker rm -f "${CONTAINER_NAME}" >/dev/null 2>&1 || true

# Optional Backplane Exchange integration. Each part is enabled only when its
# secret exists in ${SECRETS_DIR} (mounted at /run/secrets):
#   exchange_consult_token: consultations on (minted by Backplane's
#                           `admin device create-consult-credential`)
#   service_token:          GET /api/v1/observations for Backplane's router
#                           (at least 32 chars; Backplane's [aoc] service_token_file holds the same value)
EXTRA_ENV=()
if [[ -n "${PUBLIC_URL}" ]]; then
  EXTRA_ENV+=(-e AOC_PUBLIC_URL="${PUBLIC_URL}")
fi
if [[ -n "${QUOTA}" ]]; then
  EXTRA_ENV+=(-e AOC_QUOTA="${QUOTA}")
fi
if [[ -f "${SECRETS_DIR}/exchange_consult_token" ]]; then
  EXTRA_ENV+=(-e AOC_EXCHANGE_URL="${EXCHANGE_URL}" -e AOC_EXCHANGE_CONSULT_TOKEN_FILE=/run/secrets/exchange_consult_token)
fi
if [[ -f "${SECRETS_DIR}/service_token" ]]; then
  EXTRA_ENV+=(-e AOC_SERVICE_TOKEN_FILE=/run/secrets/service_token)
fi

PUBLISH=(-p "${BIND_IP}:${PORT}:3001")
if [[ -n "${LAN_IP}" ]]; then
  PUBLISH+=(-p "${LAN_IP}:${PORT}:3001")
fi

echo "[aoc-server] Starting ${CONTAINER_NAME} (${IMAGE}) on ${BIND_IP}:${PORT}${LAN_IP:+ and ${LAN_IP}:${PORT}}..."
docker run -d \
  --name "${CONTAINER_NAME}" \
  --network "${NETWORK_NAME}" \
  --restart unless-stopped \
  "${PUBLISH[@]}" \
  -v "${SECRETS_DIR}:/run/secrets:ro" \
  -e HOST=0.0.0.0 \
  -e PORT=3001 \
  -e AOC_AUDIENCE="${AUDIENCE}" \
  -e PGHOST="${DB_HOST}" \
  -e PGPORT=5432 \
  -e PGUSER=aoc \
  -e PGDATABASE=aoc \
  -e AOC_DB_PASSWORD_FILE=/run/secrets/db_password \
  -e AOC_OWNER_PASSWORD_FILE=/run/secrets/owner_password \
  ${EXTRA_ENV[@]+"${EXTRA_ENV[@]}"} \
  "${IMAGE}"

echo "[aoc-server] Waiting for health check at http://${BIND_IP}:${PORT}/api/v1/health..."
for _ in $(seq 1 30); do
  if curl -fsS "http://${BIND_IP}:${PORT}/api/v1/health" >/dev/null 2>&1; then
    echo "[aoc-server] Healthy! Wall available at ${AUDIENCE}"
    exit 0
  fi
  sleep 1
done

echo "[aoc-server] Health check did not pass in 30s; inspect \`docker logs ${CONTAINER_NAME}\`." >&2
exit 1
