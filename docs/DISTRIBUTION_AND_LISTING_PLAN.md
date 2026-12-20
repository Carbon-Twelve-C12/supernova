# Supernova (`NVA`) Distribution & Listing Execution Plan: SafeTrade & NEAR Intents

> **Benchmark Model:** Post-quantum Proof-of-Work Layer-1s such as **Quantus (`QTC` / `QUAN`)** bootstrapped real global liquidity by pairing **(1) a PoW-friendly centralized spot venue (SafeTrade)** for open price discovery with **(2) NEAR Intents / Omni Bridge (`1Click Swap API`)** for frictionless cross-chain swaps from BTC, ETH, SOL, and USDC—backed by independent mining pools tracked on MiningPoolStats.
>
> This document lays out the exact technical, operational, and commercial sequence required to list and integrate **Supernova (`NVA`)** across **Mining Pools → SafeTrade → NEAR Intents → Market Aggregators**.

---

## Phase 0: Mandatory Technical Prerequisites (Before Submitting Any Listing Application)

Exchange engineers and NEAR Intents reviewers will run your node binary in a sandbox and reject any chain that fails sync, deposit/withdrawal automation, or reorg safety. **Prerequisites 1–3 below are now CLOSED & LIVE-VERIFIED in `v1.0.0-RC7` and packaged as a turnkey Docker stack in [`deployments/exchange-kit/`](../deployments/exchange-kit/):**

1. **[DONE — Live-Verified `0 → 4,752` in `<10s`] Zero-to-Tip IBD Sync:** A fresh `supernova-node` joining at height 0 cleanly syncs all historical blocks over libp2p TCP with `O(1)` persisted chain-work and resilient peer-rotating retries.
2. **[DONE — Verified] Multi-Input PQ Wallet Consolidation:** `Transaction` (`SNIG`-tagged per-input PQ witnesses) + `TransactionBuilder` + `WalletManager` support spending UTXOs across multiple distinct `nova1...` / `tnova1...` addresses, deterministic BIP39 PQ HD backup/restore, `v2`/`v3` vault RPC/CLI commands, and crash-safe `ReservationJournal` persistence.
3. **[DONE — Verified] Hardened Node RPC & CLI Parity:**
   - `getblockchaininfo`, `getblockcount`, `getblockhash`, `getblock [hash, 2]`, `getrawtransaction [txid, true]`, `getnewaddress`, `createcoldvault`, `createrecoveryvault`, `decodeoutputdescriptor`, `getbalance`, `listunspent`, `rescanwallet`, `sendtoaddress`, `sendrawtransaction`, `getmempoolinfo` all work deterministically under `Authorization: Bearer <API_KEY>` (automated via [`deployments/exchange-kit/verify-exchange-integration.sh`](../deployments/exchange-kit/verify-exchange-integration.sh)).
   - `supernova-cli --api-key ...` authenticates cleanly; standalone `wallet` binary is 100% PQ BIP39 HD.
   - `format_transaction`, `createcoldvault`, and `createrecoveryvault` emit network-accurate Bech32m HRPs (`nova1` / `tnova1` / `rnova1`).
   - Lightning (`enable_lightning = false`) and faucet routes (`#[cfg(feature = "testnet")]`) are hard-disabled / compile-stripped in `Production`.
4. **[In Progress — Jan 3 Genesis] 3-Node Mainnet Seed Cluster + Live Public Explorer + Reproducible `v1.0.0` Binaries:**
   - Tagged `v1.0.0` GitHub Release with reproducible `SHA256SUMS` + `release-manifest.json` (`./scripts/build-reproducible-release.sh`).
   - Live mainnet explorer at `https://supernovanetwork.xyz/explorer` backed by `https://indexer.supernovanetwork.xyz`.
5. **Mining Pool Distribution (Day 1–14):**
   - Ship a runnable Stratum pool server binary (or BIP-22 `getblocktemplate` pool reference guide) and onboard **2–3 independent PoW pools** (e.g., Kryptex, Mining-Dutch, rplant, or community pools) + list on **MiningPoolStats** so organic miner supply and decentralized hashrate exist prior to CEX listing.

---

## Channel 1: SafeTrade Spot Listing (`safe.trade` / `safetrade.com/crypto/...`)

**Target Markets:** `NVA/USDT` (primary) and `NVA/BTC` (secondary)  
**Target Window:** Weeks 2–4 post-mainnet genesis (once chain stability, explorer, and 2+ mining pools are live)

### 1.1 Why SafeTrade First
- SafeTrade specializes in independent, custom-architecture Layer-1 Proof-of-Work and post-quantum chains (e.g., Quantus `QTC`/`QUAN`, Verus, Grin) and is comfortable integrating non-Bitcoin-Core Rust daemons rather than requiring ERC-20/SPL tokens.
- A live `NVA/USDT` order book on SafeTrade provides the **verifiable spot reference price** needed for **CoinGecko**, **CoinMarketCap**, and **NEAR Intents Solver quoting**.

### 1.2 SafeTrade Technical Integration Package (Ready in [`deployments/exchange-kit/`](../deployments/exchange-kit/))
Everything SafeTrade's wallet engineers need to integrate `supernova-node` in <1 week is packaged in [`deployments/exchange-kit/`](../deployments/exchange-kit/):
1. **Turnkey Docker Kit:** [`deployments/exchange-kit/Dockerfile`](../deployments/exchange-kit/Dockerfile) (production default features only + build-time `quantum_validation`), [`docker-compose.yml`](../deployments/exchange-kit/docker-compose.yml) (loopback-only RPC `127.0.0.1:8332`), [`node.testnet.toml`](../deployments/exchange-kit/node.testnet.toml) (pre-wired to live EU testnet seeds), and [`node.mainnet.toml`](../deployments/exchange-kit/node.mainnet.toml).
2. **Automated 9-Step RPC/CLI Verifier:** [`deployments/exchange-kit/verify-exchange-integration.sh`](../deployments/exchange-kit/verify-exchange-integration.sh) validates auth enforcement, block indexing (verbosity 1 & 2), `v1` deposit addresses, `v2` SLH-DSA cold vaults, `v3` timelocked recovery vaults, `decodeoutputdescriptor`, `rescanwallet`, and `supernova-cli --api-key`.
3. **Runbook & Custody Spec:** [`deployments/exchange-kit/README.md`](../deployments/exchange-kit/README.md) & [`docs/EXCHANGE_AND_SOLVER_INTEGRATION.md`](./EXCHANGE_AND_SOLVER_INTEGRATION.md) — confirms `NVA`, 8 decimals (`1 NVA = 100,000,000`), `42,000,000 NVA` hard cap, 100-block coinbase maturity, 6–12 conf deposit policy, and full JSON-RPC examples.
4. **Custody Tier Recommendation:** `v1` (`ML-DSA-87`) for automated hot wallet, `v3` Recovery Vault for warm reserve, `v2` (`SLH-DSA-SHAKE-256s` hash-only) for cold storage.
5. **Reproducible Builds & Formal Proofs:** Link to `v1.0.0` `SHA256SUMS` + `./scripts/verify-specs.sh` (`43/43` TLA+ proofs) + `quantum_validation`.

### 1.3 SafeTrade Outreach, Commercial Terms & Execution Steps
1. **Direct Outreach:** Open a listing ticket via SafeTrade's official support desk / listing contact (or verified Telegram/Discord admin channel on `safe.trade`). Note: SafeTrade does not publish a fixed public fee table; integration fees for custom L1 Rust daemons are negotiated directly case-by-case.
2. **Submit Asset Dossier:**
   - Ticker: **`NVA`** · Name: **Supernova** · Website: `https://supernovanetwork.xyz`
   - Explorer: `https://supernovanetwork.xyz/explorer` · GitHub: `https://github.com/Carbon-Twelve-C12/supernova`
   - Fair-launch disclosure: **0% premine, 0% VC/foundation reserve, 0% coinbase tax** (important for compliance & fair-launch PoW positioning).
   - Active mining pools / MiningPoolStats link + live Discord community link (`https://discord.gg/4pyVBSGuk`).
3. **Engineering Integration & QA (1–2 Weeks):**
   - Support SafeTrade engineers directly in a private Telegram/Slack integration group during daemon sync, deposit sweep, and withdrawal QA.
   - Verify deposit detection, address validation (`nova1...` Bech32m checksum), fee estimation, and reorg rollback on both testnet and mainnet.
4. **Initial Liquidity & Market Making:**
   - Because Supernova is **0% premine**, initial `NVA` sell-side inventory must come organically from early miners / community market makers (or mined/purchased `NVA` paired with `USDT` on the order book). Coordinate with early mining pools and community liquidity providers ahead of trading open so `NVA/USDT` opens with a healthy two-sided book rather than empty spreads.
5. **Immediate Post-Listing Aggregator Submissions (Within 48 Hours of Trading Open):**
   - Submit **CoinGecko**, **CoinMarketCap**, **CoinPaprika**, and **LiveCoinWatch** listing forms citing the live SafeTrade `NVA/USDT` API pair, `https://indexer.supernovanetwork.xyz/api/stats/supply` circulating-supply endpoint, and `https://supernovanetwork.xyz/explorer`.

---

## Channel 2: NEAR Intents Integration (`near.org/intents` / Defuse / 1Click API)

**Target Capability:** 1-Click non-custodial cross-chain swaps (`BTC`, `ETH`, `SOL`, `USDC`, `NEAR`, `ZEC`, `Base` ↔ **`NVA`**)  
**Target Window:** Weeks 4–10 post-mainnet genesis (immediately once SafeTrade provides a reliable `NVA/USDT` reference price)

### 2.1 Critical Architectural Reality for a Post-Quantum PoW L1
NEAR Intents (built on the Defuse Verifier contract, `solver-relay-v2.chaindefuser.com`, and `1click.chaindefuser.com`) uses two distinct layers—and Supernova's **pure post-quantum cryptography (NIST FIPS 204 ML-DSA / FIPS 205 SLH-DSA, zero ECDSA/EdDSA)** directly determines which integration path ships fastest:

| Path | How Settlement Works | PQ Compatibility | Time to Live |
|---|---|---|---|
| **Path A: Solver-Fulfilled Direct Settlement** *(Recommended First)* | A dedicated `supernova-near-intents-solver` daemon holds `USDC`/`wBTC`/`NEAR` on NEAR Verifier and native `NVA` on a `supernova-node` hot wallet (`v1` `ML-DSA-87`, backed by `v3` Recovery Vault). When a user requests `BTC/USDC/SOL → NVA`, the solver quotes via WebSocket, settles the input leg on NEAR Verifier, and pays native `NVA` directly to the user's `nova1...` address. | **100% Native Post-Quantum L1** — zero ECDSA/EdDSA needed on Supernova! | **2–4 weeks** after partner onboarding |
| **Path B: Full 1Click / Omni Bridge Asset Onboarding** *(How Quantus scaled to Solana/Raydium & EVM)* | Registers `NVA` in the NEAR Intents universal asset registry (`defuse_asset_identifier`, e.g., `nep141:<nva-bridge>.omft.near`) via **NEAR Omni Bridge** (or a PQ-capable bridge relayer/custodian) so *every* existing NEAR Intents solver and `1Click` wallet frontend can route `NVA` automatically across Solana, Ethereum, Base, and NEAR. | **Requires careful PQ bridge design:** NEAR Chain Signatures MPC currently signs `secp256k1`/`ed25519` (not yet threshold `ML-DSA`). Until NEAR MPC adds threshold ML-DSA, locking/unlocking native `NVA` on Supernova L1 requires either a PQ-audited threshold/multisig relayer (`m`-of-`n` `ML-DSA-87` / `SLH-DSA` custody) or native solver settlement (Path A). | **6–12 weeks** (requires Defuse/NEAR core team review + security audit) |

### 2.2 Step-by-Step NEAR Intents Execution Plan

#### Step 1: Build the Reference `supernova-near-intents-solver` Daemon (Before Applying)
Build a lean TypeScript/Node (or Rust) solver service (`solvers/near-intents/`) so you apply with working infrastructure instead of slides:
1. **WebSocket Relay Client:** Connects to `wss://solver-relay-v2.chaindefuser.com/ws` using `Authorization: Bearer <PARTNER_JWT>` and subscribes to `"quote"` events matching `NVA` asset identifiers.
2. **Inventory Poller (15s cron):** Tracks live NEAR Verifier contract balances (`USDC`, `wBTC`, `NEAR`) alongside live `supernova-node` confirmed `NVA` UTXOs (`listunspent` / `getbalance`) so the quoter never over-commits inventory.
3. **Sub-2s Quoter Engine:**
   - Fetches live `NVA/USDT` spot mid-price + depth from SafeTrade API (plus circuit-breaker staleness check).
   - Queries `supernova-node` `getmempoolinfo` for live `NVA` network fee.
   - Applies configurable `MARGIN_PERCENT` spread + slippage guard and returns a signed quote within NEAR Intents' strict millisecond-to-few-second evaluation window.
4. **Atomic Settlement & Payout Executor:**
   - Upon winning settlement on the NEAR Verifier contract, validates destination `nova1...` Bech32m checksum, broadcasts native `NVA` payout via `sendtoaddress` / `sendrawtransaction` (protected by `ReservationJournal`), and tracks confirmations via `getrawtransaction`.
   - Rebalances inventory periodically against SafeTrade (`NVA/USDT`) to remain market-neutral.
5. **Testnet Dry-Run Mode:** Runs against Supernova EU Testnet (`tNVA`) + NEAR Testnet so NEAR Intents reviewers can verify live end-to-end quote → settlement → `tnova1...` payout during onboarding.

#### Step 2: NEAR Intents Partner & Asset Onboarding
1. **Solver Entity Registration:** Apply at **[partners.near-intents.org](https://partners.near-intents.org)** (complete KYB/KYC, configure `NEAR_ACCOUNT_ID` + mainnet settlement wallet, obtain `PARTNER_JWT`).
2. **Asset Onboarding Request (NEAR Intents / Defuse Developer Portal & Partner Telegram):**
   - Submit the Supernova (`NVA`) asset onboarding dossier:
     - Live mainnet proof: explorer (`https://supernovanetwork.xyz/explorer`), indexer API (`https://indexer.supernovanetwork.xyz/api/stats`), SafeTrade `NVA/USDT` live market & volume, CoinGecko listing.
     - Security & formal verification packet: `43/43` `everystate` TLA+ proofs, `quantum_validation` NIST FIPS 203/204/205 report, reproducible `v1.0.0` checksums.
     - Technical spec for `NVA` (`defuse_asset_identifier` proposal, address validation rules, 6/24-conf finality, and our working `supernova-near-intents-solver` demo).
     - Initial solver liquidity commitment (e.g., `$10k–$50k` dual-sided `USDC`/`NVA` inventory) proving real fillable depth on Day 1.
3. **1Click Swap Frontend Integration (`supernova-web`):**
   - Once `NVA` appears in `https://1click.chaindefuser.com/v0/tokens`, embed a clean non-custodial **"Swap BTC / ETH / SOL / USDC → NVA"** widget on `supernovanetwork.xyz` powered by `@defuse-protocol/intents-sdk` (using the official 1Click API — zero custodial backend required!).

#### Step 3: Companion Native Trustless Path (Post-`v1.0` Soft Fork `v4`)
In parallel with NEAR Intents, activate a dedicated consensus witness version (`v4`) for native **SHA-256 HTLC scripts** on Supernova L1 so our already-verified `supernova-core/src/atomic_swap/liquidity_router.rs` (`specs/AtomicSwapHTLC.tla`) can also settle **100% trustless, zero-custodian `BTC → NVA` atomic swaps** directly into `v2` `SLH-DSA-256s` Cold Vaults—giving users both NEAR Intents multi-chain convenience *and* zero-trust Bitcoin-native L1 swaps.

---

## Summary Timeline

| Milestone | Target Timing | Exit Criteria |
|---|---|---|
| **M0: P0 Audit Remediation & Soak** | Pre-Genesis | Fresh node IBD-syncs 1,000+ blocks; multi-address PQ wallet consolidation + BIP39 restore works; `v3` vault + Lightning + REST + reorg blockers closed |
| **M1: Fair-Launch Mainnet Genesis (`v1.0.0`)** | Launch Day | Bitcoin-anchored Block 0 locked, 3 mainnet seeds live, reproducible `v1.0.0` Cosign release live, explorer flipped to mainnet |
| **M2: Mining Pools & MiningPoolStats** | Days 1–14 | 2–3 independent pools mining `NVA`, listed on MiningPoolStats, stable network hashrate |
| **M3: SafeTrade Spot Listing (`NVA/USDT`, `NVA/BTC`)** | Weeks 2–4 | Daemon integrated & QA'd, trading live, CoinGecko + CoinMarketCap + CoinPaprika applications submitted |
| **M4: NEAR Intents Solver + 1Click Onboarding** | Weeks 4–10 | `supernova-near-intents-solver` live with dual-sided `USDC`/`NVA` depth, `NVA` listed in `1click.chaindefuser.com/v0/tokens`, 1-Click swap widget live on `supernovanetwork.xyz` |
