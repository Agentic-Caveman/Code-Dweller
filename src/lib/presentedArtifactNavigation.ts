import { absoluteArtifactPath, isDocumentDeliverable, pathIdentity, type DeliverableArtifact } from "./deliverableArtifacts";
import { planProjectionForSession, usePlanArtifactStore } from "../stores/planArtifactStore";
import { openSessionWorkspaceSurface } from "../stores/workspaceLayoutStore";

/** A link alone is not an artifact. Only a document already registered in the
 * owning session's Artifacts projection may route to its rendered preview.
 * Resolve relative links against that session's project, never a focused
 * global workspace. Without a project, accept only an unambiguous exact
 * path-segment suffix among that session's registered deliverables. */
export function findPresentedDocumentArtifact(
  sessionId: string,
  linkPath: string,
  workspaceRoot: string | null,
): DeliverableArtifact | null {
  const raw = linkPath.trim().replace(/\\/g, "/").replace(/^\.\//, "");
  if (!raw) return null;
  const absolute = absoluteArtifactPath(raw);
  if (!absolute && raw.split("/").some((part) => part === ".." || part === "." || !part)) return null;

  const projection = planProjectionForSession(usePlanArtifactStore.getState(), sessionId);
  const exact = pathIdentity(raw);
  const inProject = !absolute && workspaceRoot
    ? pathIdentity(`${workspaceRoot.replace(/[\\/]+$/, "")}/${raw}`)
    : null;
  const matches = projection.deliverables.filter((artifact) => {
    if (!isDocumentDeliverable(artifact) || !absoluteArtifactPath(artifact.path)) return false;
    const registered = pathIdentity(artifact.path);
    if (registered === exact || (inProject !== null && registered === inProject)) return true;
    return !absolute && !workspaceRoot && registered.endsWith(`/${exact}`);
  });
  return matches.length === 1 ? matches[0] : null;
}

/** Re-selects even a previously closed tab, and focuses the session's existing
 * Artifacts surface without opening a second Files viewer. */
export function openPresentedDocumentArtifact(
  sessionId: string,
  linkPath: string,
  workspaceRoot: string | null,
): boolean {
  const artifact = findPresentedDocumentArtifact(sessionId, linkPath, workspaceRoot);
  if (!artifact) return false;
  usePlanArtifactStore.getState().reopenArtifact(sessionId, `file:${artifact.path}`);
  openSessionWorkspaceSurface(sessionId, { id: "artifacts", kind: "artifacts", title: "Artifacts" });
  return true;
}
