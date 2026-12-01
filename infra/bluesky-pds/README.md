# Self-Hosted Rust AT Protocol PDS & Relay Kit (`infra/bluesky-pds`)

Production self-hosting kit matching the upstream `bluesky-social/pds` deployment topology for our pure-Rust `atproto_pds` and `atproto_relay` (Sync 1.1 + Jetstream) stack.

## Architecture

- **`pds` (`atproto_pds`)**: Pure-Rust AT Protocol Personal Data Server (SQLite WAL, MST + Commit v3 + CARv1, sandboxed blob storage, binary DRISL-CBOR `com.atproto.sync.subscribeRepos` firehose, service proxying + Read-After-Write overlay, and `/tls-check`).
- **`caddy` (`caddy:2`)**: Terminates HTTPS/WSS on ports `80`/`443` with automatic Let's Encrypt wildcard/handle certificates via `on_demand_tls` validated against `http://localhost:3000/tls-check`.
- **`relay` (`atproto_relay`, optional `--profile relay`)**: Pure-Rust Sync 1.1 Relay + Jetstream JSON/zstd WebSocket service (`/xrpc/com.atproto.sync.subscribeRepos` and `/subscribe`) on port `2470`.

## Prerequisites & DNS Records

Configure two DNS `A` (and optional `AAAA`) records pointing to your server's public IPv4/IPv6 address:

| Type | Name | Value | Purpose |
|---|---|---|---|
| `A` | `pds.example.com` (`@` or subdomain) | `<SERVER_IP>` | PDS XRPC API & firehose endpoint |
| `A` | `*.pds.example.com` (`*`) | `<SERVER_IP>` | User & AI-Bot handle subdomains (`alice.pds.example.com`) |

Ensure TCP ports `80` and `443` are open in your firewall for Caddy ACME challenges and HTTPS/WSS traffic.

## Quick Start

1. **Create persistent storage directories and environment file**:
   ```bash
   sudo mkdir -p /pds/blocks /pds/caddy/data /pds/caddy/config /pds/relay
   sudo cp infra/bluesky-pds/sample.env /pds/pds.env
   sudo chmod 600 /pds/pds.env
   ```

2. **Generate cryptographic secrets and edit `/pds/pds.env`**:
   ```bash
   echo "PDS_JWT_SECRET=$(openssl rand -hex 32)"
   echo "PDS_ADMIN_PASSWORD=$(openssl rand -hex 24)"
   echo "PDS_PLC_ROTATION_KEY_K256_PRIVATE_KEY_HEX=$(openssl rand -hex 32)"
   ```
   Set `PDS_HOSTNAME` to your DNS domain (never a bare IP address in production) and `PDS_AVAILABLE_USER_DOMAINS=.pds.example.com`.

3. **Build and start the PDS + Caddy stack**:
   ```bash
   docker compose -f infra/bluesky-pds/compose.yaml up -d --build
   ```
   To also run the companion Rust Relay + Jetstream service locally:
   ```bash
   docker compose -f infra/bluesky-pds/compose.yaml --profile relay up -d --build
   ```

4. **Verify health and TLS-check**:
   ```bash
   curl -fsS http://127.0.0.1:3000/xrpc/_health
   curl -fsS "http://127.0.0.1:3000/tls-check?domain=${PDS_HOSTNAME}"
   ```

## Administration (`pdsadmin.sh`)

```bash
chmod +x infra/bluesky-pds/pdsadmin.sh

# Create a single-use (or multi-use) invite code
./infra/bluesky-pds/pdsadmin.sh create-invite-code 1

# List all accounts hosted on the PDS
./infra/bluesky-pds/pdsadmin.sh account list

# Notify Bluesky federation Relay(s) to crawl this PDS
./infra/bluesky-pds/pdsadmin.sh request-crawl https://bsky.network

# Rebuild and restart the Docker Compose stack
./infra/bluesky-pds/pdsadmin.sh update
```

## Federation Notes

- On repository writes, `atproto_pds` automatically notifies every Relay listed in `PDS_CRAWLERS` (`POST /xrpc/com.atproto.sync.requestCrawl`), throttled to at most once every 20 minutes.
- Caddy's `on_demand_tls` block queries `http://localhost:3000/tls-check?domain=<host>` before issuing certificates, allowing certificates only for `PDS_HOSTNAME` and valid hosted handle subdomains.
- All user data, SQLite WAL files, and blobs live under `/pds`; back up `/pds/pds.sqlite` (using `sqlite3 /pds/pds.sqlite ".backup /backup/pds.sqlite"`), `/pds/blocks/`, and `/pds/pds.env` securely.
