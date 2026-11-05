import { openSessionWorkspaceSurface } from "../stores/workspaceLayoutStore";
import { workstationPanelLabel } from "../stores/workstationSurfaceLabels";

/**
 * Opening a workspace surface, from anywhere.
 *
 * Lives outside `App.tsx` so a chat card can send the reader to the diff or
 * the file without importing the application shell it is rendered inside.
 */

/** Live Diff: every "take me to the changes" affordance routes through here. */
export function openLiveDiffSurface(sessionId: string): void {
  openSessionWorkspaceSurface(sessionId, {
    id: "diff",
    kind: "diff",
    title: workstationPanelLabel("diff"),
  });
}

/** Code: selecting a file opens the dedicated file viewer. */
export function openCodeSurface(sessionId: string): void {
  openSessionWorkspaceSurface(sessionId, {
    id: "files",
    kind: "files",
    title: workstationPanelLabel("files"),
  });
}
