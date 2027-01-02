#!/usr/bin/env bash
# scripts/dev_fast.sh — Local Turbo Development Runner for Fabushi
# Usage:
#   ./scripts/dev_fast.sh ui          # Incremental check of desktop UI (dev profile)
#   ./scripts/dev_fast.sh check       # Incremental check of desktop + server + client binaries
#   ./scripts/dev_fast.sh test        # Parallel cargo-nextest execution of core & desktop parity suites
#   ./scripts/dev_fast.sh run         # Build desktop+server together, then launch release-fast desktop
#   ./scripts/dev_fast.sh cache-build # Build using local sccache object cache (ideal across git worktrees/branches)
#   ./scripts/dev_fast.sh stats       # Show local sccache hit statistics

set -euo pipefail
export PATH="/opt/homebrew/bin:/usr/local/bin:$HOME/.cargo/bin:$PATH"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

MODE="${1:-ui}"

# Auto-fallback on Linux when clang or mold is unavailable so `.cargo/config.toml`
# doesn't fail on minimal dev environments without overriding existing caller flags.
if [[ "$(uname -s)" == "Linux" ]]; then
  ARCH="$(uname -m)"
  case "$ARCH" in
    x86_64)  TRIPLE_ENV="X86_64_UNKNOWN_LINUX_GNU" ;;
    aarch64|arm64) TRIPLE_ENV="AARCH64_UNKNOWN_LINUX_GNU" ;;
    *)       TRIPLE_ENV="" ;;
  esac
  if [[ -n "$TRIPLE_ENV" ]]; then
    LINKER_VAR="CARGO_TARGET_${TRIPLE_ENV}_LINKER"
    FLAGS_VAR="CARGO_TARGET_${TRIPLE_ENV}_RUSTFLAGS"
    if ! command -v mold >/dev/null 2>&1 || ! command -v clang >/dev/null 2>&1; then
      if [[ -z "${!FLAGS_VAR+x}" ]]; then
        export "$FLAGS_VAR="
      fi
      if ! command -v clang >/dev/null 2>&1 && [[ -z "${!LINKER_VAR+x}" ]]; then
        export "$LINKER_VAR=cc"
      fi
      echo "[dev_fast] clang/mold not both found; falling back to system linker for ${TRIPLE_ENV}."
    fi
  fi
fi

case "$MODE" in
  ui)
    echo "[dev_fast] Incremental check: fabushi_desktop..."
    cargo dcheck
    ;;
  check)
    echo "[dev_fast] Incremental check: desktop + server + client..."
    cargo fcheck
    ;;
  test)
    if command -v cargo-nextest >/dev/null 2>&1 || cargo nextest --version >/dev/null 2>&1; then
      echo "[dev_fast] Running parallel nextest suite..."
      AI_GATEWAY_URL="http://127.0.0.1:9/api/ai/chat/stream" cargo nextest run \
        -p fabushi_proto --test proto_tests --test api_rpc_endpoints_tests \
        -p fabushi_server --test db_pts_messaging_tests --test server_routes_auth_tests \
        -p fabushi_client --test auth_client_tests \
        -p fabushi_desktop \
          --test tdesktop_full_parity_integration_tests \
          --test desktop_views_tests \
          --test auth_wizard_tabs_tests \
          --test milestone_1_nav_calls_regression_tests \
          --test milestone_3_settings_regression_tests
    else
      echo "[dev_fast] cargo-nextest not installed; falling back to cargo test..."
      AI_GATEWAY_URL="http://127.0.0.1:9/api/ai/chat/stream" cargo test \
        -p fabushi_proto --test proto_tests --test api_rpc_endpoints_tests \
        -p fabushi_server --test db_pts_messaging_tests --test server_routes_auth_tests \
        -p fabushi_client --test auth_client_tests \
        -p fabushi_desktop \
          --test tdesktop_full_parity_integration_tests \
          --test desktop_views_tests \
          --test auth_wizard_tabs_tests \
          --test milestone_1_nav_calls_regression_tests \
          --test milestone_3_settings_regression_tests
    fi
    ;;
  run)
    echo "[dev_fast] Building desktop + server together (profile: release-fast)..."
    cargo fbuild
    echo "[dev_fast] Launching Fabushi Desktop (profile: release-fast)..."
    cargo frun
    ;;
  cache-build)
    if ! command -v sccache >/dev/null 2>&1; then
      echo "[dev_fast] Error: sccache not installed (required for cache-build)." >&2
      exit 1
    fi
    echo "[dev_fast] Checking workspace with sccache object cache (CARGO_INCREMENTAL=0)..."
    RUSTC_WRAPPER=sccache CARGO_INCREMENTAL=0 cargo fcheck
    sccache --show-stats
    ;;
  stats)
    if ! command -v sccache >/dev/null 2>&1; then
      echo "[dev_fast] Error: sccache not installed." >&2
      exit 1
    fi
    sccache --show-stats
    ;;
  *)
    echo "Usage: $0 {ui|check|test|run|cache-build|stats}"
    exit 1
    ;;
esac
