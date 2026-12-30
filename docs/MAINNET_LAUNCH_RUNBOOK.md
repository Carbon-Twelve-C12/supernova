# Supernova Mainnet Launch Runbook (`v1.0.0`)

This runbook captures the end-to-end operational sequence for launching **Supernova Mainnet** as a **fair, decentralized Proof-of-Work network** (0% premine, 0% VC/foundation/team allocation, 0% mandatory coinbase tax, `42,000,000 SNV` hard cap, `50 SNV` initial subsidy halving every `420,000` blocks, ADR-0012 per-block LWMA-1 difficulty, and `72`-hour pre-published binary activation window) across all three repositories:

1. `supernova` (Rust L1 node, miner, wallet, CLI)
2. `supernova-indexer` (PostgreSQL + Express network indexer)
3. `supernova-web` (Next.js website, docs, explorer, status, metrics)

---

## Phase 1: Pre-Launch Verification Gates

Confirm every gate passes before locking the mainnet genesis block:

- [ ] **Formal Verification:** `./scripts/verify-specs.sh --json` exits `0` (`58/58` checks across 15 TLA+ models, 27 broken mutations, 16 conformance traces).
- [ ] **End-to-End Verification Gate:** Fresh-node height-0 IBD sync, multi-address PQ consolidation, `v2`/`v3` vault flows, and `./deployments/exchange-kit/verify-exchange-integration.sh` all pass end-to-end.
- [ ] **CI Green:** `Test Suite`, `Cargo Clippy Analysis`, `Docker Image CI`, `Supply Chain Security`, and `Trivy Dockerfile Misconfig Scan` are green on `main`.
- [ ] **Fair-Launch Consensus Constants:**
  - `TREASURY_ALLOCATION_PERCENT == 0` in `supernova-core/src/governance/treasury.rs`
  - `TREASURY_PERCENTAGE == 0.0` in `node/src/mining/coinbase.rs`
  - Finalized pure-Rust NIST FIPS 203 (`fips203`), FIPS 204 (`fips204`), and FIPS 205 (`fips205`) validated via `quantum_validation` (zero legacy `pqcrypto-dilithium`/`kyber`/`sphincsplus` crates)
  - `COINBASE_MATURITY == 100` enforced on mainnet
- [ ] **Release Signing:** the maintainer who will tag `v1.0.0` has completed [Set up tag signing](RELEASE_PROCESS.md#set-up-tag-signing) (`git tag -s` works, and the public GPG or SSH signing key is on their GitHub account). `release.yml` and `docker-image.yml` refuse a version tag that GitHub does not show as "Verified", so an unsigned `v1.0.0` tag produces no binaries and no image.
- [ ] **Release Dry Run:** a signed release-candidate tag (`v1.0.0-RC<n>`) has gone through [the dry run](RELEASE_PROCESS.md#dry-run) with the same key and computer: "Verified" badge on GitHub, both workflows green, draft release complete, image accepted by `cosign verify`.
- [ ] **Multi-Node Staging Soak:** `./scripts/mainnet-soak-test.sh` passes cleanly across all 3 nodes (liveness, chain info, restart WAL/DB recovery).

---

## Phase 2: Fair-Launch Mainnet Genesis Ceremony (T-72 Hours Before Block 1 Activation)

Mainnet nodes intentionally fail closed (`create_mainnet_genesis_block()`) until the genesis constants are locked. Perform this step **72 hours before Block 1 opens** (`ADR-0012`) so signed binaries and the Bitcoin-anchored Block 0 hash are distributed in advance and no miner gets a build head start:

1. Run `./scripts/genesis-ceremony.sh --fetch-btc-anchor --activation-delay-hours 72 --headline "<PUBLIC_HEADLINE>"` (or pass explicit `--btc-height`, `--btc-hash`, and `--timestamp`).
2. Paste the printed constants into `node/src/blockchain/genesis.rs`:
   - `MAINNET_GENESIS_TIMESTAMP`
   - `MAINNET_MINING_ACTIVATION_TIMESTAMP` (`+72h`)
   - `MAINNET_GENESIS_DIFFICULTY_BITS` (`0x1d0fffff`)
   - `MAINNET_GENESIS_COINBASE_MESSAGE`
   - `MAINNET_GENESIS_NONCE`
   - `MAINNET_GENESIS_MERKLE_ROOT`
   - `MAINNET_GENESIS_HASH`
3. Verify full workspace test pass (including `test_mainnet_chain_ids_use_hardcoded_mainnet_genesis`, `validate_block_rejects_block1_before_mining_activation_timestamp`, and `validate_block_enforces_lwma_per_block_difficulty`), and commit. Then create the **signed** tag, with the key that passed the dry run:
   ```bash
   git tag -s v1.0.0 -m "Supernova v1.0.0"
   git tag -v v1.0.0          # must report a good signature
   git push origin v1.0.0
   ```
   Check that GitHub shows the tag as "Verified" and that `release.yml` and `docker-image.yml` pass. If the signature check fails, follow [the table of reasons](RELEASE_PROCESS.md#dry-run).
4. Publish the signed `v1.0.0` release checksums, `MAINNET_GENESIS_HASH`, and `MAINNET_MINING_ACTIVATION_TIMESTAMP` publicly **72 hours before** Block 1 mining opens.

---

## Phase 3: Mainnet Seed Nodes & Secrets Provisioning

1. Provision 2–3 geographically diverse Linux hosts (minimum 4 vCPU, 8 GB RAM, 200 GB NVMe SSD).
2. On each host, copy `config/mainnet.toml` to `mainnet.local.toml` (never commit secrets):
   - Generate a high-entropy API key (`openssl rand -hex 32`) and set `[api].api_keys = ["..."]`.
   - Keep `[api].bind_address = "127.0.0.1"`, `[api].enable_auth = true`, `[api].enable_docs = false`, `[node].enable_lightning = false`, `[testnet].enabled = false`.
   - Populate `[network].bootstrap_nodes` with the seed nodes' public `/dns4/seed1.supernovanetwork.xyz/tcp/8333/p2p/<PEER_ID>` multiaddrs (already pre-populated in `config/mainnet.toml`).
3. Open **only** TCP `8333` (P2P) publicly on the firewall; keep `8332` (RPC) and `9000`/`9090` (Prometheus) bound to `127.0.0.1` behind a TLS reverse proxy (Caddy/Nginx).
4. Start each seed node with the hardened compose stack:
   ```bash
   docker compose -f docker-compose.mainnet.yml up -d
   curl -fsS http://127.0.0.1:8332/health/live
   curl -fsS http://127.0.0.1:8332/health/ready
   ```

---

## Phase 4: Deploy `supernova-indexer` (Mainnet)

1. Copy `.env.example` to `.env` on the indexer host and set:
   - `SUPERNOVA_NETWORK=mainnet`
   - `POSTGRES_USER=supernova`
   - `POSTGRES_PASSWORD=<strong-password>`
   - `POSTGRES_DB=supernova_mainnet_indexer`
   - `PRIMARY_RPC_URL=http://host.docker.internal:8332` (uses `host-gateway` in `docker-compose.mainnet.yml` to reach the local host node)
   - `PRIMARY_RPC_BEARER_TOKEN=<node-api-key>`
   - `API_PORT=3002`
   - `ALLOWED_ORIGINS=https://supernovanetwork.xyz`
   - `PEER_DISCOVERY_ALLOWED_HOSTS=<trusted-seed-ips>` (keep empty if polling only explicit nodes)
2. Launch PostgreSQL + Mainnet Indexer:
   ```bash
   docker compose -f docker-compose.mainnet.yml up -d --build
   curl -fsS http://127.0.0.1:3002/live
   curl -fsS http://127.0.0.1:3002/ready
   ```
3. Confirm `/ready` returns `{"status":"healthy","network":"mainnet",...}` and `/api/stats` tracks height 0 → live blocks.

---

## Phase 5: Flip `supernova-web` to Mainnet

1. Configure production Netlify environment variables:
   - `NEXT_PUBLIC_NETWORK=mainnet`
   - `NEXT_PUBLIC_SITE_URL=https://supernovanetwork.xyz`
   - `NEXT_PUBLIC_MAINNET_INDEXER_URL=https://mainnet-indexer.supernovanetwork.xyz`
   - `MAINNET_INDEXER_API_URL=https://mainnet-indexer.supernovanetwork.xyz`
   - `MAINNET_API_URL=<TLS-or-private-mainnet-RPC-URL>`
   - `MAINNET_API_KEY=<read-only-RPC-key>`
   - **`SUPERNOVA_FAUCET_ENABLED=false`** (enforces `403` on `/api/faucet/send`, fail-closed)
2. Deploy and smoke-test:
   - `GET /` — renders cosmic hero + fair-launch 420k halving strip
   - `GET /docs/governance/stewardship` & `GET /docs/governance/tokenomics` & `GET /docs/foundation` (alias) — 200 OK
   - `GET /testnet` & `GET /testnet/explorer` — live mainnet blocks & no faucet UI
   - `POST /api/faucet/send` — returns `403 Faucet is disabled on this network.`

---

## Phase 6: Post-Launch Monitoring & Recovery

- Monitor Prometheus (`127.0.0.1:9000`) for block cadence drift, peer count `< 8`, mempool saturation, and reorg depth.
- Verify that a new `supernova_keys_*` directory (wallet and node identity) appears under `/home/supernova/backups` every hour, and copy it off the host. The blockchain is not part of these backups; see [Backup and Restore](operations/BACKUP_RESTORE.md).
- For emergency node restart: `docker compose -f docker-compose.mainnet.yml restart supernova-node` — the database recovers its own log on boot. If it reports damaged metadata, follow [Backup and Restore](operations/BACKUP_RESTORE.md).
