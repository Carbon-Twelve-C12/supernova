# Supernova Independent Verification & Reproducible Builds Guide

> **Fair-Launch Trust Anchor:** Because Supernova launches with **0% premine, 0% foundation, and an independent sole maintainer**, operators and security researchers should **never** rely on trust—every cryptographic claim, binary checksum, and formal invariant can be independently reproduced in minutes.

---

## 1. Reproduce All 40 Formal Verification Proofs (TLA+ via `everystate`)

Verify all **13 executable TLA+ specifications**, **14 broken-mutation counterexample proofs**, and **13 Rust execution trace conformance proofs** (including `ConsensusForkChoice`, `MonetarySupplyConservation`, and `RecoveryVault`) in under 10 seconds with zero Java dependencies:

```bash
# Install everystate (Rust-native TLA+ checker)
npm install -g everystate   # or: cargo install everystate

# Run the entire formal verification suite
./scripts/verify-specs.sh

# Machine-readable JSON report for CI / audit pipelines
./scripts/verify-specs.sh --json
```

---

## 2. Deterministic Production Release Builds (Docker + Pinned Rust `1.90`)

Build bit-for-bit verifiable Linux release binaries matching CI and `Dockerfile` (default production features ONLY—never `--all-features`):

```bash
# 1. Build reproducible production container image
SOURCE_DATE_EPOCH=$(git log -1 --pretty=%ct)
docker build \
  --build-arg SOURCE_DATE_EPOCH="$SOURCE_DATE_EPOCH" \
  -t supernova-node:reproducible \
  -f Dockerfile .

# 2. Extract and hash compiled release binaries
docker create --name supernova-extract supernova-node:reproducible >/dev/null
docker cp supernova-extract:/usr/local/bin/supernova-node ./supernova-node
docker cp supernova-extract:/usr/local/bin/supernova-cli ./supernova-cli
docker rm supernova-extract >/dev/null

sha256sum supernova-node supernova-cli > SHA256SUMS.txt
cat SHA256SUMS.txt
```

---

## 3. Independently Verify Post-Quantum Cryptography & Panic-Free Safety

```bash
# Run NIST FIPS 203 (ML-KEM), FIPS 204 (ML-DSA), and FIPS 205 (SLH-DSA) validation harness
cargo run --release -p quantum_validation

# Verify ADR-0009 panic-free production Rust across supernova-core and supernova-node
cargo clippy -p supernova-core -p supernova-node --lib --bins -- \
  -D clippy::unwrap_used \
  -D clippy::expect_used \
  -D clippy::panic \
  -D clippy::unreachable \
  -D clippy::todo \
  -D clippy::unimplemented

# Run full workspace test suite
cargo test --workspace --lib --bins
```
