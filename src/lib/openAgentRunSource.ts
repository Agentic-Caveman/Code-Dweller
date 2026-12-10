import { openUrlInSessionBrowser } from "./openSessionBrowserUrl";
import { type AgentRunSource } from "../ipc/agentRuns";
import { codeModeStoreForSessionId, findCodeModeStore } from "../stores/codeModeStore";
import { findChatHistoryStore } from "../stores/chatHistoryStore";
import { sessionWorkspaceStatus } from "../ipc/sessions";
import { parseSourceReference } from "./sourceReference";
import { ensureSessionWorkspaceCodeHydration } from "../hooks/useWorkspaceCodeHydration";
import { openPresentedDocumentArtifact } from "./presentedArtifactNavigation";
import { codeModeOpenUserCitation, codeModeWorkspaceFileSearch, type WorkspaceFileContent } from "../ipc/codeMode";
import { type TrackedFolderRecord } from "../ipc/trackedFolders";
import { describeError } from "./describeError";

/** Only an explicit absolute citation can select an added folder. Never search
 * by basename or match the suffix against unrelated user-approved folders. */
export function resolveTrackedCitationFolder(path: string, folders: TrackedFolderRecord[]): {
  folderId: string; relativePath: string;
} | null {
  const normalized = path.replace(/\\/g, "/");
  if (normalized.split("/").includes("..")) return null;
  const matching = folders.filter((folder) => {
    if (folder.availability !== "available") return false;
    const root = folder.canonicalPath.replace(/\\/g, "/").replace(/\/+$/, "");
    return normalized.toLowerCase().startsWith(root.toLowerCase() + "/");
  }).sort((left, right) => right.canonicalPath.length - left.canonicalPath.length);
  if (!matching.length) return null;
  if (matching.length > 1 && matching[0].canonicalPath.length === matching[1].canonicalPath.length) return null;
  const root = matching[0].canonicalPath.replace(/\\/g, "/").replace(/\/+$/, "");
  return { folderId: matching[0].id, relativePath: normalized.slice(root.length + 1) };
}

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

/** A legacy bare-filename citation cannot authorize a basename guess. Retry
 * only for a genuine missing file, against the same session's workspace
 * search, and only when the EXACT filename has one match. */
function isMissingWorkspaceFile(error: string | null | undefined): boolean {
  return Boolean(error && /\b(?:os error 2|ENOENT)\b|no such file or directory/i.test(error)
    && /read workspace file metadata|Cited path is unavailable|Read cited path metadata/i.test(error));
}

export function uniqueWorkspaceFilenameMatch(
  filename: string,
  files: ReadonlyArray<{ path: string }>,
): { path: string } | "ambiguous" | null {
  if (!filename || /[\\/]/.test(filename) || filename === "." || filename === "..") return null;
  const matches = files.filter((entry) => entry.path.replace(/\\/g, "/").split("/").pop()?.toLowerCase() === filename.toLowerCase());
  if (matches.length === 1) return matches[0];
  return matches.length > 1 ? "ambiguous" : null;
}

export async function openAgentRunSource(
  source: AgentRunSource,
  parentSessionId: string,
  workspaceRoot: string | null,
  openFileSurface: (sessionId: string) => void,
  options: { preferRawFile?: boolean } = {},
): Promise<void> {
  const parsedPath = source.sourcePath ? parseSourceReference(source.sourcePath, true) : null;
  const sourceUrl = source.sourceUrl ?? parsedPath?.url ?? null;
  if (sourceUrl) {
    await openUrlInSessionBrowser(sourceUrl, parentSessionId);
    return;
  }
  const rawPath = parsedPath?.path ?? source.sourcePath;
  if (!rawPath) return;
  // Session identity controls relative-path resolution and the Files pane,
  // not the human's filesystem authority.
  const ownerSessionId = parentSessionId;
  const codeMode = findCodeModeStore(parentSessionId) ?? codeModeStoreForSessionId(parentSessionId);
  let effectiveRoot = workspaceRoot ?? codeMode.getState().workspaceRoot;
  try {
    const status = await sessionWorkspaceStatus(parentSessionId);
    if (status.resolution === "assigned" && status.assignment) {
      effectiveRoot = status.assignment.effectiveRoot;
    } else if (status.resolution === "blocked" && !/^(?:[A-Za-z]:[\\/]|\/)/.test(rawPath)) {
      // A blocked authoritative assignment must not be projected back to the
      // persisted R root merely to make a source link clickable.
      return;
    }
  } catch {
    // Keep the existing UI fallback for non-Tauri/test surfaces; the backend
    // remains authoritative when the status IPC is available.
  }
  const normalized = rawPath.replace(/\\/g, "/");
  const lineStart = source.lineStart ?? parsedPath?.lineStart;
  const lineEnd = source.lineEnd ?? parsedPath?.lineEnd;
  // A model-produced document has a dedicated Artifacts presentation. Resolve
  // it before reading the citation so its existing user-facing Open action
  // cannot fail because the source viewer is temporarily unavailable.
  if (!options.preferRawFile && lineStart == null && lineEnd == null &&
      openPresentedDocumentArtifact(ownerSessionId, rawPath, effectiveRoot)) return;
  let externalPreview: WorkspaceFileContent | null = null;
  const rawArtifactInWorkspace = options.preferRawFile && relativeSourcePath(rawPath, effectiveRoot) !== normalized;
  if (!rawArtifactInWorkspace) {
    // The host resolves the exact path under OS permissions. A null response
    // means a directory was opened in the native file manager, not a blank file.
    try {
      try {
        externalPreview = await codeModeOpenUserCitation(normalized, parentSessionId);
      } catch (error) {
        // Historical bare filenames may recover only within the owning workspace,
        // and only for a missing path with a single exact basename match.
        if (/[\\/]/.test(normalized) || !isMissingWorkspaceFile(describeError(error))) throw error;
        const search = await codeModeWorkspaceFileSearch(normalized, ownerSessionId);
        const resolved = uniqueWorkspaceFilenameMatch(normalized, search.files);
        if (resolved === "ambiguous") throw new Error(`Ambiguous file citation "${normalized}". Multiple files in this workspace have that exact name; cite the complete project-relative path.`);
        if (!resolved) throw error;
        externalPreview = await codeModeOpenUserCitation(resolved.path, parentSessionId);
      }
      if (!externalPreview) return;
      if (!externalPreview.tooLarge && lineStart && lineStart > externalPreview.content.split(/\r\n|\r|\n/).length) {
        throw new Error(`Cited line ${lineStart} is past the end of this file (${externalPreview.content.split(/\r\n|\r|\n/).length} lines).`);
      }
    } catch (error) {
      codeMode.getState().showCitationError(normalized, describeError(error));
      codeMode.getState().requestCodeTabFocus();
      openFileSurface(ownerSessionId);
      return;
    }
  }
  const path = relativeSourcePath(rawPath, effectiveRoot);
  if (!externalPreview && !path) return;
  // Explicit line citations and Open-in-editor stay in the Files surface.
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
  if (externalPreview) codeMode.getState().selectCitationPreview(externalPreview, 0);
  else {
    await codeMode.getState().selectFile(path);
    // Older run transcripts can link `boot.rs` even though the actual file is
    // `src-tauri/src/boot.rs`. The backend's exact-root read failed; use its
    // existing session-authorized workspace search rather than probing other
    // projects or picking the first file with a matching name.
    if (isMissingWorkspaceFile(codeMode.getState().lastError) && !/[\\/]/.test(path)) {
      try {
        const search = await codeModeWorkspaceFileSearch(path, ownerSessionId);
        const resolved = uniqueWorkspaceFilenameMatch(path, search.files);
        if (resolved === "ambiguous") {
          codeMode.getState().showCitationError(path,
            `Ambiguous file citation "${path}". Multiple files in this workspace have that exact name; cite the complete project-relative path.`);
        } else if (resolved) {
          await codeMode.getState().selectFile(resolved.path);
        }
        // Zero exact matches: preserve the original file-not-found error.
      } catch (error) {
        codeMode.getState().showCitationError(path,
          `Could not resolve "${path}" in this session's workspace: ${describeError(error)}`);
      }
    }
  }
  if (lineStart !== undefined) {
    codeMode.getState().requestCodeLineFocus(lineStart);
  }
  codeMode.getState().requestCodeTabFocus();
  if (chatOwner) openFileSurface(ownerSessionId);
}
