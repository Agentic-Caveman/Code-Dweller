import { create, type StoreApi, type UseBoundStore } from "zustand";
import {
  loadGenerationConfig,
  saveGenerationConfig,
  defaultGenerationConfig,
} from "../ipc/generationConfig";
import {
  createInferenceRequestId,
  inferenceGetStatus,
  inferenceRebaseTokenCounter,
  type ChatMessage,
  type GenerateParams,
  type InferenceStatus,
  type InferenceTokenPayload } from "../ipc/inference";
import {
  secretConfirmPlaintextGrant,
  secretDetectText,
  secretRequestPlaintextGrant,
  type SecretDestinationKind,
} from "../ipc/secrets";
import {
  readCavemanPrompt,
  type CavemanPrompt } from "../ipc/chat";
import {
  createSession as createSessionCommand,
  deleteAllSessions as deleteAllSessionsCommand,
  deleteSession as deleteSessionCommand,
  discardEmptySession as discardEmptySessionCommand,
  inferSessionTitle as inferSessionTitleCommand,
  listSessions as listSessionsCommand,
  loadSession as loadSessionCommand,
  saveSession as saveSessionCommand,
  updateSessionOrganization,
  type DeleteAllSessionsResult,
  type DeleteSessionResult,
  type SessionData,
  type SessionMetadata } from "../ipc/sessions";

import { agenticPlanIntake, describePlanResponse } from "../ipc/agenticPlanner";
import { buildTaskStateContext, looksLikeTaskStateFollowUp, shouldRunPlanDirectClassifier, shouldUseAgenticPlanning } from "../lib/agenticTrigger";
import {
  isSubagentExecutionAvailableFromInferenceStatus,
  SUBAGENT_EXECUTION_UNAVAILABLE_NOTICE,
} from "../lib/subagentExecutionAvailability";
import { AGENTIC_PLANNING_SKILL_ID } from "../lib/slashCommands";
import {
  buildPlanOnlyInstruction,
  routePlannerResponseWithReasoningRecovery,
} from "../lib/agenticPlanParser";
import { isModeNoticeText, modeNoticeText } from "../lib/modeTheme";
import { acquireChatExecutionSlot } from "../lib/chatExecutionGate";

import {
  compactRun,
  type CompactRunResult } from "../ipc/compact";
import { formatError, useInferenceStreamStore, type InferenceStreamRun } from "./inferenceStreamStore";
import { usePreferencesStore } from "./preferencesStore";
import { useSessionUiStore } from "./sessionUiStore";
import { useTaskBoardStore } from "./taskBoardStore";
import { ttsStreamBegin, ttsStreamFeed, ttsStreamEnd, ttsStop } from "../ipc/tts";
import { markTtsSpeaking, useTtsPlaybackStore } from "./ttsPlaybackStore";
import { getSpokenText } from "../lib/speechRewrite";
import { usePlanArtifactStore } from "./planArtifactStore";
import {
  createSpokenSentinelRouter,
  stripSpokenBlocks,
  type SpokenSentinelRouter,
} from "../lib/spokenSentinel";

// --- Streaming chat TTS -----------------------------------------------------
// While an assistant reply streams, content deltas are fed to the backend
// sentence chunker so audio starts after the first sentence instead of after
// the whole reply. All IPC goes through one serialized queue (order matters),
// and deltas are batched (~250 ms) so we don't invoke per token. The backend
// gates on the chat-TTS toggle: when begin reports inactive, feeding stops.
let ttsStreamActive = false;
let ttsPendingDelta = "";
let ttsFlushTimer: ReturnType<typeof setTimeout> | null = null;
let ttsIpcQueue: Promise<unknown> = Promise.resolve();

const ttsEnqueueIpc = (op: () => Promise<unknown>) => {
  ttsIpcQueue = ttsIpcQueue.then(op).catch(() => {
    ttsStreamActive = false;
  });
};

const ttsFlushPending = () => {
  if (ttsFlushTimer) {
    clearTimeout(ttsFlushTimer);
    ttsFlushTimer = null;
  }
  if (!ttsPendingDelta) return;
  const delta = ttsPendingDelta;
  ttsPendingDelta = "";
  ttsEnqueueIpc(() => ttsStreamFeed(delta));
};

const chatTtsStreamStart = () => {
  ttsPendingDelta = "";
  ttsStreamActive = true;
  markTtsSpeaking(true);
  ttsEnqueueIpc(async () => {
    const status = await ttsStreamBegin();
    if (!status.active) {
      ttsStreamActive = false;
      markTtsSpeaking(false);
    }
  });
};

const chatTtsStreamDelta = (delta: string) => {
  if (!ttsStreamActive || !delta) return;
  ttsPendingDelta += delta;
  if (!ttsFlushTimer) ttsFlushTimer = setTimeout(ttsFlushPending, 250);
};

const chatTtsStreamFinish = () => {
  if (!ttsStreamActive) return;
  ttsFlushPending();
  ttsStreamActive = false;
  // Do NOT clear the speaking flag here: at stream-end the queued audio is still
  // playing out. The backend `tts-playback-finished` event clears it when the
  // speaker actually falls silent (see ttsPlaybackStore).
  ttsEnqueueIpc(() => ttsStreamEnd());
};

const chatTtsStreamAbort = () => {
  if (ttsFlushTimer) {
    clearTimeout(ttsFlushTimer);
    ttsFlushTimer = null;
  }
  ttsPendingDelta = "";
  ttsStreamActive = false;
  markTtsSpeaking(false);
  ttsEnqueueIpc(() => ttsStop());
};
import { useStreamingMessageStore, finalAssistantContent, notifyStreamingMessage } from "./streamingMessageStore";
import { prepareAttachmentsForSend, prepareAttachmentRag } from "../lib/ragUtils";
import { createGenerationMetricsTracker } from "../lib/chatGenerationMetrics";
import { normalizeToolTimeline, pruneTimelineForRetention, type ToolTimeline } from "../lib/toolTimeline";
import { flushTimelineRun, submitOrdered } from "../lib/timelineSequencer";
import type { EditPolicy } from "../ipc/codeMode";
import { appendAgenticCompletionMessage } from "../lib/agenticCompletionModel";

export type ChatRole = "user" | "assistant";
export type ChatMessageStatus = "ready" | "streaming" | "stopped" | "error" | "notice";
export type InteractionMode = "caveman" | "agentic" | "code";
export type SmartPasteSource = "native" | "context-menu";
export type SmartPasteAttachmentMode = "context" | "summary";
export type SmartPasteRagFallbackReason = "under-threshold" | "no-embedding-model" | "code-paste" | "embedding-failed";

export function isReasoningOnlyEmptyStop(run: Pick<InferenceStreamRun, "content" | "reasoningContent" | "toolCallContent" | "done">): boolean {
  const finishReason = run.done?.finishReason?.toLowerCase();
  return (
    finishReason === "stop" &&
    run.content.trim().length === 0 &&
    run.reasoningContent.trim().length > 0 &&
    run.toolCallContent.trim().length === 0 &&
    (run.done?.contentLength ?? 0) === 0 &&
    (run.done?.toolCallLength ?? 0) === 0 &&
    (run.done?.reasoningLength ?? run.reasoningContent.length) > 0
  );
}

export const EMPTY_ASSISTANT_FALLBACK =
  "The model did not produce a visible final answer. Code Dweller stopped instead of saving an empty response.";

export function finalizeVisibleAssistantContent({
  visibleContent,
  reasoningContent,
  stopped,
  hasValidRoutedPlan,
  toolTimelineItems = 0,
}: {
  visibleContent: string;
  reasoningContent: string;
  stopped: boolean;
  hasValidRoutedPlan: boolean;
  toolTimelineItems?: number;
}): { content: string; fallbackGenerated: boolean } {
  if (stopped || hasValidRoutedPlan || visibleContent.trim().length > 0) {
    return { content: visibleContent, fallbackGenerated: false };
  }
  if (toolTimelineItems > 0) {
    return {
      content: "The tool loop ended with no final answer. Code Dweller stopped instead of saving an empty response.",
      fallbackGenerated: true,
    };
  }
  if (reasoningContent.trim().length > 0) {
    return { content: EMPTY_ASSISTANT_FALLBACK, fallbackGenerated: true };
  }
  return { content: EMPTY_ASSISTANT_FALLBACK, fallbackGenerated: true };
}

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

function secretDestinationForStatus(status: InferenceStatus): {
  destinationKind: SecretDestinationKind;
  provider?: string | null;
} {
  if (status.route === "subscription") {
    return { destinationKind: "subscription", provider: status.providerId ?? "chatgpt" };
  }
  if (status.route === "frontier") {
    return { destinationKind: "frontier", provider: status.providerId ?? null };
  }
  return { destinationKind: "local", provider: null };
}

async function confirmPlaintextSecretIfRequested(input: {
  content: string;
  sessionId?: string | null;
  requestId: string;
  status: InferenceStatus;
}): Promise<void> {
  const scan = await secretDetectText(input.content);
  if (!scan.hadSecrets) {
    return;
  }
  const sessionId = input.sessionId;
  if (!sessionId) {
    throw new Error("Cannot approve plaintext secret exposure without an active session.");
  }
  const destination = secretDestinationForStatus(input.status);
  const requirements = await secretRequestPlaintextGrant({
    sessionId,
    requestId: input.requestId,
    secretCount: scan.count,
    destinationKind: destination.destinationKind,
    provider: destination.provider,
  });
  const firstConfirmed = window.confirm(requirements.firstWarning);
  if (!firstConfirmed) {
    await secretConfirmPlaintextGrant({
      sessionId,
      requestId: input.requestId,
      step: 1,
      confirmed: false,
    });
    return;
  }
  const firstState = await secretConfirmPlaintextGrant({
    sessionId,
    requestId: input.requestId,
    step: 1,
    confirmed: true,
  });
  if (firstState.requiresSecondConfirmation) {
    const secondConfirmed = window.confirm(
      requirements.secondWarning ??
        `This raw secret will be sent to ${requirements.provider ?? "the provider"} over HTTPS and processed on that provider's infrastructure. It will leave your machine.`,
    );
    await secretConfirmPlaintextGrant({
      sessionId,
      requestId: input.requestId,
      step: 2,
      confirmed: secondConfirmed,
    });
  }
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
  /** "document" (default smart-paste), "painting" (Cave Paintings), or
   *  "image" (pasted screenshot / image file — a plain image attachment). */
  kind?: "document" | "painting" | "image";
  /** Image base64 (no data-url prefix) carried for vision-capable models. */
  imageBase64?: string;
  /** Metadata captured before send — feeds accounting and rendering. */
  imageMeta?: ImageAttachmentMeta;
  /** Whether the painting resolved to real app entities (code lines, diff
   *  hunks…). Without these, a text-only model gets nothing useful. */
  hasUsefulAnchors?: boolean;
  /** Human label shown on the composer chip for non-document attachments. */
  displayLabel?: string;
}

export interface ImageAttachmentMeta {
  width: number;
  height: number;
  mimeType: "image/png" | "image/jpeg" | "image/webp";
  byteLength: number;
  source: "painting" | "pastedScreenshot" | "fileImage";
}

/** OpenAI-style multimodal content part (Electron parity). */
export type ModelContentPart =
  | { type: "text"; text: string }
  | { type: "image_url"; image_url: { url: string } };

export interface ChatTimelineMessage {
  id: string;
  role: ChatRole;
  content: string;
  reasoningContent?: string;
  previousResponse?: string;
  status: ChatMessageStatus;
  /** Notice presentation: "chip" (centered pill, one-line status like mode
   *  switches) vs "panel" (left-aligned markdown block for command output). */
  noticeVariant?: "chip" | "panel";
  requestId?: string;
  noModel?: boolean;
  error?: string;
  attachments?: SmartPasteAttachment[];
  // Typed, versioned tool-call timeline assembled from backend execution events
  // (display/session artifact only — never enters model-facing history).
  toolTimeline?: ToolTimeline;
  answerStarted?: boolean;
  generationElapsedMs?: number;
  outputTokens?: number;
  tokensPerSecond?: number;
  createdAt: number;
}

export interface SmartPasteModalState {
  text: string;
  source: SmartPasteSource;
  sink: "composer";
  characterCount: number;
  openedAt: number;
}


export interface ChatSendResult {
  kind: "streamed" | "noModel" | "error" | "visionWarning";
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
  /** User pressed "Send Anyway" on the vision warning — skip re-asking. */
  acceptVisionWarning?: boolean;
  /**
   * AGENTIC-PLAN-ENTRY-001: /agentic-planning forces the planning pipeline
   * (hidden plan stream + backend intake) — no promotion gate, no classifier.
   * Only honored in agentic/code modes.
   */
  forceAgenticPlanning?: boolean;
}

export interface ChatHistoryStore {
  sessionId: string | null;
  sessionCreatedAt: string | null;
  sessionUpdatedAt: string | null;
  tokenCount: number;
  contextSize: number;
  compactBoundaryMessageCount: number;
  sessionListRefreshToken: number;
  interactionMode: InteractionMode;
  workspaceRoot: string | null;
  editPolicy: EditPolicy;
  /** /goal: session-scoped objective injected as a stable system-prompt block. */
  sessionGoal: string | null;
  /** PLAN-GATE-001: /plan armed — the next caveman send runs the plan-first workflow. */
  planFirstArmed: boolean;
  modeEventSequence: number;
  messages: ChatTimelineMessage[];
  activeRequestId: string | null;
  activeAssistantMessageId: string | null;
  // Id of the user message that should be anchored near the top of the timeline.
  // Set synchronously when a message is sent so the timeline can scroll it into
  // place imperatively (matching the Electron build), instead of inferring the
  // target from a reactive effect that races the streaming-follow tick.
  pendingAnchorUserMessageId: string | null;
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
  /** Pending "image attached but model can't see it" confirmation. */
  visionWarning: { content: string; options: ChatSendOptions } | null;
  lastCopiedMessageId: string | null;
  lastCopiedText: string;
  generationParams: GenerateParams;
  titleInferenceCalls: number;
  verificationSequence: number;
  titleEventSequence: number;
  statusCheckEventSequence: number;
  generationEventSequence: number;
  updateGenerationParams: (patch: Partial<GenerateParams>) => void;
  loadGenerationParamsFromDisk: () => Promise<void>;
  sendMessage: (content: string, options?: ChatSendOptions) => Promise<ChatSendResult>;
  setInteractionMode: (mode: InteractionMode, options?: { persist?: boolean; record?: boolean }) => Promise<InteractionMode>;
  setWorkspaceRootForSession: (root: string | null, options?: { persist?: boolean }) => Promise<void>;
  setEditPolicyForSession: (policy: EditPolicy, options?: { persist?: boolean }) => Promise<void>;
  createNewSession: (workspaceRoot?: string | null) => Promise<SessionData>;
  ensureSession: () => Promise<string>;
  saveCurrentSession: () => Promise<SessionData | null>;
  loadSessionById: (sessionId: string) => Promise<SessionData>;
  listSessions: () => Promise<SessionMetadata[]>;
  deleteSessionById: (sessionId: string) => Promise<DeleteSessionResult>;
  deleteAllSessions: () => Promise<DeleteAllSessionsResult>;
  insertAssistantNotice: (content: string, options?: { variant?: "chip" | "panel" }) => string;
  appendAgenticCompletion: (
    taskId: string,
    hostMessageId: string | null,
    content: string,
  ) => Promise<string | null>;
  setSessionGoal: (goal: string | null) => Promise<void>;
  /** /plan: force the plan-first workflow on the next caveman message. */
  armPlanFirst: () => void;
  /** /skill: send a model turn carrying the skill body as an attachment chip. */
  sendSkillMessage: (skill: { id: string; name: string; content: string }, args: string) => Promise<ChatSendResult>;
  stopActive: () => Promise<boolean>;
  /** STEER-001: inject a user message into the running turn without stopping
   *  it. Returns false when nothing is streaming. */
  steerActive: (text: string) => Promise<boolean>;
  clearMessages: () => void;
  setIncognito: (active: boolean) => boolean;
  toggleIncognito: () => boolean;
  copyMessage: (messageId: string) => Promise<boolean>;
  editUserMessage: (messageId: string, content: string, options?: ChatSendOptions) => Promise<ChatSendResult>;
  regenerateAssistantMessage: (messageId: string, options?: ChatSendOptions) => Promise<ChatSendResult>;
  receiveSmartPaste: (text: string, source: SmartPasteSource) => boolean;
  addSmartPasteAttachment: (text: string, filename?: string) => Promise<SmartPasteAttachment>;
  addPaintingAttachment: (input: {
    manifest: string;
    imageBase64: string | null;
    title: string;
    objectCount: number;
    imageMeta?: ImageAttachmentMeta;
    hasUsefulAnchors?: boolean;
  }) => Promise<SmartPasteAttachment>;
  addImageAttachment: (input: {
    imageBase64: string;
    meta: ImageAttachmentMeta;
    filename?: string;
  }) => SmartPasteAttachment;
  closeSmartPaste: () => void;
  acceptSmartPaste: () => string | null;
  attachSmartPasteAsContext: () => Promise<SmartPasteAttachment | null>;
  summarizeSmartPaste: () => Promise<SmartPasteAttachment | null>;
  dismissSmartPasteAttachment: (attachmentId: string) => boolean;
  clearSmartPasteAttachments: () => void;
  confirmVisionWarningSend: () => Promise<ChatSendResult | null>;
  cancelVisionWarning: () => void;
  clearPendingAnchor: () => void;
  runCompact: (trigger?: "manual" | "auto", directive?: string, forceValidationFailures?: number) => Promise<CompactRunResult>;
  appendCompactContinuation: (assistantMessageId: string, continuation: string) => string;
}

export const SMART_PASTE_THRESHOLD = 1500;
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
  temperature: 0.7,
  maxTokens: 0,
  topP: 0.95,
  topK: 40,
  minP: 0.05,
  repeatPenalty: 1.1,
  presencePenalty: 0,
  stop: [] };



const NO_MODEL_MESSAGE = "No model is loaded. Load a model in the Model Control Center, then send again.";

const AGENTIC_MODE_CLASSIFIER_SYSTEM = [
  "This request was flagged for possibly needing a plan.",
  "",
  "You are classifying that single user request.",
  "",
  'Choose "plan" if the task requires multiple steps, phases, or worker execution - building something, generating a complex artifact, running a multi-stage process.',
  "",
  'Choose "direct" if the task can be completed in a single response - reading a file, writing a quick artifact, answering a question, running a one-shot command. Not everything is a multi-step agentic task. Routing simple work through the planner adds unnecessary overhead.',
].join("\n");

const AGENTIC_MODE_CLASSIFIER_TOOL_SYSTEM = [
  AGENTIC_MODE_CLASSIFIER_SYSTEM,
  "",
  'Respond only by calling select_mode(mode: "plan") or select_mode(mode: "direct").',
  "",
  "Do not write prose. Do not attempt the request.",
].join("\n");

const AGENTIC_MODE_CLASSIFIER_GRAMMAR = String.raw`root ::= [^\x00]* "FINAL: " ("plan" | "direct")`;

const AGENTIC_MODE_CLASSIFIER_GBNF_SYSTEM = [
  AGENTIC_MODE_CLASSIFIER_SYSTEM,
  "",
  "Reason briefly about whether this needs a multi-step plan. Do not attempt the request.",
  "",
  'End your response with exactly "FINAL: plan" or "FINAL: direct" on the last line.',
].join("\n");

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
  filename?: string,
): SmartPasteAttachment {
  return {
    id: createChatMessageId("smart-paste"),
    filename: filename || generateSmartPasteFilename(text),
    text,
    characterCount: text.length,
    mode,
    summary,
    createdAt: Date.now() };
}

// Directive appended (only while read-aloud is on) so the model emits a
// TTS-friendly rendering of its answer *before* the written answer, wrapped in
// markers the frontend streams to the voice engine and strips from the visible
// transcript. Stable across turns while the toggle stays on (mode flag, not
// per-turn content), mirroring the incognito block.
const SPOKEN_FIRST_SYSTEM_MESSAGE = [
  "# Spoken Answer (read-aloud is on)",
  "Begin every final answer with a spoken version wrapped exactly in ⟦SPOKEN⟧ and ⟦/SPOKEN⟧, then your normal written answer.",
  "- The ⟦SPOKEN⟧ block comes FIRST, before any other text of your final answer.",
  "- Inside it write natural, conversational prose meant to be heard: no markdown, no code, no lists, no tables, no URLs, no symbols. Describe code or data in a sentence instead of reproducing it. Keep it concise.",
  "- After ⟦/SPOKEN⟧ write your full normal answer as usual (markdown is fine). Do not use the markers anywhere else.",
  "- The markers and the spoken text are removed from what the reader sees; they only drive the voice. Do not mention them.",
].join("\n");

function buildSystemPrompt(
  cavemanPrompt: string,
  incognito: boolean,
  sessionGoal: string | null = null,
  autoReadAloud = false,
): string {
  // The goal is a single stable block: set once via /goal, identical on every
  // turn until changed. Never per-turn content (that pattern sank the first
  // skills attempt by mutating the system prompt continuously).
  const goalBlock = sessionGoal?.trim()
    ? `# Session Goal\n${sessionGoal.trim()}\nKeep every response aligned with this goal until the user changes or clears it.`
    : "";
  return [
    cavemanPrompt.trim(),
    incognito ? INCOGNITO_SYSTEM_MESSAGE : "",
    autoReadAloud ? SPOKEN_FIRST_SYSTEM_MESSAGE : "",
    goalBlock,
  ]
    .filter(Boolean)
    .join("\n\n");
}

export function toModelHistory(messages: ChatTimelineMessage[], visionCapable = false): ChatMessage[] {
  return messages
    .filter((message) => {
      if (message.noModel || message.status === "error" || message.status === "notice") return false;
      // An empty assistant turn WITH tool activity must not vanish from model
      // history — dropping it erases the entire execution branch and the next
      // status answer gets reconstructed from the wrong turn. Substitute a
      // digest below instead.
      if (
        message.role === "assistant" &&
        !message.content.trim() &&
        (message.toolTimeline?.items.length ?? 0) === 0
      ) {
        return false;
      }
      return true;
    })
    .map((message) => ({
      role: message.role,
      content:
        message.role === "assistant" && !message.content.trim()
          ? toolTimelineDigest(message)
          : modelContentForMessage(message, visionCapable) }));
}

function modelContentForMessage(
  message: ChatTimelineMessage,
  visionCapable = false,
): string | ModelContentPart[] {
  const attachments = message.attachments ?? [];
  if (message.role !== "user" || attachments.length === 0) return message.content;
  const text = buildSmartPasteModelContent(message.content, attachments, visionCapable);
  // Only emit multimodal array content when the active model can actually
  // consume images; otherwise the manifest text carries the meaning and the
  // payload stays a plain string (text-only models reject image parts).
  const images = visionCapable
    ? attachments.filter((attachment): attachment is SmartPasteAttachment & { imageBase64: string } =>
        Boolean(attachment.imageBase64),
      )
    : [];
  if (images.length === 0) return text;
  return [
    { type: "text", text },
    ...images.map(
      (attachment): ModelContentPart => ({
        type: "image_url",
        image_url: { url: `data:${attachment.imageMeta?.mimeType ?? "image/png"};base64,${attachment.imageBase64}` },
      }),
    ),
  ];
}

export const PAINTING_NEEDS_VISION_MESSAGE =
  "The current model's vision capability is absent or can't be determined, so it will only receive a text description of this image. Text descriptions may not be enough to properly convey what the image shows — consider a vision-capable model or a frontier route for sending images.";

/**
 * A painting send is blocked only when the active route is text-only AND the
 * painting carries an image but resolved to no real app entities — the model
 * would receive neither pixels nor useful references. Paintings with anchors
 * still travel as pure text context.
 */
export function paintingBlockedForTextOnlyRoute(
  attachments: SmartPasteAttachment[],
  supportsVision: boolean,
): boolean {
  if (supportsVision) return false;
  return attachments.some(
    (attachment) =>
      attachment.kind === "painting" && Boolean(attachment.imageBase64) && attachment.hasUsefulAnchors === false,
  );
}

export function buildSmartPasteModelContent(
  content: string,
  attachments: SmartPasteAttachment[],
  visionCapable = false,
): string {
  const context = attachments
    .map((attachment, index) => attachmentModelContext(attachment, index, visionCapable))
    .join("\n\n---\n\n");
  return [content.trim(), "Attached context:", context].filter(Boolean).join("\n\n");
}

export function attachmentModelContext(
  attachment: SmartPasteAttachment,
  index: number,
  visionCapable = false,
): string {
  if (attachment.kind === "painting") {
    const caveat =
      attachment.imageBase64 && visionCapable
        ? "The annotated screenshot is attached as an image alongside this manifest."
        : "Note: the raster image is not included in your context; rely on the labels, notes, and references below.";
    return [attachment.text.trim(), caveat].filter(Boolean).join("\n\n");
  }
  if (attachment.kind === "image") {
    const meta = attachment.imageMeta;
    const description = `Image attachment: ${attachment.filename}${meta ? ` (${meta.width}×${meta.height} ${meta.mimeType})` : ""}`;
    return visionCapable
      ? `${description} — attached as an image.`
      : `${description} — this model cannot see images, so the picture is not included.`;
  }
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

/** Append context to the LAST user payload message (a new system-like turn
 *  between user turns breaks strict chat templates — Electron parity).
 *  Multimodal array content gets the context appended to its first text part
 *  (or a new text part); image parts pass through untouched — never
 *  stringified into "[object Object]". */
export function appendToLastUserPayloadMessage(payload: ChatMessage[], context: string): ChatMessage[] {
  let lastUserIndex = -1;
  for (let index = payload.length - 1; index >= 0; index -= 1) {
    if (payload[index].role === "user") {
      lastUserIndex = index;
      break;
    }
  }
  if (lastUserIndex < 0) return payload;
  return payload.map((message, index) => {
    if (index !== lastUserIndex) return message;
    if (Array.isArray(message.content)) {
      const parts = message.content as ModelContentPart[];
      const firstTextIndex = parts.findIndex((part) => part.type === "text");
      const nextParts =
        firstTextIndex >= 0
          ? parts.map((part, partIndex) =>
              partIndex === firstTextIndex && part.type === "text"
                ? { ...part, text: `${part.text}\n\n${context}` }
                : part,
            )
          : [...parts, { type: "text", text: context } satisfies ModelContentPart];
      return { ...message, content: nextParts };
    }
    return { ...message, content: `${String(message.content ?? "")}\n\n${context}` };
  });
}

export function buildPayloadMessages(
  systemPrompt: string,
  messages: ChatTimelineMessage[],
  visionCapable = false,
): ChatMessage[] {
  const payload = toModelHistory(messages, visionCapable);
  const trimmedPrompt = systemPrompt.trim();
  return trimmedPrompt ? [{ role: "system", content: trimmedPrompt }, ...payload] : payload;
}

function messageText(message: ChatTimelineMessage | undefined): string {
  // Visible response text only. Reasoning lives in its own collapsible block and
  // must not leak into copy/TTS/regenerate/compact as normal content (matches
  // Electron, where copy/previous-response use message.content only).
  if (!message) return "";
  return message.content || "";
}

function updateAssistantMessage(
  messages: ChatTimelineMessage[],
  assistantMessageId: string,
  updater: (message: ChatTimelineMessage) => ChatTimelineMessage,
): ChatTimelineMessage[] {
  return messages.map((message) => (message.id === assistantMessageId ? updater(message) : message));
}

function extractSelectedPlanningMode(raw: string): "plan" | "direct" {
  const candidates = [raw.trim()];
  const objectMatches = raw.match(/\{[^{}]*"mode"[^{}]*\}/g) ?? [];
  candidates.push(...objectMatches);
  for (const candidate of candidates) {
    try {
      const parsed = JSON.parse(candidate);
      if (Array.isArray(parsed)) {
        for (const item of parsed) {
          const mode = item?.arguments?.mode ?? item?.mode;
          if (mode === "plan" || mode === "direct") return mode;
        }
      }
      const mode = parsed?.arguments?.mode ?? parsed?.mode;
      if (mode === "plan" || mode === "direct") return mode;
    } catch {
      // Try the next bounded JSON candidate.
    }
  }
  return raw.toLowerCase().includes('"mode":"plan"') || raw.toLowerCase().includes('"mode": "plan"')
    ? "plan"
    : "direct";
}

export function extractAnchoredPlanningMode(run: Pick<InferenceStreamRun, "content" | "reasoningContent">): "plan" | "direct" | null {
  const anchor = /FINAL:\s*(plan|direct)\s*$/i;
  for (const bucket of [run.content, run.reasoningContent]) {
    const match = bucket.match(anchor);
    const mode = match?.[1]?.toLowerCase();
    if (mode === "plan" || mode === "direct") return mode;
  }
  return null;
}

async function classifyAgenticPlanningMode(userContent: string): Promise<"plan" | "direct"> {
  const requestId = createInferenceRequestId("agentic-mode");
  const status = await inferenceGetStatus();
  if (status.route === "local") {
    const run = await useInferenceStreamStore.getState().startStream(
      [
        { role: "system", content: AGENTIC_MODE_CLASSIFIER_GBNF_SYSTEM },
        { role: "user", content: userContent },
      ],
      {
        temperature: 0,
        maxTokens: 2048,
        enableTools: false,
        grammar: AGENTIC_MODE_CLASSIFIER_GRAMMAR,
      },
      requestId,
    );
    const mode = extractAnchoredPlanningMode(run);
    if (mode) return mode;
    console.warn("[chatHistory] agentic mode classifier exhausted without FINAL anchor", {
      finishReason: run.done?.finishReason ?? null,
      contentLength: run.content.length,
      reasoningLength: run.reasoningContent.length,
    });
    return "direct";
  }
  const run = await useInferenceStreamStore.getState().startStream(
    [
      { role: "system", content: AGENTIC_MODE_CLASSIFIER_TOOL_SYSTEM },
      { role: "user", content: userContent },
    ],
    {
      temperature: 0,
      maxTokens: 2048,
      suppressThinking: true,
      enableTools: true,
      allowedTools: ["select_mode"],
      toolChoice: {
        type: "function",
        function: { name: "select_mode" },
      },
      returnOnToolCall: true,
    },
    requestId,
  );
  return extractSelectedPlanningMode(run.content || run.toolCallContent);
}

async function maybeRunAutoCompactAt75(runAutoCompact: () => Promise<CompactRunResult>, fallbackContextSize: number) {
  const autoCompactAt75 = usePreferencesStore.getState().preferences?.autoCompactAt75 ?? false;
  if (!autoCompactAt75) return;
  const status = await inferenceGetStatus().catch(() => null);
  const contextMax = status?.contextMax ?? Math.max(fallbackContextSize, 1);
  const contextUsed = status?.contextUsed ?? fallbackContextSize;
  if (contextMax > 0 && contextUsed / contextMax >= 0.75) {
    await runAutoCompact();
  }
}

/** Deterministic stand-in for an assistant turn that executed tools but never
 *  committed visible text (crash/reload mid-stream, provider returned nothing).
 *  Persisting "" here is how a later turn loses the entire execution branch —
 *  the audited session's "no work happened" answer came from exactly that. */
export function toolTimelineDigest(message: ChatTimelineMessage): string {
  const items = message.toolTimeline?.items ?? [];
  const toolCalls = items.filter((item) => item.kind === "toolGroup").length;
  const files = new Set<string>();
  for (const item of items) {
    if (item.kind === "diffCard" && "path" in item && typeof item.path === "string") {
      files.add(item.path);
    }
  }
  const fileList = [...files].slice(0, 8);
  const fileNote = fileList.length > 0
    ? ` Files changed: ${fileList.join(", ")}${files.size > fileList.length ? ` (+${files.size - fileList.length} more)` : ""}.`
    : "";
  return `[This turn executed ${toolCalls || items.length} tool operation${(toolCalls || items.length) === 1 ? "" : "s"} but its final answer was never committed (interrupted or empty).${fileNote} Consult the tool timeline or task_board_status before assuming no work happened.]`;
}

export function serializeSessionMessages(messages: ChatTimelineMessage[]): ChatTimelineMessage[] {
  return messages
    .filter((message) => !message.noModel && message.status !== "notice")
    .map((message) => ({
      id: message.id,
      role: message.role,
      content:
        message.role === "assistant" &&
        !message.content.trim() &&
        (message.toolTimeline?.items.length ?? 0) > 0
          ? toolTimelineDigest(message)
          : message.content,
      reasoningContent: message.reasoningContent,
      previousResponse: message.previousResponse,
      status: message.status === "streaming" ? "ready" : message.status,
      error: message.status === "error" ? message.error : undefined,
      attachments: message.attachments,
      // Persisted so the tool timeline survives reload (Step 3 typed schema).
      toolTimeline: message.toolTimeline,
      answerStarted: message.status === "streaming" ? false : message.answerStarted,
      generationElapsedMs: message.generationElapsedMs,
      outputTokens: message.outputTokens,
      tokensPerSecond: message.tokensPerSecond,
      createdAt: message.createdAt }));
}

function serializeCompactMessages(messages: ChatTimelineMessage[]) {
  return serializeSessionMessages(messages).map((message) => ({
    id: message.id,
    role: message.role,
    content: messageText(message),
    timestamp: new Date(message.createdAt).toISOString() }));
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

export function restoreSessionMessage(message: ChatTimelineMessage): ChatTimelineMessage {
  return {
    id: message.id || createChatMessageId(message.role === "assistant" ? "assistant" : "user"),
    role: message.role === "assistant" ? "assistant" : "user",
    content: message.content ?? "",
    reasoningContent: message.reasoningContent,
    previousResponse: message.previousResponse,
    status: message.status === "streaming" ? "ready" : message.status || "ready",
    noticeVariant: message.noticeVariant === "panel" ? "panel" : undefined,
    error: message.error,
    attachments: Array.isArray(message.attachments) ? message.attachments : undefined,
    // Rust validates on load; the frontend also normalizes legacy in-memory
    // status strings so old sessions never crash renderer maps. Pre-retention
    // sessions may carry full payloads on thousands of items — bound them on
    // restore the same way live ingestion does (details stay recoverable from
    // the backend execution log).
    toolTimeline: (() => {
      const normalized = normalizeToolTimeline(message.toolTimeline);
      return normalized ? pruneTimelineForRetention(normalized) : undefined;
    })(),
    answerStarted: message.answerStarted === true,
    generationElapsedMs: message.generationElapsedMs,
    outputTokens: message.outputTokens,
    tokensPerSecond: message.tokensPerSecond,
    createdAt: typeof message.createdAt === "number" ? message.createdAt : Date.now() };
}

export function isModeSwitchNotice(message: Pick<ChatTimelineMessage, "content" | "status">): boolean {
  return message.status === "notice" && isModeNoticeText(message.content);
}

function displaySessionTitle(title: string): string {
  return title === "New session" ? "" : title;
}

function normalizeInteractionMode(mode: string | null | undefined): InteractionMode {
  return mode === "agentic" || mode === "code" ? mode : "caveman";
}

function normalizeEditPolicy(policy: string | null | undefined): EditPolicy {
  return policy === "staging" ? "staging" : "ledger";
}

function sessionTitleForSave(state: Pick<ChatHistoryStore, "sessionTitle" | "messages">): string {
  if (state.sessionTitle.trim()) return state.sessionTitle.trim();
  const firstUser = state.messages.find((message) => message.role === "user" && message.content.trim());
  return firstUser ? deriveSessionTitle(firstUser.content) : "New session";
}



function nextEventSequence(state: ChatHistoryStore): number {
  return state.verificationSequence + 1;
}

/** TITLE-GEN-001: upgrade the derived first-message title to a model-generated
 * one. Fired once, after the session's first exchange completes, as a
 * fire-and-forget background generation the backend keeps out of the chat's
 * context accounting. Any failure (model unloaded, unusable output, session
 * switched away mid-flight) silently keeps the derived title. */
async function upgradeSessionTitleInBackground(
  store: StoreApi<ChatHistoryStore>,
  sessionId: string,
  userText: string,
  assistantText: string,
): Promise<void> {
  const state = store.getState();
  if (state.incognito || state.titleInferenceCalls > 0) return;
  if (!userText.trim() || !assistantText.trim()) return;
  store.setState((current) => ({ titleInferenceCalls: current.titleInferenceCalls + 1 }));
  let title: string;
  try {
    ({ title } = await inferSessionTitleCommand(userText, assistantText));
  } catch (error) {
    console.warn("[chatHistory] session title inference failed; keeping derived title:", error);
    return;
  }
  const current = store.getState();
  // The user may have switched or deleted the session while the model ran.
  if (current.sessionId !== sessionId || !title.trim()) return;
  store.setState((state) => {
    const sequence = nextEventSequence(state);
    return {
      sessionTitle: title,
      titleEventSequence: sequence,
      verificationSequence: sequence };
  });
  // Persist now unless a newer turn is streaming — its own end-of-turn save
  // will carry the title (and saving mid-stream would serialize a partial
  // assistant bubble).
  if (!store.getState().isStreaming) {
    await store.getState().saveCurrentSession().catch((error) => {
      console.warn("[chatHistory] session title save failed:", error);
      return undefined;
    });
  }
}

export type ChatHistoryStoreHook = UseBoundStore<StoreApi<ChatHistoryStore>>;

/** Create an isolated chat-session runtime. The desktop uses the singleton
 * below; messaging bridges use separate instances so background conversations
 * never replace the session visible in the desktop UI. */
export function createChatHistoryStore(): ChatHistoryStoreHook {
  let store!: ChatHistoryStoreHook;
  store = create<ChatHistoryStore>((set, get) => ({
  sessionId: null,
  sessionCreatedAt: null,
  sessionUpdatedAt: null,
  tokenCount: 0,
  contextSize: 0,
  compactBoundaryMessageCount: 0,
  sessionListRefreshToken: 0,
  interactionMode: "caveman",
  workspaceRoot: null,
  editPolicy: "ledger",
  sessionGoal: null,
  planFirstArmed: false,
  modeEventSequence: 0,
  messages: [],
  activeRequestId: null,
  activeAssistantMessageId: null,
  pendingAnchorUserMessageId: null,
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
  visionWarning: null,
  lastCopiedMessageId: null,
  lastCopiedText: "",
  generationParams: DEFAULT_CHAT_PARAMS,
  titleInferenceCalls: 0,
  verificationSequence: 0,
  titleEventSequence: 0,
  statusCheckEventSequence: 0,
  generationEventSequence: 0,
  updateGenerationParams: (patch) => {
    const next = { ...get().generationParams, ...patch };
    set({ generationParams: next });
    const cfg = defaultGenerationConfig();
    void saveGenerationConfig({
      temperature: next.temperature ?? cfg.temperature,
      maxTokens: next.maxTokens ?? cfg.maxTokens,
      topK: next.topK ?? cfg.topK,
      topP: next.topP ?? cfg.topP,
      minP: next.minP ?? cfg.minP,
      repeatPenalty: next.repeatPenalty ?? cfg.repeatPenalty,
      presencePenalty: next.presencePenalty ?? cfg.presencePenalty,
      stop: next.stop ?? cfg.stop,
    }).catch(() => undefined);
  },

  loadGenerationParamsFromDisk: async () => {
    try {
      const saved = await loadGenerationConfig();
      set({
        generationParams: {
          temperature: saved.temperature,
          maxTokens: saved.maxTokens,
          topK: saved.topK,
          topP: saved.topP,
          minP: saved.minP,
          repeatPenalty: saved.repeatPenalty,
          presencePenalty: saved.presencePenalty,
          stop: saved.stop,
        },
      });
    } catch {
      // Leave defaults in place if config hasn't been written yet.
    }
  },

  createNewSession: async (workspaceRoot = null) => {
    const previous = get();
    if (previous.sessionId && previous.messages.length === 0) {
      await discardEmptySessionCommand(previous.sessionId).catch(() => false);
    }
    const session = await createSessionCommand();
    if (workspaceRoot) {
      await updateSessionOrganization({
        sessionId: session.sessionId,
        workspaceRoot,
        setWorkspaceRoot: true,
      });
    }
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
      workspaceRoot,
      editPolicy: normalizeEditPolicy(session.editPolicy),
      sessionGoal: null,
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
      titleInferenceCalls: 0,
      incognito: false,
      memoryBlocked: false,
      smartPasteModal: null,
      smartPasteAttachments: [],
      smartPasteError: null,
      sessionListRefreshToken: state.sessionListRefreshToken + 1 }));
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
      workspaceRoot: state.workspaceRoot ?? session.workspaceRoot ?? null,
      editPolicy: state.editPolicy ?? normalizeEditPolicy(session.editPolicy),
      sessionListRefreshToken: state.sessionListRefreshToken + 1 }));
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
      editPolicy: freshState.editPolicy,
      sessionGoal: freshState.sessionGoal });
    set((current) => ({
      sessionId: saved.sessionId,
      sessionCreatedAt: saved.createdAt,
      sessionUpdatedAt: saved.updatedAt,
      tokenCount: saved.tokenCount,
      contextSize: saved.contextSize,
      compactBoundaryMessageCount: saved.compactBoundaryMessageCount,
      sessionTitle: displaySessionTitle(saved.title),
      workspaceRoot: saved.workspaceRoot ?? null,
      editPolicy: normalizeEditPolicy(saved.editPolicy),
      sessionListRefreshToken: current.sessionListRefreshToken + 1 }));
    return saved;
  },

  loadSessionById: async (sessionId) => {
    const previous = get();
    if (previous.sessionId && previous.sessionId !== sessionId && previous.messages.length === 0) {
      await discardEmptySessionCommand(previous.sessionId).catch(() => false);
    }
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
      editPolicy: normalizeEditPolicy(session.editPolicy),
      sessionGoal: session.sessionGoal ?? null,
      messages: session.messages.map(restoreSessionMessage).filter((message) => !isModeSwitchNotice(message)),
      activeRequestId: null,
      activeAssistantMessageId: null,
      isStreaming: false,
      lastPayloadMessages: [],
      lastCavemanPrompt: null,
      lastError: null,
      lastAgenticTaskId: null,
      sessionTitle: displaySessionTitle(session.title),
      titleInferenceCalls: 0,
      incognito: false,
      memoryBlocked: false,
      smartPasteModal: null,
      smartPasteAttachments: [],
      smartPasteError: null,
      sessionListRefreshToken: state.sessionListRefreshToken + 1 }));
    await inferenceRebaseTokenCounter(session.tokenCount, session.contextSize);
    return session;
  },

  setInteractionMode: async (mode, options = {}) => {
    const nextMode = normalizeInteractionMode(mode);
    let sequence = 0;
    const shouldRecord = options.record !== false;
    set((state) => {
      sequence = nextEventSequence(state);
      const messages = state.messages.filter((message) => !isModeSwitchNotice(message));
      const notice: ChatTimelineMessage = {
        id: createChatMessageId("assistant"),
        role: "assistant",
        content: modeNoticeText(nextMode),
        status: "notice",
        createdAt: Date.now() };
      return {
        interactionMode: nextMode,
        modeEventSequence: sequence,
        verificationSequence: sequence,
        messages: shouldRecord ? [...messages, notice] : messages };
    });
    if (options.persist !== false) {
      await get().saveCurrentSession().catch((error) => {
        // Session save is data-loss-bearing: surface (backend emits SESSION_WRITE_FAILED) rather than swallow.
        console.error("[chatHistory] session save failed:", error);
        return undefined;
      });
    }
    return nextMode;
  },

  setWorkspaceRootForSession: async (root, options = {}) => {
    const workspaceRoot = root?.trim() || null;
    set({ workspaceRoot });
    if (options.persist !== false) {
      await get().saveCurrentSession().catch((error) => {
        // Session save is data-loss-bearing: surface (backend emits SESSION_WRITE_FAILED) rather than swallow.
        console.error("[chatHistory] session save failed:", error);
        return undefined;
      });
    }
  },

  setEditPolicyForSession: async (editPolicy, options = {}) => {
    set({ editPolicy });
    if (options.persist !== false) {
      await get().saveCurrentSession().catch((error) => {
        // Session save is data-loss-bearing: surface (backend emits SESSION_WRITE_FAILED) rather than swallow.
        console.error("[chatHistory] session save failed:", error);
        return undefined;
      });
    }
  },

  armPlanFirst: () => set({ planFirstArmed: true }),
  setSessionGoal: async (goal) => {
    const normalized = goal?.trim() || null;
    set({ sessionGoal: normalized });
    // The goal is persisted with the session so it survives reload and rides
    // every subsequent turn's system prompt (buildSystemPrompt reads it). Save
    // is data-loss-bearing: surface failures rather than swallow.
    await get().saveCurrentSession().catch((error) => {
      console.error("[chatHistory] session save failed:", error);
      return undefined;
    });
  },

  sendSkillMessage: async (skill, args) => {
    // AGENTIC-PLAN-ENTRY-001: the agentic planning skill is not a context
    // attachment — its invocation IS a planning request. Route it through the
    // same hidden plan stream + agenticPlanIntake the automatic promoter uses,
    // so the plan lands on the Task Board instead of rendering planner JSON as
    // the answer. The slash layer guards empty requests and caveman mode.
    if (skill.id === AGENTIC_PLANNING_SKILL_ID && args.trim() && get().interactionMode !== "caveman") {
      return get().sendMessage(args.trim(), { forceAgenticPlanning: true });
    }
    // A skill invocation renders as a compact chip in the transcript, not a
    // 4KB markdown dump: the body rides as a context attachment (full text, no
    // RAG — leaving rag undefined means prepareAttachmentsForSend passes it
    // through and attachmentModelContext emits the whole body). The visible
    // bubble is just the user's freeform args (or a short default). Cost is
    // paid exactly once, on this turn — no system-prompt mutation, no pin
    // state (the lesson from the previous slash/skills attempt).
    const attachment: SmartPasteAttachment = {
      id: createChatMessageId("skill-attachment"),
      filename: `skill:${skill.id}`,
      text: skill.content,
      characterCount: skill.content.length,
      mode: "context",
      createdAt: Date.now(),
      kind: "document",
      displayLabel: `▶ skill: ${skill.name}`,
    };
    const trimmedArgs = args.trim();
    const visible = trimmedArgs || `Apply the "${skill.name}" skill.`;
    return get().sendMessage(visible, { attachments: [attachment] });
  },

  listSessions: () => listSessionsCommand(),

  deleteSessionById: async (sessionId) => {
    const result = await deleteSessionCommand(sessionId);
    void useSessionUiStore.getState().triggerHint("session_deleted", "surface:session-delete");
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
        editPolicy: "ledger",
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
        titleInferenceCalls: 0,
        smartPasteModal: null,
        smartPasteAttachments: [],
        smartPasteError: null,
        sessionListRefreshToken: state.sessionListRefreshToken + 1 }));
    } else {
      set((state) => ({ sessionListRefreshToken: state.sessionListRefreshToken + 1 }));
    }
    return result;
  },

  deleteAllSessions: async () => {
    const result = await deleteAllSessionsCommand();
    void useSessionUiStore.getState().triggerHint("session_deleted", "surface:session-delete-all");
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
      editPolicy: "ledger",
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
      titleInferenceCalls: 0,
      smartPasteModal: null,
      smartPasteAttachments: [],
      smartPasteError: null,
      sessionListRefreshToken: state.sessionListRefreshToken + 1 }));
    return result;
  },


  insertAssistantNotice: (content, options) => {
    const messageId = createChatMessageId("assistant");
    const message: ChatTimelineMessage = {
      id: messageId,
      role: "assistant",
      content,
      status: "notice",
      noticeVariant: options?.variant,
      createdAt: Date.now() };
    set((state) => ({
      messages: [...state.messages, message] }));
    return messageId;
  },

  appendAgenticCompletion: async (taskId, hostMessageId, content) => {
    const normalizedTaskId = taskId.trim();
    let messageId: string | null = null;
    set((state) => {
      const appended = appendAgenticCompletionMessage(state.messages, {
        taskId: normalizedTaskId,
        hostMessageId,
        content,
        createId: () => createChatMessageId("assistant"),
      });
      messageId = appended.messageId;
      if (!messageId) return state;
      return {
        messages: appended.messages,
        lastAgenticTaskId: normalizedTaskId,
      };
    });
    if (messageId) {
      await get().saveCurrentSession().catch((error) => {
        console.error("[chatHistory] agentic completion save failed:", error);
        return undefined;
      });
    }
    return messageId;
  },

  runCompact: async (trigger: "manual" | "auto" = "manual", directive = "", forceValidationFailures?: number) => {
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
      forceValidationFailures: forceValidationFailures ?? null });
    await inferenceRebaseTokenCounter(result.cumulativeInferredTokensAfter, result.estimatedContextAfter).catch(
      () => undefined,
    );
    const noticeId = createChatMessageId("assistant");
    const notice: ChatTimelineMessage = {
      id: noticeId,
      role: "assistant",
      content: result.systemNotice,
      status: "notice",
      createdAt: Date.now() };
    set((current) => ({
      messages: [...current.messages, notice],
      tokenCount: result.cumulativeInferredTokensAfter,
      compactBoundaryMessageCount: result.compactBoundaryMessageCount,
      contextSize: result.estimatedContextAfter,
      lastError: null }));
    await get().saveCurrentSession().catch((error) => {
        // Session save is data-loss-bearing: surface (backend emits SESSION_WRITE_FAILED) rather than swallow.
        console.error("[chatHistory] session save failed:", error);
        return undefined;
      });
    return result;
  },



  appendCompactContinuation: (assistantMessageId, continuation) => {
    let finalContent = "";
    set((state) => ({
      messages: updateAssistantMessage(state.messages, assistantMessageId, (message) => {
        const suffix = trimDuplicateContinuationPrefix(message.content, continuation);
        finalContent = `${message.content}${suffix}`;
        return {
          ...message,
          content: finalContent,
          status: "ready" };
      }) }));
    return finalContent;
  },

  sendMessage: async (content, options = {}) => {
    const releaseExecutionSlot = await acquireChatExecutionSlot();
    try {
    const trimmed = content.trim();
    const pendingAttachments = options.attachments ?? get().smartPasteAttachments;
    const userContent = trimmed || (pendingAttachments.length > 0 ? "Attached context." : "");
    if (!userContent) {
      throw new Error("Cannot send an empty chat message.");
    }
    if (get().isStreaming) {
      throw new Error("A chat response is already streaming.");
    }

    // NEW-SESSION-LIVE-001: establish the desktop session before the inference
    // run starts. Previously a send from the welcome screen stayed sessionless
    // until the end-of-turn save, so live tool/permission events had no session
    // identity and the UI could remain on the empty state until the final
    // answer. Incognito deliberately remains ephemeral and creates no saved
    // session solely because a message was sent.
    if (!get().incognito) await get().ensureSession();

    const baseMessages = options.baseMessages ?? get().messages;
    const firstUserInBase = baseMessages.some((message) => message.role === "user");
    if (!get().sessionTitle && !firstUserInBase) {
      set((state) => {
        const sequence = nextEventSequence(state);
        return {
          sessionTitle: deriveSessionTitle(trimmed || pendingAttachments[0]?.filename || userContent),
          titleEventSequence: sequence,
          verificationSequence: sequence };
      });
    }

    set((state) => {
      const sequence = nextEventSequence(state);
      return {
        statusCheckEventSequence: sequence,
        verificationSequence: sequence };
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
      createdAt: Date.now() };
    const mode = get().interactionMode;
    if (mode === "agentic" || mode === "code") {
      await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
    }
    // Forced-choice promotion: the deterministic gate only decides whether to
    // run a hidden classifier. The classifier then chooses plan vs direct with a
    // single forced function call, so the real chat turn never carries both the
    // plan format and the full live tool registry at once.
    const planFirstArmedNow = get().planFirstArmed;
    // Sub-agent execution availability: role "both" OR complete separate route
    // (non-empty subagentModelId + subagentRoute). subagentModelId alone is not enough.
    const subagentExecutionAvailable = isSubagentExecutionAvailableFromInferenceStatus(status);
    // AGENTIC-PLAN-ENTRY-001: /agentic-planning invocations force the planning
    // pipeline directly — no promotion gate, no classifier, no plan-first gate.
    // Without sub-agent availability, append the exact notice, persist, and stop.
    const forcePlanning =
      options.forceAgenticPlanning === true && (mode === "agentic" || mode === "code");
    const promotePlanning =
      (mode === "agentic" || mode === "code") &&
      status.loaded &&
      !forcePlanning &&
      !planFirstArmedNow &&
      subagentExecutionAvailable &&
      shouldUseAgenticPlanning({ mode, message: userContent, tasks: useTaskBoardStore.getState().tasks });
    const classifyCavemanPlanDirect =
      mode === "caveman" &&
      status.loaded &&
      !planFirstArmedNow &&
      shouldRunPlanDirectClassifier({ mode, message: userContent });
    // PLAN-GATE-001: /plan arms the backend plan-first workflow for the next
    // send in every interaction mode; automatic work signals must classify
    // first. The armed flag is consumed only when a model is loaded, so /plan
    // survives a no-model turn instead of being silently discarded.
    // When automatic promotion is unavailable, continue through plan-first CAVEMAN
    // behavior (planFirstArmed still honored; classifier/agentic planning skipped).
    let planFirstRequested = status.loaded && !forcePlanning && planFirstArmedNow;
    if (planFirstArmedNow && status.loaded) set({ planFirstArmed: false });

    if (forcePlanning && !subagentExecutionAvailable) {
      const assistantMessage: ChatTimelineMessage = {
        id: createChatMessageId("assistant"),
        role: "assistant",
        content: SUBAGENT_EXECUTION_UNAVAILABLE_NOTICE,
        status: "notice",
        noticeVariant: "panel",
        previousResponse: options.assistantPreviousResponse,
        createdAt: Date.now() };
      set({
        messages: [...baseMessages, userMessage, assistantMessage],
        smartPasteAttachments: [],
        smartPasteError: null,
        lastError: null,
        lastPayloadMessages: [],
        lastCavemanPrompt: null });
      if (options.persist !== false) {
        await get().saveCurrentSession().catch((error) => {
        // Session save is data-loss-bearing: surface rather than swallow.
        console.error("[chatHistory] session save failed:", error);
        return undefined;
      });
      }
      return {
        kind: "error",
        requestId: null,
        assistantMessageId: assistantMessage.id,
        payloadMessages: [],
        cavemanPrompt: null,
        run: null,
        stopped: false,
        contentLength: 0,
        reasoningLength: 0,
        noModelMessage: SUBAGENT_EXECUTION_UNAVAILABLE_NOTICE };
    }

    if (!status.loaded) {
      const assistantMessage: ChatTimelineMessage = {
        id: createChatMessageId("assistant"),
        role: "assistant",
        content: NO_MODEL_MESSAGE,
        status: "notice",
        noModel: true,
        previousResponse: options.assistantPreviousResponse,
        createdAt: Date.now() };
      set({
        messages: [...baseMessages, userMessage, assistantMessage],
        smartPasteAttachments: [],
        smartPasteError: null,
        lastError: null,
        lastPayloadMessages: [],
        lastCavemanPrompt: null });
      if (options.persist !== false) {
        await get().saveCurrentSession().catch((error) => {
        // Session save is data-loss-bearing: surface (backend emits SESSION_WRITE_FAILED) rather than swallow.
        console.error("[chatHistory] session save failed:", error);
        return undefined;
      });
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
        noModelMessage: NO_MODEL_MESSAGE };
    }

    // An image is attached but the active model can't (or can't provably)
    // see it. Never silently downgrade to the text manifest as if the model
    // saw the pixels — surface a warning and require an explicit Send Anyway.
    const imageNeedsVision = attachments.some(
      (attachment) => attachment.kind === "painting" && Boolean(attachment.imageBase64),
    );
    if (imageNeedsVision && status.supportsVision !== true && !options.acceptVisionWarning) {
      set({ visionWarning: { content, options } });
      return {
        kind: "visionWarning",
        requestId: null,
        assistantMessageId: "",
        payloadMessages: [],
        cavemanPrompt: null,
        run: null,
        stopped: false,
        contentLength: 0,
        reasoningLength: 0,
        noModelMessage: PAINTING_NEEDS_VISION_MESSAGE };
    }

    const cavemanPrompt = await readCavemanPrompt(mode);
    const requestId = createInferenceRequestId("chat");
    await confirmPlaintextSecretIfRequested({
      content: userContent,
      sessionId: get().sessionId,
      requestId,
      status,
    });
    let planningMode: "plan" | "direct" = forcePlanning ? "plan" : "direct";
    if (promotePlanning || classifyCavemanPlanDirect) {
      try {
        planningMode = await classifyAgenticPlanningMode(userContent);
      } catch (error) {
        set({ lastError: formatError(error) });
      }
    }
    if (classifyCavemanPlanDirect && planningMode === "plan") {
      planFirstRequested = true;
      planningMode = "direct";
    }
    const assistantMessage: ChatTimelineMessage = {
      id: createChatMessageId("assistant"),
      role: "assistant",
      content: "",
      reasoningContent: "",
      previousResponse: options.assistantPreviousResponse,
      status: "streaming",
      requestId,
      answerStarted: false,
      createdAt: Date.now() };
    const nextMessages = [...baseMessages, userMessage, assistantMessage];
    const autoReadAloud = useTtsPlaybackStore.getState().autoReadAloud;
    let payloadMessages = buildPayloadMessages(
      buildSystemPrompt(cavemanPrompt.content, get().incognito, get().sessionGoal, autoReadAloud),
      nextMessages,
      status.supportsVision === true,
    );
    if ((mode === "agentic" || mode === "code") && looksLikeTaskStateFollowUp(userContent)) {
      // Status/follow-up questions get current Task Board context appended to
      // the model payload only (never the visible bubble), so CAVEMAN can
      // answer from real state instead of inventing a new task.
      await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
      const taskStateContext = buildTaskStateContext(useTaskBoardStore.getState().tasks);
      if (taskStateContext) {
        payloadMessages = appendToLastUserPayloadMessage(payloadMessages, taskStateContext);
      }
    }

    const generationMetricsTracker = createGenerationMetricsTracker(Date.now());
    useStreamingMessageStore.getState().startStream(assistantMessage.id);
    set((state) => {
      const sequence = nextEventSequence(state);
      return {
        messages: nextMessages,
        activeRequestId: requestId,
        activeAssistantMessageId: assistantMessage.id,
        pendingAnchorUserMessageId: userMessage.id,
        isStreaming: true,
        smartPasteAttachments: [],
        smartPasteError: null,
        lastPayloadMessages: payloadMessages,
        lastCavemanPrompt: cavemanPrompt,
        lastError: null,
        generationEventSequence: sequence,
        verificationSequence: sequence };
    });

    let streamingContentRef = "";
    let streamingReasoningRef = "";
    // Spoken-first read-aloud: when set, content tokens are routed through the
    // sentinel splitter so the ⟦SPOKEN⟧ block streams to the voice engine while
    // its text is kept out of the visible transcript. Assigned before the final
    // answer stream (not the hidden planner stream) only when read-aloud is on.
    let spokenRouter: SpokenSentinelRouter | null = null;
    const appendToken = (payload: InferenceTokenPayload) => {
      const token = payload.token;
      // Apply tokens in backend per-run seq order (TIMELINE-ORDER-001) through
      // the same sequencer the tool events use, so pre-tool prose is committed
      // before the ToolCallStarted that should flush it. Unstamped tokens run
      // immediately (backward compatible).
      submitOrdered(requestId, payload.seq, () => {
        if (!token) return;
        generationMetricsTracker.recordToken(payload);
        if (payload.kind === "reasoning") {
          streamingReasoningRef += token;
        } else if (payload.kind !== "toolCall") {
          if (spokenRouter) {
            // The router appends visible prose to streamingContentRef via its
            // onVisible sink and feeds the spoken block to the voice engine.
            spokenRouter.push(token);
          } else {
            streamingContentRef += token;
          }
        }
        notifyStreamingMessage(assistantMessage.id, streamingContentRef, streamingReasoningRef);
      });
    };

    try {
      const rawParams = options.params ?? get().generationParams;
      const noThink = useSessionUiStore.getState().noThink;
      const noThinkSupported = Boolean(status.loaded && status.noThink && status.noThink.kind !== "none");
      const resolvedParams: GenerateParams = {
        ...rawParams,
        suppressThinking: noThink && noThinkSupported,
        maxTokens: (!rawParams.maxTokens || rawParams.maxTokens <= 0)
          ? (status.contextMax > 0 ? status.contextMax : undefined)
          : rawParams.maxTokens,
        planFirst: planFirstRequested || undefined,
      };
      if (planningMode === "plan") {
        const plannerRequestId = createInferenceRequestId("agentic-plan-stage");
        const planRun = await useInferenceStreamStore.getState().startStream(
          [
            { role: "system", content: buildPlanOnlyInstruction(cavemanPrompt.userName || "you") },
            { role: "user", content: userContent },
          ],
          {
            ...resolvedParams,
            temperature: 0.2,
            enableTools: false,
            agenticPlan: true,
            maxTokens: resolvedParams.maxTokens,
          },
          plannerRequestId,
          {
            onToken: appendToken,
            sessionId: get().sessionId ?? undefined,
            interactionMode: mode,
          },
        );
        const generationMetrics = generationMetricsTracker.complete(Date.now());
        const planFinishReason = planRun.done?.finishReason?.toLowerCase() ?? null;
        const stopped = planFinishReason === "abort";
        const truncated = planFinishReason === "length" || planFinishReason === "max_tokens";
        const interim = stopped
          ? "Planning was stopped."
          : truncated
            ? "Planning failed: the planning inference was truncated before it completed."
            : "Building a plan...";
        set((state) => ({
          messages: updateAssistantMessage(state.messages, assistantMessage.id, (message) => ({
            ...message,
            status: stopped ? "stopped" : "ready",
            content: interim,
            reasoningContent: planRun.reasoningContent,
            ...generationMetrics })),
          activeRequestId: null,
          activeAssistantMessageId: null,
          isStreaming: false }));
        useStreamingMessageStore.getState().clearStream();
        if (stopped) {
          return {
            kind: "streamed",
            requestId,
            assistantMessageId: assistantMessage.id,
            payloadMessages,
            cavemanPrompt,
            run: planRun,
            stopped,
            contentLength: interim.length,
            reasoningLength: planRun.reasoningContent.length };
        }
        if (truncated) {
          set({ lastError: "the planning inference was truncated before it completed" });
          return {
            kind: "streamed",
            requestId,
            assistantMessageId: assistantMessage.id,
            payloadMessages,
            cavemanPrompt,
            run: planRun,
            stopped: false,
            contentLength: interim.length,
            reasoningLength: planRun.reasoningContent.length };
        }
        let summary: string;
        try {
          const plannerRoute = routePlannerResponseWithReasoningRecovery(
            planRun.content,
            planRun.reasoningContent,
          );
          if (plannerRoute.kind === "plan" && plannerRoute.source === "reasoning_recovery") {
            console.info("[chatHistory] plan recovered from reasoning bucket", {
              visibleLength: planRun.content.length,
              reasoningLength: planRun.reasoningContent.length });
          }
          const planResponse = await agenticPlanIntake({
            rawResponse: plannerRoute.kind === "plan" ? plannerRoute.planText : planRun.content,
            userRequest: userContent,
            hostMessageId: assistantMessage.id,
            mode: mode === "code" ? "code" : "agentic",
            sessionId: get().sessionId ?? undefined });
          summary = describePlanResponse(planResponse);
          await useTaskBoardStore.getState().loadSnapshot().catch(() => undefined);
        } catch (error) {
          const message = formatError(error);
          summary = `Planning failed: ${message}`;
          set({ lastError: message });
        }
        set((state) => ({
          messages: updateAssistantMessage(state.messages, assistantMessage.id, (message) => ({
            ...message,
            content: summary })) }));
        if (options.persist !== false) {
          await get().saveCurrentSession().catch((error) => {
            console.error("[chatHistory] session save failed:", error);
            return undefined;
          });
          await maybeRunAutoCompactAt75(() => get().runCompact("auto"), get().contextSize).catch(() => undefined);
          // TITLE-GEN-001: planning turns complete here, so the first-exchange
          // title upgrade fires from this path too.
          if (!firstUserInBase) {
            const titleSessionId = get().sessionId;
            if (titleSessionId) {
              void upgradeSessionTitleInBackground(store, titleSessionId, userContent, summary);
            }
          }
        }
        return {
          kind: "streamed",
          requestId,
          assistantMessageId: assistantMessage.id,
          payloadMessages,
          cavemanPrompt,
          run: planRun,
          stopped: false,
          contentLength: summary.length,
          reasoningLength: planRun.reasoningContent.length };
      }
      // Spoken-first read-aloud: when the toggle is on, route the final answer's
      // tokens through the sentinel splitter. The model emits a ⟦SPOKEN⟧ block
      // first; the router streams that block's text to the voice engine (audio
      // starts while the prose is still arriving) and keeps it out of the visible
      // transcript. If the model omits the block, nothing is spoken here and the
      // post-turn rewrite fallback below covers it.
      if (autoReadAloud) {
        spokenRouter = createSpokenSentinelRouter({
          onVisible: (text) => {
            streamingContentRef += text;
          },
          onSpokenStart: () => chatTtsStreamStart(),
          onSpokenDelta: (text) => chatTtsStreamDelta(text),
          onSpokenEnd: () => chatTtsStreamFinish(),
        });
      }
      const run = await useInferenceStreamStore
        .getState()
        .startStream(payloadMessages, resolvedParams, requestId, {
          cancelOnFirstToken: options.cancelOnFirstToken,
          onToken: appendToken,
          // Backend-owned host correlation: the assistant bubble this run's tool
          // timeline renders inside. Supplied here so chat tool/permission events
          // carry a non-null hostMessageId.
          hostMessageId: assistantMessage.id,
          // F3: bind any approved Tier-3 plaintext grant to this session+request.
          sessionId: get().sessionId ?? undefined,
          interactionMode: mode });
      flushTimelineRun(requestId);
      const stopped = run.done?.finishReason === "abort";
      // Flush any spoken text the router was holding and close an open ⟦SPOKEN⟧
      // block so the tail audio plays out (skipped on abort — that path stops).
      if (!stopped) spokenRouter?.finish();
      const generationMetrics = generationMetricsTracker.complete(Date.now());
      const streaming = useStreamingMessageStore.getState();
      // Model-facing content is the post-flush slice only: any pre-tool prose was
      // moved into tool-timeline progress items and must not re-enter history.
      const hadProseFlush = streaming.flushedContentLength > 0;
      const finalStreamContent = finalAssistantContent(
        streaming.modelFacingContent(),
        hadProseFlush,
        run.content,
      );
      const finalStreamReasoning = streaming.reasoningContent || run.reasoningContent;
      useStreamingMessageStore.getState().stopStream();

      // Direct mode and ordinary non-promoted turns render normally. Planning
      // mode returned above after hidden plan generation and backend intake.
      const finalToolTimelineItems =
        get().messages.find((message) => message.id === assistantMessage.id)?.toolTimeline?.items.length ?? 0;
      // Belt-and-suspenders: remove any ⟦SPOKEN⟧ block from the saved answer. The
      // live router already hides it from the display, but the final content is
      // reconstructed from raw model output, which still carries the markers.
      const strippedContent = stripSpokenBlocks(finalStreamContent);
      const finalizedContent = finalizeVisibleAssistantContent({
        visibleContent: strippedContent,
        reasoningContent: finalStreamReasoning,
        stopped,
        hasValidRoutedPlan: false,
        toolTimelineItems: finalToolTimelineItems,
      });
      set((state) => ({
        messages: updateAssistantMessage(state.messages, assistantMessage.id, (message) => ({
          ...message,
          status: stopped ? "stopped" : "ready",
          content: finalizedContent.content,
          reasoningContent: finalStreamReasoning,
          ...generationMetrics })),
        activeRequestId: null,
        activeAssistantMessageId: null,
        isStreaming: false }));
      const finalMessage = get().messages.find((message) => message.id === assistantMessage.id);
      if (stopped) {
        chatTtsStreamAbort();
      } else if (ttsStreamActive) {
        // Safety: the router normally closes the stream via onSpokenEnd already.
        chatTtsStreamFinish();
      } else if (
        autoReadAloud &&
        !(spokenRouter?.sawSpokenBlock() ?? false) &&
        finalMessage?.content
      ) {
        // The model didn't emit a ⟦SPOKEN⟧ block (older model, or it ignored the
        // instruction), so fall back to the post-turn spoken-rewrite pass. The
        // spoken-first path already streamed audio during the answer; this only
        // runs when that didn't happen. Fire-and-forget so save / auto-compact
        // aren't blocked; getSpokenText falls back to the client-side sanitizer.
        const spokenSource = finalMessage.content;
        const spokenMessageId = finalMessage.id;
        void getSpokenText(spokenSource).then((spoken) => {
          if (spoken.trim()) void useTtsPlaybackStore.getState().speakText(spoken, spokenMessageId);
        });
      }
      // Answer-content artifact recognition (all modes, direct or agentic). This
      // is the non-planning path — agentic-planning turns returned earlier and
      // surface deliverables via the richer implementationSummaryCreated event,
      // so this never runs for them. Additive/deduped in the store, so a direct
      // chat that writes a file into the run output roots gets an Artifacts card
      // and auto-opens the tab, exactly like an agentic run.
      if (!stopped && finalMessage?.content) {
        usePlanArtifactStore.getState().recognizeAnswerDeliverables(finalMessage.content);
      }
      if (options.persist !== false) {
        await get().saveCurrentSession().catch((error) => {
        // Session save is data-loss-bearing: surface (backend emits SESSION_WRITE_FAILED) rather than swallow.
        console.error("[chatHistory] session save failed:", error);
        return undefined;
      });
        if (!stopped) {
          await maybeRunAutoCompactAt75(() => get().runCompact("auto"), get().contextSize).catch(() => undefined);
        }
        // TITLE-GEN-001: the session's first completed exchange upgrades the
        // derived title with a background model-generated one.
        if (!firstUserInBase && !stopped) {
          const titleSessionId = get().sessionId;
          if (titleSessionId) {
            void upgradeSessionTitleInBackground(
              store,
              titleSessionId,
              userContent,
              finalMessage?.content ?? run.content,
            );
          }
        }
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
        reasoningLength: finalMessage?.reasoningContent?.length ?? run.reasoningContent.length };
    } catch (error) {
      flushTimelineRun(requestId);
      const message = formatError(error);
      set((state) => ({
        messages: updateAssistantMessage(state.messages, assistantMessage.id, (chatMessage) => ({
          ...chatMessage,
          status: "error",
          error: message,
          content: chatMessage.content || message })),
        activeRequestId: null,
        activeAssistantMessageId: null,
        isStreaming: false,
        lastError: message }));
      if (options.persist !== false) {
        await get().saveCurrentSession().catch((error) => {
        // Session save is data-loss-bearing: surface (backend emits SESSION_WRITE_FAILED) rather than swallow.
        console.error("[chatHistory] session save failed:", error);
        return undefined;
      });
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
        reasoningLength: 0 };
    }
    } finally {
      releaseExecutionSlot();
    }
  },

  steerActive: async (text: string) => {
    const trimmed = text.trim();
    if (!trimmed) return false;
    const accepted = await useInferenceStreamStore.getState().steerActive(trimmed);
    if (!accepted) return false;
    // Mirror what the backend injected: a plain user message, placed before
    // the streaming assistant bubble so the transcript order matches what the
    // model actually saw (steer arrived before the final answer).
    const steerMessage: ChatTimelineMessage = {
      id: createChatMessageId("user"),
      role: "user",
      content: trimmed,
      status: "ready",
      createdAt: Date.now() };
    set((state) => {
      const activeId = state.activeAssistantMessageId;
      const index = activeId ? state.messages.findIndex((message) => message.id === activeId) : -1;
      if (index < 0) return { messages: [...state.messages, steerMessage] };
      const messages = [...state.messages];
      messages.splice(index, 0, steerMessage);
      return { messages };
    });
    return true;
  },

  stopActive: async () => {
    const assistantMessageId = get().activeAssistantMessageId;
    chatTtsStreamAbort();
    const cancelled = await useInferenceStreamStore.getState().cancelActive();
    if (cancelled && assistantMessageId) {
      set((state) => ({
        messages: updateAssistantMessage(state.messages, assistantMessageId, (message) => ({
          ...message,
          status: "stopped" })) }));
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
      editPolicy: "ledger",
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
      generationEventSequence: 0 });
  },

  setIncognito: (active) => {
    set({
      incognito: active,
      memoryBlocked: active });
    return active;
  },

  toggleIncognito: () => {
    const active = !get().incognito;
    get().setIncognito(active);
    return active;
  },

  copyMessage: async (messageId) => {
    const message = get().messages.find((candidate) => candidate.id === messageId);
    const text = message ? messageText(message) : "";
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
      lastCopiedText: text });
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
      attachments: messages[userIndex].attachments ?? [] });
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
      attachments: user.attachments ?? [] });
  },

  receiveSmartPaste: (text, source) => {
    if (text.length < SMART_PASTE_THRESHOLD || isCodePaste(text)) return false;
    set((state) => ({
      smartPasteModal: {
        text,
        source,
        sink: "composer",
        characterCount: text.length,
        openedAt: Date.now() },
      smartPasteError: null,
      smartPasteSinkHits: state.smartPasteSinkHits + 1 }));
    return true;
  },

  addSmartPasteAttachment: async (text, filename) => {
    const attachment = createSmartPasteAttachment(text, "context", undefined, filename);
    set((state) => ({
      smartPasteError: null,
      smartPasteAttachments: [...state.smartPasteAttachments, attachment] }));
    const nextAttachment = await prepareAttachmentRag(attachment);
    set((state) => ({
      smartPasteAttachments: state.smartPasteAttachments.map((candidate) =>
        candidate.id === attachment.id ? nextAttachment : candidate,
      ) }));
    return nextAttachment;
  },

  addPaintingAttachment: async ({ manifest, imageBase64, title, objectCount, imageMeta, hasUsefulAnchors }) => {
    // Cave Painting attachments carry the manifest as text plus the annotated
    // raster (delivered only to vision-capable models). No RAG chunking — the
    // manifest is already concise, structured context.
    const attachment: SmartPasteAttachment = {
      id: createChatMessageId("cave-painting"),
      filename: "cave-painting.md",
      text: manifest,
      characterCount: manifest.length,
      mode: "context",
      createdAt: Date.now(),
      kind: "painting",
      imageBase64: imageBase64 ?? undefined,
      imageMeta,
      hasUsefulAnchors,
      displayLabel: `Cave Painting · ${objectCount} mark${objectCount === 1 ? "" : "s"}${imageBase64 ? " · image" : ""} — ${title}`,
    };
    set((state) => ({
      smartPasteError: null,
      smartPasteAttachments: [...state.smartPasteAttachments, attachment],
    }));
    return attachment;
  },

  addImageAttachment: ({ imageBase64, meta, filename }) => {
    // Pasted screenshots and image files are plain image attachments — not
    // Cave Paintings. No text body, no RAG; the pixels are the content.
    const name = filename ?? `pasted-image-${new Date().toISOString().slice(0, 19).replace(/[:T]/g, "-")}.${meta.mimeType.split("/")[1]}`;
    const attachment: SmartPasteAttachment = {
      id: createChatMessageId("image-attachment"),
      filename: name,
      text: "",
      characterCount: 0,
      mode: "context",
      createdAt: Date.now(),
      kind: "image",
      imageBase64,
      imageMeta: meta,
      displayLabel: `Image · ${meta.width}×${meta.height} — ${name}`,
    };
    set((state) => ({
      smartPasteError: null,
      smartPasteAttachments: [...state.smartPasteAttachments, attachment],
    }));
    return attachment;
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
      smartPasteAttachments: [...state.smartPasteAttachments, attachment] }));
    const nextAttachment = await prepareAttachmentRag(attachment);
    set((state) => ({
      smartPasteAttachments: state.smartPasteAttachments.map((candidate) =>
        candidate.id === attachment.id ? nextAttachment : candidate,
      ) }));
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
            "Summarize the pasted document into a concise context card for a coding assistant. Keep key facts, names, constraints, and action items." },
        {
          role: "user",
          content: modal.text },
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
      smartPasteAttachments: [...state.smartPasteAttachments, attachment] }));
    return attachment;
  },

  dismissSmartPasteAttachment: (attachmentId) => {
    const before = get().smartPasteAttachments.length;
    set((state) => ({
      smartPasteAttachments: state.smartPasteAttachments.filter((attachment) => attachment.id !== attachmentId) }));
    return get().smartPasteAttachments.length < before;
  },

  clearSmartPasteAttachments: () => {
    set({ smartPasteAttachments: [], smartPasteError: null });
  },
  confirmVisionWarningSend: async () => {
    const warning = get().visionWarning;
    if (!warning) return null;
    set({ visionWarning: null });
    return get().sendMessage(warning.content, { ...warning.options, acceptVisionWarning: true });
  },
  cancelVisionWarning: () => {
    set({ visionWarning: null });
  },
  clearPendingAnchor: () => {
    set({ pendingAnchorUserMessageId: null });
  } }));
  return store;
}

export const useChatHistoryStore = createChatHistoryStore();
