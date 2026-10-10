import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  permissionGetState,
  permissionRevokeStanding,
  permissionRevokeSessionStanding,
  permissionRespond,
  type PermissionDecision,
  type PermissionRequestInput,
  type PermissionSecurityState,
  type PermissionStandingEntry,
  type PermissionSessionStandingEntry,
} from "../ipc/permissions";
import type { ToolTargetView } from "../lib/toolTimeline";
import { hostPersistenceListPending, hostPersistenceResolve } from "../ipc/hostPersistence";

export interface PermissionRequestEvent extends ExecutionEvent, PermissionRequestInput {
  type: "permissionRequested";
  requestId: string;
  sessionId?: string | null;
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
  // The concrete action this prompt is asking about ("Read AGENTS.md", "Run
  // cargo test"), present-tense because the call has not run yet.
  actionLabel?: string;
  // What a standing grant on this call would actually cover, from the same
  // backend projection the Settings list renders. `label` is null when the
  // boundary has no registry identity. `command`/`cwd` are present only for
  // command-scoped run_command grants, which do NOT grant the whole capability.
  standingGrant?: {
    label?: string | null;
    command?: string | null;
    cwd?: string | null;
  };
  agentIntent?: string;
  agentIntentSource?: string;
  agentIntentText?: string;
  agentIntentAvailable?: boolean;
  appAssessmentText?: string;
  policyDecision?: string;
  protectedBoundary?: boolean;
  riskScope?: string;
  requestedGrantScope?: string;
  // The widest grant this prompt may produce. "session" (a vaulted-credential
  // spend) hides the Standing Permission option; the backend never stores one
  // for such a prompt regardless.
  grantScopeCeiling?: "session";
  fallbackUsed?: boolean;
  fallbackReason?: string;
  classifierTraceRef?: string;
  correlationIds?: Record<string, unknown>;
  reason?: string;
  targetView?: ToolTargetView;
  hostRequestId?: string;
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
  // B2: present only when the prompt belongs to a delegated run session. The
  // backend stamps the run's display name and its parent (CAVEMAN) session so
  // the prompt can be surfaced globally and labeled without a second source
  // of truth. Ownership stays with `sessionId` (the run session) - approvals
  // resolve against the run session, never the parent.
  runDisplayName?: string;
  parentSessionId?: string;
  // SEC-PERSIST-001 (Phase 4): set when an approval of this persistence review
  // failed (broker execution returned ok:false, or the resolve invoke threw).
  // Presence keeps the card on screen with a visible failure instead of letting
  // the disappearance read as success; the backend keeps the request pending so
  // the same card can be retried.
  resolveError?: string;
}

interface PermissionStore {
  requests: PermissionRequestEvent[];
  /** Drop everything held for a session the backend no longer has. */
  forgetSession: (sessionId: string) => void;
  requestsBySession: Record<string, PermissionRequestEvent[]>;
  security: PermissionSecurityState | null;
  standing: Record<string, PermissionStandingEntry>;
  sessionStandingBySession: Record<string, PermissionSessionStandingEntry[]>;
  initialize: (sessionId?: string | null) => Promise<void>;
  enqueueRequest: (request: PermissionRequestEvent) => void;
  respond: (requestId: string, decision: PermissionDecision, context?: string) => Promise<void>;
  revokeStanding: (actionType: string) => Promise<void>;
  revokeSessionStanding: (grantKey: string, sessionId: string) => Promise<void>;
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
    sessionId: typeof event.sessionId === "string" ? event.sessionId : null,
    hostRequestId: typeof event.hostRequestId === "string" ? event.hostRequestId : undefined,
    toolCallId: typeof event.toolCallId === "string" ? event.toolCallId : undefined,
    actionType: "host_persistence",
    actionClass: "host_persistence",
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

const UNSCOPED_PERMISSION_SESSION = "\u0000unscoped";
const EMPTY_PERMISSION_REQUESTS: PermissionRequestEvent[] = [];

function sessionKey(sessionId: string | null | undefined): string {
  const normalized = typeof sessionId === "string" ? sessionId.trim() : "";
  return normalized || UNSCOPED_PERMISSION_SESSION;
}

function requestSessionId(request: PermissionRequestEvent): string | null {
  const sessionId = typeof request.sessionId === "string" ? request.sessionId.trim() : "";
  return sessionId || null;
}

function removeRequestFromOwnerBucket(
  buckets: Record<string, PermissionRequestEvent[]>,
  requestId: string,
  sessionId: string | null | undefined,
): Record<string, PermissionRequestEvent[]> {
  const key = sessionKey(sessionId);
  return { ...buckets, [key]: removeRequest(buckets[key] ?? [], requestId) };
}

let subscribedUnlisten: (() => void) | null = null;

export const usePermissionStore = create<PermissionStore>((set, get) => ({
  requests: [],
  requestsBySession: {},

  forgetSession: (sessionId) =>
    set((state) => {
      const requestsBySession = { ...state.requestsBySession };
      const sessionStandingBySession = { ...state.sessionStandingBySession };
      delete requestsBySession[sessionId];
      delete sessionStandingBySession[sessionId];
      return { requestsBySession, sessionStandingBySession };
    }),
  security: null,
  standing: {},
  sessionStandingBySession: {},

  initialize: async (sessionId) => {
    const ownerSessionId = sessionId?.trim() || null;
    const snapshot = await permissionGetState(ownerSessionId);
    // Security posture and standing grants are app-wide policy; the session's
    // own standing grants are stored under the session that asked for them.
    set((state) => ({
      security: snapshot.security,
      standing: snapshot.standing,
      sessionStandingBySession: {
        ...state.sessionStandingBySession,
        [sessionKey(ownerSessionId)]: snapshot.sessionStanding,
      },
    }));
    if (ownerSessionId) {
      for (const pending of snapshot.pending) {
        get().enqueueRequest({
          type: "permissionRequested",
          requestId: pending.requestId,
          sessionId: pending.sessionId ?? ownerSessionId,
          actionType: pending.actionType,
          description: pending.description,
        });
      }
      const pendingPersistence = await hostPersistenceListPending(ownerSessionId).catch(() => []);
      for (const pending of pendingPersistence) {
        get().enqueueRequest(
          toPersistenceReviewRequest({
            type: "persistenceRequested",
            requestId: pending.requestId,
            sessionId: pending.sessionId ?? ownerSessionId,
            kind: pending.kind,
            kindLabel: pending.kind,
            name: pending.name,
            target: pending.command,
            trigger: pending.trigger,
            location: pending.location,
            justification: pending.justification,
            origin: pending.origin,
          }),
        );
      }
    }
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
          set((state) => {
            const key = sessionKey(typeof event.sessionId === "string" ? event.sessionId : null);
            const next = setResolveError(
              state.requestsBySession[key] ?? state.requests,
              event.requestId,
              describeResolvedEventFailure(event),
            );
            return {
              requestsBySession: { ...state.requestsBySession, [key]: next },
              requests: false
                ? next
                : state.requests,
            };
          });
        } else {
          set((state) => ({
            requestsBySession: removeRequestFromOwnerBucket(
              state.requestsBySession,
              event.requestId,
              typeof event.sessionId === "string" ? event.sessionId : null,
            ),
            requests: removeRequest(state.requests, event.requestId),
          }));
        }
        return;
      }
      if (isPermissionResolutionEvent(event)) {
        set((state) => ({
          requestsBySession: removeRequestFromOwnerBucket(
            state.requestsBySession,
            event.requestId,
            typeof event.sessionId === "string" ? event.sessionId : null,
          ),
          requests: removeRequest(state.requests, event.requestId),
        }));
      }
    });
  },

  enqueueRequest: (request) => {
    set((state) => {
      const key = sessionKey(requestSessionId(request));
      const current = state.requestsBySession[key] ?? [];
      if (current.some((existing) => existing.requestId === request.requestId)) return state;
      const nextRequests = [...current, request];
      return {
        requestsBySession: { ...state.requestsBySession, [key]: nextRequests },
        requests: false
          ? nextRequests
          : state.requests,
      };
    });
  },

  respond: async (requestId, decision, context) => {
    // SEC-PERSIST-001 (Phase 4): a persistence review resolves through the broker
    // (the trusted approval channel that establishes UserApprovedBroker and runs
    // the broker-owned executor), never the generic permission-decision path. Any
    // non-deny choice is an approval.
    const state = get();
    const active = state.requests.find((request) => request.requestId === requestId)
      ?? Object.values(state.requestsBySession)
        .flat()
        .find((request) => request.requestId === requestId);
    if (!active) return;
    const ownerSessionId = requestSessionId(active);
    if (active?.persistenceReview) {
      // Clear any prior failure while this attempt is in flight.
      set((current) => ({
        requestsBySession: {
          ...current.requestsBySession,
          [sessionKey(ownerSessionId)]: setResolveError(
            current.requestsBySession[sessionKey(ownerSessionId)] ?? [],
            requestId,
            undefined,
          ),
        },
        requests: setResolveError(current.requests, requestId, undefined),
      }));
      try {
        const result = await hostPersistenceResolve(requestId, decision !== "deny", ownerSessionId);
        if (!result.approved || result.ok) {
          // Denied, or approved-and-executed successfully: the review is settled.
          set((current) => ({
            requestsBySession: removeRequestFromOwnerBucket(
              current.requestsBySession,
              requestId,
              ownerSessionId,
            ),
            requests: removeRequest(current.requests, requestId),
          }));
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
    const result = await permissionRespond({
      requestId,
      decision,
      context: context || null,
      sessionId: ownerSessionId,
    });
    if (!result.success) return;
    set((current) => ({
      requestsBySession: removeRequestFromOwnerBucket(
        current.requestsBySession,
        requestId,
        ownerSessionId,
      ),
      requests: removeRequest(current.requests, requestId),
    }));
    const snapshot = await permissionGetState(null).catch(() => null);
    if (snapshot) set({ security: snapshot.security, standing: snapshot.standing });
  },

  revokeStanding: async (actionType) => {
    await permissionRevokeStanding(actionType);
    const snapshot = await permissionGetState(null).catch(() => null);
    if (snapshot) set({ security: snapshot.security, standing: snapshot.standing });
  },

  revokeSessionStanding: async (grantKey, sessionId) => {
    const ownerSessionId = sessionId.trim() || null;
    if (!ownerSessionId) return;
    await permissionRevokeSessionStanding(grantKey, ownerSessionId);
    const snapshot = await permissionGetState(ownerSessionId).catch(() => null);
    if (!snapshot) return;
    set((state) => ({
      security: snapshot.security,
      standing: snapshot.standing,
      sessionStandingBySession: {
        ...state.sessionStandingBySession,
        [sessionKey(ownerSessionId)]: snapshot.sessionStanding,
      },
    }));
  },

  dismiss: (requestId) => set((state) => {
    const active = state.requests.find((request) => request.requestId === requestId)
      ?? Object.values(state.requestsBySession)
        .flat()
        .find((request) => request.requestId === requestId);
    return {
      requestsBySession: removeRequestFromOwnerBucket(
        state.requestsBySession,
        requestId,
        active ? requestSessionId(active) : null,
      ),
      requests: removeRequest(state.requests, requestId),
    };
  }) }));

export function ensurePermissionSubscription(sessionId?: string | null) {
  void usePermissionStore.getState().initialize(sessionId).catch(() => undefined);
}

export function permissionRequestsForSession(
  state: Pick<PermissionStore, "requestsBySession">,
  sessionId: string | null | undefined,
): PermissionRequestEvent[] {
  return state.requestsBySession[sessionKey(sessionId)] ?? EMPTY_PERMISSION_REQUESTS;
}

/**
 * B2: prompts raised by delegated runs, excluding the on-screen session's own
 * (those render in context). One entry per pending prompt - the actionable
 * surface - labeled with the run's display name and routable to its surface.
 * Derived from the same pending-permission state the in-context prompt uses;
 * no polling, no second source of truth.
 */
export function globalRunPermissionPrompts(
  state: Pick<PermissionStore, "requestsBySession">,
  onScreenSessionId: string | null | undefined,
  sessionsWithMountedPrompt: ReadonlySet<string> = new Set(),
): PermissionRequestEvent[] {
  const active = sessionKey(onScreenSessionId);
  const prompts: PermissionRequestEvent[] = [];
  for (const [key, requests] of Object.entries(state.requestsBySession)) {
    if (
      key === active
      || key === UNSCOPED_PERMISSION_SESSION
      || sessionsWithMountedPrompt.has(key)
    ) continue;
    for (const request of requests) {
      if (request.runDisplayName && request.parentSessionId) prompts.push(request);
    }
  }
  return prompts;
}


if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    subscribedUnlisten?.();
  });
}
