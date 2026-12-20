###############################################################################
# Builder stage - compiles the Supernova blockchain node & CLI
###############################################################################
FROM rust:1.90-slim-trixie AS builder

RUN apt-get update && \
    apt-get install -y --no-install-recommends \
    build-essential \
    cmake \
    libssl-dev \
    pkg-config \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /usr/src/supernova
COPY . .

# Build production v1.0 binaries with default features only (never --all-features,
# which would include mock-oracle or testnet-only helpers).
RUN cargo build --release --locked --bin supernova-node --bin supernova-wallet --bin supernova-miner

###############################################################################
# Runtime stage - minimal non-root Debian Trixie image
###############################################################################
FROM debian:trixie-slim AS runtime

RUN apt-get update && \
    apt-get upgrade -y && \
    apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3t64 \
    tzdata \
    curl \
    && rm -rf /var/lib/apt/lists/*

RUN useradd -m -u 10001 -U -s /usr/sbin/nologin supernova

COPY --from=builder /usr/src/supernova/target/release/supernova-node /usr/local/bin/supernova-node
COPY --from=builder /usr/src/supernova/target/release/supernova-wallet /usr/local/bin/supernova-wallet
COPY --from=builder /usr/src/supernova/target/release/supernova-miner /usr/local/bin/supernova-miner
COPY --chown=supernova:supernova config/*.toml /home/supernova/config/

RUN mkdir -p /home/supernova/data \
    /home/supernova/checkpoints \
    /home/supernova/backups \
    /home/supernova/logs && \
    chown -R supernova:supernova /home/supernova

USER supernova
WORKDIR /home/supernova

# P2P Swarm (8333), JSON-RPC/API (8332), Prometheus metrics (9000)
EXPOSE 8333 8332 9000

VOLUME ["/home/supernova/data", "/home/supernova/checkpoints", "/home/supernova/backups", "/home/supernova/logs"]

ENV SUPERNOVA_DATA_DIR="/home/supernova/data"
ENV SUPERNOVA_CONFIG_DIR="/home/supernova/config"
ENV SUPERNOVA_CHECKPOINTS_DIR="/home/supernova/checkpoints"
ENV SUPERNOVA_BACKUPS_DIR="/home/supernova/backups"
ENV SUPERNOVA_LOGS_DIR="/home/supernova/logs"
ENV RUST_LOG="info"
ENV TZ="UTC"

HEALTHCHECK --interval=30s --timeout=10s --start-period=20s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8332/health/live || exit 1

ENTRYPOINT ["/usr/local/bin/supernova-node"]
CMD ["--config", "/home/supernova/config/mainnet.docker.toml"]
