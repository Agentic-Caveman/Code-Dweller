import { invoke } from "../diagnostics/transitionInstrumentation";

/** Open (or refocus) the sandboxed artifact-preview window on an HTML deliverable. */
export async function artifactPreviewOpen(path: string): Promise<void> {
  await invoke("artifact_preview_open", { path });
}

/** Open an HTML deliverable with the system default browser. */
export async function artifactOpenExternal(path: string): Promise<void> {
  await invoke("artifact_open_external", { path });
}
