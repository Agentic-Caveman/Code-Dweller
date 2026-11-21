import {
  codeModeReadUserCitationFile,
  codeModeReadWorkspaceFile,
  codeModeWorkspaceAbsolutePath,
  codeModeWorkspaceFileSearch,
} from "../ipc/codeMode";
import { parseSourceReference } from "./sourceReference";
import { uniqueWorkspaceFilenameMatch } from "./openAgentRunSource";

export interface AuthorizedSourcePath {
  relative: string;
  absolute: string;
  additional?: boolean;
}

/** Resolve a model-authored citation against the reading session, never a
 * global project picker. An abbreviated filename must have one exact match.
 * The backend reader validates existence and containment before exposing the
 * path for an OS-level action. */
export async function authorizedSourcePath(
  citation: string,
  sessionId: string,
): Promise<AuthorizedSourcePath> {
  const parsed = parseSourceReference(citation);
  if (!parsed?.path) throw new Error("This reference is not a project file.");
  const raw = parsed.path;
  if (/^(?:[a-z]:[\\/]|\\\\|\/)/i.test(raw)) {
    // Explicit absolute citations are clicked by the user. The host verifies
    // the originating transcript and user-viewing roots, without checking or
    // granting the citing agent's execution capabilities.
    await codeModeReadUserCitationFile(raw, sessionId);
    return { relative: raw, absolute: raw, additional: true };
  }
  let relative = raw.replace(/\\/g, "/");
  try {
    await codeModeReadWorkspaceFile(relative, sessionId);
  } catch (error) {
    if (relative.includes("/") || !/\b(?:os error 2|ENOENT)\b|no such file or directory/i.test(String(error))) {
      throw error;
    }
    const result = await codeModeWorkspaceFileSearch(relative, sessionId);
    const match = uniqueWorkspaceFilenameMatch(relative, result.files);
    if (match === "ambiguous") throw new Error(`More than one file is named "${relative}". Use a complete project-relative path.`);
    if (!match) throw new Error(`File not found in this workspace: ${relative}`);
    relative = match.path;
    await codeModeReadWorkspaceFile(relative, sessionId);
  }
  const absolute = await codeModeWorkspaceAbsolutePath(relative, sessionId);
  return { relative, absolute };
}
