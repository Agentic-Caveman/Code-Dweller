// ---------------------------------------------------------------------------
// Agentic Caveman send-routing contracts: the fake queued-task path is gone.
//
// Source-level contracts pin the routing shape (no placeholder task creation,
// no raw notice strings); behavioral tests prove the raw notice can never
// reach the model payload or saved sessions even if one exists in old data.
// ---------------------------------------------------------------------------

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  appendToLastUserPayloadMessage,
  buildPayloadMessages,
  finalizeVisibleAssistantContent,
  extractAnchoredPlanningMode,
  isReasoningOnlyEmptyStop,
  serializeSessionMessages,
  toModelHistory,
  type ChatTimelineMessage,
} from "../src/stores/chatHistoryStore";

const storeSource = readFileSync("src/stores/chatHistoryStore.ts", "utf-8");

describe("agentic send routing source contracts", () => {
  test("a welcome-screen send establishes its session before live inference", () => {
    const sendStart = storeSource.indexOf("sendMessage: async");
    const ensureSession = storeSource.indexOf("if (!get().incognito) await get().ensureSession();", sendStart);
    const liveInference = storeSource.indexOf(".startStream(payloadMessages, resolvedParams, requestId", sendStart);

    expect(sendStart).toBeGreaterThanOrEqual(0);
    expect(ensureSession).toBeGreaterThan(sendStart);
    expect(liveInference).toBeGreaterThan(ensureSession);
  });

  test("raw queued-task notice text is gone from the send path", () => {
    expect(storeSource).not.toContain("Queued agentic task");
    expect(storeSource).not.toContain('source: "chat-agentic"');
    // Code Dweller's orphaned placeholder path is gone too — it shares the
    // Agentic Caveman send flow now, creating no fake task and no raw notice.
    expect(storeSource).not.toContain("Queued Code Dweller task");
    expect(storeSource).not.toContain('source: "chat-code"');
  });

  test("promotion is gated on the planning trigger, not the mode alone", () => {
    expect(storeSource).toContain("shouldUseAgenticPlanning({ mode, message: userContent, tasks: useTaskBoardStore.getState().tasks })");
  });

  test("a fired net runs a hidden route-aware classifier", () => {
    expect(storeSource).toContain("classifyAgenticPlanningMode(userContent)");
    expect(storeSource).toContain('if (status.route === "local")');
    expect(storeSource).toContain("AGENTIC_MODE_CLASSIFIER_GRAMMAR");
    expect(storeSource).toContain("grammar: AGENTIC_MODE_CLASSIFIER_GRAMMAR");
    expect(storeSource).toContain("enableTools: false");
    expect(storeSource).toContain("extractAnchoredPlanningMode(run)");
    expect(storeSource).toContain("agentic mode classifier exhausted without FINAL anchor");
    expect(storeSource).toContain('allowedTools: ["select_mode"]');
    expect(storeSource).toContain("maxTokens: 2048");
    expect(storeSource).toContain("returnOnToolCall: true");
    expect(storeSource).toContain("AGENTIC_MODE_CLASSIFIER_TOOL_SYSTEM");
    expect(storeSource).not.toContain("buildPromotionAttachment()");
    expect(storeSource).not.toContain("agenticPlanRequest({");
  });

  test("active chat-stream promotion cannot include the standalone JSON-only directive", () => {
    const plannerSource = readFileSync("src-tauri/src/agentic_planner.rs", "utf-8");
    expect(plannerSource).toContain("fn json_only_directive()");
    expect(plannerSource).toContain("build_planner_messages");
    expect(plannerSource).toContain("build_repair_messages");
    expect(storeSource).not.toContain("json_only_directive");
    expect(storeSource).not.toContain("AGENTIC PLANNING RESPONSE CONTRACT");
    expect(storeSource).not.toContain("Return exactly one JSON object and nothing else");
  });

  test("stage-2 plan output always goes to backend intake", () => {
    expect(storeSource).toContain("buildPlanOnlyInstruction");
    expect(storeSource).toContain("enableTools: false");
    expect(storeSource).toContain("agenticPlan: true");
    expect(storeSource).not.toContain("grammar: AGENTIC_PLAN_JSON_GRAMMAR");
    expect(storeSource).toContain("rawResponse: plannerRoute.kind === \"plan\" ? plannerRoute.planText : planRun.content");
    expect(storeSource).toContain("agenticPlanIntake({");
    expect(storeSource).toContain("describePlanResponse(planResponse)");
  });

  test("stage-2 length finish is treated as truncation, not plan intake", () => {
    expect(storeSource).toContain("planFinishReason === \"length\" || planFinishReason === \"max_tokens\"");
    expect(storeSource).toContain("the planning inference was truncated before it completed");
  });

  test("the agentic planning skill enters the planning pipeline, not the attachment path", () => {
    // AGENTIC-PLAN-ENTRY-001: /agentic-planning must never render planner JSON
    // as a normal tool-enabled answer — it forces the hidden plan stream.
    expect(storeSource).toContain("skill.id === AGENTIC_PLANNING_SKILL_ID");
    expect(storeSource).toContain("forceAgenticPlanning: true");
    expect(storeSource).toContain('planningMode: "plan" | "direct" = forcePlanning ? "plan" : "direct"');
  });

  test("plan-first arming is consumed in every mode and survives no-model turns", () => {
    // PLAN-GATE-001: /plan used to arm, then silently discard the flag outside
    // caveman mode. The gate is now mode-agnostic and only consumed when a
    // model is loaded.
    expect(storeSource).toContain("let planFirstRequested = status.loaded && !forcePlanning && planFirstArmedNow");
    expect(storeSource).toContain("if (planFirstArmedNow && status.loaded) set({ planFirstArmed: false })");
    expect(storeSource).not.toContain('mode === "caveman" &&\n      status.loaded &&\n      get().planFirstArmed');
  });

  test("status follow-ups append task-board context to the payload only", () => {
    expect(storeSource).toContain("looksLikeTaskStateFollowUp(userContent)");
    expect(storeSource).toContain("appendToLastUserPayloadMessage(payloadMessages, taskStateContext)");
  });

  test("planner summary surface never embeds raw soul filenames", () => {
    const plannerIpc = readFileSync("src/ipc/agenticPlanner.ts", "utf-8");
    expect(plannerIpc).not.toContain("CAVEMAN.md");
    expect(plannerIpc).not.toContain("task.taskId");
  });
});

describe("stage-1 planning classifier extraction", () => {
  test("extracts an anchored verdict from visible content", () => {
    expect(extractAnchoredPlanningMode({
      content: "This needs orchestration.\nFINAL: plan",
      reasoningContent: "",
    })).toBe("plan");
  });

  test("extracts an anchored verdict from reasoning content", () => {
    expect(extractAnchoredPlanningMode({
      content: "",
      reasoningContent: "<think>single response</think>\nFINAL: direct",
    })).toBe("direct");
  });

  test("requires the final anchored verdict", () => {
    expect(extractAnchoredPlanningMode({
      content: "FINAL: plan\nBut then more text",
      reasoningContent: "",
    })).toBeNull();
  });

  test("tolerates case and trailing whitespace", () => {
    expect(extractAnchoredPlanningMode({
      content: "short answer\nfinal: DIRECT \n\t",
      reasoningContent: "",
    })).toBe("direct");
  });
});

describe("assistant finalization guards", () => {
  test("reasoning-only empty stop is not a successful assistant completion", () => {
    expect(isReasoningOnlyEmptyStop({
      content: "",
      reasoningContent: "private chain of thought",
      toolCallContent: "",
      done: {
        requestId: "chat-1",
        finishReason: "stop",
        contentLength: 0,
        reasoningLength: 24,
        toolCallLength: 0,
        maxTokens: null,
        route: "local",
      },
    })).toBe(true);

    expect(isReasoningOnlyEmptyStop({
      content: "Visible answer.",
      reasoningContent: "private chain of thought",
      toolCallContent: "",
      done: {
        requestId: "chat-1",
        finishReason: "stop",
        contentLength: 15,
        reasoningLength: 24,
        toolCallLength: 0,
        maxTokens: null,
        route: "local",
      },
    })).toBe(false);
  });

  test("reasoning-only output finalizes to a visible fallback instead of blank ready", () => {
    expect(finalizeVisibleAssistantContent({
      visibleContent: "",
      reasoningContent: "private reasoning only",
      stopped: false,
      hasValidRoutedPlan: false,
    })).toEqual({
      content: "The model did not produce a visible final answer. Code Dweller stopped instead of saving an empty response.",
      fallbackGenerated: true,
    });
  });

  test("tool-loop failure finalizes to a visible fallback instead of blank ready", () => {
    expect(finalizeVisibleAssistantContent({
      visibleContent: "",
      reasoningContent: "",
      stopped: false,
      hasValidRoutedPlan: false,
      toolTimelineItems: 1,
    }).content).toContain("no final answer");
  });

  test("normal assistant content and valid routed plan avoid fallback", () => {
    expect(finalizeVisibleAssistantContent({
      visibleContent: "Visible answer.",
      reasoningContent: "private reasoning",
      stopped: false,
      hasValidRoutedPlan: false,
    })).toEqual({ content: "Visible answer.", fallbackGenerated: false });

    expect(finalizeVisibleAssistantContent({
      visibleContent: "",
      reasoningContent: "private plan wrapper",
      stopped: false,
      hasValidRoutedPlan: true,
    })).toEqual({ content: "", fallbackGenerated: false });
  });
});

function message(partial: Partial<ChatTimelineMessage>): ChatTimelineMessage {
  return {
    id: partial.id ?? "m-1",
    role: partial.role ?? "assistant",
    content: partial.content ?? "",
    status: partial.status ?? "ready",
    createdAt: 0,
    ...partial,
  } as ChatTimelineMessage;
}

const LEGACY_NOTICE = "Queued agentic task task-123. User-facing soul remains CAVEMAN.md.";

describe("legacy raw notices stay out of model history and saved sessions", () => {
  const messages = [
    message({ id: "u-1", role: "user", content: "hello" }),
    message({ id: "n-1", role: "assistant", content: LEGACY_NOTICE, status: "notice" }),
    message({ id: "a-1", role: "assistant", content: "Hi there." }),
  ];

  test("notice messages are excluded from the model payload", () => {
    const payload = buildPayloadMessages("SYSTEM", messages);
    const serialized = JSON.stringify(payload);
    expect(serialized).not.toContain("Queued agentic task");
    expect(serialized).not.toContain("CAVEMAN.md");
    expect(toModelHistory(messages)).toHaveLength(2);
  });

  test("notice messages are excluded from session serialization", () => {
    const serialized = JSON.stringify(serializeSessionMessages(messages));
    expect(serialized).not.toContain("Queued agentic task");
  });
});

describe("appendToLastUserPayloadMessage", () => {
  test("appends context to the last user payload message only", () => {
    const payload = [
      { role: "system" as const, content: "SYS" },
      { role: "user" as const, content: "first" },
      { role: "assistant" as const, content: "reply" },
      { role: "user" as const, content: "what is the status" },
    ];
    const next = appendToLastUserPayloadMessage(payload, "TASK CONTEXT");
    expect(next[1].content).toBe("first");
    expect(next[3].content).toBe("what is the status\n\nTASK CONTEXT");
  });

  test("returns the payload untouched when no user message exists", () => {
    const payload = [{ role: "system" as const, content: "SYS" }];
    expect(appendToLastUserPayloadMessage(payload, "CTX")).toEqual(payload);
  });
});
