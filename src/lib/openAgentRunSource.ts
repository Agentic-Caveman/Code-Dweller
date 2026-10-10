import { browserPaneNavigate, browserPaneNewTab, browserPaneState } from "../ipc/browserPane";
import { listAgentRuns, type AgentRunSource } from "../ipc/agentRuns";
import { openPanelDocked } from "../panels/panelController";
import { codeModeStoreForSessionId, findCodeModeStore } from "../stores/codeModeStore";
import { findChatHistoryStore } from "../stores/chatHistoryStore";
import { sessionWorkspaceStatus } from "../ipc/sessions";
import { parseSourceReference } from "./sourceReference";
import { ensureSessionWorkspaceCodeHydration } from "../hooks/useWorkspaceCodeHydration";
import { openPresentedDocumentArtifact } from "./presentedArtifactNavigation";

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
  openFileSurface: (sessionId: string) => void,
  options: { preferRawFile?: boolean } = {},
): Promise<void> {
  const parsedPath = source.sourcePath ? parseSourceReference(source.sourcePath) : null;
  const sourceUrl = source.sourceUrl ?? parsedPath?.url ?? null;
  if (sourceUrl) {
    await openPanelDocked("browser", parentSessionId);
    const browser = await browserPaneState(parentSessionId);
    const active = browser.tabs.find((tab) => tab.active) ?? browser.tabs[0];
    if (active) await browserPaneNavigate(parentSessionId, active.id, sourceUrl);
    else await browserPaneNewTab(parentSessionId, sourceUrl);
    return;
  }
  const rawPath = parsedPath?.path ?? source.sourcePath;
  if (!rawPath) return;
  // Relative citations belong to the session that cited them.
  let ownerSessionId = parentSessionId;
  let codeMode = findCodeModeStore(parentSessionId);
  if (!codeMode) return;
  let effectiveRoot = workspaceRoot ?? codeMode.getState().workspaceRoot;
  try {
    const status = await sessionWorkspaceStatus(parentSessionId);
    if (status.resolution === "assigned" && status.assignment) {
      effectiveRoot = status.assignment.effectiveRoot;
    } else if (status.resolution === "blocked") {
      // A blocked authoritative assignment must not be projected back to the
      // persisted R root merely to make a source link clickable.
      return;
    }
  } catch {
    // Keep the existing UI fallback for non-Tauri/test surfaces; the backend
    // remains authoritative when the status IPC is available.
  }
  const normalized = rawPath.replace(/\\/g, "/");
  if (/^(?:[A-Za-z]:\/|\/)/.test(normalized) && relativeSourcePath(rawPath, effectiveRoot) === normalized) {
    // An explicit absolute citation can belong to a private worker. Resolve
    // only against this parent's durable runs and their authoritative roots.
    const runs = await listAgentRuns(parentSessionId);
    const matches = (await Promise.all(runs.map(async (run) => {
      const status = await sessionWorkspaceStatus(run.sessionId).catch(() => null);
      if (status?.resolution !== "assigned" || !status.assignment) return null;
      const root = status.assignment.effectiveRoot;
      return relativeSourcePath(rawPath, root) !== normalized ? { sessionId: run.sessionId, root } : null;
    }))).filter((match) => match !== null);
    if (matches.length === 1) {
      ownerSessionId = matches[0].sessionId;
      effectiveRoot = matches[0].root;
      codeMode = codeModeStoreForSessionId(ownerSessionId);
    }
  }
  const path = relativeSourcePath(rawPath, effectiveRoot);
  if (!path) return;
  const lineStart = source.lineStart ?? parsedPath?.lineStart;
  const lineEnd = source.lineEnd ?? parsedPath?.lineEnd;
  // Chat and artifact markdown both use this entry point. A produced report
  // belongs in the session's rendered Artifacts tab, not in the source editor.
  // Explicit line citations and the card's Open-in-editor action still use Files.
  if (!options.preferRawFile && lineStart == null && lineEnd == null &&
      openPresentedDocumentArtifact(ownerSessionId, rawPath, effectiveRoot)) return;
  // A newly opened Files surface hydrates its selected workspace on mount.
  // That load can reset activeFilePath, so opening the panel BEFORE selecting
  // the citation makes the first click show "No file selected". Join the
  // same session-owned hydration first; mounting Files then sees it complete.
  const chatOwner = findChatHistoryStore(ownerSessionId)?.getState();
  if (chatOwner) {
    await ensureSessionWorkspaceCodeHydration(
      ownerSessionId,
      chatOwner.workspaceRoot ?? null,
      chatOwner.activeTakeoverRunId ?? null,
      codeMode,
    );
  } else {
    // Worker source links may not have a renderer chat store. Preserve their
    // existing owner-root routing instead of guessing a replacement picker root.
    openFileSurface(ownerSessionId);
  }
  await codeMode.getState().selectFile(path);
  if (lineStart !== undefined) {
    codeMode.getState().requestCodeLineFocus(lineStart);
  }
  codeMode.getState().requestCodeTabFocus();
  if (chatOwner) openFileSurface(ownerSessionId);
}
