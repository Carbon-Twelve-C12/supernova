/**
 * Supernova Model Context Protocol (MCP) Server
 *
 * Exposes 12 non-custodial tools and 3 protocol resources allowing AI agents
 * (Antigravity, Claude Code, Claude Desktop, Cursor, etc.) to inspect live
 * Supernova chain & indexer state, analyze v3 Timelocked Recovery Vaults,
 * plan trustless BTC -> NOVA atomic swaps, audit formal verification proofs,
 * and generate production-safe node/miner configurations.
 */

import { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';
import { z } from 'zod';
import {
  PROTOCOL_SPECS,
  calculateBlockRewardSatoshis,
  decodeOutputDescriptor,
  inspectRecoveryVault,
  isValidHash,
  isValidSupernovaAddress,
  planBtcToNovaAtomicSwap,
  HALVING_INTERVAL_BLOCKS,
  MAX_SUPPLY_SATOSHIS,
} from './protocol.js';
import {
  SupernovaClientConfig,
  SupernovaIndexerClient,
  SupernovaRpcClient,
  resolveClientConfig,
} from './clients.js';
import {
  generateMinerConfig,
  generateNodeConfig,
  inspectLocalHardware,
  readFormalVerificationStatus,
} from './ops.js';

export interface ServerOptions {
  config?: SupernovaClientConfig;
  repoRoot?: string;
}

function jsonText(payload: unknown) {
  return {
    content: [
      {
        type: 'text' as const,
        text: JSON.stringify(payload, null, 2),
      },
    ],
  };
}

export function createSupernovaMcpServer(options: ServerOptions = {}): McpServer {
  const cfg = options.config ?? resolveClientConfig();
  const rpc = new SupernovaRpcClient(cfg.nodeRpcUrl, cfg.nodeRpcToken, cfg.timeoutMs);
  const indexer = new SupernovaIndexerClient(cfg.indexerUrl, cfg.timeoutMs);

  const server = new McpServer({
    name: 'supernova-mcp',
    version: '1.0.0',
  });

  // =========================================================================
  // RESOURCES
  // =========================================================================

  server.resource(
    'protocol-specs',
    'supernova://protocol/specs',
    {
      description: 'Canonical Supernova mainnet protocol, monetary, NIST PQC, and witness-program specifications.',
      mimeType: 'application/json',
    },
    async () => ({
      contents: [
        {
          uri: 'supernova://protocol/specs',
          mimeType: 'application/json',
          text: JSON.stringify(PROTOCOL_SPECS, null, 2),
        },
      ],
    })
  );

  server.resource(
    'vault-guide',
    'supernova://protocol/vault-guide',
    {
      description: 'Security model and wire layout for v2 SLH-DSA Cold Vaults and v3 Timelocked Recovery Vaults.',
      mimeType: 'application/json',
    },
    async () => ({
      contents: [
        {
          uri: 'supernova://protocol/vault-guide',
          mimeType: 'application/json',
          text: JSON.stringify(
            {
              v2ColdVault: {
                wireFormat: '[0x02][0x20][32-byte SHA3-512(SLH-DSA-SHAKE-256s pk)[..32]]',
                securityAssumption: 'Hash-only (SHAKE-256 / Keccak). Zero lattice assumptions.',
              },
              v3RecoveryVault: {
                wireFormat: '[0x03][0x24][4-byte LE delay_blocks][32-byte SHA3-512("supernova-vault-v3" || hot_hash || recovery_hash)[..32]]',
                hotSpendPath: 'ML-DSA-65 or ML-DSA-87; consensus enforces current_height >= utxo_confirm_height + delay_blocks.',
                recoverySweepPath: '0-delay immediate sweep via offline SLH-DSA-SHAKE-256s (or ML-DSA-87) key.',
                agentSafeCustodyPattern:
                  'An autonomous agent may hold only the timelocked hot key while the human owner retains the 0-delay offline SLH-DSA recovery key.',
                formalProof: 'specs/RecoveryVault.tla (HotNeverSpendsBeforeDelay, MutualExclusionTerminal, RecoveryKeyImmutable)',
              },
            },
            null,
            2
          ),
        },
      ],
    })
  );

  server.resource(
    'formal-verification',
    'supernova://protocol/formal-verification',
    {
      description: 'Live status of Supernova everystate TLA+ formal specifications and state-machine registry.',
      mimeType: 'application/json',
    },
    async () => ({
      contents: [
        {
          uri: 'supernova://protocol/formal-verification',
          mimeType: 'application/json',
          text: JSON.stringify(readFormalVerificationStatus(options.repoRoot), null, 2),
        },
      ],
    })
  );

  // =========================================================================
  // TOOLS
  // =========================================================================

  server.tool(
    'get_protocol_specs',
    'Return canonical Supernova Layer-1 protocol specifications (42M fair-launch supply, NIST FIPS 203/204/205 PQC, SegWit v0-v3 witness programs, BTC->NOVA atomic swaps, and non-custodial MCP security model).',
    {},
    async () => jsonText(PROTOCOL_SPECS)
  );

  server.tool(
    'get_chain_status',
    'Fetch live Supernova chain status (height, difficulty, best block, mempool, halving countdown, and supply stats) from the node JSON-RPC with graceful fallback to supernova-indexer.',
    {},
    async () => {
      const errors: string[] = [];
      let rpcChain: Record<string, unknown> | null = null;
      let rpcMining: Record<string, unknown> | null = null;
      let rpcMempool: Record<string, unknown> | null = null;
      let indexerStats: Record<string, unknown> | null = null;
      let indexerSupply: Record<string, unknown> | null = null;

      try {
        [rpcChain, rpcMining, rpcMempool] = await Promise.all([
          rpc.call<Record<string, unknown>>('getblockchaininfo'),
          rpc.call<Record<string, unknown>>('getmininginfo').catch(() => null),
          rpc.call<Record<string, unknown>>('getmempoolinfo').catch(() => null),
        ]);
      } catch (err) {
        errors.push(`Node RPC (${cfg.nodeRpcUrl}): ${err instanceof Error ? err.message : String(err)}`);
      }

      try {
        [indexerStats, indexerSupply] = await Promise.all([
          indexer.get<Record<string, unknown>>('/api/stats'),
          indexer.get<Record<string, unknown>>('/api/stats/supply').catch(() => null),
        ]);
      } catch (err) {
        errors.push(`Indexer (${cfg.indexerUrl}): ${err instanceof Error ? err.message : String(err)}`);
      }

      const height = Number(
        rpcChain?.blocks ?? indexerStats?.totalBlocks ?? 0
      );
      const rewardSat = calculateBlockRewardSatoshis(height);
      const blocksUntilNextHalving =
        HALVING_INTERVAL_BLOCKS - (height % HALVING_INTERVAL_BLOCKS);

      return jsonText({
        connected: Boolean(rpcChain || indexerStats),
        source: rpcChain && indexerStats ? 'node_rpc+indexer' : rpcChain ? 'node_rpc' : indexerStats ? 'indexer' : 'offline',
        height,
        currentBlockRewardSatoshis: rewardSat.toString(),
        blocksUntilNextHalving,
        maxSupplySatoshis: MAX_SUPPLY_SATOSHIS.toString(),
        nodeRpc: rpcChain ? { blockchain: rpcChain, mining: rpcMining, mempool: rpcMempool } : null,
        indexer: indexerStats ? { stats: indexerStats, supply: indexerSupply } : null,
        warnings: errors.length > 0 ? errors : undefined,
      });
    }
  );

  server.tool(
    'get_block',
    'Fetch a Supernova block by height (non-negative integer) or block hash (64-char SHA-256 or 128-char SHA3-512 hex).',
    {
      identifier: z.union([z.number().int().min(0), z.string().min(1)]).describe('Block height or block hash'),
    },
    async ({ identifier }) => {
      const idStr = String(identifier).trim();
      const isHeight = /^\d+$/.test(idStr);
      if (!isHeight && !isValidHash(idStr)) {
        throw new Error('Block identifier must be a non-negative integer height or a 64/128-char hex block hash.');
      }

      try {
        const block = await indexer.get(`/api/blocks/${encodeURIComponent(idStr)}`);
        return jsonText({ source: 'indexer', block });
      } catch (indexerErr) {
        const hash = isHeight
          ? await rpc.call<string>('getblockhash', [Number(idStr)])
          : idStr.toLowerCase();
        const block = await rpc.call('getblock', [hash, 2]);
        return jsonText({
          source: 'node_rpc',
          fallbackReason: indexerErr instanceof Error ? indexerErr.message : String(indexerErr),
          block,
        });
      }
    }
  );

  server.tool(
    'get_transaction',
    'Fetch a Supernova transaction by txid (64 or 128 hex chars) and automatically decode all output descriptor versions (v0 ML-DSA-65, v1 ML-DSA-87, v2 SLH-DSA Cold Vault, v3 Timelocked Recovery Vault).',
    {
      txid: z.string().describe('Transaction ID (64 or 128 hex characters)'),
    },
    async ({ txid }) => {
      const cleanTxid = txid.trim().toLowerCase();
      if (!isValidHash(cleanTxid)) {
        throw new Error('Invalid txid format. Expected 64 or 128 hexadecimal characters.');
      }

      let source = 'indexer';
      let tx: Record<string, unknown>;
      try {
        tx = await indexer.get<Record<string, unknown>>(`/api/transactions/${cleanTxid}`);
      } catch {
        source = 'node_rpc';
        tx = await rpc.call<Record<string, unknown>>('getrawtransaction', [cleanTxid, true]);
      }

      const rawOutputs = Array.isArray(tx.outputs)
        ? tx.outputs
        : Array.isArray(tx.vout)
          ? tx.vout
          : [];

      const decodedOutputs = rawOutputs.map((out: Record<string, unknown>, idx: number) => {
        const scriptHex =
          typeof out.scriptPubKey === 'string'
            ? out.scriptPubKey
            : typeof (out.scriptPubKey as Record<string, unknown> | undefined)?.hex === 'string'
              ? String((out.scriptPubKey as Record<string, unknown>).hex)
              : '';
        return {
          outputIndex: out.outputIndex ?? out.n ?? idx,
          value: out.value,
          address: out.address ?? (out.scriptPubKey as Record<string, unknown> | undefined)?.address ?? null,
          descriptor: scriptHex ? decodeOutputDescriptor(scriptHex) : null,
        };
      });

      return jsonText({
        source,
        transaction: tx,
        decodedOutputs,
      });
    }
  );

  server.tool(
    'get_address_info',
    'Query a Supernova Bech32m address (nova1... or tnova1...) for balance, UTXOs, and recent transactions via supernova-indexer.',
    {
      address: z.string().describe('Supernova Bech32m address (nova1... or tnova1...)'),
      includeUtxos: z.boolean().optional().default(true).describe('Whether to include unspent UTXOs'),
    },
    async ({ address, includeUtxos }) => {
      const clean = address.trim();
      if (!isValidSupernovaAddress(clean)) {
        throw new Error('Invalid Supernova Bech32m address (expected nova1.../tnova1..., 42-93 characters).');
      }

      const details = await indexer.get<Record<string, unknown>>(`/api/addresses/${encodeURIComponent(clean)}`);
      let utxos: unknown = undefined;
      if (includeUtxos) {
        utxos = await indexer.get(`/api/addresses/${encodeURIComponent(clean)}/utxos`).catch(() => null);
      }

      return jsonText({
        address: clean,
        details,
        utxos,
      });
    }
  );

  server.tool(
    'inspect_recovery_vault',
    'Decode a v3 Timelocked Recovery Vault scriptPubKey hex and evaluate whether HotTimelockedSpend (ML-DSA) or 0-delay RecoverySweep (SLH-DSA-SHAKE-256s) is eligible at the given block height.',
    {
      scriptPubKeyHex: z.string().describe('38-byte v3 vault scriptPubKey hex (76 hex chars starting with 0324)'),
      confirmHeight: z.number().int().min(0).describe('Block height at which the vault UTXO confirmed'),
      currentHeight: z.number().int().min(0).describe('Current chain tip height'),
    },
    async ({ scriptPubKeyHex, confirmHeight, currentHeight }) =>
      jsonText(inspectRecoveryVault(scriptPubKeyHex, confirmHeight, currentHeight))
  );

  server.tool(
    'quote_btc_to_nova_swap',
    'Plan a trustless, non-custodial 1-Click BTC -> NOVA HTLC atomic swap with asymmetric timelocks, hashlock scheme, and step-by-step settlement verification.',
    {
      btcAmount: z.number().positive().describe('Amount of BTC to swap into NOVA'),
      novaPerBtcRate: z.number().positive().describe('Agreed NOVA per 1 BTC exchange rate'),
      routerSpreadBps: z.number().min(0).max(500).optional().describe('Maker spread in basis points (default 25 = 0.25%)'),
      btcLockHours: z.number().min(6).max(168).optional().describe('Bitcoin HTLC refund timelock in hours (default 24h; NOVA lock = half)'),
    },
    async (args) => jsonText(planBtcToNovaAtomicSwap(args))
  );

  server.tool(
    'get_network_health',
    'Inspect Supernova P2P peers, node sync state, and multi-node indexer network health.',
    {},
    async () => {
      const [nodeNet, peers, indexerHealth, indexerNetwork] = await Promise.all([
        rpc.call('getnetworkinfo').catch((e) => ({ error: e instanceof Error ? e.message : String(e) })),
        rpc.call('getpeerinfo').catch((e) => ({ error: e instanceof Error ? e.message : String(e) })),
        indexer.get('/health').catch((e) => ({ error: e instanceof Error ? e.message : String(e) })),
        indexer.get('/api/network').catch((e) => ({ error: e instanceof Error ? e.message : String(e) })),
      ]);

      return jsonText({
        nodeRpcUrl: cfg.nodeRpcUrl,
        indexerUrl: cfg.indexerUrl,
        nodeNetwork: nodeNet,
        peers,
        indexerHealth,
        indexerNetwork,
      });
    }
  );

  server.tool(
    'check_miner_readiness',
    'Inspect local host hardware (CPU cores, RAM, OS/arch) and optional local Supernova node RPC connectivity to verify readiness to run supernova-node and supernova-miner.',
    {
      checkLocalNodeRpc: z.boolean().optional().default(true).describe('Ping local node getmininginfo RPC'),
    },
    async ({ checkLocalNodeRpc }) => {
      const hardware = inspectLocalHardware();
      let nodeMiningInfo: unknown = null;
      let nodeReachable = false;
      let nodeError: string | undefined;

      if (checkLocalNodeRpc) {
        try {
          nodeMiningInfo = await rpc.call('getmininginfo');
          nodeReachable = true;
        } catch (err) {
          nodeError = err instanceof Error ? err.message : String(err);
        }
      }

      return jsonText({
        hardware,
        localNode: {
          rpcUrl: cfg.nodeRpcUrl,
          reachable: nodeReachable,
          miningInfo: nodeMiningInfo,
          error: nodeError,
        },
      });
    }
  );

  server.tool(
    'generate_node_config',
    'Generate a validated, production-hardened node.toml configuration and launch command for running a Supernova mainnet or testnet node.',
    {
      network: z.enum(['mainnet', 'testnet']).default('testnet'),
      dataDir: z.string().optional().describe('Data directory path'),
      p2pPort: z.number().int().min(1).max(65535).optional(),
      rpcPort: z.number().int().min(1).max(65535).optional(),
      rpcBindAddress: z.string().optional().default('127.0.0.1'),
      pruneWitnesses: z.boolean().optional().default(false).describe('Enable SegWit archival witness pruning (>80% disk savings)'),
      enableHybridPqP2p: z.boolean().optional().default(true).describe('Enable Hybrid X25519 + ML-KEM-768 P2P encryption'),
      maxPeers: z.number().int().min(4).max(512).optional().default(64),
    },
    async (args) => jsonText(generateNodeConfig(args))
  );

  server.tool(
    'generate_miner_config',
    'Generate a validated non-custodial miner.toml and CLI command for supernova-miner using a user-supplied Bech32m payout address (never touches private keys).',
    {
      network: z.enum(['mainnet', 'testnet']).default('testnet'),
      payoutAddress: z.string().describe('Bech32m coinbase payout address (nova1... for mainnet, tnova1... for testnet)'),
      nodeRpcUrl: z.string().optional().describe('Local Supernova node JSON-RPC URL'),
      threads: z.number().int().min(1).max(256).optional().describe('CPU mining thread count (defaults to hardware-safe auto-tune)'),
      voluntaryGreenRecEnabled: z.boolean().optional().default(false).describe('Enable optional voluntary green REC telemetry'),
      regionCode: z.string().optional().describe('Optional grid region code for voluntary carbon telemetry'),
    },
    async (args) => jsonText(generateMinerConfig(args))
  );

  server.tool(
    'get_formal_verification_status',
    'Inspect Supernova formal verification coverage from specs/registry.json (cataloged state machines, everystate TLA+ specs, broken-mutation proofs, and trace conformance).',
    {},
    async () => jsonText(readFormalVerificationStatus(options.repoRoot))
  );

  return server;
}
