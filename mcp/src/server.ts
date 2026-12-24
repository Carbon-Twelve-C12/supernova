/**
 * Supernova Model Context Protocol (MCP) Server
 *
 * Compliant with the 2026-07-28 MCP Specification:
 * - Uses non-deprecated `registerTool`, `registerResource`, and `registerPrompt`
 * - Declares explicit tool safety `annotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`)
 * - Returns both text `content` and schema-validated `structuredContent` (`outputSchema`)
 * - Uses spec-compliant tool execution errors (`isError: true`) for actionable recovery
 * - Exposes all 3 MCP primitives: 12 Tools, 3 Resources, and 3 Prompts
 * - Strictly non-custodial (zero private key access, read-only RPC allow-list)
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

const READONLY_LOCAL_ANNOTATIONS = {
  readOnlyHint: true,
  destructiveHint: false,
  idempotentHint: true,
  openWorldHint: false,
} as const;

const READONLY_NETWORK_ANNOTATIONS = {
  readOnlyHint: true,
  destructiveHint: false,
  idempotentHint: true,
  openWorldHint: true,
} as const;

function okResult<T extends Record<string, unknown>>(payload: T) {
  return {
    content: [
      {
        type: 'text' as const,
        text: JSON.stringify(payload, null, 2),
      },
    ],
    structuredContent: payload,
  };
}

function errorResult(error: unknown, hint?: string) {
  const message = error instanceof Error ? error.message : String(error);
  return {
    content: [
      {
        type: 'text' as const,
        text: JSON.stringify(hint ? { error: message, hint } : { error: message }, null, 2),
      },
    ],
    isError: true as const,
  };
}

// Reusable Zod output schemas (JSON Schema 2020-12 via SDK)
const DecodedDescriptorSchema = z.object({
  isVersionedDescriptor: z.boolean(),
  version: z.number().nullable(),
  schemeLabel: z.string(),
  securityClass: z.string(),
  programHex: z.string(),
  programLength: z.number(),
  vault: z
    .object({
      delayBlocks: z.number(),
      estimatedDelayHours: z.number(),
      commitmentHex: z.string(),
      hotSpendRule: z.string(),
      recoverySweepRule: z.string(),
    })
    .optional(),
});

const GeneratedConfigOutputSchema = z.object({
  filename: z.string(),
  toml: z.string(),
  launchCommand: z.string(),
  securityNotes: z.array(z.string()),
});

export function createSupernovaMcpServer(options: ServerOptions = {}): McpServer {
  const cfg = options.config ?? resolveClientConfig();
  const rpc = new SupernovaRpcClient(cfg.nodeRpcUrl, cfg.nodeRpcToken, cfg.timeoutMs);
  const indexer = new SupernovaIndexerClient(cfg.indexerUrl, cfg.timeoutMs);

  const server = new McpServer({
    name: 'supernova-mcp',
    version: '1.1.0',
  });

  // =========================================================================
  // RESOURCES (3)
  // =========================================================================

  server.registerResource(
    'protocol-specs',
    'supernova://protocol/specs',
    {
      title: 'Supernova Protocol Specifications',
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

  server.registerResource(
    'vault-guide',
    'supernova://protocol/vault-guide',
    {
      title: 'Supernova Post-Quantum Vault Guide',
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
                wireFormat:
                  '[0x03][0x24][4-byte LE delay_blocks][32-byte SHA3-512("supernova-vault-v3" || hot_hash || recovery_hash)[..32]]',
                hotSpendPath:
                  'ML-DSA-65 or ML-DSA-87; consensus enforces current_height >= utxo_confirm_height + delay_blocks.',
                recoverySweepPath: '0-delay immediate sweep via offline SLH-DSA-SHAKE-256s (or ML-DSA-87) key.',
                agentSafeCustodyPattern:
                  'An autonomous agent may hold only the timelocked hot key while the human owner retains the 0-delay offline SLH-DSA recovery key.',
                formalProof:
                  'specs/RecoveryVault.tla (HotNeverSpendsBeforeDelay, MutualExclusionTerminal, RecoveryKeyImmutable)',
              },
            },
            null,
            2
          ),
        },
      ],
    })
  );

  server.registerResource(
    'formal-verification',
    'supernova://protocol/formal-verification',
    {
      title: 'Supernova Formal Verification Registry',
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
  // PROMPTS (3)
  // =========================================================================

  server.registerPrompt(
    'setup_supernova_miner',
    {
      title: 'Setup Supernova Node & Miner',
      description:
        'Guided non-custodial workflow to audit local hardware, generate a hardened node.toml, and configure supernova-miner for a user-supplied Bech32m payout address.',
      argsSchema: {
        network: z.enum(['mainnet', 'testnet']).optional().describe('Target Supernova network (default: testnet)'),
        payoutAddress: z.string().optional().describe('User-supplied Bech32m payout address (nova1... or tnova1...)'),
      },
    },
    async ({ network, payoutAddress }) => {
      const targetNet = network ?? 'testnet';
      const addrInstruction = payoutAddress
        ? `Use the provided payout address "${payoutAddress}" after validating its network prefix.`
        : `Ask the user for their public ${targetNet === 'mainnet' ? 'nova1...' : 'tnova1...'} Bech32m payout address (never request or generate private keys on a mining rig).`;

      return {
        messages: [
          {
            role: 'user',
            content: {
              type: 'text',
              text: [
                `Help me set up a Supernova ${targetNet} full node and Proof-of-Work miner safely.`,
                `1. Call check_miner_readiness to inspect local CPU cores, RAM, and local node RPC reachability.`,
                `2. Call generate_node_config for "${targetNet}" (recommend pruneWitnesses=true if RAM < 8 GB or disk is constrained).`,
                `3. ${addrInstruction}`,
                `4. Once you have a valid Bech32m payout address, call generate_miner_config for "${targetNet}" using the hardware-recommended thread count.`,
                `5. Remind me that 100% of block rewards go directly to miners (0% mandatory protocol tax) and to verify release SHA-256 hashes per docs/REPRODUCIBLE_BUILDS.md.`,
              ].join('\n'),
            },
          },
        ],
      };
    }
  );

  server.registerPrompt(
    'audit_recovery_vault',
    {
      title: 'Audit v3 Timelocked Recovery Vault',
      description:
        'Decode a v3 Recovery Vault output descriptor and compare its timelock unlock height against the live Supernova chain tip.',
      argsSchema: {
        scriptPubKeyHex: z.string().describe('38-byte v3 Timelocked Recovery Vault scriptPubKey hex (76 hex chars)'),
        confirmHeight: z.string().describe('Block height where the vault UTXO was confirmed'),
      },
    },
    async ({ scriptPubKeyHex, confirmHeight }) => ({
      messages: [
        {
          role: 'user',
          content: {
            type: 'text',
            text: [
              `Audit this Supernova v3 Timelocked Recovery Vault UTXO:`,
              `- scriptPubKeyHex: ${scriptPubKeyHex}`,
              `- confirmHeight: ${confirmHeight}`,
              ``,
              `Steps:`,
              `1. Call get_chain_status to fetch the current chain height (if offline, ask me for the height to evaluate).`,
              `2. Call inspect_recovery_vault with scriptPubKeyHex, confirmHeight=${confirmHeight}, and currentHeight.`,
              `3. Summarize whether HotTimelockedSpend (ML-DSA-65/87) is locked or unlocked, how many blocks/hours remain, and confirm that 0-delay offline SLH-DSA-SHAKE-256s RecoverySweep is immediately available.`,
            ].join('\n'),
          },
        },
      ],
    })
  );

  server.registerPrompt(
    'plan_btc_to_nova_migration',
    {
      title: 'Plan Trustless BTC → SNV Atomic Swap',
      description:
        'Design a zero-custodian BTC → SNV SHA-256 HTLC atomic swap with asymmetric timelocks and optional sweep into a v2/v3 post-quantum vault.',
      argsSchema: {
        btcAmount: z.string().describe('Amount of BTC to migrate (e.g. "0.5")'),
        novaPerBtcRate: z.string().describe('Agreed SNV per 1 BTC rate (e.g. "1250")'),
      },
    },
    async ({ btcAmount, novaPerBtcRate }) => ({
      messages: [
        {
          role: 'user',
          content: {
            type: 'text',
            text: [
              `Plan a trustless, non-custodial BTC -> SNV atomic swap for ${btcAmount} BTC at ${novaPerBtcRate} SNV/BTC.`,
              `1. Call quote_btc_to_nova_swap with btcAmount=${btcAmount} and novaPerBtcRate=${novaPerBtcRate}.`,
              `2. Explain the asymmetric timelock safety margin (Bitcoin HTLC lock = 2x Supernova maker lock) and how AtomicSwapHTLC.tla guarantees mutual exclusion.`,
              `3. Recommend sweeping claimed SNV directly into either a v2 SLH-DSA-SHAKE-256s Cold Vault or a v3 Timelocked Recovery Vault.`,
            ].join('\n'),
          },
        },
      ],
    })
  );

  // =========================================================================
  // TOOLS (12) — All non-custodial, read-only, annotated, schema-validated
  // =========================================================================

  server.registerTool(
    'get_protocol_specs',
    {
      title: 'Get Protocol Specifications',
      description:
        'Return canonical Supernova Layer-1 protocol specifications (42M fair-launch supply, NIST FIPS 203/204/205 PQC, SegWit v0-v3 witness programs, BTC->SNV atomic swaps, and non-custodial MCP security model).',
      inputSchema: {},
      outputSchema: {
        name: z.string(),
        ticker: z.string(),
        launchModel: z.object({
          preminePercent: z.number(),
          foundationAllocationPercent: z.number(),
          mandatoryProtocolTaxPercent: z.number(),
          minerRewardSharePercent: z.number(),
          stewardship: z.string(),
        }),
        monetary: z.object({
          maxSupplyNova: z.number(),
          initialSubsidyNova: z.number(),
          halvingIntervalBlocks: z.number(),
          targetBlockTimeSeconds: z.number(),
          coinbaseMaturityBlocks: z.number(),
          satoshisPerNova: z.number(),
        }),
        consensus: z.object({
          algorithm: z.string(),
          forkChoice: z.string(),
          difficultyWindowBlocks: z.number(),
          retargetClamp: z.string(),
          maxBlockWeightUnits: z.number(),
          witnessDiscountFactor: z.number(),
        }),
        cryptography: z.object({
          primarySignatures: z.string(),
          highSecuritySignatures: z.string(),
          coldVaultSignatures: z.string(),
          p2pKeyExchange: z.string(),
          hdWalletStandard: z.string(),
          hashFunctions: z.array(z.string()),
          addressEncoding: z.string(),
        }),
        witnessPrograms: z.record(z.string(), z.string()),
        interoperability: z.object({
          btcBridge: z.string(),
          layer2: z.string(),
        }),
        mcpSecurityModel: z.object({
          custodial: z.boolean(),
          privateKeyAccess: z.string(),
          signingPolicy: z.string(),
        }),
      },
      annotations: {
        title: 'Get Protocol Specifications',
        ...READONLY_LOCAL_ANNOTATIONS,
      },
    },
    async () => okResult(PROTOCOL_SPECS as unknown as Record<string, unknown>)
  );

  server.registerTool(
    'get_chain_status',
    {
      title: 'Get Live Chain Status',
      description:
        'Fetch live Supernova chain status (height, difficulty, best block, mempool, halving countdown, and supply stats) from the node JSON-RPC with graceful fallback to supernova-indexer.',
      inputSchema: {},
      outputSchema: {
        connected: z.boolean(),
        source: z.enum(['node_rpc+indexer', 'node_rpc', 'indexer', 'offline']),
        height: z.number(),
        currentBlockRewardSatoshis: z.string(),
        blocksUntilNextHalving: z.number(),
        maxSupplySatoshis: z.string(),
        nodeRpc: z
          .object({
            blockchain: z.record(z.string(), z.unknown()),
            mining: z.record(z.string(), z.unknown()).nullable(),
            mempool: z.record(z.string(), z.unknown()).nullable(),
          })
          .nullable(),
        indexer: z
          .object({
            stats: z.record(z.string(), z.unknown()),
            supply: z.record(z.string(), z.unknown()).nullable(),
          })
          .nullable(),
        warnings: z.array(z.string()).optional(),
      },
      annotations: {
        title: 'Get Live Chain Status',
        ...READONLY_NETWORK_ANNOTATIONS,
      },
    },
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

      const height = Number(rpcChain?.blocks ?? indexerStats?.totalBlocks ?? 0);
      const rewardSat = calculateBlockRewardSatoshis(height);
      const blocksUntilNextHalving = HALVING_INTERVAL_BLOCKS - (height % HALVING_INTERVAL_BLOCKS);

      const payload: Record<string, unknown> = {
        connected: Boolean(rpcChain || indexerStats),
        source:
          rpcChain && indexerStats
            ? 'node_rpc+indexer'
            : rpcChain
              ? 'node_rpc'
              : indexerStats
                ? 'indexer'
                : 'offline',
        height,
        currentBlockRewardSatoshis: rewardSat.toString(),
        blocksUntilNextHalving,
        maxSupplySatoshis: MAX_SUPPLY_SATOSHIS.toString(),
        nodeRpc: rpcChain ? { blockchain: rpcChain, mining: rpcMining, mempool: rpcMempool } : null,
        indexer: indexerStats ? { stats: indexerStats, supply: indexerSupply } : null,
      };
      if (errors.length > 0) {
        payload.warnings = errors;
      }
      return okResult(payload);
    }
  );

  server.registerTool(
    'get_block',
    {
      title: 'Get Block by Height or Hash',
      description:
        'Fetch a Supernova block by height (non-negative integer) or block hash (64-char SHA-256 or 128-char SHA3-512 hex).',
      inputSchema: {
        identifier: z.union([z.number().int().min(0), z.string().min(1)]).describe('Block height or block hash'),
      },
      outputSchema: {
        source: z.enum(['indexer', 'node_rpc']),
        fallbackReason: z.string().optional(),
        block: z.record(z.string(), z.unknown()),
      },
      annotations: {
        title: 'Get Block by Height or Hash',
        ...READONLY_NETWORK_ANNOTATIONS,
      },
    },
    async ({ identifier }) => {
      const idStr = String(identifier).trim();
      const isHeight = /^\d+$/.test(idStr);
      if (!isHeight && !isValidHash(idStr)) {
        return errorResult(
          'Block identifier must be a non-negative integer height or a 64/128-char hex block hash.',
          'Pass a height like 0 or 12345, or a 64-hex / 128-hex block hash.'
        );
      }

      try {
        const blockPath = isHeight
          ? `/api/blocks/${encodeURIComponent(idStr)}`
          : `/api/blocks/hash/${encodeURIComponent(idStr.toLowerCase())}`;
        const block = await indexer.get<Record<string, unknown>>(blockPath);
        return okResult({ source: 'indexer', block });
      } catch (indexerErr) {
        try {
          const hash = isHeight ? await rpc.call<string>('getblockhash', [Number(idStr)]) : idStr.toLowerCase();
          const block = await rpc.call<Record<string, unknown>>('getblock', [hash, 2]);
          return okResult({
            source: 'node_rpc',
            fallbackReason: indexerErr instanceof Error ? indexerErr.message : String(indexerErr),
            block,
          });
        } catch (rpcErr) {
          return errorResult(
            rpcErr,
            'Verify SUPERNOVA_INDEXER_URL or SUPERNOVA_RPC_URL is reachable and the block exists.'
          );
        }
      }
    }
  );

  server.registerTool(
    'get_transaction',
    {
      title: 'Get Transaction & Decode PQ Descriptors',
      description:
        'Fetch a Supernova transaction by txid (64 or 128 hex chars) and automatically decode all output descriptor versions (v0 ML-DSA-65, v1 ML-DSA-87, v2 SLH-DSA Cold Vault, v3 Timelocked Recovery Vault).',
      inputSchema: {
        txid: z.string().describe('Transaction ID (64 or 128 hex characters)'),
      },
      outputSchema: {
        source: z.enum(['indexer', 'node_rpc']),
        transaction: z.record(z.string(), z.unknown()),
        decodedOutputs: z.array(
          z.object({
            outputIndex: z.unknown(),
            value: z.unknown(),
            address: z.unknown(),
            descriptor: DecodedDescriptorSchema.nullable(),
          })
        ),
      },
      annotations: {
        title: 'Get Transaction & Decode PQ Descriptors',
        ...READONLY_NETWORK_ANNOTATIONS,
      },
    },
    async ({ txid }) => {
      const cleanTxid = txid.trim().toLowerCase();
      if (!isValidHash(cleanTxid)) {
        return errorResult(
          'Invalid txid format. Expected 64 or 128 hexadecimal characters.',
          'Provide a valid 64-char SHA-256 or 128-char SHA3-512 hex txid.'
        );
      }

      let source: 'indexer' | 'node_rpc' = 'indexer';
      let tx: Record<string, unknown>;
      try {
        tx = await indexer.get<Record<string, unknown>>(`/api/transactions/${cleanTxid}`);
      } catch {
        try {
          source = 'node_rpc';
          tx = await rpc.call<Record<string, unknown>>('getrawtransaction', [cleanTxid, true]);
        } catch (rpcErr) {
          return errorResult(
            rpcErr,
            'Verify the transaction exists and SUPERNOVA_INDEXER_URL or SUPERNOVA_RPC_URL is reachable.'
          );
        }
      }

      const rawOutputs = Array.isArray(tx.outputs) ? tx.outputs : Array.isArray(tx.vout) ? tx.vout : [];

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

      return okResult({
        source,
        transaction: tx,
        decodedOutputs,
      });
    }
  );

  server.registerTool(
    'get_address_info',
    {
      title: 'Get Bech32m Address Info & UTXOs',
      description:
        'Query a Supernova Bech32m address (nova1... or tnova1...) for balance, UTXOs, and recent transactions via supernova-indexer.',
      inputSchema: {
        address: z.string().describe('Supernova Bech32m address (nova1... or tnova1...)'),
        includeUtxos: z.boolean().optional().default(true).describe('Whether to include unspent UTXOs'),
      },
      outputSchema: {
        address: z.string(),
        details: z.record(z.string(), z.unknown()),
        utxos: z.unknown().optional(),
      },
      annotations: {
        title: 'Get Bech32m Address Info & UTXOs',
        ...READONLY_NETWORK_ANNOTATIONS,
      },
    },
    async ({ address, includeUtxos }) => {
      const clean = address.trim();
      if (!isValidSupernovaAddress(clean)) {
        return errorResult(
          'Invalid Supernova Bech32m address (expected nova1.../tnova1..., 42-93 characters).',
          'Mainnet addresses start with "nova1" and testnet addresses start with "tnova1".'
        );
      }

      try {
        const details = await indexer.get<Record<string, unknown>>(`/api/addresses/${encodeURIComponent(clean)}`);
        const payload: Record<string, unknown> = { address: clean, details };
        if (includeUtxos) {
          payload.utxos = await indexer.get(`/api/addresses/${encodeURIComponent(clean)}/utxos`).catch(() => null);
        }
        return okResult(payload);
      } catch (err) {
        return errorResult(err, 'Verify SUPERNOVA_INDEXER_URL is reachable and the address has on-chain activity.');
      }
    }
  );

  server.registerTool(
    'inspect_recovery_vault',
    {
      title: 'Inspect v3 Timelocked Recovery Vault',
      description:
        'Decode a v3 Timelocked Recovery Vault scriptPubKey hex and evaluate whether HotTimelockedSpend (ML-DSA) or 0-delay RecoverySweep (SLH-DSA-SHAKE-256s) is eligible at the given block height.',
      inputSchema: {
        scriptPubKeyHex: z.string().describe('38-byte v3 vault scriptPubKey hex (76 hex chars starting with 0324)'),
        confirmHeight: z.number().int().min(0).describe('Block height at which the vault UTXO confirmed'),
        currentHeight: z.number().int().min(0).describe('Current chain tip height'),
      },
      outputSchema: {
        validV3Vault: z.boolean(),
        delayBlocks: z.number(),
        estimatedDelayHours: z.number(),
        commitmentHex: z.string(),
        confirmHeight: z.number(),
        currentHeight: z.number(),
        hotUnlockHeight: z.number(),
        blocksUntilHotSpend: z.number(),
        hotSpendAllowedNow: z.boolean(),
        recoverySweepAllowedNow: z.boolean(),
        formalInvariant: z.string(),
        summary: z.string(),
      },
      annotations: {
        title: 'Inspect v3 Timelocked Recovery Vault',
        ...READONLY_LOCAL_ANNOTATIONS,
      },
    },
    async ({ scriptPubKeyHex, confirmHeight, currentHeight }) => {
      try {
        const report = inspectRecoveryVault(scriptPubKeyHex, confirmHeight, currentHeight);
        return okResult(report as unknown as Record<string, unknown>);
      } catch (err) {
        return errorResult(
          err,
          'A valid v3 Recovery Vault scriptPubKey is 38 bytes (76 hex chars) starting with 0324 followed by 4-byte LE delay_blocks and a 32-byte commitment.'
        );
      }
    }
  );

  server.registerTool(
    'quote_btc_to_nova_swap',
    {
      title: 'Plan Trustless BTC → SNV Atomic Swap',
      description:
        'Plan a trustless, non-custodial 1-Click BTC -> SNV HTLC atomic swap with asymmetric timelocks, hashlock scheme, and step-by-step settlement verification.',
      inputSchema: {
        btcAmount: z.number().positive().describe('Amount of BTC to swap into SNV'),
        novaPerBtcRate: z.number().positive().describe('Agreed SNV per 1 BTC exchange rate'),
        routerSpreadBps: z.number().min(0).max(500).optional().describe('Maker spread in basis points (default 25 = 0.25%)'),
        btcLockHours: z
          .number()
          .min(6)
          .max(168)
          .optional()
          .describe('Bitcoin HTLC refund timelock in hours (default 24h; SNV lock = half)'),
      },
      outputSchema: {
        direction: z.literal('BTC_TO_NOVA'),
        btcAmount: z.number(),
        novaPerBtcRate: z.number(),
        grossNovaAmount: z.number(),
        routerSpreadBps: z.number(),
        estimatedNetNovaAmount: z.number(),
        hashAlgorithm: z.string(),
        timelocks: z.object({
          btcUserLockBlocks: z.number(),
          btcUserLockHoursApprox: z.number(),
          novaMakerLockBlocks: z.number(),
          novaMakerLockHoursApprox: z.number(),
          safetyMarginHoursApprox: z.number(),
        }),
        custodialRisk: z.string(),
        executionSteps: z.array(z.string()),
      },
      annotations: {
        title: 'Plan Trustless BTC → SNV Atomic Swap',
        ...READONLY_LOCAL_ANNOTATIONS,
      },
    },
    async (args) => {
      try {
        const plan = planBtcToNovaAtomicSwap(args);
        return okResult(plan as unknown as Record<string, unknown>);
      } catch (err) {
        return errorResult(err, 'Provide positive btcAmount and novaPerBtcRate, spread 0-500 bps, and lock 6-168 hours.');
      }
    }
  );

  server.registerTool(
    'get_network_health',
    {
      title: 'Get Network & Peer Health',
      description: 'Inspect Supernova P2P peers, node sync state, and multi-node indexer network health.',
      inputSchema: {},
      outputSchema: {
        nodeRpcUrl: z.string(),
        indexerUrl: z.string(),
        nodeNetwork: z.unknown(),
        peers: z.unknown(),
        indexerHealth: z.unknown(),
        indexerNetwork: z.unknown(),
      },
      annotations: {
        title: 'Get Network & Peer Health',
        ...READONLY_NETWORK_ANNOTATIONS,
      },
    },
    async () => {
      const [nodeNet, peers, indexerHealth, indexerNetwork] = await Promise.all([
        rpc.call('getnetworkinfo').catch((e) => ({ error: e instanceof Error ? e.message : String(e) })),
        rpc.call('getpeerinfo').catch((e) => ({ error: e instanceof Error ? e.message : String(e) })),
        indexer.get('/health').catch((e) => ({ error: e instanceof Error ? e.message : String(e) })),
        indexer.get('/api/network/health').catch((e) => ({ error: e instanceof Error ? e.message : String(e) })),
      ]);

      return okResult({
        nodeRpcUrl: cfg.nodeRpcUrl,
        indexerUrl: cfg.indexerUrl,
        nodeNetwork: nodeNet,
        peers,
        indexerHealth,
        indexerNetwork,
      });
    }
  );

  server.registerTool(
    'check_miner_readiness',
    {
      title: 'Check Local Node & Miner Readiness',
      description:
        'Inspect local host hardware (CPU cores, RAM, OS/arch) and optional local Supernova node RPC connectivity to verify readiness to run supernova-node and supernova-miner.',
      inputSchema: {
        checkLocalNodeRpc: z.boolean().optional().default(true).describe('Ping local node getmininginfo RPC'),
      },
      outputSchema: {
        hardware: z.object({
          platform: z.string(),
          arch: z.string(),
          cpuModel: z.string(),
          logicalCores: z.number(),
          recommendedMiningThreads: z.number(),
          totalMemoryGb: z.number(),
          freeMemoryGb: z.number(),
          nodeMinimumMet: z.boolean(),
          minerMinimumMet: z.boolean(),
          recommendations: z.array(z.string()),
        }),
        localNode: z.object({
          rpcUrl: z.string(),
          reachable: z.boolean(),
          miningInfo: z.unknown(),
          error: z.string().optional(),
        }),
      },
      annotations: {
        title: 'Check Local Node & Miner Readiness',
        ...READONLY_LOCAL_ANNOTATIONS,
      },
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

      const localNode: Record<string, unknown> = {
        rpcUrl: cfg.nodeRpcUrl,
        reachable: nodeReachable,
        miningInfo: nodeMiningInfo,
      };
      if (nodeError) {
        localNode.error = nodeError;
      }

      return okResult({
        hardware,
        localNode,
      });
    }
  );

  server.registerTool(
    'generate_node_config',
    {
      title: 'Generate Hardened node.toml Config',
      description:
        'Generate a validated, production-hardened node.toml configuration and launch command for running a Supernova mainnet or testnet node.',
      inputSchema: {
        network: z.enum(['mainnet', 'testnet']).default('testnet'),
        dataDir: z.string().optional().describe('Data directory path'),
        p2pPort: z.number().int().min(1).max(65535).optional(),
        rpcPort: z.number().int().min(1).max(65535).optional(),
        rpcBindAddress: z.string().optional().default('127.0.0.1'),
        pruneWitnesses: z
          .boolean()
          .optional()
          .default(false)
          .describe('Enable SegWit archival witness pruning (>80% disk savings)'),
        enableHybridPqP2p: z
          .boolean()
          .optional()
          .default(true)
          .describe('Enable the hybrid X25519 + ML-KEM-1024 (NIST Level 5) handshake between peers. P2P traffic is encrypted with Noise XX (X25519) in v1.0'),
        maxPeers: z.number().int().min(4).max(512).optional().default(64),
      },
      outputSchema: GeneratedConfigOutputSchema.shape,
      annotations: {
        title: 'Generate Hardened node.toml Config',
        ...READONLY_LOCAL_ANNOTATIONS,
      },
    },
    async (args) => {
      try {
        const bundle = generateNodeConfig(args);
        return okResult(bundle as unknown as Record<string, unknown>);
      } catch (err) {
        return errorResult(err, 'Check port ranges (1-65535), maxPeers (4-512), and path formatting.');
      }
    }
  );

  server.registerTool(
    'generate_miner_config',
    {
      title: 'Generate Non-Custodial miner.toml Config',
      description:
        'Generate a validated non-custodial miner.toml and CLI command for supernova-miner using a user-supplied Bech32m payout address (never touches private keys).',
      inputSchema: {
        network: z.enum(['mainnet', 'testnet']).default('testnet'),
        payoutAddress: z
          .string()
          .describe('Bech32m coinbase payout address (nova1... for mainnet, tnova1... for testnet)'),
        nodeRpcUrl: z.string().optional().describe('Local Supernova node JSON-RPC URL'),
        threads: z
          .number()
          .int()
          .min(1)
          .max(256)
          .optional()
          .describe('CPU mining thread count (defaults to hardware-safe auto-tune)'),
        voluntaryGreenRecEnabled: z
          .boolean()
          .optional()
          .default(false)
          .describe('Enable optional voluntary green REC telemetry'),
        regionCode: z.string().optional().describe('Optional grid region code for voluntary carbon telemetry'),
      },
      outputSchema: GeneratedConfigOutputSchema.shape,
      annotations: {
        title: 'Generate Non-Custodial miner.toml Config',
        ...READONLY_LOCAL_ANNOTATIONS,
      },
    },
    async (args) => {
      try {
        const bundle = generateMinerConfig(args);
        return okResult(bundle as unknown as Record<string, unknown>);
      } catch (err) {
        return errorResult(
          err,
          'Ensure payoutAddress uses the matching network prefix ("nova1..." for mainnet, "tnova1..." for testnet) and is 42-93 characters.'
        );
      }
    }
  );

  server.registerTool(
    'get_formal_verification_status',
    {
      title: 'Get TLA+ Formal Verification Status',
      description:
        'Inspect Supernova formal verification coverage from specs/registry.json (cataloged state machines, everystate TLA+ specs, broken-mutation proofs, and trace conformance).',
      inputSchema: {},
      outputSchema: {
        registryPath: z.string(),
        found: z.boolean(),
        summary: z.record(z.string(), z.unknown()).optional(),
        verifiedSpecs: z
          .array(
            z.object({
              id: z.string(),
              name: z.string(),
              specFile: z.string(),
              brokenConfig: z.string(),
              traceFile: z.string().optional(),
              invariants: z.array(z.string()),
            })
          )
          .optional(),
        verifyCommand: z.string(),
      },
      annotations: {
        title: 'Get TLA+ Formal Verification Status',
        ...READONLY_LOCAL_ANNOTATIONS,
      },
    },
    async () => okResult(readFormalVerificationStatus(options.repoRoot) as unknown as Record<string, unknown>)
  );

  return server;
}
