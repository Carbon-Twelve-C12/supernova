# Supernova (`SNV`)

**Quantum-Resistant, Verifiably Green Proof-of-Work Blockchain**

<div align="center">
  <a href="https://supernovanetwork.xyz/"><img src="https://img.shields.io/badge/website-supernovanetwork.xyz-0ea5e9" alt="Website" /></a>
  <a href="https://supernovanetwork.xyz/explorer"><img src="https://img.shields.io/badge/explorer-live%20testnet-10b981" alt="Explorer" /></a>
  <a href="https://github.com/Carbon-Twelve-C12/supernova/releases"><img src="https://img.shields.io/github/v/release/Carbon-Twelve-C12/supernova?include_prereleases&color=22c55e&label=release" alt="Latest Release" /></a>
  <a href="https://discord.gg/4pyVBSGuk"><img src="https://img.shields.io/badge/Discord-Join%20Community-5865F2" alt="Discord" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-64748b" alt="MIT License" /></a>
  <br/>
  <strong>Live 4-Node Global Public Testnet v2 (EU + US) · Fair-Launch Mainnet: Q1 2027 (72h Pre-Published Binary Window)</strong>
</div>

---

Supernova (`SNV`) is a fair-launch, open-source Layer-1 Proof-of-Work blockchain written in Rust. It replaces classical elliptic-curve cryptography at the consensus layer with finalized **NIST post-quantum standards (FIPS 203/204/205)** and combines **SHA3-512 Proof-of-Work** with voluntary **REC/GO verifiable green-mining provenance**.

## Fair Launch & Monetary Policy

| Parameter | Specification |
|---|---|
| **Ticker** | `SNV` (`tSNV` on testnet) |
| **Hard Supply Cap** | `42,000,000 SNV` (`1 SNV = 100,000,000` atomic units) |
| **Initial Block Subsidy** | `50 SNV` per block from Block 1 (`0 SNV` unspendable genesis output) |
| **Halving Interval** | Every `420,000` blocks (~2 years at `150s` target block time; `42,000,000 SNV` hard cap) |
| **Difficulty Adjustment** | Per-block integer **LWMA-1** (`N = 60` blocks, deterministic 512-bit integer arithmetic, BIP-113 MTP, zero floating point) |
| **Genesis Activation** | Signed `v1.0.0` binaries & Bitcoin-anchored Block 0 published `72 hours` before consensus-enforced Block 1 mining activation |
| **Coinbase Maturity** | `100` blocks |
| **Premine / VC / Foundation / Tax** | **0% premine, 0% investor allocation, 0% foundation reserve, 0% mandatory protocol coinbase tax** — 100% of block rewards go directly to miners |
| **Stewardship** | Open-source, no foundation or corporate entity; consensus rules are enforced strictly by independent full nodes |

---

## Core Protocol Architecture

### 1. NIST Post-Quantum Cryptography & Versioned Vaults
Supernova enforces explicit versioned witness programs encoded in **Bech32m** (`nova1...` mainnet, `tnova1...` testnet, `rnova1...` regtest) with strict anti-downgrade protection:

| Witness Version | Scheme | Standard | Purpose |
|---|---|---|---|
| **`v0`** | **ML-DSA-65** | NIST FIPS 204 (Level 3) | Compact standard post-quantum spends |
| **`v1`** *(default)* | **ML-DSA-87** | NIST FIPS 204 (CNSA 2.0 Level 5) | Default high-security receive & spend tier |
| **`v2`** | **SLH-DSA-SHAKE-256s** | NIST FIPS 205 (Level 5) | Hash-only Cold Vault with **zero lattice assumptions** |
| **`v3`** | **Timelocked Recovery Vault** | ML-DSA-87 + SLH-DSA-256s | Delayed hot-key spend + **0-delay emergency SLH-DSA recovery sweep** with atomic mempool RBF displacement |
| **`v4`** | **SHA-256 HTLC** | ML-DSA / SLH-DSA + SHA-256 | Consensus-enforced **trustless `BTC ↔ SNV` atomic swaps** (`OP_SHA256` P2WSH compatible, authoritative confirmation-height refund timelock) |
| **`v5..=v15`** | Reserved soft-fork tiers | Future upgrades | Reserved for future consensus upgrades |

Key Layer-1 features:
- **SegWit v2 Witness Separation:** Non-malleable `txid` vs `wtxid`, mandatory coinbase witness commitments, per-input post-quantum witnesses for multi-address UTXO consolidation, and archival witness pruning.
- **Deterministic Post-Quantum BIP39 HD Wallet:** 24-word BIP39 mnemonic derivation into domain-separated ML-DSA-65, ML-DSA-87, and SLH-DSA-256s keys, stored in Argon2id (64 MiB) + AES-256-GCM encrypted sled storage.
- **SHA3-512 Proof-of-Work:** Native CPU mining via standard `getblocktemplate` / `submitblock` JSON-RPC.

### 2. Verifiable Green Mining (Voluntary, 0% Protocol Tax)
- Real-time regional grid carbon-intensity telemetry and per-node energy provenance exposed via REST (`/api/v1/environmental/*`) and JSON-RPC (`getgreenattestations`, `getnetworkgreenstats`).
- Open attestation workflow for miners retiring real **European Guarantees of Origin (EECS-GO)**, **I-RECs**, or **North American RECs** (M-RETS, WREGIS, PJM-GATS) via registry providers such as Soldera, AIB, Evident, and Energy Web.
- See [docs/ENVIRONMENTAL_FEATURES.md](docs/ENVIRONMENTAL_FEATURES.md) for the complete miner attestation guide.

---

## Protocol Status

Supernova `v1.0` delivers the complete Layer-1 post-quantum Proof-of-Work protocol, wallet custody suite, mining stack, and developer tooling, with Layer-2 and transport upgrades staged for `v1.1`:

| Component | Release | Scope |
|---|---|---|
| **L1 Consensus & SHA3-512 PoW** | `v1.0` | Per-block 512-bit integer LWMA-1 difficulty, 72h genesis activation window, 256-bit `Work`, atomic multi-tree sled reorgs |
| **Post-Quantum Signatures, `v0`–`v3` Vaults & `v4` HTLC Swaps** | `v1.0` | Finalized NIST FIPS 204 (ML-DSA-65/87) & FIPS 205 (SLH-DSA-256s), SegWit v2 witnesses, fail-closed `v3` Recovery Vaults with atomic 0-delay RBF sweep, and consensus `v4` SHA-256 HTLC atomic swaps (`supernova-swap-maker` + `/swap`) |
| **P2P Networking & Header-First IBD** | `v1.0` | libp2p Noise XX transport with PQ-authenticated peer handshake, multi-batch header/block sync, and per-peer DoS rate limiting |
| **Wallet, CLI & Solo Mining** | `v1.0` | Deterministic 24-word BIP39 PQ HD `wallet` (Argon2id + AES-256-GCM), multi-address consolidation, Bearer-authenticated `supernova-cli`, native SHA3-512 `supernova-miner` |
| **Indexer, Explorer & MCP Server** | `v1.0` | Live EU testnet cluster, PostgreSQL indexer (`indexer.supernovanetwork.xyz`), block explorer, and `@supernova/mcp-server` |
| **FlyClient / `HeaderMmr` Light Client** | `v1.1` | Weighted `HeaderMmr` and Fiat-Shamir verifier complete in `supernova-core`; on-chain header commitment scheduled via soft fork |
| **Hybrid PQ P2P Stream Encryption** | `v1.1` | Full `ML-KEM-1024 + X25519` wire-stream payload encryption and synchronized rekeying built on top of the `v1.0` PQ peer handshake |
| **Post-Quantum Lightning Network** | `v1.1` | Layer-2 payment channels scheduled for activation in `v1.1` |

---

## Quick Start

### 1. Build & Verify Cryptography
```bash
git clone https://github.com/Carbon-Twelve-C12/supernova.git
cd supernova

# Build production binaries
cargo build --release --locked \
  -p supernova-node --bin supernova-node \
  -p supernova-cli --bin supernova-cli \
  -p miner --bin supernova-miner \
  -p wallet --bin supernova-wallet --bin supernova-swap-maker \
  -p quantum_validation --bin quantum_validation

# Run live NIST FIPS 203/204/205 cryptographic self-check
./target/release/quantum_validation
```

### 2. Run a Full Node & Query with `supernova-cli`
```bash
# Start a node (see docs/NODE_OPERATOR_GUIDE.md for systemd + TLS + API key setup)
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
./target/release/supernova-wallet --network mainnet init

# Derive a zero-lattice v2 SLH-DSA-256s Cold Vault or a v3 Timelocked Recovery Vault
./target/release/supernova-wallet --network mainnet new-address --scheme slhdsa256s --label cold-storage
./target/release/supernova-wallet --network mainnet create-vault --delay-blocks 576 --label main-vault

# Decode any Bech32m address or raw script_pubkey offline
./target/release/supernova-wallet decode <nova1-or-tnova1-address>
```

### 4. Reproducible Release Builds
```bash
# Build deterministic, stripped release archive + SHA256SUMS + release-manifest.json
./scripts/build-reproducible-release.sh --version v1.0.0-RC12 --out dist/release
```

---

## Repository Structure

```text
supernova/
├── supernova-core/       # Consensus types, SHA3-512 PoW, FIPS 203/204/205 crypto, v0-v3 vaults, HeaderMmr & FlyClient
├── node/                 # Full node, libp2p P2P & multi-batch IBD, sled atomic storage, mempool, JSON-RPC & REST API
├── wallet/               # Post-Quantum BIP39 HD wallet CLI & encrypted quantum_wallet library
├── cli/                  # Authenticated JSON-RPC CLI client (supernova-cli)
├── miner/                # Native SHA3-512 CPU miner (supernova-miner)
├── green-verification/   # Bonded green-oracle & REC/GO renewable-energy attestation verification
├── quantum_validation/   # Standalone NIST FIPS 203/204/205 cryptographic test binary
├── mcp/                  # @supernova/mcp-server (read-only AI & developer tooling)
├── deployments/          # Docker & exchange custody integration kits
├── scripts/              # Reproducible release builder and network verification scripts
└── docs/                 # Operator guides, API references, green-mining guide, and architecture docs
```

---

## Documentation & Community

- **Node Operator Guide:** [docs/NODE_OPERATOR_GUIDE.md](docs/NODE_OPERATOR_GUIDE.md)
- **Verifiable Green Mining & REC/GO Guide:** [docs/ENVIRONMENTAL_FEATURES.md](docs/ENVIRONMENTAL_FEATURES.md)
- **Exchange & Custody Docker Kit:** [deployments/exchange-kit/README.md](deployments/exchange-kit/README.md)
- **Security Policy & Responsible Disclosure:** [SECURITY.md](SECURITY.md)
- **Website & Explorer:** [supernovanetwork.xyz](https://supernovanetwork.xyz) · [Explorer](https://supernovanetwork.xyz/explorer) · [Testnet](https://supernovanetwork.xyz/testnet)
- **Discord:** [discord.gg/4pyVBSGuk](https://discord.gg/4pyVBSGuk)

## License

MIT License — see [LICENSE](LICENSE) for details.
