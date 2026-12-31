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
    libssl-dev \
    libsqlite3-dev \
    libzstd-dev \
    libpipewire-0.3-dev \
    libspa-0.2-dev \
    libdbus-1-dev \
    libegl-dev \
    libgl-dev \
    libgles2-mesa-dev \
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
COPY tests ./tests
COPY vendor ./vendor
# fabushi_harness embeds this manifest via include_bytes! at compile time
COPY assets/market_worlds/manifest.json ./assets/market_worlds/manifest.json

ARG CARGO_BUILD_JOBS=3
ENV CARGO_INCREMENTAL=0 \
    CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}

RUN cargo build --release --locked -p fabushi_server --bin gpui_telegram_server \
 && cargo build --release --locked -p fabushi_miniapp --features server \
      --bin fabushi_miniapp_server --bin publish_fabushi_miniapp

FROM debian:bookworm-slim AS runtime

ARG TARGETARCH
ARG LITESTREAM_VERSION=0.5.21

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    sqlite3 \
    tar \
    gzip \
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
  && case "${TARGETARCH:-amd64}" in \
       amd64) LS_ARCH="x86_64" ;; \
       arm64) LS_ARCH="arm64" ;; \
       *) echo "Unsupported TARGETARCH=${TARGETARCH}" >&2; exit 1 ;; \
     esac \
  && curl -fsSL "https://github.com/benbjohnson/litestream/releases/download/v${LITESTREAM_VERSION}/litestream-${LITESTREAM_VERSION}-linux-${LS_ARCH}.tar.gz" \
     | tar -xz -C /usr/local/bin litestream \
  && chmod 0755 /usr/local/bin/litestream \
  && groupadd --gid 10001 gpui \
  && useradd --uid 10001 --gid 10001 --home-dir /data --shell /usr/sbin/nologin gpui \
  && mkdir -p /data /data/media /data/backups /data/bluesky /opt/fabushi/market_plugins /opt/fabushi/market_worlds \
  && chown -R gpui:gpui /data /opt/fabushi

COPY --from=builder /src/target/release/gpui_telegram_server /usr/local/bin/gpui_telegram_server
COPY --from=builder /src/target/release/fabushi_miniapp_server /usr/local/bin/fabushi_miniapp_server
COPY --from=builder /src/target/release/publish_fabushi_miniapp /usr/local/bin/publish_fabushi_miniapp
COPY --chmod=0755 scripts/backup_sqlite.sh /usr/local/bin/backup_sqlite.sh
COPY --chmod=0755 deploy/cloud/entrypoint.sh /usr/local/bin/fabushi-entrypoint.sh
COPY deploy/cloud/litestream.yml /etc/litestream.yml
COPY --chown=gpui:gpui assets/market_plugins /opt/fabushi/market_plugins
COPY --chown=gpui:gpui assets/market_worlds /opt/fabushi/market_worlds

ENV HOST=0.0.0.0 \
    PORT=8080 \
    DATABASE_URL=sqlite:///data/gpui_telegram.db \
    MEDIA_STORAGE_PATH=/data/media \
    PUBLIC_BASE_URL=https://connect.ombhrum.com \
    FABUSHI_TRUST_PROXY_HEADERS=true \
    FABUSHI_TANTIVY_WRITER_MB=20 \
    GPUI_EXPOSE_DEBUG_OTP=false \
    SSRF_ALLOW_PRIVATE_NETS=false \
    LOG_FORMAT=json \
    RUST_LOG=info \
    MAX_UPLOAD_BYTES=52428800

WORKDIR /data

EXPOSE 8080

VOLUME ["/data"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=25s --retries=3 \
  CMD curl -fsS "http://127.0.0.1:${PORT:-8080}/health" >/dev/null \
   && curl -fsS "http://127.0.0.1:${PORT:-8080}/ready" >/dev/null \
   || exit 1

USER gpui

ENTRYPOINT ["/usr/local/bin/fabushi-entrypoint.sh"]
CMD ["/usr/local/bin/gpui_telegram_server"]
