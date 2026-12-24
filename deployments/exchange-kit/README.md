# Supernova (`SNV`) Exchange & Custody Integration Kit

Turnkey Docker Compose stack, node configuration, and automated verification script for centralized exchanges (SafeTrade, etc.), institutional custodians, and liquidity solvers integrating **Supernova (`SNV`)**.

---

## Asset & Chain Specification

| Field | Value |
|---|---|
| **Asset Name** | Supernova |
| **Ticker** | `SNV` (`tSNV` on testnet) |
| **Decimals / Base Unit** | `8` (`1 SNV = 100,000,000` atomic units) |
| **Consensus** | SHA3-512 Proof-of-Work (`150s` target block time, 512-bit integer retarget every `2,016` blocks) |
| **Hard Supply Cap** | `42,000,000 SNV` (`50 SNV` initial subsidy, halving every `420,000` blocks) |
| **Fair Launch Proof** | **0% premine, 0% VC/team allocation, 0% foundation reserve, 0% protocol coinbase tax** |
| **Address Encoding** | **Bech32m** versioned post-quantum witness programs: `nova1...` (mainnet), `tnova1...` (testnet), `rnova1...` (regtest) |
| **Default Deposit Tier** | `v1` NIST FIPS 204 **ML-DSA-87** (CNSA 2.0 Level 5) |
| **Cold Storage Tier** | `v2` NIST FIPS 205 **SLH-DSA-SHAKE-256s** (hash-only Level 5, zero lattice assumptions) |
| **Hot-Wallet Vault Tier** | `v3` **Timelocked Recovery Vault** (delayed ML-DSA-87 hot key + 0-delay SLH-DSA emergency recovery sweep with atomic mempool RBF displacement) |
| **Coinbase Maturity** | `100` blocks |
| **Recommended Deposit Confirmations** | `6` blocks (~15 min) standard · `12` blocks (~30 min) high-value |
| **Multi-Address UTXO Consolidation** | Supported natively in L1 consensus via `SNIG`-tagged per-input PQ witnesses |
| **RPC Protocol** | Bitcoin-style JSON-RPC 2.0 (`POST /`) + REST (`/api/v1/*`) with constant-time `Authorization: Bearer <API_KEY>` |

---

## Quick Start — Mainnet (Genesis: Jan 3, 2027 · 18:15 UTC)

1. **Generate strong secrets and copy the mainnet config (`seed1`–`3` pre-wired):**
   ```bash
   cd deployments/exchange-kit
   cp node.mainnet.toml node.local.toml

   # Generate a 32-byte hex Bearer API key and patch node.local.toml
   API_KEY="sn_exch_$(openssl rand -hex 24)"
   sed -i.bak "s/REPLACE_WITH_STRONG_RANDOM_API_KEY/${API_KEY}/" node.local.toml && rm -f node.local.toml.bak

   # Create .env for Docker Compose
   cat > .env <<EOF
   SUPERNOVA_API_KEY=${API_KEY}
   SUPERNOVA_WALLET_PASSPHRASE=exch_$(openssl rand -hex 24)
   EOF
   chmod 600 .env node.local.toml
   ```

2. **Build & boot the hardened production container:**
   ```bash
   docker compose up -d --build
   docker compose logs -f
   ```

## Quick Start — Public Testnet Sync (Live Today in `<15s`)

For pre-launch testing against the live 3-node EU testnet, copy `node.testnet.toml` instead of `node.mainnet.toml`:
```bash
cd deployments/exchange-kit
cp node.testnet.toml node.local.toml
# Patch REPLACE_WITH_STRONG_RANDOM_API_KEY and create .env as above, then:
docker compose up -d --build
chmod +x verify-exchange-integration.sh
source .env
./verify-exchange-integration.sh http://127.0.0.1:8332
```

---

## Key JSON-RPC Methods for Custody Backends

All requests use `POST http://127.0.0.1:8332/` with `Authorization: Bearer <API_KEY>`:

| Workflow | JSON-RPC Method | Notes |
|---|---|---|
| **Sync & Tip Monitoring** | `getblockchaininfo`, `getblockcount`, `getblockhash`, `getblock [hash, 2]` | Verbosity `2` decodes all inputs, outputs, and network-accurate Bech32m addresses |
| **Deposit Detection** | `getblock [hash, 2]`, `getrawtransaction [txid, true]` | Track `confirmations >= 6` (or `>= 12` for large deposits) and handle reorgs cleanly by comparing block hash at height `H` |
| **User Deposit Addresses** | `getnewaddress [label]` | Derives deterministic BIP39 PQ HD `v1` ML-DSA-87 address |
| **Withdrawals & Sweeps** | `sendtoaddress [address, amount_snv]` | Automatically selects UTXOs across multiple deposit addresses (`SNIG` per-input PQ witnesses) and logs to crash-safe `ReservationJournal` before broadcast |
| **Zero-Lattice Cold Vault** | `createcoldvault [label]` | Creates a `v2` SLH-DSA-SHAKE-256s cold storage address |
| **Timelocked Hot Vault** | `createrecoveryvault [delay_blocks, label]` | Creates a `v3` Recovery Vault (e.g. `576` blocks ≈ 24h) with 0-delay SLH-DSA emergency sweep |
| **Address Validation** | `decodeoutputdescriptor [bech32m_or_hex]` | Validates Bech32m checksum, HRP (`nova` / `tnova`), witness version (`v0`–`v3`), and rejects malformed/reserved soft-fork scripts |
| **Disaster Recovery** | `rescanwallet` | Rebuilds the wallet's coins from the node's UTXO set. Spent history is not scanned |

---

## Live Public Testnet Endpoints

- **Public Testnet Explorer:** https://supernovanetwork.xyz/testnet/explorer
- **Public Indexer REST API:** https://indexer.supernovanetwork.xyz
- **Testnet Status & Faucet:** https://supernovanetwork.xyz/testnet
- **Engineering Support (Discord):** https://discord.gg/4pyVBSGuk
