#!/usr/bin/env node
/**
 * Stdio entrypoint for `@supernova/mcp-server`.
 */

import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import { createSupernovaMcpServer } from './server.js';

async function main(): Promise<void> {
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
