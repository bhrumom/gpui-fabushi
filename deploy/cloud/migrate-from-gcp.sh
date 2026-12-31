#!/usr/bin/env bash
# Zero-downtime online data export from the legacy Google Cloud VM (fabushi-backend-vm)
# to a local staging archive and optional Cloudflare R2 backup bucket.
#
# Does NOT stop or disturb production `gpui-telegram-server` (uses SQLite Online Backup API).
#
# Usage:
#   ./deploy/cloud/migrate-from-gcp.sh --output-dir ./gcp-export [--upload-r2-bucket fabushi-staging-db-replica]
set -euo pipefail

GCP_PROJECT="${GCP_PROJECT:-project-07a836a9-9c7f-46b5-82b}"
GCP_ZONE="${GCP_ZONE:-us-central1-a}"
GCP_VM="${GCP_VM:-fabushi-backend-vm}"
GCP_USER="${GCP_USER:-ubuntu}"
REMOTE_DATA_DIR="${REMOTE_DATA_DIR:-/opt/fabushi/data}"
REMOTE_DB_PATH="${REMOTE_DB_PATH:-/opt/fabushi/data/gpui_telegram.db}"
OUTPUT_DIR="./gcp-migration-export-$(date -u +%Y%m%dT%H%M%SZ)"
UPLOAD_R2_BUCKET=""
INCLUDE_MEDIA=true

while [ "$#" -gt 0 ]; do
  case "$1" in
    --output-dir) OUTPUT_DIR="$2"; shift 2 ;;
    --upload-r2-bucket) UPLOAD_R2_BUCKET="$2"; shift 2 ;;
    --skip-media) INCLUDE_MEDIA=false; shift ;;
    -h|--help)
      echo "Usage: $0 [--output-dir <dir>] [--upload-r2-bucket <r2_bucket>] [--skip-media]"
      exit 0
      ;;
    *) echo "Unknown flag: $1" >&2; exit 2 ;;
  esac
done

command -v gcloud >/dev/null 2>&1 || { echo "ERROR: gcloud CLI is required to export from GCP" >&2; exit 1; }
mkdir -p "$OUTPUT_DIR"

echo "[1/4] Creating WAL-safe online SQLite snapshot on GCP VM (${GCP_VM})..."
REMOTE_STAGE="$(gcloud compute ssh "${GCP_USER}@${GCP_VM}" \
  --project="$GCP_PROJECT" --zone="$GCP_ZONE" --quiet \
  --command "bash -s" <<EOF | tail -n 1
set -euo pipefail
stage="\$(mktemp -d /tmp/fabushi-gcp-export.XXXXXXXX)"
/opt/fabushi/gpui-server/scripts/backup_sqlite.sh --db "${REMOTE_DB_PATH}" --out-dir "\${stage}/db"
if [ "${INCLUDE_MEDIA}" = "true" ] && [ -d "${REMOTE_DATA_DIR}/media" ]; then
  tar -czf "\${stage}/media.tar.gz" -C "${REMOTE_DATA_DIR}" media
fi
echo "\${stage}"
EOF
)"

echo "[2/4] Downloading verified snapshots from ${REMOTE_STAGE} -> ${OUTPUT_DIR}..."
gcloud compute scp --recurse --project="$GCP_PROJECT" --zone="$GCP_ZONE" --quiet \
  "${GCP_USER}@${GCP_VM}:${REMOTE_STAGE}/*" "$OUTPUT_DIR/"

echo "[3/4] Cleaning temporary staging directory on GCP VM..."
gcloud compute ssh "${GCP_USER}@${GCP_VM}" \
  --project="$GCP_PROJECT" --zone="$GCP_ZONE" --quiet \
  --command "rm -rf -- '${REMOTE_STAGE}'"

echo "[4/4] Verifying downloaded SQLite backups locally..."
for archive in "$OUTPUT_DIR"/db/*.db.gz; do
  [ -f "$archive" ] || continue
  ./scripts/backup_sqlite.sh --verify "$archive"
done

if [ -n "$UPLOAD_R2_BUCKET" ]; then
  echo "[optional] Uploading verified export archives to R2 bucket '${UPLOAD_R2_BUCKET}'..."
  stamp="$(date -u +%Y%m%dT%H%M%SZ)"
  for f in "$OUTPUT_DIR"/db/* "$OUTPUT_DIR"/media.tar.gz; do
    [ -f "$f" ] || continue
    rel="$(basename "$f")"
    npx --yes wrangler@4 r2 object put "${UPLOAD_R2_BUCKET}/gcp-migration/${stamp}/${rel}" --remote --file "$f"
  done
fi

echo "SUCCESS: Verified GCP export saved at ${OUTPUT_DIR}"
echo "Next: restore on target host with ./scripts/backup_sqlite.sh --restore <archive.db.gz> /data/gpui_telegram.db"
