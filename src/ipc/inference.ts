import { invoke } from "../diagnostics/transitionInstrumentation";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { recordUiEventActivity } from "../diagnostics/uiLagFlightRecorder";
import type { InteractionMode } from "../stores/chatHistoryStore";
import type { ActiveInferenceRun } from "./sidecar";

export type { ActiveInferenceRun };

export const INFERENCE_EVENTS = {
  token: "inference-token",
  /** Server-measured generation speed, emitted per chunk while streaming. */
  timings: "inference-timings",
  done: "inference-done",
  error: "inference-error",
  tokenCount: "tokenCount",
  /** Frontier Cache and Token Accounting Spec v0.2 §19.2 — one event per
   *  finalized frontier provider pass. */
  frontierUsageRecorded: "frontierUsageRecorded",
} as const;

export const INFERENCE_COMMANDS = {
  generate: "inference_generate",
  generateDetachedStart: "inference_generate_detached_start",
  generateDetachedStatus: "inference_generate_detached_status",
  generateDetachedSnapshot: "inference_generate_detached_snapshot",
  generateDetachedRetire: "inference_generate_detached_retire",
  cancel: "inference_cancel",
  activeRuns: "inference_active_runs",
  cancelAll: "inference_cancel_all",
  getStatus: "inference_get_status",
  rebaseTokenCounter: "inference_rebase_token_counter",
  modelChangePreflight: "inference_model_change_preflight",
  forgetSessionAccounting: "inference_forget_session_accounting",
  activateSubscriptionModel: "inference_activate_subscription_model",
  activateFrontierModel: "inference_activate_frontier_model",
  clearRoute: "inference_clear_route",
  unbindSessionModel: "inference_unbind_session_model",
  setSessionReasoningEffort: "inference_set_session_reasoning_effort",
  getSessionReasoningEffort: "inference_get_session_reasoning_effort",
  restoreSessionBindings: "inference_restore_session_bindings",
} as const;

export interface DetachedGenerationHandle {
  requestId: string;
  sessionId: string | null;
  hostMessageId: string | null;
  startedAt: number;
}

const DETACHED_HANDLE_KEY = "codedweller.detached-generation-handles.v1";

/** Only opaque identities, never prompt/tool payloads, enter sessionStorage. */
export function pendingDetachedGenerationHandles(): DetachedGenerationHandle[] {
  try {
    const raw = window.sessionStorage.getItem(DETACHED_HANDLE_KEY);
    if (!raw) return [];
    const handles: unknown = JSON.parse(raw);
    if (!Array.isArray(handles)) return [];
    return handles.filter((candidate): candidate is DetachedGenerationHandle =>
      Boolean(candidate && typeof candidate === "object"
        && typeof candidate.requestId === "string" && candidate.requestId.length <= 160
        && (candidate.sessionId === null || typeof candidate.sessionId === "string")
        && (candidate.hostMessageId === null || typeof candidate.hostMessageId === "string")
        && typeof candidate.startedAt === "number"
      )).slice(-50);
  } catch {
    return [];
  }
}

function rememberDetachedGeneration(handle: DetachedGenerationHandle): void {
  // Incognito owns a runtime request but never acquires a persistence owner.
  // sessionStorage survives renderer reloads and must not persist its ID.
  if (handle.sessionId?.startsWith("incognito-")) return;
  try {
    const retained = pendingDetachedGenerationHandles().filter((entry) => entry.requestId !== handle.requestId);
    window.sessionStorage.setItem(DETACHED_HANDLE_KEY, JSON.stringify([...retained, handle].slice(-50)));
  } catch {
    // Native registry is the authority. Storage unavailable only affects
    // renderer-reload discovery, never backend generation or tool execution.
  }
}

export function retireDetachedGenerationHandle(requestId: string): void {
  try {
    const matched = pendingDetachedGenerationHandles().find((entry) => entry.requestId === requestId);
    window.sessionStorage.setItem(
      DETACHED_HANDLE_KEY,
      JSON.stringify(pendingDetachedGenerationHandles().filter((entry) => entry.requestId !== requestId)),
    );
    if (matched) {
      void invoke<boolean>(INFERENCE_COMMANDS.generateDetachedRetire, {
        requestId,
        sessionId: matched.sessionId,
      }).catch(() => undefined);
    }
  } catch { /* same non-authoritative storage rule as above */ }
}

export interface DetachedGenerationSnapshot {
  state: { state: "running" } |
    { state: "completed"; result: InferenceDonePayload } |
    { state: "failed"; error: unknown };
  tokens: Array<InferenceTokenPayload & { seq: number }>;
  truncated: boolean;
}

export async function inferenceDetachedSnapshot(handle: DetachedGenerationHandle):
  Promise<DetachedGenerationSnapshot | { state: "unknown" }> {
  return invoke(INFERENCE_COMMANDS.generateDetachedSnapshot, {
    requestId: handle.requestId,
    sessionId: handle.sessionId,
  });
}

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
  /** Legacy continuity tier retained for generation-config compatibility. */
  continuityTier?: import("../ipc/generationConfig").ContinuityTier;
  /** Local transcript-retention setting mirrored from generation config. */
  keepFullToolTranscript?: boolean;
  /** Local same-turn tool-call compaction setting. */
  toolCallCompaction?: boolean;
  localPeriodicSynthesis?: boolean;
  localPeriodicContextEnabled?: boolean;
  localPeriodicContextPercent?: number;
  localPeriodicToolCallsEnabled?: boolean;
  localPeriodicToolCalls?: number;
  /** Frontier-only continuity controls. These are settings mirrors for MCC;
   *  the backend snapshots the persisted GenerationConfig at run start. */
  frontierKeepFullToolTranscript?: boolean;
  frontierPeriodicSynthesis?: boolean;
  frontierToolCallCompaction?: boolean;
  suppressThinking?: boolean;
  enableTools?: boolean;
  allowedTools?: string[];
  toolChoice?: unknown;
  returnOnToolCall?: boolean;
  grammar?: string;
  /** PLAN-GATE-001: run the plan-first workflow (plan -> accept -> implement ->
   * review -> summary). Set by the caveman send path via /plan or the trigger net. */
  planFirst?: boolean;
  /** Resume an interrupted plan by id: the backend restores its persisted
   *  checklist and starts at Implementing instead of re-planning. */
  resumePlanId?: string;
  /** TITLE-GEN-001: background utility generation (session titles) — the backend
   *  skips all authoritative context-meter resets and boundary tokenCount
   *  emissions so the side prompt never clobbers the chat's displayed context. */
  background?: boolean;
  /** Smart Paste-only utility generation: isolate the submitted source from
   * workspace/agent context and resolve minimal model-native reasoning. */
  smartPasteSummary?: boolean;
  /** Explicit user send/regenerate; never set for background or automatic agent turns. */
  userInitiated?: boolean;
  /** Per-request llama.cpp thinking-token budget for local models, mirrored
   *  from the Generation panel's Reasoning Budget setting. null/undefined =
   *  Auto (field omitted), positive = token cap, -1 = explicit unlimited.
   *  Never sent to frontier or subscription routes. */
  reasoningBudget?: number | null;
}

export type NoThinkMechanism =
  | { kind: "template_kwarg"; name: string }
  | { kind: "none" };

/** Reasoning control one loaded local model exposes (from its chat template,
 *  analyzed backend-side). See lib/reasoningEfforts.ts for the choice helpers. */
export type LocalReasoningCapability = import("../lib/reasoningEfforts").LocalReasoningCapability;

export interface InferenceStatus {
  modelId: string;
  loaded: boolean;
  route: "local" | "frontier" | "subscription" | string;
  /** Session whose retained accounting the status fields describe. */
  sessionId?: string | null;
  providerId?: string | null;
  contextUsed: number;
  contextMax: number;
  cumulativeInferredTokens: number;
  frontierCostUsd: number;
  noThink?: NoThinkMechanism;
  /** Reasoning control the loaded local model exposes for the main agent
   *  (caveman) role; absent when the role isn't served locally or the model
   *  has no controllable reasoning capability. */
  localReasoning?: LocalReasoningCapability | null;
  /** Same, for the sub-agent role — evaluated against the sub-agent model. */
  subagentLocalReasoning?: LocalReasoningCapability | null;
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
  kvMode?: "unified" | "reserved" | string | null;
  activeUnifiedContextUsage?: number | null;
  totalUnifiedContextCapacity?: number | null;
  /** Physical context scope of the surface this status describes. */
  contextScope?: ContextScope | null;
  /** UNIFIED: per-agent contributions behind the shared numerator. */
  unifiedConsumers?: ConsumerOccupancy[] | null;
  /** RESERVED: every active agent's own slot occupancy. */
  slotConsumers?: ConsumerOccupancy[] | null;
  /** RESERVED: the fixed per-slot context capacity. */
  slotCapacity?: number | null;
  /** Composition of the most recent prepared request (estimates). */
  contextComposition?: ContextComposition | null;
  /** Cumulative session-level model usage. */
  sessionUsage?: SessionUsagePayload | null;
  /** The working request in flight for this session at the moment status was
   *  read. Status is a MOUNT boundary: a counter opened mid-turn missed every
   *  token-count event so far, so this is the only place it can learn that a
   *  request is already active. Absent while nothing is in flight — never an
   *  explicitly inactive block, which is the turn's own terminal signal. */
  liveRequest?: LiveRequestAccounting | null;
}

/** Per-turn performance footer figures, measured by the backend at the phase
 *  boundaries of the turn's tool loop. Wall-clock buckets — never summed
 *  per-operation durations. */
export interface TurnPerformance {
  rounds: number;
  /** Wall-clock ms waiting on model inference across all steps:
   *  Σ (stepCompleted − stepStarted). Includes TTFT + decode; excludes tools. */
  modelWaitMs: number;
  /** Wall-clock ms of tool-execution batches (parallel-safe union). */
  toolPhaseMs: number;
  /** Mean TTFT across the steps that streamed a first token:
   *  Σ TTFT / steps-with-a-sample. This is the TURN's mean — never average it
   *  across turns; use the numerator and denominator below. */
  ttftMs?: number | null;
  /** Σ TTFT milliseconds over the steps that obtained a sample. Absent on
   *  turns recorded before the field existed. */
  ttftTotalMs?: number;
  /** How many steps obtained a first-token sample. Tokenless steps count for
   *  nothing, here and in the session aggregate. */
  ttftSamples?: number;
  /** Σ decodeMs across steps (runtime decode timing when reported,
   *  otherwise each step's firstToken → completed window). */
  decodeMs: number;
  /** Σ provider/runtime-authoritative output tokens across steps. */
  outputTokens: number;
}

/** One agent's contribution as the backend ledger reports it. `key` is a
 *  session id (the frontend resolves display labels); `temporary` marks a
 *  subagent worker. */
export interface ConsumerOccupancy {
  key: string;
  temporary: boolean;
  tokens: number;
}

/** Model-visible context composition: prepared request while generating,
 *  retained next-turn context after indexed-transcript completion.
 *  Estimates never replace authoritative provider/runtime totals. */
export interface ContextComposition {
  systemPromptTokens: number;
  toolsTokens: number;
  messagesTokens: number;
  source: "preparedRequest" | string;
}

/** Cumulative session-level model usage in the canonical normalized buckets
 *  (uncached input / output / cache read / cache write). Every provider class
 *  normalizes into the SAME buckets, so the cache-hit percentage is always
 *
 *      cacheRead / (uncachedInput + cacheRead + cacheWrite)
 *
 *  regardless of route switches. `cacheHitPercent` is omitted when no sample
 *  actually reported cache traffic — never the internal tool-loop
 *  cache-hits counter, which counts reused TOOL RESULTS. */
export interface SessionUsagePayload {
  /** Whole model prompt traffic: uncached + cache read + cache write. */
  inputTokens: number;
  outputTokens: number;
  uncachedInputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  cacheHitPercent?: number | null;
}

/** Which physical context system a surface is displaying. The backend is the
 *  authority; the frontend never reconstructs ownership from UI state. */
export type ContextScope = "agent" | "unified_pool" | "reserved_slot" | string;

/** Frontier Cache and Token Accounting Spec v0.2 §7 — provenance-tagged
 *  metric. `value: null` with a non-"unknown" status still means something
 *  specific (unsupported/missing/not_applicable) — never treat as zero. */
export interface TokenMetric {
  value: number | null;
  status:
    | "reported"
    | "derived"
    | "estimated"
    | "legacy"
    | "unsupported"
    | "missing"
    | "unknown"
    | "not_applicable";
  providerPath?: string | null;
  note?: string | null;
}

/** §8.5 — frontier-only session aggregate, separate from the all-route
 *  `current` counter above. Rebuilt from the in-process pass tail; the full
 *  historical projection lives in the per-session ledger (backend-only). */
export interface FrontierSessionTokenUsage {
  totalInputTokens: number;
  uncachedInputTokens: number;
  cachedInputTokens: number;
  cacheWriteTokens: number;
  unclassifiedInputTokens: number;
  toolUsePromptTokens: number;
  cacheWriteTokensByClass: Record<string, number>;
  totalOutputTokens: number;
  visibleOutputTokens: number;
  reasoningOutputTokens: number;
  toolCallOutputTokens: number;
  totalProcessedTokens: number;
  unattributedProcessedTokens: number;
  providerReportedProcessedTokens: number;
  estimatedProcessedTokens: number;
  providerPassCount: number;
  mixedPassCount: number;
  estimatedPassCount: number;
  missingPassCount: number;
  inconsistentPassCount: number;
}

/** §17.3 — session-level cost projection over finalized frontier passes.
 *  `selectedSource: "mixed"` means passes disagree on their cost source. */
export interface FrontierSessionCost {
  selectedCostUsd?: string | null;
  selectedSource: "provider_reported" | "calculated" | "mixed" | "none";
  providerReportedCostUsd?: string | null;
  calculatedInferenceCostUsd?: string | null;
  status: "complete" | "partial" | "unavailable";
  pricedPassCount: number;
  partialPassCount: number;
  unavailablePassCount: number;
  excludedCharges: string[];
}

export interface TokenCountPayload {
  current: number;
  max: number;
  context_size: number;
  frontier_cost_usd: number;
  /** Correlation for foreground run-owned listeners. */
  requestId?: string | null;
  sessionId?: string | null;
  /** Effective serialized-input pressure contract for the active request.
   * Omitted on legacy/status/terminal boundaries; consumers retain the last
   * measured value rather than treating omission as zero. */
  inputLimit?: number | null;
  triggerThreshold?: number | null;
  forcedThreshold?: number | null;
  liveRequestTokens?: number | null;
  /** Additive, optional (§19.1). Absent on per-token hot-path payloads
   *  ("not recomputed" — retain the last value, never treat as zero) and
   *  until at least one frontier pass has finalized. */
  frontier_token_usage?: FrontierSessionTokenUsage | null;
  frontier_cost?: FrontierSessionCost | null;
  /** The working request measured from the serialized transport body, beside
   *  the retained `context_size` above. Absent means "not recomputed" (the
   *  per-token hot path never re-measures a body) — retain the last value,
   *  never read absence as zero. Present with `active: false` is the explicit
   *  end-of-turn signal. */
  live_request?: LiveRequestAccounting | null;
  kvMode?: string | null;
  activeUnifiedContextUsage?: number | null;
  totalUnifiedContextCapacity?: number | null;
  /** Physical context scope of the surface this payload describes. */
  contextScope?: ContextScope | null;
  unifiedConsumers?: ConsumerOccupancy[] | null;
  slotConsumers?: ConsumerOccupancy[] | null;
  slotCapacity?: number | null;
  contextComposition?: ContextComposition | null;
  sessionUsage?: SessionUsagePayload | null;
}

/** What the provider must process on the next send. Reported alongside the
 *  retained context figure, never folded into it: one number cannot be both
 *  "what survives this turn" and "what the next request costs", and conflating
 *  them is what produced a meter that read 7% while the request was over the
 *  limit — and one that leapt to 80% and collapsed to 5% unexplained. */
export interface LiveRequestAccounting {
  /** False once the turn ends: the meter's return to the retained figure is a
   *  restoration, not a drop. */
  active: boolean;
  tokens: number;
  /** High-water mark for this turn, kept legible after a checkpoint collapses
   *  the workspace back down. */
  peakTokens: number;
  /** Working-request size either side of the most recent checkpoint, so a large
   *  drop can be labelled with its cause. */
  checkpointFrom?: number | null;
  checkpointTo?: number | null;
  /** Whether this turn's tool region remains in the next durable session
   *  context or is temporary workspace eligible for replacement. */
  continuityMode?: "fullTranscript" | "replaceTools" | string | null;
  /** Explicit mode-aware figures used by the context-pressure display. */
  projectedSessionTokens?: number | null;
  temporaryToolTokens?: number | null;
}

/** §8.4 — one logical frontier provider pass, keyed by `usageRecordId`, as
 *  emitted on `frontierUsageRecorded`. An estimated/incomplete record may be
 *  re-emitted with the same id when authoritative provider usage replaces it.
 *  Cost/billing fields are omitted here since no
 *  UI currently renders them (Logs/Runtime Doctor surfacing is unbuilt);
 *  add as needed once a consumer exists. */
export interface FrontierPassUsageSummary {
  usageRecordId: string;
  sessionId?: string | null;
  requestId: string;
  passIndex: number;
  providerId: string;
  apiFamily: string;
  requestedModelId: string;
  totalProcessedTokens: TokenMetric;
  /** Per-pass output breakdown. `totalOutputTokens` with status `reported` is
   *  the provider's own count for this pass — exact, and preferred over any
   *  client-side character estimate. */
  output?: {
    totalOutputTokens: TokenMetric;
    visibleOutputTokens: TokenMetric;
    reasoningOutputTokens: TokenMetric;
  };
  quality: "provider" | "mixed" | "estimated" | "missing" | "inconsistent";
  completionState:
    | "completed"
    | "cancelled_after_usage"
    | "failed_after_usage"
    | "cancelled_without_usage"
    | "failed_without_usage"
    | "estimated_without_usage"
    | "missing_usage";
  completedAt: string;
}

export interface InferenceTokenPayload {
  requestId: string;
  token: string;
  /**
   * `streamReset` is CONTROL state, not provider output: an empty-token
   * marker emitted when mid-stream transport recovery re-sends an abandoned
   * model pass. Every inference-token consumer must classify it explicitly —
   * it is listed in this union so new consumers meet it in type checks.
   */
  kind?: "content" | "reasoning" | "toolCall" | "streamReset" | string;
  /** Index of the model step this token belongs to (0-based, per turn).
   *  Lets the tracker segment decode windows per step so the tok/s
   *  denominator is the sum of step decode windows, never a whole-turn
   *  firstToken→lastToken span. Absent on toolCall and control events
   *  (`streamReset`), which are never model output. */
  step?: number | null;
  // Backend-owned per-run sequence (TIMELINE-ORDER-001) so the frontend can
  // order assistant text against tool lifecycle events from the same run.
  seq?: number;
}

export function isStreamResetToken(payload: InferenceTokenPayload): boolean {
  return payload.kind === "streamReset";
}

/** Post-response stream failures on BOTH supported transports. After bounded
 *  recovery is exhausted the failed pass has no streamReset event, so the UI
 *  must still discard its uncommitted content/reasoning before persisting. */
const MID_STREAM_TRANSPORT_STAGES: readonly string[] = [
  "subscription_stream_read",
  "subscription_stream_eof",
  "subscription_stream_idle",
  "chat_completion_stream_read",
  "chat_completion_stream_idle",
];

/** The typed protocol/safety failure for a provider pass that reused a
 *  terminal tool-call identity with different semantics. Its streamed
 *  (uncommitted) output is evidence only — the invalid pass must never be
 *  presented as a successful assistant answer. */
const TOOL_IDENTITY_GATE_STAGE = "post_pass_identity_check";
const TOOL_IDENTITY_GATE_SOURCE = "tool_identity_gate";

/** A typed failure whose abandoned pass must be rewound to the committed
 *  boundary: either a mid-stream transport interruption after the response
 *  had started with no user cancellation, or the post-pass tool-identity
 *  refusal {"failureSource":"tool_identity_gate"}. In both cases the
 *  renderer must rewind uncommitted stream state (content, reasoning, TTS)
 *  BEFORE any crash checkpoint or persistence runs — including the
 *  exhausted-recovery case, where no streamReset pseudo-token arrives. */
export function isMidStreamTransportFailurePayload(payload: InferenceErrorPayload): boolean {
  if (payload.locallyCancelled === true || payload.responseStarted !== true) {
    return false;
  }
  if (payload.failureSource === "transport") {
    return !!payload.failureStage && MID_STREAM_TRANSPORT_STAGES.includes(payload.failureStage);
  }
  if (payload.failureSource === TOOL_IDENTITY_GATE_SOURCE) {
    return payload.failureStage === TOOL_IDENTITY_GATE_STAGE;
  }
  return false;
}

/**
 * llama.cpp's own decode timings for the pass currently streaming.
 *
 * `predictedPerSecond` is measured by the runtime over its decode loop alone,
 * so it excludes prompt processing, tool execution and permission waits — the
 * things that made a client-side tokens/wall-clock figure read an order of
 * magnitude low. Local route only; no other provider reports it.
 */
export interface InferenceTimingsPayload {
  requestId: string;
  predictedN: number;
  predictedMs: number;
  predictedPerSecond: number;
}

export interface InferenceDonePayload {
  requestId: string;
  finishReason?: string | null;
  contentLength: number;
  reasoningLength: number;
  toolCallLength: number;
  maxTokens?: number | null;
  route: "local" | "frontier" | string;
  routeBinding: PrimaryAgentRouteBinding;
  /** §6.4 "Keep full tool transcript": the exact provider-native tool-call and
   *  tool-result messages this turn produced, captured at execution time.
   *  Absent whenever the setting is off (the default) or the turn ran no
   *  tools. */
  nativeToolTranscript?: ChatMessage[] | null;
  /** Per-turn performance footer figures (rounds / model / tools / TTFT).
   *  Backend-measured at tool-loop phase boundaries. */
  turnPerformance?: TurnPerformance | null;
}

/** Endpoint-free route identity persisted with authoritative plan authoring. */
export interface PrimaryAgentRouteBinding {
  routeKind: "local" | "frontier" | "subscription" | string;
  modelId: string;
  providerId?: string | null;
  localTemplateHash?: string | null;
}

export interface InferenceErrorPayload {
  requestId: string;
  error: string;
  code?: string | null;
  failureCode?: string | null;
  failureSource?: string | null;
  failureStage?: string | null;
  providerCode?: string | null;
  responseStarted?: boolean | null;
  lastReceivedEvent?: string | null;
  locallyCancelled?: boolean | null;
  httpStatus?: number | null;
  resetAt?: string | null;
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
  regenerate?: boolean,
): Promise<InferenceDonePayload> {
  // hostMessageId is the backend-owned correlation for the assistant chat
  // bubble this run's tool timeline renders inside; forwarded so every
  // tool/permission event the backend emits carries it.
  // sessionId binds an F3 Tier-3 plaintext grant to this exact request; when
  // absent, the backend always vaults secrets before the model sees them.
  // Do not attach an hour-long generation to a WebView JS callback. A reload
  // destroys that callback while Rust keeps processing tool/model turns,
  // causing Tauri's "Couldn't find callback id" warning. The command starts
  // backend-owned work and returns a handle immediately; only short status
  // invokes are tied to renderer callbacks.
  rememberDetachedGeneration({
    requestId,
    sessionId: sessionId ?? null,
    hostMessageId: hostMessageId ?? null,
    startedAt: Date.now(),
  });
  await invoke<string>(INFERENCE_COMMANDS.generateDetachedStart, {
    messages,
    params,
    requestId,
    hostMessageId,
    sessionId,
    interactionMode,
    regenerate,
  });
  for (;;) {
    const status = await invoke<
      | { state: "running" }
      | { state: "completed"; result: InferenceDonePayload }
      | { state: "failed"; error: unknown }
      | { state: "interrupted" }
      | { state: "unknown" }
    >(INFERENCE_COMMANDS.generateDetachedStatus, { requestId, sessionId: sessionId ?? null });
    if (status.state === "completed") {
      // A Main-chat turn still needs to persist its assistant message. Do not
      // discard the recovery handle until that save has actually succeeded:
      // a WebView reload between provider completion and session save must
      // still be able to retrieve the finished output from Rust.
      if (!sessionId || !hostMessageId) retireDetachedGenerationHandle(requestId);
      return status.result;
    }
    if (status.state === "failed") {
      if (!sessionId || !hostMessageId) retireDetachedGenerationHandle(requestId);
      throw status.error;
    }
    if (status.state === "unknown" || status.state === "interrupted") {
      throw new Error("The generation handle was lost after an application restart. Completed tool effects were not replayed; inspect the saved session before resuming.");
    }
    await new Promise<void>((resolve) => setTimeout(resolve, 400));
  }
}

export async function inferenceCancel(requestId: string, sessionId: string): Promise<boolean> {
  return invoke<boolean>(INFERENCE_COMMANDS.cancel, { requestId, sessionId });
}

/** Every in-flight generation, including lanes the chat Stop control cannot
 *  address (delegated runs). */
export async function inferenceActiveRuns(): Promise<ActiveInferenceRun[]> {
  return invoke<ActiveInferenceRun[]>(INFERENCE_COMMANDS.activeRuns);
}

/** Stops every run and releases every gate a stopped run could leave parked. */
export async function inferenceCancelAll(): Promise<string[]> {
  return invoke<string[]>(INFERENCE_COMMANDS.cancelAll);
}

export async function inferenceGetStatus(sessionId?: string): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.getStatus, {
    sessionId: sessionId ?? null,
  });
}

// Activate a connected ChatGPT Subscription model as the active chat route.
// Pass an empty modelId to use the subscription's default model.
export async function inferenceActivateSubscriptionModel(
  modelId: string,
  role?: "caveman" | "subagent" | "both",
  providerId = "chatgpt",
  // The session this model becomes the model for. Omitting it sets the default
  // a new session is seeded with, never another session's live binding.
  sessionId?: string | null,
): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.activateSubscriptionModel, {
    modelId,
    providerId,
    role: role ?? "both",
    sessionId: sessionId ?? undefined,
  });
}

// Activate a connected API-key frontier provider model as the active chat route.
export async function inferenceActivateFrontierModel(
  providerId: string,
  modelId: string,
  contextMax: number,
  role?: "caveman" | "subagent" | "both",
  sessionId?: string | null,
): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.activateFrontierModel, {
    providerId,
    modelId,
    contextMax,
    role: role ?? "both",
    sessionId: sessionId ?? undefined,
  });
}

// Drop any active frontier/subscription route so inference falls back to the
// local sidecar (used when selecting a local model).
export async function inferenceClearRoute(sessionId?: string | null): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.clearRoute, { sessionId: sessionId ?? undefined });
}

/** §12 — reload a session's durable model/reasoning bindings into the runtime.
 *
 * Called when a session is opened. A binding whose provider is gone is
 * preserved and reported unavailable rather than silently replaced. */
export async function inferenceRestoreSessionBindings(
  sessionId: string,
): Promise<InferenceStatus | null> {
  try {
    return await invoke<InferenceStatus>(INFERENCE_COMMANDS.restoreSessionBindings, { sessionId });
  } catch {
    // A session with no stored binding is the ordinary case, not a failure.
    return null;
  }
}

/** §5.1 — set one session's reasoning level for a role. */
export async function inferenceSetSessionReasoningEffort(
  sessionId: string,
  role: "caveman" | "subagent",
  effort: string | null,
  expectedModelKey?: string,
): Promise<void> {
  await invoke(INFERENCE_COMMANDS.setSessionReasoningEffort, { sessionId, role, effort, expectedModelKey });
}

/** Read the reasoning choice installed by the backend for the selected model.
 * This is a session-scoped read, not an extra preference write. */
export async function inferenceGetSessionReasoningEffort(
  sessionId: string | null,
  role: "caveman" | "subagent",
  expectedModelKey?: string,
): Promise<string> {
  return invoke<string>(INFERENCE_COMMANDS.getSessionReasoningEffort, { sessionId, role, expectedModelKey });
}

/** §7.4 unbind — drop one session's model selection.
 *
 * Distinct from eject and from provider disconnect: no server stops, no VRAM is
 * released, no credential is dropped. The session simply has no selection. */
export async function inferenceUnbindSessionModel(sessionId: string): Promise<InferenceStatus> {
  return invoke<InferenceStatus>(INFERENCE_COMMANDS.unbindSessionModel, { sessionId });
}

/** Chat Run Ownership §6.2 — what continuing under the current model will cost.
 *
 * Returns the loaded model's identity and whether the assembled payload will
 * trip compaction, so the model-change dialog can state that as fact instead of
 * hedging. Uses the same estimator as the live request path. */
export interface ModelChangePreflight {
  modelId: string;
  contextMax: number;
  projectedPayloadTokens: number;
  willCompact: boolean;
}

export async function inferenceModelChangePreflight(
  messages: unknown[],
  sessionId?: string | null,
): Promise<ModelChangePreflight | null> {
  try {
    return await invoke<ModelChangePreflight>(INFERENCE_COMMANDS.modelChangePreflight, {
      messages,
      sessionId: sessionId ?? undefined,
    });
  } catch (error) {
    // A preflight failure must not block a send the user has committed to. The
    // caller falls back to omitting the compaction line rather than guessing —
    // §6.2 forbids "may compact".
    console.warn("[inference] model-change preflight unavailable:", error);
    return null;
  }
}

/** §6 step 4 — drop a deleted session's accounting. `null` drops all of them
 * (conversation-scoped only; sub-agent/background accounting is untouched). */
export async function inferenceForgetSessionAccounting(
  sessionId: string | null,
): Promise<void> {
  try {
    await invoke<void>(INFERENCE_COMMANDS.forgetSessionAccounting, { sessionId });
  } catch (error) {
    console.warn("[inference] could not forget session accounting:", error);
  }
}

export async function inferenceRebaseTokenCounter(
  current: number,
  contextSize: number,
  /** Chat Run Ownership §3.6 — the context window `contextSize` was recorded
   * against. Pass the restoring session's own value; omit only when there is
   * nothing to restore (a reset to 0/0), where no ceiling is implied. Without
   * it the backend falls back to the currently-loaded model's window, which is
   * the wrong ceiling for a session recorded under a different model. */
  sessionContextMax?: number | null,
  /** §6 step 4 — whose counters these are. Accounting is per-session, so a
   * rebase has to name its target rather than landing on whichever session last
   * generated. */
  sessionId?: string | null,
): Promise<InferenceStatus> {
  try {
    return await invoke<InferenceStatus>(INFERENCE_COMMANDS.rebaseTokenCounter, {
      current,
      contextSize,
      sessionContextMax: sessionContextMax ?? null,
      sessionId: sessionId ?? null,
    });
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
  return listen<InferenceTokenPayload>(INFERENCE_EVENTS.token, (event) => {
    recordUiEventActivity("inferenceToken");
    handler(event.payload);
  });
}

export async function listenInferenceTimings(
  handler: (payload: InferenceTimingsPayload) => void,
): Promise<UnlistenFn> {
  return listen<InferenceTimingsPayload>(INFERENCE_EVENTS.timings, (event) => {
    recordUiEventActivity("inferenceTimings");
    handler(event.payload);
  });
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
  return listen<TokenCountPayload>(INFERENCE_EVENTS.tokenCount, (event) => {
    recordUiEventActivity("tokenCount");
    handler(event.payload);
  });
}

/** Frontier Cache and Token Accounting Spec v0.2 §19.2 — fires once per
 *  finalized frontier provider pass. No production listener wires this up
 *  yet; a Logs/Runtime Doctor consumer is unbuilt (Phase 5 UI scope). */
export async function listenFrontierUsageRecorded(
  handler: (payload: FrontierPassUsageSummary) => void,
): Promise<UnlistenFn> {
  return listen<FrontierPassUsageSummary>(INFERENCE_EVENTS.frontierUsageRecorded, (event) =>
    handler(event.payload),
  );
}
