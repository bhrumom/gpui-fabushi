# syntax=docker/dockerfile:1.7
# Multi-stage production Dockerfile for the pure-Rust AT Protocol PDS (`atproto_pds`)
# and companion AT Protocol Relay + Jetstream (`atproto_relay`).
#
# Build from the repository root:
#   docker build -f infra/bluesky-pds/Dockerfile -t atproto-pds:latest .

FROM rust:1.85-bookworm AS builder

WORKDIR /src

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    clang \
    cmake \
    libssl-dev \
    && rm -rf /var/lib/apt/lists/*

# Copy workspace manifests and crate sources
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY inherited ./inherited
COPY tests ./tests
COPY vendor ./vendor

# Build both the standalone Rust PDS and Relay+Jetstream binaries in release mode
RUN cargo build --release --locked \
    --package atproto_pds --bin atproto_pds \
    --package atproto_relay --bin atproto_relay

FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    sqlite3 \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /src/target/release/atproto_pds /usr/local/bin/atproto_pds
COPY --from=builder /src/target/release/atproto_relay /usr/local/bin/atproto_relay

RUN mkdir -p /pds /pds/blocks /relay-data

ENV PDS_PORT=3000 \
    PDS_DATA_DIRECTORY=/pds \
    PDS_BLOBSTORE_DISK_LOCATION=/pds/blocks \
    RUST_LOG=info

EXPOSE 3000

VOLUME ["/pds"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:${PDS_PORT:-3000}/xrpc/_health || exit 1

ENTRYPOINT ["/usr/local/bin/atproto_pds"]
