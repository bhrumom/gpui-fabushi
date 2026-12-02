# Self-Hosted Production Deployment Guide

This guide covers deploying the complete self-hosted **`gpui_telegram_server`** stack on your own Linux server or cloud VM using Docker Compose or native `systemd`, with automatic HTTPS/WSS termination via **Caddy**, self-hosted WebRTC media relay via **coturn**, optional **Fabushi MiniApp** hosting, Prometheus monitoring, and WAL-safe online SQLite backups.

Every service—human IM, Bot API, WebSocket real-time delivery, SHA-256 content-addressed media, Tantivy full-text search, WebRTC STUN/TURN, and MiniApps—runs strictly on your own infrastructure with zero external third-party messaging dependencies.

---

## 1. Architecture & Components

| Component | Artifact | Role |
|---|---|---|
| Core IM & Bot Server | `Dockerfile` (`gpui_telegram_server`) | Human auth (Password, Split-Key V2, OTP, 2FA, Passkey, QR), chats/forums/topics, E2EE, Bot API (`/bot/*`, `/api/v1/bots/ws`), WebRTC signaling, SQLite WAL + Tantivy search |
| MiniApp Server *(optional)* | `Dockerfile` (`fabushi_miniapp_server`) | Sandboxed MiniApp web runtime (`--profile miniapp`) |
| Reverse Proxy & TLS | `deploy/Caddyfile` (`caddy:2-alpine`) | Automatic ACME HTTPS, HTTP/3, WebSocket upgrades (`flush_interval -1`), HSTS/CSP headers, private `/metrics` guard |
| WebRTC STUN/TURN | `deploy/turnserver.conf` (`coturn/coturn:4.6-alpine`) | RFC 5389 / TURN REST HMAC-SHA1 short-lived credentials + SSRF `denied-peer-ip` filtering |
| SQLite Online Backup | `scripts/backup_sqlite.sh` | Online WAL-safe `.backup`, `PRAGMA integrity_check`, `gzip` + `sha256sum`, `--verify`, `--restore [--dry-run]`, retention pruning |
| Systemd Units | `deploy/systemd/*.service` | Hardened bare-metal / GCP Linux service units matching `/opt/fabushi/gpui-server` |

### Required Firewall Ports

| Port / Protocol | Service | Purpose |
|---|---|---|
| `80/tcp` | Caddy | ACME HTTP-01 challenge & HTTP -> HTTPS redirect |
| `443/tcp`, `443/udp` | Caddy | HTTPS REST API, WSS (`/api/v1/ws`, `/api/v1/bots/ws`), HTTP/3 |
| `3478/tcp`, `3478/udp` | coturn | STUN & TURN signaling/relay |
| `5349/tcp` | coturn | TURNS (TLS-encrypted TURN) |
| `49152-49252/udp` | coturn | WebRTC TURN media relay port range |

Keep `gpui_telegram_server` (`8080/tcp`) bound to `127.0.0.1` (`BIND_HOST=127.0.0.1`) so public traffic always terminates TLS through Caddy or your edge gateway.

---

## 2. Quickstart with Docker Compose

### 2.1 Prerequisites
- Linux host with Docker Engine `>= 24` and Docker Compose plugin (`docker compose version`)
- DNS A/AAAA records pointing `PUBLIC_DOMAIN` (e.g., `chat.example.com`), optional `MINIAPP_DOMAIN` (e.g., `miniapps.example.com`), and `TURN_REALM` (e.g., `turn.example.com`) to your server

### 2.2 Configure Production Environment
```bash
cp deploy/.env.example .env
chmod 600 .env

# Generate a strong shared secret for coturn RFC 5389 HMAC-SHA1 credentials
TURN_SECRET_HEX="$(openssl rand -hex 32)"
sed -i "s|REPLACE_WITH_OPENSSL_RAND_HEX_32|${TURN_SECRET_HEX}|g" .env
```
Edit `.env` and set your real `PUBLIC_DOMAIN`, `MINIAPP_DOMAIN`, `ACME_EMAIL`, `PUBLIC_BASE_URL`, `WEBAUTHN_RP_ID`, `WEBAUTHN_ORIGIN`, `TURN_REALM`, `STUN_URLS`, and `TURN_URLS`. Verify:
- `GPUI_EXPOSE_DEBUG_OTP=false`
- `SSRF_ALLOW_PRIVATE_NETS=false`
- `LOG_FORMAT=json`

Validate the composed stack before starting:
```bash
docker compose --env-file .env config --quiet
```

### 2.3 Build and Launch Core Stack
```bash
docker compose --env-file .env up -d --build
docker compose ps
```
The core stack launches `gpui-telegram-server`, `coturn`, and `caddy`. `caddy` waits until `gpui-telegram-server` passes `GET /ready`.

### 2.4 Optional: Enable `fabushi-miniapp-server` (`miniapp` Profile)
`fabushi_miniapp_server` requires a provisioned bot token (`FABUSHI_BOT_TOKEN` or `/data/fabushi_bot.token`). Provision it once via `publish_fabushi_miniapp` (or via `POST /api/v1/bots`), then start with the `miniapp` profile:
```bash
docker compose --profile miniapp --env-file .env up -d
```

---

## 3. Bare-Metal / Cloud VM Deployment (`systemd`)

The repository includes hardened `systemd` units matching the `/opt/fabushi/gpui-server` layout used by `.github/workflows/deploy-backend.yml`:

```bash
sudo mkdir -p /opt/fabushi/gpui-server/target/release /opt/fabushi/data /opt/fabushi/logs
sudo install -m 0644 deploy/systemd/gpui-telegram-server.service /etc/systemd/system/
sudo install -m 0644 deploy/systemd/fabushi-miniapp-server.service /etc/systemd/system/
sudo cp deploy/.env.example /opt/fabushi/gpui-server/.env
sudo chmod 0600 /opt/fabushi/gpui-server/.env
sudo chown -R ubuntu:ubuntu /opt/fabushi

# After building or deploying release binaries into /opt/fabushi/gpui-server/target/release/:
sudo systemctl daemon-reload
sudo systemctl enable --now gpui-telegram-server.service
sudo systemctl status gpui-telegram-server.service --no-pager
```

When fronting `gpui-telegram-server` behind Cloudflare (`infra/cloudflare-connect-gateway`) or a host Caddy instance, preserve `X-Forwarded-Proto: https` and `X-Forwarded-Host` so OAuth, WebAuthn origins, and invite links resolve to `PUBLIC_BASE_URL`.

---

## 4. WebRTC STUN/TURN (`coturn`) Hardening

`gpui_telegram_server` mints time-limited RFC 5389 / TURN REST API credentials on `GET /api/v1/webrtc/turn_credentials`:
- `username`: `<unix_expiry_seconds>:<user_id>` (12-hour TTL)
- `credential`: `base64(HMAC-SHA1(TURN_SECRET, username))` (20-byte MAC)

`deploy/turnserver.conf` enforces:
- `lt-cred-mech`, `use-auth-secret`, `fingerprint`, `stale-nonce=600`
- `no-cli`, `no-multicast-peers`, `no-loopback-peers`, TLS 1.2+ only
- Explicit `denied-peer-ip` rules blocking RFC 1918, loopback, CGNAT (`100.64.0.0/10`), cloud metadata (`169.254.0.0/16`), IPv6 loopback/ULA/link-local, and IPv4-mapped private peers to prevent TURN relay SSRF.

If running behind 1:1 NAT (such as GCP/AWS), add `--external-ip=<PUBLIC_IP>/<PRIVATE_IP>` to the `coturn` command or `deploy/turnserver.conf`.

---

## 5. First-Class Bot API & SSRF Defense

Bots are first-class citizens alongside human users on the same self-hosted origin (`PUBLIC_BASE_URL`):
- **Bot Provisioning**: Authenticated humans create bots via `POST /api/v1/bots` (`display_name`, `username` ending in `bot`, `description`) and receive a `bot_token` (`<bot_id>:<secret>`).
- **Path-Token HTTP Bot API**: `GET`/`POST /bot/{bot_token}/{method}` (e.g. `GET /bot/{token}/getMe`, `POST /bot/{token}/sendMessage`, `POST /bot/{token}/setWebhook`).
- **Header-Authenticated HTTP Bot API**: `GET`/`POST /bot/{method}` with `Authorization: Bot <bot_token>` (unauthenticated calls return `401 Unauthorized`).
- **Push WebSocket Bot Gateway**: `WSS /api/v1/bots/ws` for low-latency bot event streaming without polling.
- **Webhook SSRF Guard**: With `SSRF_ALLOW_PRIVATE_NETS=false` (the default), `setWebhook` and server-side fetchers reject loopback (`127.0.0.0/8`, `::1`), RFC 1918 private networks, link-local/cloud metadata (`169.254.169.254`), IPv6 ULA (`fc00::/7`), and DNS-rebinding targets with `400 Bad Request`.

---

## 6. Monitoring, Health Probes & Structured Logging

| Endpoint | Auth | Expected Output |
|---|---|---|
| `GET /health` | None (rate-limit exempt) | `200 OK`, body `OK` (process liveness) |
| `GET /ready` | None | `200 OK` JSON `{"status":"ready","checks":{"sqlite_rw":"ok","tantivy":"ok"}}` (`503` if SQLite or Tantivy search is unhealthy) |
| `GET /metrics` | Private network via Caddy | `200 OK` Prometheus text exposition (`gpui_telegram_http_requests_total`, `gpui_telegram_ws_active_connections`, `gpui_telegram_uptime_seconds`, `gpui_telegram_db_healthy`, `gpui_telegram_rate_limited_total`) |
| `GET /api/v1/status` | None | `200 OK` JSON reporting `version`, `public_base_url`, `bot_api_base`, `turn_enabled`, `auth_methods`, `max_upload_bytes`, and `capabilities` |

Set `LOG_FORMAT=json` and `RUST_LOG=info` for structured JSON log ingestion (Loki, Cloud Logging, Vector, journald).

---

## 7. WAL-Safe Online SQLite Backup & Restore

`scripts/backup_sqlite.sh` performs zero-downtime backups using SQLite's online `.backup` API while `gpui_telegram_server` continues serving WAL transactions, verifies `PRAGMA integrity_check == ok`, compresses with `gzip`, records a `.sha256` manifest, backs up present sibling DBs (`fabushi_miniapp.db`, `bluesky/*.sqlite`), and prunes expired archives.

### Run an Online Backup
```bash
# Host / systemd:
./scripts/backup_sqlite.sh /opt/fabushi/data/gpui_telegram.db /opt/fabushi/backups

# Docker Compose:
docker compose exec gpui-telegram-server /usr/local/bin/backup_sqlite.sh /data/gpui_telegram.db /data/backups
```

### Verify an Existing Backup
```bash
./scripts/backup_sqlite.sh --verify /opt/fabushi/backups/gpui_telegram-20261202T000000Z.db.gz
```

### Dry-Run and Live Restore
Stop the server before performing a live restore so WAL sidecars are cleanly replaced:
```bash
# Dry-run verification (does not modify destination):
./scripts/backup_sqlite.sh --restore /opt/fabushi/backups/gpui_telegram-20261202T000000Z.db.gz \
  /opt/fabushi/data/gpui_telegram.db --dry-run

# Live atomic restore:
sudo systemctl stop gpui-telegram-server
./scripts/backup_sqlite.sh --restore /opt/fabushi/backups/gpui_telegram-20261202T000000Z.db.gz \
  /opt/fabushi/data/gpui_telegram.db
sudo systemctl start gpui-telegram-server
```

Schedule daily cron backups (retain 14 days by default via `BACKUP_KEEP_DAYS=14`):
```cron
15 3 * * * BACKUP_KEEP_DAYS=14 /opt/fabushi/gpui-server/scripts/backup_sqlite.sh /opt/fabushi/data/gpui_telegram.db /opt/fabushi/backups >> /opt/fabushi/logs/backup.log 2>&1
```

---

## 8. Environment Variable Reference

| Variable | Default | Purpose |
|---|---|---|
| `HOST` / `PORT` | `0.0.0.0` / `8080` | Server listen socket inside container or host |
| `DATABASE_URL` | `sqlite:///data/gpui_telegram.db` | Primary WAL SQLite database URI |
| `MEDIA_STORAGE_PATH` | `/data/media` | SHA-256 content-addressed media directory |
| `PUBLIC_BASE_URL` | `https://connect.ombhrum.com` | Canonical HTTPS base URL for invites, Bot API, and MiniApps |
| `WEBAUTHN_RP_ID` / `WEBAUTHN_ORIGIN` | Derived from `PUBLIC_BASE_URL` | WebAuthn Passkey relying-party ID and origin |
| `STUN_URLS` / `TURN_URLS` | Empty | Comma-separated self-hosted STUN/TURN URIs |
| `TURN_SECRET` | Unset | Shared coturn `static-auth-secret` for HMAC-SHA1 credentials |
| `GPUI_EXPOSE_DEBUG_OTP` | `false` | Must remain `false` in production |
| `SSRF_ALLOW_PRIVATE_NETS` | `false` | Must remain `false` in production (enforces webhook/fetch SSRF guard) |
| `LOG_FORMAT` / `RUST_LOG` | `json` / `info` | Structured JSON logging and tracing filter |
| `RATE_LIMIT_RPS` / `RATE_LIMIT_BURST` | `100` / `200` | Per-IP token-bucket steady rate and burst capacity |
| `MAX_UPLOAD_BYTES` | `52428800` | Maximum HTTP body / media upload limit (50 MiB) |
| `FABUSHI_MINIAPP_LISTEN` / `FABUSHI_MINIAPP_DB` | `0.0.0.0:18090` / `/data/fabushi_miniapp.db` | Optional MiniApp server bind and SQLite path |
| `FABUSHI_BOT_TOKEN` / `FABUSHI_BOT_TOKEN_FILE` | Unset / `/data/fabushi_bot.token` | Bot credential required by `fabushi_miniapp_server` |

---

## 9. Post-Deploy Verification Checklist

```bash
BASE_URL="https://chat.example.com"
curl -fsS "${BASE_URL}/health"
curl -fsS "${BASE_URL}/ready" | jq -e '.status == "ready" and .checks.sqlite_rw == "ok" and .checks.tantivy == "ok"'
curl -fsS "${BASE_URL}/api/v1/status" | jq '{server, status, version, public_base_url, turn_enabled}'
curl -fsS http://127.0.0.1:8080/metrics | grep -E 'gpui_telegram_(db_healthy|uptime_seconds|http_requests_total)'
```
