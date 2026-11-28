# Deploying AOC on Unraid

Unraid runs Docker 24 without the Compose plugin, so AOC is deployed with plain `docker run` scripts following the `backplane` layout:

- **Network:** `aoc-net` (private bridge; Postgres is not exposed on any host port)
- **Appdata:** `/mnt/user/appdata/aoc/{pgdata,secrets,scripts}`
- **Database:** `postgres:17` (`aoc-postgres`)
- **Server + Dashboard:** `aoc-server:latest` (`aoc-server`), bound **only** to `<tailscale-ip>:3001` (Tailscale)
- **Audience:** `AOC_AUDIENCE=http://<tailscale-ip>:3001`
- **Migrations:** applied automatically on container startup before HTTP begins serving
- **Secrets:** mounted read-only at `/run/secrets` (`db_password`, `owner_password`); never passed as plaintext env vars

## 1. Build the `linux/amd64` image (from the Mac console)

Unraid is `linux/amd64`. Build from the repo root with BuildKit/OrbStack and stream the image to Unraid:

```bash
docker buildx build \
  --platform linux/amd64 \
  -f deploy/Dockerfile \
  -t aoc-server:latest \
  --load \
  .

docker save aoc-server:latest | gzip | ssh unraid "gunzip | docker load"
```

*(Alternative: build directly on Unraid by streaming the repo archive:)*

```bash
ssh unraid "rm -rf /tmp/aoc-build && mkdir -p /tmp/aoc-build"
git archive HEAD | ssh unraid "tar -xf - -C /tmp/aoc-build"
ssh unraid "cd /tmp/aoc-build && docker build -f deploy/Dockerfile -t aoc-server:latest . && rm -rf /tmp/aoc-build"
```

## 2. Copy the deploy scripts to Unraid

```bash
ssh unraid "mkdir -p /mnt/user/appdata/aoc/scripts"
scp deploy/unraid/*.sh unraid:/mnt/user/appdata/aoc/scripts/
ssh unraid "chmod +x /mnt/user/appdata/aoc/scripts/*.sh"
```

## 3. One-time setup & secrets

```bash
ssh unraid "/mnt/user/appdata/aoc/scripts/setup.sh"
```

This creates `aoc-net`, `/mnt/user/appdata/aoc/{pgdata,secrets}`, and auto-generates `/mnt/user/appdata/aoc/secrets/db_password` (`0600`).

Now write the owner dashboard password (replace `CHANGE_ME`):

```bash
ssh unraid "umask 077 && printf '%s' 'CHANGE_ME' > /mnt/user/appdata/aoc/secrets/owner_password"
```

## 4. Start Postgres and the AOC server

```bash
ssh unraid "/mnt/user/appdata/aoc/scripts/start-db.sh"
ssh unraid "/mnt/user/appdata/aoc/scripts/start-server.sh"
```

`start-server.sh` runs Drizzle migrations automatically on boot, hashes `owner_password` into the `users` table, serves the built dashboard on `/`, and verifies `/api/v1/health`.

## 5. Verify

From the Mac console (over Tailscale):

```bash
curl -fsS http://<tailscale-ip>:3001/api/v1/health
curl -I http://<tailscale-ip>:3001/
curl -I http://<tailscale-ip>:3001/pending
```

Verify that port `3001` is bound **only** to `<tailscale-ip>` (not `0.0.0.0`):

```bash
ssh unraid "docker port aoc-server"
# Expected: 3001/tcp -> <tailscale-ip>:3001
```

Then open `http://<tailscale-ip>:3001/` in a browser and sign in with the owner password.

## Upgrading

Rebuild and push `aoc-server:latest` (Step 1), then recreate only the server container:

```bash
ssh unraid "/mnt/user/appdata/aoc/scripts/start-server.sh"
```

Pending SQL migrations run automatically at startup; existing Postgres data in `/mnt/user/appdata/aoc/pgdata` and secrets remain intact.

## Operations

- **Logs:** `ssh unraid "docker logs -f --tail 100 aoc-server"`
- **Stop both containers (preserves data):** `ssh unraid "/mnt/user/appdata/aoc/scripts/stop.sh"`
- **Backup DB:** `ssh unraid "docker exec aoc-postgres pg_dump -U aoc aoc | gzip" > aoc-backup-$(date +%Y%m%d).sql.gz`
