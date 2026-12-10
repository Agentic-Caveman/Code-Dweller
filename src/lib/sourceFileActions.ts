import {
  codeModeResolveUserCitationPath,
  codeModeWorkspaceFileSearch,
} from "../ipc/codeMode";
import { parseSourceReference } from "./sourceReference";
import { uniqueWorkspaceFilenameMatch } from "./openAgentRunSource";
import { describeError } from "./describeError";

export interface AuthorizedSourcePath {
  relative: string;
  absolute: string;
  additional?: boolean;
}

/** Resolve a model-authored citation against the reading session, never a
 * global project picker. An abbreviated filename must have one exact match.
 * The user-only backend resolves the exact path without reading its contents
 * or granting the agent authority. */
export async function authorizedSourcePath(
  citation: string,
  sessionId: string,
): Promise<AuthorizedSourcePath> {
  const parsed = parseSourceReference(citation, true);
  if (!parsed?.path) throw new Error("This reference is not a local path.");
  const raw = parsed.path;
  if (/^(?:[a-z]:[\\/]|\\\\|\/)/i.test(raw)) {
    const absolute = await codeModeResolveUserCitationPath(raw, sessionId);
    return { relative: raw, absolute, additional: true };
  }
  let relative = raw.replace(/\\/g, "/");
  try {
    const absolute = await codeModeResolveUserCitationPath(relative, sessionId);
    return { relative, absolute };
  } catch (error) {
    if (relative.includes("/") || !/\b(?:os error 2|ENOENT)\b|no such file or directory/i.test(describeError(error))) {
      throw error;
    }
    const result = await codeModeWorkspaceFileSearch(relative, sessionId);
    const match = uniqueWorkspaceFilenameMatch(relative, result.files);
    if (match === "ambiguous") throw new Error(`More than one file is named "${relative}". Use a complete project-relative path.`);
    if (!match) throw new Error(`File not found in this workspace: ${relative}`);
    relative = match.path;
    const absolute = await codeModeResolveUserCitationPath(relative, sessionId);
    return { relative, absolute };
  }
}
