# Account collector

Start the [server](../server/README.md) first. From the repository root on the same host, build the collector and point the start script at the server's site settings.

```sh
docker build --platform linux/amd64 -f deploy/collector/Dockerfile -t aoc-collector:latest .
AOC_APPDATA_DIR='<server-data-dir>' deploy/collector/start-collector.sh
docker logs aoc-collector
```

Replace `<server-data-dir>` with the directory containing `aoc.env`. In Pending on the wall, check **Account collector**, the code and fingerprint against the logs, then approve. The script joins the server network, signs for `AOC_AUDIENCE` and publishes no ports.

The script bind-mounts only `<server-data-dir>/collector` at `/data`, sets mode `0700` and assigns ownership to UID 10001. It holds the observer key and the provider logins. Keep this directory private and out of the server container.

To import existing collector logins, stop the collector and create fresh folders under `collector/accounts/`. Copy only `.credentials.json` and `.claude.json` into `claude-1/` and only `auth.json` into `codex-1/`. Rerun the script to fix ownership. The first approved pass rebuilds account state. The collector replaces provider settings on every pass. Keep machine logins separate.

## Sign in and renew

```sh
docker exec -it aoc-collector aoc collect add claude
docker exec -it aoc-collector aoc collect add codex
docker exec -it aoc-collector aoc collect add grok
docker exec -it aoc-collector aoc collect list
docker exec -it aoc-collector aoc collect reauth claude-1
```

Wait for approval and an enabled quota policy from the server. Follow the provider's link in the terminal within 15 minutes. Use the folder from `list` for reauth and choose the same account. Expect to sign in again about monthly for Claude. The wall warns three days before expiry when the provider reports it. Codex and Grok report no expiry, so watch for “Sign in again”. Setting `AOC_QUOTA=off` on the server pauses provider calls.

Grok uses `grok login --device-auth` with a separate `GROK_HOME` in each `grok-<number>` folder. Only Grok renews that login. Use `aoc collect reauth grok-1` or `aoc collect remove grok-1` inside the container.

The pinned Linux CLI (1.0.122) lacks `whoami`, so `list` shows the account key. Plan usage requires Grok’s background service. If the CLI uses its shell route, the login can succeed without returning a figure.

An isolated DNS trace with synthetic imports containing endpoint overrides (`check-egress.sh`, no external network) saw only `auth.openai.com` and `chatgpt.com` for Codex app-server, `auth.openai.com` for device login, `api.anthropic.com` and `platform.claude.com` for Claude `/usage`, `auth.x.ai` for Grok device login, and no lookups for Claude `auth status` or Grok usage with a synthetic account. This check does not exercise a signed-in Grok account.

If `list` shows a conflicting `.previous-*` login after an interruption, inspect both homes. Removing the backup keeps the active login. Removing the active login lets the next scan restore the backup.

## Remove or revoke

`docker exec -it aoc-collector aoc collect remove codex-1` deletes that local folder. End the session in the provider's settings too.

To retire the whole collector, choose **Settings → Account collectors → Revoke** on the wall, then run `docker stop aoc-collector`. Revocation stops the server accepting reports. It leaves the directory and provider sign-ins intact.
