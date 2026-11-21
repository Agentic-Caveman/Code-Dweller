import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import {
  applyRawEvent,
  countToolRows,
  createTimeline,
  findToolCall,
  normalizeExecutionEvent,
  progressItems,
  type ToolTimeline,
  type ToolTimelineHost,
  type ToolTimelineItem,
} from "../src/lib/toolTimeline";
import type { ExecutionEvent } from "../src/ipc/executionStream";
import {
  serializeSessionMessages,
  restoreSessionMessage,
  hydratePersistedAnchorRows,
  toModelHistory,
  buildPayloadMessages,
  chatHistoryStoreForSessionId,
  resetChatHistoryRegistryForTests,
  type ChatTimelineMessage,
} from "../src/stores/chatHistoryStore";
import { notifyStreamingMessage, useStreamingMessageStore, finalAssistantContent } from "../src/stores/streamingMessageStore";
import { useSessionRuntimeStore } from "../src/stores/sessionRuntimeStore";
import {
  ingestExecutionEvent,
  resetToolTimelineAssemblerState,
} from "../src/stores/toolTimelineStore";

const CHAT_HOST: ToolTimelineHost = {
  messageId: "assistant-1",
  source: "chat",
  requestId: "chat-req-1",
};

const TEST_SESSION_ID = "tool-timeline-test-session";
let chatStore: ReturnType<typeof chatHistoryStoreForSessionId>;

function activateRuntime(requestId: string, streamingMessageId: string): void {
  chatStore.setState({
    sessionId: TEST_SESSION_ID,
    liveRuns: {
      [TEST_SESSION_ID]: {
        sessionId: TEST_SESSION_ID,
        requestId,
        assistantMessageId: streamingMessageId,
      },
    },
  });
  useSessionRuntimeStore.getState().applyEvent({
    sessionId: TEST_SESSION_ID,
    requestId,
    status: "streaming",
    streamingMessageId,
  });
}

beforeEach(() => {
  resetChatHistoryRegistryForTests();
  chatStore = chatHistoryStoreForSessionId(TEST_SESSION_ID);
  chatStore.setState({ sessionId: TEST_SESSION_ID });
  useSessionRuntimeStore.setState({ displayedSessionId: null, bySession: {} });
});

afterEach(() => {
  useStreamingMessageStore.getState().clearStream();
  resetChatHistoryRegistryForTests();
});

function startedPending(toolCallId: string, toolName: string, target: Record<string, unknown>): ExecutionEvent {
  return {
    type: "toolCallStarted",
    toolCallId,
    toolName,
    status: "pending",
    requestId: "chat-req-1",
    hostMessageId: "assistant-1",
    targetView: target,
    timestamp: "2026-06-09T10:00:00Z",
  };
}

function startedRunning(toolCallId: string, toolName: string, target: Record<string, unknown>): ExecutionEvent {
  return { ...startedPending(toolCallId, toolName, target), status: "running" };
}

function permissionRequested(toolCallId: string, toolName: string, target: Record<string, unknown>): ExecutionEvent {
  return {
    type: "permissionRequested",
    toolCallId,
    toolName,
    actionClass: "action:read-file",
    userFacingTitle: "Local read/inspect",
    userFacingRisk: "Normal read-only access.",
    reason: "read-only tool",
    hostMessageId: "assistant-1",
    targetView: target,
    timestamp: "2026-06-09T10:00:01Z",
  };
}

function resumed(toolCallId: string): ExecutionEvent {
  return { type: "toolExecutionResumed", toolCallId, timestamp: "2026-06-09T10:00:02Z" };
}

function permissionResolved(toolCallId: string, allowed: boolean, decision?: string): ExecutionEvent {
  return { type: "permissionResolved", toolCallId, allowed, decision, timestamp: "2026-06-09T10:00:02Z" };
}

function executed(
  toolCallId: string,
  toolName: string,
  status: string,
  extra: Record<string, unknown> = {},
): ExecutionEvent {
  return {
    type: "toolExecuted",
    toolCallId,
    toolName,
    ok: status === "success",
    status,
    requestId: "chat-req-1",
    hostMessageId: "assistant-1",
    targetView: { summary: `${toolName}` },
    timestamp: "2026-06-09T10:00:03Z",
    ...extra,
  };
}

function checkpoint(extra: Record<string, unknown> = {}): ExecutionEvent {
  return {
    type: "toolWorkspaceCheckpointed",
    requestId: "chat-req-1",
    checkpointId: "twc-1",
    collapsedPairs: 2,
    retainedPairs: 1,
    toolWorkspaceTokensBefore: 3000,
    toolWorkspaceTokensAfter: 1200,
    targetToolWorkspaceTokens: 2048,
    projectedTokensBefore: 3600,
    projectedTokensAfter: 1800,
    serializationChannel: "user-envelope",
    fallbackUsed: true,
    serializationReason: "subscription_provider_internal_channel_unavailable",
    checkpointReason: "checkpoint_threshold",
    checkpointTrigger: "context_pressure",
    compactedPromptFootprint: 1800,
    cumulativeInferredUsageContribution: 3600,
    internal: true,
    ...extra,
  };
}

// --- 4. Direct chat: one tool row by toolCallId ----------------------------

describe("direct-chat single tool row", () => {
  test("started + executed produces exactly one row keyed by toolCallId", () => {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, startedPending("call-1", "run_command", { commandPreview: "where lms", summary: "Ran where lms" }));
    timeline = applyRawEvent(timeline, startedRunning("call-1", "run_command", { commandPreview: "where lms", summary: "Ran where lms" }));
    timeline = applyRawEvent(timeline, executed("call-1", "run_command", "success", {
      runtime: "powershell",
      outputView: { stdout: "C:\\lms.exe", exitCode: 0 },
    }));

    expect(countToolRows(timeline, "call-1")).toBe(1);
    const row = findToolCall(timeline, "call-1")!;
    expect(row.status).toBe("success");
    expect(row.runtime).toBe("powershell");
    expect(row.output?.stdout).toBe("C:\\lms.exe");
    expect(row.correlation.hostMessageId).toBe("assistant-1");
    // one group, one tool
    expect(timeline.items).toHaveLength(1);
  });

  test("duplicate sequenced lifecycle events preserve timeline identity", () => {
    const started = { ...startedRunning("call-identity", "read_file", { summary: "Read file" }), seq: 7 };
    const first = applyRawEvent(createTimeline(CHAT_HOST), started);
    const duplicate = applyRawEvent(first, started);

    expect(duplicate).toBe(first);
  });

  test("a post-steer tool event binds to the rolled Assistant segment, not the request's original bubble", () => {
    chatStore.setState({
      sessionId: TEST_SESSION_ID,
      messages: [
        {
          id: "assistant-a1",
          role: "assistant",
          content: "Before steer.",
          status: "ready",
          requestId: "chat-req-1",
          createdAt: 1,
        },
        {
          id: "user-b",
          role: "user",
          content: "Use the other file.",
          status: "ready",
          createdAt: 2,
        },
        {
          id: "assistant-a2",
          role: "assistant",
          content: "",
          status: "streaming",
          requestId: "chat-req-1",
          createdAt: 3,
        },
      ],
    });
    activateRuntime("chat-req-1", "assistant-a2");

    ingestExecutionEvent({
      type: "toolCallStarted",
      toolCallId: "call-after-steer",
      toolName: "read_file",
      status: "running",
      requestId: "chat-req-1",
      sessionId: TEST_SESSION_ID,
      hostMessageId: "assistant-a2",
      targetView: { summary: "Read the corrected file" },
      timestamp: "2026-09-05T00:00:00Z",
    });

    const messages = chatStore.getState().messages;
    const a1 = messages.find((message) => message.id === "assistant-a1");
    const a2 = messages.find((message) => message.id === "assistant-a2");
    expect(a1?.toolTimeline?.items.length ?? 0).toBe(0);
    expect(a2?.toolTimeline?.items.length).toBe(1);
    expect(findToolCall(a2!.toolTimeline!, "call-after-steer")?.correlation.hostMessageId)
      .toBe("assistant-a2");
  });
});

// --- 5. Permission-gated success trace -------------------------------------

describe("permission-gated success trace", () => {
  test("pending -> permission_required -> running -> success on one row", () => {
    const target = { path: "E:\\src\\main.ts", summary: "Read main.ts" };
    let timeline = createTimeline(CHAT_HOST);
    const statuses: string[] = [];
    const record = () => statuses.push(findToolCall(timeline, "call-2")!.status);

    timeline = applyRawEvent(timeline, startedPending("call-2", "read_file", target));
    record(); // pending
    timeline = applyRawEvent(timeline, permissionRequested("call-2", "read_file", target));
    record(); // permission_required
    timeline = applyRawEvent(timeline, resumed("call-2"));
    record(); // running
    timeline = applyRawEvent(timeline, executed("call-2", "read_file", "success"));
    record(); // success

    expect(statuses).toEqual(["pending", "permission_required", "running", "success"]);
    expect(countToolRows(timeline, "call-2")).toBe(1);
    // permission detail attached (from permissionRequested, not clobbered by executed)
    expect(findToolCall(timeline, "call-2")!.permission?.userFacingTitle).toBe("Local read/inspect");
  });

  test("permissionResolved(allowed) also drives running", () => {
    const target = { path: "E:\\x", summary: "Read x" };
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, startedPending("call-2b", "read_file", target));
    timeline = applyRawEvent(timeline, permissionRequested("call-2b", "read_file", target));
    timeline = applyRawEvent(timeline, permissionResolved("call-2b", true, "allow"));
    expect(findToolCall(timeline, "call-2b")!.status).toBe("running");
  });
});

// --- 6. Denied trace -------------------------------------------------------

describe("permission-denied trace", () => {
  test("pending -> permission_required -> denied on one row, executed keeps denied", () => {
    const target = { path: "E:\\secret", summary: "Read secret" };
    let timeline = createTimeline(CHAT_HOST);
    const statuses: string[] = [];
    const record = () => statuses.push(findToolCall(timeline, "call-3")!.status);

    timeline = applyRawEvent(timeline, startedPending("call-3", "read_file", target));
    record();
    timeline = applyRawEvent(timeline, permissionRequested("call-3", "read_file", target));
    record();
    timeline = applyRawEvent(timeline, permissionResolved("call-3", false, "deny"));
    record();
    // backend still emits toolExecuted with authoritative status "denied"
    timeline = applyRawEvent(timeline, executed("call-3", "read_file", "denied"));

    expect(statuses).toEqual(["pending", "permission_required", "denied"]);
    expect(findToolCall(timeline, "call-3")!.status).toBe("denied"); // not clobbered to failed
    expect(countToolRows(timeline, "call-3")).toBe(1);
  });

  test("timeout resolves the same row to cancelled", () => {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, startedPending("call-3b", "read_file", { summary: "Read" }));
    timeline = applyRawEvent(timeline, permissionRequested("call-3b", "read_file", { summary: "Read" }));
    timeline = applyRawEvent(timeline, { type: "permissionTimedOut", toolCallId: "call-3b" });
    expect(findToolCall(timeline, "call-3b")!.status).toBe("cancelled");
    expect(countToolRows(timeline, "call-3b")).toBe(1);
  });
});

// --- 7 & 8. Prose-flush ordering and no tool I/O in narration --------------

describe("prose-flush ordering", () => {
  test("prose before a tool call becomes a progress item placed before the tool row", () => {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(
      timeline,
      startedPending("call-4", "run_command", { commandPreview: "ls", summary: "Ran ls" }),
      "Let me check the directory first.",
    );

    // Order: progress item first, then the tool group.
    expect(timeline.items[0].kind).toBe("progress");
    expect(timeline.items[1].kind).toBe("toolGroup");
    expect(progressItems(timeline)[0].content).toBe("Let me check the directory first.");
  });

  test("consecutive tools with no prose between join one group, no extra progress", () => {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, startedPending("c1", "read_file", { summary: "Read a" }), "Reading both files.");
    timeline = applyRawEvent(timeline, startedPending("c2", "read_file", { summary: "Read b" }), ""); // no prose
    const groups = timeline.items.filter((item) => item.kind === "toolGroup");
    expect(groups).toHaveLength(1);
    expect(progressItems(timeline)).toHaveLength(1);
    expect(countToolRows(timeline, "c1")).toBe(1);
    expect(countToolRows(timeline, "c2")).toBe(1);
  });

  test("tool input/output/permission/runtime/exitCode never enter progress narration", () => {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(
      timeline,
      startedPending("call-5", "run_command", { commandPreview: "echo SECRETARG", summary: "Ran echo" }),
      "About to run a command.",
    );
    timeline = applyRawEvent(
      timeline,
      executed("call-5", "run_command", "success", {
        runtime: "powershell",
        // Backend sends the same full targetView on started and executed.
        targetView: { commandPreview: "echo SECRETARG", summary: "Ran echo" },
        outputView: { stdout: "TOOL_STDOUT_OUTPUT", exitCode: 0 },
      }),
    );

    const narration = progressItems(timeline)
      .map((item) => item.content)
      .join("\n");
    expect(narration).toBe("About to run a command.");
    // None of the tool payload fields leaked into progress narration.
    expect(narration).not.toContain("TOOL_STDOUT_OUTPUT");
    expect(narration).not.toContain("echo SECRETARG");
    expect(narration).not.toContain("powershell");
    expect(narration).not.toContain("exitCode");
    // They live on the row instead.
    const row = findToolCall(timeline, "call-5")!;
    expect(row.output?.stdout).toBe("TOOL_STDOUT_OUTPUT");
    expect(row.target.commandPreview).toBe("echo SECRETARG");
    expect(row.runtime).toBe("powershell");
  });
});

// --- correlation: hostMessageId only ---------------------------------------

describe("correlation", () => {
  test("resolution event carrying only toolCallId still mutates the right row", () => {
    // The reducer keys purely by toolCallId; the store recovers hostMessageId
    // from earlier events. Here we prove the row mutates by toolCallId alone.
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, startedPending("call-6", "read_file", { summary: "Read" }));
    timeline = applyRawEvent(timeline, { type: "toolExecutionResumed", toolCallId: "call-6" });
    expect(findToolCall(timeline, "call-6")!.status).toBe("running");
  });

  test("normalizeExecutionEvent ignores non-tool events", () => {
    expect(normalizeExecutionEvent({ type: "modelLoaded", modelId: "x" })).toBeNull();
    expect(normalizeExecutionEvent({ type: "toolExecuted" })).toBeNull(); // no toolCallId
  });

  test("toolWorkspaceCheckpointed normalizes without a toolCallId", () => {
    const event = normalizeExecutionEvent(checkpoint({ hostMessageId: "assistant-1" }));
    expect(event?.kind).toBe("checkpoint");
    if (event?.kind !== "checkpoint") throw new Error("expected checkpoint");
    expect(event.checkpoint.collapsedPairs).toBe(2);
    expect(event.checkpoint.toolWorkspaceTokensAfter).toBe(1200);
    expect(event.checkpoint.checkpointReason).toBe("checkpoint_threshold");
    expect(event.checkpoint.compactedPromptFootprint).toBe(1800);
    expect(event.checkpoint.internal).toBe(true);
    expect(event.correlation.hostMessageId).toBe("assistant-1");
  });

  test("permission prompt correlation uses hostRequestId, not permission requestId", () => {
    const event = normalizeExecutionEvent({
      type: "permissionRequested",
      requestId: "toolperm-1",
      hostRequestId: "chat-req-1",
      toolCallId: "call-perm-1",
      actionClass: "action:read-file",
      hostMessageId: "assistant-1",
      targetView: { summary: "Read file" },
    });
    expect(event?.correlation.requestId).toBe("chat-req-1");
  });
});

describe("recoverable redirect trace", () => {
  test("tool redirect is terminal steering with native-tool guidance", () => {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(
      timeline,
      startedPending("redirect-call-1", "run_command", {
        commandPreview: "Get-ChildItem src",
      }),
    );
    timeline = applyRawEvent(
      timeline,
      executed("redirect-call-1", "run_command", "redirect", {
        permission: "tool-redirect",
        outputView: {
          useTool: "list_directory",
          instruction: "Call list_directory instead of run_command.",
        },
      }),
    );

    const row = findToolCall(timeline, "redirect-call-1")!;
    expect(row.status).toBe("redirect");
    expect(row.output?.useTool).toBe("list_directory");
    expect(row.output?.instruction).toContain("Call list_directory");
  });

  test("repair resolution updates the rejected row while corrected native call remains normal", () => {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(
      timeline,
      startedPending("repair-call-1", "run_command", {
        commandPreview: "find src -name '*.ts'",
        summary: "Rejected POSIX search command",
      }),
    );
    timeline = applyRawEvent(
      timeline,
      executed("repair-call-1", "run_command", "repairing", {
        outputView: {
          useTool: "search_files",
          instruction: "Use search_files instead of a POSIX shell command.",
        },
        repairGroupId: "repair-group-1",
      }),
    );
    timeline = applyRawEvent(
      timeline,
      startedPending("native-call-1", "search_files", {
        query: "*.ts",
        summary: "Searched TypeScript files",
      }),
    );
    timeline = applyRawEvent(
      timeline,
      executed("native-call-1", "search_files", "success", {
        repairGroupId: "repair-group-1",
        repairsToolCallId: "repair-call-1",
      }),
    );
    timeline = applyRawEvent(
      timeline,
      executed("repair-call-1", "run_command", "repaired", {
        repairGroupId: "repair-group-1",
        repairedByToolCallId: "native-call-1",
      }),
    );

    const rejected = findToolCall(timeline, "repair-call-1")!;
    const corrected = findToolCall(timeline, "native-call-1")!;
    expect(rejected.status).toBe("repaired");
    expect(rejected.repairGroupId).toBe("repair-group-1");
    expect(rejected.repairedByToolCallId).toBe("native-call-1");
    expect(rejected.output?.useTool).toBe("search_files");
    expect(corrected.status).toBe("success");
    expect(corrected.repairsToolCallId).toBe("repair-call-1");
    expect(countToolRows(timeline, "repair-call-1")).toBe(1);
    expect(countToolRows(timeline, "native-call-1")).toBe(1);
  });
});

describe("tool workspace checkpoints", () => {
  test("checkpoint item flushes pending prose and does not create a tool row", () => {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, checkpoint({ hostMessageId: "assistant-1" }), "I compacted the tool workspace.");

    expect(timeline.items[0].kind).toBe("progress");
    expect(timeline.items[1].kind).toBe("checkpoint");
    expect(progressItems(timeline)[0].content).toBe("I compacted the tool workspace.");
    expect(countToolRows(timeline, "twc-1")).toBe(0);
  });

  test("live checkpoint attaches only to matching active request host", () => {
    resetToolTimelineAssemblerState();
    chatStore.setState({
      activeRequestId: "chat-req-1",
      activeAssistantMessageId: "assistant-1",
      messages: [{ id: "assistant-1", role: "assistant", content: "", status: "streaming", createdAt: 1 }],
      interactionMode: "caveman",
    });
    activateRuntime("chat-req-1", "assistant-1");

    ingestExecutionEvent(checkpoint());
    let message = chatStore.getState().messages[0];
    expect(message.toolTimeline?.items.some((item) => item.kind === "checkpoint")).toBe(true);

    ingestExecutionEvent(checkpoint({ requestId: "newer-req", checkpointId: "twc-late" }));
    message = chatStore.getState().messages[0];
    expect(message.toolTimeline?.items.filter((item) => item.kind === "checkpoint")).toHaveLength(1);
  });
});

describe("answer_started run status", () => {
  test("marks the active assistant message without creating timeline rows", () => {
    resetToolTimelineAssemblerState();
    chatStore.setState({
      activeRequestId: "answer-req-1",
      activeAssistantMessageId: "assistant-answer-1",
      messages: [
        {
          id: "assistant-answer-1",
          role: "assistant",
          content: "",
          status: "streaming",
          answerStarted: false,
          createdAt: 1,
        },
      ],
      interactionMode: "caveman",
    });
    activateRuntime("answer-req-1", "assistant-answer-1");

    ingestExecutionEvent({
      eventType: "runStatusChanged",
      requestId: "answer-req-1",
      payload: { status: "streaming_model" },
    });
    expect(chatStore.getState().messages[0].answerStarted).toBe(false);

    ingestExecutionEvent({
      eventType: "runStatusChanged",
      requestId: "answer-req-1",
      payload: { status: "answer_started" },
    });

    const message = chatStore.getState().messages[0];
    expect(message.answerStarted).toBe(true);
    expect(message.toolTimeline).toBeUndefined();
  });
});

// --- 3. session reload / re-save survival ----------------------------------

describe("session persistence round-trip", () => {
  function builtTimeline(): ToolTimeline {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, startedPending("call-7", "read_file", { path: "E:\\m.ts", summary: "Read m.ts" }));
    timeline = applyRawEvent(timeline, executed("call-7", "read_file", "success"));
    return timeline;
  }

  test("serialize keeps toolTimeline; restore brings it back identically", () => {
    const message: ChatTimelineMessage = {
      id: "assistant-1",
      role: "assistant",
      content: "done",
      status: "ready",
      createdAt: 1,
      toolTimeline: builtTimeline(),
    };
    const [serialized] = serializeSessionMessages([message]);
    expect(serialized.toolTimeline).toBeDefined();
    // Simulate disk round-trip (JSON, as the Rust layer persists it).
    const overWire = JSON.parse(JSON.stringify(serialized)) as ChatTimelineMessage;
    const restored = restoreSessionMessage(overWire);
    expect(restored.toolTimeline).toEqual(message.toolTimeline);
    expect(countToolRows(restored.toolTimeline!, "call-7")).toBe(1);
  });

  // The Rust persistence boundary (src-tauri/src/tool_timeline.rs) accepts
  // exactly these kinds — this list is pinned there by
  // `every_supported_kind_round_trips_in_one_timeline`. The two sides must
  // never drift: a kind the frontend persists but Rust does not know is
  // silently dropped on save with a "dropped malformed timeline item" warning.
  test("every frontend-persistable item kind survives save → JSON → restore", () => {
    const timeline: ToolTimeline = {
      schemaVersion: 1,
      host: CHAT_HOST,
      items: [
        { kind: "progress", id: "p1", content: "Working." },
        {
          kind: "toolGroup",
          id: "g1",
          title: "Tool work",
          tools: [
            {
              toolCallId: "call-1",
              toolName: "read_file",
              status: "success",
              target: { summary: "Read main.ts" },
              correlation: { toolCallId: "call-1" },
            },
          ],
        },
        {
          kind: "checkpoint",
          id: "checkpoint-1",
          checkpoint: { checkpointId: "twc-1", collapsedPairs: 2, retainedPairs: 1 },
        },
        {
          kind: "compactionRequired",
          id: "compaction-1",
          compaction: {
            sessionId: "sess-child-1",
            requestId: "req-1",
            committedBaselineTokens: 210_000,
            liveWorkspaceTokens: 40_200,
            projectedTokens: 244_000,
            triggerThreshold: 200_000,
            reclaimedPairs: 3,
            projectedTokensAfterReclaim: 221_000,
          },
        },
        {
          kind: "anchor",
          id: "anchor-1",
          anchor: { segmentIndex: 2, status: "recorded", anchorId: "anchor-abc" },
        },
        {
          kind: "artifactLink",
          id: "artifact-link-1",
          artifactType: "implementation_plan",
          label: "Implement paste modal",
          planId: "plan-1",
        },
        {
          kind: "diffCard",
          id: "diff-1",
          path: "src/main.ts",
          added: 12,
          removed: 3,
          lifecycle: "applied",
        },
        {
          kind: "imageCard",
          id: "img-1",
          status: "ready",
          providerId: "openai-images",
          path: "img-1.png",
          imageBase64: "a very large frame",
          partial: true,
        },
      ],
    };
    const message: ChatTimelineMessage = {
      id: "assistant-all-kinds",
      role: "assistant",
      content: "done",
      status: "ready",
      createdAt: 1,
      toolTimeline: timeline,
    };

    // Save path (stripTimelineImageFrames runs inside serializeSessionMessages).
    const [serialized] = serializeSessionMessages([message]);
    // The wire is JSON, as the Rust layer persists it. EVERY kind crosses the
    // Rust persistence boundary — this exact list is pinned on the Rust side
    // by `every_supported_kind_round_trips_in_one_timeline` — so nothing is
    // quarantined on save with a "dropped malformed timeline item" warning.
    const persistedKinds = serialized.toolTimeline!.items.map((item) => item.kind);
    expect(persistedKinds).toEqual([
      "progress",
      "toolGroup",
      "checkpoint",
      "compactionRequired",
      "anchor",
      "artifactLink",
      "diffCard",
      "imageCard",
    ]);
    // The wire is JSON, as the Rust layer persists it.
    const overWire = JSON.parse(JSON.stringify(serialized)) as ChatTimelineMessage;
    // Load path (normalizeToolTimeline runs inside restoreSessionMessage).
    const restored = restoreSessionMessage(overWire);

    // Timeline anchor rows survive restore; durable hydration deduplicates
    // them by stable anchor id rather than dropping valid saved evidence.
    expect(restored.toolTimeline!.items.map((item) => item.kind)).toEqual([
      "progress",
      "toolGroup",
      "checkpoint",
      "compactionRequired",
      "anchor",
      "artifactLink",
      "diffCard",
      "imageCard",
    ]);
    // Nothing else was quarantined: every surviving item kept its identity.
    expect(restored.toolTimeline!.items.map((item) => item.id)).toEqual([
      "p1",
      "g1",
      "checkpoint-1",
      "compaction-1",
      "anchor-1",
      "artifact-link-1",
      "diff-1",
      "img-1",
    ]);
    // The image card kept its identity and path; the frame never reached the
    // session file, and the partial marker settled.
    const imageCard = restored.toolTimeline!.items.find(
      (item): item is Extract<ToolTimelineItem, { kind: "imageCard" }> => item.kind === "imageCard",
    );
    expect(imageCard?.path).toBe("img-1.png");
    expect(imageCard?.imageBase64).toBeUndefined();
    expect(imageCard?.partial).toBe(false);

    // Rehydration must not append a second copy of the saved anchor.
    const hydrated = hydratePersistedAnchorRows(
      [{ ...restored, requestId: "req-1" }],
      [{
        anchorId: "anchor-abc",
        sessionId: TEST_SESSION_ID,
        requestId: "req-1",
        runId: "run-1",
        route: "chat",
        createdAt: "2026-01-01T00:00:00Z",
        segmentIndex: 2,
        toolCallCount: 9,
        evidenceRefCount: 4,
        contextPressureAtCreation: 80,
        triggerReason: "context_pressure",
        validationStatus: "validated",
      }],
      TEST_SESSION_ID,
    );
    const anchorRow = hydrated[0].toolTimeline!.items.find((item) => item.kind === "anchor");
    expect(anchorRow && anchorRow.kind === "anchor" && anchorRow.anchor.anchorId).toBe("anchor-abc");
    expect(hydrated[0].toolTimeline!.items.filter((item) => item.kind === "anchor")).toHaveLength(1);
  });

  test("persists the owner request id and hydrates durable anchors without cross-session rows", () => {
    const message: ChatTimelineMessage = {
      id: "assistant-anchor",
      role: "assistant",
      content: "done",
      status: "ready",
      requestId: "request-anchor",
      createdAt: 1,
    };
    const [serialized] = serializeSessionMessages([message]);
    expect(serialized.requestId).toBe("request-anchor");
    const record = {
      anchorId: "anchor-1",
      sessionId: "session-anchor",
      requestId: "request-anchor",
      runId: "request-anchor",
      route: "local",
      createdAt: "2026-08-08T00:00:00Z",
      segmentIndex: 1,
      toolCallCount: 1,
      evidenceRefCount: 1,
      contextPressureAtCreation: 82,
      triggerReason: "call_count",
      validationStatus: "valid",
    };
    const restored = restoreSessionMessage(JSON.parse(JSON.stringify(serialized)) as ChatTimelineMessage);
    const hydrated = hydratePersistedAnchorRows(
      [restored],
      [record, { ...record, anchorId: "anchor-other", sessionId: "session-other", segmentIndex: 2 }],
      "session-anchor",
    );
    expect(hydrated[0].toolTimeline?.items.filter((item) => item.kind === "anchor")).toHaveLength(1);
  });
});

// --- live path: pre-tool prose leaves model-facing content -----------------

describe("live assembler moves pre-tool prose OUT of model-facing content", () => {
  function setupHost(hostId: string): void {
    resetToolTimelineAssemblerState();
    useStreamingMessageStore.getState().clearStream();
    chatStore.setState({
      messages: [{ id: hostId, role: "assistant", content: "", status: "streaming", createdAt: 1 }],
      interactionMode: "caveman",
    });
  }

  // Mirrors the finalization in chatHistoryStore.sendMessage so the test exercises
  // the exact boundary logic the real send path uses.
  function finalizeHost(hostId: string, runContent: string): void {
    const streaming = useStreamingMessageStore.getState();
    const hadFlush = streaming.flushedContentLength > 0;
    const content = finalAssistantContent(streaming.modelFacingContent(), hadFlush, runContent);
    chatStore.setState((state) => ({
      messages: state.messages.map((message) =>
        message.id === hostId ? { ...message, content, status: "ready" } : message,
      ),
    }));
  }

  function hostMessage(hostId: string): ChatTimelineMessage {
    return chatStore.getState().messages.find((message) => message.id === hostId)!;
  }

  test("prose -> toolCallStarted: prose is in progress, NOT in message.content / payload", () => {
    const hostId = "assistant-live-1";
    setupHost(hostId);
    const prose = "Let me check the directory first.";
    // streamed pre-tool prose arrives first
    useStreamingMessageStore.getState().startStream(hostId);
    useStreamingMessageStore.getState().appendContent(prose);

    ingestExecutionEvent({
      type: "toolCallStarted",
      toolCallId: "live-call-1",
      toolName: "list_directory",
      status: "pending",
      requestId: "live-req-1",
      hostMessageId: hostId,
      targetView: { path: "E:\\src", summary: "List E:\\src" },
    });

    // prose captured into the timeline progress item
    const timeline = hostMessage(hostId).toolTimeline!;
    expect(timeline.items[0].kind).toBe("progress");
    expect(progressItems(timeline)[0].content).toBe(prose);

    // finalize and prove the model-facing content excludes the prose
    finalizeHost(hostId, /* runContent (full, contaminated) */ prose);
    const finalized = hostMessage(hostId);
    expect(finalized.content).not.toContain(prose);
    expect(finalized.content).toBe(""); // ended on a tool, no post-tool answer

    const history = JSON.stringify(toModelHistory([finalized]));
    expect(history).not.toContain(prose);
    const payload = JSON.stringify(buildPayloadMessages("sys", [finalized]));
    expect(payload).not.toContain(prose);
  });

  test("prose -> tool -> final answer: progress has only prose, content has only the answer", () => {
    const hostId = "assistant-live-2";
    setupHost(hostId);
    const prose = "Let me check the directory first.";
    const answer = "The directory has three files.";
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);
    streaming.appendContent(prose);

    ingestExecutionEvent({
      type: "toolCallStarted",
      toolCallId: "live-call-2",
      toolName: "run_command",
      status: "pending",
      requestId: "live-req-2",
      hostMessageId: hostId,
      targetView: { commandPreview: "ls", summary: "Ran ls" },
    });
    ingestExecutionEvent({
      type: "toolExecuted",
      toolCallId: "live-call-2",
      toolName: "run_command",
      ok: true,
      status: "success",
      requestId: "live-req-2",
      hostMessageId: hostId,
      runtime: "powershell",
      targetView: { commandPreview: "ls", summary: "Ran ls" },
      outputView: { stdout: "a.ts b.ts c.ts", exitCode: 0 },
    });

    // post-tool final answer streams in
    useStreamingMessageStore.getState().appendContent(answer);
    finalizeHost(hostId, prose + answer);

    const finalized = hostMessage(hostId);
    const timeline = finalized.toolTimeline!;
    // progress holds only the pre-tool prose
    expect(progressItems(timeline).map((item) => item.content)).toEqual([prose]);
    // model-facing content holds only the final answer
    expect(finalized.content).toBe(answer);
    expect(finalized.content).not.toContain(prose);

    const history = JSON.stringify(toModelHistory([finalized]));
    expect(history).toContain(answer);
    expect(history).not.toContain(prose);
    // Tool target and output DO reach model history now, as a bounded evidence
    // record — the prose narration above still does not. Raw structure stays out:
    // the model gets a rendered line, never the serialized timeline field names.
    expect(history).toContain("a.ts b.ts c.ts");
    expect(history).not.toContain("exitCode");
    expect(history).not.toContain("toolCallId");
    // ...and they are present on the tool row
    expect(findToolCall(timeline, "live-call-2")!.output?.stdout).toBe("a.ts b.ts c.ts");
    expect(findToolCall(timeline, "live-call-2")!.runtime).toBe("powershell");
  });

  test("late progress flush after finalization removes prose from persisted assistant content", () => {
    const hostId = "assistant-live-race";
    setupHost(hostId);
    const prose = "Let me inspect before answering.";
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);
    streaming.appendContent(prose);

    finalizeHost(hostId, prose);
    expect(hostMessage(hostId).content).toBe(prose);

    ingestExecutionEvent({
      type: "toolCallStarted",
      toolCallId: "live-call-race",
      toolName: "read_file",
      status: "pending",
      requestId: "live-req-race",
      hostMessageId: hostId,
      targetView: { path: "src/App.tsx", summary: "Read src/App.tsx" },
    });

    const finalized = hostMessage(hostId);
    expect(progressItems(finalized.toolTimeline!).map((item) => item.content)).toEqual([prose]);
    expect(finalized.content).toBe("");
    expect(JSON.stringify(toModelHistory([finalized]))).not.toContain(prose);
  });

  test("continuations preserve answers before new reasoning and survive recovery", () => {
    const hostId = "assistant-continuation";
    setupHost(hostId);
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);
    const answer = "## Status\n\n**Still working**\n\n```mermaid\ngraph TD\n A --> B\n```";
    streaming.appendReasoning("First review.");
    streaming.appendContent(answer);
    const continuation = {
      type: "toolLoopIntervention",
      hostMessageId: hostId,
      interventionKind: "tool_loop_continuation",
      trigger: "session_goal_unmet",
    };
    ingestExecutionEvent(continuation);
    ingestExecutionEvent(continuation);
    streaming.appendReasoning("Second review.");
    expect(hostMessage(hostId).toolTimeline!.items.map((item) => item.kind))
      .toEqual(["reasoning", "progress", "reasoning"]);
    expect(progressItems(hostMessage(hostId).toolTimeline!)[0].content).toBe(answer);
    expect(streaming.modelFacingContent(hostId)).toBe("");
    streaming.appendContent("Abandoned answer");
    streaming.resetToCommittedBoundary(hostId);
    expect(hostMessage(hostId).toolTimeline!.items.map((item) => item.kind))
      .toEqual(["reasoning", "progress"]);
    streaming.appendReasoning("Replacement review.");
    streaming.appendContent("Final answer");
    expect(progressItems(hostMessage(hostId).toolTimeline!).map((item) => item.content)).toEqual([answer]);
    expect(streaming.modelFacingContent(hostId)).toBe("Final answer");
  });

  test("continuation without reasoning separates successive answers", () => {
    const hostId = "assistant-no-reasoning-continuation";
    setupHost(hostId);
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);
    streaming.appendContent("First answer");
    ingestExecutionEvent({ type: "toolLoopIntervention", hostMessageId: hostId,
      interventionKind: "tool_loop_continuation", trigger: "orphaned_narration" });
    streaming.appendContent("Second answer");
    expect(progressItems(hostMessage(hostId).toolTimeline!).map((item) => item.content)).toEqual(["First answer"]);
    expect(streaming.modelFacingContent(hostId)).toBe("Second answer");
  });

  test("reasoning lands in one row that grows, not a row per sentence", () => {
    const hostId = "assistant-live-reasoning";
    setupHost(hostId);
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);

    streaming.appendReasoning("Read the renderer tests first.\n");
    const opened = hostMessage(hostId).toolTimeline!.items;
    expect(opened.map((item) => item.kind)).toEqual(["reasoning"]);
    const rowId = opened[0].id;

    streaming.appendReasoning("Check the store subscription next.\n");
    streaming.appendReasoning(
      "This line is long and discursive, which the old narration-mining filter would have dropped outright.\n",
    );

    // One round is one row. It is rewritten as the tokens land, so the thinking
    // appears where it will stay instead of being staged and moved later.
    const items = hostMessage(hostId).toolTimeline!.items;
    expect(items).toHaveLength(1);
    expect(items[0].id).toBe(rowId);
    expect(items[0]).toMatchObject({
      kind: "reasoning",
      content:
        "Read the renderer tests first.\nCheck the store subscription next.\n"
        + "This line is long and discursive, which the old narration-mining filter would have dropped outright.",
    });
  });

  test("reasoning-content-reasoning keeps token arrival order, without promoting transport commits", () => {
    const hostId = "assistant-interleaved-worker";
    setupHost(hostId);
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);

    streaming.appendReasoning("First review.");
    streaming.appendContent("I'll inspect the broker next.");
    streaming.appendReasoning("Wait, double-check the state root.");
    streaming.appendReasoning(" Then report.");

    const items = hostMessage(hostId).toolTimeline!.items;
    expect(items.map((item) => item.kind)).toEqual(["reasoning", "progress", "reasoning"]);
    expect(items.map((item) => item.content)).toEqual([
      "First review.",
      "I'll inspect the broker next.",
      "Wait, double-check the state root. Then report.",
    ]);
    // Rendering has pinned the earlier narration, but transport recovery and
    // the model-facing raw round have NOT been committed by a type switch.
    expect(streaming.modelFacingContent(hostId)).toBe("I'll inspect the broker next.");
    expect(streaming.presentationContent(hostId)).toBe("");
    expect(streaming.getStreamSnapshot(hostId)?.flushedContentLength).toBe(0);
    expect(streaming.getStreamSnapshot(hostId)?.committedReasoningLength).toBe(0);

    streaming.appendContent("Actual answer.");
    expect(streaming.presentationContent(hostId)).toBe("Actual answer.");
    expect(hostMessage(hostId).toolTimeline!.items.map((item) => item.kind))
      .toEqual(["reasoning", "progress", "reasoning"]);

    // A provider retry rejects that whole uncommitted attempt, including the
    // earlier reasoning rows closed by channel changes and pinned narration.
    streaming.resetToCommittedBoundary(hostId);
    expect(hostMessage(hostId).toolTimeline!.items).toEqual([]);
    expect(streaming.modelFacingContent(hostId)).toBe("");
    streaming.appendReasoning("Replacement thought.");
    streaming.appendContent("Replacement answer.");
    expect(hostMessage(hostId).toolTimeline!.items.map((item) => item.kind))
      .toEqual(["reasoning"]);
    expect(streaming.presentationContent(hostId)).toBe("Replacement answer.");
  });

  test("a tool boundary commits already-pinned prose exactly once", () => {
    const hostId = "assistant-interleaved-tool";
    setupHost(hostId);
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);
    streaming.appendReasoning("Plan.");
    streaming.appendContent("Checking now.");
    streaming.appendReasoning("One concern.");

    ingestExecutionEvent({
      type: "toolCallStarted",
      toolCallId: "interleaved-call",
      toolName: "read_file",
      status: "pending",
      requestId: "interleaved-req",
      hostMessageId: hostId,
      targetView: { summary: "Read broker" },
    });
    expect(hostMessage(hostId).toolTimeline!.items.map((item) => item.kind))
      .toEqual(["reasoning", "progress", "reasoning", "toolGroup"]);
    expect(progressItems(hostMessage(hostId).toolTimeline!)).toHaveLength(1);
    expect(streaming.modelFacingContent(hostId)).toBe("");
    streaming.appendReasoning("Post-tool reasoning.");
    streaming.resetToCommittedBoundary(hostId);
    expect(hostMessage(hostId).toolTimeline!.items.map((item) => item.kind))
      .toEqual(["reasoning", "progress", "reasoning", "toolGroup"]);
  });

  test("attached worker cumulative token notifications preserve each channel switch", () => {
    const hostId = "assistant-attached-worker-tokens";
    setupHost(hostId);
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);
    // App.tsx receives cumulative content/reasoning strings from its attached
    // worker adapter. They must follow exactly the same timeline as Main.
    notifyStreamingMessage(hostId, "", "First thought", "reasoning");
    notifyStreamingMessage(hostId, "Visible update", "First thought", "content");
    notifyStreamingMessage(hostId, "Visible update", "First thoughtSecond thought", "reasoning");
    expect(hostMessage(hostId).toolTimeline!.items.map((item) => item.kind))
      .toEqual(["reasoning", "progress", "reasoning"]);
    expect(progressItems(hostMessage(hostId).toolTimeline!)[0].content).toBe("Visible update");
    expect(streaming.presentationContent(hostId)).toBe("");
    expect(streaming.modelFacingContent(hostId)).toBe("Visible update");
    notifyStreamingMessage(hostId, "Visible updateReport complete", "First thoughtSecond thought", "content");
    expect(streaming.presentationContent(hostId)).toBe("Report complete");
    expect(finalAssistantContent(streaming.presentationContent(hostId), true, "Visible updateReport complete"))
      .toBe("Report complete");
  });

  test("a round's reasoning is placed whole, ahead of the narration and the call it led to", () => {
    const hostId = "assistant-round-reasoning";
    setupHost(hostId);
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);

    // Long, discursive, mid-sentence — the shape real reasoning actually has,
    // and the shape the old narration-mining filter threw away entirely.
    const reasoning =
      "So bun is installed on PATH. I should run the bun tests first to get a "
      + "baseline before starting, otherwise I cannot tell which failures I caused.";
    streaming.appendReasoning(`${reasoning}\n`);
    streaming.appendContent("Let me get a baseline by running the bun tests.");

    ingestExecutionEvent({
      type: "toolCallStarted",
      toolCallId: "call-baseline",
      toolName: "run_command",
      status: "pending",
      requestId: "round-req-1",
      hostMessageId: hostId,
      targetView: { path: "E:\\src", summary: "bun test tests" },
    });

    const items = hostMessage(hostId).toolTimeline!.items;
    expect(items.map((item) => item.kind)).toEqual(["reasoning", "progress", "toolGroup"]);
    expect(items[0]).toMatchObject({ kind: "reasoning", content: reasoning });
    expect(items[1]).toMatchObject({
      kind: "progress",
      content: "Let me get a baseline by running the bun tests.",
    });
  });
});

// --- 9. model-payload exclusion --------------------------------------------

describe("model-facing payload excludes timeline artifacts", () => {
  const assistant: ChatTimelineMessage = {
    id: "assistant-1",
    role: "assistant",
    content: "The visible answer.",
    reasoningContent: "SECRET_REASONING",
    status: "ready",
    createdAt: 1,
    toolTimeline: (() => {
      let timeline = createTimeline(CHAT_HOST);
      timeline = applyRawEvent(timeline, startedPending("call-8", "run_command", { commandPreview: "PROGRESS_NARRATION_LEAK", summary: "Ran" }));
      timeline = applyRawEvent(
        timeline,
        executed("call-8", "run_command", "success", { outputView: { stdout: "RAW_TOOL_IO" } }),
        "PROSE_NARRATION",
      );
      return timeline;
    })(),
  };
  const user: ChatTimelineMessage = { id: "u1", role: "user", content: "do the thing", status: "ready", createdAt: 0 };

  // Tool *evidence* is now deliberately replayed into model history: a bounded
  // record of which tools ran, against what, and what came back. Withholding it
  // was what let a model contradict its own verified findings across turns —
  // it saw its prose conclusion with none of the evidence behind it.
  //
  // The rest of the exclusion stands unchanged: no timeline structure, no
  // reasoning, no narration prose, and still exactly { role, content }. Secret
  // egress is not governed here — `apply_secret_policy` (inference.rs) vaults or
  // redacts every detected secret in the whole message array before any provider
  // sees it, and that gate is what this replay relies on.
  test("toModelHistory emits only role+content; no timeline/reasoning/narration", () => {
    const history = toModelHistory([user, assistant]);
    const serialized = JSON.stringify(history);
    expect(serialized).not.toContain("toolTimeline");
    expect(serialized).not.toContain("SECRET_REASONING");
    expect(serialized).not.toContain("PROSE_NARRATION");
    // each message is exactly { role, content }
    for (const entry of history) {
      expect(Object.keys(entry).sort()).toEqual(["content", "role"]);
    }
    const last = history[history.length - 1].content as string;
    expect(last).toContain("The visible answer.");
    expect(last).toContain("RAW_TOOL_IO");
  });

  test("buildPayloadMessages (system + history) likewise excludes artifacts", () => {
    const payload = buildPayloadMessages("system prompt", [user, assistant]);
    const serialized = JSON.stringify(payload);
    expect(serialized).not.toContain("toolTimeline");
    expect(serialized).not.toContain("SECRET_REASONING");
    expect(serialized).not.toContain("PROSE_NARRATION");
    for (const entry of payload) {
      expect(Object.keys(entry).sort()).toEqual(["content", "role"]);
    }
  });
});

// --- plan artifact collapse ------------------------------------------------

describe("planArtifactCreated collapse at gate-time", () => {
  function setupHost(hostId: string): void {
    resetToolTimelineAssemblerState();
    useStreamingMessageStore.getState().clearStream();
    chatStore.setState({
      activeRequestId: "plan-req-1",
      activeAssistantMessageId: hostId,
      messages: [{ id: hostId, role: "assistant", content: "", status: "streaming", createdAt: 1 }],
      interactionMode: "agentic",
    });
    activateRuntime("plan-req-1", hostId);
  }

  function hostMessage(hostId: string): ChatTimelineMessage {
    return chatStore.getState().messages.find((message) => message.id === hostId)!;
  }

  test("streaming path: exact prose match collapses to artifact link and clears model-facing content", () => {
    const hostId = "assistant-plan-1";
    setupHost(hostId);
    
    const planMarkdown = "# Implementation Plan\n\nHere are some very long details to ensure the length is well over 40 characters so it matches.";
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);
    streaming.appendContent(planMarkdown);
    
    // Simulate plan artifact creation event (which triggers the collapse)
    ingestExecutionEvent({
      type: "planArtifactCreated",
      requestId: "plan-req-1",
      payload: { markdown: planMarkdown, planId: "plan-123" }
    });
    
    const message = hostMessage(hostId);
    const timeline = message.toolTimeline!;
    
    // Timeline should have one artifact item, no progress items
    expect(timeline.items).toHaveLength(1);
    expect(timeline.items[0].kind).toBe("artifactLink");
    if (timeline.items[0].kind === "artifactLink") {
      expect(timeline.items[0].artifactType).toBe("implementation_plan");
      expect(timeline.items[0].planId).toBe("plan-123");
    }
    
    // Content should be removed from model-facing content
    expect(streaming.modelFacingContent()).toBe("");
    expect(message.content).toBe("");
  });

  test("finalized path: exact content match collapses to artifact link and clears finalized content", () => {
    const hostId = "assistant-plan-2";
    setupHost(hostId);
    
    const planMarkdown = "# Implementation Plan\n\nHere are some very long details to ensure the length is well over 40 characters so it matches.";
    
    // Finalize the message with the plan markdown
    chatStore.setState((state) => ({
      messages: state.messages.map((message) =>
        message.id === hostId ? { ...message, content: planMarkdown, status: "ready" } : message,
      ),
    }));
    
    // Ensure the stream is NOT active for this host
    useStreamingMessageStore.getState().clearStream();
    
    // Simulate plan artifact creation event
    ingestExecutionEvent({
      type: "planArtifactCreated",
      requestId: "plan-req-1",
      payload: { markdown: planMarkdown, planId: "plan-456" }
    });
    
    const message = hostMessage(hostId);
    const timeline = message.toolTimeline!;
    
    expect(timeline.items).toHaveLength(1);
    expect(timeline.items[0].kind).toBe("artifactLink");
    if (timeline.items[0].kind === "artifactLink") {
      expect(timeline.items[0].planId).toBe("plan-456");
    }
    
    // The finalized content should be cleared out since it was fully subsumed by the plan link
    expect(message.content).toBe("");
  });

  test("streaming path: no match keeps the prose as progress narration", () => {
    const hostId = "assistant-plan-3";
    setupHost(hostId);
    
    const prose = "I will now plan this out.";
    const planMarkdown = "# Implementation Plan\n\nSome details.";
    const streaming = useStreamingMessageStore.getState();
    streaming.startStream(hostId);
    streaming.appendContent(prose);
    
    ingestExecutionEvent({
      type: "planArtifactCreated",
      requestId: "plan-req-1",
      payload: { markdown: planMarkdown, planId: "plan-789" }
    });
    
    const message = hostMessage(hostId);
    const timeline = message.toolTimeline!;
    
    expect(timeline.items).toHaveLength(1);
    expect(timeline.items[0].kind).toBe("progress");
  });
});

// ---------------------------------------------------------------------------
// Retention bounds (heap-growth guard): string caps at ingestion + window
// pruning of older terminal records into lightweight summaries.
// ---------------------------------------------------------------------------

describe("timeline retention bounds", () => {
  test("answer source survives timeline transfer, retention, and persistence intact", async () => {
    const { flushProgress, pruneTimelineForRetention } = await import("../src/lib/toolTimeline");
    const content = "    indented code\n\n```html\n<div>" + "x".repeat(25_000) + "</div>\n```\n\n";
    const timeline = flushProgress(createTimeline(CHAT_HOST), content);
    expect(progressItems(timeline)[0].content === content).toBe(true);
    const retained = pruneTimelineForRetention(timeline, 0);
    expect(progressItems(retained)[0].content === content).toBe(true);
    const [serialized] = serializeSessionMessages([{
      id: CHAT_HOST.messageId, role: "assistant", content: "", status: "ready", createdAt: 1, toolTimeline: retained,
    }]);
    const restored = restoreSessionMessage(JSON.parse(JSON.stringify(serialized)));
    expect(progressItems(restored.toolTimeline!)[0].content === content).toBe(true);
  });

  test("large output strings are capped at ingestion", async () => {
    const { TIMELINE_STRING_CAPS } = await import("../src/lib/toolTimeline");
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, startedRunning("call-cap", "run_command", { summary: "Run big" }));
    timeline = applyRawEvent(
      timeline,
      executed("call-cap", "run_command", "success", {
        outputView: { stdout: "x".repeat(TIMELINE_STRING_CAPS.outputChars + 5_000), exitCode: 0 },
      }),
    );
    const row = findToolCall(timeline, "call-cap")!;
    expect(row.output?.stdout?.length ?? 0).toBeLessThan(TIMELINE_STRING_CAPS.outputChars + 200);
    expect(row.output?.stdout).toContain("truncated");
    expect(row.output?.exitCode).toBe(0);
  });

  test("pruning keeps the recent window full and summarizes older terminal rows", async () => {
    const { pruneTimelineForRetention } = await import("../src/lib/toolTimeline");
    let timeline = createTimeline(CHAT_HOST);
    const total = 130;
    for (let index = 0; index < total; index += 1) {
      const id = `call-prune-${index}`;
      timeline = applyRawEvent(timeline, startedRunning(id, "run_command", { summary: `Run ${index}` }));
      timeline = applyRawEvent(
        timeline,
        executed(id, "run_command", "success", { outputView: { stdout: `output ${index}`, exitCode: 0 } }),
      );
      // Force one item per call by inserting progress between groups.
      timeline = applyRawEvent(timeline, startedRunning(`${id}-b`, "read_file", { summary: `Read ${index}` }), `step ${index}`);
      timeline = applyRawEvent(timeline, executed(`${id}-b`, "read_file", "success", { outputView: { text: `body ${index}` } }));
    }
    const pruned = pruneTimelineForRetention(timeline, 100);
    expect(pruned.items.length).toBe(timeline.items.length);
    // Oldest tool row: heavy payloads dropped, identity/status/timestamps kept.
    const first = pruned.items.find((item) => item.kind === "toolGroup")!;
    if (first.kind !== "toolGroup") throw new Error("expected toolGroup");
    const oldRow = first.tools[0];
    expect(oldRow.detailPruned).toBe(true);
    expect(oldRow.output?.stdout).toBeUndefined();
    expect(oldRow.output?.exitCode).toBe(0);
    expect(oldRow.toolCallId).toBe("call-prune-0");
    expect(oldRow.status).toBe("success");
    expect(oldRow.updatedAt).toBeDefined();
    // Newest rows keep full payloads.
    const last = [...pruned.items].reverse().find((item) => item.kind === "toolGroup")!;
    if (last.kind !== "toolGroup") throw new Error("expected toolGroup");
    const newRow = last.tools[last.tools.length - 1];
    expect(newRow.detailPruned).toBeUndefined();
    expect(newRow.output?.text).toBeDefined();
  });

  test("pruning never strips a live (non-terminal) row and is identity-preserving when under the window", async () => {
    const { pruneTimelineForRetention, summarizeToolCallDetail } = await import("../src/lib/toolTimeline");
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, startedRunning("call-live", "run_command", { summary: "Running now" }));
    const untouched = pruneTimelineForRetention(timeline, 100);
    expect(untouched).toBe(timeline);
    const liveRow = findToolCall(timeline, "call-live")!;
    expect(summarizeToolCallDetail(liveRow)).toBe(liveRow);
  });
});

describe("WS8 anchor rows", () => {
  const gateFired = (extra: Record<string, unknown> = {}): ExecutionEvent => ({
    type: "synthesisGateFired",
    requestId: "chat-req-1",
    hostMessageId: "assistant-1",
    segmentIndex: 1,
    triggerReason: "call_count",
    toolCallsExecuted: 25,
    ...extra,
  });
  const anchorCreated = (extra: Record<string, unknown> = {}): ExecutionEvent => ({
    type: "segmentAnchorCreated",
    requestId: "chat-req-1",
    hostMessageId: "assistant-1",
    anchorId: "anchor-1",
    segmentIndex: 1,
    triggerReason: "call_count",
    toolCallCount: 25,
    evidenceRefCount: 7,
    validationStatus: "accepted",
    contextPressureAtCreation: 62,
    ...extra,
  });

  test("the gate opens one row and the anchor settles it in place", () => {
    // Previously the only trace of a synthesis was its raw JSON streaming into
    // the message body; the events were emitted but nothing rendered them.
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, gateFired());
    const running = timeline.items.filter((item) => item.kind === "anchor");
    expect(running).toHaveLength(1);
    if (running[0].kind !== "anchor") throw new Error("expected anchor");
    expect(running[0].anchor.status).toBe("running");
    expect(running[0].anchor.segmentIndex).toBe(1);

    timeline = applyRawEvent(timeline, anchorCreated());
    const settled = timeline.items.filter((item) => item.kind === "anchor");
    expect(settled).toHaveLength(1);
    if (settled[0].kind !== "anchor") throw new Error("expected anchor");
    expect(settled[0].anchor.status).toBe("recorded");
    expect(settled[0].anchor.evidenceRefCount).toBe(7);
    expect(settled[0].anchor.contextPressureAtCreation).toBe(62);
  });

  test("a rejection closes the open row instead of appending a second one", () => {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, gateFired());
    timeline = applyRawEvent(timeline, {
      type: "synthesisTurnRejected",
      requestId: "chat-req-1",
      hostMessageId: "assistant-1",
      reason: "missing_findings",
      phase: "first_attempt",
    });

    const rows = timeline.items.filter((item) => item.kind === "anchor");
    expect(rows).toHaveLength(1);
    if (rows[0].kind !== "anchor") throw new Error("expected anchor");
    expect(rows[0].anchor.status).toBe("rejected");
    expect(rows[0].anchor.rejectedReason).toBe("missing_findings");
    // The segment index came from the opening event; rejection carries none.
    expect(rows[0].anchor.segmentIndex).toBe(1);
  });

  test("separate segments get separate rows", () => {
    let timeline = createTimeline(CHAT_HOST);
    timeline = applyRawEvent(timeline, gateFired({ segmentIndex: 1 }));
    timeline = applyRawEvent(timeline, anchorCreated({ segmentIndex: 1 }));
    timeline = applyRawEvent(timeline, gateFired({ segmentIndex: 2 }));
    timeline = applyRawEvent(timeline, anchorCreated({ segmentIndex: 2, anchorId: "anchor-2" }));

    const rows = timeline.items.filter((item) => item.kind === "anchor");
    expect(rows).toHaveLength(2);
    expect(rows.map((row) => (row.kind === "anchor" ? row.anchor.segmentIndex : 0))).toEqual([1, 2]);
  });
});
