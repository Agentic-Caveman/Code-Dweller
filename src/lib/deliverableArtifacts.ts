import { CITATION_BASE_ORIGIN } from "./sourceReference";

// Parse an implementation-summary markdown for file artifacts the model
// produced, so the Artifacts tab can surface and display them (PLAN-GATE-001,
// bug 7). The backend summary references the deliverable by absolute path
// (e.g. a "Final Deliverable Location" line); we extract those paths, keep the
// ones that are displayable text files, and expose the folder for reveal.

export interface DeliverableArtifact {
  /** Absolute path as written in the summary. */
  path: string;
  /** Basename for display. */
  filename: string;
  /** Lowercase extension without the dot (e.g. "md"). */
  ext: string;
}

// Text-ish extensions we can render inline in the viewport. Anything else is
// still listed (with a reveal-in-folder affordance) but not previewed.
const DISPLAYABLE_EXTS = new Set([
  "md", "markdown", "txt", "text", "json", "jsonc", "csv", "tsv", "yaml", "yml",
  "toml", "ini", "xml", "html", "htm", "css", "scss", "log", "rs", "ts", "tsx",
  "js", "jsx", "py", "go", "java", "c", "h", "cpp", "hpp", "cs", "rb", "php",
  "sh", "bash", "sql", "svg", "vue", "svelte",
]);

// Absolute Windows (X:\... or X:/...) or POSIX (/...) paths ending in a file
// extension. Windows accepts either separator: models write `E:/project/x.md`
// as readily as `E:\project\x.md`, and a parser that only knew one of them saw
// half the paths in an answer as ordinary prose.
// Path segments exclude whitespace and the shell/markdown delimiters that would
// never appear inside a real path, so backtick/paren wrapping is stripped.
const WINDOWS_PATH = /[A-Za-z]:[\\/](?:[^\\/\s<>"|?*`)\]]+[\\/])*[^\\/\s<>"|?*`)\]]+\.[A-Za-z0-9]+/g;
const POSIX_PATH = /(?:^|[\s(`["'])(\/(?:[^/\s<>"|?*`)\]]+\/)*[^/\s<>"|?*`)\]]+\.[A-Za-z0-9]+)/g;

function basename(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

function extOf(path: string): string {
  const name = basename(path);
  const dot = name.lastIndexOf(".");
  return dot >= 0 ? name.slice(dot + 1).toLowerCase() : "";
}

/**
 * One file, one identity, however the path was written.
 *
 * `E:\project\report.md` and `E:/project/report.md` are the same file, and the
 * two arrive from different places: the write tool reports the OS form, while
 * the model's prose uses whichever separator it felt like. Comparing the raw
 * strings makes a file the agent just created look like one it only mentioned.
 *
 * Drive-letter paths fold case too, because Windows does.
 */
export function pathIdentity(path: string): string {
  const normalized = path.trim().replace(/[\\/]+/g, "/");
  return /^[A-Za-z]:\//.test(normalized) ? normalized.toLowerCase() : normalized;
}

/** Never turn a model-provided relative path into a filesystem location.
 * Only the successful tool's absolute target can establish that location. */
export function absoluteArtifactPath(path: string): boolean {
  return /^(?:[A-Za-z]:[\\/]|\/)/.test(path);
}

/** A final-answer link such as `the_cave/report.md` can identify a file whose
 * successful write reported an absolute target. Require an exact path-segment
 * suffix, not just the basename, to avoid selecting an unrelated report. */
export function createdDeliverablesLinkedInAnswer(
  markdown: string | null | undefined,
  createdPaths: readonly string[],
): DeliverableArtifact[] {
  if (!markdown) return [];
  const paths = new Set<string>();
  for (const match of markdown.matchAll(/\]\(<?([^\s)<>]+)>?\)/g)) {
    const href = match[1].split(/[?#]/, 1)[0];
    let decoded = href;
    try { decoded = decodeURIComponent(href); } catch { continue; }
    if (decoded.startsWith("./")) decoded = decoded.slice(2);
    if (!decoded || decoded.startsWith("../") || decoded.includes("/../") || decoded.includes("\\..\\")) continue;
    paths.add(pathIdentity(decoded));
  }
  // Old secret scanning vaulted ordinary newly written paths in final-answer
  // links, sometimes recursively. The original link label still identifies a
  // document if and only if trusted write evidence matches it uniquely.
  for (const match of markdown.matchAll(BROKEN_VAULTED_LINK)) {
    const resolved = matchingCreatedDocument(match[1], createdPaths);
    if (resolved) paths.add(pathIdentity(resolved));
  }
  // A Code Dweller answer often lists documents as inline code rather than
  // Markdown links: "Created ... with: `combined.md`". A bare filename
  // is accepted only if exactly one trusted created-file receipt matches it.
  // Prose alone never supplies or authorizes a filesystem path.
  for (const match of markdown.matchAll(/\`([^\`\r\n]+\.[A-Za-z0-9_-]+)\`/g)) {
    const label = pathIdentity(match[1].replace(/^\.\//, ""));
    if (label.includes("..")) continue;
    const matches = createdPaths.filter((path) => absoluteArtifactPath(path) &&
      (pathIdentity(path) === label || pathIdentity(path).endsWith(`/${label}`)));
    if (matches.length === 1) paths.add(pathIdentity(matches[0]));
  }
  const out: DeliverableArtifact[] = [];
  for (const raw of createdPaths) {
    if (!absoluteArtifactPath(raw)) continue;
    const identity = pathIdentity(raw);
    if (![...paths].some((linked) => identity === linked || (!absoluteArtifactPath(linked) && identity.endsWith(`/${linked}`)))) continue;
    const artifact = deliverableFromPath(raw);
    if (artifact) out.push(artifact);
  }
  return out;
}

const BROKEN_VAULTED_LINK = /\[([^\]\r\n]+)\]\(\{\{secret:[^\r\n]*$/gm;

function matchingCreatedDocument(label: string, createdPaths: readonly string[]): string | null {
  const matches = createdPaths.filter((path) => {
    if (!absoluteArtifactPath(path)) return false;
    const artifact = deliverableFromPath(path);
    return artifact !== null && isDocumentDeliverable(artifact) &&
      artifact.filename.toLowerCase() === label.trim().toLowerCase();
  });
  return matches.length === 1 ? matches[0] : null;
}

/** Restore display-only links damaged by historical redaction, using trusted
 * successful writes. The persisted assistant transcript is never rewritten. */
export function repairVaultedDocumentLinksForDisplay(
  markdown: string,
  createdPaths: readonly string[],
): string {
  if (!markdown.includes("]({{secret:") || createdPaths.length === 0) return markdown;
  return markdown.replace(BROKEN_VAULTED_LINK, (original, label: string) => {
    const path = matchingCreatedDocument(label, createdPaths);
    return path ? `[${label}](${CITATION_BASE_ORIGIN}/${encodeURIComponent(path)})` : original;
  });
}

/**
 * A deliverable from a path the app already knows about — a tool's own report
 * of what it wrote, rather than a path scraped out of prose.
 *
 * Nothing to recognise here: the write happened, and the file exists. Returns
 * nothing only for a path with no extension, which cannot be displayed or
 * named sensibly.
 */
export function deliverableFromPath(path: string): DeliverableArtifact | null {
  const trimmed = path.trim();
  if (!trimmed) return null;
  const ext = extOf(trimmed);
  if (!ext) return null;
  return { path: trimmed, filename: basename(trimmed), ext };
}

/** True when the file can be previewed inline (vs. reveal-only). */
export function isDisplayableDeliverable(artifact: DeliverableArtifact): boolean {
  return DISPLAYABLE_EXTS.has(artifact.ext);
}

// A document someone asked for, as opposed to source code or data the work
// produced on its way. Only these may arrive without being handed over by name.
const DOCUMENT_EXTS = new Set(["md", "markdown", "txt", "text", "html", "htm", "csv", "tsv", "svg"]);

/** True when the file reads as a document (report, page, table), not code. */
export function isDocumentDeliverable(artifact: DeliverableArtifact): boolean {
  return DOCUMENT_EXTS.has(artifact.ext);
}

const HTML_EXTS = new Set(["html", "htm"]);

/** True when the deliverable is an HTML page that can render in the
 *  sandboxed artifact-preview window or the system browser. */
export function isHtmlDeliverable(artifact: DeliverableArtifact): boolean {
  return HTML_EXTS.has(artifact.ext);
}

/**
 * Extract deliverable file artifacts from a summary markdown. Deduplicates by
 * path, preserves first-seen order, and caps the list so a chatty summary that
 * name-drops many paths doesn't flood the tab.
 */
export function parseDeliverables(markdown: string | null | undefined, limit = 6): DeliverableArtifact[] {
  if (!markdown) return [];
  const seen = new Set<string>();
  const out: DeliverableArtifact[] = [];

  const push = (raw: string) => {
    const path = raw.trim().replace(/[.,;:]+$/, "");
    if (!path) return;
    const identity = pathIdentity(path);
    if (seen.has(identity)) return;
    const ext = extOf(path);
    if (!ext) return;
    seen.add(identity);
    out.push({ path, filename: basename(path), ext });
  };

  for (const match of markdown.matchAll(WINDOWS_PATH)) push(match[0]);
  for (const match of markdown.matchAll(POSIX_PATH)) push(match[1]);

  // Prefer displayable files first; keep reveal-only ones after, then cap.
  out.sort((a, b) => Number(isDisplayableDeliverable(b)) - Number(isDisplayableDeliverable(a)));
  return out.slice(0, limit);
}

/** The directory portion of a path (for reveal / display). */
export function dirOf(path: string): string {
  const idx = Math.max(path.lastIndexOf("\\"), path.lastIndexOf("/"));
  return idx > 0 ? path.slice(0, idx) : path;
}
