import { invoke } from "@tauri-apps/api/core";

type ToolResult = { ok: boolean; output?: unknown; error?: string };
type InvokeTool = typeof invoke;

/** OpenUI's MCP-shaped tool provider is an adapter, not another executor.
 * Every Query AND Mutation runs through Code Dweller's existing classified
 * tool command. The WebView cannot claim trusted UserUi origin: the backend
 * deliberately treats this public command as an agent-origin call. */
export function createOpenUIToolProvider(
  sessionId: string,
  messageId: string,
  invokeTool: InvokeTool = invoke,
) {
  return {
    callTool: async ({ name, arguments: args }: { name: string; arguments?: Record<string, unknown> }) => {
      if (!sessionId || !messageId || !/^[a-z][a-z0-9_]{0,127}$/i.test(name)) {
        return { isError: true, content: [{ type: "text", text: "Invalid OpenUI tool request." }] };
      }
      // No trusted source session, read grants or user-origin flag is
      // accepted from generated UI. All authority is decided by the host.
      const result = await invokeTool<ToolResult>("tools_execute_call", {
        request: {
          call: { id: `openui:${crypto.randomUUID()}`, name, arguments: args ?? {}, source: "native" },
          metadata: { sessionId, hostMessageId: messageId },
        },
      });
      if (!result.ok) return {
        isError: true,
        content: [{ type: "text", text: result.error || "The tool was denied or failed." }],
      };
      return { isError: false, content: [], structuredContent: result.output ?? null };
    },
  };
}
