# Supernova Mainnet Fair-Launch Genesis Ceremony & Pre-Launch Runbook

This runbook defines the exact, transparent, zero-premine **Mainnet Genesis Ceremony** so independent miners, exchanges, and auditors can verify cryptographically that Block 0 was not pre-mined ahead of the announced public launch.

---

## 1. Pre-Genesis Countdown (T-14 to T-1 Days)

1. **Public Launch Announcement (T-14 Days):**
   - Publish exact launch date & UTC time across GitHub, `supernovanetwork.xyz`, X, and Bitcointalk `[ANN]`.
   - Announce the exact **Bitcoin anchor rule**: Block 0 will embed the latest finalized Bitcoin mainnet block hash published immediately before `T-0`, making secret pre-mining mathematically impossible.
2. **Multi-Node Public Testnet Soak (T-14 to T-2 Days):**
   - Operate your **Intel NUC** (see `INTEL_NUC_SUPERNOVA_NODE_GUIDE.md`) + at least **2 geographically distinct VPS seed nodes** (e.g., US-East + EU-Central) running `supernova-node`, `supernova-indexer`, and `supernova-web`.
   - Verify 72+ hours of continuous block production, `getblocktemplate` + `submitblock` pool mining, `v3` Timelocked Recovery Vault spends & 0-delay `SLH-DSA` recovery sweeps, `HybridPqSession` (`X25519 + ML-KEM-1024`) handshakes between P2P peers (the traffic itself is encrypted with Noise XX in `v1.0`), and live `supernova-mcp` queries.
3. **Pool & Community Outreach (T-10 to T-3 Days):**
   - Share [`docs/EXCHANGE_AND_SOLVER_INTEGRATION.md`](./EXCHANGE_AND_SOLVER_INTEGRATION.md) with independent PoW pool operators so 2–3 pools are ready to point workers at Block 1.
   - Publish [`docs/REPRODUCIBLE_BUILDS.md`](./REPRODUCIBLE_BUILDS.md) + pre-launch `v1.0.0-rc` checksums so miners can benchmark CPU rigs on testnet ahead of launch.

---

## 2. Mainnet Seed Nodes Configuration (`config/mainnet.toml`)

Before tagging `v1.0.0`, populate `[network].bootstrap_nodes` in [`config/mainnet.toml`](../config/mainnet.toml) with your verified seed multiaddrs:

```toml
[network]
listen_addr = "/ip4/0.0.0.0/tcp/8333"
bootstrap_nodes = [
  "/dns4/seed1.supernovanetwork.xyz/tcp/8333/p2p/12D3KooWQ19rctiE4wuh2Wud6XZ8iGnkHtUVB8WP9vGGDMhLFoSb",
  "/dns4/seed2.supernovanetwork.xyz/tcp/8333/p2p/12D3KooWS58oLeYumgbLKpwe8WL7NCiovMHYaH5piJAWDeCJnT3o",
  "/dns4/seed3.supernovanetwork.xyz/tcp/8333/p2p/12D3KooWBx5Q4j3abFdGcyJCKMoYxCEatipmJYoKwZCfCMmMrdaz",
]
```

Verify key mainnet limits already hardened in `config/mainnet.toml`:
- `max_transmit_size = 16777216` (16 MiB Gossipsub for full `16M WU` SegWit PQ blocks)
- `max_json_payload_size = 36` (36 MiB HTTP JSON cap for full hex `submitblock`)
- `enable_quantum_security = true` · `enable_auth = true` · `bind_address = "127.0.0.1"`

---

## 3. Executing the Genesis Ceremony (Launch Day, `T-0`)

1. **Run the Automated Bitcoin-Anchored Genesis Script:**
   ```bash
   chmod +x scripts/genesis-ceremony.sh
   ./scripts/genesis-ceremony.sh --fetch-btc-anchor --headline "<SAME_DAY_PUBLIC_HEADLINE>"
   # (Add --docker if building inside supernova-dev:rust1.90 on macOS)
   ```
2. **Lock Constants in [`node/src/blockchain/genesis.rs`](../node/src/blockchain/genesis.rs):**
   - Paste the exact printed `MAINNET_GENESIS_TIMESTAMP`, `MAINNET_GENESIS_DIFFICULTY_BITS`, `MAINNET_GENESIS_COINBASE_MESSAGE`, `MAINNET_GENESIS_NONCE`, `MAINNET_GENESIS_MERKLE_ROOT`, and `MAINNET_GENESIS_HASH`.
   - Confirm `MAINNET_GENESIS_REWARD` pays to an empty output script (`vec![]`, unspendable Bitcoin-style genesis coinbase = **0% premine**).
3. **Final Verification Gate:**
   ```bash
   ./scripts/verify-specs.sh
   cargo test --workspace
   cargo clippy -p supernova-core -p supernova-node --lib --bins -- \
     -D clippy::unwrap_used -D clippy::expect_used -D clippy::panic \
     -D clippy::unreachable -D clippy::todo -D clippy::unimplemented
   ```
4. **Cut Reproducible Release & Launch:**
   - Tag `v1.0.0`, build deterministic release binaries (`supernova-node`, `supernova-miner`, `supernova-wallet`), publish `SHA256SUMS.txt` on GitHub Releases.
   - Start seed nodes (without private mining ahead of announcement), publish the genesis hash & release link simultaneously across all public channels, and let the global network mine Block 1 on equal footing.

---

## 4. Post-Launch Distribution Sequence (Days 1–90)

1. **Day 1:** Submit live mainnet to **MiningPoolStats**; activate native **1-Click BTC → SNV HTLC Atomic Swap Router**; publish `@supernova/mcp-server` to MCP directories.
2. **Weeks 2–6 (Once Hashrate & Pools Stabilize):** Submit spot listing application (`SNV/USDT`, `SNV/BTC`) to **SafeTrade** (`support.safetrade.com`) attaching [`docs/EXCHANGE_AND_SOLVER_INTEGRATION.md`](./EXCHANGE_AND_SOLVER_INTEGRATION.md) + live explorer/pool proof; follow immediately with **CoinGecko**, **CoinMarketCap**, and **CoinPaprika** indexing.
3. **Weeks 4–12:** Apply to **NEAR Intents** (`partners.near-intents.org`) for Solver-Fulfilled 1-Click cross-chain swaps (BTC/ETH/SOL/USDC → SNV) and evaluate wrapped/bridged EVM liquidity (e.g., Base) once organic spot liquidity matures.
