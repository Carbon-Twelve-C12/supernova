# Supernova (`NVA`)

**Quantum-Resistant, Verifiably Green Proof-of-Work Blockchain**

<div align="center">
  <a href="https://supernovanetwork.xyz/"><img src="https://img.shields.io/badge/website-supernovanetwork.xyz-0ea5e9" alt="Website" /></a>
  <a href="https://supernovanetwork.xyz/explorer"><img src="https://img.shields.io/badge/explorer-live%20testnet-10b981" alt="Explorer" /></a>
  <a href="https://github.com/Carbon-Twelve-C12/supernova/releases"><img src="https://img.shields.io/badge/release-v1.0.0--RC7-22c55e" alt="Release Candidate" /></a>
  <a href="specs/registry.json"><img src="https://img.shields.io/badge/TLA%2B%20everystate-43%2F43%20passing-6366f1" alt="Formal Verification" /></a>
  <a href="https://discord.gg/4pyVBSGuk"><img src="https://img.shields.io/badge/Discord-Join%20Community-5865F2" alt="Discord" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-64748b" alt="MIT License" /></a>
  <br/>
  <strong>Live 3-Node EU Public Testnet · Target Mainnet Genesis: January 3, 2027</strong>
</div>

---

Supernova (`NVA`) is a fair-launch, open-source Layer-1 Proof-of-Work blockchain written in Rust. It replaces classical elliptic-curve cryptography at the consensus layer with finalized **NIST post-quantum standards (FIPS 203/204/205)**, combines **SHA3-512 Proof-of-Work** with voluntary **REC/GO verifiable green-mining provenance**, and backs critical protocol state machines with executable **TLA+ formal verification (`everystate`)**.

## Fair Launch & Monetary Policy

| Parameter | Specification |
|---|---|
| **Ticker** | `NVA` (`tNVA` on testnet) |
| **Hard Supply Cap** | `42,000,000 NVA` (`1 NVA = 100,000,000` atomic units) |
| **Initial Block Subsidy** | `50 NVA` per block |
| **Halving Interval** | Every `420,000` blocks (~2 years at `150s` target block time) |
| **Difficulty Retarget** | Deterministic 512-bit integer arithmetic every `2,016` blocks (4× clamp, BIP-113 MTP, BIP-94 time-warp guard) |
| **Coinbase Maturity** | `100` blocks |
| **Premine / VC / Foundation / Tax** | **0% premine, 0% investor allocation, 0% foundation reserve, 0% mandatory protocol coinbase tax** — 100% of block rewards go directly to miners |
| **Stewardship** | Open-source, no foundation or corporate entity; consensus rules are enforced strictly by independent full nodes |

---

## Core Protocol Architecture

### 1. NIST Post-Quantum Cryptography & Anti-Downgrade Vaults
Supernova enforces explicit versioned witness programs encoded in **Bech32m** (`nova1...` mainnet, `tnova1...` testnet, `rnova1...` regtest) with strict anti-downgrade rules:

| Witness Version | Scheme | Standard | Purpose |
|---|---|---|---|
| **`v0`** | **ML-DSA-65** | NIST FIPS 204 (Level 3) | Compact standard post-quantum spends |
| **`v1`** *(default)* | **ML-DSA-87** | NIST FIPS 204 (CNSA 2.0 Level 5) | Default high-security receive & spend tier |
| **`v2`** | **SLH-DSA-SHAKE-256s** | NIST FIPS 205 (Level 5) | Hash-only Cold Vault with **zero lattice assumptions** |
| **`v3`** | **Timelocked Recovery Vault** | ML-DSA-87 + SLH-DSA-256s | Delayed hot-key spend + **0-delay emergency SLH-DSA recovery sweep** with atomic mempool RBF displacement |
| **`v4..=v15`** | Reserved soft-fork tiers | Fail-closed | Reserved for future audited upgrades (e.g. opt-in PQ shielded pool) |

Additional L1 primitives:
- **SegWit v2 Witness Separation:** Non-malleable `txid` vs `wtxid`, mandatory coinbase witness commitments, `SNIG`-tagged per-input PQ witnesses for multi-address UTXO consolidation, and archival witness pruning.
- **Deterministic Post-Quantum BIP39 HD Wallet:** 24-word BIP39 mnemonic derivation into domain-separated ML-DSA-65, ML-DSA-87, and SLH-DSA-256s keys, stored in Argon2id (64 MiB) + AES-256-GCM encrypted sled storage with a crash-safe UTXO `ReservationJournal`.
- **SHA3-512 Proof-of-Work:** Real CPU mining via standard `getblocktemplate` / `submitblock` JSON-RPC.

### 2. Verifiable Green Mining (Voluntary, 0% Protocol Tax)
- Real-time regional grid carbon-intensity telemetry and per-node energy provenance exposed via REST (`/api/v1/environmental/*`) and JSON-RPC (`getgreenattestations`, `getnetworkgreenstats`).
- Open attestation workflow for miners retiring real **European Guarantees of Origin (EECS-GO)**, **I-RECs**, or **North American RECs** (M-RETS, WREGIS, PJM-GATS) via registry providers such as Soldera, AIB, Evident, and Energy Web.
- See [docs/ENVIRONMENTAL_FEATURES.md](docs/ENVIRONMENTAL_FEATURES.md) for the complete miner attestation guide.

### 3. Formal Verification & Panic-Free Production Rust
- **Panic-Free Production Code (`ADR-0009`):** `supernova-core`, `node`, and `miner` enforce `-D clippy::unwrap_used`, `expect_used`, `panic`, `unreachable`, `todo`, and `unimplemented` outside tests.
- **TLA+ Formal Verification (`ADR-0010`):** All 82 implicit/explicit state machines are cataloged in [specs/registry.json](specs/registry.json), backed by **14 executable TLA+ specifications**, **15 broken-mutation proofs**, and **14 Rust trace conformance checks** (`43/43` passing via [`everystate`](https://github.com/mattzcarey/everystate)).
- **Cross-Language Conformance Vectors:** Deterministic emission, domain-hash, descriptor, `HeaderMmr`, and capability vectors live in [specs/conformance_vectors.json](specs/conformance_vectors.json).

---

## Honest `v1.0` Mainnet vs `v1.1` Roadmap Status

We publish exact subsystem status without marketing inflation:

| Subsystem | `v1.0` Mainnet Status | Notes |
|---|---|---|
| **L1 Consensus, SHA3-512 PoW & Atomic Reorgs** | **Ready** | 512-bit integer retarget, 256-bit `Work`, `O(1)` persisted chain-work, atomic multi-tree sled reorgs |
| **NIST FIPS 204/205 Signatures & `v0`–`v3` Vaults** | **Ready** | Verified by `quantum_validation`; fail-closed authoritative heights; mempool 0-delay `RecoverySweep` RBF |
| **P2P Networking & Multi-Batch IBD** | **Ready** | Live-verified `0 → 4,752` blocks in `<10s` over libp2p TCP across EU nodes; libp2p Noise XX + PQ-authenticated peer handshake |
| **PQ BIP39 HD `wallet`, `supernova-cli` & `supernova-miner`** | **Ready** | Multi-address PQ consolidation, Argon2id/AES-256-GCM storage, Bearer API-key RPC auth, `v2`/`v3` vault CLI & RPC |
| **Public Indexer & `@supernova/mcp-server`** | **Ready** | Live at `https://indexer.supernovanetwork.xyz`; 12 annotated read-only MCP tools (`10/10` tests passing) |
| **FlyClient / `HeaderMmr` Verifier** | **Library Verified (`v1.1` Soft-Fork)** | Fiat-Shamir work-weighted verifier + consensus `Sha256` SPV Merkle parity verified in `supernova-core`; header commitment activates via soft-fork |
| **Hybrid PQ P2P Stream Encryption (`ML-KEM-1024`)** | **`v1.1` Upgrade** | `v1.0` runs classical libp2p Noise XX + PQ peer handshake; full `HybridPqSession` wire payload encryption & synchronized `rekey()` ships in `v1.1` |
| **Lightning Network L2** | **Hard-Gated Off in `v1.0` (`v1.1`)** | `enable_lightning = false` default; `NodeConfig::validate()` refuses `Production && enable_lightning = true` until dedicated L2 audit |
| **Testnet Faucet Routes** | **Compile-Gated Out of Mainnet** | `/api/v1/faucet/*`, `requestfaucet`, `generate`, and `addtestutxo` require `--features testnet` and are stripped from production binaries |

---

## Quick Start

### 1. Build & Verify Cryptography
```bash
git clone https://github.com/Carbon-Twelve-C12/supernova.git
cd supernova

# Build production binaries (default features only — zero testnet/faucet routes)
cargo build --release --locked \
  -p supernova-node --bin supernova-node \
  -p supernova-cli --bin supernova-cli \
  -p miner --bin supernova-miner \
  -p wallet --bin wallet \
  -p quantum_validation --bin quantum_validation

# Run live NIST FIPS 203/204/205 cryptographic self-check
./target/release/quantum_validation
```

### 2. Run a Full Node & Query with `supernova-cli`
```bash
# Start a node (see docs/RUNNING_A_NODE.md for systemd + TLS + API key setup)
./target/release/supernova-node --config config/node.toml

# Query an authenticated node via Bearer API key
export SUPERNOVA_API_KEY="<your-api-key>"
./target/release/supernova-cli --rpc-url http://127.0.0.1:8332 get-blockchain-info
./target/release/supernova-cli --rpc-url http://127.0.0.1:8332 create-cold-vault --label treasury
./target/release/supernova-cli --rpc-url http://127.0.0.1:8332 create-recovery-vault 576 --label vault-main
```

### 3. Create an Offline Post-Quantum BIP39 HD Wallet & `v3` Recovery Vault
```bash
export SUPERNOVA_WALLET_PASSPHRASE="<strong-passphrase>"

# Initialize a new 24-word BIP39 PQ HD wallet (Argon2id 64 MiB + AES-256-GCM)
./target/release/wallet --network mainnet init

# Derive a zero-lattice v2 SLH-DSA-256s Cold Vault or a v3 Timelocked Recovery Vault
./target/release/wallet --network mainnet new-address --scheme slhdsa256s --label cold-storage
./target/release/wallet --network mainnet create-vault --delay-blocks 576 --label main-vault

# Decode any Bech32m address or raw script_pubkey offline
./target/release/wallet decode <nova1-or-tnova1-address>
```

### 4. Verify Formal TLA+ Specifications & Build Reproducible Releases
```bash
# Run all 43 TLA+ model, broken-mutation, and Rust trace conformance checks
./scripts/verify-specs.sh

# Build deterministic, stripped release archive + SHA256SUMS + release-manifest.json
./scripts/build-reproducible-release.sh --version v1.0.0-RC7 --out dist/release
```

---

## Repository Structure

```text
supernova/
├── supernova-core/       # Consensus types, SHA3-512 PoW, FIPS 203/204/205 crypto, v0-v3 vaults, HeaderMmr & FlyClient
├── node/                 # Full node, libp2p P2P & multi-batch IBD, sled atomic storage, mempool, JSON-RPC & REST API
├── wallet/               # Post-Quantum BIP39 HD wallet CLI & encrypted quantum_wallet library + ReservationJournal
├── cli/                  # Authenticated JSON-RPC CLI client (supernova-cli)
├── miner/                # Native SHA3-512 CPU miner (supernova-miner) & experimental Stratum library
├── green-verification/   # Bonded green-oracle & REC/GO renewable-energy attestation verification
├── quantum_validation/   # Standalone NIST FIPS 203/204/205 cryptographic test binary
├── mcp/                  # @supernova/mcp-server (read-only AI & developer tooling + wire conformance tests)
├── specs/                # 14 TLA+ formal specs, 82-SM registry.json, conformance_vectors.json, execution traces
├── scripts/              # Formal verification runner, reproducible release builder, live testnet soak verifier
└── docs/                 # Operator guides, ADRs, green-mining guide, audit reports, listing & integration plans
```

---

## Documentation & Community

- **Node Operator Guide:** [docs/RUNNING_A_NODE.md](docs/RUNNING_A_NODE.md)
- **Verifiable Green Mining & REC/GO Guide:** [docs/ENVIRONMENTAL_FEATURES.md](docs/ENVIRONMENTAL_FEATURES.md)
- **Exchange & Distribution Integration Plan:** [docs/DISTRIBUTION_AND_LISTING_PLAN.md](docs/DISTRIBUTION_AND_LISTING_PLAN.md)
- **Exchange & Custody Docker Kit:** [deployments/exchange-kit/README.md](deployments/exchange-kit/README.md)
- **Engineering & Formal Verification Guide:** [AGENTS.md](AGENTS.md)
- **Security Policy & Responsible Disclosure:** [SECURITY.md](SECURITY.md)
- **Website & Explorer:** [supernovanetwork.xyz](https://supernovanetwork.xyz) · [Explorer](https://supernovanetwork.xyz/explorer) · [Testnet](https://supernovanetwork.xyz/testnet)
- **Discord:** [discord.gg/4pyVBSGuk](https://discord.gg/4pyVBSGuk)

## License

MIT License — see [LICENSE](LICENSE) for details.
