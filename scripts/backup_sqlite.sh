#!/usr/bin/env bash
# WAL-safe online SQLite backup, integrity verification, and atomic restore utility
# for self-hosted gpui_telegram_server deployments.
set -euo pipefail

usage() {
  cat <<'USAGE'
Usage:
  backup_sqlite.sh [DB_PATH] [BACKUP_DIR]
  backup_sqlite.sh --db <db_path> --out-dir <backup_dir> [--keep-days <N>] [--no-siblings]
  backup_sqlite.sh --verify <backup.db.gz>
  backup_sqlite.sh --restore <backup.db.gz> <dest_db> [--dry-run]

Environment variables:
  DB_PATH                 Primary SQLite DB path (default: /data/gpui_telegram.db)
  BACKUP_DIR              Destination backup directory (default: /data/backups)
  BACKUP_KEEP_DAYS        Retention window in days (default: 14; fallback: BACKUP_RETENTION_DAYS)
  BACKUP_INCLUDE_SIBLINGS Set to 1 to also back up fabushi_miniapp.db & bluesky/*.sqlite (default: 1)
USAGE
}

require_cmd() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "ERROR: required command '$1' not found on PATH" >&2
    exit 1
  }
}

TMP_DIR=""
cleanup() {
  if [ -n "${TMP_DIR:-}" ] && [ -d "$TMP_DIR" ]; then
    rm -rf -- "$TMP_DIR"
  fi
}
trap cleanup EXIT

make_tmp_dir() {
  TMP_DIR="$(mktemp -d)"
}

check_integrity() {
  local db_file="$1"
  local result
  result="$(sqlite3 "$db_file" "PRAGMA integrity_check;" | tr -d '\r')"
  if [ "$result" != "ok" ]; then
    echo "ERROR: SQLite PRAGMA integrity_check failed for ${db_file}: ${result}" >&2
    return 1
  fi
}

backup_single_db() {
  local src_db="$1"
  local out_dir="$2"
  local label="$3"
  local stamp="$4"

  if [ ! -f "$src_db" ]; then
    echo "ERROR: SQLite database not found: ${src_db}" >&2
    return 1
  fi

  local tmp_snap="${TMP_DIR}/${label}.snapshot.db"
  local out_gz="${out_dir}/${label}-${stamp}.db.gz"
  local out_tmp="${out_gz}.tmp"

  # Online WAL-safe backup via SQLite Online Backup API
  sqlite3 "$src_db" ".timeout 10000" ".backup '${tmp_snap}'"
  check_integrity "$tmp_snap"

  gzip -c "$tmp_snap" > "$out_tmp"
  mv -f "$out_tmp" "$out_gz"
  (
    cd "$out_dir"
    sha256sum "$(basename "$out_gz")" > "$(basename "$out_gz").sha256"
  )
  rm -f -- "$tmp_snap"
  echo "OK: backed up ${src_db} -> ${out_gz}"
}

verify_backup() {
  local backup_gz="$1"
  if [ ! -f "$backup_gz" ]; then
    echo "ERROR: backup archive not found: ${backup_gz}" >&2
    exit 1
  fi

  local sha_file="${backup_gz}.sha256"
  if [ -f "$sha_file" ]; then
    local bdir bname
    bdir="$(dirname "$backup_gz")"
    bname="$(basename "$sha_file")"
    (cd "$bdir" && sha256sum -c "$bname" >/dev/null)
    echo "OK: sha256 verified for ${backup_gz}"
  fi

  make_tmp_dir
  local tmp_db="${TMP_DIR}/verify.db"
  gzip -dc "$backup_gz" > "$tmp_db"
  check_integrity "$tmp_db"
  echo "OK: SQLite integrity_check=ok for ${backup_gz}"
}

restore_backup() {
  local backup_gz="$1"
  local dest_db="$2"
  local dry_run="$3"

  if [ ! -f "$backup_gz" ]; then
    echo "ERROR: backup archive not found: ${backup_gz}" >&2
    exit 1
  fi

  local sha_file="${backup_gz}.sha256"
  if [ -f "$sha_file" ]; then
    local bdir bname
    bdir="$(dirname "$backup_gz")"
    bname="$(basename "$sha_file")"
    (cd "$bdir" && sha256sum -c "$bname" >/dev/null)
    echo "OK: sha256 verified for ${backup_gz}"
  fi

  make_tmp_dir
  local tmp_db="${TMP_DIR}/restore.db"
  gzip -dc "$backup_gz" > "$tmp_db"
  check_integrity "$tmp_db"

  if [ "$dry_run" = "1" ]; then
    echo "OK: dry-run restore verified (${backup_gz} -> ${dest_db}; destination untouched)"
    return 0
  fi

  local dest_dir dest_tmp
  dest_dir="$(dirname "$dest_db")"
  mkdir -p "$dest_dir"
  dest_tmp="${dest_db}.restore.$$"
  cp "$tmp_db" "$dest_tmp"
  chmod 0640 "$dest_tmp"
  mv -f "$dest_tmp" "$dest_db"
  rm -f -- "${dest_db}-wal" "${dest_db}-shm"
  check_integrity "$dest_db"
  echo "OK: restored ${backup_gz} -> ${dest_db} (PRAGMA integrity_check=ok)"
}

main() {
  require_cmd sqlite3
  require_cmd gzip
  require_cmd sha256sum

  local mode="backup"
  local db_path="${DB_PATH:-/data/gpui_telegram.db}"
  local backup_dir="${BACKUP_DIR:-/data/backups}"
  local keep_days="${BACKUP_KEEP_DAYS:-${BACKUP_RETENTION_DAYS:-14}}"
  local include_siblings="${BACKUP_INCLUDE_SIBLINGS:-1}"
  local verify_target=""
  local restore_src=""
  local restore_dest=""
  local dry_run="0"
  local positional=()

  while [ "$#" -gt 0 ]; do
    case "$1" in
      -h|--help)
        usage
        exit 0
        ;;
      --verify)
        mode="verify"
        shift
        verify_target="${1:?--verify requires <backup.db.gz>}"
        shift
        ;;
      --restore)
        mode="restore"
        shift
        restore_src="${1:?--restore requires <backup.db.gz> <dest_db>}"
        shift
        restore_dest="${1:?--restore requires <dest_db>}"
        shift
        ;;
      --dry-run)
        dry_run="1"
        shift
        ;;
      --db)
        shift
        db_path="${1:?--db requires a path}"
        shift
        ;;
      --out-dir)
        shift
        backup_dir="${1:?--out-dir requires a directory}"
        shift
        ;;
      --keep-days)
        shift
        keep_days="${1:?--keep-days requires an integer}"
        shift
        ;;
      --no-siblings)
        include_siblings="0"
        shift
        ;;
      *)
        positional+=("$1")
        shift
        ;;
    esac
  done

  if [ "$mode" = "verify" ]; then
    verify_backup "$verify_target"
    exit 0
  fi

  if [ "$mode" = "restore" ]; then
    restore_backup "$restore_src" "$restore_dest" "$dry_run"
    exit 0
  fi

  if [ "${#positional[@]}" -ge 1 ]; then
    db_path="${positional[0]}"
  fi
  if [ "${#positional[@]}" -ge 2 ]; then
    backup_dir="${positional[1]}"
  fi

  mkdir -p "$backup_dir"
  make_tmp_dir

  local stamp primary_label db_dir
  stamp="$(date -u +%Y%m%dT%H%M%SZ)"
  primary_label="$(basename "$db_path")"
  primary_label="${primary_label%.db}"
  primary_label="${primary_label%.sqlite}"
  db_dir="$(dirname "$db_path")"

  backup_single_db "$db_path" "$backup_dir" "$primary_label" "$stamp"

  if [ "$include_siblings" = "1" ]; then
    local sibling sname
    for sibling in \
      "${db_dir}/fabushi_miniapp.db" \
      "${db_dir}/bluesky/pds.sqlite" \
      "${db_dir}/bluesky/relay.sqlite" \
      "${db_dir}/bluesky/appview.sqlite" \
      "${db_dir}/bluesky/feedgen.sqlite" \
      "${db_dir}/bluesky/ozone.sqlite"
    do
      if [ -s "$sibling" ] && [ "$sibling" != "$db_path" ]; then
        sname="$(basename "$sibling")"
        sname="${sname%.db}"
        sname="${sname%.sqlite}"
        backup_single_db "$sibling" "$backup_dir" "$sname" "$stamp"
      fi
    done
  fi

  if [[ "$keep_days" =~ ^[0-9]+$ ]] && [ "$keep_days" -gt 0 ]; then
    find "$backup_dir" -maxdepth 1 -type f \
      \( -name '*.db.gz' -o -name '*.db.gz.sha256' \) \
      -mtime "+${keep_days}" -delete
  fi
}

main "$@"
