import { describe, expect, test } from "bun:test";
import { previewMcpImport } from "./mcpImport";

describe("MCP config import preview", () => {
  test("recognizes stdio and HTTP and leaves credentials out", () => {
    const servers = previewMcpImport(JSON.stringify({ mcpServers: {
      local: { command: "bunx", args: ["-y", "server"], env: { API_KEY: "private" } },
      hosted: { type: "http", url: "https://example.org/mcp", headers: { Authorization: "Bearer private" } },
    } }));
    expect(servers).toHaveLength(2);
    expect(servers[0].input).toMatchObject({ transport: "stdio", args: ["-y", "server"], env: {}, enabled: false });
    expect(servers[0].omittedCredentials).toEqual(["API_KEY"]);
    expect(servers[1].input).toMatchObject({ transport: "http", url: "https://example.org/mcp", enabled: false });
    expect(servers[1].omittedCredentials).toEqual(["header:Authorization"]);
    expect(JSON.stringify(servers)).not.toContain("private");
  });

  test("rejects unsupported legacy SSE and missing endpoints", () => {
    expect(() => previewMcpImport('{"mcpServers":{"a":{"type":"sse","url":"https://example.org/sse"}}}')).toThrow("legacy SSE");
    expect(() => previewMcpImport('{"mcpServers":{"a":{}}}')).toThrow("command or an HTTP URL");
  });

  test("rejects obvious credentials in URLs and command arguments", () => {
    expect(() => previewMcpImport('{"mcpServers":{"a":{"url":"https://example.org/mcp?api_key=private"}}}')).toThrow("credentials embedded");
    expect(() => previewMcpImport('{"mcpServers":{"a":{"command":"server","args":["--token","private"]}}}')).toThrow("credential flags");
  });
});
