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
      // SEC-PERSIST-001 (Phase 4): a typed persistence review is resolved through
      // the broker; clear its card on the broker's resolution event.
      event.type === "persistenceResolved" ||
      event.type === "permissionTimedOut") &&
    typeof event.requestId === "string"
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
  const summaryParts = [kindLabel];
  if (name) summaryParts.push(name);
  if (trigger) summaryParts.push(`trigger: ${trigger}`);
  return {
    type: "permissionRequested",
    requestId: event.requestId as string,
    actionType: "action:host-persistence",
    actionClass: "action:host-persistence",
    description: `Host persistence: ${kindLabel}`,
    origin: text(event.origin),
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
      await hostPersistenceResolve(requestId, decision !== "deny");
      set((state) => ({ requests: removeRequest(state.requests, requestId) }));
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
