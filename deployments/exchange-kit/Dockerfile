###############################################################################
# Supernova (NVA) Exchange Custody Image — Production Default Features ONLY
# - Compiles supernova-node, supernova-cli, wallet (PQ BIP39), and quantum_validation
# - Never enables --all-features or --features testnet (zero faucet/mock routes)
# - Runs NIST FIPS 203/204/205 quantum_validation self-check at build time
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

ENV RUSTFLAGS="-C strip=symbols"
RUN cargo build --release --locked \
    -p supernova-node --bin supernova-node \
    -p supernova-cli --bin supernova-cli \
    -p wallet --bin wallet \
    -p quantum_validation --bin quantum_validation && \
    ./target/release/quantum_validation

###############################################################################
# Minimal non-root Debian Trixie runtime
###############################################################################
FROM debian:trixie-slim AS runtime

RUN apt-get update && \
    apt-get upgrade -y && \
    apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3t64 \
    tzdata \
    curl \
    jq \
    && rm -rf /var/lib/apt/lists/*

RUN useradd -m -u 10001 -U -s /usr/sbin/nologin supernova

COPY --from=builder /usr/src/supernova/target/release/supernova-node /usr/local/bin/supernova-node
COPY --from=builder /usr/src/supernova/target/release/supernova-cli /usr/local/bin/supernova-cli
COPY --from=builder /usr/src/supernova/target/release/wallet /usr/local/bin/wallet
COPY --from=builder /usr/src/supernova/target/release/quantum_validation /usr/local/bin/quantum_validation

RUN mkdir -p /home/supernova/config \
    /home/supernova/data \
    /home/supernova/backups \
    /home/supernova/wallet && \
    chown -R supernova:supernova /home/supernova

USER supernova
WORKDIR /home/supernova

# P2P (8333), Authenticated JSON-RPC/REST (8332), Prometheus metrics (9090)
EXPOSE 8333 8332 9090

ENV RUST_LOG="info"
ENV TZ="UTC"

HEALTHCHECK --interval=20s --timeout=6s --start-period=15s --retries=5 \
    CMD curl -fsS http://127.0.0.1:8332/health >/dev/null || exit 1

ENTRYPOINT ["/usr/local/bin/supernova-node"]
CMD ["--config", "/home/supernova/config/node.toml"]
