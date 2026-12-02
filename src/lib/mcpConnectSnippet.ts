/**
 * Stdio MCP client fragment. Any desktop client that accepts a
 * `mcpServers` map can paste this — not Claude-specific.
 * `binaryPath` must come from `mcp_status` (`std::env::current_exe()`),
 * never a hardcoded `/Applications` path. `serverName` is the
 * `mcpServers` key, also from `mcp_status`: `memlore` in production,
 * `memlore-dev` in dev builds, so both can be configured side by side.
 */
export function buildClaudeDesktopMcpConfig(binaryPath: string, serverName: string): string {
  return JSON.stringify(
    {
      mcpServers: {
        [serverName]: {
          command: binaryPath,
          args: ['--mcp-stdio'],
        },
      },
    },
    null,
    2,
  )
}
