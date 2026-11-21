import { beforeEach, describe, expect, test } from "bun:test";
import { restoreSessionMessage, serializeSessionMessages, shouldRenderChatMessage, toModelHistory, validGeneratedUIState, type ChatTimelineMessage } from "./chatHistoryStore";

function restored(message: Partial<ChatTimelineMessage>): ChatTimelineMessage {
  return restoreSessionMessage({
    id: "answer-1",
    role: "assistant",
    content: "done",
    status: "ready",
    createdAt: 0,
    ...message,
  } as ChatTimelineMessage);
}

describe("run turn restore mapping (E2)", () => {
  test("interactive OpenUI state is display-only and survives session serialization", () => {
    const original = restored({ openuiState: { "0": { "$choice": "Quiet", budget: 1500 } } });
    const saved = serializeSessionMessages([original])[0]!;
    expect(saved.openuiState).toEqual({ "0": { "$choice": "Quiet", budget: 1500 } });
    expect(restoreSessionMessage(saved).openuiState).toEqual(saved.openuiState);
    expect(toModelHistory([original]).some((entry) => JSON.stringify(entry).includes("$choice"))).toBe(false);
    expect(validGeneratedUIState({ "0": { value: "a".repeat(20_000) } })).toBeUndefined();
    expect(validGeneratedUIState({ bogus: { value: "x" } })).toBeUndefined();
  });
  test("partial (Case A) provenance survives restore", () => {
    const message = restored({
      recordKind: "partialModelOutput",
      recordNote: "Stopped mid-turn: partial model output, possibly truncated.",
    });
    expect(message.recordKind).toBe("partialModelOutput");
    expect(message.recordNote).toContain("partial model output");
  });

  test("host-recovered (Case B) provenance survives restore and stays distinct", () => {
    const message = restored({
      recordKind: "hostRecoveredEvidence",
      recordNote: "HOST-RECOVERED EVIDENCE — synthesized by the host from durable execution records; not worker-authored output.",
    });
    expect(message.recordKind).toBe("hostRecoveredEvidence");
    expect(message.recordKind).not.toBe("partialModelOutput");
    expect(shouldRenderChatMessage(message)).toBe(true);
    expect(message.recordNote).toContain("not worker-authored output");
  });

  test("legacy host program approval is retained but hidden from chat and model history", () => {
    const record = restored({
      role: "host" as ChatTimelineMessage["role"],
      recordKind: "programApproval",
      recordNote: "Host-recorded Flint approval event.",
      content: "Program approval approved: lsp_lifecycle_test",
    });
    expect(record.role).toBe("assistant");
    expect(record.recordKind).toBe("programApproval");
    expect(shouldRenderChatMessage(record)).toBe(false);
    expect(serializeSessionMessages([record])[0]).toMatchObject({
      recordKind: "programApproval",
      recordNote: "Host-recorded Flint approval event.",
    });
    expect(toModelHistory([record])).toEqual([]);
  });

  test("a plain turn carries no provenance", () => {
    const message = restored({});
    expect(message.recordKind).toBeUndefined();
    expect(message.recordNote).toBeUndefined();
  });

  test("the persisted tool timeline (with file-edit semantics) survives restore for run-pane replay", () => {
    const timeline = {
      schemaVersion: 1,
      host: { messageId: "answer-1", source: "chat", requestId: "req-a1" },
      items: [
        {
          kind: "toolGroup",
          id: "run-tools:req-a1",
          title: "Tool work",
          tools: [
            {
              toolCallId: "t-small",
              toolName: "edit_file",
              status: "success",
              target: { summary: "Edit src/main.rs", path: "src/main.rs" },
              correlation: { toolCallId: "t-small", requestId: "req-a1" },
              semantics: {
                kind: "fileEdit",
                path: "src/main.rs",
                op: "modified",
                added: 3,
                removed: 1,
                diff: "@@ -1 +1,3 @@\n fn main() {}\n+let x = 1;\n",
                truncated: false,
              },
            },
          ],
        },
      ],
    };
    const message = restored({ toolTimeline: timeline });
    expect(message.toolTimeline).toBeDefined();
    const group = message.toolTimeline!.items.find((item) => item.kind === "toolGroup");
    expect(group).toBeDefined();
    const tool = (group as { tools: Array<{ toolCallId: string; semantics?: { kind: string; path?: string; diff?: string } }> }).tools[0];
    expect(tool.toolCallId).toBe("t-small");
    expect(tool.semantics?.kind).toBe("fileEdit");
    expect(tool.semantics?.path).toBe("src/main.rs");
    expect(tool.semantics?.diff).toContain("let x = 1;");
  });
});
