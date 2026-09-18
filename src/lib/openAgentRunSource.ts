import { browserPaneNavigate, browserPaneNewTab, browserPaneState } from "../ipc/browserPane";
import type { AgentRunSource } from "../ipc/agentRuns";
import { openPanelDocked } from "../panels/panelController";
import { findCodeModeStore } from "../stores/codeModeStore";
import { parseSourceReference } from "./sourceReference";

function relativeSourcePath(sourcePath: string, workspaceRoot: string | null): string {
  const normalized = sourcePath.replace(/\\/g, "/");
  if (!workspaceRoot) return normalized;
  const root = workspaceRoot.replace(/\\/g, "/").replace(/\/$/, "");
  const lowerPath = normalized.toLowerCase();
  const lowerRoot = root.toLowerCase();
  if (lowerPath === lowerRoot) return "";
  if (lowerPath.startsWith(`${lowerRoot}/`)) return normalized.slice(root.length + 1);
  return normalized;
}

export async function openAgentRunSource(
  source: AgentRunSource,
  parentSessionId: string,
  workspaceRoot: string | null,
  openFileSurface: () => void,
): Promise<void> {
  const parsedPath = source.sourcePath ? parseSourceReference(source.sourcePath) : null;
  const sourceUrl = source.sourceUrl ?? parsedPath?.url ?? null;
  if (sourceUrl) {
    await openPanelDocked("browser", parentSessionId);
    const browser = await browserPaneState();
    const active = browser.tabs.find((tab) => tab.active) ?? browser.tabs[0];
    if (active) await browserPaneNavigate(active.id, sourceUrl);
    else await browserPaneNewTab(sourceUrl);
    return;
  }
  const rawPath = parsedPath?.path ?? source.sourcePath;
  if (!rawPath) return;
  // The run's parent session owns the surface this source opens in.
  const codeMode = findCodeModeStore(parentSessionId);
  if (!codeMode) return;
  const path = relativeSourcePath(rawPath, workspaceRoot ?? codeMode.getState().workspaceRoot);
  if (!path) return;
  openFileSurface();
  await codeMode.getState().selectFile(path);
  const lineStart = source.lineStart ?? parsedPath?.lineStart;
  if (lineStart !== undefined) {
    codeMode.getState().requestCodeLineFocus(lineStart);
  }
  codeMode.getState().requestCodeTabFocus();
}
