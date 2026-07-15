import { invoke } from "../diagnostics/transitionInstrumentation";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { InteractionMode } from "../stores/chatHistoryStore";

export const INFERENCE_EVENTS = {
  token: "inference-token",
  done: "inference-done",
  error: "inference-error",
  tokenCount: "tokenCount",
} as const;

export const INFERENCE_COMMANDS = {
  generate: "inference_generate",
  cancel: "inference_cancel",
  steer: "inference_steer",
  getStatus: "inference_get_status",
  rebaseTokenCounter: "inference_rebase_token_counter",
  activateSubscriptionModel: "inference_activate_subscription_model",
  activateFrontierModel: "inference_activate_frontier_model",
  clearRoute: "inference_clear_route",
} as const;

export interface ChatMessage {
  role: "system" | "user" | "assistant" | "tool" | string;
  content: unknown;
  [key: string]: unknown;
}

export interface GenerateParams {
  maxTokens?: number;
  temperature?: number;
  topP?: number;
  topK?: number;
  minP?: number;
  repeatPenalty?: number;
  presencePenalty?: number;
  stop?: string[];
  suppressThinking?: boolean;
  enableTools?: boolean;
  allowedTools?: string[];
  toolChoice?: unknown;
  returnOnToolCall?: boolean;
  grammar?: string;
  /** Use the backend's capability-matrix-derived task-board plan grammar. */
  agenticPlan?: boolean;
  /** PLAN-GATE-001: run the plan-first workflow (plan -> accept -> implement ->
   * review -> summary). Set by the caveman send path via /plan or the trigger net. */
  planFirst?: boolean;
  /** TITLE-GEN-001: background utility generation (session titles) — the backend
   * skips all authoritative context-meter resets and boundary tokenCount
   * emissions so the side prompt never clobbers the chat's displayed context. */
  background?: boolean;
}

export type NoThinkMechanism =
  | { kind: "template_kwarg"; name: string }
  | { kind: "none" };

export interface InferenceStatus {
  modelId: string;
  loaded: boolean;
  route: "local" | "frontier" | "subscription" | string;
  providerId?: string | null;
  contextUsed: number;
  contextMax: number;
  cumulativeInferredTokens: number;
  frontierCostUsd: number;
  noThink?: NoThinkMechanism;
  /** Role of the reported main model: "caveman" (exclusive), "both" (shared
   *  with sub-agents), or null when nothing serves the main agent. */
  modelRole?: string | null;
  /** Set when a separate sub-agent route is active (different from the caveman route). */
  subagentModelId?: string | null;
  subagentRoute?: string | null;
  /** Provider id for the sub-agent route ("chatgpt" | "xai" | api-key provider). */
  subagentProviderId?: string | null;
  /** True when the active route can deliver images to the model (local mmproj,
   *  or a frontier provider whose request path preserves image parts). */
  supportsVision?: boolean;
}

export interface TokenCountPayload {
  current: number;
  max: number;
  context_size: number;
  frontier_cost_usd: number;
}

export interface InferenceTokenPayload {
  requestId: string;
  token: string;
  kind?: "content" | "reasoning" | "toolCall" | string;
  // Backend-owned per-run sequence (TIMELINE-ORDER-001) so the frontend can
  // order assistant text against tool lifecycle events from the same run.
  seq?: number;
}

export interface InferenceDonePayload {
  requestId: string;
  finishReason?: string | null;
  contentLength: number;
  reasoningLength: number;
  toolCallLength: number;
  maxTokens?: number | null;
  route: "local" | "frontier" | string;
}

export interface InferenceErrorPayload {
  requestId: string;
  error: string;
  code?: string | null;
}












export function createInferenceRequestId(prefix = "inference"): string {
  const random =
    globalThis.crypto?.randomUUID?.() ??
    `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  return `${prefix}-${random}`;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

export async function inferenceGenerate(
  messages: ChatMessage[],
  params: GenerateParams,
  requestId: string,
  hostMessageId?: string,
  sessionId?: string,
  interactionMode?: InteractionMode,
): Promise<InferenceDonePayload> {
  // hostMessageId is the backend-owned correlation for the assistant chat
  // bubble this run's tool timeline renders inside; forwarded so every
  // tool/permission event the backend emits carries it.
  // sessionId binds an F3 Tier-3 plaintext grant to this exact request; when
  // absent, the backend always vaults secrets before the model sees them.
  return invoke<InferenceDonePayload>(INFERENCE_COMMANDS.generate, {
    messages,
    params,
    requestId,
    hostMessageId,
    sessionId,
    interactionMode,
  });
}

export async function inferenceCancel(requestId: string): Promise<boolean> {
  return invoke<boolean>(INFERENCE_COMMANDS.cancel, { requestId });
}

/** STEER-001: inject user input into the in-flight turn without cancelling it.
 *  Resolves false when the request is no longer active — callers should fall
 *  back to a normal send. */
export async function inferenceSteer(requestId: string, text: string): Promise<boolean> {
  return invoke<boolean>(INFERENCE_COMMANDS.steer, { requestId, text });
}

export async function inferenceGetStatus(): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.getStatus);
}

// Activate a connected ChatGPT Subscription model as the active chat route.
// Pass an empty modelId to use the subscription's default model.
export async function inferenceActivateSubscriptionModel(
  modelId: string,
  role?: "caveman" | "subagent" | "both",
  providerId = "chatgpt",
): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.activateSubscriptionModel, { modelId, providerId, role: role ?? "both" });
}

// Activate a connected API-key frontier provider model as the active chat route.
export async function inferenceActivateFrontierModel(
  providerId: string,
  modelId: string,
  contextMax: number,
  role?: "caveman" | "subagent" | "both",
): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.activateFrontierModel, { providerId, modelId, contextMax, role: role ?? "both" });
}

// Drop any active frontier/subscription route so inference falls back to the
// local sidecar (used when selecting a local model).
export async function inferenceClearRoute(): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.clearRoute);
}

export async function inferenceRebaseTokenCounter(
  current: number,
  contextSize: number,
): Promise<InferenceStatus> {
  try {
    return await invoke<InferenceStatus>(INFERENCE_COMMANDS.rebaseTokenCounter, { current, contextSize });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return {
      modelId: "browser-verification",
      loaded: false,
      route: "browser",
      contextUsed: contextSize,
      contextMax: 0,
      cumulativeInferredTokens: current,
      frontierCostUsd: 0,
    };
  }
}

export async function listenInferenceTokens(
  handler: (payload: InferenceTokenPayload) => void,
): Promise<UnlistenFn> {
  return listen<InferenceTokenPayload>(INFERENCE_EVENTS.token, (event) => handler(event.payload));
}

export async function listenInferenceDone(
  handler: (payload: InferenceDonePayload) => void,
): Promise<UnlistenFn> {
  return listen<InferenceDonePayload>(INFERENCE_EVENTS.done, (event) => handler(event.payload));
}

export async function listenInferenceErrors(
  handler: (payload: InferenceErrorPayload) => void,
): Promise<UnlistenFn> {
  return listen<InferenceErrorPayload>(INFERENCE_EVENTS.error, (event) => handler(event.payload));
}

export async function listenTokenCount(
  handler: (payload: TokenCountPayload) => void,
): Promise<UnlistenFn> {
  return listen<TokenCountPayload>(INFERENCE_EVENTS.tokenCount, (event) => handler(event.payload));
}
