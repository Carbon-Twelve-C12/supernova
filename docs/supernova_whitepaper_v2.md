# Supernova (`SNV`): A Formally Verified, Post-Quantum, Carbon-Negative Proof-of-Work Layer-1

**Version:** 2.0 (Pre-Mainnet Technical Specification)  
**Date:** December 2026  
**Stewardship:** Independent Creator & Sole Maintainer (Fair Launch · 0% Premine · No Foundation)  
**Website:** https://supernovanetwork.xyz  
**Repository:** https://github.com/Carbon-Twelve-C12/supernova  

---

## Abstract

Modern digital stores of value face a converging, dual-horizon cryptographic crisis: **cryptographically relevant quantum computers (CRQCs)** running Shor's algorithm threaten every elliptic-curve signature scheme (`secp256k1`, `Ed25519`, `BLS12-381`, and custom extension-field curves), while **AI-accelerated mathematical cryptanalysis** has already demonstrated autonomous, machine-verified breakthroughs against structured module lattices (CIRG Statement #1, November 2026). Meanwhile, existing Proof-of-Work networks remain either cryptographically classical, vulnerable to protocol-level governance capture, or reliant on opaque off-chain energy narratives.

**Supernova (`SNV`)** is a pure-Rust, Bitcoin-style **UTXO Proof-of-Work Layer-1 blockchain** engineered from genesis for multi-decade cryptographic conservatism, mathematical verifiability, and verifiable carbon-negative operation without distorting monetary issuance. Supernova integrates:

1. **Finalized Pure-Rust NIST Post-Quantum Cryptography (FIPS 202 / 203 / 204 / 205):** `SHA3-512` Proof-of-Work, `ML-DSA-65` (`v0`) and `ML-DSA-87` (`v1`, NIST Level 5, module rank $k=8$) transaction signatures, **zero-lattice `SLH-DSA-SHAKE-256s` hash-only Cold Vaults (`v2`)**, deterministic 24-word BIP39 post-quantum HD wallets, and a **Hybrid `X25519 + ML-KEM-1024` (NIST Level 5, $k=4$)** handshake between P2P peers over `libp2p 0.57`. In `v1.0` the P2P traffic itself is encrypted with Noise XX (X25519); encryption with the hybrid session keys is planned for `v1.1` (see §4.3).
2. **SegWit Witness Separation & Crypto-Agile Output Descriptors (`v0`–`v15`):** Distinct `txid`/`wtxid`, a 4:1 witness weight discount (`MAX_BLOCK_WEIGHT = 16,000,000 WU`), BIP-141-style coinbase witness commitments, and >97% per-transaction archival witness pruning (`prune_witnesses()`), achieving **13.7–18.4 sustained L1 TPS** (2.0×–2.6× Bitcoin L1) while keeping full validation runnable on consumer hardware.
3. **Native `v3` Timelocked Recovery Vaults (Deposit-Relative Anti-Coercion & AI-Agent-Safe Custody):** Opt-in UTXO vaults pairing consensus-enforced deposit-relative timelocked `ML-DSA` hot spends with **0-block-delay offline `SLH-DSA-SHAKE-256s` emergency recovery sweeps** — protecting against hot-key theft, physical coercion, and compromised autonomous AI agents without weakening base UTXO finality.
4. **Trustless 1-Click BTC → SNV Atomic Swaps & Post-Quantum Lightning:** A non-custodial SHA-256 HTLC Liquidity Router enabling Bitcoin holders to migrate directly into post-quantum `v2`/`v3` vaults with zero bridge custodians, alongside sub-second (`< 500 ms`) post-quantum Lightning payment channels (`10,000–100,000+ TPS`).
5. **Fair-Launch Monetary Hard Cap & Zero-Tax Green Accountability:** Strict **42,000,000 SNV** maximum supply (`50 SNV` initial subsidy, halving every `420,000` blocks at a `150 s` cadence), **0% premine, 0% foundation reserve, and 0% mandatory protocol tax** (100% of block rewards go directly to miners), paired with bonded `ML-DSA` green oracle committees verifying voluntary Renewable Energy Certificates (RECs) and carbon-offset retirements.
6. **58/58 Executable TLA+ Formal Verification, Panic-Free Rust (`ADR-0009`) & Agent Interoperability:** Machine-checked invariants across **87 cataloged state machines** via zero-Java `everystate` TLA+ models, broken-mutation proofs, and Rust execution conformance traces, complemented by deterministic reproducible release builds and a non-custodial Model Context Protocol server (`supernova-mcp`) for AI-agent chain inspection and node/miner operations.

---

## 1. Motivation & Dual-Horizon Threat Model

### 1.1 The Quantum Threat to Classical Stores of Value
Bitcoin, Ethereum, Solana, and even first-generation ZK-PoW chains relying on elliptic curves (`secp256k1`, `BLS12-381`, `Ed25519`, `Cheetah`) derive spend authorization from the Elliptic Curve Discrete Logarithm Problem (ECDLP). Shor's quantum algorithm solves ECDLP in polynomial time $O((\log q)^3)$. Even on UTXO networks where unspent addresses commit to public-key hashes, **every spend exposes the raw public key in the mempool** during confirmation — allowing a sufficiently fast CRQC to derive the private key and front-run funds with a higher fee before block inclusion. Retrofitting an existing trillion-dollar classical ledger into a post-quantum signature system requires contentious hard forks, forced coin-migration deadlines, or burning dormant early outputs.

Supernova eliminates elliptic-curve spend authority from **block 0**. Every transaction from genesis uses NIST-standardized post-quantum signatures.

### 1.2 AI-Accelerated Cryptanalysis & Structured-Lattice Diversification (CIRG Statement #1)
On November 30, 2026, Anthropic published four Lean 4 machine-verified lattice mathematics papers (`anthropics/formal-math/tree/main/lattices`), independently assessed by the 21-expert **Cryptography Incident Review Group (CIRG Statement #1, `cirg.org/statements/1/`)**. The headline paper demonstrated a theoretical quantum quasi-polynomial-time algorithm targeting structured Ring-/Module-LWE lattices — the algebraic family underpinning NIST `ML-KEM` and `ML-DSA`.

**Technical accuracy matters:** CIRG confirmed that this algorithm is **"galactic"** — at current NIST production parameters (`ML-KEM-768/1024`, `ML-DSA-65/87`), it requires vastly *more* computation than previously known attacks and requires large-scale fault-tolerant quantum computers that do not exist. There were zero classical attack improvements and zero speedups against unstructured lattices.

Nevertheless, for a multi-decade store of value, **CIRG Statement #1 establishes three critical engineering principles** that Supernova implements directly:
1. **Migrate decisively off classical ECC/RSA**, which remain exponentially easier to break via Shor's algorithm.
2. **Maximize module rank $k$ and use hybrid encryption:** Supernova uses **Hybrid `X25519 + ML-KEM-1024` (NIST Level 5, $k=4$)** for the P2P peer handshake (and, from `v1.1`, for encrypting the traffic; see §4.3) and recommends **`v1` `ML-DSA-87` (NIST Level 5, $k=8$)** for standard store-of-value receives.
3. **Eliminate single-assumption cryptographic risk via zero-lattice vaults & crypto-agility:** Supernova is the only post-quantum PoW L1 that natively ships **NIST FIPS 205 `SLH-DSA-SHAKE-256s` hash-only Cold Vaults (`v2`)** and **`v3` Timelocked Recovery Vaults** backed by offline `SLH-DSA` recovery keys — relying *strictly* on SHAKE-256/Keccak with **zero lattice assumptions** — alongside `v4`–`v15` witness slots for future soft-fork algorithm upgrades.

### 1.3 Immutability vs. Forkless Runtime Governance
A sovereign store of value cannot have a master "upgrade key" or on-chain governance council capable of mutating monetary policy or seizing funds. While frameworks such as Parity Substrate enable rapid forkless Wasm runtime upgrades, that capability introduces a permanent regulatory coercion and key-capture vector alongside a sprawling Trusted Computing Base (TCB). Supernova is written as a minimal, custom **pure-Rust UTXO node** with zero on-chain sudo keys, zero treasury governance tax, and Bitcoin-style opt-in node-operator consensus for all protocol rules.

---

## 2. Fair-Launch Monetary Policy & Supply Conservation

Supernova launches strictly as a **100% Proof-of-Work fair launch**:
- **Premine:** `0%` (genesis block coinbase is unspendable).
- **VC / Foundation / Team Reserve:** `0%` (no foundation entity exists; maintained openly by its Independent Creator & Sole Maintainer at launch).
- **Mandatory Protocol / Environmental Tax:** `0%` — **100% of every block subsidy and transaction fee accrues directly to the winning miner**.

### Canonical Emission Schedule
Let $h \ge 0$ denote block height, $S_0 = 50 \times 10^8\text{ satoshis}$ (`50 SNV`, where $1\text{ SNV} = 10^8\text{ base units}$), and $H = 420{,}000\text{ blocks}$ ($\approx 2.0\text{ years}$ at $T_{\text{block}} = 150\text{ s}$). The exact block subsidy is:

$$
R(h) = \begin{cases}
\left\lfloor \dfrac{S_0}{2^{\lfloor h / H \rfloor}} \right\rfloor & \text{if } \lfloor h / H \rfloor < 64 \\[8pt]
0 & \text{otherwise}
\end{cases}
$$

Summing across all halving epochs yields an exact asymptotic ceiling strictly bounded by:

$$
\sum_{h=0}^{\infty} R(h) \le H \cdot S_0 \sum_{e=0}^{63} 2^{-e} < 2 \cdot 420{,}000 \cdot 50\text{ SNV} = 42{,}000{,}000\text{ SNV}
$$

| Monetary Parameter | Value | Enforcement |
|---|---|---|
| Hard Supply Cap | **42,000,000 SNV** ($4.2 \times 10^{15}$ base units) | Checked integer math + `MonetarySupplyConservation.tla` (`HardCapNeverExceeded`) |
| Initial Block Subsidy | **50 SNV** | `node/src/mining/coinbase.rs` |
| Halving Interval | **420,000 blocks** (~2.0 years) | `supernova-core/src/types/units.rs` |
| Target Block Time | **150 seconds** (2.5 minutes) | `supernova-core/src/consensus/difficulty.rs` |
| Coinbase Maturity | **100 blocks** (~4.17 hours) | `MonetarySupplyConservation.tla` (`CoinbaseMaturityEnforced`) |
| Non-Miner Issuance | **0 SNV** | `MonetarySupplyConservation.tla` (`ZeroNonMinerIssuance`) |

All monetary arithmetic uses checked `u64`/`u128` operations with release-mode overflow guards and zero floating-point calculations in consensus paths.

---

## 3. Nakamoto UTXO Consensus & SegWit Witness Separation

### 3.1 Battle-Tested SHA3-512 Proof-of-Work
Rather than adopting cryptanalytically young algebraic hashes (e.g., Poseidon2 or Tip5) whose long-term resistance to Gröbner-basis or interpolation attacks remains under active study, Supernova uses **NIST FIPS 202 SHA3-512 (Keccak)** for header hashing and proof-of-work — offering ~20 years of public cryptanalysis and **256-bit post-quantum Grover security**.

### 3.2 Deterministic Integer Retargeting & Fork Choice
- **Difficulty Retargeting:** Every `2,016` blocks (~3.5 days), target difficulty adjusts via **pure integer `U512` arithmetic** (zero floating-point drift across CPU architectures) clamped within `[0.25x, 4.0x]` per epoch.
- **Timestamp Validation:** Every block timestamp must strictly exceed the **Median-Time-Past (MTP)** of the preceding 11 blocks and remain within the maximum future drift bound, neutralizing time-warp attacks.
- **Fork Choice & Atomic Reorgs:** Competing valid branches resolve deterministically by **heaviest cumulative `U256` chainwork** however far back they split; with equal work, the branch that was active first stays. Reorganizations are crash-safe. [`specs/MostWorkReorg.tla`](../specs/MostWorkReorg.tla) checks this in a bounded model (`MostWorkWins`, `NeverSettlesOnLessWork`, `NoInvalidBlockActive`), and [`specs/ConsensusForkChoice.tla`](../specs/ConsensusForkChoice.tla) checks the difficulty and timestamp bounds (`DifficultyWithinBounds`, `TimestampsMonotonicMTP`).

### 3.3 SegWit Witness Separation, 4:1 Weight Accounting & Archival Pruning
Raw post-quantum signatures are 50×–465× larger than classical Schnorr signatures. Supernova separates transaction authorization data into a dedicated witness structure (`supernova-core/src/types/{transaction,block,weight}.rs`):

1. **Malleability-Free Identifiers:**
   - `txid` hashes strictly the non-witness transaction body (version, inputs, outputs, locktime), eliminating third-party transaction malleability for Lightning channels and HTLC atomic swaps.
   - `wtxid` hashes the full transaction including post-quantum witness data and is committed into a **BIP-141-style Witness Merkle Root** embedded in the coinbase transaction.
2. **4:1 Witness Weight Discount:**
   $$\text{Weight}(tx) = 4 \cdot \text{BaseBytes}(tx) + \text{WitnessBytes}(tx)$$
   With `MAX_BLOCK_WEIGHT = 16,000,000 WU` (`4,000,000` max non-witness base bytes), Supernova limits UTXO-set growth identically to a 4 MiB base chain while granting 4× headroom for post-quantum witnesses — yielding **13.7–18.4 sustained L1 TPS**.
3. **>97% Per-Transaction Archival Witness Pruning:**
   Because 97.5%–99.5% of a transaction's wire footprint resides in its witness, full nodes that have cryptographically verified historical blocks can invoke `Block::prune_witnesses()` past deep confirmation depth, shrinking archival storage from ~5.4–30 KB/tx down to **~137 bytes/tx** (>80% total disk reduction, ~30–40 GB/year at 50% block utilization).

---

## 4. Finalized NIST Cryptographic Architecture & Crypto-Agile Descriptors

### 4.1 Versioned Output Descriptors (`v0`–`v15`)
Every `TransactionOutput::pub_key_script` uses an explicit, consensus-enforced 1-byte version prefix (`[version: u8][program_len: u8][program: program_len bytes]`) implemented in [`supernova-core/src/types/witness_program.rs`](../supernova-core/src/types/witness_program.rs):

| Version | Wire Prefix | Program Length | Cryptographic Scheme | Security Class & Lattice Independence | Recommended Role |
|---|---|---|---|---|---|
| **`v0`** | `0x00 0x20` | 32 B (`SHA3-512(pk)[..32]`) | **NIST FIPS 204 ML-DSA-65** | NIST Level 3 (1,952 B pk / 3,309 B sig) | Lightweight everyday hot spending |
| **`v1`** | `0x01 0x20` | 32 B (`SHA3-512(pk)[..32]`) | **NIST FIPS 204 ML-DSA-87** | **NIST Level 5, rank $k=8$** (2,592 B pk / 4,627 B sig) | **Recommended standard receive & high-value hot wallet** |
| **`v2`** | `0x02 0x20` | 32 B (`SHA3-512(pk)[..32]`) | **NIST FIPS 205 SLH-DSA-SHAKE-256s** | **Hash-Only · Zero Lattice Assumptions** (64 B pk / 29,792 B sig) | **Multi-decade sovereign cold storage** (immune to any lattice breakthrough) |
| **`v3`** | `0x03 0x24` | 36 B (`4B LE delay \|\| 32B commit`) | **Timelocked Recovery Vault** (`ML-DSA` hot + `SLH-DSA` cold) | Anti-coercion + zero-lattice offline clawback | **Sovereign vaults, institutional custody, & AI-agent-safe wallets** |
| **`v4`–`v15`** | `0x04..0x0F` | 2–40 B | Reserved soft-fork upgrade slots | Forward crypto-agility (e.g., FIPS 206 FN-DSA, STARK witness aggregation) | Future non-disruptive soft forks |

**Anti-Downgrade Enforcement:** Consensus strictly validates that the spending witness's signature scheme and security level match the referenced UTXO's descriptor version and public-key commitment (`pq_pubkey_commitment`), preventing cross-version downgrade attacks.

### 4.2 Deterministic 24-Word BIP39 Post-Quantum HD Wallets
Pure-Rust `fips204` (`KeyGen_internal`) and `fips205` (`slh_keygen_internal`) enable **fully deterministic hierarchical key derivation** from a single standard 24-word BIP39 mnemonic (`wallet/src/quantum_wallet/keystore.rs`), cleanly deriving isolated key trees for `ML-DSA-65`, `ML-DSA-87`, and `SLH-DSA-SHAKE-256s` with Bech32m checksummed addresses (`nova1...` on mainnet, `tnova1...` on testnet). All secret key buffers implement `ZeroizeOnDrop` with redacted `Debug` output.

### 4.3 Hybrid `X25519 + ML-KEM-1024` P2P Handshake (`libp2p 0.57`)
> **Status:** in `v1.0` peers perform the handshake below to authenticate each other, but traffic is encrypted by libp2p's Noise XX transport (classical X25519) only. Encrypting the stream with the hybrid session keys is planned for `v1.1`; until then, recorded traffic is not protected against a future quantum computer.

To prepare for encryption that defeats "Harvest Now, Decrypt Later" surveillance, and following CIRG Statement #1's hybrid + maximum-rank guidance, Supernova `v1.0` already runs the `HybridPqSession` handshake (protocol v2, [`supernova-core/src/network/quantum_p2p.rs`](../supernova-core/src/network/quantum_p2p.rs)) atop `libp2p 0.57`:
1. Both peers authenticate ephemeral `X25519` public keys and a **NIST FIPS 203 `ML-KEM-1024` (NIST Level 5, $k=4$; 1,568 B ek / 1,568 B ct)** key exchange using their long-term `ML-DSA-87` node identities.
2. Both classical (`X25519`) and post-quantum (`ML-KEM-1024`) shared secrets are bound with the full signed handshake transcript via domain-separated `SHA3-512` (`"supernova-p2p-hybrid-x25519-mlkem1024-v2"`), so that the session keys stay secret as long as *either* primitive holds.
3. The session has directional `ChaCha20-Poly1305` AEAD keys with strictly monotonic 64-bit sequence counters that reject replay, reflection, and tampering. From `v1.1` the P2P traffic will be encrypted with them.

ASN/IP-subnet peer diversity caps and commit-reveal mempool MEV protection are separate mechanisms and do not depend on this session.

---

## 5. `v3` Timelocked Recovery Vaults (Deposit-Relative Recovery Custody)

Supernova solves self-custody theft and physical coercion **without weakening normal UTXO finality** (unlike global account-level reversible transactions).

### Wire Format & Commitment Binding
A `v3` output commits 38 bytes:
```text
[0x03][0x24][delay_blocks: u32 LE][vault_commitment: 32 bytes]
where vault_commitment = SHA3-512("supernova-vault-v3" || SHA3-512(hot_pk)[..32] || SHA3-512(recovery_pk)[..32])[..32]
```

### Dual Spend Paths (Consensus-Enforced)
1. **Path A — `HotTimelockedSpend` (`ML-DSA-65` or `ML-DSA-87`):**
   - Reveals `(hot_pk, recovery_pk_hash, signature)` in `VaultSpendWitness`, proves `vault_commitment` matches, verifies `vault_hot_sighash`, and **strictly enforces**:
     $$\text{current\_height} \ge \text{utxo\_confirm\_height} + \text{delay\_blocks}$$
   - Any spend attempt prior to the elapsed block delay is rejected by consensus (`HotNeverSpendsBeforeDelay` proved in `specs/RecoveryVault.tla`).
2. **Path B — `RecoverySweep` (0-Delay Offline `SLH-DSA-SHAKE-256s` or `ML-DSA-87`):**
   - Reveals `(hot_pk_hash, recovery_pk, signature)`, proves `vault_commitment` matches, verifies `vault_recovery_sighash`, and **executes immediately with zero block delay**, so the owner can sweep a deposit at any time while it is unspent.

### AI-Agent-Safe Custody Pattern
Because `v3` vaults separate day-to-day operational spending from sovereign clawback authority, an owner can provision a bounded hot key (`ML-DSA`) to an autonomous AI agent while retaining the offline hash-only `SLH-DSA-SHAKE-256s` recovery key. The delay counts from the block that confirmed the deposit, not from a withdrawal attempt, and a hot spend is not announced on the chain. A compromised agent therefore cannot touch a deposit during its first `delay_blocks` blocks, but it can spend older deposits at once. To stay protected, the owner has to move funds to a new vault before the delay ends. A two-stage withdrawal-trigger covenant (`OP_VAULT`-style on-chain unvaulting) is planned as an opt-in `v4` soft fork.

---

## 6. Trustless BTC → SNV Interoperability & Layer-2 Scaling

### 6.1 Trustless 1-Click BTC → SNV Atomic Swap Liquidity Router
Centralized exchanges and multisig bridges are the single largest source of custody loss in crypto. Supernova ships a native **BTC → SNV Atomic Swap Liquidity Router** (`supernova-core/src/atomic_swap/liquidity_router.rs`, formally verified by `specs/AtomicSwapHTLC.tla`):
1. The Bitcoin holder generates a 32-byte secret preimage $S$ locally and computes $H = \text{SHA-256}(S)$ (natively compatible with Bitcoin `OP_SHA256` P2WSH HTLCs and Supernova HTLC scripts).
2. The holder locks BTC into a Bitcoin HTLC paying a liquidity maker upon revealing $S$, with refund timelock $T_{\text{BTC}}$ (e.g., `144` BTC blocks $\approx 24\text{ h}$).
3. The liquidity maker locks quoted SNV into a Supernova HTLC with the identical hashlock $H$ and **asymmetric shorter timelock** $T_{\text{SNV}} = T_{\text{BTC}} / 2$ (e.g., `288` SNV blocks $\approx 12\text{ h}$).
4. The user claims SNV by revealing $S$ on Supernova — optionally sweeping funds **directly into a `v2` `SLH-DSA` Cold Vault or `v3` Recovery Vault** — which atomically allows the maker to claim the BTC HTLC. If the maker stalls, both sides refund cleanly after timeout with zero custodial risk.

### 6.2 Post-Quantum Lightning Network
For everyday retail payments and high-frequency micropayments, Supernova integrates a native **Post-Quantum Lightning Network** (`supernova-core/src/lightning/`, verified by `specs/LightningChannel.tla`):
- Bi-directional payment channels funded on malleability-free SegWit UTXOs,
- Post-quantum HTLCs, onion-routed multi-hop payments, and watchtower breach-remediation services,
- Sub-second settlement (**`< 500 ms`**) and **10,000–100,000+ TPS** horizontal capacity across the channel graph, with optional green-weighted pathfinding preferring low-carbon routing nodes.

---

## 7. Verifiable Carbon-Negative Mining Without Protocol Taxes

Supernova rejects the false dichotomy between Proof-of-Work security and environmental accountability — and equally rejects protocol-level "green taxes" that violate monetary neutrality:

1. **Grid & Hardware Telemetry:** Nodes and miners can voluntarily attest hardware efficiency (J/TH) mapped against regional WattTime, IFI, and IEA grid carbon-intensity factors.
2. **Bonded `ML-DSA` Green Oracle Committees:** Decentralized M-of-N oracle committees stake collateral to verify Renewable Energy Certificates (RECs) and carbon-credit retirements with epoch-bound attestations, cryptographic certificate nullifier sets (blocking double-counting), and provable slashing (`specs/OracleSlashing.tla`, `specs/GreenOracleRegistry.tla`).
3. **Zero Monetary Distortion:** **0%** of any block subsidy is diverted to any treasury or foundation. Verified renewable miners earn transparent public REC credentials and optional fee-market preference, while miners and users may voluntarily retire verifiable carbon offsets to achieve a net carbon-negative footprint.

---

## 8. Formal Verification, Panic-Free Engineering & AI Agent Infrastructure

### 8.1 Executable `everystate` TLA+ Formal Verification (58/58 Checks)
Supernova catalogs **87 state machines** across core consensus, cryptography, Lightning, swaps, wallet, miner, and node subsystems in [`specs/registry.json`](../specs/registry.json), verified with zero-Java Rust-native `everystate` (`./scripts/verify-specs.sh` — **58/58 passing checks**):

| Formal Specification | Key Safety / Liveness Invariants Proved | Mutation Catch & Trace |
|---|---|---|
| `MostWorkReorg.tla` | `MostWorkWins`, `NeverSettlesOnLessWork`, `NoInvalidBlockActive`, `OneBranchActive` | 4 mutations (exit 12) + 2 `.jsonl` traces |
| `ConsensusForkChoice.tla` | `HeaviestWorkWins`, `NoUnboundedReorg`, `DifficultyWithinBounds`, `TimestampsMonotonicMTP` | `Broken.cfg` (exit 12) + `.jsonl` trace |
| `MonetarySupplyConservation.tla` | `HardCapNeverExceeded`, `ZeroNonMinerIssuance`, `CoinbaseMaturityEnforced`, `NoUtxoDoubleSpend`, `ValueConservedInSpends` | `Broken.cfg` (exit 12) + `.jsonl` trace |
| `RecoveryVault.tla` | `HotNeverSpendsBeforeDelay`, `MutualExclusionTerminal`, `RecoveryKeyImmutable`, `TerminalImpliesRecorded` | `Broken.cfg` (exit 12) + `.jsonl` trace |
| `LightningChannel.tla` | `FundsConserved`, `NoSplitBrain`, `HtlcOpsOnlyWhenActive`, `ClosingNegotiationHasNoPendingHtlcs` | `Broken.cfg` (exit 12) + `.jsonl` trace |
| `AtomicSwapHTLC.tla` | `MutualExclusionOutcome`, `HtlcSyncedWithSwap`, `ExpiredIsRefundable` | `Broken.cfg` (exit 12) + `.jsonl` trace |
| `WalletKeystoreUtxo.tla` | `NoAuthBypassReinit`, `UnlockedImpliesInit`, `NoDuplicateBalance`, `DisjointUtxoStates`, `SpentIsTerminal` | `Broken.cfg` (exit 12) + `.jsonl` trace |
| `KeyRotation.tla` | `OldKeyEntersGraceOnRotate`, `RevokedNeverVerifies`, `NoActiveInHistory`, `ActiveHasNoGraceWindow` | `Broken.cfg` (exit 12) + `.jsonl` trace |
| `OracleSlashing.tla` & `GreenOracleRegistry.tla` | `SlashedAtMostOnce`, `NeverSlashedBeforeGrace`, `OverturnedNeverSlashes`, `SlashHistoryMonotonic`, `EpochBoundAttestation` | `Broken.cfg` (exit 12) + `.jsonl` traces |
| `MinerLifecycle.tla` | `SingleActiveSession`, `NoStaleStopOnMining`, `StoppingEventuallyExits` (liveness) | 2 mutations (exit 12 & 13) + `.jsonl` trace |
| `NodeShutdownAndMEV.tla`, `NodeLifecyclePeerIdentity.tla`, `NodeStorageIntegrity.tla` | `ShutdownPhaseMonotonic`, `EarlyRevealPreservesCommitment`, `NoMetricsStopDeadlock`, `NoLockOrderInversion`, `NoLostDirtyOnSaveError`, `GenesisImmutable` | 3 mutations (exit 12) + 3 `.jsonl` traces |

### 8.2 Panic-Free Production Rust (`ADR-0009`) & Reproducible Builds
Both `supernova-core` and `supernova-node` strictly deny `clippy::unwrap_used`, `expect_used`, `panic`, `unreachable`, `todo`, and `unimplemented` outside tests — preventing remote crash-DoS vulnerabilities from malformed network frames or blocks. Release binaries follow [`docs/REPRODUCIBLE_BUILDS.md`](./REPRODUCIBLE_BUILDS.md) so any independent operator can verify SHA-256 equivalence against source.

### 8.3 Non-Custodial Model Context Protocol Server (`supernova-mcp`)
Supernova ships an official non-custodial MCP server (`mcp/`, `@supernova/mcp-server`) exposing **12 read-only, annotated, schema-validated tools**, **3 resources**, and **3 guided workflow prompts** over both local `stdio` and optional stateless `Streamable HTTP`. AI assistants can inspect live chain state, decode `v3` Recovery Vault timelocks, plan BTC → SNV swaps, audit `specs/registry.json`, and generate hardened `node.toml`/`miner.toml` configs with **zero access to private keys or signing RPCs**.

---

## 9. Quantitative Performance & Cross-Chain Benchmark Comparison

Derived directly from `MAX_BLOCK_WEIGHT = 16,000,000 WU` (`4:1` witness discount) and `150 s` block spacing (full derivation in [`docs/PERFORMANCE_AND_BENCHMARK_ANALYSIS.md`](./PERFORMANCE_AND_BENCHMARK_ANALYSIS.md)):

| Spend Tier (1-in-2-out Standard Tx) | Weight (`WU`) | Raw Wire Size | Prunable Witness % | Max Tx / Block | Sustained L1 TPS | 8-Core Full-Block Verify |
|---|---|---|---|---|---|---|
| **`v0` ML-DSA-65** (L3 hot) | 5,813 WU | 5,402 B | 97.5% | 2,752 | **18.35 TPS** | ~0.09 s |
| **`v1` ML-DSA-87** (L5 default) | 7,771 WU | 7,360 B | 98.1% | 2,058 | **13.72 TPS** | ~0.11 s |
| **`v2` SLH-DSA-256s** (Zero-lattice cold) | 30,408 WU | 29,997 B | 99.5% | 526 | **3.51 TPS** | ~0.22 s |
| **`v3` Recovery Vault** (Hot / Sweep) | 7,867 / 30,504 WU | 7.4 / 30.1 KB | 98.0% / 99.5% | 2,033 / 524 | **13.55 / 3.50 TPS** | ~0.11 / 0.22 s |
| **Batched Payout** (1 `v1` in → 50 outs) | 16,027 WU | 9,424 B | 76.6% | 998 tx (49,900 pays) | **~332.7 pays/s** | ~0.06 s |
| **Quantum Lightning L2** | Off-chain | Peer-to-peer | N/A | Unbounded | **10,000–100,000+ TPS** | **< 500 ms finality** |

### Cross-Chain Positioning Summary

| Metric | **Supernova (`SNV`)** | **Bitcoin (`BTC`)** | **Ethereum (`ETH`)** | **Solana (`SOL`)** | **Quantus (`QTC`)** | **Nockchain (`NOCK`)** |
|---|---|---|---|---|---|---|
| **Consensus & State** | Pure Rust PoW (SHA3-512) · UTXO | PoW (SHA-256) · UTXO | PoS · Account | PoS + PoH · Account | Substrate PoW (Poseidon2) · Account | ZK-PoW (Tip5 STARK) · eUTXO |
| **Sustained L1 TPS** | **13.7–18.4 TPS** (`v1`/`v0`) | ~4–7 TPS | ~15–30 TPS | ~800–1,500 non-vote | ~430 TPS (Plonky2 test) | Modest (~5–20 TPS) |
| **L1 Standard Finality** | **15 min** (6 conf) · **60 min** (24 conf) | ~60 min (6 conf) | ~12.8 min | ~12.8 s | Minutes (longer if reversible) | Probabilistic PoW |
| **Post-Quantum Signatures** | **FIPS 204 ML-DSA + FIPS 205 SLH-DSA** | None (ECDSA/Schnorr) | None (ECDSA/BLS) | None (Ed25519) | FIPS 204 ML-DSA (lattice only) | Cheetah EC (Shor vulnerable) |
| **Zero-Lattice Cold Vault** | **Yes (`v2`/`v3` SLH-DSA-256s)** | No | No | No | No | No (v1) |
| **P2P Transport** | **Noise XX (X25519) + PQ peer handshake** (ML-KEM-1024 traffic encryption planned for `v1.1`) | Classical BIP324 | Classical | Classical | ML-KEM P2P | Classical libp2p |
| **Upgrade Governance** | **Bitcoin-style forks (zero sudo)** | Bitcoin-style | Social PoS | Cluster upgrades | Substrate forkless Wasm | Bitcoin-style forks |
| **Home Full-Node Viable?** | **Yes (commodity 8-core PC, 8 GB RAM)** | Yes | Mid-range PC | No (256–512 GB RAM) | Mid-range / GPU | High-RAM / GPU |
| **Formal Verification** | **58/58 `everystate` TLA+ checks** | Partial | Partial | Audits | Audits | STARK math |

---

## 10. Open-Source Stewardship, Honest Risks & References

### Transparent Pre-Mainnet Disclosures
- **Pre-Mainnet Status:** Supernova is entering multi-node staging soak testing ahead of Mainnet Genesis. Real-world hashrate decentralization and market liquidity begin at genesis.
- **Independent Creator & Sole Maintainer:** At launch, Supernova is stewarded openly by its sole developer with zero foundation or VC reserve. All protocol rules are enforced strictly by node operators running reproducible, independently verifiable binaries.
- **External Cryptography & Consensus Audit:** While Supernova relies exclusively on finalized NIST standards (`fips203`/`fips204`/`fips205`), panic-free Rust, and 58/58 executable TLA+ proofs, independent external security audits remain a high-priority post-soak milestone.

### References
1. S. Nakamoto, *Bitcoin: A Peer-to-Peer Electronic Cash System*, 2008.
2. E. Lombrozo, J. Lau, P. Wuille, *BIP-141: Segregated Witness (Consensus Layer)*, 2015.
3. J. O'Beirne, *BIP-345: `OP_VAULT`*, 2023.
4. NIST, *FIPS 202: SHA-3 Standard (Permutation-Based Hash and Extendable-Output Functions)*, 2015.
5. NIST, *FIPS 203: Module-Lattice-Based Key-Encapsulation Mechanism Standard (ML-KEM)*, 2024.
6. NIST, *FIPS 204: Module-Lattice-Based Digital Signature Standard (ML-DSA)*, 2024.
7. NIST, *FIPS 205: Stateless Hash-Based Digital Signature Standard (SLH-DSA)*, 2024.
8. Cryptography Incident Review Group (CIRG), *Statement #1: Initial Assessment of Anthropic's Findings on Lattice Cryptography*, https://cirg.org/statements/1/, Nov 30, 2026.
9. Anthropic, *Formal Math — Lattice Cryptography Papers & Lean 4 Formalizations*, https://github.com/anthropics/formal-math/tree/main/lattices, Nov 2026.
