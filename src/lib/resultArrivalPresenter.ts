import { openPanelDocked } from "../panels/panelController";
import { planProjectionForSession, usePlanArtifactStore } from "../stores/planArtifactStore";
import { sessionUiSnapshotForSession, useSessionUiStore } from "../stores/sessionUiStore";
import { sessionWorkspaceHasSurface } from "../stores/workspaceLayoutStore";
import { focusedSessionId, useSurfaceFocusStore } from "../stores/surfaceFocusStore";
import { isHtmlDeliverable, pathIdentity } from "./deliverableArtifacts";
import { requestBrowserLocalOpen } from "./browserLocalOpen";

type ArrivalKind = "result" | "artifacts";

let subscribed = false;
const pendingArrivals = new Map<string, ArrivalKind>();
const unsubscribers: Array<() => void> = [];

interface SessionArtifactMark {
  nonce: number;
  status: string | null;
}

function activeResultFor(sessionId: string) {
  const projection = planProjectionForSession(usePlanArtifactStore.getState(), sessionId);
  const key = projection.activeArtifactKey;
  if (!key?.startsWith("file:")) return null;
  const path = key.slice("file:".length);
  const identity = pathIdentity(path);
  return projection.deliverables.find((artifact) => pathIdentity(artifact.path) === identity) ?? null;
}

/** Whether Artifacts is already visible for this session. */
export function artifactPanelAlreadyVisible(sessionId: string): boolean {
  if (sessionWorkspaceHasSurface(sessionId, "artifacts")) return true;
  return sessionUiSnapshotForSession(useSessionUiStore.getState(), sessionId).panels.artifacts.mode === "detached";
}

export function hasPendingArtifactArrival(sessionId: string | null): boolean {
  return Boolean(sessionId && pendingArrivals.has(sessionId));
}

export function resetResultArrivalPresenterForTests(): void {
  pendingArrivals.clear();
  subscribed = false;
  unsubscribers.splice(0).forEach((unsubscribe) => unsubscribe());
}

async function presentNow(sessionId: string, kind: ArrivalKind): Promise<void> {
  if (kind === "result") {
    const artifact = activeResultFor(sessionId);
    if (artifact && isHtmlDeliverable(artifact)) {
      requestBrowserLocalOpen(artifact.path, sessionId, true);
      await openPanelDocked("browser", sessionId).catch(() => undefined);
      return;
    }
  }
  if (!artifactPanelAlreadyVisible(sessionId)) {
    await openPanelDocked("artifacts", sessionId).catch(() => undefined);
  }
}

function arrive(sessionId: string, kind: ArrivalKind): void {
  if (focusedSessionId() !== sessionId) {
    // A plan waiting for a decision outranks passive result presentation.
    const previous = pendingArrivals.get(sessionId);
    pendingArrivals.set(sessionId, previous === "artifacts" ? previous : kind);
    return;
  }
  pendingArrivals.delete(sessionId);
  void presentNow(sessionId, kind);
}

/**
 * One application-level arrival hook for completed results.
 *
 * The artifact store owns durable result identity. This presenter owns only the
 * ephemeral "what should the user see now?" decision:
 *   HTML result -> internal Browser
 *   other result / parked plan -> Artifacts
 */
export function ensureResultArrivalPresenter(): void {
  if (subscribed) return;
  subscribed = true;

  const marks = new Map<string, SessionArtifactMark>();
  const markFor = (sessionId: string): SessionArtifactMark =>
    marks.get(sessionId) ?? { nonce: 0, status: null };

  unsubscribers.push(usePlanArtifactStore.subscribe((state) => {
    for (const sessionId of Object.keys(state.activeProjectionBySession)) {
      const projection = planProjectionForSession(state, sessionId);
      const previous = markFor(sessionId);
      const status = projection.current?.status ?? null;
      const parked = status === "awaiting_acceptance" && previous.status !== "awaiting_acceptance";
      const focused = projection.artifactFocusNonce !== previous.nonce;
      marks.set(sessionId, { nonce: projection.artifactFocusNonce, status });
      if (parked) arrive(sessionId, "artifacts");
      else if (focused) arrive(sessionId, "result");
    }
  }));

  unsubscribers.push(useSurfaceFocusStore.subscribe(() => {
    const sessionId = focusedSessionId();
    if (!sessionId) return;
    const kind = pendingArrivals.get(sessionId);
    if (kind) arrive(sessionId, kind);
  }));
}
