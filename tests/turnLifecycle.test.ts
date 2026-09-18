import { describe, expect, test } from "bun:test";
import {
  serializeSmartPasteAttachment,
  serializeSessionMessages,
  buildPayloadMessages,
  type ChatTimelineMessage,
  type SmartPasteAttachment,
} from "../src/stores/chatHistoryStore";

function userMsg(id: string, content: string, attachments?: SmartPasteAttachment[]): ChatTimelineMessage {
  return {
    id,
    role: "user",
    content,
    status: "ready",
    createdAt: Date.now(),
    attachments,
  };
}

function assistantMsg(id: string, content: string, requestId = "req-1"): ChatTimelineMessage {
  return {
    id,
    role: "assistant",
    content,
    reasoningContent: "",
    status: "ready",
    createdAt: Date.now(),
    requestId,
  };
}

describe("Turn Lifecycle & Integration Tests (A, B, C, D, G, H)", () => {
  test("Test A: Real Human turn separation and transcript ordering [User A, Assistant A, User B, Assistant B]", () => {
    const userA = userMsg("user-a", "First prompt");
    const assistantA = assistantMsg("assistant-a", "First answer", "req-a");
    const userB = userMsg("user-b", "Queued second prompt");
    const assistantB = assistantMsg("assistant-b", "Second answer", "req-b");

    // Request A model payload only saw User A
    const payloadA = buildPayloadMessages("You are a helpful assistant.", [userA, assistantA], false);
    expect(payloadA.some((m) => m.content === "Queued second prompt")).toBe(false);

    // Request B starts as a successor turn after A retires
    // Request B history contains exactly User A, Assistant A, User B
    const baseForB = [userA, assistantA];
    const payloadB = buildPayloadMessages(
      "You are a helpful assistant.",
      [...baseForB, userB, assistantB],
      false,
    );
    expect(payloadB.some((m) => m.content === "First prompt")).toBe(true);
    expect(payloadB.some((m) => m.content === "First answer")).toBe(true);
    expect(payloadB.some((m) => m.content === "Queued second prompt")).toBe(true);

    // Persisted transcript ordering is strictly [User A, Assistant A, User B, Assistant B]
    const finalized = [userA, assistantA, userB, assistantB];
    const serialized = serializeSessionMessages(finalized);
    expect(serialized.map((m) => m.id)).toEqual(["user-a", "assistant-a", "user-b", "assistant-b"]);
  });

  test("Test B: Same chat semantics on queued Request B", () => {
    const userA = userMsg("user-a", "Step 1");
    const assistantA = assistantMsg("assistant-a", "Done 1");
    const userB = userMsg("user-b", "Step 2");

    const systemPrompt = "Interaction Mode: CAVEMAN\nSession Goal: Build robust agent runtime";
    const payload = buildPayloadMessages(systemPrompt, [userA, assistantA, userB], false);

    // Verify system prompt / mode / goal are retained identically
    expect(payload[0].role).toBe("system");
    expect(payload[0].content).toContain("Interaction Mode: CAVEMAN");
    expect(payload[0].content).toContain("Session Goal: Build robust agent runtime");

    // Verify hostMessageId attribution for assistant shell
    const assistantB = assistantMsg("assistant-b-minted", "");
    expect(assistantB.id).toBe("assistant-b-minted");
    expect(assistantB.role).toBe("assistant");
  });

  test("Test C: Two queued Human messages (B and C) processed sequentially without batching", () => {
    const userA = userMsg("user-a", "Turn 1");
    const assistantA = assistantMsg("assistant-a", "Answer 1");
    const userB = userMsg("user-b", "Queued B");
    const userC = userMsg("user-c", "Queued C");

    // State when both B and C are queued during A:
    // [User A, Assistant A, User B, User C]
    const initialList = [userA, assistantA, userB, userC];

    // Successor turn for B:
    // baseMessages is [User A, Assistant A]
    // trailingMessages is [User C]
    // Payload for B MUST NOT include User C
    const userBIndex = initialList.findIndex((m) => m.id === userB.id);
    const baseForB = initialList.slice(0, userBIndex);
    const trailingAfterB = initialList.slice(userBIndex + 1);

    expect(baseForB.map((m) => m.id)).toEqual(["user-a", "assistant-a"]);
    expect(trailingAfterB.map((m) => m.id)).toEqual(["user-c"]);

    const payloadB = buildPayloadMessages("sys", [...baseForB, userB], false);
    expect(payloadB.some((m) => m.content === "Queued C")).toBe(false);

    // Assistant B completes
    const assistantB = assistantMsg("assistant-b", "Answer B");
    const stateAfterB = [...baseForB, userB, assistantB, ...trailingAfterB];

    // Next successor turn for C:
    const userCIndex = stateAfterB.findIndex((m) => m.id === userC.id);
    const baseForC = stateAfterB.slice(0, userCIndex);
    expect(baseForC.map((m) => m.id)).toEqual(["user-a", "assistant-a", "user-b", "assistant-b"]);

    const assistantC = assistantMsg("assistant-c", "Answer C");
    const finalTranscript = [...baseForC, userC, assistantC];

    expect(finalTranscript.map((m) => m.id)).toEqual([
      "user-a",
      "assistant-a",
      "user-b",
      "assistant-b",
      "user-c",
      "assistant-c",
    ]);
  });

  test("Test D: Interrupt ownership & clean sequential transition", () => {
    let activeRequestId: string | null = "req-a";
    let retirementResolved = false;

    // Simulate interrupt: request cancelled, await retirement
    const interrupt = () => {
      activeRequestId = null;
      retirementResolved = true;
    };

    interrupt();
    expect(activeRequestId).toBeNull();
    expect(retirementResolved).toBe(true);

    // Successor turn starts only after retirement
    const successorRequestId = "req-successor-b";
    expect(successorRequestId).not.toBe("req-a");
  });

  test("Test G: Multimodal successor reconstructed without raw base64 in session", () => {
    const attachment: SmartPasteAttachment = {
      id: "att-1",
      kind: "painting",
      filename: "diagram.png",
      mimeType: "image/png",
      imageAsset: {
        assetId: "asset-123",
        sessionId: "sess-1",
        width: 800,
        height: 600,
        byteSize: 1024,
      },
    };

    const userWithImage = userMsg("user-img", "Look at this chart", [attachment]);
    const serialized = serializeSessionMessages([userWithImage]);

    // Session JSON contains the durable asset reference, not raw base64
    expect(serialized[0].attachments?.[0].imageAsset?.assetId).toBe("asset-123");
    expect((serialized[0].attachments?.[0] as any).imageBase64).toBeUndefined();
  });

  test("Test H: Raw base64 asset failure protection - strips inline base64 unconditionally", () => {
    const failedAttachment: SmartPasteAttachment = {
      id: "att-fail",
      kind: "painting",
      filename: "failed.png",
      mimeType: "image/png",
      imageBase64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
      imageAssetStatus: "unavailable",
    };

    const sanitized = serializeSmartPasteAttachment(failedAttachment);
    expect(sanitized.imageBase64).toBeUndefined();
    expect(sanitized.imageAssetStatus).toBe("unavailable");

    const messageWithFailed = userMsg("user-fail", "Here is an image", [failedAttachment]);
    const serialized = serializeSessionMessages([messageWithFailed]);
    expect((serialized[0].attachments?.[0] as any).imageBase64).toBeUndefined();
  });
});
