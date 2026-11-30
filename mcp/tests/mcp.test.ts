import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import {
  calculateBlockRewardSatoshis,
  decodeOutputDescriptor,
  inspectRecoveryVault,
  isValidSupernovaAddress,
  planBtcToNovaAtomicSwap,
} from '../src/protocol.js';
import { SupernovaRpcClient, assertSafeHttpUrl } from '../src/clients.js';
import {
  generateMinerConfig,
  generateNodeConfig,
  inspectLocalHardware,
  readFormalVerificationStatus,
} from '../src/ops.js';
import { createSupernovaMcpServer } from '../src/server.js';

function buildV3VaultHex(delayBlocks: number, commitmentByte = 0xab): string {
  const buf = Buffer.alloc(38);
  buf[0] = 0x03; // v3 Recovery Vault
  buf[1] = 0x24; // 36 bytes
  buf.writeUInt32LE(delayBlocks, 2);
  buf.fill(commitmentByte, 6, 38);
  return buf.toString('hex');
}

describe('Supernova output descriptors & v3 Recovery Vault math', () => {
  it('decodes v0, v1, v2, v3, reserved soft-fork, and legacy scripts accurately', () => {
    const prog32 = '11'.repeat(32);
    assert.equal(decodeOutputDescriptor(`0020${prog32}`).schemeLabel, 'v0_mldsa65');
    assert.equal(decodeOutputDescriptor(`0120${prog32}`).schemeLabel, 'v1_mldsa87');
    assert.equal(decodeOutputDescriptor(`0220${prog32}`).schemeLabel, 'v2_slhdsa256s_vault');

    const v3Hex = buildV3VaultHex(576); // ~24h at 150s blocks
    const v3 = decodeOutputDescriptor(v3Hex);
    assert.equal(v3.isVersionedDescriptor, true);
    assert.equal(v3.version, 3);
    assert.equal(v3.schemeLabel, 'v3_recovery_vault');
    assert.equal(v3.vault?.delayBlocks, 576);
    assert.equal(v3.vault?.estimatedDelayHours, 24);

    const v4 = decodeOutputDescriptor(`0410${'22'.repeat(16)}`);
    assert.equal(v4.schemeLabel, 'v4_reserved_softfork');

    const legacy = decodeOutputDescriptor('76a914deadbeef88ac');
    assert.equal(legacy.isVersionedDescriptor, false);
  });

  it('enforces HotNeverSpendsBeforeDelay and 0-delay RecoverySweep on v3 vaults', () => {
    const v3Hex = buildV3VaultHex(144);
    const locked = inspectRecoveryVault(v3Hex, 1000, 1143);
    assert.equal(locked.hotSpendAllowedNow, false);
    assert.equal(locked.blocksUntilHotSpend, 1);
    assert.equal(locked.recoverySweepAllowedNow, true);

    const unlocked = inspectRecoveryVault(v3Hex, 1000, 1144);
    assert.equal(unlocked.hotSpendAllowedNow, true);
    assert.equal(unlocked.blocksUntilHotSpend, 0);
    assert.equal(unlocked.recoverySweepAllowedNow, true);
  });

  it('computes canonical 420k-block halving schedule (42M cap)', () => {
    assert.equal(calculateBlockRewardSatoshis(0), 50_00000000n);
    assert.equal(calculateBlockRewardSatoshis(419_999), 50_00000000n);
    assert.equal(calculateBlockRewardSatoshis(420_000), 25_00000000n);
    assert.equal(calculateBlockRewardSatoshis(840_000), 12_50000000n);
  });
});

describe('BTC -> NOVA atomic swap planner', () => {
  it('enforces asymmetric timelocks and computes net NOVA output', () => {
    const plan = planBtcToNovaAtomicSwap({
      btcAmount: 1,
      novaPerBtcRate: 1000,
      routerSpreadBps: 25,
      btcLockHours: 24,
    });
    assert.equal(plan.grossNovaAmount, 1000);
    assert.equal(plan.estimatedNetNovaAmount, 997.5);
    assert.equal(plan.timelocks.btcUserLockBlocks, 144);
    assert.equal(plan.timelocks.novaMakerLockBlocks, 288); // 12h @ 150s
    assert.equal(plan.timelocks.safetyMarginHoursApprox, 12);
  });
});

describe('Security guards & config generators', () => {
  it('blocks SSRF metadata hosts, non-HTTP protocols, and mutating RPC methods', async () => {
    assert.throws(() => assertSafeHttpUrl('file:///etc/passwd', 'test'), /http:\/\/ or https:\/\//);
    assert.throws(() => assertSafeHttpUrl('http://169.254.169.254/latest/meta-data', 'test'), /blocked/);

    const client = new SupernovaRpcClient('http://127.0.0.1:8332');
    await assert.rejects(
      () => client.call('sendtoaddress', ['nova1...', 1]),
      /blocked by supernova-mcp read-only security policy/
    );
  });

  it('validates mainnet/testnet addresses and generates clean TOML configs', () => {
    const mainnetAddr = 'nova1' + 'q'.repeat(50);
    const testnetAddr = 'tnova1' + 'q'.repeat(50);
    assert.equal(isValidSupernovaAddress(mainnetAddr), true);
    assert.equal(isValidSupernovaAddress('bc1qshort'), false);

    assert.throws(
      () => generateMinerConfig({ network: 'mainnet', payoutAddress: testnetAddr }),
      /Refusing to use a testnet address/
    );
    assert.throws(
      () => generateMinerConfig({ network: 'testnet', payoutAddress: mainnetAddr }),
      /Refusing to use a mainnet address/
    );

    const miner = generateMinerConfig({ network: 'mainnet', payoutAddress: mainnetAddr, threads: 4 });
    assert.match(miner.toml, /coinbase_address = "nova1q+/);
    assert.match(miner.toml, /threads = 4/);

    const node = generateNodeConfig({ network: 'mainnet', pruneWitnesses: true });
    assert.match(node.toml, /enable_hybrid_pq_p2p = true/);
    assert.match(node.toml, /prune_witnesses = true/);

    const hw = inspectLocalHardware();
    assert.ok(hw.logicalCores >= 1);
    assert.ok(hw.recommendedMiningThreads >= 1);
  });

  it('reads Supernova formal verification registry cleanly', () => {
    const repoRoot = path.resolve(process.cwd(), '..');
    const fv = readFormalVerificationStatus(repoRoot);
    assert.equal(fv.found, true);
    assert.ok((fv.verifiedSpecs?.length ?? 0) >= 13);
  });
});

describe('End-to-end MCP server tools & resources over InMemoryTransport', () => {
  it('registers all 12 tools + 3 resources and serves live RPC & indexer queries', async () => {
    // Ephemeral mock HTTP server responding to both JSON-RPC and Indexer routes
    const mockHttp = http.createServer((req, res) => {
      res.setHeader('Content-Type', 'application/json');
      if (req.method === 'POST') {
        let body = '';
        req.on('data', (chunk) => { body += chunk; });
        req.on('end', () => {
          const parsed = JSON.parse(body);
          if (parsed.method === 'getblockchaininfo') {
            res.end(JSON.stringify({ jsonrpc: '2.0', id: parsed.id, result: { blocks: 12345, difficulty: 42.5 } }));
          } else if (parsed.method === 'getmininginfo') {
            res.end(JSON.stringify({ jsonrpc: '2.0', id: parsed.id, result: { networkhashps: 1_500_000 } }));
          } else if (parsed.method === 'getmempoolinfo') {
            res.end(JSON.stringify({ jsonrpc: '2.0', id: parsed.id, result: { size: 7 } }));
          } else {
            res.end(JSON.stringify({ jsonrpc: '2.0', id: parsed.id, result: {} }));
          }
        });
        return;
      }
      if (req.url === '/api/stats') {
        res.end(JSON.stringify({ totalBlocks: 12345, totalTransactions: 99000 }));
        return;
      }
      if (req.url === '/api/stats/supply') {
        res.end(JSON.stringify({ circulatingSupply: '61725000000000' }));
        return;
      }
      res.statusCode = 404;
      res.end(JSON.stringify({ error: 'Not found' }));
    });

    await new Promise<void>((resolve) => mockHttp.listen(0, '127.0.0.1', resolve));
    const addr = mockHttp.address();
    assert.ok(addr && typeof addr !== 'string');
    const baseUrl = `http://127.0.0.1:${addr.port}`;

    try {
      const server = createSupernovaMcpServer({
        config: {
          nodeRpcUrl: baseUrl,
          indexerUrl: baseUrl,
          timeoutMs: 3000,
        },
        repoRoot: path.resolve(process.cwd(), '..'),
      });

      const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
      const client = new Client({ name: 'test-client', version: '1.0.0' });
      await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);

      const tools = await client.listTools();
      assert.equal(tools.tools.length, 12);

      const resources = await client.listResources();
      assert.equal(resources.resources.length, 3);

      const chainRes = await client.callTool({ name: 'get_chain_status', arguments: {} });
      const chainText = (chainRes.content as Array<{ text: string }>)[0].text;
      const chainJson = JSON.parse(chainText);
      assert.equal(chainJson.connected, true);
      assert.equal(chainJson.source, 'node_rpc+indexer');
      assert.equal(chainJson.height, 12345);

      const vaultRes = await client.callTool({
        name: 'inspect_recovery_vault',
        arguments: {
          scriptPubKeyHex: buildV3VaultHex(576),
          confirmHeight: 1000,
          currentHeight: 1200,
        },
      });
      const vaultJson = JSON.parse((vaultRes.content as Array<{ text: string }>)[0].text);
      assert.equal(vaultJson.hotSpendAllowedNow, false);
      assert.equal(vaultJson.blocksUntilHotSpend, 376);
      assert.equal(vaultJson.recoverySweepAllowedNow, true);

      const fvRes = await client.callTool({ name: 'get_formal_verification_status', arguments: {} });
      const fvJson = JSON.parse((fvRes.content as Array<{ text: string }>)[0].text);
      assert.equal(fvJson.found, true);

      await client.close();
      await server.close();
    } finally {
      await new Promise<void>((resolve) => mockHttp.close(() => resolve()));
    }
  });
});
