# Supernova Testnet v2 — Community Miner & Soak Guide (`v1.0.0-RC13`)

Welcome to the **Supernova Public Testnet v2** soak ahead of the **100% Fair-Launch Mainnet** (Q1 2027, 0% premine, 0% VC/team allocation, 72-hour pre-published binary window).

Testnet v2 runs the full `v1.0` mainnet consensus rule set:
- **SHA3-512 Proof-of-Work** with per-block 512-bit integer **LWMA-1** (`N = 60`, `150s` target spacing)
- **0 tSNV unspendable genesis** + **50 tSNV** from Block 1 (`420,000`-block halvings, `42M` cap)
- **NIST FIPS 204/205** post-quantum descriptors (`v0` ML-DSA-65, `v1` ML-DSA-87, `v2` SLH-DSA-256s Cold Vault, `v3` Timelocked Recovery Vault)
- **Consensus `v4` SHA-256 HTLC** trustless `BTC ↔ SNV` atomic swaps (`supernova-wallet` + `supernova-swap-maker` + `https://supernovanetwork.xyz/swap`)

---

## 1. Download & Verify Signed `v1.0.0-RC13` Binaries

Grab the archive for your platform from [GitHub Releases](https://github.com/Carbon-Twelve-C12/supernova/releases/tag/v1.0.0-RC13) and verify both its SHA-256 checksum and keyless Sigstore Cosign attestation:

```bash
VERSION="v1.0.0-RC13"
TARGET="x86_64-unknown-linux-gnu"   # or aarch64-unknown-linux-gnu, aarch64-apple-darwin, x86_64-apple-darwin
BASE="https://github.com/Carbon-Twelve-C12/supernova/releases/download/${VERSION}"

curl -fsSLO "${BASE}/supernova-${VERSION}-${TARGET}.tar.gz"
curl -fsSLO "${BASE}/SHA256SUMS"
curl -fsSLO "${BASE}/SHA256SUMS.sig"
curl -fsSLO "${BASE}/SHA256SUMS.pem"

# Verify keyless Sigstore signature & checksum
cosign verify-blob \
  --certificate SHA256SUMS.pem \
  --signature SHA256SUMS.sig \
  --certificate-identity "https://github.com/Carbon-Twelve-C12/supernova/.github/workflows/release.yml@refs/tags/${VERSION}" \
  --certificate-oidc-issuer "https://token.actions.githubusercontent.com" \
  SHA256SUMS

sha256sum -c SHA256SUMS --ignore-missing
tar -xzf "supernova-${VERSION}-${TARGET}.tar.gz"
cd "supernova-${VERSION}-${TARGET}"
```

Each signed archive contains:
- `supernova-node` — Full validating node
- `supernova-miner` — Multi-threaded SHA3-512 CPU miner (`getblocktemplate` + `submitblock`)
- `supernova-wallet` — Offline 24-word BIP39 PQ HD wallet (`v0`–`v4` including `create-vault` & `htlc-*`)
- `supernova-swap-maker` — Trustless `BTC P2WSH ↔ SNV v4 HTLC` planner & preimage watcher

---

## 2. Create Your Post-Quantum Testnet Wallet

```bash
export SUPERNOVA_WALLET_PASSPHRASE="$(openssl rand -base64 24)"
# Save SUPERNOVA_WALLET_PASSPHRASE and your 24-word BIP39 mnemonic offline!

./supernova-wallet --network testnet --wallet-dir ~/.supernova-testnet/wallet init
```

Copy the printed `tnova1...` (`v1` ML-DSA-87) address — you will mine rewards directly to it.

---

## 3. Run a Testnet v2 Node (4 Global Seed Nodes)

Create `~/.supernova-testnet/testnet.toml`:

```toml
[node]
chain_id = "supernova-testnet"
environment = "Testnet"
metrics_enabled = true
metrics_port = 9000
log_level = "info"
network_name = "Supernova Testnet"
enable_lightning = false
enable_quantum_security = true

[network]
listen_addr = "/ip4/0.0.0.0/tcp/8333"
max_peers = 125
bootstrap_nodes = [
  "/ip4/146.190.225.136/tcp/8333/p2p/12D3KooWGybRokuRTCvMaGaxEMmPZFZ2WBtqjGQ2Y56CecUcph75",
  "/ip4/134.209.84.32/tcp/8333/p2p/12D3KooWNaphgBFfWFZJzs5LPYnmdqSZfZYrHkzFPrQnBojCs5uo",
  "/ip4/207.154.213.122/tcp/8333/p2p/12D3KooWF4WGGui4fmkKWXsEPW2dc2u9iHecjF42gx2VynqP3vS6",
  "/ip4/138.197.47.170/tcp/8333/p2p/12D3KooWRcqDeG9Y3GfMaFS5oU4Lc35nGDvhRSJ2SWnRYhDkVqS6"
]
network_id = "supernova-testnet"
enable_peer_exchange = true
min_outbound_connections = 8

[storage]
db_path = "/tmp/supernova-testnet-data"
enable_compression = true

[api]
bind_address = "127.0.0.1"
port = 8332
enable_auth = true
api_keys = ["REPLACE_WITH_64_HEX_OPENSSL_RAND_KEY"]
```

Generate a strong local API key (never use placeholder strings containing `test`, `secret`, or `replace`):

```bash
export SUPERNOVA_API_KEY="$(openssl rand -hex 32)"
sed -i.bak "s/REPLACE_WITH_64_HEX_OPENSSL_RAND_KEY/${SUPERNOVA_API_KEY}/" ~/.supernova-testnet/testnet.toml
./supernova-node --config ~/.supernova-testnet/testnet.toml
```

Verify your node synced to the Testnet v2 genesis (`0c755face646fa0e9a897814076028ed357bd30b6ad81a451ade134148020000`):

```bash
curl -sS -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${SUPERNOVA_API_KEY}" \
  -d '{"jsonrpc":"2.0","id":1,"method":"getblockchaininfo","params":[]}' \
  http://127.0.0.1:8332/
```

---

## 4. Start Solo CPU Mining on Testnet v2

```bash
./supernova-miner \
  --rpc-url http://127.0.0.1:8332 \
  --api-key "${SUPERNOVA_API_KEY}" \
  --address "<YOUR_tnova1_ADDRESS>" \
  --threads 4
```

Monitor blocks live on the explorer: **https://supernovanetwork.xyz/testnet/explorer**

---

## 5. Test Trustless `v4` SHA-256 HTLC Atomic Swaps

1. Open **https://supernovanetwork.xyz/swap** (select **Testnet**) or run `supernova-swap-maker plan`:
   ```bash
   ./supernova-swap-maker --network testnet plan \
     --btc-sats 10000000 --snv-units 10000000000 \
     --maker-btc-pubkey <66_HEX_COMPRESSED_BTC_PK> \
     --user-btc-refund-pubkey <66_HEX_COMPRESSED_BTC_PK> \
     --user-snv-address <USER_tnova1_ADDR> \
     --maker-snv-address <MAKER_tnova1_ADDR> \
     --generate-preimage
   ```
2. Fund the resulting `v4` HTLC address via `supernova-wallet --network testnet send --to <v4_addr> --amount <tSNV>`.
3. Claim immediately with the 32-byte preimage (`supernova-wallet --network testnet htlc-claim ...`) or refund after `refund_delay` blocks (`supernova-wallet --network testnet htlc-refund ...`).
4. Watch for revealed preimages on-chain via `supernova-swap-maker --network testnet watch --hashlock <64_HEX>`.

---

## Soak Checklist & Feedback

Help us stress-test before locking the Mainnet Genesis Ceremony:
- Fresh initial block download (IBD) from Block `0` across EU + US seeds
- Solo mining + LWMA-1 difficulty tracking across multi-miner hash jumps
- `v2` SLH-DSA-256s Cold Vaults, `v3` Timelocked Recovery Vault sweeps, and `v4` HTLC swaps
- Report any issues on [GitHub Issues](https://github.com/Carbon-Twelve-C12/supernova/issues) or [Discord](https://discord.gg/4pyVBSGuk).
