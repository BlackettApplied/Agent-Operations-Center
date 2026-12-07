# Deploying AOC on Unraid

Unraid runs Docker 24 without the Compose plugin, so AOC is deployed with plain `docker run` scripts:

- **Network:** `aoc-net` (private bridge; Postgres is not exposed on any host port)
- **Appdata:** `/mnt/user/appdata/aoc/{pgdata,secrets,scripts,aoc.env}`
- **Database:** `postgres:17` (`aoc-postgres`)
- **Server + Dashboard:** `aoc-server:latest` (`aoc-server`), bound to `<tailscale-ip>:3001` (Tailscale) and optionally `<lan-ip>:3001` (home LAN; leave `AOC_LAN_IP` unset/empty for Tailscale only), never `0.0.0.0`
- **HTTPS (installable app + phone notifications):** `https://<host>.<tailnet>.ts.net:3443`, served by the Tailscale container (see §6)
- **Audience:** `AOC_AUDIENCE=http://<tailscale-ip>:3001`
- **Migrations:** applied automatically on container startup before HTTP begins serving
- **Secrets:** mounted read-only at `/run/secrets` (`db_password`, `owner_password`); never passed as plaintext env vars

## 1. Build the `linux/amd64` image (from a dev machine)

Unraid is `linux/amd64`. Build from the repo root with BuildKit/OrbStack and stream the image to the server (`<server-host>` is your SSH alias for the Unraid host):

```bash
docker buildx build \
  --platform linux/amd64 \
  -f deploy/Dockerfile \
  -t aoc-server:latest \
  --load \
  .

docker save aoc-server:latest | gzip | ssh <server-host> "gunzip | docker load"
```

*(Alternative: build directly on Unraid by streaming the repo archive:)*

```bash
ssh <server-host> "rm -rf /tmp/aoc-build && mkdir -p /tmp/aoc-build"
git archive HEAD | ssh <server-host> "tar -xf - -C /tmp/aoc-build"
ssh <server-host> "cd /tmp/aoc-build && docker build -f deploy/Dockerfile -t aoc-server:latest . && rm -rf /tmp/aoc-build"
```

## 2. Copy the deploy scripts and site config

```bash
ssh <server-host> "mkdir -p /mnt/user/appdata/aoc/scripts"
scp deploy/unraid/*.sh <server-host>:/mnt/user/appdata/aoc/scripts/
ssh <server-host> "chmod +x /mnt/user/appdata/aoc/scripts/*.sh"
```

Copy `deploy/unraid/aoc.env.example` to `/mnt/user/appdata/aoc/aoc.env` on the server and fill in your Tailscale IP, audience URL, and optional LAN / HTTPS / Exchange URLs:

```bash
scp deploy/unraid/aoc.env.example <server-host>:/mnt/user/appdata/aoc/aoc.env
ssh <server-host> "chmod 600 /mnt/user/appdata/aoc/aoc.env"
# Edit /mnt/user/appdata/aoc/aoc.env on <server-host> before starting the server
```

`start-server.sh` sources `/mnt/user/appdata/aoc/aoc.env` automatically (override path with `AOC_ENV_FILE`).

## 3. One-time setup & secrets

```bash
ssh <server-host> "/mnt/user/appdata/aoc/scripts/setup.sh"
```

This creates `aoc-net`, `/mnt/user/appdata/aoc/{pgdata,secrets}`, and auto-generates `/mnt/user/appdata/aoc/secrets/db_password` (`0600`).

Now write the owner dashboard password (replace `CHANGE_ME`):

```bash
ssh <server-host> "umask 077 && printf '%s' 'CHANGE_ME' > /mnt/user/appdata/aoc/secrets/owner_password"
```

## 4. Start Postgres and the AOC server

```bash
ssh <server-host> "/mnt/user/appdata/aoc/scripts/start-db.sh"
ssh <server-host> "/mnt/user/appdata/aoc/scripts/start-server.sh"
```

`start-server.sh` runs Drizzle migrations automatically on boot, hashes `owner_password` into the `users` table, serves the built dashboard on `/`, and verifies `/api/v1/health`.

## 5. Verify

From a client over Tailscale:

```bash
curl -fsS http://<tailscale-ip>:3001/api/v1/health
curl -I http://<tailscale-ip>:3001/
curl -I http://<tailscale-ip>:3001/pending
```

Verify that port `3001` is bound only to the Tailscale (and optional LAN) addresses, not `0.0.0.0`:

```bash
ssh <server-host> "docker port aoc-server"
# Expected: 3001/tcp -> <tailscale-ip>:3001
#           3001/tcp -> <lan-ip>:3001   (if AOC_LAN_IP is set)
```

Then open `http://<tailscale-ip>:3001/` in a browser and sign in with the owner password.

## Upgrading

Rebuild and push `aoc-server:latest` (Step 1), then recreate only the server container:

```bash
ssh <server-host> "/mnt/user/appdata/aoc/scripts/start-server.sh"
```

Pending SQL migrations run automatically at startup; existing Postgres data in `/mnt/user/appdata/aoc/pgdata`, secrets, and `aoc.env` remain intact.

## Operations

- **Logs:** `ssh <server-host> "docker logs -f --tail 100 aoc-server"`
- **Stop both containers (preserves data):** `ssh <server-host> "/mnt/user/appdata/aoc/scripts/stop.sh"`
- **Backup DB:** `ssh <server-host> "docker exec aoc-postgres pg_dump -U aoc aoc | gzip" > aoc-backup-$(date +%Y%m%d).sql.gz`

## 6. HTTPS address, installable app, and phone notifications

Phones only install a web app with notifications from an HTTPS address. The Tailscale
container (not an `aoc-*` container; host networking, state in `/mnt/user/appdata/tailscale`)
serves one with a Let's Encrypt certificate for the tailnet name. Port 443 belongs to the
Unraid UI, so the wall uses 3443:

```bash
ssh <server-host> "docker exec tailscale tailscale --socket=/tmp/tailscaled.sock serve --bg --https=3443 http://<tailscale-ip>:3001"
# Undo: ... serve --https=3443 off
```

The setting persists in the Tailscale state directory. Observers keep using
`http://<tailscale-ip>:3001` (their signatures are bound to `AOC_AUDIENCE`).

On an iPhone (iOS 16.4+): open `https://<host>.<tailnet>.ts.net:3443` in Safari, Share → Add
to Home Screen, open AOC from the Home Screen, sign in, tap the bell. Android/desktop Chrome:
open the address and tap the bell (install is optional there).

The server keeps its VAPID key pair in `server_settings` and devices in `push_subscriptions`.
While any device is subscribed it checks the wall every 5 s and pushes new Needs you items,
missing machines (per-device toggle, on by default), and Your move (per-device toggle, off).
Alerts travel through the browser vendor's push service, end-to-end encrypted; the server only
needs outbound internet, and the phone gets alerts without being on Tailscale (opening the wall
still needs it). Certificate names are published in public CT logs, so the tailnet name
`<host>.<tailnet>.ts.net` is publicly visible (not reachable).
