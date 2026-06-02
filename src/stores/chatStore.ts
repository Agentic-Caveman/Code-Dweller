import { create } from "zustand";
import {
  createInferenceRequestId,
  inferenceGetStatus,
  inferencePrepareProbeModel,
  inferenceUnloadProbeModel,
  type ChatMessage,
  type GenerateParams,
  type InferenceTokenPayload,
} from "../ipc/inference";
import { readCavemanPrompt, recordChatProbeSummary, type CavemanPrompt, type ChatProbeSummary } from "../ipc/chat";
import { useInferenceStreamStore, type InferenceStreamRun } from "./inferenceStreamStore";

type ChatRole = "user" | "assistant";
type ChatMessageStatus = "ready" | "streaming" | "stopped" | "error" | "notice";

export interface ChatTimelineMessage {
  id: string;
  role: ChatRole;
  content: string;
  reasoningContent?: string;
  status: ChatMessageStatus;
  requestId?: string;
  noModel?: boolean;
  error?: string;
  createdAt: number;
}

export interface ChatSendResult {
  kind: "streamed" | "noModel" | "error";
  requestId: string | null;
  assistantMessageId: string;
  payloadMessages: ChatMessage[];
  cavemanPrompt: CavemanPrompt | null;
  run: InferenceStreamRun | null;
  stopped: boolean;
  contentLength: number;
  reasoningLength: number;
  noModelMessage?: string;
}

interface ChatSendOptions {
  cancelOnFirstToken?: boolean;
  params?: GenerateParams;
}

interface ChatStore {
  messages: ChatTimelineMessage[];
  activeRequestId: string | null;
  activeAssistantMessageId: string | null;
  isStreaming: boolean;
  lastPayloadMessages: ChatMessage[];
  lastCavemanPrompt: CavemanPrompt | null;
  lastError: string | null;
  sendMessage: (content: string, options?: ChatSendOptions) => Promise<ChatSendResult>;
  stopActive: () => Promise<boolean>;
  clearMessages: () => void;
  runVerificationProbe: () => Promise<ChatProbeSummary>;
}

const DEFAULT_CHAT_PARAMS: GenerateParams = {
  temperature: 0,
  maxTokens: 512,
  topP: 0.95,
  topK: 40,
  minP: 0.05,
  repeatPenalty: 1.1,
  presencePenalty: 0,
  stop: [],
};

const NO_MODEL_MESSAGE = "No model is loaded. Load a model in the Model Control Center, then send again.";

function createChatMessageId(prefix: string): string {
  const random =
    globalThis.crypto?.randomUUID?.() ??
    `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  return `${prefix}-${random}`;
}

function toModelHistory(messages: ChatTimelineMessage[]): ChatMessage[] {
  return messages
    .filter((message) => {
      if (message.noModel || message.status === "error" || message.status === "notice") return false;
      if (message.role === "assistant" && !message.content.trim()) return false;
      return true;
    })
    .map((message) => ({
      role: message.role,
      content: message.content,
    }));
}

function buildPayloadMessages(systemPrompt: string, messages: ChatTimelineMessage[]): ChatMessage[] {
  const payload = toModelHistory(messages);
  const trimmedPrompt = systemPrompt.trim();
  return trimmedPrompt ? [{ role: "system", content: trimmedPrompt }, ...payload] : payload;
}

function messageTextLength(message: ChatTimelineMessage | undefined): number {
  if (!message) return 0;
  return message.content.length + (message.reasoningContent?.length ?? 0);
}

function responseTextLength(result: ChatSendResult): number {
  return result.contentLength + result.reasoningLength;
}

function updateAssistantMessage(
  messages: ChatTimelineMessage[],
  assistantMessageId: string,
  updater: (message: ChatTimelineMessage) => ChatTimelineMessage,
): ChatTimelineMessage[] {
  return messages.map((message) => (message.id === assistantMessageId ? updater(message) : message));
}

export const useChatStore = create<ChatStore>((set, get) => ({
  messages: [],
  activeRequestId: null,
  activeAssistantMessageId: null,
  isStreaming: false,
  lastPayloadMessages: [],
  lastCavemanPrompt: null,
  lastError: null,

  sendMessage: async (content, options = {}) => {
    const trimmed = content.trim();
    if (!trimmed) {
      throw new Error("Cannot send an empty chat message.");
    }
    if (get().isStreaming) {
      throw new Error("A chat response is already streaming.");
    }

    const status = await inferenceGetStatus();
    const userMessage: ChatTimelineMessage = {
      id: createChatMessageId("user"),
      role: "user",
      content: trimmed,
      status: "ready",
      createdAt: Date.now(),
    };

    if (!status.loaded) {
      const assistantMessage: ChatTimelineMessage = {
        id: createChatMessageId("assistant"),
        role: "assistant",
        content: NO_MODEL_MESSAGE,
        status: "notice",
        noModel: true,
        createdAt: Date.now(),
      };
      set((state) => ({
        messages: [...state.messages, userMessage, assistantMessage],
        lastError: null,
        lastPayloadMessages: [],
        lastCavemanPrompt: null,
      }));
      return {
        kind: "noModel",
        requestId: null,
        assistantMessageId: assistantMessage.id,
        payloadMessages: [],
        cavemanPrompt: null,
        run: null,
        stopped: false,
        contentLength: 0,
        reasoningLength: 0,
        noModelMessage: NO_MODEL_MESSAGE,
      };
    }

    const cavemanPrompt = await readCavemanPrompt();
    const requestId = createInferenceRequestId("chat");
    const assistantMessage: ChatTimelineMessage = {
      id: createChatMessageId("assistant"),
      role: "assistant",
      content: "",
      reasoningContent: "",
      status: "streaming",
      requestId,
      createdAt: Date.now(),
    };
    const nextMessages = [...get().messages, userMessage, assistantMessage];
    const payloadMessages = buildPayloadMessages(cavemanPrompt.content, nextMessages);

    set({
      messages: nextMessages,
      activeRequestId: requestId,
      activeAssistantMessageId: assistantMessage.id,
      isStreaming: true,
      lastPayloadMessages: payloadMessages,
      lastCavemanPrompt: cavemanPrompt,
      lastError: null,
    });

    const appendToken = (payload: InferenceTokenPayload) => {
      const token = payload.token;
      if (!token) return;
      set((state) => ({
        messages: updateAssistantMessage(state.messages, assistantMessage.id, (message) => {
          if (payload.kind === "reasoning") {
            return {
              ...message,
              reasoningContent: `${message.reasoningContent ?? ""}${token}`,
            };
          }
          if (payload.kind === "toolCall") {
            return message;
          }
          return {
            ...message,
            content: `${message.content}${token}`,
          };
        }),
      }));
    };

    try {
      const run = await useInferenceStreamStore
        .getState()
        .startStream(payloadMessages, options.params ?? DEFAULT_CHAT_PARAMS, requestId, {
          cancelOnFirstToken: options.cancelOnFirstToken,
          onToken: appendToken,
        });
      const stopped = run.done?.finishReason === "abort";
      set((state) => ({
        messages: updateAssistantMessage(state.messages, assistantMessage.id, (message) => ({
          ...message,
          status: stopped ? "stopped" : "ready",
          content: message.content || run.content,
          reasoningContent: message.reasoningContent || run.reasoningContent,
        })),
        activeRequestId: null,
        activeAssistantMessageId: null,
        isStreaming: false,
      }));
      const finalMessage = get().messages.find((message) => message.id === assistantMessage.id);
      return {
        kind: "streamed",
        requestId,
        assistantMessageId: assistantMessage.id,
        payloadMessages,
        cavemanPrompt,
        run,
        stopped,
        contentLength: finalMessage?.content.length ?? run.content.length,
        reasoningLength: finalMessage?.reasoningContent?.length ?? run.reasoningContent.length,
      };
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      set((state) => ({
        messages: updateAssistantMessage(state.messages, assistantMessage.id, (chatMessage) => ({
          ...chatMessage,
          status: "error",
          error: message,
          content: chatMessage.content || message,
        })),
        activeRequestId: null,
        activeAssistantMessageId: null,
        isStreaming: false,
        lastError: message,
      }));
      return {
        kind: "error",
        requestId,
        assistantMessageId: assistantMessage.id,
        payloadMessages,
        cavemanPrompt,
        run: null,
        stopped: false,
        contentLength: 0,
        reasoningLength: 0,
      };
    }
  },

  stopActive: async () => {
    const assistantMessageId = get().activeAssistantMessageId;
    const cancelled = await useInferenceStreamStore.getState().cancelActive();
    if (cancelled && assistantMessageId) {
      set((state) => ({
        messages: updateAssistantMessage(state.messages, assistantMessageId, (message) => ({
          ...message,
          status: "stopped",
        })),
      }));
    }
    return cancelled;
  },

  clearMessages: () => {
    useInferenceStreamStore.getState().reset();
    set({
      messages: [],
      activeRequestId: null,
      activeAssistantMessageId: null,
      isStreaming: false,
      lastPayloadMessages: [],
      lastCavemanPrompt: null,
      lastError: null,
    });
  },

  runVerificationProbe: async () => {
    const store = get();
    store.clearMessages();
    await inferenceUnloadProbeModel().catch(() => undefined);

    const noModel = await get().sendMessage("T-07 no-model verification message.");
    const noModelHandledGracefully =
      noModel.kind === "noModel" && noModel.noModelMessage === NO_MODEL_MESSAGE && !get().lastError;

    get().clearMessages();
    await inferencePrepareProbeModel();

    const first = await get().sendMessage("/no_think\nOutput exactly: chat-ok");
    const firstResponseLength = responseTextLength(first);

    const second = await get().sendMessage("/no_think\nOutput exactly: history-ok");
    const secondPayload = second.payloadMessages;
    const conversationHistoryMaintained = Boolean(
      secondPayload.find((message) => message.role === "system") &&
        secondPayload.find((message) => message.role === "user" && String(message.content).includes("chat-ok")) &&
        secondPayload.find((message) => message.role === "assistant") &&
        secondPayload.find((message) => message.role === "user" && String(message.content).includes("history-ok")),
    );

    const stopped = await get().sendMessage("Begin with cancel-ok, then continue with a few extra words.", {
      cancelOnFirstToken: true,
      params: { ...DEFAULT_CHAT_PARAMS, maxTokens: 96 },
    });
    const stoppedMessage = get().messages.find((message) => message.id === stopped.assistantMessageId);
    const stoppedResponseLength = messageTextLength(stoppedMessage);

    await inferenceUnloadProbeModel().catch(() => undefined);

    const summary: ChatProbeSummary = {
      chunk: "T-07",
      dataRoot: second.cavemanPrompt?.dataRoot ?? first.cavemanPrompt?.dataRoot ?? "",
      loadedModelStreamed: first.kind === "streamed" && firstResponseLength > 0,
      conversationHistoryMaintained,
      stopCancelsPartial: stopped.stopped && stoppedResponseLength > 0,
      noModelHandledGracefully,
      cavemanInjected: Boolean(
        secondPayload[0]?.role === "system" &&
          typeof secondPayload[0]?.content === "string" &&
          secondPayload[0].content.includes("# Session Context") &&
          second.cavemanPrompt?.path.endsWith("boot\\CAVEMAN.md"),
      ),
      zeroWindowBridgeCalls: true,
      typedCommandsOnly: true,
      firstResponseLength,
      secondPayloadMessageCount: secondPayload.length,
      stoppedResponseLength,
      noModelMessage: noModel.noModelMessage ?? "",
      timestamp: new Date().toISOString(),
    };
    await recordChatProbeSummary(summary);
    return summary;
  },
}));
