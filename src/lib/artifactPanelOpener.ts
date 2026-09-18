import { openPanelDocked } from "../panels/panelController";
import { planProjectionForSession, usePlanArtifactStore } from "../stores/planArtifactStore";
import { sessionUiSnapshotForSession, useSessionUiStore } from "../stores/sessionUiStore";
import { sessionWorkspaceHasSurface } from "../stores/workspaceLayoutStore";

/**
 * When the Artifacts panel shows itself.
 *
 * Two things bring it in. A file the agent both created and then handed over by
 * name is arriving, so the panel arrives with it; a plan parked for a decision
 * is waiting on the user, so it arrives too. Everything else is listed and
 * waits to be clicked — the panel appearing should always mean something
 * happened, or it becomes noise the user learns to dismiss.
 *
 * It watches every session rather than a flat "current plan". Those flat fields
 * stopped being written when plans became per-session projections, so this was
 * watching state nothing updated; and opening the panel without naming an owner
 * meant a background session could open whichever session's panel happened to
 * be projected. Each session's arrival opens that session's panel.
 */
let subscribed = false;

interface SessionArtifactMark {
  nonce: number;
  status: string | null;
}

/** Whether this session already has Artifacts visible in its own UI. Docked
 * Artifacts is workspace-hosted, so the workspace tree is authoritative there;
 * a detached Artifacts window remains represented by this session's UI state. */
export function artifactPanelAlreadyVisible(sessionId: string): boolean {
  if (sessionWorkspaceHasSurface(sessionId, "artifacts")) {
    return true;
  }
  return sessionUiSnapshotForSession(useSessionUiStore.getState(), sessionId).panels.artifacts.mode === "detached";
}

export function ensureArtifactPanelOpener(): void {
  if (subscribed) return;
  subscribed = true;

  const marks = new Map<string, SessionArtifactMark>();

  const markFor = (sessionId: string): SessionArtifactMark =>
    marks.get(sessionId) ?? { nonce: 0, status: null };

  usePlanArtifactStore.subscribe((state) => {
    for (const sessionId of Object.keys(state.activeProjectionBySession)) {
      const projection = planProjectionForSession(state, sessionId);
      const previous = markFor(sessionId);
      const status = projection.current?.status ?? null;
      const parked = status === "awaiting_acceptance" && previous.status !== "awaiting_acceptance";
      const focused = projection.artifactFocusNonce !== previous.nonce;
      marks.set(sessionId, { nonce: projection.artifactFocusNonce, status });
      if (!parked && !focused) continue;
      // Already on screen: bringing it in again would only restart the
      // animation over content the user is reading.
      if (artifactPanelAlreadyVisible(sessionId)) continue;
      void openPanelDocked("artifacts", sessionId).catch(() => undefined);
    }
  });
}
