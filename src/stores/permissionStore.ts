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
