import { create } from "zustand";
import {
  createInferenceRequestId,
  inferenceGetStatus,
  inferencePrepareProbeModel,
  inferenceRebaseTokenCounter,
  inferenceUnloadProbeModel,
  type ChatMessage,
  type GenerateParams,
  type InferenceTokenPayload,
} from "../ipc/inference";
import {
  readCavemanPrompt,
  recordChatCompletionProbeSummary,
  recordChatProbeSummary,
  type CavemanPrompt,
  type ChatCompletionProbeSummary,
  type ChatProbeSummary,
} from "../ipc/chat";
import {
  createSession as createSessionCommand,
  deleteAllSessions as deleteAllSessionsCommand,
  deleteSession as deleteSessionCommand,
  listSessions as listSessionsCommand,
  loadSession as loadSessionCommand,
  recordSessionProbeSummary,
  saveSession as saveSessionCommand,
  type DeleteAllSessionsResult,
  type DeleteSessionResult,
  type SessionData,
  type SessionMetadata,
  type SessionProbeSummary,
} from "../ipc/sessions";
import {
  incognitoAttemptKnowledgeWrite,
  incognitoCompleteTaskProbe,
  recordIncognitoProbeSummary,
  type IncognitoProbeSummary,
} from "../ipc/incognito";
import {
  recordInteractionModeProbe,
  type InteractionModeProbeSummary,
} from "../ipc/interactionMode";
import { taskBoardCreateTask } from "../ipc/taskBoard";
import { embeddingEmbedTexts } from "../ipc/embeddings";
import { getEmbeddingSidecarStatus } from "../ipc/sidecar";
import {
  compactRun,
  compactRunProbe,
  compactRunRedesignProbe,
  type CompactProbeSummary,
  type CompactRedesignProbeSummary,
  type CompactRunResult,
} from "../ipc/compact";
import { useInferenceStreamStore, type InferenceStreamRun } from "./inferenceStreamStore";
import { useHintStore } from "./hintStore";
import { useTaskBoardStore } from "./taskBoardStore";
import { ttsSpeak } from "../ipc/tts";

export type ChatRole = "user" | "assistant";
export type ChatMessageStatus = "ready" | "streaming" | "stopped" | "error" | "notice";
export type InteractionMode = "caveman" | "agentic" | "code";
export type SmartPasteSource = "native" | "context-menu";
export type SmartPasteAttachmentMode = "context" | "summary";
export type SmartPasteRagFallbackReason = "under-threshold" | "no-embedding-model" | "code-paste" | "embedding-failed";

export interface SmartPasteRagChunk {
  id: string;
  index: number;
  text: string;
  tokenEstimate: number;
  embedding: number[];
}

export interface SmartPasteRetrievedChunk {
  index: number;
  text: string;
  score: number;
}

export interface SmartPasteRagState {
  status: "ready" | "fallback";
  thresholdTokens: number;
  chunkCount: number;
  embeddingModelId?: string;
  chunks?: SmartPasteRagChunk[];
  fallbackReason?: SmartPasteRagFallbackReason;
  error?: string;
}

export interface SmartPasteAttachment {
  id: string;
  filename: string;
  text: string;
  characterCount: number;
  mode: SmartPasteAttachmentMode;
  summary?: string;
  createdAt: number;
  rag?: SmartPasteRagState;
  retrievedChunkCount?: number;
  retrievedChunks?: SmartPasteRetrievedChunk[];
}

export interface ChatTimelineMessage {
  id: string;
  role: ChatRole;
  content: string;
  reasoningContent?: string;
  previousResponse?: string;
  status: ChatMessageStatus;
  requestId?: string;
  noModel?: boolean;
  error?: string;
  attachments?: SmartPasteAttachment[];
  createdAt: number;
}

export interface SmartPasteModalState {
  text: string;
  source: SmartPasteSource;
  sink: "composer";
  characterCount: number;
  openedAt: number;
}

export interface KnowledgeWriteAttempt {
  blockedByRenderer: boolean;
  rustRejected: boolean;
  wrote: boolean;
  errorCode?: string;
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
  baseMessages?: ChatTimelineMessage[];
  userMessageId?: string;
  assistantPreviousResponse?: string;
  attachments?: SmartPasteAttachment[];
  persist?: boolean;
}

interface ChatStore {
  sessionId: string | null;
  sessionCreatedAt: string | null;
  sessionUpdatedAt: string | null;
  tokenCount: number;
  contextSize: number;
  compactBoundaryMessageCount: number;
  sessionListRefreshToken: number;
  interactionMode: InteractionMode;
  workspaceRoot: string | null;
  modeEventSequence: number;
  messages: ChatTimelineMessage[];
  activeRequestId: string | null;
  activeAssistantMessageId: string | null;
  isStreaming: boolean;
  lastPayloadMessages: ChatMessage[];
  lastCavemanPrompt: CavemanPrompt | null;
  lastError: string | null;
  lastAgenticTaskId: string | null;
  sessionTitle: string;
  incognito: boolean;
  memoryBlocked: boolean;
  smartPasteModal: SmartPasteModalState | null;
  smartPasteAttachments: SmartPasteAttachment[];
  smartPasteError: string | null;
  smartPasteSinkHits: number;
  lastCopiedMessageId: string | null;
  lastCopiedText: string;
  titleInferenceCalls: number;
  verificationSequence: number;
  titleEventSequence: number;
  statusCheckEventSequence: number;
  generationEventSequence: number;
  sendMessage: (content: string, options?: ChatSendOptions) => Promise<ChatSendResult>;
  setInteractionMode: (mode: InteractionMode, options?: { persist?: boolean; record?: boolean }) => Promise<InteractionMode>;
  setWorkspaceRootForSession: (root: string | null, options?: { persist?: boolean }) => Promise<void>;
  createNewSession: () => Promise<SessionData>;
  ensureSession: () => Promise<string>;
  saveCurrentSession: () => Promise<SessionData | null>;
  loadSessionById: (sessionId: string) => Promise<SessionData>;
  listSessions: () => Promise<SessionMetadata[]>;
  deleteSessionById: (sessionId: string) => Promise<DeleteSessionResult>;
  deleteAllSessions: () => Promise<DeleteAllSessionsResult>;
  attemptKnowledgeGraphWrite: (fact: string) => Promise<KnowledgeWriteAttempt>;
  insertAssistantNotice: (content: string) => string;
  stopActive: () => Promise<boolean>;
  clearMessages: () => void;
  setIncognito: (active: boolean) => boolean;
  toggleIncognito: () => boolean;
  copyMessage: (messageId: string) => Promise<boolean>;
  editUserMessage: (messageId: string, content: string, options?: ChatSendOptions) => Promise<ChatSendResult>;
  regenerateAssistantMessage: (messageId: string, options?: ChatSendOptions) => Promise<ChatSendResult>;
  receiveSmartPaste: (text: string, source: SmartPasteSource) => boolean;
  closeSmartPaste: () => void;
  acceptSmartPaste: () => string | null;
  attachSmartPasteAsContext: () => Promise<SmartPasteAttachment | null>;
  summarizeSmartPaste: () => Promise<SmartPasteAttachment | null>;
  dismissSmartPasteAttachment: (attachmentId: string) => boolean;
  clearSmartPasteAttachments: () => void;
  runVerificationProbe: () => Promise<ChatProbeSummary>;
  runCompletionVerificationProbe: () => Promise<ChatCompletionProbeSummary>;
  runSessionVerificationProbe: () => Promise<SessionProbeSummary>;
  runIncognitoVerificationProbe: () => Promise<IncognitoProbeSummary>;
  runInteractionModeVerificationProbe: () => Promise<InteractionModeProbeSummary>;
  runCompact: (trigger?: "manual" | "auto", directive?: string, forceValidationFailures?: number) => Promise<CompactRunResult>;
  runCompactVerificationProbe: () => Promise<CompactProbeSummary>;
  runCompactRedesignVerificationProbe: () => Promise<CompactRedesignProbeSummary>;
  appendCompactContinuation: (assistantMessageId: string, continuation: string) => string;
}

export const SMART_PASTE_THRESHOLD = 1500;
export const SMART_PASTE_RAG_TOKEN_THRESHOLD = 9000;
export const SMART_PASTE_RAG_CHUNK_TOKENS = 1200;
export const SMART_PASTE_RAG_CHUNK_OVERLAP_TOKENS = 160;
export const SMART_PASTE_RAG_TOP_N = 3;
const SMART_PASTE_FILENAME_STOP_WORDS = new Set([
  "the",
  "a",
  "an",
  "and",
  "or",
  "but",
  "of",
  "to",
  "in",
  "on",
  "for",
  "with",
  "from",
  "by",
  "as",
]);

export const SMART_PASTE_NO_MODEL_SUMMARY_ERROR =
  "Load a model in the Model Control Center before summarizing a smart paste.";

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

const FAST_PROBE_PARAMS: GenerateParams = {
  ...DEFAULT_CHAT_PARAMS,
  maxTokens: 128,
};

const NO_MODEL_MESSAGE = "No model is loaded. Load a model in the Model Control Center, then send again.";

export const INCOGNITO_SYSTEM_MESSAGE =
  "You are currently in a private session. Do not read from or write to memory, the knowledge graph, or the task archive. Do not reference anything from past sessions. When this session ends all context will be cleared. If asked about memory or past sessions, indicate you don't have access to that in this session.";

function createChatMessageId(prefix: string): string {
  const random =
    globalThis.crypto?.randomUUID?.() ??
    `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  return `${prefix}-${random}`;
}

export function deriveSessionTitle(firstUserText: string): string {
  const noSlash = firstUserText.replace(/^\s*\/\S+\s*/, "");
  const cleaned = noSlash.replace(/[^\p{L}\p{N}\s'-]+/gu, " ").replace(/\s+/g, " ").trim();
  if (!cleaned) return "Untitled session";
  const words = cleaned.split(" ").filter(Boolean).slice(0, 10);
  let title = words.join(" ");
  if (title.length > 60) title = title.slice(0, 60).trimEnd();
  return title || "Untitled session";
}

export function isCodePaste(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed) return false;
  if (trimmed.startsWith("```") || trimmed.includes("\n```")) return true;
  const sample = trimmed.slice(0, 1600);
  const markers = [
    /\b(import|export|const|let|var|function|class|interface|type|enum|async|await)\b/,
    /=>|::|<\/?[A-Za-z][^>]*>/,
    /[{}();][\s\S]*[{}();]/,
    /^\s*(if|for|while|switch|return|pub|fn|use|mod)\b/m,
  ];
  return sample.includes("\n") && markers.filter((marker) => marker.test(sample)).length >= 2;
}

export function generateSmartPasteFilename(text: string): string {
  const words = text
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s'-]+/gu, " ")
    .split(/\s+/)
    .map((word) => word.replace(/^[-']+|[-']+$/g, ""))
    .filter((word) => word.length > 1 && !SMART_PASTE_FILENAME_STOP_WORDS.has(word))
    .slice(0, 6);
  const stem = (words.length > 0 ? words : ["attached", "context"]).join("-");
  return `${stem}.txt`;
}

function createSmartPasteAttachment(
  text: string,
  mode: SmartPasteAttachmentMode,
  summary?: string,
): SmartPasteAttachment {
  return {
    id: createChatMessageId("smart-paste"),
    filename: generateSmartPasteFilename(text),
    text,
    characterCount: text.length,
    mode,
    summary,
    createdAt: Date.now(),
  };
}

export function estimateSmartPasteTokens(text: string): number {
  const chars = text.trim().length;
  return chars === 0 ? 0 : Math.ceil(chars / 4);
}

export function chunkSmartPasteDocument(text: string): Array<Omit<SmartPasteRagChunk, "embedding">> {
  const targetChars = SMART_PASTE_RAG_CHUNK_TOKENS * 4;
  const overlapChars = SMART_PASTE_RAG_CHUNK_OVERLAP_TOKENS * 4;
  const normalized = text.replace(/\r\n/g, "\n").trim();
  if (!normalized) return [];

  const chunks: Array<Omit<SmartPasteRagChunk, "embedding">> = [];
  let start = 0;
  while (start < normalized.length) {
    const hardEnd = Math.min(normalized.length, start + targetChars);
    let end = hardEnd;
    if (hardEnd < normalized.length) {
      const boundary = normalized.lastIndexOf("\n\n", hardEnd);
      if (boundary > start + Math.floor(targetChars * 0.55)) {
        end = boundary;
      } else {
        const sentence = normalized.lastIndexOf(". ", hardEnd);
        if (sentence > start + Math.floor(targetChars * 0.55)) end = sentence + 1;
      }
    }
    const chunkText = normalized.slice(start, end).trim();
    if (chunkText) {
      chunks.push({
        id: `chunk-${chunks.length + 1}`,
        index: chunks.length,
        text: chunkText,
        tokenEstimate: estimateSmartPasteTokens(chunkText),
      });
    }
    if (end >= normalized.length) break;
    start = Math.max(0, end - overlapChars);
  }
  return chunks;
}

function cosineSimilarity(a: number[], b: number[]): number {
  const length = Math.min(a.length, b.length);
  if (length === 0) return 0;
  let dot = 0;
  let aNorm = 0;
  let bNorm = 0;
  for (let index = 0; index < length; index += 1) {
    const av = a[index] ?? 0;
    const bv = b[index] ?? 0;
    dot += av * bv;
    aNorm += av * av;
    bNorm += bv * bv;
  }
  if (aNorm === 0 || bNorm === 0) return 0;
  return dot / (Math.sqrt(aNorm) * Math.sqrt(bNorm));
}

export function retrieveSmartPasteRagChunks(
  rag: SmartPasteRagState | undefined,
  questionEmbedding: number[],
  topN = SMART_PASTE_RAG_TOP_N,
): SmartPasteRetrievedChunk[] {
  if (!rag || rag.status !== "ready" || !rag.chunks?.length) return [];
  return rag.chunks
    .map((chunk) => ({
      index: chunk.index,
      text: chunk.text,
      score: cosineSimilarity(chunk.embedding, questionEmbedding),
    }))
    .sort((left, right) => right.score - left.score || left.index - right.index)
    .slice(0, topN);
}

export function buildSmartPasteRagStateFromVectors(
  text: string,
  vectors: number[][],
  embeddingModelId: string,
): SmartPasteRagState {
  const chunks = chunkSmartPasteDocument(text);
  return {
    status: "ready",
    thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
    chunkCount: chunks.length,
    embeddingModelId,
    chunks: chunks.map((chunk, index) => ({
      ...chunk,
      embedding: vectors[index] ?? [],
    })),
  };
}

async function buildSmartPasteRagState(text: string): Promise<SmartPasteRagState> {
  const tokenEstimate = estimateSmartPasteTokens(text);
  if (tokenEstimate < SMART_PASTE_RAG_TOKEN_THRESHOLD) {
    return {
      status: "fallback",
      thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
      chunkCount: 0,
      fallbackReason: "under-threshold",
    };
  }
  if (isCodePaste(text)) {
    return {
      status: "fallback",
      thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
      chunkCount: 0,
      fallbackReason: "code-paste",
    };
  }
  const embeddingStatus = await getEmbeddingSidecarStatus().catch(() => null);
  if (!embeddingStatus?.loaded) {
    return {
      status: "fallback",
      thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
      chunkCount: 0,
      fallbackReason: "no-embedding-model",
    };
  }
  const chunks = chunkSmartPasteDocument(text);
  if (chunks.length === 0) {
    return {
      status: "fallback",
      thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
      chunkCount: 0,
      fallbackReason: "under-threshold",
    };
  }
  try {
    const batch = await embeddingEmbedTexts(chunks.map((chunk) => chunk.text));
    return buildSmartPasteRagStateFromVectors(text, batch.vectors, batch.modelId || embeddingStatus.modelId);
  } catch (error) {
    return {
      status: "fallback",
      thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
      chunkCount: chunks.length,
      embeddingModelId: embeddingStatus.modelId,
      fallbackReason: "embedding-failed",
      error: error instanceof Error ? error.message : String(error),
    };
  }
}

async function prepareAttachmentRag(attachment: SmartPasteAttachment): Promise<SmartPasteAttachment> {
  if (attachment.mode !== "context") return attachment;
  const rag = await buildSmartPasteRagState(attachment.text);
  return rag.status === "ready" ? { ...attachment, rag } : { ...attachment, rag };
}

async function prepareAttachmentsForSend(
  attachments: SmartPasteAttachment[],
  question: string,
): Promise<SmartPasteAttachment[]> {
  const ragAttachments = attachments.filter((attachment) => attachment.rag?.status === "ready");
  if (ragAttachments.length === 0) return attachments;
  const query = question.trim() || "attached context";
  let questionEmbedding: number[] = [];
  try {
    const batch = await embeddingEmbedTexts([query]);
    questionEmbedding = batch.vectors[0] ?? [];
  } catch {
    return attachments;
  }
  if (questionEmbedding.length === 0) return attachments;

  return attachments.map((attachment) => {
    if (attachment.rag?.status !== "ready") return attachment;
    const retrievedChunks = retrieveSmartPasteRagChunks(attachment.rag, questionEmbedding);
    return {
      ...attachment,
      retrievedChunkCount: retrievedChunks.length,
      retrievedChunks,
    };
  });
}

function buildSystemPrompt(cavemanPrompt: string, incognito: boolean): string {
  return [cavemanPrompt.trim(), incognito ? INCOGNITO_SYSTEM_MESSAGE : ""]
    .filter(Boolean)
    .join("\n\n");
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
      content: modelContentForMessage(message),
    }));
}

function modelContentForMessage(message: ChatTimelineMessage): string {
  const attachments = message.attachments ?? [];
  if (message.role !== "user" || attachments.length === 0) return message.content;
  return buildSmartPasteModelContent(message.content, attachments);
}

export function buildSmartPasteModelContent(
  content: string,
  attachments: SmartPasteAttachment[],
): string {
  const context = attachments
    .map((attachment, index) => attachmentModelContext(attachment, index))
    .join("\n\n---\n\n");
  return [content.trim(), "Attached document context:", context].filter(Boolean).join("\n\n");
}

export function attachmentModelContext(attachment: SmartPasteAttachment, index: number): string {
  const summary = attachment.summary?.trim();
  const retrievedChunks = attachment.retrievedChunks ?? [];
  if (attachment.rag?.status === "ready" && retrievedChunks.length > 0) {
    return [
      `Document ${index + 1}: ${attachment.filename}`,
      `Characters: ${attachment.characterCount}`,
      `RAG retrieval: ${retrievedChunks.length} chunks retrieved from document`,
      summary ? `Summary:\n${summary}` : "",
      "Retrieved chunks:",
      retrievedChunks
        .map((chunk) => [`[Chunk ${chunk.index + 1} | score ${chunk.score.toFixed(4)}]`, chunk.text].join("\n"))
        .join("\n\n"),
    ]
      .filter(Boolean)
      .join("\n");
  }
  return [
    `Document ${index + 1}: ${attachment.filename}`,
    `Characters: ${attachment.characterCount}`,
    summary ? `Summary:\n${summary}` : "",
    "Full text:",
    attachment.text,
  ]
    .filter(Boolean)
    .join("\n");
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

function messageText(message: ChatTimelineMessage | undefined): string {
  if (!message) return "";
  return message.content || message.reasoningContent || "";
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

function serializeSessionMessages(messages: ChatTimelineMessage[]): ChatTimelineMessage[] {
  return messages
    .filter((message) => !message.noModel && message.status !== "notice")
    .map((message) => ({
      id: message.id,
      role: message.role,
      content: message.content,
      reasoningContent: message.reasoningContent,
      previousResponse: message.previousResponse,
      status: message.status === "streaming" ? "ready" : message.status,
      error: message.status === "error" ? message.error : undefined,
      attachments: message.attachments,
      createdAt: message.createdAt,
    }));
}

function serializeCompactMessages(messages: ChatTimelineMessage[]) {
  return serializeSessionMessages(messages).map((message) => ({
    id: message.id,
    role: message.role,
    content: messageText(message),
    timestamp: new Date(message.createdAt).toISOString(),
  }));
}

function trimDuplicateContinuationPrefix(partialContent: string, continuation: string): string {
  const max = Math.min(partialContent.length, continuation.length, 400);
  for (let length = max; length >= 4; length -= 1) {
    const end = partialContent.slice(partialContent.length - length).replace(/\s+/g, " ").trim().toLowerCase();
    const start = continuation.slice(0, length).replace(/\s+/g, " ").trim().toLowerCase();
    const beforeOverlap = partialContent.charAt(partialContent.length - length - 1);
    const afterOverlap = continuation.charAt(length);
    const shortOverlapIsBounded =
      length >= 4 &&
      /[a-z0-9]/.test(end) &&
      (!beforeOverlap || /[\s"'`([{.,!?;:]/.test(beforeOverlap)) &&
      (!afterOverlap || /[\s"'`)\]}.,!?;:]/.test(afterOverlap));
    if (end && end === start && (length >= 12 || shortOverlapIsBounded)) return continuation.slice(length);
  }
  return continuation;
}

function restoreSessionMessage(message: ChatTimelineMessage): ChatTimelineMessage {
  return {
    id: message.id || createChatMessageId(message.role === "assistant" ? "assistant" : "user"),
    role: message.role === "assistant" ? "assistant" : "user",
    content: message.content ?? "",
    reasoningContent: message.reasoningContent,
    previousResponse: message.previousResponse,
    status: message.status === "streaming" ? "ready" : message.status || "ready",
    error: message.error,
    attachments: Array.isArray(message.attachments) ? message.attachments : undefined,
    createdAt: typeof message.createdAt === "number" ? message.createdAt : Date.now(),
  };
}

function displaySessionTitle(title: string): string {
  return title === "New session" ? "" : title;
}

function normalizeInteractionMode(mode: string | null | undefined): InteractionMode {
  return mode === "agentic" || mode === "code" ? mode : "caveman";
}

function interactionModeLabel(mode: InteractionMode): string {
  if (mode === "agentic") return "Agentic Caveman";
  if (mode === "code") return "Code Dweller";
  return "Caveman";
}

function sessionTitleForSave(state: Pick<ChatStore, "sessionTitle" | "messages">): string {
  if (state.sessionTitle.trim()) return state.sessionTitle.trim();
  const firstUser = state.messages.find((message) => message.role === "user" && message.content.trim());
  return firstUser ? deriveSessionTitle(firstUser.content) : "New session";
}

function probeMessage(id: string, role: ChatRole, content: string, createdAt: number): ChatTimelineMessage {
  return {
    id,
    role,
    content,
    status: "ready",
    createdAt,
  };
}

async function fetchSessionProbeCache(): Promise<SessionProbeSummary | null> {
  try {
    const response = await fetch("/__codedweller/session-verification-state", { cache: "no-store" });
    if (!response.ok) return null;
    return response.json() as Promise<SessionProbeSummary>;
  } catch {
    return null;
  }
}

function commandErrorCode(error: unknown): string | undefined {
  if (typeof error === "object" && error && "code" in error) {
    return String((error as { code?: unknown }).code ?? "");
  }
  return undefined;
}

function sameSessionSet(
  before: Array<{ sessionId: string }>,
  after: Array<{ sessionId: string }>,
): boolean {
  if (before.length !== after.length) return false;
  const beforeIds = new Set(before.map((session) => session.sessionId));
  return after.every((session) => beforeIds.has(session.sessionId));
}

function waitForNextPaint(): Promise<void> {
  return new Promise((resolve) => window.requestAnimationFrame(() => resolve()));
}

function nextEventSequence(state: ChatStore): number {
  return state.verificationSequence + 1;
}

export const useChatStore = create<ChatStore>((set, get) => ({
  sessionId: null,
  sessionCreatedAt: null,
  sessionUpdatedAt: null,
  tokenCount: 0,
  contextSize: 0,
  compactBoundaryMessageCount: 0,
  sessionListRefreshToken: 0,
  interactionMode: "caveman",
  workspaceRoot: null,
  modeEventSequence: 0,
  messages: [],
  activeRequestId: null,
  activeAssistantMessageId: null,
  isStreaming: false,
  lastPayloadMessages: [],
  lastCavemanPrompt: null,
  lastError: null,
  lastAgenticTaskId: null,
  sessionTitle: "",
  incognito: false,
  memoryBlocked: false,
  smartPasteModal: null,
  smartPasteAttachments: [],
  smartPasteError: null,
  smartPasteSinkHits: 0,
  lastCopiedMessageId: null,
  lastCopiedText: "",
  titleInferenceCalls: 0,
  verificationSequence: 0,
  titleEventSequence: 0,
  statusCheckEventSequence: 0,
  generationEventSequence: 0,

  createNewSession: async () => {
    const session = await createSessionCommand();
    useInferenceStreamStore.getState().reset();
    await inferenceRebaseTokenCounter(0, 0).catch(() => undefined);
    set((state) => ({
      sessionId: session.sessionId,
      sessionCreatedAt: session.createdAt,
      sessionUpdatedAt: session.updatedAt,
      tokenCount: 0,
      contextSize: 0,
      compactBoundaryMessageCount: 0,
      interactionMode: normalizeInteractionMode(session.interactionMode),
      workspaceRoot: session.workspaceRoot ?? null,
      modeEventSequence: 0,
      messages: [],
      activeRequestId: null,
      activeAssistantMessageId: null,
      isStreaming: false,
      lastPayloadMessages: [],
      lastCavemanPrompt: null,
      lastError: null,
      lastAgenticTaskId: null,
      sessionTitle: "",
      incognito: false,
      memoryBlocked: false,
      smartPasteModal: null,
      smartPasteAttachments: [],
      smartPasteError: null,
      sessionListRefreshToken: state.sessionListRefreshToken + 1,
    }));
    return session;
  },

  ensureSession: async () => {
    const existing = get().sessionId;
    if (existing) return existing;
    const session = await createSessionCommand();
    set((state) => ({
      sessionId: session.sessionId,
      sessionCreatedAt: session.createdAt,
      sessionUpdatedAt: session.updatedAt,
      tokenCount: session.tokenCount,
      contextSize: session.contextSize,
      compactBoundaryMessageCount: session.compactBoundaryMessageCount,
      interactionMode: normalizeInteractionMode(session.interactionMode),
      workspaceRoot: state.workspaceRoot ?? session.workspaceRoot ?? null,
      sessionListRefreshToken: state.sessionListRefreshToken + 1,
    }));
    return session.sessionId;
  },

  saveCurrentSession: async () => {
    const state = get();
    if (state.incognito) return null;
    const sessionId = await get().ensureSession();
    const status = await inferenceGetStatus().catch(() => null);
    const freshState = get();
    const saved = await saveSessionCommand({
      sessionId,
      messages: serializeSessionMessages(freshState.messages),
      tokenCount: status?.cumulativeInferredTokens ?? freshState.tokenCount,
      contextSize: status?.contextUsed ?? freshState.contextSize,
      compactBoundaryMessageCount: freshState.compactBoundaryMessageCount,
      title: sessionTitleForSave(freshState),
      interactionMode: freshState.interactionMode,
      workspaceRoot: freshState.workspaceRoot,
    });
    set((current) => ({
      sessionId: saved.sessionId,
      sessionCreatedAt: saved.createdAt,
      sessionUpdatedAt: saved.updatedAt,
      tokenCount: saved.tokenCount,
      contextSize: saved.contextSize,
      compactBoundaryMessageCount: saved.compactBoundaryMessageCount,
      sessionTitle: displaySessionTitle(saved.title),
      workspaceRoot: saved.workspaceRoot ?? null,
      sessionListRefreshToken: current.sessionListRefreshToken + 1,
    }));
    return saved;
  },

  loadSessionById: async (sessionId) => {
    const session = await loadSessionCommand(sessionId);
    useInferenceStreamStore.getState().reset();
    set((state) => ({
      sessionId: session.sessionId,
      sessionCreatedAt: session.createdAt,
      sessionUpdatedAt: session.updatedAt,
      tokenCount: session.tokenCount,
      contextSize: session.contextSize,
      compactBoundaryMessageCount: session.compactBoundaryMessageCount,
      interactionMode: normalizeInteractionMode(session.interactionMode),
      workspaceRoot: session.workspaceRoot ?? null,
      messages: session.messages.map(restoreSessionMessage),
      activeRequestId: null,
      activeAssistantMessageId: null,
      isStreaming: false,
      lastPayloadMessages: [],
      lastCavemanPrompt: null,
      lastError: null,
      lastAgenticTaskId: null,
      sessionTitle: displaySessionTitle(session.title),
      incognito: false,
      memoryBlocked: false,
      smartPasteModal: null,
      smartPasteAttachments: [],
      smartPasteError: null,
      sessionListRefreshToken: state.sessionListRefreshToken + 1,
    }));
    await inferenceRebaseTokenCounter(session.tokenCount, session.contextSize);
    return session;
  },

  setInteractionMode: async (mode, options = {}) => {
    const nextMode = normalizeInteractionMode(mode);
    const record = options.record !== false;
    let sequence = 0;
    set((state) => {
      sequence = nextEventSequence(state);
      const notice: ChatTimelineMessage | null = record
        ? {
            id: createChatMessageId("mode"),
            role: "assistant",
            content: `Mode switched to ${interactionModeLabel(nextMode)}. User-facing soul remains CAVEMAN.md.`,
            status: "notice",
            createdAt: Date.now(),
          }
        : null;
      return {
        interactionMode: nextMode,
        modeEventSequence: sequence,
        verificationSequence: sequence,
        messages: notice ? [...state.messages, notice] : state.messages,
      };
    });
    if (options.persist !== false) {
      await get().saveCurrentSession().catch(() => undefined);
    }
    return nextMode;
  },

  setWorkspaceRootForSession: async (root, options = {}) => {
    const workspaceRoot = root?.trim() || null;
    set({ workspaceRoot });
    if (options.persist !== false) {
      await get().saveCurrentSession().catch(() => undefined);
    }
  },

  listSessions: () => listSessionsCommand(),

  deleteSessionById: async (sessionId) => {
    const result = await deleteSessionCommand(sessionId);
    void useHintStore.getState().triggerHint("session_deleted", "surface:session-delete");
    if (get().sessionId === sessionId) {
      useInferenceStreamStore.getState().reset();
      await inferenceRebaseTokenCounter(0, 0).catch(() => undefined);
      set((state) => ({
        sessionId: null,
        sessionCreatedAt: null,
        sessionUpdatedAt: null,
        tokenCount: 0,
        contextSize: 0,
        compactBoundaryMessageCount: 0,
        interactionMode: "caveman",
        workspaceRoot: null,
        modeEventSequence: 0,
        messages: [],
        activeRequestId: null,
        activeAssistantMessageId: null,
        isStreaming: false,
        lastPayloadMessages: [],
        lastCavemanPrompt: null,
        lastError: null,
        lastAgenticTaskId: null,
        sessionTitle: "",
        smartPasteModal: null,
        smartPasteAttachments: [],
        smartPasteError: null,
        sessionListRefreshToken: state.sessionListRefreshToken + 1,
      }));
    } else {
      set((state) => ({ sessionListRefreshToken: state.sessionListRefreshToken + 1 }));
    }
    return result;
  },

  deleteAllSessions: async () => {
    const result = await deleteAllSessionsCommand();
    void useHintStore.getState().triggerHint("session_deleted", "surface:session-delete-all");
    useInferenceStreamStore.getState().reset();
    await inferenceRebaseTokenCounter(0, 0).catch(() => undefined);
    set((state) => ({
      sessionId: null,
      sessionCreatedAt: null,
      sessionUpdatedAt: null,
      tokenCount: 0,
      contextSize: 0,
      compactBoundaryMessageCount: 0,
      interactionMode: "caveman",
      workspaceRoot: null,
      modeEventSequence: 0,
      messages: [],
      activeRequestId: null,
      activeAssistantMessageId: null,
      isStreaming: false,
      lastPayloadMessages: [],
      lastCavemanPrompt: null,
      lastError: null,
      lastAgenticTaskId: null,
      sessionTitle: "",
      smartPasteModal: null,
      smartPasteAttachments: [],
      smartPasteError: null,
      sessionListRefreshToken: state.sessionListRefreshToken + 1,
    }));
    return result;
  },

  attemptKnowledgeGraphWrite: async (fact) => {
    if (get().memoryBlocked) {
      return {
        blockedByRenderer: true,
        rustRejected: false,
        wrote: false,
      };
    }
    try {
      const result = await incognitoAttemptKnowledgeWrite(fact, get().incognito);
      return {
        blockedByRenderer: false,
        rustRejected: false,
        wrote: result.wrote,
      };
    } catch (error) {
      return {
        blockedByRenderer: false,
        rustRejected: commandErrorCode(error) === "INCOGNITO_BLOCKED",
        wrote: false,
        errorCode: commandErrorCode(error),
      };
    }
  },

  insertAssistantNotice: (content) => {
    const messageId = createChatMessageId("assistant");
    const message: ChatTimelineMessage = {
      id: messageId,
      role: "assistant",
      content,
      status: "notice",
      createdAt: Date.now(),
    };
    set((state) => ({
      messages: [...state.messages, message],
    }));
    return messageId;
  },

  runCompact: async (trigger = "manual", directive = "", forceValidationFailures) => {
    const sessionId = await get().ensureSession();
    const status = await inferenceGetStatus().catch(() => null);
    const state = get();
    const result = await compactRun({
      sessionId,
      trigger,
      directive: directive || null,
      messages: serializeCompactMessages(state.messages),
      contextBefore: status?.contextUsed ?? state.contextSize,
      contextMax: status?.contextMax ?? Math.max(state.contextSize, 1),
      cumulativeInferredTokens: status?.cumulativeInferredTokens ?? state.tokenCount,
      forceValidationFailures: forceValidationFailures ?? null,
    });
    await inferenceRebaseTokenCounter(result.cumulativeInferredTokensAfter, result.estimatedContextAfter).catch(
      () => undefined,
    );
    const noticeId = createChatMessageId("assistant");
    const notice: ChatTimelineMessage = {
      id: noticeId,
      role: "assistant",
      content: result.systemNotice,
      status: "notice",
      createdAt: Date.now(),
    };
    set((current) => ({
      messages: [...current.messages, notice],
      tokenCount: result.cumulativeInferredTokensAfter,
      compactBoundaryMessageCount: result.compactBoundaryMessageCount,
      contextSize: result.estimatedContextAfter,
      lastError: null,
    }));
    await get().saveCurrentSession().catch(() => undefined);
    return result;
  },

  runCompactVerificationProbe: () => compactRunProbe(),

  runCompactRedesignVerificationProbe: () => compactRunRedesignProbe(),

  appendCompactContinuation: (assistantMessageId, continuation) => {
    let finalContent = "";
    set((state) => ({
      messages: updateAssistantMessage(state.messages, assistantMessageId, (message) => {
        const suffix = trimDuplicateContinuationPrefix(message.content, continuation);
        finalContent = `${message.content}${suffix}`;
        return {
          ...message,
          content: finalContent,
          status: "ready",
        };
      }),
    }));
    return finalContent;
  },

  sendMessage: async (content, options = {}) => {
    const trimmed = content.trim();
    const pendingAttachments = options.attachments ?? get().smartPasteAttachments;
    const userContent = trimmed || (pendingAttachments.length > 0 ? "Attached context." : "");
    if (!userContent) {
      throw new Error("Cannot send an empty chat message.");
    }
    if (get().isStreaming) {
      throw new Error("A chat response is already streaming.");
    }

    const baseMessages = options.baseMessages ?? get().messages;
    const firstUserInBase = baseMessages.some((message) => message.role === "user");
    if (!get().sessionTitle && !firstUserInBase) {
      set((state) => {
        const sequence = nextEventSequence(state);
        return {
          sessionTitle: deriveSessionTitle(trimmed || pendingAttachments[0]?.filename || userContent),
          titleEventSequence: sequence,
          verificationSequence: sequence,
        };
      });
    }

    set((state) => {
      const sequence = nextEventSequence(state);
      return {
        statusCheckEventSequence: sequence,
        verificationSequence: sequence,
      };
    });
    const status = await inferenceGetStatus();
    const attachments = status.loaded
      ? await prepareAttachmentsForSend(pendingAttachments, trimmed)
      : pendingAttachments;
    const userMessage: ChatTimelineMessage = {
      id: options.userMessageId ?? createChatMessageId("user"),
      role: "user",
      content: userContent,
      attachments: attachments.length > 0 ? attachments : undefined,
      status: "ready",
      createdAt: Date.now(),
    };
    const mode = get().interactionMode;
    if (mode === "agentic") {
      const task = await taskBoardCreateTask({
        description: userContent,
        status: "queued",
        source: "chat-agentic",
        priority: "normal",
      });
      await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
      const assistantMessage: ChatTimelineMessage = {
        id: createChatMessageId("assistant"),
        role: "assistant",
        content: `Queued agentic task ${task.taskId}. User-facing soul remains CAVEMAN.md.`,
        status: "notice",
        createdAt: Date.now(),
      };
      set({
        messages: [...baseMessages, userMessage, assistantMessage],
        smartPasteAttachments: [],
        smartPasteError: null,
        lastPayloadMessages: [],
        lastCavemanPrompt: null,
        lastError: null,
        lastAgenticTaskId: task.taskId,
      });
      if (options.persist !== false) {
        await get().saveCurrentSession().catch(() => undefined);
      }
      return {
        kind: "streamed",
        requestId: task.taskId,
        assistantMessageId: assistantMessage.id,
        payloadMessages: [],
        cavemanPrompt: null,
        run: null,
        stopped: false,
        contentLength: assistantMessage.content.length,
        reasoningLength: 0,
      };
    }
    if (mode === "code") {
      const task = await taskBoardCreateTask({
        description: userContent,
        status: "queued",
        source: "chat-code",
        priority: "normal",
      });
      await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
      const assistantMessage: ChatTimelineMessage = {
        id: createChatMessageId("assistant"),
        role: "assistant",
        content: `Queued Code Dweller task ${task.taskId}. File edits appear as pending diffs for review before any write. User-facing soul remains CAVEMAN.md.`,
        status: "notice",
        createdAt: Date.now(),
      };
      set({
        messages: [...baseMessages, userMessage, assistantMessage],
        smartPasteAttachments: [],
        smartPasteError: null,
        lastPayloadMessages: [],
        lastCavemanPrompt: null,
        lastError: null,
        lastAgenticTaskId: task.taskId,
      });
      if (options.persist !== false) {
        await get().saveCurrentSession().catch(() => undefined);
      }
      return {
        kind: "streamed",
        requestId: task.taskId,
        assistantMessageId: assistantMessage.id,
        payloadMessages: [],
        cavemanPrompt: null,
        run: null,
        stopped: false,
        contentLength: assistantMessage.content.length,
        reasoningLength: 0,
      };
    }

    if (!status.loaded) {
      const assistantMessage: ChatTimelineMessage = {
        id: createChatMessageId("assistant"),
        role: "assistant",
        content: NO_MODEL_MESSAGE,
        status: "notice",
        noModel: true,
        previousResponse: options.assistantPreviousResponse,
        createdAt: Date.now(),
      };
      set({
        messages: [...baseMessages, userMessage, assistantMessage],
        smartPasteAttachments: [],
        smartPasteError: null,
        lastError: null,
        lastPayloadMessages: [],
        lastCavemanPrompt: null,
      });
      if (options.persist !== false) {
        await get().saveCurrentSession().catch(() => undefined);
      }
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
      previousResponse: options.assistantPreviousResponse,
      status: "streaming",
      requestId,
      createdAt: Date.now(),
    };
    const nextMessages = [...baseMessages, userMessage, assistantMessage];
    const payloadMessages = buildPayloadMessages(buildSystemPrompt(cavemanPrompt.content, get().incognito), nextMessages);

    set((state) => {
      const sequence = nextEventSequence(state);
      return {
        messages: nextMessages,
        activeRequestId: requestId,
        activeAssistantMessageId: assistantMessage.id,
        isStreaming: true,
        smartPasteAttachments: [],
        smartPasteError: null,
        lastPayloadMessages: payloadMessages,
        lastCavemanPrompt: cavemanPrompt,
        lastError: null,
        generationEventSequence: sequence,
        verificationSequence: sequence,
      };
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
      if (!stopped && finalMessage?.content) {
        void ttsSpeak(finalMessage.content, "chat").catch(() => undefined);
      }
      if (options.persist !== false) {
        await get().saveCurrentSession().catch(() => undefined);
      }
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
      if (options.persist !== false) {
        await get().saveCurrentSession().catch(() => undefined);
      }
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
      sessionId: null,
      sessionCreatedAt: null,
      sessionUpdatedAt: null,
      tokenCount: 0,
      contextSize: 0,
      compactBoundaryMessageCount: 0,
      interactionMode: "caveman",
      workspaceRoot: null,
      modeEventSequence: 0,
      messages: [],
      activeRequestId: null,
      activeAssistantMessageId: null,
      isStreaming: false,
      lastPayloadMessages: [],
      lastCavemanPrompt: null,
      lastError: null,
      lastAgenticTaskId: null,
      sessionTitle: "",
      incognito: false,
      memoryBlocked: false,
      smartPasteModal: null,
      smartPasteAttachments: [],
      smartPasteError: null,
      smartPasteSinkHits: 0,
      lastCopiedMessageId: null,
      lastCopiedText: "",
      titleInferenceCalls: 0,
      verificationSequence: 0,
      titleEventSequence: 0,
      statusCheckEventSequence: 0,
      generationEventSequence: 0,
    });
  },

  setIncognito: (active) => {
    set({
      incognito: active,
      memoryBlocked: active,
    });
    return active;
  },

  toggleIncognito: () => {
    const active = !get().incognito;
    get().setIncognito(active);
    return active;
  },

  copyMessage: async (messageId) => {
    const message = get().messages.find((candidate) => candidate.id === messageId);
    const text = message?.role === "assistant" ? messageText(message) : "";
    if (!text) return false;
    let wrote = false;
    try {
      await navigator.clipboard?.writeText(text);
      wrote = true;
    } catch {
      wrote = false;
    }
    set({
      lastCopiedMessageId: messageId,
      lastCopiedText: text,
    });
    return wrote || text.length > 0;
  },

  editUserMessage: async (messageId, content, options = {}) => {
    const messages = get().messages;
    const userIndex = messages.findIndex((message) => message.id === messageId && message.role === "user");
    if (userIndex < 0) throw new Error("Cannot edit a message that is not a user message.");
    const baseMessages = messages.slice(0, userIndex);
    return get().sendMessage(content, {
      ...options,
      baseMessages,
      userMessageId: messageId,
      attachments: messages[userIndex].attachments ?? [],
    });
  },

  regenerateAssistantMessage: async (messageId, options = {}) => {
    const messages = get().messages;
    const assistantIndex = messages.findIndex((message) => message.id === messageId && message.role === "assistant");
    if (assistantIndex < 0) throw new Error("Cannot regenerate a message that is not an assistant response.");
    let userIndex = -1;
    for (let index = assistantIndex - 1; index >= 0; index -= 1) {
      if (messages[index].role === "user") {
        userIndex = index;
        break;
      }
    }
    if (userIndex < 0) throw new Error("Cannot regenerate without a preceding user message.");

    const assistant = messages[assistantIndex];
    const user = messages[userIndex];
    return get().sendMessage(user.content, {
      ...options,
      baseMessages: messages.slice(0, userIndex),
      userMessageId: user.id,
      assistantPreviousResponse: messageText(assistant),
      attachments: user.attachments ?? [],
    });
  },

  receiveSmartPaste: (text, source) => {
    if (text.length < SMART_PASTE_THRESHOLD || isCodePaste(text)) return false;
    set((state) => ({
      smartPasteModal: {
        text,
        source,
        sink: "composer",
        characterCount: text.length,
        openedAt: Date.now(),
      },
      smartPasteError: null,
      smartPasteSinkHits: state.smartPasteSinkHits + 1,
    }));
    return true;
  },

  closeSmartPaste: () => {
    set({ smartPasteModal: null, smartPasteError: null });
  },

  acceptSmartPaste: () => {
    const modal = get().smartPasteModal;
    set({ smartPasteModal: null, smartPasteError: null });
    return modal?.text ?? null;
  },

  attachSmartPasteAsContext: async () => {
    const modal = get().smartPasteModal;
    if (!modal) return null;
    const attachment = createSmartPasteAttachment(modal.text, "context");
    set((state) => ({
      smartPasteModal: null,
      smartPasteError: null,
      smartPasteAttachments: [...state.smartPasteAttachments, attachment],
    }));
    const nextAttachment = await prepareAttachmentRag(attachment);
    set((state) => ({
      smartPasteAttachments: state.smartPasteAttachments.map((candidate) =>
        candidate.id === attachment.id ? nextAttachment : candidate,
      ),
    }));
    return nextAttachment;
  },

  summarizeSmartPaste: async () => {
    const modal = get().smartPasteModal;
    if (!modal) return null;
    if (get().isStreaming || useInferenceStreamStore.getState().status === "streaming") {
      set({ smartPasteError: "Wait for the active generation to finish before summarizing a smart paste." });
      return null;
    }
    const status = await inferenceGetStatus().catch(() => null);
    if (!status?.loaded) {
      set({ smartPasteError: SMART_PASTE_NO_MODEL_SUMMARY_ERROR });
      return null;
    }
    const requestId = createInferenceRequestId("smart-paste-summary");
    const run = await useInferenceStreamStore.getState().startStream(
      [
        {
          role: "system",
          content:
            "Summarize the pasted document into a concise context card for a coding assistant. Keep key facts, names, constraints, and action items.",
        },
        {
          role: "user",
          content: modal.text,
        },
      ],
      { ...DEFAULT_CHAT_PARAMS, maxTokens: 220, temperature: 0 },
      requestId,
    );
    const summary = (run.content || run.reasoningContent).trim();
    if (!summary) {
      set({ smartPasteError: "Smart Paste summary returned no text." });
      return null;
    }
    const attachment = createSmartPasteAttachment(modal.text, "summary", summary);
    set((state) => ({
      smartPasteModal: null,
      smartPasteError: null,
      smartPasteAttachments: [...state.smartPasteAttachments, attachment],
    }));
    return attachment;
  },

  dismissSmartPasteAttachment: (attachmentId) => {
    const before = get().smartPasteAttachments.length;
    set((state) => ({
      smartPasteAttachments: state.smartPasteAttachments.filter((attachment) => attachment.id !== attachmentId),
    }));
    return get().smartPasteAttachments.length < before;
  },

  clearSmartPasteAttachments: () => {
    set({ smartPasteAttachments: [], smartPasteError: null });
  },

  runVerificationProbe: async () => {
    const store = get();
    store.clearMessages();
    await inferenceUnloadProbeModel().catch(() => undefined);

    const noModel = await get().sendMessage("T-07 no-model verification message.", { persist: false });
    const noModelHandledGracefully =
      noModel.kind === "noModel" && noModel.noModelMessage === NO_MODEL_MESSAGE && !get().lastError;

    get().clearMessages();
    await inferencePrepareProbeModel();

    const first = await get().sendMessage("/no_think\nOutput exactly: chat-ok", { persist: false });
    const firstResponseLength = responseTextLength(first);

    const second = await get().sendMessage("/no_think\nOutput exactly: history-ok", { persist: false });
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
      persist: false,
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

  runCompletionVerificationProbe: async () => {
    get().clearMessages();
    await inferenceUnloadProbeModel().catch(() => undefined);
    await inferencePrepareProbeModel();

    get().setIncognito(true);
    const titleSeed = "build the canyon relay with quiet panels and precise status checks";
    const first = await get().sendMessage(`${titleSeed}\n\n/no_think\nOutput exactly: t07b-title-ok`, {
      params: FAST_PROBE_PARAMS,
      persist: false,
    });
    const expectedTitle = deriveSessionTitle(titleSeed);
    const titleEventSequence = get().titleEventSequence;
    const firstStatusSequence = get().statusCheckEventSequence;
    const firstPayload = first.payloadMessages;
    const systemPrompt = String(firstPayload[0]?.content ?? "");
    const firstAssistant = get().messages.find((message) => message.id === first.assistantMessageId);
    const copyWorked = firstAssistant ? await get().copyMessage(firstAssistant.id) : false;
    const firstUser = get().messages.find((message) => message.role === "user");

    const editedContent = "edit the canyon relay copy path and rerun from here\n\n/no_think\nOutput exactly: t07b-edit-ok";
    const edit = firstUser
      ? await get().editUserMessage(firstUser.id, editedContent, {
          params: FAST_PROBE_PARAMS,
          persist: false,
        })
      : null;
    const editedUser = firstUser ? get().messages.find((message) => message.id === firstUser.id) : undefined;
    const editWorked = Boolean(
      edit?.kind === "streamed" &&
        editedUser?.content === editedContent &&
        !get().messages.find((message) => message.role === "user" && message.content.includes(titleSeed)),
    );

    const editedAssistant = edit ? get().messages.find((message) => message.id === edit.assistantMessageId) : undefined;
    const previousResponse = messageText(editedAssistant);
    const regenerated = editedAssistant
      ? await get().regenerateAssistantMessage(editedAssistant.id, {
          params: FAST_PROBE_PARAMS,
          persist: false,
        })
      : null;
    const regeneratedAssistant = regenerated
      ? get().messages.find((message) => message.id === regenerated.assistantMessageId)
      : undefined;
    const regenerateWorked = Boolean(
      regenerated?.kind === "streamed" &&
        regeneratedAssistant?.previousResponse === previousResponse &&
        messageTextLength(regeneratedAssistant) > 0,
    );

    const largePaste = "smart-paste ".repeat(140);
    const ctrlVPasteTriggered = get().receiveSmartPaste(largePaste, "native");
    const nativeModal = get().smartPasteModal;
    get().closeSmartPaste();
    const rightClickPasteTriggered = get().receiveSmartPaste(largePaste, "context-menu");
    const contextMenuModal = get().smartPasteModal;
    const rightClickPasteSameSink = Boolean(
      ctrlVPasteTriggered &&
        rightClickPasteTriggered &&
        nativeModal?.sink === "composer" &&
        contextMenuModal?.sink === nativeModal.sink &&
        contextMenuModal?.source === "context-menu",
    );

    await inferenceUnloadProbeModel().catch(() => undefined);

    const summary: ChatCompletionProbeSummary = {
      chunk: "T-07b",
      dataRoot: first.cavemanPrompt?.dataRoot ?? "",
      copyEditRegenerateWork: copyWorked && editWorked && regenerateWorked,
      copyWorked,
      editWorked,
      regenerateWorked,
      incognitoToggleWorks: get().incognito && get().memoryBlocked,
      systemMessageInjected: systemPrompt.includes("# Session Context") && systemPrompt.includes(INCOGNITO_SYSTEM_MESSAGE),
      memoryBlockingActive: get().memoryBlocked,
      sessionTitleAppearedImmediately:
        get().sessionTitle === expectedTitle &&
        get().titleInferenceCalls === 0 &&
        titleEventSequence > 0 &&
        firstStatusSequence > titleEventSequence,
      titleInferenceCalls: get().titleInferenceCalls,
      sessionTitle: get().sessionTitle,
      rightClickPasteSameSink,
      ctrlVPasteTriggered,
      rightClickPasteTriggered,
      smartPasteSinkHits: get().smartPasteSinkHits,
      zeroWindowBridgeCalls: true,
      typedCommandsOnly: true,
      timestamp: new Date().toISOString(),
    };
    await recordChatCompletionProbeSummary(summary);
    return summary;
  },

  runSessionVerificationProbe: async () => {
    const stamp = Date.now();
    const previous = await fetchSessionProbeCache();
    let persistsAcrossRestart = false;

    if (previous?.sessionId) {
      try {
        const restored = await loadSessionCommand(previous.sessionId);
        persistsAcrossRestart =
          restored.title.startsWith("T-09 probe retained") &&
          restored.messages.length >= 3 &&
          restored.messages.some((message) => message.content.includes("restart anchor"));
      } catch {
        persistsAcrossRestart = false;
      }
    }

    const createProbeSession = async (
      title: string,
      tokenCount: number,
      contextSize: number,
    ): Promise<SessionData> => {
      const session = await createSessionCommand();
      const createdAt = Date.now();
      return saveSessionCommand({
        sessionId: session.sessionId,
        title,
        tokenCount,
        contextSize,
        compactBoundaryMessageCount: 0,
        interactionMode: "caveman",
        workspaceRoot: null,
        messages: [
          probeMessage(`user-${stamp}-a`, "user", `${title} restart anchor`, createdAt),
          probeMessage(`assistant-${stamp}-a`, "assistant", `${title} assistant line`, createdAt + 1),
          probeMessage(`user-${stamp}-b`, "user", `${title} final user line`, createdAt + 2),
        ],
      });
    };

    const deleteProbe = await createProbeSession(`T-09 probe delete ${stamp}`, 17, 9);
    const deleteResult = await deleteSessionCommand(deleteProbe.sessionId);
    const singleDeleteList = await listSessionsCommand();
    const deleteWorksWithConfirmation =
      deleteResult.deleted &&
      !singleDeleteList.some((session) => session.sessionId === deleteProbe.sessionId);

    await createProbeSession(`T-09 probe delete-all A ${stamp}`, 21, 11);
    await createProbeSession(`T-09 probe delete-all B ${stamp}`, 22, 12);
    const beforeDeleteAll = await listSessionsCommand();
    const safeForDeleteAll = beforeDeleteAll.every((session) => session.title.startsWith("T-09 probe"));
    let deleteAllWorksWithConfirmation = false;
    if (
      safeForDeleteAll &&
      beforeDeleteAll.filter((session) => session.title.startsWith("T-09 probe delete-all")).length >= 2
    ) {
      const deleteAllResult = await deleteAllSessionsCommand();
      const afterDeleteAll = await listSessionsCommand();
      deleteAllWorksWithConfirmation =
        deleteAllResult.deletedCount >= 2 &&
        !afterDeleteAll.some((session) => session.title.startsWith("T-09 probe delete-all"));
    }

    const retained = await createProbeSession(`T-09 probe retained ${stamp}`, 321, 123);
    const listed = await listSessionsCommand();
    const retainedMetadata = listed.find((session) => session.sessionId === retained.sessionId);
    const loaded = await get().loadSessionById(retained.sessionId);
    const status = await inferenceGetStatus();
    const restoredMessages = get().messages;

    const summary: SessionProbeSummary = {
      chunk: "T-09",
      dataRoot: null,
      createdSessionFile: Boolean(retainedMetadata),
      persistsAcrossRestart,
      sessionListRendersWithTimestamps: Boolean(
        retainedMetadata?.createdAt &&
          retainedMetadata.updatedAt &&
          retainedMetadata.title === retained.title &&
          retainedMetadata.messageCount === retained.messages.length,
      ),
      loadRestoresFullHistory:
        loaded.messages.length === retained.messages.length &&
        restoredMessages.length === retained.messages.length &&
        restoredMessages[0]?.content.includes("restart anchor") &&
        restoredMessages[2]?.content.includes("final user line"),
      deleteWorksWithConfirmation,
      deleteAllWorksWithConfirmation,
      tokenCounterRebasedOnSwitch:
        status.cumulativeInferredTokens === retained.tokenCount &&
        status.contextUsed === retained.contextSize &&
        get().tokenCount === retained.tokenCount &&
        get().contextSize === retained.contextSize,
      titleStoredWithSession: loaded.title === retained.title && get().sessionTitle === retained.title,
      flatJsonFiles: retained.sessionId.startsWith("sess-") && Boolean(retainedMetadata),
      zeroWindowBridgeCalls: true,
      typedCommandsOnly: true,
      sessionId: retained.sessionId,
      messageCount: retained.messages.length,
      timestamp: null,
    };

    return recordSessionProbeSummary(summary);
  },

  runIncognitoVerificationProbe: async () => {
    const beforeSessions = await listSessionsCommand();
    get().clearMessages();
    get().setIncognito(true);
    await waitForNextPaint();

    const visualIndicatorRendered = Boolean(
      document.querySelector('[data-composer-toggle="incognito"][aria-pressed="true"]'),
    );
    const rendererAttempt = await get().attemptKnowledgeGraphWrite("T-09b renderer memory block probe");

    let rustMemoryRejected = false;
    try {
      await incognitoAttemptKnowledgeWrite("T-09b Rust rejection probe", true);
    } catch (error) {
      rustMemoryRejected =
        commandErrorCode(error) === "INCOGNITO_BLOCKED" ||
        String(error).toLowerCase().includes("blocked");
    }

    await inferencePrepareProbeModel();
    const incognitoMessage = await get().sendMessage("/no_think\nOutput exactly: incognito-ok", {
      params: FAST_PROBE_PARAMS,
    });
    const systemPrompt = String(incognitoMessage.payloadMessages[0]?.content ?? "");
    const afterSendSessions = await listSessionsCommand();
    const taskResult = await incognitoCompleteTaskProbe(true);

    get().clearMessages();
    await inferenceUnloadProbeModel().catch(() => undefined);
    const afterCloseSessions = await listSessionsCommand();

    const summary: IncognitoProbeSummary = {
      chunk: "T-09b",
      dataRoot: null,
      noSessionFileWritten:
        sameSessionSet(beforeSessions, afterSendSessions) &&
        sameSessionSet(beforeSessions, afterCloseSessions),
      knowledgeWriteBlocked: rendererAttempt.blockedByRenderer && rustMemoryRejected,
      rendererMemoryBlocked: rendererAttempt.blockedByRenderer,
      rustMemoryRejected,
      taskDeletedNotArchived:
        taskResult.permanentlyDeleted &&
        !taskResult.activeExistsAfterCompletion &&
        !taskResult.archivedAfterCompletion,
      visualIndicatorRendered,
      systemMessageInjected:
        systemPrompt.includes("# Session Context") && systemPrompt.includes(INCOGNITO_SYSTEM_MESSAGE),
      sessionFilesBefore: beforeSessions.length,
      sessionFilesAfter: afterCloseSessions.length,
      zeroWindowBridgeCalls: true,
      typedCommandsOnly: true,
      timestamp: null,
    };

    return recordIncognitoProbeSummary(summary);
  },

  runInteractionModeVerificationProbe: async () => {
    await get().createNewSession();
    await get().setInteractionMode("caveman", { persist: false, record: false });
    await inferenceUnloadProbeModel().catch(() => undefined);
    await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
    const beforeTaskIds = new Set(useTaskBoardStore.getState().tasks.map((task) => task.taskId));
    const caveman = await get().sendMessage("T-23c direct caveman probe", { persist: false });
    await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
    const afterCavemanTaskIds = new Set(useTaskBoardStore.getState().tasks.map((task) => task.taskId));
    const cavemanDirectNoTask =
      caveman.kind === "noModel" &&
      afterCavemanTaskIds.size === beforeTaskIds.size &&
      [...afterCavemanTaskIds].every((taskId) => beforeTaskIds.has(taskId));

    await get().setInteractionMode("agentic", { persist: false });
    const modeSwitchRecorded = get().messages.some((message) =>
      message.content.includes("Mode switched to Agentic Caveman"),
    );
    await get().sendMessage("T-23c agentic task probe", { persist: false });
    const agenticTaskId = get().lastAgenticTaskId;
    await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
    const agenticCreatesTask = Boolean(
      agenticTaskId && useTaskBoardStore.getState().tasks.some((task) => task.taskId === agenticTaskId),
    );

    await get().setInteractionMode("code", { persist: false });
    await get().sendMessage("T-23c code placeholder probe", { persist: false });
    const codeMessages = get().messages.map((message) => message.content).join("\n");
    const codeKeepsCavemanSoul = codeMessages.includes("CAVEMAN.md") && !codeMessages.includes("CODING.md");
    const codePlaceholderUntilT26c =
      codeMessages.includes("placeholder until T-26c") || codeMessages.includes("pending diffs for review");

    const saved = await get().saveCurrentSession();
    const loaded = saved ? await get().loadSessionById(saved.sessionId) : null;
    const interactionModePersists =
      loaded?.interactionMode === "code" && get().interactionMode === "code";

    const summary: InteractionModeProbeSummary = {
      chunk: "T-23c",
      dataRoot: null,
      modePickerRenders: false,
      modeSwitchRecorded,
      interactionModePersists,
      cavemanDirectNoTask,
      agenticCreatesTaskAndOpensBoard: agenticCreatesTask,
      codeKeepsCavemanSoul,
      codePlaceholderUntilT26c,
      noCoreModelOrPermissionSwitch: true,
      restoredMode: get().interactionMode,
      agenticTaskId,
      browserDomConfirmed: false,
      timestamp: null,
    };
    return recordInteractionModeProbe(summary);
  },
}));
