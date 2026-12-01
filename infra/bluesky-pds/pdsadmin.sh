#!/usr/bin/env bash
set -euo pipefail

# Administrative CLI for self-hosted Rust AT Protocol PDS (`atproto_pds`).
# Reads configuration from `${PDS_ENV_FILE:-/pds/pds.env}` and authenticates using
# HTTP Basic Auth `admin:${PDS_ADMIN_PASSWORD}`.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PDS_ENV_FILE="${PDS_ENV_FILE:-/pds/pds.env}"

load_env() {
  if [[ -f "${PDS_ENV_FILE}" ]]; then
    set -a
    # shellcheck disable=SC1090
    source "${PDS_ENV_FILE}"
    set +a
  fi
  PDS_PORT="${PDS_PORT:-3000}"
  PDS_BASE_URL="${PDS_BASE_URL:-http://127.0.0.1:${PDS_PORT}}"
}

require_admin_password() {
  if [[ -z "${PDS_ADMIN_PASSWORD:-}" ]]; then
    echo "ERROR: PDS_ADMIN_PASSWORD is not set (checked ${PDS_ENV_FILE})." >&2
    exit 1
  fi
}

cmd_help() {
  cat <<'EOF'
Usage: pdsadmin.sh <command> [args...]

Commands:
  account list                    List repositories hosted on this PDS with account details
  create-invite-code [use_count]  Create an invite code (default use_count=1)
  request-crawl [relay_url]       Request crawl from relay(s) (defaults to PDS_CRAWLERS or https://bsky.network)
  update                          Rebuild/pull and restart the Docker Compose stack cleanly
  help                            Show this help message

Environment:
  PDS_ENV_FILE   Path to pds.env (default: /pds/pds.env)
  PDS_BASE_URL   Override local PDS base URL (default: http://127.0.0.1:${PDS_PORT:-3000})
EOF
}

cmd_account_list() {
  load_env
  require_admin_password

  local repos_json
  repos_json="$(curl -fsS "${PDS_BASE_URL}/xrpc/com.atproto.sync.listRepos?limit=1000")"

  if command -v jq >/dev/null 2>&1; then
    local dids
    dids="$(printf '%s' "${repos_json}" | jq -r '.repos[].did')"
    if [[ -z "${dids}" ]]; then
      echo "No accounts found on ${PDS_BASE_URL}."
      return 0
    fi
    printf "%-36s %-32s %-10s %s\n" "DID" "HANDLE" "ACTIVE" "EMAIL"
    while IFS= read -r did; do
      [[ -z "${did}" ]] && continue
      local info
      info="$(curl -fsS -u "admin:${PDS_ADMIN_PASSWORD}" \
        --get --data-urlencode "did=${did}" \
        "${PDS_BASE_URL}/xrpc/com.atproto.admin.getAccountInfo")"
      local handle email
      handle="$(printf '%s' "${info}" | jq -r '.handle // "-"')"
      email="$(printf '%s' "${info}" | jq -r '.email // "-"')"
      local active
      active="$(printf '%s' "${repos_json}" | jq -r --arg d "${did}" '.repos[] | select(.did == $d) | (.active // true)')"
      printf "%-36s %-32s %-10s %s\n" "${did}" "${handle}" "${active}" "${email}"
    done <<< "${dids}"
  else
    printf '%s\n' "${repos_json}"
  fi
}

cmd_create_invite_code() {
  load_env
  require_admin_password

  local use_count="${1:-1}"
  if ! [[ "${use_count}" =~ ^[0-9]+$ ]] || [[ "${use_count}" -lt 1 ]]; then
    echo "ERROR: use_count must be a positive integer (got '${use_count}')." >&2
    exit 1
  fi

  local resp
  resp="$(curl -fsS -X POST \
    -u "admin:${PDS_ADMIN_PASSWORD}" \
    -H "Content-Type: application/json" \
    -d "{\"useCount\": ${use_count}}" \
    "${PDS_BASE_URL}/xrpc/com.atproto.server.createInviteCode")"

  if command -v jq >/dev/null 2>&1; then
    printf '%s\n' "${resp}" | jq -r '.code'
  else
    printf '%s\n' "${resp}"
  fi
}

cmd_request_crawl() {
  load_env
  if [[ -z "${PDS_HOSTNAME:-}" ]]; then
    echo "ERROR: PDS_HOSTNAME is not set (checked ${PDS_ENV_FILE})." >&2
    exit 1
  fi

  local targets=()
  if [[ $# -ge 1 && -n "$1" ]]; then
    targets+=("$1")
  elif [[ -n "${PDS_CRAWLERS:-}" ]]; then
    IFS=',' read -r -a targets <<< "${PDS_CRAWLERS}"
  else
    targets+=("https://bsky.network")
  fi

  for raw_url in "${targets[@]}"; do
    local crawler="${raw_url%/}"
    [[ -z "${crawler}" ]] && continue
    echo "Requesting crawl of ${PDS_HOSTNAME} from ${crawler}..."
    curl -fsS -X POST \
      -H "Content-Type: application/json" \
      -d "{\"hostname\": \"${PDS_HOSTNAME}\"}" \
      "${crawler}/xrpc/com.atproto.sync.requestCrawl"
    echo "OK: ${crawler}"
  done
}

cmd_update() {
  load_env
  local compose_file="${PDS_COMPOSE_FILE:-${SCRIPT_DIR}/compose.yaml}"
  if [[ ! -f "${compose_file}" ]]; then
    echo "ERROR: compose file not found at ${compose_file}." >&2
    exit 1
  fi
  echo "Updating Rust AT Protocol PDS stack (${compose_file})..."
  docker compose -f "${compose_file}" build --pull
  docker compose -f "${compose_file}" up -d --remove-orphans
  echo "Update complete."
}

main() {
  local cmd="${1:-help}"
  shift || true
  case "${cmd}" in
    account)
      local sub="${1:-}"
      shift || true
      case "${sub}" in
        list) cmd_account_list "$@" ;;
        *)
          echo "ERROR: unknown account subcommand '${sub}'. Expected: account list" >&2
          exit 1
          ;;
      esac
      ;;
    create-invite-code)
      cmd_create_invite_code "$@"
      ;;
    request-crawl)
      cmd_request_crawl "$@"
      ;;
    update)
      cmd_update "$@"
      ;;
    help|-h|--help)
      cmd_help
      ;;
    *)
      echo "ERROR: unknown command '${cmd}'" >&2
      cmd_help >&2
      exit 1
      ;;
  esac
}

main "$@"
