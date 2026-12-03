#!/usr/bin/env bash
set -euo pipefail

# Starts (or recreates) the AOC server + dashboard container on Unraid.
# Publishes on the Tailscale IP (<tailscale-ip>:3001) and on the home LAN IP
# (<lan-ip>:3001) so devices at home without Tailscale can open the wall.
# Set AOC_LAN_IP= (empty) to publish on Tailscale only. Observers always use the
# Tailscale address (AOC_AUDIENCE); the LAN address is for the wall in a browser.
# Migrations run automatically on startup.

APPDATA_DIR="${AOC_APPDATA_DIR:-/mnt/user/appdata/aoc}"
SECRETS_DIR="${APPDATA_DIR}/secrets"
NETWORK_NAME="${AOC_NETWORK:-aoc-net}"
CONTAINER_NAME="${AOC_SERVER_CONTAINER:-aoc-server}"
DB_HOST="${AOC_DB_CONTAINER:-aoc-postgres}"
IMAGE="${AOC_IMAGE:-aoc-server:latest}"
BIND_IP="${AOC_BIND_IP:-<tailscale-ip>}"
PORT="${AOC_PORT:-3001}"
LAN_IP="${AOC_LAN_IP-<lan-ip>}"
AUDIENCE="${AOC_AUDIENCE:-http://<tailscale-ip>:3001}"
# The wall's HTTPS address. Web push sends it as the VAPID contact; Apple rejects pushes
# whose contact is not a real https: or mailto: address.
PUBLIC_URL="${AOC_PUBLIC_URL:-https://<host>.<tailnet>.ts.net:3443}"

if [[ ! -f "${SECRETS_DIR}/db_password" ]]; then
  echo "[aoc-server] Missing ${SECRETS_DIR}/db_password. Run setup.sh first." >&2
  exit 1
fi

if [[ ! -f "${SECRETS_DIR}/owner_password" ]]; then
  echo "[aoc-server] Missing ${SECRETS_DIR}/owner_password. Create it before starting:" >&2
  echo "  printf '%s' 'YOUR_STRONG_PASSWORD' > ${SECRETS_DIR}/owner_password && chmod 600 ${SECRETS_DIR}/owner_password" >&2
  exit 1
fi

if ! docker network inspect "${NETWORK_NAME}" >/dev/null 2>&1; then
  echo "[aoc-server] Network ${NETWORK_NAME} missing. Run setup.sh first." >&2
  exit 1
fi

case "${CONTAINER_NAME}" in aoc-*) ;; *) echo "[aoc-server] refusing to manage container '${CONTAINER_NAME}': AOC only touches names starting with aoc-" >&2; exit 1 ;; esac
docker rm -f "${CONTAINER_NAME}" >/dev/null 2>&1 || true

# M6.5 Backplane Exchange integration (owner go, 2026-12-03). Each part is on only when its
# secret exists in ${SECRETS_DIR} (mounted at /run/secrets):
#   exchange_consult_token: consultations on (minted by Backplane's
#                           `admin device create-consult-credential`)
#   service_token:          GET /api/v1/observations for Backplane's router
#                           (at least 32 chars; Backplane's [aoc] service_token_file holds the same value)
# See plans/milestones/M6.5-exchange-consult-report.md.
EXCHANGE_URL="${AOC_EXCHANGE_URL:-http://<tailscale-ip>:8765}"
EXTRA_ENV=()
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
  -e AOC_PUBLIC_URL="${PUBLIC_URL}" \
  -e PGHOST="${DB_HOST}" \
  -e PGPORT=5432 \
  -e PGUSER=aoc \
  -e PGDATABASE=aoc \
  -e AOC_DB_PASSWORD_FILE=/run/secrets/db_password \
  -e AOC_OWNER_PASSWORD_FILE=/run/secrets/owner_password \
  ${EXTRA_ENV[@]+"${EXTRA_ENV[@]}"} \
  "${IMAGE}"

echo "[aoc-server] Waiting for health check at http://${BIND_IP}:${PORT}/api/v1/health..."
for i in $(seq 1 30); do
  if curl -fsS "http://${BIND_IP}:${PORT}/api/v1/health" >/dev/null 2>&1; then
    echo "[aoc-server] Healthy! Wall available at ${AUDIENCE}"
    exit 0
  fi
  sleep 1
done

echo "[aoc-server] Health check did not pass in 30s; inspect \`docker logs ${CONTAINER_NAME}\`." >&2
exit 1
