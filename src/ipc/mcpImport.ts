import type { McpUpsertInput } from "./mcp";

export interface McpImportCandidate {
  sourceName: string;
  input: McpUpsertInput;
  omittedCredentials: string[];
}

/** Preview common MCP client JSON configs without copying secrets into Code Dweller. */
export function previewMcpImport(text: string): McpImportCandidate[] {
  const parsed: unknown = JSON.parse(text);
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("Expected a JSON object containing mcpServers or servers.");
  }
  const root = parsed as Record<string, unknown>;
  const entries = root.mcpServers ?? root.servers;
  if (!entries || typeof entries !== "object" || Array.isArray(entries)) {
    throw new Error("Expected an mcpServers or servers JSON object from a compatible MCP client.");
  }
  const output: McpImportCandidate[] = [];
  for (const [sourceName, item] of Object.entries(entries)) {
    if (!item || typeof item !== "object" || Array.isArray(item)) {
      throw new Error(`Server '${sourceName}' must be an object.`);
    }
    const config = item as Record<string, unknown>;
    const url = typeof config.url === "string" ? config.url.trim() : "";
    const command = typeof config.command === "string" ? config.command.trim() : "";
    const declared = config.type ?? config.transport;
    if (declared === "sse") {
      throw new Error(`Server '${sourceName}' uses legacy SSE transport, which Code Dweller does not support.`);
    }
    const transport = url ? "http" : "stdio";
    if (!url && !command) {
      throw new Error(`Server '${sourceName}' needs a command or an HTTP URL.`);
    }
    if (url) {
      let parsedUrl: URL;
      try { parsedUrl = new URL(url); } catch { throw new Error(`Server '${sourceName}' has an invalid URL.`); }
      if (!["https:", "http:"].includes(parsedUrl.protocol)) {
        throw new Error(`Server '${sourceName}' uses an unsupported URL scheme.`);
      }
      if (parsedUrl.username || parsedUrl.password || [...parsedUrl.searchParams.keys()].some((key) =>
        /(?:api.?key|token|secret|password|credential|authorization|auth)/i.test(key))) {
        throw new Error(`Server '${sourceName}' has credentials embedded in its URL. Remove them before importing.`);
      }
    }
    if (config.args !== undefined && (!Array.isArray(config.args) || !config.args.every((a) => typeof a === "string"))) {
      throw new Error(`Server '${sourceName}' has invalid command arguments.`);
    }
    if (Array.isArray(config.args) && config.args.some((arg: string) =>
      /(?:--?(?:api[-_]?key|token|secret|password|credential|authorization))\b/i.test(arg))) {
      throw new Error(`Server '${sourceName}' has credential flags in its command arguments. Remove them before importing.`);
    }
    const env = config.env && typeof config.env === "object" && !Array.isArray(config.env)
      ? Object.keys(config.env) : [];
    const headers = config.headers && typeof config.headers === "object" && !Array.isArray(config.headers)
      ? Object.keys(config.headers).map((name) => `header:${name}`) : [];
    output.push({
      sourceName,
      input: {
        id: "", name: sourceName, transport,
        command: transport === "stdio" ? command : "",
        args: transport === "stdio" ? config.args as string[] ?? [] : [],
        env: {}, url: transport === "http" ? url : "", enabled: false,
      },
      omittedCredentials: [...env, ...headers],
    });
  }
  if (output.length === 0) throw new Error("No MCP servers found in the configuration.");
  return output;
}
