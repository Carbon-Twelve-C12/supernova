# Supernova (`SNV`): A Post-Quantum Proof-of-Work Layer-1 with Zero-Lattice Vaults

**Version:** 2.1 (Mainnet `v1.0` Technical Specification)  
**Date:** December 2026  
**Stewardship:** Open-Source Independent Maintainer (Fair Launch · 0% Premine · 0% Team/VC Allocation · No Foundation)  
**Website:** https://supernovanetwork.xyz  
**Repository:** https://github.com/Carbon-Twelve-C12/supernova  

---

## Abstract

Classical elliptic-curve blockchains (`secp256k1`, `Ed25519`, `BLS12-381`) rely on the Elliptic Curve Discrete Logarithm Problem, which Shor's quantum algorithm solves in polynomial time. Even on UTXO networks where unspent addresses commit to public-key hashes, spending an output exposes the raw public key in the mempool during confirmation. Meanwhile, retrofitting an established classical ledger into a post-quantum signature system requires contentious hard forks or forced coin migrations.

**Supernova (`SNV`)** is a pure-Rust, Bitcoin-style **UTXO Proof-of-Work Layer-1 blockchain** engineered from block 0 for post-quantum spend authorization, deterministic integer consensus, and genuine fair-launch mining mechanics without corporate or foundation control. Mainnet **`v1.0`** ships:

1. **Finalized Pure-Rust NIST Post-Quantum Cryptography (FIPS 202 / 203 / 204 / 205):** `SHA3-512` Proof-of-Work, `ML-DSA-65` (`v0`) and `ML-DSA-87` (`v1`, default, NIST Level 5, module rank $k=8$) transaction signatures, **zero-lattice `SLH-DSA-SHAKE-256s` hash-only Cold Vaults (`v2`)**, deterministic 24-word BIP39 post-quantum HD wallets, and a **Hybrid `X25519 + ML-KEM-1024`** peer-authentication handshake over `libp2p 0.57` (in `v1.0`, wire traffic itself is encrypted by Noise XX / X25519; stream-level hybrid payload encryption is scheduled for `v1.1`).
2. **SegWit v2 Witness Separation & Crypto-Agile Output Descriptors (`v0`–`v15`):** Non-malleable `txid` vs `wtxid`, a 4:1 witness weight discount (`MAX_BLOCK_WEIGHT = 16,000,000 WU`), BIP-141-style coinbase witness commitments, and reserved soft-fork witness tiers `v4`–`v15`.
3. **Native `v3` Timelocked Recovery Vaults (Deposit-Relative):** Opt-in UTXO vaults pairing consensus-enforced deposit-relative timelocked `ML-DSA` hot spends with **0-block-delay offline `SLH-DSA-SHAKE-256s` emergency recovery sweeps**.
4. **Anti-Instamine Fair-Launch Consensus (`ADR-0012`):** Strict **42,000,000 SNV** hard cap (`50 SNV` initial block subsidy from Block 1, halving every `420,000` blocks; `0 SNV` unspendable `OP_RETURN` genesis; **0% premine, 0% VC/team allocation, 0% foundation reserve, and 0% mandatory protocol tax**); per-block integer **LWMA-1** (`N = 60`) difficulty adjustment in 512-bit arithmetic starting at realistic mainnet difficulty (`0x1d0fffff`); and a consensus-enforced **72-hour pre-published binary activation window** before Block 1 mining opens.
5. **Voluntary Off-Consensus Renewable Provenance & Panic-Free Engineering:** Voluntary REC/GO renewable-energy attestation workflows with zero impact on consensus or rewards, panic-free production Rust (`ADR-0009`), reproducible release builds, executable `everystate` TLA+ models on core state machines, and a read-only Model Context Protocol server (`@supernova/mcp-server`).

---

## 0. Scope Boundary: What Ships in Mainnet `v1.0` vs. `v1.1+` Roadmap

Every statement in this specification distinguishes strictly between **code active on Mainnet `v1.0` nodes** and **future roadmap / library-only components**:

| Capability | Status | Exact Implementation Reality |
|---|---|---|
| **Pure-Rust UTXO L1 & `SHA3-512` PoW** | **Live in `v1.0`** | Enforced by `ChainState` (`node/src/storage/persistence.rs`) and `supernova-core` |
| **Per-Block Integer LWMA-1 DAA (`N = 60`)** | **Live in `v1.0`** | `supernova-core/src/consensus/difficulty_retarget.rs` (`Wide512`, zero floats, `ADR-0012`) |
| **72h Pre-Published Genesis Activation** | **Live in `v1.0`** | `node/src/blockchain/genesis.rs`, `supernova-core/src/consensus/chain_params.rs`, `ADR-0012` |
| **NIST FIPS 204/205 Signatures (`v0`–`v2`) & `v3` Vaults** | **Live in `v1.0`** | Enforced in consensus UTXO validation (`supernova-core/src/types/{transaction,witness_program}.rs`) |
| **24-Word BIP39 PQ HD Wallet & Solo Miner** | **Live in `v1.0`** | `wallet/` (`supernova-wallet`), `miner/` (`supernova-miner`), `cli/` (`supernova-cli`), `mcp/` |
| **libp2p Noise XX Transport + PQ Handshake** | **Live in `v1.0`** | `node/src/network/p2p.rs`; hybrid handshake authenticates peers over Noise XX (X25519) |
| **Voluntary Renewable Telemetry & REC/GO Docs** | **Live in `v1.0`** | Off-consensus REST/RPC reporting & operator guide (`docs/ENVIRONMENTAL_FEATURES.md`); 0% tax |
| **Hybrid `ML-KEM-1024 + X25519` Stream Encryption** | **Deferred (`v1.1`)** | Handshake runs in `v1.0`; encrypting live wire payloads with hybrid session keys ships in `v1.1` |
| **Post-Quantum Lightning Network** | **Deferred (`v1.1+`)** | Library code exists in `supernova-core/src/lightning/`; disabled on mainnet (`enable_lightning = false`) pending dedicated audit |
| **BTC → SNV HTLC Atomic Swap Router** | **Deferred (`v1.1+`)** | Library prototype in `supernova-core/src/atomic_swap/`; not wired into running nodes and no HTLC script opcodes in `v1.0` consensus |
| **Bonded / Slashed Green Oracle Committees** | **Deferred (`v1.1+`)** | Library code in `green-verification/`; disconnected from consensus and no on-chain staking/slashing in `v1.0` |
| **Automated Full-Node Archival Witness Pruning** | **Deferred (`v1.1`)** | `Block::prune_witnesses()` exists as a data-structure primitive; automated background pruning pipeline ships in `v1.1` |
| **Two-Step `OP_VAULT` Covenants (`v4`)** | **Deferred (`v1.1+`)** | `v1.0` `v3` vaults use deposit-relative timelocks; on-chain withdrawal triggers are planned as an opt-in `v4` soft fork |
| **FlyClient `HeaderMmr` On-Chain Commitments** | **Deferred (`v1.1+`)** | Verifier complete in `supernova-core`; on-chain header commitment planned via soft fork |

---

## 1. Motivation & Dual-Horizon Threat Model

### 1.1 The Quantum Threat to Classical Stores of Value
Bitcoin, Ethereum, Solana, and first-generation ZK-PoW chains relying on elliptic curves (`secp256k1`, `BLS12-381`, `Ed25519`) derive spend authorization from ECDLP. Every spend on a classical UTXO chain exposes the raw public key in the mempool prior to confirmation, creating a mempool front-running window for any sufficiently capable cryptographically relevant quantum computer (CRQC). Supernova eliminates elliptic-curve spend authority from **Block 0**: every transaction from genesis uses finalized NIST post-quantum signatures.

### 1.2 Structured-Lattice Diversification & Zero-Lattice Fallback
Module-lattice schemes (`ML-DSA`, `ML-KEM`) are compact and fast, making them practical defaults for everyday transactions. However, relying on a single mathematical hardness family across a multi-decade store of value creates correlated cryptanalytic risk (as highlighted by ongoing research into structured-lattice algorithms, including CIRG Statement #1, November 2026 — which confirmed no practical break of NIST `ML-DSA-65/87` or `ML-KEM-1024`, while underscoring the prudence of high module rank and non-lattice fallbacks).

Supernova addresses this directly in `v1.0`:
1. **Default CNSA 2.0 Level 5 (`v1` `ML-DSA-87`, rank $k=8$)** for standard receives, with compact **`v0` `ML-DSA-65`** for lightweight hot spending.
2. **Zero-Lattice Cold Vaults (`v2` `SLH-DSA-SHAKE-256s`, NIST FIPS 205):** Hash-only signatures relying exclusively on SHAKE-256/Keccak with **zero lattice assumptions**.
3. **Reserved Soft-Fork Tiers (`v4`–`v15`):** Clean witness-version dispatch allowing future soft-fork signature schemes (e.g., FIPS 206 FN-DSA or hash-based witness aggregation) without disrupting existing UTXOs.

### 1.3 Immutability vs. Forkless Runtime Governance
Supernova is built as a minimal custom **pure-Rust UTXO node** with zero on-chain sudo keys, zero treasury governance tax, and Bitcoin-style opt-in node-operator consensus for all protocol rules. No foundation, developer key, or council can alter monetary policy or freeze funds.

---

## 2. Fair-Launch Monetary Policy & Anti-Instamine Schedule (`ADR-0012`)

Supernova launches strictly as a **100% Proof-of-Work fair launch**:
- **Premine:** `0%` (Block 0 coinbase pays `0 SNV` to an unspendable empty script).
- **VC / Team / Foundation Reserve:** `0%` (no corporate issuer, no token sale, no team allocation, no foundation).
- **Mandatory Protocol / Environmental Tax:** `0%` — **100% of every block subsidy and transaction fee accrues directly to the winning miner**.

### Canonical Emission Schedule (`block_subsidy`)
Let $h \ge 0$ denote block height, $S_0 = 50\text{ SNV} = 5 \times 10^9$ base units, and $H = 420{,}000\text{ blocks}$ ($\approx 2.0\text{ years}$ at $T = 150\text{ s}$). Implemented in [`supernova-core/src/types/units.rs`](../supernova-core/src/types/units.rs) using pure integer arithmetic:

$$
R(h) = \begin{cases}
0 & \text{if } h = 0 \\
\left\lfloor \dfrac{S_0}{2^{\lfloor h / H \rfloor}} \right\rfloor & \text{if } h \ge 1 \text{ and } \lfloor h / H \rfloor < 64 \\
0 & \text{otherwise}
\end{cases}
$$

Summing across all 64 halving epochs bounds total supply strictly below the **`42,000,000 SNV`** hard cap ($2 \cdot 420{,}000 \cdot 50\text{ SNV}$, minus the unspendable Block 0 genesis).

| Monetary Parameter | Mainnet `v1.0` Value | Authoritative Code Location |
|---|---|---|
| Hard Supply Cap | **`42,000,000 SNV`** ($4.2 \times 10^{15}$ base units) | `supernova-core/src/types/units.rs` |
| Genesis Output (`h = 0`) | **`0 SNV`** (unspendable `OP_RETURN` script) | `node/src/blockchain/genesis.rs` |
| Initial Block Subsidy (`h >= 1`) | **`50 SNV`**, halving every **`420,000` blocks** (~2.0 years) | `supernova-core/src/types/units.rs` |
| Target Block Time | **`150 seconds`** (2.5 minutes, ~576 blocks/day) | `supernova-core/src/consensus/difficulty_retarget.rs` |
| Coinbase Maturity | **`100 blocks`** (~4.17 hours) | `node/src/storage/persistence.rs` |
| Non-Miner Issuance / Tax | **`0 SNV`** (`0%`) | `node/src/mining/coinbase.rs` |

### Zero-Advantage 72-Hour Pre-Published Genesis Activation (`ADR-0012`)
To prevent any launch-day build or sync head start:
1. Block 0 is mined and anchored to a live finalized Bitcoin mainnet block hash **72 hours prior** to mining activation (`MAINNET_MINING_ACTIVATION_TIMESTAMP = MAINNET_GENESIS_TIMESTAMP + 259_200`).
2. Signed, reproducible `v1.0.0` binaries, `SHA256SUMS`, container images, and the locked `MAINNET_GENESIS_HASH` are published **72 hours in advance** so every solo miner, pool, and independent seed operator verifies binaries and syncs to Block 0 ahead of time.
3. Consensus enforces **`block1.timestamp >= MAINNET_MINING_ACTIVATION_TIMESTAMP`** (alongside the standard future-drift limit), so Block 1 mining opens simultaneously worldwide.

---

## 3. Nakamoto UTXO Consensus, Per-Block LWMA-1 & SegWit v2

### 3.1 NIST FIPS 202 `SHA3-512` Proof-of-Work
Supernova uses **NIST FIPS 202 `SHA3-512` (Keccak)** for block header hashing and Proof-of-Work — backed by ~20 years of public cryptanalysis and 256-bit quantum Grover security.

### 3.2 Per-Block Integer Difficulty Adjustment — Zawy LWMA-1 (`ADR-0012`)
Rather than a 2,016-block epoch retarget (which allows multi-epoch launch instamines *and* multi-week stalls if transient launch hashpower leaves), Supernova `v1.0` uses **per-block integer LWMA-1** (`N = 60` blocks, ~2.5 hours at `150 s`) implemented in [`supernova-core/src/consensus/difficulty_retarget.rs`](../supernova-core/src/consensus/difficulty_retarget.rs) with **zero floating point (`Wide512`)**:
- **Mainnet Starting Difficulty:** `MAINNET_GENESIS_DIFFICULTY_BITS = 0x1d0fffff` (~268M hashes/block) with network floor `pow_limit_bits = 0x1d7fffff` (~33.5M hashes/block).
- **Per-Block Computation (`h >= 2`):** Uses up to $k = \min(h - 1, 60)$ trailing solve intervals along the candidate block's **own ancestry** (`prev_block_hash`), clamping each solve time $s_i \in [1, 6T]$ ($T = 150\text{ s}$):
  $$L = \sum_{i=1}^{k} i \cdot s_i, \qquad \text{next\_target} = \text{clamp}\!\left(\frac{\left(\sum_{i=1}^{k} \text{target}_i\right) \cdot L}{k \cdot T \cdot \frac{k(k+1)}{2}},\; \frac{\text{prev\_target}}{2},\; 2 \cdot \text{prev\_target}\right)$$
  bounded above by `pow_limit_bits` and encoded into canonical compact `nBits`.
- **Properties:** Exact fixed point at `150 s` spacing; tightens >100× within ~15 fast blocks against any hashpower burst; recovers smoothly within minutes if hashpower drops; and cannot be swung >2× in a single block by timestamp manipulation.
- **Timestamp & Fork Choice Rules:** Every non-genesis block must strictly exceed the **Median-Time-Past (MTP)** of the preceding 11 ancestors and stay within the future-drift limit. Competing valid branches resolve deterministically by **heaviest cumulative `U256` chainwork** at any depth (`MostWorkReorg.tla`), with crash-safe atomic multi-tree sled reorganizations. Non-genesis coinbases must commit their exact BIP-34 block height.

### 3.3 SegWit v2 Witness Separation & 4:1 Weight Accounting
Post-quantum signatures are 50×–465× larger than classical Schnorr signatures. Supernova separates transaction authorization data into dedicated per-input / transaction-level witnesses (`supernova-core/src/types/{transaction,block,weight}.rs`):
1. **Non-Malleable `txid` vs `wtxid`:** `txid` commits strictly to the non-witness transaction body, while `wtxid` includes witness data and is committed into a mandatory **BIP-141-style Witness Merkle Root** in the coinbase transaction.
2. **4:1 Witness Weight Discount:**
   $$\text{Weight}(tx) = 4 \cdot \text{BaseBytes}(tx) + \text{WitnessBytes}(tx)$$
   With `MAX_BLOCK_WEIGHT = 16,000,000 WU` (`4,000,000` max base bytes), UTXO-set growth stays bounded like a 4 MiB base chain while giving 4× block-space headroom for post-quantum witnesses.
3. **Network-Bound Sighash (`ADR-0011`):** Every transaction signature commits to the network ID, spent output amounts, and spent output scripts (eliminating cross-network replay and amount-spoofing by untrusted nodes).

---

## 4. Finalized NIST Post-Quantum Signatures, Wallets & P2P Transport

### 4.1 Versioned Witness Descriptors (`v0`–`v15`)
Every `TransactionOutput::pub_key_script` uses an explicit, consensus-enforced versioned descriptor (`[version: u8][program_len: u8][program]`) in [`supernova-core/src/types/witness_program.rs`](../supernova-core/src/types/witness_program.rs). Legacy unversioned scripts are rejected in consensus (`ADR-0011`):

| Version | Wire Prefix | Program Length | Cryptographic Scheme | Key / Sig Size | Role |
|---|---|---|---|---|---|
| **`v0`** | `0x00 0x20` | 32 B (`SHA3-512(pk)[..32]`) | **NIST FIPS 204 ML-DSA-65** (Level 3) | 1,952 B / 3,309 B | Compact everyday hot spending |
| **`v1`** *(default)* | `0x01 0x20` | 32 B (`SHA3-512(pk)[..32]`) | **NIST FIPS 204 ML-DSA-87** (Level 5, $k=8$) | 2,592 B / 4,627 B | Default high-security receive & spend |
| **`v2`** | `0x02 0x20` | 32 B (`SHA3-512(pk)[..32]`) | **NIST FIPS 205 SLH-DSA-SHAKE-256s** (Level 5) | 64 B / 29,792 B | **Zero-lattice hash-only Cold Vault** |
| **`v3`** | `0x03 0x24` | 36 B (`4B LE delay \|\| 32B commit`) | **Timelocked Recovery Vault** (`ML-DSA` + `SLH-DSA`) | Hot or Recovery witness | Deposit-relative timelocked hot spend + 0-delay offline sweep |
| **`v4`–`v15`** | `0x04..0x0F` | 2–40 B | Reserved soft-fork upgrade slots | Unchecked in consensus; non-standard in relay | Forward crypto-agility (BIP-141/Taproot-style soft forks) |

Consensus strictly verifies that spending signatures match the output's version, security level, and public-key hash commitment (`pq_pubkey_commitment`), preventing downgrade attacks and unused authorization bloat.

### 4.2 Deterministic 24-Word BIP39 Post-Quantum HD Wallets
Pure-Rust `fips204` (`0.5.2`) and `fips205` derive deterministic hierarchical key trees for `ML-DSA-65`, `ML-DSA-87`, and `SLH-DSA-SHAKE-256s` from a single **24-word (256-bit) BIP39 mnemonic** (`wallet/src/quantum_wallet/keystore.rs`), encoded as Bech32m addresses (`nova1...` mainnet, `tnova1...` testnet) and encrypted on disk with **Argon2id (64 MiB) + AES-256-GCM**. A crash-safe reservation journal (`wallet/src/quantum_wallet/reservation_journal.rs`) prevents accidental double-spends across restarts.

### 4.3 P2P Networking (`libp2p 0.57` — Exact `v1.0` Transport Status)
- **Live in `v1.0`:** Full nodes connect over `libp2p 0.57` TCP (`8333`) encrypted by **Noise XX (classical X25519)**. Peers additionally execute the `HybridPqSession` peer-authentication handshake (`X25519 + NIST FIPS 203 ML-KEM-1024`, authenticated by `ML-DSA-87` node identities, [`supernova-core/src/network/quantum_p2p.rs`](../supernova-core/src/network/quantum_p2p.rs)).
- **Honest Caveat:** In `v1.0`, wire-level traffic payloads remain protected by Noise XX (X25519) only; recorded P2P traffic is **not** yet protected against a future quantum computer. Encrypting live P2P streams with the derived hybrid `ChaCha20-Poly1305` session keys is scheduled for **`v1.1`**.
- **DoS & Sync Hardening:** Per-peer and per-subnet/IPv6-`/64` connection caps, reserved outbound slots, bounded gossipsub decoding (forwarding only after validation/mempool acceptance), per-peer directed sync inboxes with `Ping`/`Pong` flow control, and round-robin sync peer scheduling (`node/src/sync_tracker.rs`).

---

## 5. `v3` Timelocked Recovery Vaults (Deposit-Relative)

A `v3` output commits 38 bytes:
```text
[0x03][0x24][delay_blocks: u32 LE][vault_commitment: 32 bytes]
where vault_commitment = SHA3-512("supernova-vault-v3" || SHA3-512(hot_pk)[..32] || SHA3-512(recovery_pk)[..32])[..32]
```

### Consensus-Enforced Dual Spend Paths
1. **Path A — `HotTimelockedSpend` (`ML-DSA-65` or `ML-DSA-87`):**
   Reveals `(hot_pk, recovery_pk_hash, signature)`, verifies `vault_commitment` and `vault_hot_sighash`, and enforces:
   $$\text{current\_height} \ge \text{utxo\_confirm\_height} + \text{delay\_blocks}$$
2. **Path B — `RecoverySweep` (0-Delay Offline `SLH-DSA-SHAKE-256s` or `ML-DSA-87`):**
   Reveals `(hot_pk_hash, recovery_pk, signature)`, verifies `vault_commitment` and `vault_recovery_sighash`, and executes immediately with **zero block delay**, displacing any conflicting unconfirmed hot spend in the mempool via RBF.

### Exact Custody Semantics & Limits in `v1.0`
In `v1.0`, `delay_blocks` counts **from the block that confirmed the deposit**, not from an on-chain withdrawal request, and hot spends are not pre-announced on-chain. A compromised hot key (or compromised AI agent holding a hot key) **cannot touch a deposit during its first `delay_blocks` blocks**, giving the owner a guaranteed recovery window while funds remain inside the lock period; once `delay_blocks` elapses, the hot key can spend immediately unless the owner rotates the deposit into a fresh vault. A two-stage withdrawal-trigger covenant (`OP_VAULT`-style on-chain unvaulting) is planned as an opt-in **`v4` soft fork**.

---

## 6. Voluntary Renewable-Energy Provenance (Off-Consensus, 0% Tax)

Supernova maintains strict monetary neutrality: **0% of block subsidies or fees are taxed, diverted, or altered based on energy claims**, and green telemetry **cannot affect block validity or fork choice**.

- **What ships in `v1.0`:**
  - Read-only node telemetry endpoints (`/api/v1/environmental/*`, `getgreenattestations`, `getnetworkgreenstats`) for miners who voluntarily publish regional grid carbon intensity and retired **EECS-GO** (Europe), **I-REC**, or **North American REC** (M-RETS, WREGIS, PJM-GATS) certificate provenance.
  - Operator documentation covering real REC/GO procurement registries ([`docs/ENVIRONMENTAL_FEATURES.md`](./ENVIRONMENTAL_FEATURES.md)).
- **What is deferred to `v1.1+`:** On-chain staked/slashed M-of-N green oracle committees (`green-verification/` exists as a standalone library crate, not connected to consensus).

---

## 7. Verification Methodology, Panic-Free Rust & Developer Tooling

### 7.1 Panic-Free Production Rust (`ADR-0009`) & Reproducible Builds
Both `supernova-core` and `supernova-node` deny `clippy::unwrap_used`, `expect_used`, `panic`, `unreachable`, `todo`, and `unimplemented` outside tests, preventing remote crash-DoS from malformed packets or blocks. Release archives are built deterministically with signed Git tags, `SHA256SUMS`, keyless Sigstore `cosign` container signatures, and CycloneDX SBOMs ([`docs/REPRODUCIBLE_BUILDS.md`](./REPRODUCIBLE_BUILDS.md)).

### 7.2 Executable TLA+ Formal Models (`everystate`) — Honest Scope
Supernova maintains 15 executable TLA+ specifications (`58/58` checks via `./scripts/verify-specs.sh`, including negative `*Broken.cfg` mutation proofs) backed by [`specs/registry.json`](../specs/registry.json):
- **Models covering live running-node / wallet consensus paths:**
  - `MostWorkReorg.tla` (live fork choice & stepped reorgs — with Rust-emitted conformance traces)
  - `MonetarySupplyConservation.tla` (0-SNV genesis, 42M cap, 0% tax, coinbase maturity, UTXO value conservation)
  - `RecoveryVault.tla` (live `v3` vault consensus rule — with Rust-emitted conformance trace)
  - `WalletReservationJournal.tla` (crash-safe wallet double-spend journal — with Rust-emitted trace)
  - `WalletKeystoreUtxo.tla` and `NodeStorageIntegrity.tla` (keystore/storage safety properties)
- **Models covering library-only or deferred modules (NOT executed by running mainnet `v1.0` nodes):**
  - `LightningChannel.tla`, `AtomicSwapHTLC.tla`, `OracleSlashing.tla`, `KeyRotation.tla`, `MinerLifecycle.tla`, `ConsensusForkChoice.tla`, and parts of `GreenOracleRegistry.tla`, `NodeShutdownAndMEV.tla`, and `NodeLifecyclePeerIdentity.tla`. (Hand-written traces for these models validate model transitions only, not live node execution.)

### 7.3 Non-Custodial Model Context Protocol Server (`@supernova/mcp-server`)
`mcp/` ships a read-only MCP server exposing 12 schema-validated tools, 3 resources, and 3 workflow prompts for chain inspection, offline `v3` vault decoding, and node/miner configuration generation with zero access to private keys or signing RPCs.

---

## 8. Theoretical Layer-1 Weight Bounds (Not Live Saturation Benchmarks)

The table below shows **analytical upper bounds** derived strictly from `MAX_BLOCK_WEIGHT = 16,000,000 WU` (`4:1` witness discount) and `150 s` target block spacing — **not** live multi-node WAN saturation measurements (full derivation in [`docs/PERFORMANCE_AND_BENCHMARK_ANALYSIS.md`](./PERFORMANCE_AND_BENCHMARK_ANALYSIS.md)):

| Spend Tier (1-in-2-out Standard Tx) | Weight (`WU`) | Raw Wire Size | Witness Share | Theoretical Max Tx / Block | Theoretical L1 Ceiling |
|---|---|---|---|---|---|
| **`v0` ML-DSA-65** (Level 3 hot) | 5,813 WU | 5,402 B | 97.5% | 2,752 | **~18.35 TPS** |
| **`v1` ML-DSA-87** (Level 5 default) | 7,771 WU | 7,360 B | 98.1% | 2,058 | **~13.72 TPS** |
| **`v2` SLH-DSA-256s** (Zero-lattice cold) | 30,408 WU | 29,997 B | 99.5% | 526 | **~3.51 TPS** |
| **`v3` Recovery Vault** (Hot / Sweep) | 7,867 / 30,504 WU | 7.4 / 30.1 KB | 98.0% / 99.5% | 2,033 / 524 | **~13.55 / 3.50 TPS** |
| **Batched Payout** (1 `v1` in → 50 outs) | 16,027 WU | 9,424 B | 76.6% | 998 tx (49,900 pays) | **~332.7 pays/s** |

*Note:* Actual sustained network throughput depends on P2P propagation latency, signature verification CPU, and mempool policy. `v1.0` uses pure-Rust `fips204`/`fips205` verification; hardware-accelerated SIMD verification (`AVX2`/`NEON`) is a non-consensus post-launch optimization.

---

## 9. Post-Genesis Protocol Roadmap (`v1.1+`)

The following components are **not active in Mainnet `v1.0`** and will only be introduced after dedicated security audits and community node-operator review:

1. **`v1.1` P2P Transport & Sync Upgrades:** Full `ML-KEM-1024 + X25519` stream payload encryption with synchronized rekeying; dedicated libp2p request-response block serving; automated background full-node archival witness pruning.
2. **`v1.1+` Layer-2 & Cross-Chain Interoperability:** Audited activation of Post-Quantum Lightning payment channels (`supernova-core/src/lightning/`) and consensus HTLC support for trustless BTC → SNV atomic swaps (`supernova-core/src/atomic_swap/`).
3. **Opt-In Soft-Fork Extensions (`v4`+):** Two-stage withdrawal-trigger vaults (`OP_VAULT`-style on-chain unvaulting), FlyClient `HeaderMmr` consensus commitments for light clients, and future NIST signature standards (e.g., FIPS 206 FN-DSA) or threshold ML-DSA custody tooling.

---

## 10. Open-Source Stewardship, Honest Risks & References

### Transparent Pre-Mainnet Disclosures
- **No External Third-Party Audit Yet:** While Supernova relies exclusively on finalized NIST standards (`fips203`/`fips204`/`fips205`), panic-free Rust (`ADR-0009`), internal adversarial security reviews, nightly AFL++ fuzzing, and `everystate` TLA+ models, **no independent third-party audit firm has audited the codebase yet**. External review and public testnet bug hunting remain top priorities.
- **Fair-Launch Decentralization Risk:** Real-world hashrate decentralization, pool diversity, and market liquidity begin only when independent miners join at genesis. Supernova's `ADR-0012` consensus rules (per-block LWMA-1, realistic `0x1d0fffff` starting difficulty, 72-hour advance binary release) are specifically designed to prevent early-miner instamines, and Mainnet Genesis will not be scheduled until independent community miners and multi-operator seed nodes complete a public Testnet v2 soak and dress rehearsal.
- **No Company / No Foundation / No Token Sale:** Supernova is open-source MIT-licensed software with no corporate issuer, no foundation treasury, and no investor or team token allocation.

### References
1. S. Nakamoto, *Bitcoin: A Peer-to-Peer Electronic Cash System*, 2008.
2. E. Lombrozo, J. Lau, P. Wuille, *BIP-141: Segregated Witness (Consensus Layer)*, 2015.
3. J. O'Beirne, *BIP-345: `OP_VAULT`*, 2023.
4. Zawy, *LWMA-1 Difficulty Algorithm*, 2018.
5. NIST, *FIPS 202: SHA-3 Standard*, 2015.
6. NIST, *FIPS 203 (ML-KEM), FIPS 204 (ML-DSA), FIPS 205 (SLH-DSA)*, 2024.
7. Cryptography Incident Review Group (CIRG), *Statement #1: Initial Assessment of Anthropic's Findings on Lattice Cryptography*, https://cirg.org/statements/1/, Nov 30, 2026.
