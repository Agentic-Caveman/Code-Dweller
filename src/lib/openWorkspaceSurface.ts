import { openSessionWorkspaceSurface } from "../stores/workspaceLayoutStore";
import { workstationPanelLabel } from "../stores/workstationSurfaceLabels";
import { codeModeStoreForSessionId } from "../stores/codeModeStore";
import type { DiffReviewTarget } from "./diffReview";

/**
 * Opening a workspace surface, from anywhere.
 *
 * Lives outside `App.tsx` so a chat card can send the reader to the diff or
 * the file without importing the application shell it is rendered inside.
 */

/** Live Diff: every "take me to the changes" affordance routes through here. */
export function openLiveDiffSurface(sessionId: string, target?: DiffReviewTarget): void {
  if (target) codeModeStoreForSessionId(sessionId).getState().reviewChanges(target);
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
