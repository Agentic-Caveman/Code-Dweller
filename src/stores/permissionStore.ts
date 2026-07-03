import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  permissionGetState,
  permissionRevokeStanding,
  permissionRespond,
  type PermissionDecision,
  type PermissionRequestInput,
  type PermissionSecurityState,
  type PermissionStandingEntry,
} from "../ipc/permissions";
import type { ToolTargetView } from "../lib/toolTimeline";
import { hostPersistenceResolve } from "../ipc/hostPersistence";

export interface PermissionRequestEvent extends ExecutionEvent, PermissionRequestInput {
  type: "permissionRequested";
  requestId: string;
  permissionId?: string;
  actionClass?: string;
  // SEC-ORIGIN-001: provenance of the request — a user gesture vs an agent path
  // (e.g. "user-ui", "user-approved-broker", "agent-subprocess",
  // "autonomous-preapproved"). Carried on the prompt for display/audit.
  origin?: string;
  toolName?: string;
  toolCallId?: string;
  userFacingTitle?: string;
  userFacingRisk?: string;
  agentIntent?: string;
  agentIntentSource?: string;
  agentIntentText?: string;
  agentIntentAvailable?: boolean;
  appAssessmentText?: string;
  policyDecision?: string;
  protectedBoundary?: boolean;
  riskScope?: string;
  requestedGrantScope?: string;
  fallbackUsed?: boolean;
  fallbackReason?: string;
  classifierTraceRef?: string;
  correlationIds?: Record<string, unknown>;
  reason?: string;
  targetView?: ToolTargetView;
  hostRequestId?: string;
  taskId?: string;
  hostMessageId?: string;
  suggestionPayload?: {
    suggest: boolean;
    actionType: string;
  };
  // SEC-PERSIST-001 (Phase 4): set when this card is a typed host-persistence
  // review surfaced from the broker (not an ordinary tool-permission prompt).
  // Approve/deny then routes to the broker (`host_persistence_resolve`) rather
  // than the generic permission-decision channel.
  persistenceReview?: boolean;
  // SEC-PERSIST-001 (Phase 4): set when an approval of this persistence review
  // failed (broker execution returned ok:false, or the resolve invoke threw).
  // Presence keeps the card on screen with a visible failure instead of letting
  // the disappearance read as success; the backend keeps the request pending so
  // the same card can be retried.
  resolveError?: string;
}

interface PermissionStore {
  requests: PermissionRequestEvent[];
  security: PermissionSecurityState | null;
  standing: Record<string, PermissionStandingEntry>;
  initialize: () => Promise<void>;
  enqueueRequest: (request: PermissionRequestEvent) => void;
  respond: (requestId: string, decision: PermissionDecision, context?: string) => Promise<void>;
  revokeStanding: (actionType: string) => Promise<void>;
  dismiss: (requestId: string) => void;
}

function isPermissionRequestEvent(event: ExecutionEvent): event is PermissionRequestEvent {
  return (
    event.type === "permissionRequested" &&
    typeof event.requestId === "string" &&
    typeof event.actionType === "string" &&
    typeof event.description === "string"
  );
}

function isPermissionResolutionEvent(event: ExecutionEvent): event is ExecutionEvent & { requestId: string } {
  return (
    (event.type === "permissionGranted" ||
      event.type === "permissionDenied" ||
      // PERM-AWAIT-001: a paused tool-call prompt can also be resolved by the
      // backend itself (user decision, timeout, or generation cancel). Clear the
      // prompt on those resolutions so it never lingers on screen.
      event.type === "permissionResolved" ||
      event.type === "permissionTimedOut") &&
    typeof event.requestId === "string"
  );
}

/// SEC-PERSIST-001 (Phase 4): the broker's resolution event for a typed
/// persistence review. Unlike ordinary permission resolutions this is NOT an
/// unconditional card removal: a *failed* broker execution keeps the card on
/// screen (with a visible failure) so it never reads as a silent success.
function isPersistenceResolvedEvent(
  event: ExecutionEvent,
): event is ExecutionEvent & { requestId: string } {
  return event.type === "persistenceResolved" && typeof event.requestId === "string";
}

/// True when a resolved broker event reports an approved-but-failed execution.
function isPersistenceResolvedFailure(event: ExecutionEvent): boolean {
  return event.approved === true && event.result === "failed";
}

/// Human-readable failure text from a resolved broker event.
function describeResolvedEventFailure(event: ExecutionEvent): string {
  const reason = typeof event.failureReason === "string" ? event.failureReason.trim() : "";
  return reason.length > 0
    ? `Persistence execution failed: ${reason}`
    : "Persistence execution failed. The request is still pending — you can retry.";
}

/// Failure text from a direct `hostPersistenceResolve` result (ok:false).
function describeResolveFailure(result: { detail?: string }): string {
  const detail = typeof result.detail === "string" ? result.detail.trim() : "";
  return detail.length > 0
    ? `Persistence execution failed: ${detail}`
    : "Persistence execution failed. The request is still pending — you can retry.";
}

/// Failure text from a thrown/rejected `hostPersistenceResolve` invoke.
function describeResolveError(error: unknown): string {
  let message: string;
  if (typeof error === "string") {
    message = error;
  } else if (error instanceof Error) {
    message = error.message;
  } else {
    try {
      message = JSON.stringify(error);
    } catch {
      message = String(error);
    }
  }
  return `Could not complete the persistence approval: ${message}`;
}

/// Set (or clear) the failure message on a specific persistence review card.
function setResolveError(
  requests: PermissionRequestEvent[],
  requestId: string,
  message: string | undefined,
) {
  return requests.map((request) =>
    request.requestId === requestId ? { ...request, resolveError: message } : request,
  );
}

/// SEC-PERSIST-001 (Phase 4): a host-persistence broker request that is awaiting
/// explicit user review (denied/blocked records are audit-only and not actioned
/// here). Only these become user-facing review cards.
export function isPersistencePendingReviewEvent(event: ExecutionEvent): boolean {
  return (
    event.type === "persistenceRequested" &&
    typeof event.requestId === "string" &&
    (event.disposition === "pending_user_review" || event.decision === "escalated")
  );
}

/// Map a broker `persistenceRequested` event into the shared permission-prompt
/// shape so the existing review UI shows the persistence kind and details and can
/// approve/deny it. The `persistenceReview` flag routes the decision to the broker.
export function toPersistenceReviewRequest(event: ExecutionEvent): PermissionRequestEvent {
  const text = (value: unknown): string | undefined =>
    typeof value === "string" && value.trim().length > 0 ? value.trim() : undefined;
  const kindLabel = text(event.kindLabel) ?? text(event.kind) ?? "host persistence";
  const name = text(event.name);
  const command = text(event.target);
  const trigger = text(event.trigger);
  const location = text(event.location);
  const origin = text(event.origin);
  const summaryParts = [kindLabel];
  if (name) summaryParts.push(name);
  if (trigger) summaryParts.push(`trigger: ${trigger}`);
  if (origin) summaryParts.push(`origin: ${origin}`);
  return {
    type: "permissionRequested",
    requestId: event.requestId as string,
    actionType: "action:host-persistence",
    actionClass: "action:host-persistence",
    description: `Host persistence: ${kindLabel}`,
    userFacingTitle: `Host persistence — ${kindLabel}`,
    userFacingRisk:
      "Recommended: review — this changes how the machine starts or runs programs automatically.",
    reason:
      text(event.reason) ??
      text(event.justification) ??
      "Persistence routed to the typed broker for explicit review.",
    targetView: {
      summary: summaryParts.join(" · "),
      commandPreview: command,
      path: location,
    },
    persistenceReview: true,
  };
}

function removeRequest(requests: PermissionRequestEvent[], requestId: string) {
  return requests.filter((request) => request.requestId !== requestId);
}

let subscribedUnlisten: (() => void) | null = null;

export const usePermissionStore = create<PermissionStore>((set, get) => ({
  requests: [],
  security: null,
  standing: {},

  initialize: async () => {
    const snapshot = await permissionGetState();
    set({ security: snapshot.security, standing: snapshot.standing });
    if (subscribedUnlisten) return;
    subscribedUnlisten = await listenExecutionEvents((event) => {
      if (isPermissionRequestEvent(event)) {
        get().enqueueRequest(event);
        return;
      }
      if (isPersistencePendingReviewEvent(event)) {
        get().enqueueRequest(toPersistenceReviewRequest(event));
        return;
      }
      if (isPersistenceResolvedEvent(event)) {
        // Success or denial settles the card; an approved-but-failed execution
        // keeps the card and surfaces the failure so it never looks successful.
        if (isPersistenceResolvedFailure(event)) {
          set((state) => ({
            requests: setResolveError(state.requests, event.requestId, describeResolvedEventFailure(event)),
          }));
        } else {
          set((state) => ({ requests: removeRequest(state.requests, event.requestId) }));
        }
        return;
      }
      if (isPermissionResolutionEvent(event)) {
        set((state) => ({ requests: removeRequest(state.requests, event.requestId) }));
      }
    });
  },

  enqueueRequest: (request) => {
    set((state) => {
      if (state.requests.some((existing) => existing.requestId === request.requestId)) return state;
      return { requests: [...state.requests, request] };
    });
  },

  respond: async (requestId, decision, context) => {
    // SEC-PERSIST-001 (Phase 4): a persistence review resolves through the broker
    // (the trusted approval channel that establishes UserApprovedBroker and runs
    // the broker-owned executor), never the generic permission-decision path. Any
    // non-deny choice is an approval.
    const active = get().requests.find((request) => request.requestId === requestId);
    if (active?.persistenceReview) {
      // Clear any prior failure while this attempt is in flight.
      set((state) => ({ requests: setResolveError(state.requests, requestId, undefined) }));
      try {
        const result = await hostPersistenceResolve(requestId, decision !== "deny");
        if (!result.approved || result.ok) {
          // Denied, or approved-and-executed successfully: the review is settled.
          set((state) => ({ requests: removeRequest(state.requests, requestId) }));
        } else {
          // Approved but the broker-owned execution failed: keep the card visible
          // with the failure detail; the backend left the request pending so the
          // same card can be retried. Never remove it as if it succeeded.
          set((state) => ({
            requests: setResolveError(state.requests, requestId, describeResolveFailure(result)),
          }));
        }
      } catch (error) {
        // A thrown/rejected invoke (transport error, or the request no longer
        // exists) must not silently stall or look like success.
        set((state) => ({
          requests: setResolveError(state.requests, requestId, describeResolveError(error)),
        }));
      }
      return;
    }
    await permissionRespond({ requestId, decision, context: context || null });
    set((state) => ({ requests: removeRequest(state.requests, requestId) }));
    const snapshot = await permissionGetState().catch(() => null);
    if (snapshot) set({ security: snapshot.security, standing: snapshot.standing });
  },

  revokeStanding: async (actionType) => {
    await permissionRevokeStanding(actionType);
    const snapshot = await permissionGetState().catch(() => null);
    if (snapshot) set({ security: snapshot.security, standing: snapshot.standing });
  },

  dismiss: (requestId) => set((state) => ({ requests: removeRequest(state.requests, requestId) })) }));

export function ensurePermissionSubscription() {
  void usePermissionStore.getState().initialize().catch(() => undefined);
}


if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    subscribedUnlisten?.();
  });
}
