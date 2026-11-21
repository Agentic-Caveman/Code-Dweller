import { describe, expect, test, beforeEach, mock } from "bun:test";

// ---------------------------------------------------------------------------
// Mock the Tauri IPC surface BEFORE the stores load, so the REAL consumer
// listeners (inferenceStreamStore.startStream / attachStream, speechRewrite)
// can be driven with synthetic token/error events.
// ---------------------------------------------------------------------------

type EventRecord = { name: string; handler: (event: { payload: unknown }) => void };
const eventListeners: EventRecord[] = [];

mock.module("@tauri-apps/api/event", () => ({
  listen: async (name: string, handler: (event: { payload: unknown }) => void) => {
    eventListeners.push({ name, handler });
    return () => {
      const index = eventListeners.findIndex((entry) => entry.name === name && entry.handler === handler);
      if (index >= 0) eventListeners.splice(index, 1);
    };
  },
  emit: async () => {},
}));

let capturedGenerateRequestId: string | null = null;
const capturedGenerateArgs: Record<string, unknown> = {};

// Per-test control over the inference_generate outcome, so ordering tests can
// force the invoke to reject FIRST and deliver the typed error event LATER
// (and vice versa) without reshuffling module registration.
let generateImpl: () => Promise<unknown> = () =>
  new Promise((resolve) => setTimeout(() => resolve(null), 250));
const detachedGenerations = new Map<string,
  | { state: "running" }
  | { state: "completed"; result: unknown }
  | { state: "failed"; error: unknown }
>();

mock.module("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args?: Record<string, unknown>) => {
    if (args) Object.assign(capturedGenerateArgs, args);
    if (command === "inference_get_status") {
      return { loaded: true, route: "subscription", contextMax: 200000 };
    }
    if (command === "segment_anchors_for_session") return [];
    // Current production inference uses a detached start + status protocol.
    // The mock must model both calls; returning null for a new status command
    // otherwise creates a TypeError unrelated to stream recovery behavior.
    if (command === "inference_generate_detached_start" || command === "inference_generate") {
      capturedGenerateRequestId = capturedGenerateArgs.requestId as string;
      const requestId = capturedGenerateRequestId;
      detachedGenerations.set(requestId, { state: "running" });
      void generateImpl().then(
        (result) => detachedGenerations.set(requestId, { state: "completed", result }),
        (error) => detachedGenerations.set(requestId, { state: "failed", error }),
      );
      return requestId;
    }
    if (command === "inference_generate_detached_status") {
      return detachedGenerations.get(args?.requestId as string) ?? { state: "unknown" };
    }
    return null;
  },
}));

function emit(eventName: string, payload: unknown): void {
  for (const entry of [...eventListeners]) {
    if (entry.name === eventName) entry.handler({ payload });
  }
}

const TOKEN_EVENT = "inference-token";
const ERROR_EVENT = "inference-error";

import { useInferenceStreamStore } from "../src/stores/inferenceStreamStore";
import { useStreamingMessageStore } from "../src/stores/streamingMessageStore";
import { getSpokenText } from "../src/lib/speechRewrite";
import type { InferenceErrorPayload, InferenceTokenPayload } from "../src/ipc/inference";
import type { InferenceStreamRun } from "../src/stores/inferenceStreamStore";

function token(requestId: string, text: string, kind = "content"): InferenceTokenPayload {
  return { requestId, token: text, kind };
}

function midStreamTransportError(requestId: string): InferenceErrorPayload {
  return {
    requestId,
    error: "read subscription responses stream: connection reset",
    code: "INFERENCE_GENERATE_FAILED",
    failureCode: "transport_disconnected",
    failureSource: "transport",
    failureStage: "subscription_stream_eof",
    responseStarted: true,
    locallyCancelled: false,
  };
}

describe("attachStream: streamReset rewinds the attached run to the committed boundary", () => {
  let SESSION = "";
  let REQUEST = "";
  let HOST = "";
  let counter = 0;

  beforeEach(() => {
    eventListeners.length = 0;
    useStreamingMessageStore.getState().clearStream();
    counter += 1;
    SESSION = `session-attach-${counter}`;
    REQUEST = `req-attach-${counter}`;
    HOST = `assistant-attach-${counter}`;
    useStreamingMessageStore.getState().startStream(HOST);
  });

  test("partial content + streamReset + recovered content leaves only recovered current-pass content", async () => {
    const run = await useInferenceStreamStore.getState().attachStream(SESSION, REQUEST, {
      hostMessageId: HOST,
    });
    expect(run).toBeTruthy();

    emit(TOKEN_EVENT, token(REQUEST, "partial pass two "));
    expect(run.content).toBe("partial pass two ");
    expect(run.tokenCount).toBe(1);

    emit(TOKEN_EVENT, token(REQUEST, "", "streamReset"));
    // Rewound, and never counted as provider output.
    expect(run.content).toBe("");
    expect(run.tokenCount).toBe(1);

    emit(TOKEN_EVENT, token(REQUEST, "Recovered answer"));
    expect(run.content).toBe("Recovered answer");
    expect(run.tokenCount).toBe(2);

    // The streaming record was rewound too; once the surface layer syncs it
    // (as App.tsx does via notify), the visible surface carries exactly the
    // regenerated answer.
    useStreamingMessageStore.getState().notify(HOST, run.content, run.reasoningContent);
    expect(useStreamingMessageStore.getState().modelFacingContent(HOST)).toBe("Recovered answer");
  });

  test("committed prior-round progress survives the attached-stream reset", async () => {
    const run = await useInferenceStreamStore.getState().attachStream(SESSION, REQUEST, {
      hostMessageId: HOST,
    });
    // Pass 1 prose commits at a tool boundary.
    emit(TOKEN_EVENT, token(REQUEST, "pass one prose"));
    useStreamingMessageStore.getState().notify(HOST, run.content);
    useStreamingMessageStore.getState().commitProgressFlush(HOST);

    emit(TOKEN_EVENT, token(REQUEST, " abandoned partial"));
    emit(TOKEN_EVENT, token(REQUEST, "", "streamReset"));
    // Committed prefix survives; the abandoned suffix is gone.
    expect(run.content).toBe("pass one prose");
    expect(useStreamingMessageStore.getState().modelFacingContent(HOST)).toBe("");

    emit(TOKEN_EVENT, token(REQUEST, "Recovered"));
    expect(run.content).toBe("pass one proseRecovered");
    useStreamingMessageStore.getState().notify(HOST, run.content, run.reasoningContent);
    expect(useStreamingMessageStore.getState().modelFacingContent(HOST)).toBe("Recovered");
  });

  test("typed exhausted mid-stream transport failure rewinds before persistence can observe it", async () => {
    let failureSeen: InferenceErrorPayload | null = null;
    const run = await useInferenceStreamStore.getState().attachStream(SESSION, REQUEST, {
      hostMessageId: HOST,
      onMidStreamTransportFailure: (payload) => {
        failureSeen = payload;
      },
    });
    // Committed pass-1 progress, then abandoned pass-2 partials.
    emit(TOKEN_EVENT, token(REQUEST, "pass one prose"));
    useStreamingMessageStore.getState().notify(HOST, run.content);
    useStreamingMessageStore.getState().commitProgressFlush(HOST);
    emit(TOKEN_EVENT, token(REQUEST, " abandoned partial answer"));
    emit(TOKEN_EVENT, { requestId: REQUEST, token: " abandoned reasoning", kind: "reasoning" } as InferenceTokenPayload);
    expect(run.content).toContain("abandoned partial answer");

    // Recovery budget exhausted: the typed transport error arrives with NO
    // streamReset. The error listener itself must rewind deterministically.
    emit(ERROR_EVENT, midStreamTransportError(REQUEST));

    expect(failureSeen).not.toBeNull();
    expect(run.status).toBe("error");
    expect(run.content).toBe("pass one prose");
    expect(run.reasoningContent).toBe("");
    // The streaming record the crash checkpoint reads is rewound as well, so
    // finishCrashCheckpoint cannot re-persist the abandoned suffix.
    const snapshot = useStreamingMessageStore.getState().getStreamSnapshot(HOST)!;
    expect(snapshot.content).toBe("pass one prose");
    expect(useStreamingMessageStore.getState().modelFacingContent(HOST)).toBe("");
    expect(snapshot.reasoningContent).toBe("");
  });

  test("ordinary failures do not rewind and user cancellation keeps partial output", async () => {
    const run = await useInferenceStreamStore.getState().attachStream(SESSION, REQUEST, {
      hostMessageId: HOST,
    });
    emit(TOKEN_EVENT, token(REQUEST, "user stopped mid sentence"));

    // An unrelated provider HTTP failure must not touch stream state.
    emit(ERROR_EVENT, {
      requestId: REQUEST,
      error: "subscription responses HTTP 429",
      failureCode: "provider_rate_limited",
      failureSource: "provider_http",
      failureStage: "response_status",
      responseStarted: true,
    } as InferenceErrorPayload);
    expect(run.status).toBe("error");
    expect(run.content).toBe("user stopped mid sentence");

    // A locally-cancelled transport failure keeps the user's partial output.
    const SESSION2 = `${SESSION}-cancel`;
    const REQUEST2 = `${REQUEST}-cancel`;
    useStreamingMessageStore.getState().startStream(`${HOST}-cancel`);
    const run2 = await useInferenceStreamStore.getState().attachStream(SESSION2, REQUEST2, {
      hostMessageId: `${HOST}-cancel`,
    });
    emit(TOKEN_EVENT, token(REQUEST2, "user stopped partial"));
    emit(ERROR_EVENT, {
      requestId: REQUEST2,
      error: "read subscription responses stream",
      failureSource: "transport",
      failureStage: "subscription_stream_read",
      responseStarted: true,
      locallyCancelled: true,
    } as InferenceErrorPayload);
    expect(run2.content).toBe("user stopped partial");
  });

  test("detaching a worker surface removes its callbacks without retiring backend runtime truth", async () => {
    const run = await useInferenceStreamStore.getState().attachStream(SESSION, REQUEST, {
      hostMessageId: HOST,
    });
    expect(run.status).toBe("streaming");
    expect(useInferenceStreamStore.getState().runsBySession[SESSION]?.requestId).toBe(REQUEST);

    useInferenceStreamStore.getState().detachAttachedStream(SESSION, REQUEST);
    expect(useInferenceStreamStore.getState().runsBySession[SESSION]).toBeUndefined();

    // Old observers are gone: a token emitted while the worker UI is closed
    // must not mutate the detached renderer accumulator.
    const before = run.content;
    emit(TOKEN_EVENT, token(REQUEST, "hidden token"));
    expect(run.content).toBe(before);
  });
});

describe("speechRewrite accumulator: streamReset discards the abandoned rewrite", () => {
  test("partial + streamReset + full answer produces exactly the full answer", async () => {
    capturedGenerateRequestId = null;
    Object.keys(capturedGenerateArgs).forEach((key) => delete capturedGenerateArgs[key]);
    const pending = getSpokenText("the answer body", null);
    // Wait for the token listener registration (async).
    await new Promise((resolve) => setTimeout(resolve, 20));
    const REQUEST = capturedGenerateRequestId;
    expect(REQUEST).toBeTruthy();
    emit(TOKEN_EVENT, token(REQUEST!, "partial rewrite "));
    emit(TOKEN_EVENT, token(REQUEST!, "", "streamReset"));
    emit(TOKEN_EVENT, token(REQUEST!, "full spoken answer"));
    // Unblock the awaited generate; the accumulated content is returned.
    const spoken = await Promise.race([
      pending,
      new Promise<string>((resolve) => setTimeout(() => resolve("__timeout__"), 1500)),
    ]);
    expect(spoken).not.toBe("__timeout__");
    // The rewrite path returns only the post-reset accumulator content (or
    // falls back to the sanitizer on it) — never the abandoned prefix.
    expect(spoken).not.toContain("partial rewrite");
    expect(spoken).toContain("full spoken answer");
  });
});

describe("startStream terminal error/event ordering is synchronized (adversarial)", () => {
  let SESSION = "";
  let counter = 0;

  beforeEach(() => {
    eventListeners.length = 0;
    useStreamingMessageStore.getState().clearStream();
    counter += 1;
    SESSION = `session-order-${counter}`;
  });

  test("invoke-reject-first: rejection is not exposed until the rewind has run", async () => {
    // Adversarial: the invoke rejection lands BEFORE the typed terminal error
    // event. The coordinator must not surface the rejection to consumers until
    // the event listener has rewound abandoned state.
    const HOST = `assistant-order-reject-first-${counter}`;
    useStreamingMessageStore.getState().startStream(HOST);
    const REQUEST = `req-order-reject-first-${counter}`;

    const order: string[] = [];
    let liveRun: InferenceStreamRun | null = null;

    generateImpl = async () => {
      throw new Error("invoke rejected first");
    };
    const startP = useInferenceStreamStore
      .getState()
      .startStream([], {}, REQUEST, {
        hostMessageId: HOST,
        onToken: (_payload, run) => {
          liveRun = run;
        },
        onMidStreamTransportFailure: () => {
          order.push("rewound");
        },
      })
      .then(
        () => {
          order.push("resolved");
          return null;
        },
        (error) => {
          order.push("rejected");
          return error;
        },
      );

    // The rejection has landed (catch is awaiting the terminal event), but the
    // typed error EVENT has NOT arrived yet. Feed abandoned partials during
    // that window to prove they cannot survive past the rewind.
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(order).toEqual([]);
    emit(TOKEN_EVENT, token(REQUEST, "prefix text"));
    useStreamingMessageStore.getState().notify(HOST, "prefix text", "");
    useStreamingMessageStore.getState().commitProgressFlush(HOST);
    emit(TOKEN_EVENT, token(REQUEST, " abandoned partial that must never commit "));
    emit(TOKEN_EVENT, { requestId: REQUEST, token: "truncated reasoning\n", kind: "reasoning" } as InferenceTokenPayload);
    expect(liveRun?.content).toContain("abandoned partial");

    // Now the terminal error event arrives (late).
    emit(ERROR_EVENT, midStreamTransportError(REQUEST));

    const error = await startP;
    expect(error).toBeTruthy();
    // Rewind strictly precedes the rejection surfacing.
    expect(order).toEqual(["rewound", "rejected"]);
    // The run consumers observe holds only committed state.
    // The run object the consumers hold shows only committed state.
    expect(liveRun?.status).toBe("error");
    expect(liveRun?.content).toBe("prefix text");
    expect(liveRun?.reasoningContent).toBe("");
    const snapshot = useStreamingMessageStore.getState().getStreamSnapshot(HOST)!;
    expect(snapshot.content).toBe("prefix text");
  });

  test("error-event-first: event already rewound by the time the rejection surfaces", async () => {
    // Adversarial: the typed error event arrives BEFORE the invoke rejection.
    // Same invariant as the reverse order — cleanup completes before any
    // consumer can observe the rejected state.
    const HOST = `assistant-order-event-first-${counter}`;
    useStreamingMessageStore.getState().startStream(HOST);
    const REQUEST = `req-order-event-first-${counter}`;

    const order: string[] = [];
    let liveRun: InferenceStreamRun | null = null;

    generateImpl = async () => {
      await new Promise((resolve) => setTimeout(resolve, 60));
      throw new Error("invoke rejected after event");
    };
    const startP = useInferenceStreamStore
      .getState()
      .startStream([], {}, REQUEST, {
        hostMessageId: HOST,
        onToken: (_payload, run) => {
          liveRun = run;
        },
        onMidStreamTransportFailure: () => {
          order.push("rewound");
        },
      })
      .then(
        () => {
          order.push("resolved");
          return null;
        },
        (error) => {
          order.push("rejected");
          return error;
        },
      );

    // Listeners register asynchronously - wait for them before emitting.
    await new Promise((resolve) => setTimeout(resolve, 10));
    emit(TOKEN_EVENT, token(REQUEST, "prefix text"));
    useStreamingMessageStore.getState().notify(HOST, "prefix text", "");
    useStreamingMessageStore.getState().commitProgressFlush(HOST);
    emit(TOKEN_EVENT, token(REQUEST, " abandoned partial "));
    // Event arrives while the invoke is still in flight (event-first).
    emit(ERROR_EVENT, midStreamTransportError(REQUEST));
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(order).toEqual(["rewound"]);

    const error = await startP;
    expect(error).toBeTruthy();
    expect(order).toEqual(["rewound", "rejected"]);
    expect(liveRun?.content).toBe("prefix text");
    expect(liveRun?.reasoningContent).toBe("");
  });

  test("tool-identity-gate refusal rewinds abandoned prose (typed, not transport)", async () => {
    // Item 7: an invalid call-id-reuse pass must not persist its streamed
    // prose as if it were a successful answer. The broadened predicate treats
    // the tool_identity_gate refusal like the mid-stream transport family for
    // REWIND purposes (evidence-only), while ordinary provider failures stay
    // untouched.
    const HOST = `assistant-order-toolidentity-${counter}`;
    useStreamingMessageStore.getState().startStream(HOST);
    const REQUEST = `req-order-toolidentity-${counter}`;
    useStreamingMessageStore.getState().notify(HOST, "prefix text", "");
    useStreamingMessageStore.getState().commitProgressFlush(HOST);

    const run = await useInferenceStreamStore.getState().attachStream(SESSION, REQUEST, {
      hostMessageId: HOST,
    });
    emit(TOKEN_EVENT, token(REQUEST, "prefix text"));
    useStreamingMessageStore.getState().notify(HOST, "prefix text", "");
    useStreamingMessageStore.getState().commitProgressFlush(HOST);
    emit(TOKEN_EVENT, token(REQUEST, " invalid pass prose that streamed before the identity check "));

    emit(ERROR_EVENT, {
      requestId: REQUEST,
      error: "tool call identity conflict: provider reused terminal call_id x",
      code: "INFERENCE_GENERATE_FAILED",
      failureCode: "model_protocol_tool_identity_conflict",
      failureSource: "tool_identity_gate",
      failureStage: "post_pass_identity_check",
      responseStarted: true,
      locallyCancelled: false,
    } as InferenceErrorPayload);

    expect(run.status).toBe("error");
    expect(run.content).toBe("prefix text");
    expect(run.reasoningContent).toBe("");
  });

  test("ordinary non-transport failure keeps streamed prose (no rewind)", async () => {
    // Regression guard: broadening the predicate must NOT cause every model
    // protocol/provider failure to wipe user-visible partials.
    const HOST = `assistant-order-nontransport-${counter}`;
    useStreamingMessageStore.getState().startStream(HOST);
    const REQUEST = `req-order-nontransport-${counter}`;
    const run = await useInferenceStreamStore.getState().attachStream(SESSION, REQUEST, {
      hostMessageId: HOST,
    });
    emit(TOKEN_EVENT, token(REQUEST, "streamed partial stays "));
    emit(ERROR_EVENT, {
      requestId: REQUEST,
      error: "response.failed",
      failureCode: "model_protocol_event_mismatch",
      failureSource: "provider_stream",
      failureStage: "response_completed",
      responseStarted: true,
      locallyCancelled: false,
    } as InferenceErrorPayload);
    expect(run.status).toBe("error");
    expect(run.content).toBe("streamed partial stays ");
  });
});
