# Deploying the server

The server runs on one always-on Linux machine in your tailnet, with Docker and Tailscale. It is two containers started by plain `docker run` scripts (no Compose needed): PostgreSQL (`aoc-postgres`) and the server with the wall (`aoc-server`), on a private Docker network. It's been tested on Unraid; any Docker host should do.

Everything lives in one **data folder** of your choosing, for example `/srv/aoc` (on Unraid, `/mnt/user/appdata/aoc`):

```
<data>/scripts/   these scripts (they find <data> as their parent folder)
<data>/aoc.env    your addresses
<data>/secrets/   database and owner passwords, mounted read-only into the containers
<data>/pgdata/    the database
```

Run everything below on the server.

## 1. Build the image

```sh
git clone https://github.com/BlackettApplied/Agent-Operations-Center.git && cd Agent-Operations-Center
docker build -f deploy/Dockerfile -t aoc-server:latest .
```

## 2. Install the scripts and your settings

```sh
mkdir -p <data>/scripts
cp deploy/server/*.sh <data>/scripts/
cp deploy/server/aoc.env.example <data>/aoc.env && chmod 600 <data>/aoc.env
```

Edit `<data>/aoc.env`: your server's Tailscale IP (`AOC_BIND_IP`) and the address observers will use (`AOC_AUDIENCE`, `http://<tailscale-ip>:3001`). The rest is optional: a LAN address for devices without Tailscale, the HTTPS address for phone alerts (see below), and `AOC_QUOTA=off` to stop every machine looking up its weekly quota (those lookups are [unofficial](../../README.md#unofficial-parts)).

## 3. Set up and choose a password

```sh
<data>/scripts/setup.sh    # network, folders, database password
umask 077 && printf '%s' 'your-wall-password' > <data>/secrets/owner_password
```

## 4. Start

```sh
<data>/scripts/start-db.sh
<data>/scripts/start-server.sh
```

The server applies database migrations on startup and waits until it's healthy. It listens only on the Tailscale IP (and the LAN IP, if you set one), never on every interface. Open `http://<tailscale-ip>:3001` and sign in.

**After a reboot**, Docker restarts the server by itself, but only if the Tailscale IP is already up. If Tailscale starts after Docker (for example, Tailscale runs in a container, as on Unraid), the server fails to start with `cannot assign requested address`. Let the host bind an address before it exists, and make that stick across reboots (on Unraid, add the line to `/boot/config/go`):

```sh
sysctl -w net.ipv4.ip_nonlocal_bind=1
```

## Upgrading

```sh
git pull && docker build -f deploy/Dockerfile -t aoc-server:latest .
cp deploy/server/*.sh <data>/scripts/
<data>/scripts/start-server.sh
```

Data, secrets and `aoc.env` are kept.

## Operations

- **Logs:** `docker logs -f --tail 100 aoc-server`
- **Stop** (keeps all data): `<data>/scripts/stop.sh`
- **Back up:** `docker exec aoc-postgres pg_dump -U aoc aoc | gzip > aoc-$(date +%Y%m%d).sql.gz`

## Phone alerts (HTTPS)

Phones only install a web app with notifications from an HTTPS address. Tailscale gives you one with a real certificate:

```sh
tailscale serve --bg --https=3443 http://<tailscale-ip>:3001   # in a Tailscale container: docker exec … tailscale serve …
```

Set `AOC_PUBLIC_URL=https://<host>.<tailnet>.ts.net:3443` in `aoc.env` and run `start-server.sh` again. On an iPhone, open that address in Safari, *Share → Add to Home Screen*, open it from the Home Screen, sign in and tap the bell. On Android or desktop Chrome, open it and tap the bell.

Alerts travel through your browser vendor's push service, end-to-end encrypted, so your phone gets them even off your tailnet (opening the wall still needs Tailscale). Note that HTTPS certificate names are public, so your `<host>.<tailnet>.ts.net` name is visible, though not reachable.
