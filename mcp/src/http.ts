/**
 * Optional Stateless Streamable HTTP Transport for `@supernova/mcp-server`
 *
 * Implements the 2026-07-28 MCP Streamable HTTP specification:
 * - Strictly stateless (`sessionIdGenerator: undefined`, zero Mcp-Session-Id state)
 * - Binds to `127.0.0.1` by default (preventing accidental network exposure)
 * - Enforces DNS-rebinding `Host` & browser `Origin` protection
 * - Optional constant-time Bearer token auth (`SUPERNOVA_MCP_AUTH_TOKEN`)
 * - Bounded 1 MiB request body limit + `GET /health` liveness endpoint
 */

import http, { IncomingMessage, Server, ServerResponse } from 'node:http';
import crypto from 'node:crypto';
import { StreamableHTTPServerTransport } from '@modelcontextprotocol/sdk/server/streamableHttp.js';
import { createSupernovaMcpServer, ServerOptions } from './server.js';

const MAX_REQUEST_BYTES = 1024 * 1024; // 1 MiB

export interface HttpServerOptions extends ServerOptions {
  host?: string;
  port?: number;
  authToken?: string;
  allowedOrigins?: string[];
  allowedHosts?: string[];
}

function constantTimeEquals(a: string, b: string): boolean {
  const bufA = Buffer.from(a, 'utf8');
  const bufB = Buffer.from(b, 'utf8');
  if (bufA.length !== bufB.length) {
    return false;
  }
  return crypto.timingSafeEqual(bufA, bufB);
}

function normalizeHostname(raw: string): string {
  const trimmed = raw.trim().toLowerCase();
  return trimmed.startsWith('[') && trimmed.endsWith(']')
    ? trimmed.slice(1, -1)
    : trimmed;
}

function isLoopbackHost(hostname: string): boolean {
  const norm = normalizeHostname(hostname);
  return norm === '127.0.0.1' || norm === 'localhost' || norm === '::1';
}

function isHostHeaderAllowed(hostHeader: string | undefined, allowedHosts: Set<string>): boolean {
  if (!hostHeader) {
    return false;
  }
  let parsed: URL;
  try {
    parsed = new URL(`http://${hostHeader}`);
  } catch {
    return false;
  }
  // Reject userinfo or path/query smuggling inside Host header
  if (parsed.username || parsed.password || parsed.pathname !== '/' || parsed.search || parsed.hash) {
    return false;
  }
  const hostname = normalizeHostname(parsed.hostname);
  if (isLoopbackHost(hostname)) {
    return true;
  }
  return allowedHosts.has(hostname);
}

function isOriginAllowed(origin: string | undefined, allowedOrigins: Set<string>): boolean {
  if (!origin) {
    // Non-browser MCP clients typically omit Origin
    return true;
  }
  if (allowedOrigins.size === 0) {
    // Default strict DNS-rebinding defense: allow only loopback origins unless configured
    try {
      const parsed = new URL(origin);
      return isLoopbackHost(parsed.hostname);
    } catch {
      return false;
    }
  }
  return allowedOrigins.has(origin);
}

function readJsonBody(req: IncomingMessage): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let totalBytes = 0;
    let settled = false;

    const fail = (err: Error & { statusCode?: number }) => {
      if (settled) return;
      settled = true;
      req.pause();
      reject(err);
    };

    req.on('data', (chunk: Buffer) => {
      if (settled) return;
      totalBytes += chunk.length;
      if (totalBytes > MAX_REQUEST_BYTES) {
        fail(Object.assign(new Error('Request body exceeds 1 MiB limit'), { statusCode: 413 }));
        return;
      }
      chunks.push(chunk);
    });

    req.on('end', () => {
      if (settled) return;
      settled = true;
      const raw = Buffer.concat(chunks).toString('utf8').trim();
      if (!raw) {
        resolve(undefined);
        return;
      }
      try {
        resolve(JSON.parse(raw));
      } catch {
        reject(Object.assign(new Error('Invalid JSON payload'), { statusCode: 400 }));
      }
    });

    req.on('error', (err) => fail(err));
  });
}

export function createStatelessHttpServer(options: HttpServerOptions = {}): Server {
  const allowedOrigins = new Set(
    (options.allowedOrigins ?? []).map((o) => o.trim()).filter(Boolean)
  );
  const allowedHosts = new Set(
    (options.allowedHosts ?? []).map((h) => normalizeHostname(h)).filter(Boolean)
  );
  if (options.host) {
    allowedHosts.add(normalizeHostname(options.host));
  }
  const authToken = options.authToken?.trim() || undefined;

  const server = http.createServer(async (req: IncomingMessage, res: ServerResponse) => {
    try {
      // Security headers on every response
      res.setHeader('X-Content-Type-Options', 'nosniff');
      res.setHeader('Cache-Control', 'no-store');

      // SECURITY (W2-09): Validate Host header strictly against DNS rebinding
      // and catch malformed Host / URL inputs instead of crashing with unhandled rejection.
      const hostHeader = req.headers.host;
      if (!isHostHeaderAllowed(hostHeader, allowedHosts)) {
        res.writeHead(403, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'Forbidden Host header' }));
        return;
      }

      let url: URL;
      try {
        url = new URL(req.url || '/', `http://${hostHeader}`);
      } catch {
        res.writeHead(400, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'Malformed request URL' }));
        return;
      }

      if (url.pathname === '/health' && req.method === 'GET') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify({
            status: 'ok',
            server: 'supernova-mcp',
            version: '1.1.0',
            transport: 'streamable-http-stateless',
            mcpSpec: '2026-07-28',
          })
        );
        return;
      }

      if (url.pathname !== '/mcp') {
        res.writeHead(404, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'Not found. Use POST /mcp or GET /health.' }));
        return;
      }

      // DNS-rebinding & cross-origin browser defense
      const origin = req.headers.origin;
      if (!isOriginAllowed(origin, allowedOrigins)) {
        res.writeHead(403, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'Forbidden Origin' }));
        return;
      }

      // Optional Bearer token authentication
      if (authToken) {
        const authHeader = req.headers.authorization || '';
        const expected = `Bearer ${authToken}`;
        if (!constantTimeEquals(authHeader, expected)) {
          res.writeHead(401, { 'Content-Type': 'application/json' });
          res.end(JSON.stringify({ error: 'Unauthorized' }));
          return;
        }
      }

      // Stateless 2026-07-28 Streamable HTTP accepts POST /mcp only
      if (req.method !== 'POST') {
        res.writeHead(405, { 'Content-Type': 'application/json', Allow: 'POST' });
        res.end(
          JSON.stringify({
            jsonrpc: '2.0',
            error: { code: -32000, message: 'Method not allowed. Stateless MCP endpoint accepts POST /mcp.' },
            id: null,
          })
        );
        return;
      }

      let parsedBody: unknown;
      try {
        parsedBody = await readJsonBody(req);
      } catch (err: unknown) {
        const status = (err as { statusCode?: number })?.statusCode ?? 400;
        if (!res.headersSent) {
          res.writeHead(status, {
            'Content-Type': 'application/json',
            ...(status === 413 ? { Connection: 'close' } : {}),
          });
          res.end(
            JSON.stringify({
              jsonrpc: '2.0',
              error: { code: -32700, message: err instanceof Error ? err.message : 'Parse error' },
              id: null,
            }),
            () => {
              if (status === 413) {
                req.destroy();
              }
            }
          );
        }
        return;
      }

      const mcpServer = createSupernovaMcpServer(options);
      const transport = new StreamableHTTPServerTransport({
        sessionIdGenerator: undefined,
        enableJsonResponse: true,
      });

      res.on('close', () => {
        transport.close().catch(() => {});
        mcpServer.close().catch(() => {});
      });

      await mcpServer.connect(transport);
      await transport.handleRequest(req, res, parsedBody);
    } catch (err) {
      if (!res.headersSent) {
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify({
            jsonrpc: '2.0',
            error: {
              code: -32603,
              message: err instanceof Error ? err.message : 'Internal server error',
            },
            id: null,
          })
        );
      }
    }
  });

  // Slowloris / connection-exhaustion protection
  server.requestTimeout = 30_000;
  server.headersTimeout = 10_000;
  server.keepAliveTimeout = 5_000;

  return server;
}

export async function startStatelessHttpServer(options: HttpServerOptions = {}): Promise<{
  server: Server;
  host: string;
  port: number;
}> {
  const host = options.host?.trim() || process.env.SUPERNOVA_MCP_HOST?.trim() || '127.0.0.1';
  const port = options.port ?? (Number(process.env.SUPERNOVA_MCP_PORT) || 3333);
  const authToken = options.authToken?.trim() || undefined;

  // SECURITY (W2-09): Fail closed if binding to a non-loopback interface without Bearer auth.
  if (!isLoopbackHost(host) && !authToken) {
    throw new Error(
      `Refusing to bind stateless MCP HTTP server to non-loopback host "${host}" without authToken (SUPERNOVA_MCP_AUTH_TOKEN)`
    );
  }

  const server = createStatelessHttpServer({ ...options, host, authToken });

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, host, () => {
      server.removeListener('error', reject);
      resolve();
    });
  });

  const addr = server.address();
  const actualPort = addr && typeof addr !== 'string' ? addr.port : port;
  return { server, host, port: actualPort };
}
