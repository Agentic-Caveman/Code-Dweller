import { parseSourceReference, type SourceReference } from "./sourceReference";

/** Resolve a citation relative to the document that contains it, not to the
 * active workspace root. The renderer uses this only for navigation: the Code
 * viewer still performs the authoritative session/workspace read check. */
export function resolveArtifactCitation(href: string, documentPath: string): SourceReference | null {
  const reference = parseSourceReference(href, true);
  if (!reference || reference.url) return reference;
  if (!reference.path) return null;

  const raw = reference.path.replace(/\\/g, "/");
  if (/^[A-Za-z]:\//.test(raw) || raw.startsWith("/")) return { ...reference, path: raw };

  const document = documentPath.replace(/\\/g, "/");
  const drive = /^([A-Za-z]:)\/(.*)$/.exec(document);
  const posix = !drive && document.startsWith("/");
  if (!drive && !posix) return null;
  const parts = (drive ? drive[2] : document.slice(1)).split("/");
  parts.pop(); // the document filename, not the current workspace directory
  for (const segment of raw.split("/")) {
    if (!segment || segment === ".") continue;
    if (segment === "..") {
      if (parts.length === 0) return null;
      parts.pop();
      continue;
    }
    // Do not interpret an injected drive or a pseudo-URL segment as a path.
    if (segment.includes(":") || /[\u0000-\u001f]/.test(segment)) return null;
    parts.push(segment);
  }
  return { ...reference, path: `${drive ? drive[1] : ""}/${parts.join("/")}` };
}
