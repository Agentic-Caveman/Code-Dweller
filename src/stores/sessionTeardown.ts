import {
  findChatHistoryStore,
  resetChatHistoryStoreState,
  unregisterChatHistoryStore,
} from "./chatHistoryStore";
import { useActiveModelStore } from "./activeModelStore";
import { agentRunsFor, useAgentRunStore } from "./agentRunStore";
import { useAutonomousModeStore } from "./autonomousModeStore";
import { forgetCodeModeSession, registeredCodeModeSessionIds } from "./codeModeStore";
import { useComposerDraftStore } from "./composerDraftStore";
import { useInferenceStreamStore } from "./inferenceStreamStore";
import { useLiveGenerationMetricsStore } from "./liveGenerationMetricsStore";
import { usePermissionStore } from "./permissionStore";
import { usePlanArtifactStore } from "./planArtifactStore";
import { useSessionAttentionStore } from "./sessionAttentionStore";
import { useSessionRuntimeStore } from "./sessionRuntimeStore";
import { useSessionUiStore } from "./sessionUiStore";
import { useSurfaceFocusStore } from "./surfaceFocusStore";
import { useWorkspaceLayoutStore, WORKSTATION_LAYOUT_ID } from "./workspaceLayoutStore";
import { useWorkspaceDisclosureStore } from "./workspaceDisclosureStore";
import { isIncognitoSessionId } from "../lib/incognitoSession";
import { codeModeReleaseWorkspaceWatch } from "../ipc/codeMode";

/**
 * Forget everything the frontend holds for a session that no longer exists.
 *
 * Deleting a session used to reset only the store that happened to execute the
 * command. If session A's surface deleted session B, B's own store kept B's
 * messages and kept its registry entry, so `openSessionStore(B)` saw a
 * populated store, skipped the backend load and handed back the deleted
 * session. Every other session-keyed subsystem kept its bucket too.
 *
 * Teardown is therefore a property of the session, not of whoever asked. It
 * runs after the backend delete succeeds and is safe to call for a session the
 * frontend never opened.
 */
export function forgetSessionEverywhere(sessionId: string): void {
  const normalized = sessionId.trim();
  if (!normalized) return;

  // A parent owns its delegated-run frontend runtimes. The durable run records
  // remain recoverable with a soft-deleted parent, but no hidden worker surface
  // or live frontend bucket should survive while that parent is gone.
  const childRunIds = agentRunsFor(useAgentRunStore.getState(), normalized)
    .map((session) => session.sessionId)
    .filter((runId) => runId !== normalized);
  for (const runId of childRunIds) forgetSessionEverywhere(runId);

  // The session's own store: clear it, then take it out of the registry so a
  // later lookup reports "unknown" rather than returning a deleted session.
  const store = findChatHistoryStore(normalized);
  if (store) resetChatHistoryStoreState(store);
  unregisterChatHistoryStore(normalized);

  // Session-keyed subsystems. Several of these already had a forget/reset and
  // simply were never called.
  usePlanArtifactStore.getState().forgetSession(normalized);
  useAutonomousModeStore.getState().forgetSession(normalized);
  useActiveModelStore.getState().forgetSession(normalized);
  useInferenceStreamStore.getState().resetSession(normalized);
  useLiveGenerationMetricsStore.getState().forgetSession(normalized);
  useSessionRuntimeStore.getState().resetSession(normalized);
  useAgentRunStore.getState().forgetSession(normalized);
  usePermissionStore.getState().forgetSession(normalized);
  useSessionUiStore.getState().forgetSession(normalized);
  useSessionAttentionStore.getState().forgetSession(normalized);
  useWorkspaceLayoutStore.getState().forgetSession(normalized);
  useWorkspaceDisclosureStore.getState().forgetSession(normalized);
  useComposerDraftStore.getState().clearDraft(normalized);
  void codeModeReleaseWorkspaceWatch(normalized).catch(() => undefined);
  forgetCodeModeSession(normalized);

  // Any surface still routed at it now shows nothing rather than a session the
  // backend no longer has.
  const routing = useSurfaceFocusStore.getState();
  for (const [surfaceId, routed] of Object.entries(routing.sessionBySurface)) {
    if (routed !== normalized) continue;
    // surface-1 remains a real blank presentation target for the app lifetime.
    // Every other routed surface disappears when its session disappears, so
    // retire the logical surface rather than leaving an invisible null slot.
    if (surfaceId === "surface-1") routing.setSurfaceSession(surfaceId, null);
    else routing.releaseSurface(surfaceId);
  }
}

function isPersistentSessionKey(value: string | null | undefined): value is string {
  const normalized = value?.trim();
  return Boolean(
    normalized
      && normalized !== "__new__"
      && normalized !== WORKSTATION_LAYOUT_ID
      && !normalized.includes("unscoped")
      && !isIncognitoSessionId(normalized),
  );
}

/**
 * Forget every persisted-session bucket held anywhere in the frontend.
 *
 * Delete-all used to enumerate only ChatHistoryStore registrations. That is
 * not an inventory of session-owned state: attention, workspace, metrics and
 * other keyed registries can legitimately know a session that was never opened
 * as chat in this process. Build the union from every keyed owner instead.
 * Unscoped/blank/incognito runtimes are deliberately preserved because the
 * durable Sessions command does not delete them.
 */
export function forgetAllSessions(): void {
  const ids = new Set<string>();
  const add = (values: Iterable<string | null | undefined>) => {
    for (const value of values) {
      if (isPersistentSessionKey(value)) ids.add(value.trim());
    }
  };

  add(Object.keys(useActiveModelStore.getState().bySession));
  add(Object.keys(useAgentRunStore.getState().rostersBySession));
  add(Object.keys(useAutonomousModeStore.getState().bySession));
  add(Object.keys(useAutonomousModeStore.getState().loadedSessions));
  add(Object.keys(useComposerDraftStore.getState().drafts));
  add(Object.keys(useInferenceStreamStore.getState().runsBySession));
  add(Object.keys(useLiveGenerationMetricsStore.getState().bySession));
  add(Object.keys(usePermissionStore.getState().requestsBySession));
  add(Object.keys(usePermissionStore.getState().sessionStandingBySession));
  add(Object.keys(usePlanArtifactStore.getState().activeProjectionBySession));
  add(Object.values(usePlanArtifactStore.getState().projections).map((projection) => projection.current?.sessionId));
  add(Object.keys(useSessionAttentionStore.getState().recordsBySession));
  add(Object.keys(useSessionRuntimeStore.getState().bySession));
  add(Object.keys(useSessionUiStore.getState().sessionStates));
  add(Object.keys(useWorkspaceLayoutStore.getState().layoutsBySession));
  add(Object.values(useSurfaceFocusStore.getState().sessionBySurface));
  add(registeredCodeModeSessionIds());

  for (const sessionId of ids) forgetSessionEverywhere(sessionId);
}
