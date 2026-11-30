# Supernova MCP Server (`@supernova/mcp-server`)

A **non-custodial** [Model Context Protocol (MCP)](https://modelcontextprotocol.io) server that lets AI assistants (Antigravity, Claude Code, Claude Desktop, Cursor, and custom agent runtimes) inspect live Supernova blockchain data, decode post-quantum witness programs, analyze `v3` Timelocked Recovery Vaults, plan trustless BTC → NOVA atomic swaps, check formal verification proofs, and generate hardened node/miner configurations.

---

## Security Model

- **Zero Private Key Access:** `supernova-mcp` never reads, stores, accepts, or transmits private keys, mnemonics, or wallet passphrases.
- **Strictly Read-Only RPC Allow-List:** Only non-mutating JSON-RPC methods (`getblockchaininfo`, `getblock`, `getrawtransaction`, `getmempoolinfo`, `getmininginfo`, `getnetworkinfo`, `getpeerinfo`, etc.) can ever be sent to `supernova-node`.
- **SSRF & Redirect Protection:** Rejects non-HTTP(S) URLs, blocks cloud metadata IPs (`169.254.169.254`), uses `redirect: "error"` so bearer tokens never leak across 3xx redirects, and enforces bounded response sizes.
- **Agent-Safe Custody Pattern:** For future autonomous payment workflows, Supernova's native **`v3` Timelocked Recovery Vault** lets an AI agent hold only a timelocked `ML-DSA` hot key while the human owner keeps the 0-delay offline `SLH-DSA-SHAKE-256s` recovery key.

---

## Quickstart

```bash
cd mcp
npm install
npm run build
npm test
```

### Configure in Antigravity / Claude Desktop / Cursor

Add to your MCP server config (`mcp_config.json` / `claude_desktop_config.json` / `.cursor/mcp.json`):

```json
{
  "mcpServers": {
    "supernova": {
      "command": "node",
      "args": ["/ABSOLUTE/PATH/TO/supernova/mcp/dist/index.js"],
      "env": {
        "SUPERNOVA_RPC_URL": "http://127.0.0.1:8332",
        "SUPERNOVA_RPC_TOKEN": "YOUR_NODE_RPC_BEARER_TOKEN",
        "SUPERNOVA_INDEXER_URL": "http://127.0.0.1:3001",
        "SUPERNOVA_REPO_ROOT": "/ABSOLUTE/PATH/TO/supernova"
      }
    }
  }
}
```

---

## Available Tools (12)

| Tool | Purpose |
|---|---|
| `get_protocol_specs` | Canonical 42M fair-launch supply, NIST FIPS 203/204/205 PQC, and witness program specs |
| `get_chain_status` | Live chain height, difficulty, halving countdown, and supply (Node RPC + Indexer fallback) |
| `get_block` | Fetch block by height or 64/128-char hex hash |
| `get_transaction` | Fetch transaction by `txid` and decode all `v0`–`v15` output descriptors |
| `get_address_info` | Query Bech32m `nova1...`/`tnova1...` address balance and UTXOs |
| `inspect_recovery_vault` | Decode a 38-byte `v3` Recovery Vault script and check `HotTimelockedSpend` vs `RecoverySweep` eligibility |
| `quote_btc_to_nova_swap` | Deterministic trustless BTC → NOVA SHA-256 HTLC swap planner with asymmetric timelocks |
| `get_network_health` | P2P peer count, node sync status, and multi-node indexer health |
| `check_miner_readiness` | Inspect local CPU/RAM/OS and local node RPC readiness for mining |
| `generate_node_config` | Generate a validated `node.toml` (Hybrid PQ P2P, optional SegWit witness pruning, localhost RPC) |
| `generate_miner_config` | Generate a validated non-custodial `miner.toml` + CLI command for a Bech32m payout address |
| `get_formal_verification_status` | Read `specs/registry.json` coverage (85 state machines, 13 TLA+ specs, 40 checks) |

## Available Resources (3)

- `supernova://protocol/specs`
- `supernova://protocol/vault-guide`
- `supernova://protocol/formal-verification`
