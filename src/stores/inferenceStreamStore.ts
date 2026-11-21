import { create } from "zustand";
import {
  createInferenceRequestId,
  inferenceCancel,
  inferenceGenerate,
  listenInferenceDone,
  listenInferenceErrors,
  listenInferenceTokens,
  type ChatMessage,
  type GenerateParams,
  type InferenceDonePayload,
  type InferenceErrorPayload,
  type InferenceTokenPayload } from "../ipc/inference";
import type { UnlistenFn } from "@tauri-apps/api/event";
import { acquireEventListener, releaseEventListeners } from "../ipc/eventListenerAcquisition";
import type { InteractionMode } from "./chatHistoryStore";
import {
  isMidStreamTransportFailurePayload,
  isStreamResetToken,
} from "../ipc/inference";
import { foregroundRequestForSession, useSessionRuntimeStore } from "./sessionRuntimeStore";
import { inferenceFailureMessage } from "../lib/inferenceFailureMessage";
import { useStreamingMessageStore } from "./streamingMessageStore";

/** Rewind one run's accumulators (and its streaming-message record) to the
 *  committed tool-round boundary. Used for BOTH the streamReset pseudo-token
 *  (recovery retry) and typed mid-stream transport failures (recovery
 *  exhausted): abandoned pass output is evidence only, never committed
 *  conversation, so it must be gone from every accumulator before a crash
 *  checkpoint or persistence can observe it. */
function rewindRunToCommittedBoundary(
  run: InferenceStreamRun,
  hostMessageId: string | undefined,
): void {
  const streaming = useStreamingMessageStore.getState();
  const snapshot = hostMessageId ? streaming.getStreamSnapshot(hostMessageId) : null;
  run.content = run.content.slice(0, snapshot?.flushedContentLength ?? 0);
  run.reasoningContent = run.reasoningContent.slice(0, snapshot?.committedReasoningLength ?? 0);
  run.toolCallContent = "";
  if (hostMessageId) streaming.resetToCommittedBoundary(hostMessageId);
}

type StreamStatus = "streaming" | "done" | "cancelled" | "error";

export interface InferenceStreamRun {
  requestId: string;
  sessionId: string | null;
  status: StreamStatus;
  subscribedAt: number;
  commandStartedAt: number;
  firstTokenAt: number | null;
  doneAt: number | null;
  errorAt: number | null;
  tokenCount: number;
  content: string;
  reasoningContent: string;
  toolCallContent: string;
  done: InferenceDonePayload | null;
  errors: InferenceErrorPayload[];
  error: string | null;
  subscribedBeforeCommand: boolean;
}

interface StreamOptions {
  cancelOnFirstToken?: boolean;
  onToken?: (payload: InferenceTokenPayload, run: InferenceStreamRun) => void;
  onError?: (payload: InferenceErrorPayload, run: InferenceStreamRun) => void;
  /** Fired when a typed mid-stream transport failure arrives, BEFORE the
   *  invoke promise rejects — the window in which uncommitted abandoned-pass
   *  stream state must be rewound so crash checkpoints cannot persist it. */
  onMidStreamTransportFailure?: (payload: InferenceErrorPayload, run: InferenceStreamRun) => void;
  // Backend-owned host correlation: the assistant chat message id this run's
  // tool timeline renders inside. Forwarded to inference_generate so every
  // tool/permission event the backend emits carries it.
  hostMessageId?: string;
  // F3: the chat session this run belongs to. Forwarded so the backend can match
  // an exactly-approved Tier-3 plaintext grant for this request; when absent,
  // secrets are always vaulted before the model sees them.
  sessionId?: string;
  interactionMode?: InteractionMode;
  regenerate?: boolean;
}

interface AttachedStreamOptions {
  hostMessageId: string;
  onToken?: (payload: InferenceTokenPayload, run: InferenceStreamRun) => void;
  onDone?: (payload: InferenceDonePayload, run: InferenceStreamRun) => void;
  onError?: (payload: InferenceErrorPayload, run: InferenceStreamRun) => void;
  /** Same contract as StreamOptions.onMidStreamTransportFailure. */
  onMidStreamTransportFailure?: (payload: InferenceErrorPayload, run: InferenceStreamRun) => void;
}

interface InferenceStreamStore {
  /** Foreground stream data is keyed by its owning session. */
  runsBySession: Record<string, InferenceStreamRun>;
  /** Internal classifier/summary runs have no durable session and stay keyed by request. */
  unscopedRuns: Record<string, InferenceStreamRun>;
  startStream: (
    messages: ChatMessage[],
    params: GenerateParams,
    requestId?: string,
    options?: StreamOptions,
  ) => Promise<InferenceStreamRun>;
  /** Attach the normal session runtime to inference that the backend already
   * started (delegated Subagent turns). No second generation command is sent. */
  attachStream: (
    sessionId: string,
    requestId: string,
    options: AttachedStreamOptions,
  ) => Promise<InferenceStreamRun>;
  /** Remove only this renderer's attachment to a backend-owned delegated run.
   * The backend run remains live and its runtime truth stays owned by the
   * AgentRun roster; reopening can attach fresh callbacks to the current host. */
  detachAttachedStream: (sessionId: string, requestId: string) => void;
  retireAttachedStream: (sessionId: string, requestId: string) => void;
  cancelActive: (sessionId: string) => Promise<boolean>;
  /** Rebind a live request's Assistant render-segment identity after the
   *  backend's `assistantRenderSegmentRollover` signal. Recovery rewinds
   *  follow the live segment from here on. */
  rerouteStreamHost: (requestId: string, hostMessageId: string) => void;
  resetSession: (sessionId: string) => void;
  resetAll: () => void;
}

const unlistenersByRequest = new Map<string, UnlistenFn[]>();

// requestId -> live Assistant render segment (host message) id. A PostToolBatch
// Human steer rolls the request's render identity; transport-recovery rewinds
// must follow that roll instead of the stale message id captured at run start.
const liveHostMessageByRequest = new Map<string, string>();

/** The host message to rewind against for a request: the live render segment
 *  when a steer rolled it, otherwise the id captured at run start. */
function streamHostMessageId(requestId: string, fallback: string | undefined): string | undefined {
  return liveHostMessageByRequest.get(requestId) ?? fallback;
}

/** Rebind a live request's render-segment identity after the backend's
 *  `assistantRenderSegmentRollover` signal. */
function rerouteStreamHost(requestId: string, hostMessageId: string): void {
  liveHostMessageByRequest.set(requestId, hostMessageId);
}

async function clearRunUnlisteners(requestId: string) {
  liveHostMessageByRequest.delete(requestId);
  const unlisteners = unlistenersByRequest.get(requestId) ?? [];
  unlistenersByRequest.delete(requestId);
  for (const unlisten of unlisteners) {
    unlisten();
  }
}

function wait(ms: number): Promise<void> {
  // Global setTimeout (not window.setTimeout): identical in the browser and
  // environment-neutral where the store is unit-tested outside a DOM.
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export function formatError(error: unknown): string {
  return inferenceFailureMessage(error);
}

export const useInferenceStreamStore = create<InferenceStreamStore>((set, get) => ({
  runsBySession: {},
  unscopedRuns: {},
  startStream: async (messages, params, requestId = createInferenceRequestId(), options = {}) => {
    const sessionId = options.sessionId?.trim() || null;
    const existing = sessionId ? get().runsBySession[sessionId] : get().unscopedRuns[requestId];
    if (existing || (sessionId && foregroundRequestForSession(useSessionRuntimeStore.getState(), sessionId))) {
      throw new Error("A chat response is already streaming in this session.");
    }
    const run: InferenceStreamRun = {
      requestId,
      sessionId,
      status: "streaming",
      subscribedAt: Date.now(),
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
      subscribedBeforeCommand: false };

    const publishRun = () => set((state) => {
      if (sessionId) {
        return { runsBySession: { ...state.runsBySession, [sessionId]: { ...run, errors: [...run.errors] } } };
      }
      return { unscopedRuns: { ...state.unscopedRuns, [requestId]: { ...run, errors: [...run.errors] } } };
    });
    const removeRun = () => set((state) => {
      if (sessionId) {
        if (state.runsBySession[sessionId]?.requestId !== requestId) return state;
        const runsBySession = { ...state.runsBySession };
        delete runsBySession[sessionId];
        return { runsBySession };
      }
      if (state.unscopedRuns[requestId]?.requestId !== requestId) return state;
      const unscopedRuns = { ...state.unscopedRuns };
      delete unscopedRuns[requestId];
      return { unscopedRuns };
    });
    const isCurrent = () => sessionId
      ? get().runsBySession[sessionId]?.requestId === requestId
      : get().unscopedRuns[requestId]?.requestId === requestId;
    const retireRuntime = () => {
      if (sessionId && isCurrent()) {
        useSessionRuntimeStore.getState().applyEvent({ sessionId, requestId, status: "idle" });
      }
    };
    publishRun();
    if (sessionId) {
      useSessionRuntimeStore.getState().applyEvent({
        sessionId,
        requestId,
        status: "streaming",
        streamingMessageId: options.hostMessageId ?? null,
      });
    }

    const acquiredListeners: UnlistenFn[] = [];
    try {
    const tokenUnlisten = await acquireEventListener(acquiredListeners, () => listenInferenceTokens((payload) => {
      if (payload.requestId !== requestId) return;
      const kind = payload.kind ?? "content";
      // Mid-stream transport recovery: the backend re-sends the interrupted
      // model pass and this stream's earlier fragments were never committed,
      // so the accumulators rewind to the committed tool-round boundary. The
      // regenerated pass then streams one clean answer instead of
      // fragment-then-answer. Not counted as a token: control state, not
      // provider output.
      if (isStreamResetToken(payload)) {
        rewindRunToCommittedBoundary(run, streamHostMessageId(requestId, options.hostMessageId));
        options.onToken?.(payload, run);
        return;
      }
      run.firstTokenAt ??= Date.now();
      run.tokenCount += 1;
      if (kind === "reasoning") {
        run.reasoningContent += payload.token;
      } else if (kind === "toolCall") {
        run.toolCallContent += payload.token;
      } else {
        run.content += payload.token;
      }
      // Deliberately no publishRun() here. `run` is mutated in place above and
      // handed to onToken and to startStream's return value, which is how every
      // consumer actually reads stream content. The store copy is only ever read
      // via getState() for identity and existence -- `requestId` in isCurrent()
      // and cancel/steer, and a presence check on session reattach -- none of
      // which change between the initial publish and the terminal one. Publishing
      // per token therefore rebuilt the whole runsBySession map, cloned the run,
      // and copied the errors array once per token to produce state nobody reads.
      options.onToken?.(payload, run);
      if (options.cancelOnFirstToken && run.tokenCount === 1 && sessionId) {
        void inferenceCancel(requestId, sessionId);
      }
    }));

    const doneUnlisten = await acquireEventListener(acquiredListeners, () => listenInferenceDone((payload) => {
      if (payload.requestId !== requestId) return;
      run.done = payload;
      run.doneAt = Date.now();
      run.status = payload.finishReason === "abort" ? "cancelled" : "done";
      if (isCurrent()) publishRun();
      retireRuntime();
      removeRun();
    }));

    const errorUnlisten = await acquireEventListener(acquiredListeners, () => listenInferenceErrors((payload) => {
      if (payload.requestId !== requestId) return;
      // Typed mid-stream transport failure (including exhausted recovery):
      // rewind uncommitted abandoned-pass state BEFORE the awaiting caller's
      // crash checkpoint / persistence can observe it. User cancellation is
      // excluded — user-stopped partial output is intentionally retained.
      if (isMidStreamTransportFailurePayload(payload)) {
        rewindRunToCommittedBoundary(run, streamHostMessageId(requestId, options.hostMessageId));
        options.onMidStreamTransportFailure?.(payload, run);
      }
      run.errors.push(payload);
      run.errorAt ??= Date.now();
      run.error = inferenceFailureMessage(payload.error, payload);
      options.onError?.(payload, run);
      run.status = "error";
      if (isCurrent()) publishRun();
      retireRuntime();
      removeRun();
      // See the catch below: signal that the terminal ERROR_EVENT has been
      // fully processed so the awaiting caller's rejection can surface with
      // cleanup already complete.
      resolveTerminalErrorEvent?.();
      resolveTerminalErrorEvent = null;
    }));

    unlistenersByRequest.set(requestId, [tokenUnlisten, doneUnlisten, errorUnlisten]);
    } catch (error) {
      // All three listeners must be acquired before invocation. If listener
      // registration fails mid-sequence, release the earlier registrations
      // immediately, not only on the later inferenceGenerate finally path.
      releaseEventListeners(acquiredListeners);
      retireRuntime();
      removeRun();
      throw error;
    }
    run.commandStartedAt = Date.now();
    run.subscribedBeforeCommand = run.subscribedAt <= run.commandStartedAt;

    // Ordering coordination for the terminal-error-event handshake: the
    // backend dispatches the typed ERROR_EVENT (whose listener performs the
    // rewind above) before generate rejects, but Tauri does not guarantee the
    // delivery order between the event channel and the invoke rejection. The
    // rejection therefore awaits this event before surfacing, so consumers
    // (crash checkpoints, persistence, host message finalization) can never
    // observe abandoned-pass state that the event listener was still going to
    // rewind.
    let resolveTerminalErrorEvent: (() => void) | null = null;
    const terminalErrorEventSeen = new Promise<void>((resolve) => {
      resolveTerminalErrorEvent = resolve;
    });

    try {
      const done = await inferenceGenerate(
        messages,
        params,
        requestId,
        options.hostMessageId,
        options.sessionId,
        options.interactionMode,
        options.regenerate,
      );
      if (!run.done) {
        run.done = done;
        run.doneAt = Date.now();
        run.status = done.finishReason === "abort" ? "cancelled" : "done";
        if (isCurrent()) publishRun();
        retireRuntime();
        removeRun();
      }
      await wait(0);
      return { ...run, errors: [...run.errors] };
    } catch (error) {
      // Block the rejection until the terminal ERROR_EVENT listener has run
      // (performing any rewind) — the backstop timeout only prevents a
      // deadlock against a hypothetical event-less rejection; correctness
      // never depends on it, cleanup always happens in the listener.
      if (resolveTerminalErrorEvent) {
        await Promise.race([terminalErrorEventSeen, wait(4000)]);
      }
      run.errorAt ??= Date.now();
      run.error = formatError(error);
      run.status = "error";
      if (isCurrent()) publishRun();
      retireRuntime();
      removeRun();
      throw error;
    } finally {
      await clearRunUnlisteners(requestId);
    }
  },
  attachStream: async (sessionIdValue, requestIdValue, options) => {
    const sessionId = sessionIdValue.trim();
    const requestId = requestIdValue.trim();
    if (!sessionId || !requestId) throw new Error("A session and request are required to attach a stream.");
    const existing = get().runsBySession[sessionId];
    if (existing?.requestId === requestId) return existing;
    if (existing) throw new Error("A different chat response is already streaming in this session.");

    const run: InferenceStreamRun = {
      requestId,
      sessionId,
      status: "streaming",
      subscribedAt: Date.now(),
      commandStartedAt: Date.now(),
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
    };
    const isCurrent = () => get().runsBySession[sessionId]?.requestId === requestId;
    const remove = () => set((state) => {
      if (state.runsBySession[sessionId]?.requestId !== requestId) return state;
      const runsBySession = { ...state.runsBySession };
      delete runsBySession[sessionId];
      return { runsBySession };
    });
    const retire = () => {
      if (!isCurrent()) return;
      useSessionRuntimeStore.getState().applyEvent({ sessionId, requestId, status: "idle" });
      remove();
      void clearRunUnlisteners(requestId);
    };

    set((state) => ({ runsBySession: { ...state.runsBySession, [sessionId]: run } }));
    useSessionRuntimeStore.getState().applyEvent({
      sessionId,
      requestId,
      status: "streaming",
      streamingMessageId: options.hostMessageId,
    });

    const acquiredListeners: UnlistenFn[] = [];
    try {
      const tokenUnlisten = await acquireEventListener(acquiredListeners, () => listenInferenceTokens((payload) => {
        if (payload.requestId !== requestId || !isCurrent()) return;
        // streamReset is control state, not provider output: rewind the
        // attached run to the committed tool-round boundary (same committed-
        // boundary semantics as normal chat; the reasoning rollback fires in
        // resetToCommittedBoundary when a streaming record exists).
        if (isStreamResetToken(payload)) {
          rewindRunToCommittedBoundary(run, streamHostMessageId(requestId, options.hostMessageId));
          options.onToken?.(payload, run);
          return;
        }
        run.firstTokenAt ??= Date.now();
        run.tokenCount += 1;
        const kind = payload.kind ?? "content";
        if (kind === "reasoning") run.reasoningContent += payload.token;
        else if (kind === "toolCall") run.toolCallContent += payload.token;
        else run.content += payload.token;
        options.onToken?.(payload, run);
      }));
      const doneUnlisten = await acquireEventListener(acquiredListeners, () => listenInferenceDone((payload) => {
        if (payload.requestId !== requestId || !isCurrent()) return;
        run.done = payload;
        run.doneAt = Date.now();
        run.status = payload.finishReason === "abort" ? "cancelled" : "done";
        options.onDone?.(payload, run);
        retire();
      }));
      const errorUnlisten = await acquireEventListener(acquiredListeners, () => listenInferenceErrors((payload) => {
        if (payload.requestId !== requestId || !isCurrent()) return;
        // Same deterministic rewind as startStream: exhausted recovery must
        // not leave abandoned-pass partials in attached worker surfaces.
        if (isMidStreamTransportFailurePayload(payload)) {
          rewindRunToCommittedBoundary(run, streamHostMessageId(requestId, options.hostMessageId));
          options.onMidStreamTransportFailure?.(payload, run);
        }
        run.errors.push(payload);
        run.errorAt ??= Date.now();
        run.error = payload.error;
        run.status = "error";
        options.onError?.(payload, run);
        retire();
      }));
      if (!isCurrent()) {
        await tokenUnlisten();
        await doneUnlisten();
        await errorUnlisten();
        return run;
      }
      unlistenersByRequest.set(requestId, [tokenUnlisten, doneUnlisten, errorUnlisten]);
      return run;
    } catch (error) {
      releaseEventListeners(acquiredListeners);
      retire();
      throw error;
    }
  },
  detachAttachedStream: (sessionIdValue, requestIdValue) => {
    const sessionId = sessionIdValue.trim();
    const requestId = requestIdValue.trim();
    if (!sessionId || !requestId) return;
    if (get().runsBySession[sessionId]?.requestId !== requestId) return;
    set((state) => {
      if (state.runsBySession[sessionId]?.requestId !== requestId) return state;
      const runsBySession = { ...state.runsBySession };
      delete runsBySession[sessionId];
      return { runsBySession };
    });
    // Deliberately do NOT mark SessionRuntime idle: this is a view detach from
    // backend-owned work, not retirement of the delegated request itself.
    void clearRunUnlisteners(requestId);
  },
  retireAttachedStream: (sessionIdValue, requestIdValue) => {
    const sessionId = sessionIdValue.trim();
    const requestId = requestIdValue.trim();
    if (!sessionId || !requestId) return;
    if (get().runsBySession[sessionId]?.requestId !== requestId) return;
    useSessionRuntimeStore.getState().applyEvent({ sessionId, requestId, status: "idle" });
    set((state) => {
      if (state.runsBySession[sessionId]?.requestId !== requestId) return state;
      const runsBySession = { ...state.runsBySession };
      delete runsBySession[sessionId];
      return { runsBySession };
    });
    void clearRunUnlisteners(requestId);
  },
  cancelActive: async (sessionId: string) => {
    const normalized = sessionId.trim();
    if (!normalized) return false;
    const requestId = get().runsBySession[normalized]?.requestId;
    if (!requestId) return false;
    return inferenceCancel(requestId, normalized);
  },
  rerouteStreamHost: (requestIdValue, hostMessageId) => {
    const requestId = requestIdValue.trim();
    if (!requestId || !hostMessageId.trim()) return;
    rerouteStreamHost(requestId, hostMessageId.trim());
  },
  resetSession: (sessionId: string) => set((state) => {
    const normalized = sessionId.trim();
    if (!normalized || !(normalized in state.runsBySession)) return state;
    const runsBySession = { ...state.runsBySession };
    delete runsBySession[normalized];
    return { runsBySession };
  }),
  resetAll: () => set({ runsBySession: {}, unscopedRuns: {} }),
}));
