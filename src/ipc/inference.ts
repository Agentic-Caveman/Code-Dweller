import { invoke } from "../diagnostics/transitionInstrumentation";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { SidecarStatus, UnloadResult } from "./sidecar";

export const INFERENCE_EVENTS = {
  token: "inference-token",
  done: "inference-done",
  error: "inference-error",
  tokenCount: "tokenCount",
} as const;

export const INFERENCE_COMMANDS = {
  generate: "inference_generate",
  cancel: "inference_cancel",
  getStatus: "inference_get_status",
  setContextUsed: "inference_set_context_used",
  rebaseTokenCounter: "inference_rebase_token_counter",
  guardGenerate: "guard_inference_generate",
  prepareProbeModel: "inference_prepare_probe_model",
  unloadProbeModel: "inference_unload_probe_model",
  runFrontierProbe: "inference_run_frontier_probe",
  runSubscriptionResponsesProbe: "inference_run_subscription_responses_probe",
  prepareFrontierProbeRoute: "inference_prepare_frontier_probe_route",
  clearFrontierProbeRoute: "inference_clear_frontier_probe_route",
  recordProbeSummary: "inference_record_probe_summary",
  recordTokenCounterProbe: "inference_record_token_counter_probe",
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
}

export interface InferenceStatus {
  modelId: string;
  loaded: boolean;
  route: "local" | "frontier" | string;
  contextUsed: number;
  contextMax: number;
  cumulativeInferredTokens: number;
  frontierCostUsd: number;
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

export interface FrontierProbeRoute {
  modelId: string;
  endpoint: string;
  contextMax: number;
}

export interface FrontierProbeResult {
  requestId: string;
  frontierRouteUsed: boolean;
  providerHit: boolean;
  tokenCount: number;
  content: string;
  finishReason?: string | null;
}

export interface SubscriptionResponsesProbeSummary {
  chunk: "T-19b";
  dataRoot: string;
  responsesApiRouteUsed: boolean;
  responsesSseTextStreamed: boolean;
  reasoningSseSupported: boolean;
  functionCallItemParsed: boolean;
  functionCallArgumentsDeltaParsed: boolean;
  functionCallOutputReturned: boolean;
  toolExecutorReused: boolean;
  toolLoopCompletedFinalAnswer: boolean;
  responsesInputShapeValid: boolean;
  chatCompletionsShapeAbsent: boolean;
  envelopeFallbackDisabled: boolean;
  noAccessTokenReturnedToRenderer: boolean;
  browserDomConfirmed: boolean;
  tokenCount: number;
  toolCallCount: number;
  timestamp: string;
}

export interface InferenceProbeSummary {
  chunk: "T-05b";
  dataRoot?: string | null;
  modelId?: string | null;
  statusBeforeLoadedCorrect: boolean;
  statusAfterLoadedCorrect: boolean;
  streamedTokensProgressively: boolean;
  localDoneReceived: boolean;
  cancelClean: boolean;
  partialResponsePreserved: boolean;
  noErrorOnCancel: boolean;
  requestIdSubscribedBeforeCommand: boolean;
  frontierRouteUsed: boolean;
  modelLoadedEventInLog: boolean;
  contextSetCorrect: boolean;
  localTokenCount: number;
  cancelTokenCount: number;
  frontierTokenCount: number;
  timestamp?: string | null;
}

export interface ContextGuardResult {
  allowed: boolean;
  reason: string;
  contextUsed: number;
  contextMax: number;
  payloadTokens: number;
  percent: number;
  autoCompactRecommended: boolean;
}

export interface TokenCounterProbeSummary {
  chunk: "T-08";
  dataRoot?: string | null;
  eventPayloadShapeCorrect: boolean;
  primaryDisplayKnownPayload: boolean;
  secondaryDisplayCumulativeSpend: boolean;
  warning80Fired: boolean;
  warning90Fired: boolean;
  warningsIndependent: boolean;
  guardBlocksOversizedPayload: boolean;
  autoCompactFiredAt75: boolean;
  tokenCountPercentAbsent: boolean;
  reasoningExcludedFromAuthoritative: boolean;
  imageAccountingFixed: boolean;
  knownContextSize: number;
  knownContextMax: number;
  cumulativeSpend: number;
  timestamp?: string | null;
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
): Promise<InferenceDonePayload> {
  return invoke<InferenceDonePayload>(INFERENCE_COMMANDS.generate, { messages, params, requestId });
}

export async function inferenceCancel(requestId: string): Promise<boolean> {
  return invoke<boolean>(INFERENCE_COMMANDS.cancel, { requestId });
}

export async function inferenceGetStatus(): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.getStatus);
}

export async function inferenceSetContextUsed(tokens: number): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.setContextUsed, { tokens });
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

export async function guardInferenceGenerate(
  messages: ChatMessage[],
  contextUsed: number,
  contextMax: number,
): Promise<ContextGuardResult> {
  return invoke<ContextGuardResult>(INFERENCE_COMMANDS.guardGenerate, {
    messages,
    contextUsed,
    contextMax,
  });
}

export async function inferencePrepareProbeModel(): Promise<SidecarStatus> {
  return invoke<SidecarStatus>(INFERENCE_COMMANDS.prepareProbeModel);
}

export async function inferenceUnloadProbeModel(): Promise<UnloadResult> {
  return invoke<UnloadResult>(INFERENCE_COMMANDS.unloadProbeModel);
}

export async function inferenceRunFrontierProbe(requestId: string): Promise<FrontierProbeResult> {
  return invoke<FrontierProbeResult>(INFERENCE_COMMANDS.runFrontierProbe, { requestId });
}

export async function inferenceRunSubscriptionResponsesProbe(
  requestId: string,
): Promise<SubscriptionResponsesProbeSummary> {
  try {
    return await invoke<SubscriptionResponsesProbeSummary>(INFERENCE_COMMANDS.runSubscriptionResponsesProbe, { requestId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    const response = await fetch("/__codedweller/subscription-responses-verification-state", { cache: "no-store" });
    if (!response.ok) throw new Error("Subscription Responses verification state unavailable");
    return response.json() as Promise<SubscriptionResponsesProbeSummary>;
  }
}

export async function inferencePrepareFrontierProbeRoute(): Promise<FrontierProbeRoute> {
  return invoke<FrontierProbeRoute>(INFERENCE_COMMANDS.prepareFrontierProbeRoute);
}

export async function inferenceClearFrontierProbeRoute(
  result: Pick<FrontierProbeResult, "requestId" | "tokenCount" | "content" | "finishReason">,
): Promise<FrontierProbeResult> {
  return invoke<FrontierProbeResult>(INFERENCE_COMMANDS.clearFrontierProbeRoute, result);
}

export async function recordInferenceProbeSummary(
  summary: InferenceProbeSummary,
): Promise<InferenceProbeSummary> {
  return invoke<InferenceProbeSummary>(INFERENCE_COMMANDS.recordProbeSummary, { summary });
}

export async function recordTokenCounterProbeSummary(
  summary: TokenCounterProbeSummary,
): Promise<TokenCounterProbeSummary> {
  return invoke<TokenCounterProbeSummary>(INFERENCE_COMMANDS.recordTokenCounterProbe, { summary });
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
