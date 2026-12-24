import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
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
  isPrivateHost,
  readFormalVerificationStatus,
} from '../src/ops.js';
import { createSupernovaMcpServer } from '../src/server.js';
import { startStatelessHttpServer } from '../src/http.js';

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

describe('BTC -> SNV atomic swap planner', () => {
  it('enforces asymmetric timelocks and computes net SNV output', () => {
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
  it('blocks SSRF metadata hosts (IPv4/IPv6/mapped), userinfo, non-HTTP protocols, and mutating RPC methods', async () => {
    assert.throws(() => assertSafeHttpUrl('file:///etc/passwd', 'test'), /http:\/\/ or https:\/\//);
    assert.throws(() => assertSafeHttpUrl('http://169.254.169.254/latest/meta-data', 'test'), /blocked/);
    assert.throws(() => assertSafeHttpUrl('http://[::ffff:169.254.169.254]/latest/meta-data', 'test'), /blocked/);
    assert.throws(() => assertSafeHttpUrl('http://[fd00:ec2::254]/latest/meta-data', 'test'), /blocked/);
    assert.throws(() => assertSafeHttpUrl('http://[fd20:ce::254]/computeMetadata/v1/', 'test'), /blocked/);
    assert.throws(() => assertSafeHttpUrl('http://[fe80::1]/', 'test'), /blocked/);
    assert.throws(() => assertSafeHttpUrl('http://user:pass@127.0.0.1:8332', 'test'), /credentials\/userinfo/);

    const client = new SupernovaRpcClient('http://127.0.0.1:8332');
    await assert.rejects(
      () => client.call('sendtoaddress', ['nova1...', 1]),
      /blocked by supernova-mcp read-only security policy/
    );
  });

  it('blocks metadata hosts in every spelling that reaches the same machine', () => {
    const blocked = [
      // Trailing dots name the DNS root and resolve to the same host.
      'metadata.google.internal.',
      'metadata.google.internal...',
      'METADATA.google.internal.',
      'metadata.goog.',
      'metadata.',
      'instance-data.',
      '169.254.169.254.',
      '169.254.169.254..',
      // Hexadecimal, octal, decimal and short IPv4 forms.
      '0xa9.0xfe.0xa9.0xfe',
      '0xa9fea9fe',
      '0251.0376.0251.0376',
      '2852039166',
      '169.254.43518',
      '100.100.25800',
      '0',
      // IPv6 forms that carry an IPv4 address.
      '[::ffff:169.254.169.254]',
      '[::ffff:a9fe:a9fe]',
      '[::ffff:0:169.254.169.254]',
      '[::169.254.169.254]',
      '[::a9fe:a9fe]',
      '[0:0:0:0:0:0:a9fe:a9fe]',
      '[64:ff9b::169.254.169.254]',
      '[::100.100.100.200]',
      '[::ffff:100.100.100.200]',
      '[::ffff:0.0.0.0]',
      '[::]',
    ];
    for (const host of blocked) {
      assert.throws(() => assertSafeHttpUrl(`http://${host}/latest/meta-data`, 'test'), /blocked/, host);
      assert.throws(() => new SupernovaRpcClient(`http://${host}/`), /blocked/, host);
    }

    const allowed = [
      '127.0.0.1:8332',
      'localhost:8332',
      '[::1]:8332',
      '[2001:db8::a9fe:a9fe]:8332',
      '[::ffff:10.0.0.5]:8332',
      '100.100.100.201:8332',
      'node.example.org.',
      'metadata.example.org',
    ];
    for (const host of allowed) {
      assert.doesNotThrow(() => assertSafeHttpUrl(`http://${host}/`, 'test'), host);
    }
  });

  it('accepts only real host names as private hosts', () => {
    for (const host of ['node', 'node-1', 'node.lan', 'node.internal', '10.0.0.5', '192.168.1.9', '[fd12::1]']) {
      assert.equal(isPrivateHost(host), true, host);
    }
    for (const host of ['supernova_node', '_', 'a_b', '_dmarc', 'evil_host.example.org', 'rpc.example.org', '203.0.113.7']) {
      assert.equal(isPrivateHost(host), false, host);
    }
    const payoutAddress = 'nova1' + 'q'.repeat(55);
    assert.throws(() =>
      generateMinerConfig({ network: 'mainnet', payoutAddress, nodeRpcUrl: 'http://supernova_node:8332' })
    );
    assert.throws(
      () =>
        generateMinerConfig({
          network: 'mainnet',
          payoutAddress,
          nodeRpcUrl: 'http://metadata.google.internal.',
        }),
      /blocked/
    );
  });

  it('keeps the API key out of the miner command line', () => {
    const miner = generateMinerConfig({ network: 'mainnet', payoutAddress: 'nova1' + 'q'.repeat(55), threads: 4 });
    assert.doesNotMatch(miner.launchCommand, /api-key|SUPERNOVA_API_KEY/);
    assert.match(miner.securityNotes.join(' '), /export SUPERNOVA_API_KEY/);

    // The miner must read the key from the environment for this to work.
    const source = fs.readFileSync(path.resolve(process.cwd(), '../miner/src/main.rs'), 'utf8');
    assert.match(source, /env = "SUPERNOVA_API_KEY"[^\]]*\)\]\s*api_key:/);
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
    assert.throws(
      () =>
        generateMinerConfig({
          network: 'mainnet',
          payoutAddress: mainnetAddr,
          nodeRpcUrl: 'http://127.0.0.1:8332/$(whoami)',
        }),
      /plain origin URL/
    );

    const miner = generateMinerConfig({ network: 'mainnet', payoutAddress: mainnetAddr, threads: 4 });
    assert.match(miner.toml, /coinbase_address = "nova1q+/);
    assert.match(miner.toml, /threads = 4/);
    assert.match(miner.launchCommand, /--rpc-url 'http:\/\/127\.0\.0\.1:8332'/);
    assert.match(miner.launchCommand, /--threads 4/);

    const node = generateNodeConfig({ network: 'mainnet' });
    assert.match(node.toml, /\[node\]/);
    assert.match(node.toml, /enable_quantum_security = true/);
    assert.match(node.toml, /db_path = "\.\/data"/);
    assert.match(node.toml, /\[api\]/);
    assert.match(node.toml, /enable_auth = true/);
    assert.match(node.launchCommand, /--config node\.mainnet\.toml/);

    const hw = inspectLocalHardware();
    assert.ok(hw.logicalCores >= 1);
    assert.ok(hw.recommendedMiningThreads >= 1);
  });

  it('generates a node config that cannot start with a publicly known API key', () => {
    // The node refuses any key that contains one of these markers (node/src/api/server.rs).
    const source = fs.readFileSync(path.resolve(process.cwd(), '../node/src/api/server.rs'), 'utf8');
    const list = /PLACEHOLDER_KEY_MARKERS: &\[&str\] = &\[([^\]]*)\]/.exec(source);
    assert.ok(list);
    const markers = [...list[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
    for (const network of ['mainnet', 'testnet'] as const) {
      const key = /api_keys = \["([^"]*)"\]/.exec(generateNodeConfig({ network }).toml)?.[1].toLowerCase();
      assert.ok(key && markers.some((marker) => key.includes(marker)), `node would accept "${key}"`);
    }
  });

  it('never sends the API key in the clear to a public host', () => {
    const payoutAddress = 'nova1' + 'q'.repeat(55);
    const generate = (nodeRpcUrl: string) =>
      generateMinerConfig({ network: 'mainnet', payoutAddress, nodeRpcUrl });
    for (const url of ['http://rpc.attacker.example:8332', 'http://203.0.113.7:8332', 'http://[2001:db8::1]:8332']) {
      assert.throws(() => generate(url), /https/, url);
    }
    for (const url of ['http://127.0.0.1:8332', 'http://localhost:8332', 'http://10.0.0.5:8332', 'http://192.168.1.9:8332', 'https://rpc.example.org']) {
      assert.ok(generate(url).launchCommand.includes(url), url);
    }
    assert.match(generate('https://rpc.example.org').securityNotes.join(' '), /API key/);
    assert.doesNotMatch(generate('http://127.0.0.1:8332').securityNotes.join(' '), /API key is sent/);
  });

  it('reads Supernova formal verification registry cleanly', () => {
    const repoRoot = path.resolve(process.cwd(), '..');
    const fv = readFormalVerificationStatus(repoRoot);
    assert.equal(fv.found, true);
    assert.ok((fv.verifiedSpecs?.length ?? 0) >= 14);
    assert.ok(fv.verifiedSpecs?.every((spec) => spec.name));
    assert.ok((fv.verifiedSpecs?.filter((spec) => spec.brokenConfigs.length > 0).length ?? 0) >= 14);
  });
});

describe('Cross-language Rust wire conformance vectors (specs/conformance_vectors.json)', () => {
  const DOMAIN_TAG_BYTES: Record<string, string> = {
    TxSighash: 'supernova.domain.tx_sighash.v1\0',
    VaultV3Commitment: 'supernova.domain.vault_v3_commitment.v1\0',
  };

  function domainHash32Hex(tag: string, partsUtf8: string[]): string {
    const tagStr = DOMAIN_TAG_BYTES[tag];
    assert.ok(tagStr, `Unknown domain tag: ${tag}`);
    const hasher = crypto.createHash('sha3-512');
    const writeLen = (len: number): void => {
      const lenBuf = Buffer.alloc(8);
      lenBuf.writeBigUInt64LE(BigInt(len));
      hasher.update(lenBuf);
    };
    const tagBuf = Buffer.from(tagStr, 'utf8');
    writeLen(tagBuf.length);
    hasher.update(tagBuf);
    for (const part of partsUtf8) {
      const partBuf = Buffer.from(part, 'utf8');
      writeLen(partBuf.length);
      hasher.update(partBuf);
    }
    writeLen(partsUtf8.length);
    return hasher.digest().subarray(0, 32).toString('hex');
  }

  it('matches Rust emission, domain hashing, descriptors, HeaderMMR, and capability vectors bit-for-bit', () => {
    const vectorsPath = path.resolve(process.cwd(), '..', 'specs', 'conformance_vectors.json');
    const vectors = JSON.parse(fs.readFileSync(vectorsPath, 'utf8')) as {
      schema_version: number;
      protocol: string;
      novas_per_nova: number;
      treasury_allocation_percent: number;
      emission_vectors: Array<{ height: number; subsidy_satoshis: number }>;
      domain_hash_vectors: Array<{ tag: string; parts_utf8: string[]; digest_32_hex: string }>;
      descriptor_vectors: Array<{
        version: number;
        label: string;
        delay_blocks: number | null;
        script_pubkey_hex: string;
      }>;
      header_mmr_vector: {
        leaf_count: number;
        total_work: string;
        mmr_root_hex: string;
        flyclient_sample_heights: number[];
      };
      capability_vectors: Array<{
        network: string;
        genesis_hash_hex: string;
        manifest_digest_hex: string;
        active_versions: number[];
        disabled_versions: number[];
      }>;
    };

    assert.equal(vectors.schema_version, 1);
    assert.equal(vectors.protocol, 'supernova-l1-pqc');
    assert.equal(vectors.novas_per_nova, 100_000_000);
    assert.equal(vectors.treasury_allocation_percent, 0);

    // 1. Monetary emission schedule parity (Rust vs TypeScript)
    for (const ev of vectors.emission_vectors) {
      assert.equal(
        calculateBlockRewardSatoshis(ev.height),
        BigInt(ev.subsidy_satoshis),
        `Emission mismatch at height ${ev.height}`
      );
    }

    // 2. Domain-separated SHA3-512 bit-for-bit parity & anti-aliasing
    assert.ok(vectors.domain_hash_vectors.length >= 3);
    for (const dv of vectors.domain_hash_vectors) {
      assert.equal(
        domainHash32Hex(dv.tag, dv.parts_utf8),
        dv.digest_32_hex,
        `DomainHasher mismatch for ${dv.tag} ${JSON.stringify(dv.parts_utf8)}`
      );
    }
    assert.notEqual(
      vectors.domain_hash_vectors[0].digest_32_hex,
      vectors.domain_hash_vectors[1].digest_32_hex
    );

    // 3. Output descriptor wire encoding parity (v0-v3)
    for (const desc of vectors.descriptor_vectors) {
      const decoded = decodeOutputDescriptor(desc.script_pubkey_hex);
      assert.equal(decoded.isVersionedDescriptor, true);
      assert.equal(decoded.version, desc.version);
      assert.equal(decoded.schemeLabel, desc.label);
      if (desc.delay_blocks !== null) {
        assert.equal(decoded.vault?.delayBlocks, desc.delay_blocks);
      }
    }

    // 4. Header MMR + FlyClient sample vector sanity
    assert.equal(vectors.header_mmr_vector.leaf_count, 16);
    assert.equal(vectors.header_mmr_vector.mmr_root_hex.length, 64);
    assert.equal(vectors.header_mmr_vector.flyclient_sample_heights.length, 8);
    assert.equal(
      vectors.header_mmr_vector.flyclient_sample_heights[
        vectors.header_mmr_vector.flyclient_sample_heights.length - 1
      ],
      15
    );

    // 5. Consensus capability manifest fail-closed invariants
    assert.equal(vectors.capability_vectors.length, 2);
    assert.notEqual(
      vectors.capability_vectors[0].manifest_digest_hex,
      vectors.capability_vectors[1].manifest_digest_hex
    );
    for (const cap of vectors.capability_vectors) {
      assert.deepEqual(cap.active_versions, [0, 1, 2, 3]);
      assert.deepEqual(cap.disabled_versions, [4]);
    }
  });
});

describe('MCP 2026-07-28 compliance over InMemoryTransport', () => {
  it('registers 12 annotated/schema-bound tools, 3 resources, 3 prompts, structuredContent, and isError handling', async () => {
    const mockHttp = http.createServer((req, res) => {
      res.setHeader('Content-Type', 'application/json');
      if (req.method === 'POST') {
        let body = '';
        req.on('data', (chunk) => {
          body += chunk;
        });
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
      const client = new Client({ name: 'test-client', version: '1.1.0' });
      await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);

      // 1. Verify all 12 tools declare annotations + outputSchema
      const tools = await client.listTools();
      assert.equal(tools.tools.length, 12);
      for (const t of tools.tools) {
        assert.equal(t.annotations?.readOnlyHint, true, `Tool ${t.name} must declare readOnlyHint=true`);
        assert.equal(t.annotations?.destructiveHint, false, `Tool ${t.name} must declare destructiveHint=false`);
        assert.equal(t.annotations?.idempotentHint, true, `Tool ${t.name} must declare idempotentHint=true`);
        assert.ok(t.outputSchema, `Tool ${t.name} must declare outputSchema`);
      }

      // 2. Verify all 3 resources
      const resources = await client.listResources();
      assert.equal(resources.resources.length, 3);

      // 3. Verify all 3 prompts
      const prompts = await client.listPrompts();
      assert.equal(prompts.prompts.length, 3);
      const minerPrompt = await client.getPrompt({
        name: 'setup_supernova_miner',
        arguments: { network: 'mainnet' },
      });
      assert.equal(minerPrompt.messages.length, 1);
      assert.match(String((minerPrompt.messages[0].content as { text: string }).text), /check_miner_readiness/);

      // 4. Verify structuredContent alongside text content on live calls
      const chainRes = await client.callTool({ name: 'get_chain_status', arguments: {} });
      assert.notEqual(chainRes.isError, true);
      const chainStructured = chainRes.structuredContent as Record<string, unknown>;
      assert.equal(chainStructured.connected, true);
      assert.equal(chainStructured.source, 'node_rpc+indexer');
      assert.equal(chainStructured.height, 12345);

      const vaultRes = await client.callTool({
        name: 'inspect_recovery_vault',
        arguments: {
          scriptPubKeyHex: buildV3VaultHex(576),
          confirmHeight: 1000,
          currentHeight: 1200,
        },
      });
      const vaultStructured = vaultRes.structuredContent as Record<string, unknown>;
      assert.equal(vaultStructured.hotSpendAllowedNow, false);
      assert.equal(vaultStructured.blocksUntilHotSpend, 376);
      assert.equal(vaultStructured.recoverySweepAllowedNow, true);

      // 5. Verify spec-compliant isError: true on actionable user input mistakes
      const badMinerRes = await client.callTool({
        name: 'generate_miner_config',
        arguments: {
          network: 'mainnet',
          payoutAddress: 'tnova1' + 'q'.repeat(50),
        },
      });
      assert.equal(badMinerRes.isError, true);
      assert.match((badMinerRes.content as Array<{ text: string }>)[0].text, /Refusing to use a testnet address/);

      const fvRes = await client.callTool({ name: 'get_formal_verification_status', arguments: {} });
      const fvStructured = fvRes.structuredContent as Record<string, unknown>;
      assert.equal(fvStructured.found, true);

      await client.close();
      await server.close();
    } finally {
      await new Promise<void>((resolve) => mockHttp.close(() => resolve()));
    }
  });
});

describe('Stateless Streamable HTTP transport (2026-07-28 spec)', () => {
  it('serves POST /mcp statelessly, exposes /health, and enforces Origin & Bearer auth', async () => {
    const started = await startStatelessHttpServer({
      host: '127.0.0.1',
      port: 0,
      authToken: 'secret-test-token',
      repoRoot: path.resolve(process.cwd(), '..'),
    });

    const base = `http://${started.host}:${started.port}`;

    try {
      // Health check works without auth
      const healthRes = await fetch(`${base}/health`);
      assert.equal(healthRes.status, 200);
      const healthJson = (await healthRes.json()) as Record<string, unknown>;
      assert.equal(healthJson.transport, 'streamable-http-stateless');
      assert.equal(healthJson.mcpSpec, '2026-07-28');

      // Blocks untrusted cross-origin browser requests (DNS rebinding / CSRF defense)
      const badOriginRes = await fetch(`${base}/mcp`, {
        method: 'POST',
        headers: {
          Origin: 'https://evil.example',
          Authorization: 'Bearer secret-test-token',
          'Content-Type': 'application/json',
          Accept: 'application/json, text/event-stream',
        },
        body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' }),
      });
      assert.equal(badOriginRes.status, 403);

      // Enforces Bearer token when configured
      const unauthRes = await fetch(`${base}/mcp`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Accept: 'application/json, text/event-stream',
        },
        body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' }),
      });
      assert.equal(unauthRes.status, 401);

      // Rejects GET /mcp with 405 in stateless mode
      const getRes = await fetch(`${base}/mcp`, {
        method: 'GET',
        headers: { Authorization: 'Bearer secret-test-token' },
      });
      assert.equal(getRes.status, 405);

      // Stateless JSON-RPC tool invocation succeeds with zero Mcp-Session-Id header
      const callRes = await fetch(`${base}/mcp`, {
        method: 'POST',
        headers: {
          Authorization: 'Bearer secret-test-token',
          'Content-Type': 'application/json',
          Accept: 'application/json, text/event-stream',
        },
        body: JSON.stringify({
          jsonrpc: '2.0',
          id: 42,
          method: 'tools/call',
          params: {
            name: 'get_protocol_specs',
            arguments: {},
          },
        }),
      });
      assert.equal(callRes.status, 200);
      assert.equal(callRes.headers.get('mcp-session-id'), null);
      const rpcJson = (await callRes.json()) as {
        result: { structuredContent: { ticker: string; monetary: { maxSupplyNova: number } } };
      };
      assert.equal(rpcJson.result.structuredContent.ticker, 'SNV');
      assert.equal(rpcJson.result.structuredContent.monetary.maxSupplyNova, 42_000_000);
      // Blocks untrusted Host headers (DNS-rebinding defense) without crashing
      const badHostStatus = await new Promise<number>((resolve, reject) => {
        const req = http.request(
          {
            hostname: started.host,
            port: started.port,
            path: '/health',
            method: 'GET',
            headers: { Host: 'evil.example:3333' },
          },
          (res) => {
            res.resume();
            resolve(res.statusCode ?? 0);
          }
        );
        req.on('error', reject);
        req.end();
      });
      assert.equal(badHostStatus, 403);

      // Refuses non-loopback binding without authToken
      await assert.rejects(
        () => startStatelessHttpServer({ host: '0.0.0.0', port: 0 }),
        /without authToken/
      );
    } finally {
      await new Promise<void>((resolve) => started.server.close(() => resolve()));
    }
  });
});
