#!/usr/bin/env node
/**
 * Entrypoint for `@supernova/mcp-server`.
 *
 * Modes:
 * - Default (`stdio`): local IDE / desktop agent integration (Antigravity, Claude, Cursor)
 * - `--http` or `SUPERNOVA_MCP_TRANSPORT=http`: stateless Streamable HTTP (`POST /mcp`, `GET /health`)
 */

import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import { createSupernovaMcpServer } from './server.js';
import { startStatelessHttpServer } from './http.js';

async function main(): Promise<void> {
  const args = new Set(process.argv.slice(2));
  const useHttp =
    args.has('--http') || (process.env.SUPERNOVA_MCP_TRANSPORT || '').trim().toLowerCase() === 'http';

  if (useHttp) {
    const allowedOrigins = (process.env.SUPERNOVA_MCP_ALLOWED_ORIGINS || '')
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);

    const { host, port } = await startStatelessHttpServer({
      authToken: process.env.SUPERNOVA_MCP_AUTH_TOKEN,
      allowedOrigins,
    });

    process.stderr.write(
      `[supernova-mcp] Stateless Streamable HTTP listening on http://${host}:${port}/mcp (health: /health)\n`
    );
    return;
  }

  const server = createSupernovaMcpServer();
  const transport = new StdioServerTransport();
  await server.connect(transport);
}

main().catch((err) => {
  process.stderr.write(
    `[supernova-mcp] Fatal startup error: ${err instanceof Error ? err.message : String(err)}\n`
  );
  process.exit(1);
});
