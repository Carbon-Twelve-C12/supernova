# Supernova MCP Server (`@supernova/mcp-server`)

A **non-custodial** [Model Context Protocol (MCP `2026-07-28`)](https://modelcontextprotocol.io/docs/2026-07-28/getting-started/intro) server that lets AI assistants (Antigravity, Claude Code, Claude Desktop, Cursor, and custom agent runtimes) inspect live Supernova blockchain data, decode post-quantum witness programs, analyze `v3` Timelocked Recovery Vaults, plan trustless BTC → SNV atomic swaps, check formal verification proofs, and generate hardened node/miner configurations.

---

## MCP `2026-07-28` Specification Compliance

- **All 3 MCP Primitives:** 12 Tools (`registerTool`), 3 Resources (`registerResource`), and 3 Prompts (`registerPrompt`).
- **Explicit Tool Safety Annotations:** Every tool declares `readOnlyHint: true`, `destructiveHint: false`, `idempotentHint: true`, and accurate `openWorldHint` so MCP hosts do not trigger unnecessary destructive-action warnings.
- **Typed `structuredContent` + `outputSchema`:** Every tool validates and returns structured JSON alongside human/LLM-readable text `content`.
- **Actionable Tool Errors (`isError: true`):** Operational and input validation errors return `{ content, isError: true }` with recovery hints so agents can self-correct.
- **Dual Transports:** Local `stdio` (default) + optional **stateless `Streamable HTTP`** (`POST /mcp`, zero `Mcp-Session-Id` state, DNS-rebinding `Origin` checks, optional constant-time Bearer token auth).

---

## Security Model

- **Zero Private Key Access:** `supernova-mcp` never reads, stores, accepts, or transmits private keys, mnemonics, or wallet passphrases.
- **Strictly Read-Only RPC Allow-List:** Only non-mutating JSON-RPC methods (`getblockchaininfo`, `getblock`, `getrawtransaction`, `getmempoolinfo`, `getmininginfo`, `getnetworkinfo`, `getpeerinfo`, etc.) can ever be sent to `supernova-node`.
- **SSRF & Redirect Protection:** Rejects non-HTTP(S) URLs, blocks cloud metadata IPs (`169.254.169.254`), uses `redirect: "error"` so bearer tokens never leak across 3xx redirects, and enforces bounded response sizes.
- **Agent-Safe Custody Pattern:** For future autonomous payment workflows, Supernova's native **`v3` Timelocked Recovery Vault** lets an AI agent hold only a timelocked `ML-DSA` hot key while the human owner keeps the 0-delay offline `SLH-DSA-SHAKE-256s` recovery key. The delay counts from the deposit: once a deposit is older than the delay, the hot key can spend it at once.

---

## Quickstart

```bash
cd mcp
npm install
npm run build
npm test
```

### Option A — Local `stdio` (Antigravity / Claude Desktop / Cursor)

Add to your MCP server config (`mcp_config.json` / `claude_desktop_config.json` / `.cursor/mcp.json`):

```json
{
  "mcpServers": {
    "supernova": {
      "command": "node",
      "args": ["/ABSOLUTE/PATH/TO/supernova/mcp/dist/src/index.js"],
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

### Option B — Stateless Streamable HTTP (Remote / Shared Endpoint)

```bash
SUPERNOVA_MCP_HOST=127.0.0.1 \
SUPERNOVA_MCP_PORT=3333 \
SUPERNOVA_MCP_AUTH_TOKEN="$(openssl rand -hex 32)" \
npm run start:http
```

Endpoints:
- `POST /mcp` — Stateless JSON-RPC 2.0 Streamable HTTP MCP endpoint
- `GET /health` — Liveness & spec version check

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
| `quote_btc_to_nova_swap` | Deterministic trustless BTC → SNV SHA-256 HTLC swap planner with asymmetric timelocks |
| `get_network_health` | P2P peer count, node sync status, and multi-node indexer health |
| `check_miner_readiness` | Inspect local CPU/RAM/OS and local node RPC readiness for mining |
| `generate_node_config` | Generate a validated `node.toml` (Hybrid PQ P2P, optional SegWit witness pruning, localhost RPC) |
| `generate_miner_config` | Generate a validated non-custodial `miner.toml` + CLI command for a Bech32m payout address |
| `get_formal_verification_status` | Read `specs/registry.json` coverage (87 state machines, 15 TLA+ specs, 58 checks) |

## Available Resources (3)

- `supernova://protocol/specs`
- `supernova://protocol/vault-guide`
- `supernova://protocol/formal-verification`

## Available Prompts (3)

- `setup_supernova_miner` — Guided local hardware check + hardened `node.toml` & non-custodial `miner.toml` setup
- `audit_recovery_vault` — Live `v3` Timelocked Recovery Vault timelock & recovery sweep audit
- `plan_btc_to_nova_migration` — Trustless 1-Click BTC → SNV HTLC atomic swap planning workflow
