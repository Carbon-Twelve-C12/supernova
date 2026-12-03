/**
 * Hardened read-only HTTP clients for Supernova Node JSON-RPC 2.0 and
 * `supernova-indexer` REST API.
 *
 * Security invariants:
 * - Blocks non-http(s) protocols and cloud metadata SSRF hosts.
 * - Uses `redirect: 'error'` so bearer tokens cannot leak across 3xx redirects.
 * - Bounds response payload size and enforces strict request timeouts.
 * - Never exposes or invokes custodial wallet signing RPCs.
 */

const BLOCKED_HOSTS = new Set([
  '169.254.169.254',
  '0.0.0.0',
  '::',
  'fd00:ec2::254',
  'metadata.google.internal',
  'metadata.goog',
  'metadata',
  'instance-data',
  '100.100.100.200',
]);

const MAX_RESPONSE_BYTES = 4 * 1024 * 1024; // 4 MiB ceiling

/**
 * Strictly allow-listed read-only JSON-RPC methods exposed through `supernova-mcp`.
 */
export const ALLOWED_READONLY_RPC_METHODS = new Set([
  'getinfo',
  'getblockchaininfo',
  'getblock',
  'getblockhash',
  'getbestblockhash',
  'getblockcount',
  'getdifficulty',
  'gettransaction',
  'getrawtransaction',
  'getmempoolinfo',
  'getrawmempool',
  'getnetworkinfo',
  'getpeerinfo',
  'getlocalpeerid',
  'getmininginfo',
  'getblocktemplate',
  'getenvironmentalmetrics',
  'getenvironmentalinfo',
  'getnetworkstats',
]);

export function assertSafeHttpUrl(rawUrl: string, label: string): URL {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    throw new Error(`Invalid ${label} URL: ${rawUrl}`);
  }

  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw new Error(`${label} URL must use http:// or https://`);
  }

  if (parsed.username || parsed.password) {
    throw new Error(`${label} URL must not embed credentials/userinfo`);
  }

  const rawHost = parsed.hostname.toLowerCase();
  const host =
    rawHost.startsWith('[') && rawHost.endsWith(']') ? rawHost.slice(1, -1) : rawHost;

  // Block IPv4/IPv6 cloud metadata, unspecified, link-local (fe80::/10, 169.254.0.0/16),
  // AWS IPv6 metadata (fd00:ec2::254), and IPv4-mapped IPv6 equivalents (::ffff:a9fe:*, ::ffff:169.254.*).
  const isIpv6LinkLocal = /^fe[89ab][0-9a-f]:/.test(host);
  const isIpv4MappedBlocked =
    host.startsWith('::ffff:169.254.') ||
    host.startsWith('::ffff:a9fe:') ||
    host === '::ffff:0.0.0.0' ||
    host === '::ffff:0:0' ||
    host.startsWith('::ffff:100.100.100.200') ||
    host === '::ffff:6464:64c8';

  if (
    BLOCKED_HOSTS.has(host) ||
    host.startsWith('169.254.') ||
    isIpv6LinkLocal ||
    isIpv4MappedBlocked
  ) {
    throw new Error(`${label} URL targets a blocked link-local/metadata address`);
  }

  return parsed;
}

async function readBoundedText(response: Response): Promise<string> {
  const contentLength = response.headers.get('content-length');
  if (contentLength && Number(contentLength) > MAX_RESPONSE_BYTES) {
    throw new Error(`Response exceeded ${MAX_RESPONSE_BYTES} byte safety limit`);
  }

  // SECURITY (W2-09): Stream-read with an incremental byte ceiling so chunked
  // responses without Content-Length cannot OOM the MCP server process.
  if (response.body) {
    const reader = response.body.getReader();
    const chunks: Uint8Array[] = [];
    let totalBytes = 0;
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        if (value) {
          totalBytes += value.byteLength;
          if (totalBytes > MAX_RESPONSE_BYTES) {
            await reader.cancel().catch(() => {});
            throw new Error(`Response body exceeded ${MAX_RESPONSE_BYTES} byte safety limit`);
          }
          chunks.push(value);
        }
      }
    } finally {
      reader.releaseLock();
    }
    return Buffer.concat(chunks.map((c) => Buffer.from(c.buffer, c.byteOffset, c.byteLength))).toString('utf8');
  }

  const text = await response.text();
  if (Buffer.byteLength(text, 'utf8') > MAX_RESPONSE_BYTES) {
    throw new Error(`Response body exceeded ${MAX_RESPONSE_BYTES} byte safety limit`);
  }
  return text;
}

export interface SupernovaClientConfig {
  nodeRpcUrl: string;
  nodeRpcToken?: string;
  indexerUrl: string;
  timeoutMs: number;
}

export function resolveClientConfig(env: NodeJS.ProcessEnv = process.env): SupernovaClientConfig {
  return {
    nodeRpcUrl: env.SUPERNOVA_RPC_URL?.trim() || 'http://127.0.0.1:8332',
    nodeRpcToken: env.SUPERNOVA_RPC_TOKEN?.trim() || undefined,
    indexerUrl: (env.SUPERNOVA_INDEXER_URL?.trim() || 'http://127.0.0.1:3001').replace(/\/+$/, ''),
    timeoutMs: Math.min(30_000, Math.max(1_000, Number(env.SUPERNOVA_TIMEOUT_MS) || 8_000)),
  };
}

export class SupernovaRpcClient {
  private requestId = 0;

  constructor(
    private readonly rpcUrl: string,
    private readonly bearerToken?: string,
    private readonly timeoutMs: number = 8_000
  ) {
    assertSafeHttpUrl(rpcUrl, 'SUPERNOVA_RPC_URL');
  }

  async call<T = unknown>(method: string, params: unknown[] = []): Promise<T> {
    if (!ALLOWED_READONLY_RPC_METHODS.has(method)) {
      throw new Error(
        `RPC method "${method}" is blocked by supernova-mcp read-only security policy`
      );
    }

    const headers: Record<string, string> = {
      'Content-Type': 'application/json',
    };
    if (this.bearerToken) {
      headers['Authorization'] = `Bearer ${this.bearerToken}`;
    }

    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), this.timeoutMs);

    try {
      const response = await fetch(this.rpcUrl, {
        method: 'POST',
        headers,
        body: JSON.stringify({
          jsonrpc: '2.0',
          id: ++this.requestId,
          method,
          params,
        }),
        redirect: 'error',
        signal: controller.signal,
      });

      const raw = await readBoundedText(response);
      if (!response.ok) {
        throw new Error(`Node RPC HTTP ${response.status}: ${raw.slice(0, 200)}`);
      }

      const parsed = JSON.parse(raw) as { result?: T; error?: { code: number; message: string } };
      if (parsed.error) {
        throw new Error(`Node RPC error [${parsed.error.code}]: ${parsed.error.message}`);
      }
      return parsed.result as T;
    } finally {
      clearTimeout(timer);
    }
  }
}

export class SupernovaIndexerClient {
  private readonly baseUrl: string;

  constructor(
    indexerUrl: string,
    private readonly timeoutMs: number = 8_000
  ) {
    const clean = indexerUrl.replace(/\/+$/, '');
    assertSafeHttpUrl(clean, 'SUPERNOVA_INDEXER_URL');
    this.baseUrl = clean;
  }

  async get<T = unknown>(path: string): Promise<T> {
    const normalizedPath = path.startsWith('/') ? path : `/${path}`;
    const url = `${this.baseUrl}${normalizedPath}`;
    assertSafeHttpUrl(url, 'Indexer request');

    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), this.timeoutMs);

    try {
      const response = await fetch(url, {
        method: 'GET',
        headers: { Accept: 'application/json' },
        redirect: 'error',
        signal: controller.signal,
      });

      const raw = await readBoundedText(response);
      if (!response.ok) {
        throw new Error(`Indexer HTTP ${response.status} on ${normalizedPath}: ${raw.slice(0, 200)}`);
      }
      return JSON.parse(raw) as T;
    } finally {
      clearTimeout(timer);
    }
  }
}
