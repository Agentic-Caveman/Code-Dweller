import { codeModeReadOutputArtifact } from "../ipc/codeMode";
import type { CompletedArtifactMessage } from "../stores/planArtifactStore";
import { isDocumentDeliverable, deliverableFromPath, pathIdentity } from "./deliverableArtifacts";

/** A successful shell operation may create a document by redirecting stdout.
 * The tool timeline stores its executed command and actual cwd, but no
 * write_file event exists in that route. Never treat command text alone as
 * successful creation: confirm each candidate through the backend's
 * session-scoped, containment-enforced artifact reader before publishing. */
export function stdoutRedirectTargets(command: string): string[] {
  const results: string[] = [];
  let quoted: "'" | '"' | null = null;
  for (let i = 0; i < command.length; i += 1) {
    const char = command[i];
    if (quoted) {
      if (char === quoted) quoted = null;
      else if (char === "\\" && quoted === '"') i += 1;
      continue;
    }
    if (char === "'" || char === '"') { quoted = char; continue; }
    if (char !== ">" || (i > 0 && /[0-9>&]/.test(command[i - 1]))) continue;
    if (command[i + 1] === ">") i += 1;
    while (command[i + 1] === " " || command[i + 1] === "\t") i += 1;
    let path = "";
    const delim = command[i + 1] === "'" || command[i + 1] === '"' ? command[++i] : null;
    while (i + 1 < command.length) {
      const next = command[i + 1];
      if (delim ? next === delim : /[\s;&|<>]/.test(next)) break;
      path += next;
      i += 1;
    }
    if (delim && command[i + 1] === delim) i += 1;
    if (path && /^[a-zA-Z0-9_.\/-]+$/.test(path) &&
        !path.split(/[\\/]/).includes("..") &&
        !path.startsWith("/") && !/^[a-zA-Z]:/.test(path) &&
        isDocumentDeliverable(deliverableFromPath(path) ?? { path: "", filename: "", ext: "" })) {
      results.push(path);
    }
  }
  return results;
}

const MAX_CANDIDATES = 16;

/** Verified shell-produced documents for one completed session. The exact
 * output file must still exist and be authorized to this session by Rust.
 * A summary's arbitrary file mentions cannot create a candidate. */
export async function verifiedCompletedShellDocuments(
  sessionId: string,
  messages: readonly CompletedArtifactMessage[],
  workspaceRoot: string | null,
  answer?: string,
): Promise<string[]> {
  if (!workspaceRoot) return [];
  const root = pathIdentity(workspaceRoot).replace(/\/+$/, "");
  const candidates = new Map<string, string>();
  for (const message of messages) {
    if (message.role !== "assistant" || message.status !== "ready") continue;
    for (const item of message.toolTimeline?.items ?? []) {
      if (item.kind !== "toolGroup") continue;
      for (const tool of item.tools) {
        if (tool.status !== "success" || tool.toolName !== "run_command") continue;
        const cwd = tool.target.cwd?.replace(/\\/g, "/").replace(/\/+$/, "");
        const identity = pathIdentity(cwd ?? "");
        if (!cwd || (identity !== root && !identity.startsWith(root + "/"))) continue;
        const command = tool.target.commandPreview ?? "";
        for (const relative of stdoutRedirectTargets(command)) {
          const target = cwd + "/" + relative.replace(/\\/g, "/");
          if (candidates.size >= MAX_CANDIDATES) break;
          candidates.set(pathIdentity(target), target);
        }
      }
    }
  }
  const verified: string[] = [];
  for (const path of candidates.values()) {
    try {
      await codeModeReadOutputArtifact(path, sessionId);
      verified.push(path);
    } catch {
      // Missing/unauthorized outputs are not evidence. Never bypass Rust's
      // session-owned root containment to make a broken link appear to work.
    }
  }
  // The durable timeline intentionally keeps only a 200-character command
  // preview. A multi-command shell write can therefore end its preview in
  // the middle of the SECOND document's redirect; later siblings are lost.
  // Resolve the filenames the completed answer actually hands over only
  // inside the unambiguous directory of a backend-verified redirected file.
  // This is document discovery, NOT authority derived from model prose:
  // every candidate must independently pass Rust's session-scoped reader.
  const directories = [...new Set(verified.map((path) => pathIdentity(path).slice(0, pathIdentity(path).lastIndexOf("/"))))];
  if (answer && directories.length === 1) {
    const directory = verified[0].replace(/\\/g, "/").slice(0, verified[0].replace(/\\/g, "/").lastIndexOf("/"));
    const names = new Set<string>();
    for (const match of answer.matchAll(/`([^`\r\n]+)`/g)) {
      const name = match[1].trim().replace(/\\/g, "/");
      if (!/^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}\.[a-zA-Z0-9]{1,12}$/.test(name)) continue;
      const artifact = deliverableFromPath(name);
      if (artifact && isDocumentDeliverable(artifact)) names.add(name);
    }
    for (const name of names) {
      if (verified.length >= MAX_CANDIDATES) break;
      const target = directory + "/" + name;
      if (verified.some((path) => pathIdentity(path) === pathIdentity(target))) continue;
      try {
        await codeModeReadOutputArtifact(target, sessionId);
        verified.push(target);
      } catch { /* Not actually present or not authorized; never present it. */ }
    }
  }
  return verified;
}
