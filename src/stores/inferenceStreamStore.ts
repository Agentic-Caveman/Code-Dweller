import { create } from "zustand";
import {
  createInferenceRequestId,
  inferenceCancel,
  inferenceGenerate,
  inferenceSteer,
  listenInferenceDone,
  listenInferenceErrors,
  listenInferenceTokens,
  type ChatMessage,
  type GenerateParams,
  type InferenceDonePayload,
  type InferenceErrorPayload,
  type InferenceTokenPayload } from "../ipc/inference";
import type { UnlistenFn } from "@tauri-apps/api/event";
import type { InteractionMode } from "./chatHistoryStore";

type StreamStatus = "idle" | "streaming" | "done" | "cancelled" | "error";

export interface InferenceStreamRun {
  requestId: string;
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
  // Backend-owned host correlation: the assistant chat message id this run's
  // tool timeline renders inside. Forwarded to inference_generate so every
  // tool/permission event the backend emits carries it.
  hostMessageId?: string;
  // F3: the chat session this run belongs to. Forwarded so the backend can match
  // an exactly-approved Tier-3 plaintext grant for this request; when absent,
  // secrets are always vaulted before the model sees them.
  sessionId?: string;
  interactionMode?: InteractionMode;
}

interface InferenceStreamStore {
  activeRequestId: string | null;
  status: StreamStatus;
  content: string;
  tokenCount: number;
  done: InferenceDonePayload | null;
  error: string | null;
  startStream: (
    messages: ChatMessage[],
    params: GenerateParams,
    requestId?: string,
    options?: StreamOptions,
  ) => Promise<InferenceStreamRun>;
  cancelActive: () => Promise<boolean>;
  /** STEER-001: inject text into the running turn (Codex-style steer).
   *  False when nothing is streaming — caller falls back to a normal send. */
  steerActive: (text: string) => Promise<boolean>;
  reset: () => void;
}

let activeUnlisteners: UnlistenFn[] = [];

async function clearActiveUnlisteners() {
  const unlisteners = activeUnlisteners;
  activeUnlisteners = [];
  for (const unlisten of unlisteners) {
    unlisten();
  }
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

export function formatError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) {
    return String((error as { message: unknown }).message);
  }
  return String(error);
}

export const useInferenceStreamStore = create<InferenceStreamStore>((set, get) => ({
  activeRequestId: null,
  status: "idle",
  content: "",
  tokenCount: 0,
  done: null,
  error: null,
  startStream: async (messages, params, requestId = createInferenceRequestId(), options = {}) => {
    await clearActiveUnlisteners();

    const run: InferenceStreamRun = {
      requestId,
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

    set({
      activeRequestId: requestId,
      status: "streaming",
      content: "",
      tokenCount: 0,
      done: null,
      error: null });

    const tokenUnlisten = await listenInferenceTokens((payload) => {
      if (payload.requestId !== requestId) return;
      const kind = payload.kind ?? "content";
      run.firstTokenAt ??= Date.now();
      run.tokenCount += 1;
      if (kind === "reasoning") {
        run.reasoningContent += payload.token;
      } else if (kind === "toolCall") {
        run.toolCallContent += payload.token;
      } else {
        run.content += payload.token;
      }
      options.onToken?.(payload, run);
      if (options.cancelOnFirstToken && run.tokenCount === 1) {
        void inferenceCancel(requestId);
      }
    });

    const doneUnlisten = await listenInferenceDone((payload) => {
      if (payload.requestId !== requestId) return;
      run.done = payload;
      run.doneAt = Date.now();
      set({
        status: payload.finishReason === "abort" ? "cancelled" : "done",
        content: run.content,
        tokenCount: run.tokenCount,
        done: payload,
        activeRequestId: null });
    });

    const errorUnlisten = await listenInferenceErrors((payload) => {
      if (payload.requestId !== requestId) return;
      run.errors.push(payload);
      run.errorAt ??= Date.now();
      run.error = payload.error;
      set({ status: "error", error: payload.error, activeRequestId: null });
    });

    activeUnlisteners = [tokenUnlisten, doneUnlisten, errorUnlisten];
    run.commandStartedAt = Date.now();
    run.subscribedBeforeCommand = run.subscribedAt <= run.commandStartedAt;

    try {
      const done = await inferenceGenerate(
        messages,
        params,
        requestId,
        options.hostMessageId,
        options.sessionId,
        options.interactionMode,
      );
      if (!run.done) {
        run.done = done;
        run.doneAt = Date.now();
        set({
          status: done.finishReason === "abort" ? "cancelled" : "done",
          content: run.content,
          tokenCount: run.tokenCount,
          done,
          activeRequestId: null });
      }
      await wait(0);
      return { ...run, errors: [...run.errors] };
    } catch (error) {
      run.errorAt ??= Date.now();
      run.error = formatError(error);
      set({ status: "error", error: run.error, activeRequestId: null });
      throw error;
    } finally {
      await clearActiveUnlisteners();
    }
  },
  cancelActive: async () => {
    const requestId = get().activeRequestId;
    if (!requestId) return false;
    return inferenceCancel(requestId);
  },
  steerActive: async (text) => {
    const requestId = get().activeRequestId;
    if (!requestId) return false;
    return inferenceSteer(requestId, text);
  },
  reset: () =>
    set({
      activeRequestId: null,
      status: "idle",
      content: "",
      tokenCount: 0,
      done: null,
      error: null }) }));
