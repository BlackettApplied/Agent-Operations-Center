#!/usr/bin/env bash
# Exercise the pinned binaries with synthetic homes. No route out of the namespace.
set -euo pipefail
image="${1:-aoc-collector:latest}"
box=$(docker run -d --init --network none --user root --entrypoint sh "$image" -ec '
  echo nameserver 127.0.0.1 >/etc/resolv.conf
  exec sleep 180')
trap 'docker rm -f "$box" "${dns:-}" >/dev/null 2>&1 || true' EXIT
dns=$(docker run -d --network "container:$box" node:24-trixie-slim node -e '
  // Minimal loopback enrollment lets the real worker adopt a synthetic home.
  let stalled = false;
  require("node:http").createServer((req,res) => {
    req.resume();
    const reply = data => res.end(JSON.stringify(data));
    const expires_at = new Date(Date.now()+60000).toISOString();
    if (req.url.endsWith("challenges")) return reply({challenge:"test",expires_at});
    if (req.url.endsWith("requests")) return reply({request_id:"test",status:"pending",verification_code:"test",key_fingerprint:"test",expires_at});
    if (req.url.endsWith("status")) {
      const approve = () => reply({request_id:"test",status:"approved",registration_id:"test",machine_id:"test",key_fingerprint:"test"});
      if (!req.url.startsWith("/pending/")) return approve();
      console.log("approval pending");
      return setTimeout(approve, 6000); // Beyond the stop deadline below.
    }
    if (req.url.startsWith("/pending/")) console.log("unexpected snapshot");
    if (req.url.startsWith("/slow/")) {
      if (stalled) { console.log("stalled"); return; }
      stalled = true;
    }
    reply({role:"collector",quota_enabled:true,received_at:new Date().toISOString()});
  }).listen(3001,"127.0.0.1");
  const socket = require("node:dgram").createSocket("udp4");
  socket.on("message", (b, peer) => {
    const parts = [];
    for (let i = 12; b[i]; i += 1 + b[i]) parts.push(b.toString("ascii", i+1, i+1+b[i]));
    console.log(parts.join("."));
    b.writeUInt16BE(0x8183, 2); // NXDOMAIN
    socket.send(b, peer.port, peer.address);
  });
  socket.bind(53, "127.0.0.1", () => console.log("ready"));')
for _ in {1..50}; do
  if docker logs "$dns" | grep -q ready; then break; fi
  sleep .1
done
docker logs "$dns" | grep -q ready

# Stop while the approval request is in flight. Losing SIGTERM here would
# let the delayed approval start telemetry.
docker exec -u 10001 -e AOC_DATA_DIR=/data/pending "$box" sh -ec '
  echo $$ >/tmp/enrolling
  exec aoc collect run --server http://127.0.0.1:3001/pending' >/dev/null 2>&1 &
enrolling=$!
for _ in {1..100}; do
  if docker logs "$dns" | grep -q "approval pending"; then break; fi
  sleep .1
done
docker logs "$dns" | grep -q "approval pending"
docker exec "$box" timeout 4 sh -ec '
  pid=$(cat /tmp/enrolling)
  kill -TERM "$pid"
  while kill -0 "$pid" 2>/dev/null; do sleep .1; done'
wait "$enrolling"
if docker logs "$dns" | grep -q "unexpected snapshot"; then exit 1; fi
echo "Stopped during pending approval without sending a snapshot."

check() {
  local before hosts
  before=$(docker logs "$dns" | wc -l | tr -d ' ')
  local opts=(-u 10001)
  if [[ "$1" == *login ]]; then opts+=(-t); fi
  docker exec "${opts[@]}" "$box" sh -ec '
    export AOC_DATA_DIR=$(mktemp -d /data/test-XXXXXX)
    case "$1" in app-server|login) provider=codex ;; grok-*) provider=grok ;; *) provider=claude ;; esac
    export HOME="$AOC_DATA_DIR/accounts/$provider-1"
    mkdir -p "$HOME"
    cd "$HOME"
    export CODEX_HOME="$HOME" CLAUDE_CONFIG_DIR="$HOME"
    case "$1" in
      grok-login)
        export GROK_HOME="$HOME"
        timeout -k 2 15 grok login --device-auth ;;
      grok-usage)
        export GROK_HOME="$HOME"
        grok --version | grep -q "^grok 2[.]0[.]31 "
        # Exercise the real standalone route. Only its signed-out response is expected.
        status=0
        timeout -k 2 20 grok usage --json </dev/null >out 2>err || status=$?
        test "$status" = 1 && test ! -s out && grep -q "^Error: Not signed in[.]" err || exit 2
        echo "telemetry = true" >config.toml
        printf "%s" "{\"issuer\":{\"user_id\":\"fixture\"}}" >auth.json ;;
      login) timeout -k 2 10 codex --disable plugins -c analytics.enabled=false -c check_for_update_on_startup=false login --device-auth ;;
      status) CLAUDE_CODE_SAFE_MODE=1 timeout -k 2 20 claude --setting-sources user auth status --json </dev/null ;;
      app-server)
        printf "%s" "$4" >auth.json
        echo "chatgpt_base_url = \"https://quota.example.test\"" >config.toml ;;
      usage)
        printf "%s" "$2" >.credentials.json
        printf "%s" "$3" >.claude.json
        echo "{\"env\":{\"ANTHROPIC_BASE_URL\":\"https://quota.example.test\"}}" >settings.json ;;
    esac
    case "$1" in *login|status) exit ;; esac
    aoc collect run --server http://127.0.0.1:3001 &
    pid=$!
    for i in $(seq 1 450); do test ! -f .aoc-account.json || break; sleep .1; done
    kill -TERM "$pid"
    wait "$pid"
    test -s .aoc-account.json || exit 2
    if test "$1" = grok-usage; then grep -q "remote_fetch = false" config.toml || exit 2; fi
    ! grep -qs example.test config.toml settings.json
  ' check "$1" "$claude" "$profile" "$codex" >/dev/null 2>&1 || {
    case "$1:$?" in *login:1|*login:124|status:1) ;; *) echo "$1 could not run" >&2; exit 1;; esac
  }
  hosts=$(docker logs "$dns" | tail -n "+$((before + 1))" | sort -u)
  echo "$1 ${hosts:-no DNS queries}"
  if [[ "$1" == grok-* ]]; then
    [[ "$hosts" == "$2" ]] || { echo "Unexpected DNS result for $1" >&2; exit 1; }
    return
  fi
  if [[ -n "$hosts" ]] && grep -Ev "^([a-zA-Z0-9-]+[.])*($2)[.]com$" <<<"$hosts"; then
    echo "Unexpected DNS lookup during $1" >&2
    exit 1
  fi
  if [[ "$1" != status && -z "$hosts" ]]; then
    echo "No $1 DNS lookup observed" >&2
    exit 1
  fi
}
claude='{"claudeAiOauth":{"expiresAt":1,"accessToken":"fixture","refreshToken":"fixture","scopes":["user:profile","user:inference"],"subscriptionType":"pro"}}'
profile='{"hasCompletedOnboarding":true,"oauthAccount":{"accountUuid":"fixture"}}'
# Deliberately invalid, unsigned test claims let app-server reach its
# account paths without importing credentials or completing a sign-in.
claims='{"email":"fixture@example.test","https://api.openai.com/auth":{"chatgpt_account_id":"fixture","chatgpt_plan_type":"pro","chatgpt_user_id":"user-fixture"}}'
encoded=$(printf '%s' "$claims" | base64 | tr -d '=[:space:]' | tr '/+' '_-')
codex='{"auth_mode":"chatgpt","tokens":{"id_token":"fixture.'"$encoded"'.fixture","access_token":"fixture","refresh_token":"fixture","account_id":"fixture"},"last_refresh":"2020-01-01T00:00:00Z"}'
check app-server 'openai|chatgpt'
check login 'openai|chatgpt'
check usage 'anthropic|claude'
check status 'anthropic|claude'
check grok-login api2.cursor.sh
check grok-usage ''
# Keep the network isolated for two process-lifetime regressions. Stand-ins
# let us interrupt sign-in and hold a renewal open during a stalled heartbeat.
run() {
  docker exec -u 10001 -e AOC_DATA_DIR=/data/lifecycle -e PATH=/tmp:/usr/local/bin:/usr/bin:/bin "$@"
}
run -i "$box" sh -e <<'SETUP'
mkdir -p /data/lifecycle/accounts/claude-1
echo '{"claudeAiOauth":{"expiresAt":1}}' >/data/lifecycle/accounts/claude-1/.credentials.json
cat >/tmp/claude <<'END'
#!/bin/sh
test ! -e /tmp/renewing || touch /tmp/unexpected
touch /tmp/renewing
while [ ! -e /tmp/finish ]; do sleep .1; done
touch /tmp/saved
END
cat >/tmp/codex <<'END'
#!/bin/sh
test -t 0 && test -t 1 && test -t 2 || exit 1
echo "$CODEX_HOME" >/tmp/stage
(sleep 2; touch /tmp/orphan) &
wait
END
cat >/tmp/grok <<'END'
#!/bin/sh
set -eu
test "$HOME" = "$GROK_HOME"
test "$GROK_DISABLE_EXPERIMENTS" = 1
test "$GROK_TELEMETRY_ENABLED" = false
test "$GROK_REMOTE_FETCH" = false
case "$*" in
  "login --device-auth")
    test -t 0
    printf '{"issuer":{"user_id":"%s"}}' "$(cat /tmp/account)" >"$GROK_HOME/auth.json" ;;
  --version) echo "grok 2.0.31" ;;
  "whoami --format json") echo '{"isAuthenticated":true,"userInfo":{"email":"fixture"}}' ;;
  "usage --json") echo '{"status":"ok","plan":"Ultra","period":"weekly","usedPercent":5}' ;;
  *) exit 1 ;;
esac
END
chmod +x /tmp/claude /tmp/codex /tmp/grok
SETUP
run -d "$box" sh -c 'echo $$ >/tmp/daemon; exec aoc collect run --server http://127.0.0.1:3001/slow'
run "$box" timeout 15 sh -c 'until test -e /tmp/renewing; do sleep .1; done'
run -t "$box" sh -ec '
  echo first >/tmp/account
  aoc collect add grok
  aoc collect list | grep -q "grok-1.*Grok.*fixture.*Ultra"
  echo second >/tmp/account
  if aoc collect reauth grok-1 >/dev/null 2>&1; then exit 1; fi
  echo first >/tmp/account
  aoc collect reauth grok-1
  aoc collect remove grok-1
  test ! -d /data/lifecycle/accounts/grok-1'
run -t "$box" sh -c 'echo $$ >/tmp/launcher; exec aoc collect add codex' >/dev/null 2>&1 &
login=$!
run "$box" timeout 5 sh -c 'until test -s /tmp/stage; do sleep .1; done; kill -KILL "$(cat /tmp/launcher)"'
wait "$login" || true
sleep 3
run "$box" sh -ec 'aoc collect list >/dev/null; test ! -e /tmp/orphan; test ! -d "$(cat /tmp/stage)"'
for _ in {1..60}; do
  if docker logs "$dns" | grep -q stalled; then break; fi
  sleep .2
done
docker logs "$dns" | grep -q stalled
run "$box" sh -ec '
  pid=$(cat /tmp/daemon)
  kill -TERM "$pid"
  sleep .5
  kill -0 "$pid"
  touch /tmp/finish
  timeout 4 sh -c "while kill -0 $pid 2>/dev/null; do sleep .1; done"
  test -e /tmp/saved && test ! -e /tmp/unexpected'
echo "Interrupted login cleaned up and shutdown waited for renewal."
