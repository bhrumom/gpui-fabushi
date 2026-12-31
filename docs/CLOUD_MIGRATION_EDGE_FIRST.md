# Fabushi Zero-GCP Edge-First Cloud Architecture & Staging Runbook

This runbook documents the production-grade migration off Google Cloud (`34.46.77.133` / `fabushi-backend-vm`) onto a **Cloudflare Edge-First + Portable Multi-Host Compute** topology designed to eliminate single-host/single-vendor risk (never placing compute, assets, backups, and TURN on a single Oracle VM) while minimizing monthly operating cost.

---

## 1. Architecture Overview (Edge-First, Portable Stateful Core)

| Plane | Component | Provider | Monthly Cost (Est.) | Why Here |
|---|---|---|---|---|
| **Edge Gateway & OAuth/MCP** | `fabushi-connect-gateway` (`staging.ombhrum.com`, `staging-mcp.ombhrum.com`) | **Cloudflare Workers** | \$0–\$5 | Global Anycast TLS, WAF, OAuth 2.1 metadata/UI, WebSocket passthrough |
| **Static Assets & Updates** | `.fworld` bundles (`60 MiB`), `.fapp` catalog (`22 MiB`), desktop updates (`/api/v1/updates/*`) | **Cloudflare R2** (`fabushi-staging-assets`) | \$0 (10 GB free, **\$0 egress**) | Offloads 80%+ bandwidth straight to Cloudflare edge with `ETag`/`304` & `206` Range |
| **Continuous DB Replication** | Litestream v0.5 (`~1s` WAL streaming for all 7 SQLite DBs) | **Cloudflare R2** (`fabushi-staging-db-replica`) | \$0 (10 GB free) | Decouples state from compute; any host loss recovers in <5 min with RPO ~1s |
| **WebRTC STUN/TURN** | `GET /api/v1/webrtc/turn_credentials` | **Cloudflare Realtime TURN** | **\$0** (1,000 GB/mo free) | Replaces self-hosted `coturn` and removes all UDP firewall maintenance |
| **Private Ingress** | `cloudflared` outbound tunnel | **Cloudflare Tunnel** | **\$0** | Zero public firewall ports, zero hardcoded IPv4, instant host swap |
| **Stateful Rust Compute** | Multi-arch Docker image (`ghcr.io/bhrumom/gpui-fabushi-server`) | **Choice of**:<br>• **Fly.io** (`deploy/cloud/fly.toml`, ~\$5–\$7/mo)<br>• **Hetzner / Oracle ARM64** (`deploy/cloud/docker-compose.edge-origin.yml`, \$0–\$6.5/mo)<br>• **Cloudflare Containers** (`wrangler.staging-container.toml`, \$6–\$16/mo) | **\$0–\$7 / mo** | Runs unified `gpui_telegram_server` (246k LoC Rust, SQLite WAL, dual Tantivy) with zero rewrite |

---

## 2. Launching the Isolated Staging Environment (`staging.ombhrum.com`)

Production (`connect.ombhrum.com` & `mcp.ombhrum.com`) remains **completely untouched** while staging is validated.

### Step 1: Provision Cloudflare R2 + Realtime TURN (Once)
1. Create two R2 buckets (automated by `.github/workflows/deploy-staging.yml` if `CLOUDFLARE_API_TOKEN` has R2 Edit):
   - `fabushi-staging-assets`
   - `fabushi-staging-db-replica`
2. Create an R2 S3 API token scoped to `fabushi-staging-db-replica` (`Object Read & Write`) → save as `LITESTREAM_ACCESS_KEY_ID` and `LITESTREAM_SECRET_ACCESS_KEY`.
3. In Cloudflare Dashboard → **Realtime → TURN Server**, create a staging TURN key → save as `CLOUDFLARE_TURN_KEY_ID` and `CLOUDFLARE_TURN_API_TOKEN`.

### Step 2: Choose Staging Compute Target (Zero GCP)
- **Option A — Fly.io Managed Container (Recommended primary: ~\$5/mo, zero OS ops, Persistent NVMe Volume)**:
  ```bash
  fly apps create fabushi-staging-origin
  fly volumes create fabushi_data --app fabushi-staging-origin --region sjc --size 10
  fly secrets set --app fabushi-staging-origin \
    FABUSHI_BILLING_SECRET_KEY="$(openssl rand -hex 32)" \
    LITESTREAM_R2_ACCOUNT_ID="<cf_account_id>" \
    LITESTREAM_ACCESS_KEY_ID="<r2_access_key>" \
    LITESTREAM_SECRET_ACCESS_KEY="<r2_secret_key>" \
    CLOUDFLARE_TURN_KEY_ID="<turn_key_id>" \
    CLOUDFLARE_TURN_API_TOKEN="<turn_api_token>"
  ```
  Add `FLY_API_TOKEN` to GitHub Secrets and trigger **Deploy Fabushi Staging** with `compute_target=fly`.

- **Option B — Portable Linux Host (Hetzner CX23 or Oracle ARM64 behind Cloudflare Tunnel)**:
  ```bash
  sudo mkdir -p /opt/fabushi-staging
  cp deploy/cloud/.env.staging.example /opt/fabushi-staging/.env.staging
  chmod 600 /opt/fabushi-staging/.env.staging
  # Fill CLOUDFLARE_TUNNEL_TOKEN, LITESTREAM_*, CLOUDFLARE_TURN_*, FABUSHI_BILLING_SECRET_KEY
  docker compose -f deploy/cloud/docker-compose.edge-origin.yml --env-file /opt/fabushi-staging/.env.staging up -d
  ```

- **Option C — 100% Zero-Server Cloudflare Containers (Workers Paid)**:
  ```bash
  cd infra/cloudflare-connect-gateway
  npx --yes wrangler@4 deploy -c wrangler.staging-container.toml
  ```

---

## 3. Zero-Downtime Data Migration off Google Cloud

1. Export live SQLite + media from `fabushi-backend-vm` without stopping production:
   ```bash
   ./deploy/cloud/migrate-from-gcp.sh --upload-r2-bucket fabushi-staging-db-replica
   ```
2. Restore onto the new staging/prod origin volume using `scripts/backup_sqlite.sh --restore` (Litestream immediately streams all WAL state to R2).
3. Verify staging end-to-end:
   ```bash
   curl -fsS https://staging.ombhrum.com/_edge/health | jq
   curl -fsS https://staging.ombhrum.com/ready | jq
   curl -fsS https://staging.ombhrum.com/api/v1/status | jq '{status, version, turn_enabled, turn_provider}'
   curl -fsS -I https://staging.ombhrum.com/api/v1/fabushi/worlds/manifest | grep -i x-fabushi-edge-cache
   ```
4. Once staging passes 48h soak verification, update production `ORIGIN_BASE` in `infra/cloudflare-connect-gateway/wrangler.toml` to the new non-GCP origin, deploy production gateway, and decommission GCP `fabushi-backend-vm`, static IP `34.46.77.133`, and WIF deployer credentials.
