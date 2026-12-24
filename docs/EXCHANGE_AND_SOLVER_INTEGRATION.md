# Supernova (`SNV`) Exchange, Solver & Mining Pool Integration Guide

> **Audience:** Spot exchanges (e.g., **SafeTrade**), cross-chain intent solvers (**NEAR Intents**), market makers, custody providers, and Proof-of-Work mining pool operators integrating **Supernova Mainnet (`SNV`)**.

---

## 1. Network & Asset Specifications

| Parameter | Mainnet | Testnet |
|---|---|---|
| **Asset Name / Ticker** | Supernova / **`SNV`** | Testnet SNV / `tSNV` |
| **Chain ID** | `supernova-mainnet` | `supernova-testnet` |
| **Decimals / Base Unit** | **8 decimals** (`1 SNV = 100,000,000` base units) | 8 decimals |
| **Max Supply (Hard Cap)** | **42,000,000 SNV** (formally proved in `MonetarySupplyConservation.tla`) | — |
| **Emission Schedule** | **50 SNV** initial subsidy · halves every **420,000 blocks** (~2.0 yrs) | Same |
| **Fair-Launch Parameters** | **0% premine · 0% foundation/VC reserve · 0% mandatory protocol tax** | Same |
| **Consensus / Hash** | Nakamoto Proof-of-Work · **NIST FIPS 202 SHA3-512** · Pure Rust UTXO | Same |
| **Target Block Time** | **150 seconds** (2.5 minutes) | 150 seconds |
| **Difficulty Retarget** | Every **2,016 blocks** (integer `U512`, 4× clamp, strict 11-block MTP) | Same |
| **Max Block Weight** | **16,000,000 WU** (SegWit 4:1 witness discount, 16 MiB max wire size) | Same |
| **Address Format** | **Bech32m** starting with **`nova1`** (42–93 chars) | Bech32m **`tnova1`** |
| **Default P2P Port** | TCP `8333` (`libp2p 0.57`, Noise XX transport encryption, post-quantum peer authentication) | TCP `8333` |
| **Default JSON-RPC Port** | HTTP `8332` (loopback `127.0.0.1` + Bearer token required) | HTTP `8332` |
| **Block Explorer / Indexer** | `https://supernovanetwork.xyz/testnet/explorer` (`supernova-indexer`) | `/testnet/explorer` |
| **Source Repositories** | `github.com/Carbon-Twelve-C12/supernova` · `supernova-indexer` · `supernova-web` | Same |

---

## 2. Recommended Confirmation & Reorg Policy

| Flow Type | Recommended Confirmations | Approx. Wall-Clock Time | Notes |
|---|---|---|---|
| **Standard Spot Deposit** | **6 confirmations** | ~15 minutes | Equivalent confirmation count to Bitcoin; safe for retail/mid-size deposits |
| **Large / Institutional Deposit** | **24 confirmations** | ~60 minutes | Equivalent 1-hour PoW security depth to Bitcoin's 6-block standard |
| **Mining Pool Coinbase Payout** | **100 confirmations** | ~4.17 hours | Consensus-enforced coinbase maturity (`MonetarySupplyConservation.tla`) |
| **Reorg Detection** | Track `blockhash` at every indexed height | Continuous | There is no maximum depth: the chain with the most work wins (`MostWorkReorg.tla`). Re-check credited deposits whenever a hash changes |

---

## 3. Post-Quantum Custody Architecture (For Exchanges & Solvers)

Supernova uses versioned post-quantum output descriptors (`v0`–`v15`) with **zero elliptic-curve fallback** and native **zero-lattice cold storage** (aligned with **CIRG Statement #1**, Nov 2026):

| Wallet Tier | Recommended Descriptor | Cryptography | Why |
|---|---|---|---|
| **Automated Hot Wallet** | **`v1` (`ML-DSA-87`)** *(or `v0` `ML-DSA-65`)* | NIST FIPS 204 Level 5 ($k=8$) | Fast signing (~0.5 ms), compact enough for batched 50-output withdrawals (~332 pays/s) |
| **Warm Operational Reserve** | **`v3` Timelocked Recovery Vault** | `ML-DSA-87` hot (delayed) + **0-delay offline `SLH-DSA-256s`** recovery | The hot key cannot spend a deposit during the first `delay_blocks` after it confirmed. Older deposits have no such protection, so move them to a new vault before the delay ends |
| **Offline Cold Storage** | **`v2` (`SLH-DSA-SHAKE-256s`)** | NIST FIPS 205 Hash-Only (SHAKE-256) | **Zero lattice assumptions** — immune even to theoretical future structured-lattice breakthroughs |

### Address Validation Regex
```regex
# Mainnet only:
^nova1[a-z0-9]{36,88}$

# Testnet only:
^tnova1[a-z0-9]{36,88}$
```
Always validate Bech32m checksums via `supernova-wallet` or `supernova_core::types::witness_program` before broadcasting withdrawals.

---

## 4. Node JSON-RPC 2.0 Integration (Exchanges & Solvers)

All RPC requests use `POST http://127.0.0.1:8332/` with `Content-Type: application/json` and `Authorization: Bearer <API_KEY>` (generated via `supernova-node generate-api-key`).

### Core Exchange Methods
| Method | Params | Purpose |
|---|---|---|
| `getblockchaininfo` | `[]` | Height, best block hash, difficulty, sync progress |
| `getblockcount` | `[]` | Current chain tip height |
| `getblockhash` | `[height]` | Block hash at `height` (use for reorg detection) |
| `getblock` | `[hash, 2]` | Full block with decoded transactions (`txid`, `vin`, `vout`) |
| `getrawtransaction` | `[txid, true]` | Decoded transaction, confirmations, outputs, and witness info |
| `sendrawtransaction` | `[hex]` | Broadcast a signed raw transaction |
| `getnewaddress` | `[label?]` | Generate a new Bech32m receiving address |
| `getbalance` | `[]` | Confirmed wallet balance |
| `listunspent` | `[minconf?, maxconf?]` | List unspent UTXOs |
| `sendtoaddress` | `[address, amount]` | Send `SNV` from hot wallet |
| `getmempoolinfo` | `[]` | Mempool size, bytes, and min fee rate |

### Multi-Node Indexer REST API (`supernova-indexer`, default port `3001`)
- `GET /health` · `GET /ready` · `GET /live` — Kubernetes / uptime probes
- `GET /api/stats` · `GET /api/stats/supply` · `GET /api/stats/protocol` — Live supply & protocol metadata
- `GET /api/blocks/:height` · `GET /api/blocks/hash/:hash` · `GET /api/blocks/latest` — Block lookup
- `GET /api/transactions/:txid` — Full transaction with SegWit `wtxid`/`weight`/`vsize` & decoded `v0`–`v15` descriptors
- `GET /api/transactions/vaults` — Active unspent `v3` Timelocked Recovery Vaults with live unlock countdowns
- `GET /api/addresses/:address` · `GET /api/addresses/:address/utxos` — Address balance & UTXO set

---

## 5. NEAR Intents Solver Blueprint (`near.org/intents`)

Because Supernova uses finalized **NIST FIPS 204/205** post-quantum signatures rather than `secp256k1`/`ed25519` Chain Signatures, the fastest production route to enable 1-Click cross-chain swaps (BTC, ETH, SOL, USDC, ZEC → `SNV`) on **NEAR Intents** is **Solver-Fulfilled Direct Settlement**:

1. **Onboarding:** Register solver entity via `partners.near-intents.org` (KYB/KYC + `PARTNER_JWT`).
2. **Dual-Side Inventory:** Maintain quote liquidity on the NEAR Verifier contract (`USDC`/`wBTC`/`NEAR`) and a dedicated `supernova-node` hot wallet (`v1` `ML-DSA-87`, backed by `v3` Recovery Vault replenishment).
3. **Quote & Fill Loop:**
   - Subscribe to `wss://solver-relay-v2.chaindefuser.com/ws` using `Authorization: Bearer <PARTNER_JWT>`.
   - Price incoming `-> SNV` intent requests off live spot reference (`SafeTrade` `SNV/USDT` / internal book) + Supernova mempool fee (`getmempoolinfo`).
   - Upon signed intent settlement on NEAR Verifier, broadcast the corresponding `SNV` payout via `sendtoaddress` / `sendrawtransaction` to the user's `nova1...` address and confirm via `getrawtransaction`.
4. **Companion Native HTLC Roadmap (`v4` Soft Fork):** Native L1 trustless `BTC → SNV` SHA-256 HTLC swaps (`docs/BTC_TO_NOVA_ATOMIC_SWAP.md`) require activating an L1 HTLC witness version (`v4`) post-`v1.0`; Solver-Fulfilled Direct Settlement via NEAR Intents is the live `v1.0` cross-chain settlement path.

---

## 6. Mining Pool Operator Blueprint (BIP-22 `getblocktemplate`)

Supernova supports standard Bitcoin-style `getblocktemplate` + `submitblock` with caller-supplied payout addresses (preventing local wallet key-spam during high-frequency polling):

### 1. Request a Block Template to Your Pool Address
```bash
curl -s http://127.0.0.1:8332/ \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $SUPERNOVA_RPC_TOKEN" \
  -d '{
    "jsonrpc": "2.0",
    "id": 1,
    "method": "getblocktemplate",
    "params": [{"address": "nova1YOUR_POOL_PAYOUT_ADDRESS"}]
  }'
```
*(You can also set `SUPERNOVA_COINBASE_ADDRESS=nova1...` in the node environment as the default template payout address.)*

### 2. Template Response Fields
- `version`, `previousblockhash`, `merkleroot`, `bits`, `height`, `curtime`, `mintime`
- `coinbasevalue` (100% of block subsidy + `totalfees`; **0% mandatory protocol tax**)
- `totalfees` (sum of real mempool fees for fee-rate-ranked transactions packed up to `16,000,000 WU`)
- `coinbasetxn.data` (hex-encoded `bincode` coinbase transaction)
- `transactions[]` (`data`, `txid`, `hash`=`wtxid`, `fee`, `weight`)
- `default_witness_commitment` (SegWit witness Merkle root)
- `weightlimit`: `16000000` · `sizelimit`: `16777216` · `rules`: `["segwit", "pq-descriptors-v0-v3"]`

### 3. Submit a Solved Block
```bash
curl -s http://127.0.0.1:8332/ \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $SUPERNOVA_RPC_TOKEN" \
  -d '{
    "jsonrpc": "2.0",
    "id": 2,
    "method": "submitblock",
    "params": ["<HEX_ENCODED_BINCODE_BLOCK>"]
  }'
```
Returns `{"jsonrpc":"2.0","id":2,"result":null}` upon acceptance and immediate P2P Gossipsub broadcast (`max_transmit_size = 16 MiB`, API body limit `36 MiB`).

---

## 7. Verification & Reproducible Builds Checklist for Listing Reviewers

Any exchange, solver, or pool reviewer can independently verify Supernova before deploying:
```bash
# 1. Verify 58/58 executable everystate TLA+ checks (15 models + 27 mutations + 16 traces)
./scripts/verify-specs.sh

# 2. Verify cross-language wire conformance vectors (specs/conformance_vectors.json)
cargo test --release -p supernova-core --lib conformance_vectors && (cd mcp && npm test)

# 3. Verify reproducible release binary hashes
# See docs/REPRODUCIBLE_BUILDS.md

# 4. Verify zero legacy archived pqcrypto crates (finalized NIST FIPS 203/204/205 only)
grep -E "pqcrypto-(dilithium|sphincsplus|kyber)" Cargo.lock || echo "Verified: 0 legacy crates"
```
