import { describe, expect, it, vi } from "vitest";
import type { invoke } from "@tauri-apps/api/core";
import { createOpenUIToolProvider } from "./openuiToolAdapter";

describe("OpenUI host permission adapter", () => {
  it("routes a data query through the normal classified Tauri tool command", async () => {
    const execute = vi.fn().mockResolvedValue({ ok: true, output: { rows: [1, 2] } });
    const provider = createOpenUIToolProvider("session-A", "message-A", execute as unknown as typeof invoke);
    const result = await provider.callTool({ name: "web_search", arguments: { query: "parks" } });
    expect(result).toEqual({ isError: false, content: [], structuredContent: { rows: [1, 2] } });
    expect(execute).toHaveBeenCalledOnce();
    const [command, payload] = execute.mock.calls[0];
    expect(command).toBe("tools_execute_call");
    expect(payload.request.call.name).toBe("web_search");
    expect(payload.request.call.source).toBe("native");
    expect(payload.request.metadata).toEqual({ sessionId: "session-A", hostMessageId: "message-A" });
    expect(payload.request.metadata).not.toHaveProperty("origin");
    expect(payload.request.metadata).not.toHaveProperty("nativeReadGrants");
  });

  it("returns a denied mutation as a tool error and never disguises it as success", async () => {
    const execute = vi.fn().mockResolvedValue({ ok: false, error: "Permission denied" });
    const provider = createOpenUIToolProvider("session-A", "message-A", execute as unknown as typeof invoke);
    const result = await provider.callTool({ name: "write_file", arguments: { path: "private" } });
    expect(result).toMatchObject({ isError: true, content: [{ text: "Permission denied" }] });
  });

  it("refuses malformed tool names before calling the host", async () => {
    const execute = vi.fn();
    const provider = createOpenUIToolProvider("session-A", "message-A", execute as unknown as typeof invoke);
    const result = await provider.callTool({ name: "../run_command" });
    expect(result.isError).toBe(true);
    expect(execute).not.toHaveBeenCalled();
  });
});
