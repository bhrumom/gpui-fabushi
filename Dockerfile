# Multi-stage self-hosted production image for gpui_telegram_server and fabushi_miniapp_server.
# Rust >= 1.88 is required for Edition 2024 let-chains; rust:1-bookworm tracks current stable.
FROM rust:1-bookworm AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
    mold \
    clang \
    pkg-config \
    cmake \
    protobuf-compiler \
    libclang-dev \
    libpipewire-0.3-dev \
    libspa-0.2-dev \
    libdbus-1-dev \
    libegl-dev \
    libgbm-dev \
    libdrm-dev \
    libxcb1-dev \
    libxkbcommon-dev \
    libwayland-dev \
    ca-certificates \
  && rm -rf /var/lib/apt/lists/*

WORKDIR /src

COPY Cargo.toml Cargo.lock ./
COPY .cargo ./.cargo
COPY crates ./crates
COPY inherited ./inherited
COPY tests ./tests
COPY vendor ./vendor

ENV CARGO_INCREMENTAL=0

RUN cargo build --release --locked -p gpui_telegram_server --bin gpui_telegram_server \
 && cargo build --release --locked -p fabushi_miniapp --features server \
      --bin fabushi_miniapp_server --bin publish_fabushi_miniapp

FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    sqlite3 \
    libpipewire-0.3-0 \
    libdbus-1-3 \
    libegl1 \
    libgbm1 \
    libdrm2 \
    libxcb1 \
    libxkbcommon0 \
    libwayland-client0 \
    libwayland-server0 \
  && rm -rf /var/lib/apt/lists/* \
  && groupadd --gid 10001 gpui \
  && useradd --uid 10001 --gid 10001 --home-dir /data --shell /usr/sbin/nologin gpui \
  && mkdir -p /data /data/media /data/backups \
  && chown -R gpui:gpui /data

COPY --from=builder /src/target/release/gpui_telegram_server /usr/local/bin/gpui_telegram_server
COPY --from=builder /src/target/release/fabushi_miniapp_server /usr/local/bin/fabushi_miniapp_server
COPY --from=builder /src/target/release/publish_fabushi_miniapp /usr/local/bin/publish_fabushi_miniapp
COPY --chmod=0755 scripts/backup_sqlite.sh /usr/local/bin/backup_sqlite.sh

ENV HOST=0.0.0.0 \
    PORT=8080 \
    DATABASE_URL=sqlite:///data/gpui_telegram.db \
    MEDIA_STORAGE_PATH=/data/media \
    PUBLIC_BASE_URL=https://connect.ombhrum.com \
    GPUI_EXPOSE_DEBUG_OTP=false \
    SSRF_ALLOW_PRIVATE_NETS=false \
    LOG_FORMAT=json \
    RUST_LOG=info \
    MAX_UPLOAD_BYTES=52428800

WORKDIR /data

EXPOSE 8080

VOLUME ["/data"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
  CMD curl -fsS "http://127.0.0.1:${PORT:-8080}/health" >/dev/null \
   && curl -fsS "http://127.0.0.1:${PORT:-8080}/ready" >/dev/null \
   || exit 1

USER gpui

ENTRYPOINT ["/usr/local/bin/gpui_telegram_server"]
