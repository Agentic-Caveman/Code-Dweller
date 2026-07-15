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

// Absolute Windows (X:\...) or POSIX (/...) paths ending in a file extension.
// Path segments exclude whitespace and the shell/markdown delimiters that would
// never appear inside a real path, so backtick/paren wrapping is stripped.
const WINDOWS_PATH = /[A-Za-z]:\\(?:[^\\/\s<>"|?*`)\]]+[\\/])*[^\\/\s<>"|?*`)\]]+\.[A-Za-z0-9]+/g;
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

/** True when the file can be previewed inline (vs. reveal-only). */
export function isDisplayableDeliverable(artifact: DeliverableArtifact): boolean {
  return DISPLAYABLE_EXTS.has(artifact.ext);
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
    if (!path || seen.has(path)) return;
    const ext = extOf(path);
    if (!ext) return;
    seen.add(path);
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
