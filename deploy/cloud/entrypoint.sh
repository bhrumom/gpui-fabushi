#!/usr/bin/env bash
# Portable container entrypoint for gpui_telegram_server:
# - Restores SQLite databases from Cloudflare R2 via Litestream on cold boot if absent locally
# - Runs gpui_telegram_server under `litestream replicate -exec` for continuous ~1s WAL sync to R2
# - Gracefully falls back to direct execution when R2 replication env vars are unset (local/dev mode)
set -euo pipefail

DATA_DIR="${FABUSHI_DATA_DIR:-/data}"
mkdir -p "${DATA_DIR}" "${DATA_DIR}/media" "${DATA_DIR}/backups" "${DATA_DIR}/bluesky"

LITESTREAM_ENABLED="${LITESTREAM_ENABLED:-auto}"
LITESTREAM_CONFIG_PATH="${LITESTREAM_CONFIG:-/etc/litestream.yml}"
export LITESTREAM_R2_PREFIX="${LITESTREAM_R2_PREFIX:-staging}"

if [ "$#" -gt 0 ]; then
  SERVER_CMD=("$@")
else
  SERVER_CMD=("/usr/local/bin/gpui_telegram_server")
fi

should_use_litestream=false
if [ "$LITESTREAM_ENABLED" != "false" ] && [ "$LITESTREAM_ENABLED" != "0" ]; then
  if [ -n "${LITESTREAM_R2_BUCKET:-}" ] \
    && [ -n "${LITESTREAM_R2_ACCOUNT_ID:-}" ] \
    && [ -n "${LITESTREAM_ACCESS_KEY_ID:-}" ] \
    && [ -n "${LITESTREAM_SECRET_ACCESS_KEY:-}" ] \
    && command -v litestream >/dev/null 2>&1 \
    && [ -f "$LITESTREAM_CONFIG_PATH" ]; then
    should_use_litestream=true
  elif [ "$LITESTREAM_ENABLED" = "true" ] || [ "$LITESTREAM_ENABLED" = "1" ]; then
    echo "ERROR: LITESTREAM_ENABLED=true but LITESTREAM_R2_BUCKET / LITESTREAM_R2_ACCOUNT_ID / LITESTREAM_ACCESS_KEY_ID / LITESTREAM_SECRET_ACCESS_KEY are incomplete" >&2
    exit 1
  fi
fi

if [ "$should_use_litestream" = true ]; then
  echo "[fabushi-entrypoint] Litestream R2 replication enabled (bucket=${LITESTREAM_R2_BUCKET}, prefix=${LITESTREAM_R2_PREFIX})"

  for db_path in \
    "${DATA_DIR}/gpui_telegram.db" \
    "${DATA_DIR}/fabushi_miniapp.db" \
    "${DATA_DIR}/bluesky/pds.sqlite" \
    "${DATA_DIR}/bluesky/relay.sqlite" \
    "${DATA_DIR}/bluesky/appview.sqlite" \
    "${DATA_DIR}/bluesky/feedgen.sqlite" \
    "${DATA_DIR}/bluesky/ozone.sqlite"; do
    if [ ! -f "$db_path" ]; then
      echo "[fabushi-entrypoint] Attempting R2 restore for ${db_path} (if replica exists)..."
      litestream restore -if-db-not-exists -if-replica-exists -config "$LITESTREAM_CONFIG_PATH" "$db_path" || {
        echo "[fabushi-entrypoint] Warning: no existing R2 replica restored for ${db_path}; starting fresh." >&2
      }
    fi
  done

  # Build quoted command string for litestream -exec
  exec_cmd="$(printf '%q ' "${SERVER_CMD[@]}")"
  exec litestream replicate -config "$LITESTREAM_CONFIG_PATH" -exec "${exec_cmd% }"
else
  echo "[fabushi-entrypoint] Starting without Litestream R2 replication (direct mode)"
  exec "${SERVER_CMD[@]}"
fi
