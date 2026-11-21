import { beforeEach, describe, expect, test, vi } from "vitest";

/**
 * `agentRunsChanged` must reconcile the WORKER's own transcript, not just the
 * parent's — and the reconciliation must be ID-stable AND bounded.
 *
 * A run session is a chat session of its own. The roster listener used to
 * reconcile only `findChatHistoryStore(parentSessionId)`, so a worker pane's
 * own durable transcript (the one it renders) never converged on the backend's
 * while the pane was open, and the old completion path replaced the whole
 * transcript through `loadSessionById` — discarding the settled answer, the
 * reasoning rows and the tool-timeline presentation state, and briefly showing
 * an OLDER transcript whenever InferenceDone arrived before the commit.
 *
 * Convergence now goes through the bounded transcript delta: only new or
 * changed messages cross IPC, page-bounded by bytes, against a per-message
 * fingerprint manifest. An ordinary completion must NOT trigger a full
 * `load_session` read.
 */

const harness = vi.hoisted(() => ({
  sessionsOnDisk: new Map<string, Record<string, unknown>>(),
  runsByParent: new Map<string, unknown[]>(),
  agentRunsChangedHandlers: new Set<(event: { payload: unknown }) => void>(),
  /** When true, the backend predates the delta command. */
  deltaUnavailable: false,
  loadSessionCalls: 0,
  deltaCalls: 0,
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args?: Record<string, unknown>) => {
    if (command === "load_session") {
      harness.loadSessionCalls += 1;
      return harness.sessionsOnDisk.get((args?.sessionId as string) ?? "") ?? null;
    }
    if (command === "list_agent_runs") {
      return harness.runsByParent.get((args?.parentSessionId as string) ?? "") ?? [];
    }
    if (command === "load_session_transcript_delta") {
      harness.deltaCalls += 1;
      if (harness.deltaUnavailable) {
        throw new Error("command load_session_transcript_delta not found");
      }
      const sessionId = (args?.sessionId as string) ?? "";
      const session = harness.sessionsOnDisk.get(sessionId);
      const messages = (session?.messages as Record<string, unknown>[]) ?? [];
      const known = new Map(
        ((args?.known as { id: string; fingerprint: string }[]) ?? [])
          .map((entry) => [entry.id, entry.fingerprint]),
      );
      const fingerprintOf = (message: Record<string, unknown>) =>
        `${message.id}:${JSON.stringify(message).length}`;
      const changed = messages
        .map((message, durableIndex) => ({ message, durableIndex }))
        .filter(
          ({ message }) => known.get(String(message.id)) !== fingerprintOf(message),
        );
      const maxBytes = (args?.maxBytes as number) ?? 256 * 1024;
      const startIndex = args?.cursor
        ? Number((JSON.parse(args.cursor as string) as { index: number }).index)
        : 0;
      const page: { message: Record<string, unknown>; durableIndex: number }[] = [];
      let bytes = 0;
      let index = startIndex;
      for (; index < changed.length; index += 1) {
        const encoded = JSON.stringify(changed[index].message).length;
        if (page.length > 0 && bytes + encoded > maxBytes) break;
        bytes += encoded;
        page.push(changed[index]);
      }
      const nextIndex = index;
      return {
        sessionId,
        revision: (session?.revision as number) ?? 0,
        messages: page.map((entry) => entry.message),
        indexes: page.map((entry) => entry.durableIndex),
        fingerprints: page.map((entry) => ({
          id: entry.message.id,
          fingerprint: fingerprintOf(entry.message),
        })),
        nextCursor: nextIndex < changed.length
          ? JSON.stringify({ v: 1, revision: (session?.revision as number) ?? 0, index: nextIndex })
          : null,
        full: false,
        meta: {
          updatedAt: (session?.updatedAt as string) ?? "",
          workspaceRoot: (session?.workspaceRoot as string | null) ?? null,
          workspaceSelection: (session?.workspaceSelection as string | null) ?? null,
          activeTakeoverRunId: (session?.activeTakeoverRunId as string | null) ?? null,
        },
      };
    }
    if (command === "inference_get_status") return null;
    return [];
  },
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: async (event: string, handler: (e: { payload: unknown }) => void) => {
    if (event === "agent-runs-changed") {
      harness.agentRunsChangedHandlers.add(handler);
      return () => harness.agentRunsChangedHandlers.delete(handler);
    }
    return () => undefined;
  },
  emit: async () => undefined,
}));

// The roster listener only binds inside a real Tauri runtime; pretend to be one
// for the whole file, before any load can run.
(globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};

import {
  createChatHistoryStore,
  registerChatHistoryStore,
  resetChatHistoryRegistryForTests,
  type ChatHistoryStoreHook,
  type ChatTimelineMessage,
} from "./chatHistoryStore";
import { rebindAgentRunsListenerForTests, useAgentRunStore } from "./agentRunStore";
import {
  convergeWorkerTranscript,
  resetWorkerTranscriptConvergenceForTests,
} from "../lib/workerTranscriptReconciliation";
import { workerTranscriptDeltaClient } from "../lib/workerTranscriptDelta";
import { useInferenceStreamStore } from "./inferenceStreamStore";
import { useSessionRuntimeStore } from "./sessionRuntimeStore";
import { SESSION_SCHEMA_VERSION } from "../lib/sessionMigration";

const PARENT = "sess-parent-1";
const RUN = "sess-run-1";
const RUN_B = "sess-run-2";

function sessionOnDisk(sessionId: string, messages: Record<string, unknown>[]) {
  return {
    sessionId,
    createdAt: new Date().toISOString(),
    updatedAt: new Date().toISOString(),
    title: "CODING 1",
    messages,
    tokenCount: 0,
    contextSize: 0,
    compactBoundaryMessageCount: 0,
    interactionMode: "caveman",
    permissionMode: "ask",
    editPolicy: "ledger",
    revision: 1,
    schemaVersion: SESSION_SCHEMA_VERSION,
  };
}

function rosterRow(parent: string, sessionId: string, status: string, activeRequestId: string | null) {
  return {
    sessionId,
    run: {
      parentSessionId: parent,
      soulId: "CODING",
      ordinal: 1,
      displayName: "CODING 1",
      objective: "objective",
      status,
      correctionRound: 0,
      activeRequestId,
      activeAssistantMessageId: activeRequestId ? `answer-${activeRequestId}` : null,
      lastActivityAt: "2026-09-02T00:00:00Z",
    },
  };
}

async function boundWorkerStore(sessionId: string, diskMessages: Record<string, unknown>[]) {
  harness.sessionsOnDisk.set(sessionId, sessionOnDisk(sessionId, diskMessages));
  const store = createChatHistoryStore();
  registerChatHistoryStore(store, sessionId);
  await store.getState().loadSessionById(sessionId);
  return store;
}

function emitAgentRunsChanged(parentSessionId: string) {
  for (const handler of [...harness.agentRunsChangedHandlers]) {
    handler({ payload: { parentSessionId } });
  }
}

beforeEach(() => {
  resetChatHistoryRegistryForTests();
  harness.sessionsOnDisk.clear();
  harness.runsByParent.clear();
  harness.agentRunsChangedHandlers.clear();
  harness.deltaUnavailable = false;
  harness.loadSessionCalls = 0;
  harness.deltaCalls = 0;
  workerTranscriptDeltaClient.reset();
  resetWorkerTranscriptConvergenceForTests();
  // The agentRunsChanged listener binds once per process; re-arm it so this
  // test's fresh mock handler registry actually receives the emitted events.
  rebindAgentRunsListenerForTests();
  useAgentRunStore.setState({ rostersBySession: {} });
  useSessionRuntimeStore.setState({ displayedSessionId: null, bySession: {} });
  useInferenceStreamStore.setState({ runsBySession: {}, unscopedRuns: {} });
});

describe("agentRunsChanged reconciles the worker's own transcript", () => {
  test("an event converges the run's own store on its own durable transcript", async () => {
    const store = await boundWorkerStore(RUN, [
      { id: "objective-1", role: "user", content: "Create subagent-probe.txt", createdAt: 0 },
    ]);
    expect(store.getState().messages.map((message) => message.id)).toEqual(["objective-1"]);

    // The turn committed on disk while this pane held only the objective.
    harness.sessionsOnDisk.set(RUN, sessionOnDisk(RUN, [
      { id: "objective-1", role: "user", content: "Create subagent-probe.txt", createdAt: 0 },
      {
        id: "answer-1",
        role: "assistant",
        content: "created subagent-probe.txt",
        reasoningContent: "checked the target directory first",
        createdAt: 1,
      },
    ]));
    harness.runsByParent.set(PARENT, [rosterRow(PARENT, RUN, "ready_for_review", null)]);

    // The first load binds the agentRunsChanged listener.
    await useAgentRunStore.getState().load(PARENT);
    emitAgentRunsChanged(PARENT);

    await vi.waitFor(() => {
      expect(store.getState().messages.map((message) => message.id))
        .toEqual(["objective-1", "answer-1"]);
    });
    const merged = store.getState().messages.find((message) => message.id === "answer-1");
    expect(merged?.content).toBe("created subagent-probe.txt");
    expect(merged?.reasoningContent).toBe("checked the target directory first");
    // ID-stable: the held objective record was kept, not re-created from disk.
    expect(store.getState().messages[0]?.content).toBe("Create subagent-probe.txt");
  });

  test("each worker store converges only on its own run's transcript", async () => {
    const storeA = await boundWorkerStore(RUN, [
      { id: "a-objective", role: "user", content: "run A objective", createdAt: 0 },
    ]);
    const storeB = await boundWorkerStore(RUN_B, [
      { id: "b-objective", role: "user", content: "run B objective", createdAt: 0 },
    ]);
    harness.sessionsOnDisk.set(RUN, sessionOnDisk(RUN, [
      { id: "a-objective", role: "user", content: "run A objective", createdAt: 0 },
      { id: "a-answer", role: "assistant", content: "run A answer", createdAt: 1 },
    ]));
    harness.sessionsOnDisk.set(RUN_B, sessionOnDisk(RUN_B, [
      { id: "b-objective", role: "user", content: "run B objective", createdAt: 0 },
      { id: "b-answer", role: "assistant", content: "run B answer", createdAt: 1 },
    ]));
    harness.runsByParent.set(PARENT, [
      rosterRow(PARENT, RUN, "working", "req-a"),
      rosterRow(PARENT, RUN_B, "working", "req-b"),
    ]);

    await useAgentRunStore.getState().load(PARENT);
    emitAgentRunsChanged(PARENT);

    await vi.waitFor(() => {
      expect(storeA.getState().messages.map((message) => message.id))
        .toEqual(["a-objective", "a-answer"]);
      expect(storeB.getState().messages.map((message) => message.id))
        .toEqual(["b-objective", "b-answer"]);
    });
  });
});

describe("worker completion converges incrementally by stable id", () => {
  test("the settled answer is kept, the durable extension adopted, reasoning and tool state preserved", async () => {
    const toolTimeline = {
      version: 1,
      items: [{ kind: "anchor", id: "anchor-1", anchor: { anchorId: "anchor-1", segmentIndex: 0 } }],
    };
    const store = await boundWorkerStore(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
    ]);
    const settledAnswer: ChatTimelineMessage = {
      id: "answer-1",
      role: "assistant",
      content: "answer so far",
      reasoningContent: "thought one\n",
      status: "ready",
      requestId: "req-1",
      toolTimeline: toolTimeline as ChatTimelineMessage["toolTimeline"],
      outputTokens: 42,
      tokensPerSecond: 11,
      createdAt: 1,
    };
    store.setState({ messages: [store.getState().messages[0], settledAnswer] });

    // The backend committed a longer answer (tokens this renderer missed), the
    // rest of the reasoning, its own turn performance, and a follow-up message.
    harness.sessionsOnDisk.set(RUN, sessionOnDisk(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
      {
        id: "answer-1",
        role: "assistant",
        content: "answer so far and the missed tail",
        reasoningContent: "thought one\nthought two\n",
        turnPerformance: { rounds: 2 },
        createdAt: 1,
      },
      { id: "steer-1", role: "user", content: "also this", createdAt: 2 },
    ]));

    await convergeWorkerTranscript(store, RUN);

    const messages = store.getState().messages;
    expect(messages.map((message) => message.id)).toEqual(["objective-1", "answer-1", "steer-1"]);
    const answer = messages.find((message) => message.id === "answer-1");
    expect(answer?.content).toBe("answer so far and the missed tail");
    expect(answer?.reasoningContent).toBe("thought one\nthought two\n");
    // Presentation state and local metrics survive; backend-owned metadata that
    // was missing is adopted.
    expect(answer?.toolTimeline).toBe(toolTimeline);
    expect(answer?.outputTokens).toBe(42);
    expect(answer?.tokensPerSecond).toBe(11);
    expect(answer?.turnPerformance).toEqual({ rounds: 2 });
    expect(answer?.status).toBe("ready");
  });

  test("an orphaned streaming shell converges to the durable record on reopen", async () => {
    const store = await boundWorkerStore(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
    ]);
    // A view detached mid-turn left a partial bubble behind; nothing feeds it.
    store.setState({
      messages: [
        store.getState().messages[0],
        {
          id: "answer-1",
          role: "assistant",
          content: "partial ans",
          status: "streaming",
          requestId: "req-1",
          createdAt: 1,
        } as ChatTimelineMessage,
      ],
    });
    harness.sessionsOnDisk.set(RUN, sessionOnDisk(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
      {
        id: "answer-1",
        role: "assistant",
        content: "partial answer, finished",
        reasoningContent: "why it is so",
        createdAt: 1,
      },
    ]));

    await convergeWorkerTranscript(store, RUN);

    const answer = store.getState().messages.find((message) => message.id === "answer-1");
    expect(answer).toMatchObject({
      content: "partial answer, finished",
      reasoningContent: "why it is so",
      status: "ready",
    });
  });

  test("a very large reasoning blob survives convergence byte for byte", async () => {
    const largeReasoning = "reasoning chunk ".repeat(20_000);
    expect(largeReasoning.length).toBeGreaterThan(300_000);
    const toolTimeline = { version: 1, items: [] };
    const store = await boundWorkerStore(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
    ]);
    const settledAnswer: ChatTimelineMessage = {
      id: "answer-1",
      role: "assistant",
      content: "answer",
      reasoningContent: largeReasoning,
      status: "ready",
      requestId: "req-1",
      toolTimeline: toolTimeline as ChatTimelineMessage["toolTimeline"],
      createdAt: 1,
    };
    store.setState({ messages: [store.getState().messages[0], settledAnswer] });
    harness.sessionsOnDisk.set(RUN, sessionOnDisk(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
      {
        id: "answer-1",
        role: "assistant",
        content: "answer with a committed tail",
        reasoningContent: largeReasoning,
        createdAt: 1,
      },
    ]));

    await convergeWorkerTranscript(store, RUN);

    const answer = store.getState().messages.find((message) => message.id === "answer-1");
    expect(answer?.reasoningContent).toBe(largeReasoning);
    expect(answer?.reasoningContent?.length).toBe(largeReasoning.length);
    expect(answer?.toolTimeline).toBe(toolTimeline);
    expect(answer?.content).toBe("answer with a committed tail");
  });

  test("a live stream's message is never replaced from disk during convergence", async () => {
    const store: ChatHistoryStoreHook = await boundWorkerStore(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
    ]);
    const liveShell: ChatTimelineMessage = {
      id: "answer-1",
      role: "assistant",
      content: "streamed so far",
      status: "streaming",
      requestId: "req-1",
      createdAt: 1,
    };
    store.setState({ messages: [store.getState().messages[0], liveShell] });
    harness.sessionsOnDisk.set(RUN, sessionOnDisk(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
      { id: "answer-1", role: "assistant", content: "checkpointed so far", createdAt: 1 },
    ]));
    // The surface is attached to req-1 and the shell belongs to it.
    useInferenceStreamStore.setState({
      runsBySession: {
        [RUN]: {
          requestId: "req-1",
          sessionId: RUN,
          status: "streaming",
          subscribedAt: 0,
          commandStartedAt: 0,
          firstTokenAt: null,
          doneAt: null,
          errorAt: null,
          tokenCount: 0,
          content: "",
          reasoningContent: "",
          toolCallContent: "",
          done: null,
          errors: [],
          error: null,
          subscribedBeforeCommand: false,
        },
      },
      unscopedRuns: {},
    });

    await convergeWorkerTranscript(store, RUN);

    const answer = store.getState().messages.find((message) => message.id === "answer-1");
    expect(answer?.content).toBe("streamed so far");
    expect(answer?.status).toBe("streaming");
  });
});

describe("convergence is bounded: the delta, not a full session read", () => {
  test("ordinary completion converges through the delta without calling load_session", async () => {
    const store = await boundWorkerStore(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
    ]);
    const loadCallsAtStart = harness.loadSessionCalls;
    harness.sessionsOnDisk.set(RUN, sessionOnDisk(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
      { id: "answer-1", role: "assistant", content: "the answer", createdAt: 1 },
    ]));

    await convergeWorkerTranscript(store, RUN);

    expect(store.getState().messages.map((message) => message.id))
      .toEqual(["objective-1", "answer-1"]);
    expect(harness.deltaCalls).toBeGreaterThan(0);
    // The whole point: no full transcript read on the ordinary path.
    expect(harness.loadSessionCalls).toBe(loadCallsAtStart);
  });

  test("a backend without the delta command falls back to exactly one full read", async () => {
    harness.deltaUnavailable = true;
    const store = await boundWorkerStore(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
    ]);
    const loadCallsAtStart = harness.loadSessionCalls;
    harness.sessionsOnDisk.set(RUN, sessionOnDisk(RUN, [
      { id: "objective-1", role: "user", content: "do the thing", createdAt: 0 },
      { id: "answer-1", role: "assistant", content: "the answer", createdAt: 1 },
    ]));

    await convergeWorkerTranscript(store, RUN);

    expect(store.getState().messages.map((message) => message.id))
      .toEqual(["objective-1", "answer-1"]);
    expect(harness.loadSessionCalls).toBe(loadCallsAtStart + 1);
    // Latched: a second convergence neither retries the missing command nor
    // repeats the fallback full read — repeated roster events stay bounded.
    harness.loadSessionCalls = 0;
    await convergeWorkerTranscript(store, RUN);
    expect(harness.loadSessionCalls).toBe(0);
  });
});
