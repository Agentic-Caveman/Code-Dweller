export interface SourceReference {
  path?: string;
  url?: string;
  lineStart?: number;
  lineEnd?: number;
}

function decodeHref(value: string): string {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}

function lineSuffix(value: string): { path: string; lineStart?: number; lineEnd?: number } {
  const hash = value.match(/^(.*)#L(\d+)(?:-L?(\d+))?$/i);
  if (hash) {
    return {
      path: hash[1],
      lineStart: Number(hash[2]),
      lineEnd: Number(hash[3] ?? hash[2]),
    };
  }

  const colon = value.match(/^(.*):(\d+)(?:-(\d+))?$/);
  if (!colon) return { path: value };
  return {
    path: colon[1],
    lineStart: Number(colon[2]),
    lineEnd: Number(colon[3] ?? colon[2]),
  };
}

/**
 * The base the markdown pipeline resolves relative citations against.
 *
 * `rehype-harden` validates every link by parsing it as a URL, and a bare path
 * like `src/foo.ts` is not one. With no base to resolve against it cannot parse
 * it, so it strips the anchor and appends " [blocked]" — which is what happened
 * to every file citation the model produced.
 *
 * Handing it a base makes the link parseable. The base is `.invalid`, a TLD the
 * DNS RFCs guarantee will never resolve, so a citation that somehow escapes this
 * unwrapping cannot navigate anywhere real.
 */
export const CITATION_BASE_ORIGIN = "http://citation.invalid";

/**
 * Undo the base, restoring the path the model actually wrote.
 *
 * Harden returns an absolute URL for anything it did not consider path-relative,
 * and it only counts `/`, `./` and `../` as relative — a bare `src/foo.ts` is
 * not, so it comes back as `http://citation.invalid/src/foo.ts`. Left alone that
 * would read as a web citation and open a browser instead of the file.
 */
function stripCitationBase(value: string): string {
  if (!value.startsWith(CITATION_BASE_ORIGIN)) return value;
  return value.slice(CITATION_BASE_ORIGIN.length).replace(/^\//, "");
}

/** Parse only citations that can navigate to a real file or web page. */
export function parseSourceReference(href: string | null | undefined): SourceReference | null {
  if (!href?.trim()) return null;
  const decoded = decodeHref(stripCitationBase(href.trim().replace(/^<|>$/g, "")));
  if (/^https?:\/\//i.test(decoded)) return { url: decoded };

  const withoutFileScheme = decoded.replace(/^file:\/\//i, "");
  const location = lineSuffix(withoutFileScheme);
  const path = location.path.trim();
  if (/^[a-z][a-z0-9+.-]*:/i.test(path) && !/^[a-z]:[\\/]/i.test(path)) return null;
  if (!path || /[\u0000-\u001f]/.test(path) || path.startsWith("#")) return null;
  const basename = path.split(/[\\/]/).pop() ?? path;
  const looksLikeFilename = /\.[A-Za-z0-9_-]+$/.test(basename) || /^(Makefile|Dockerfile|LICENSE|README)$/i.test(basename);
  if (!looksLikeFilename) return null;

  return {
    path,
    lineStart: Number.isFinite(location.lineStart) ? location.lineStart : undefined,
    lineEnd: Number.isFinite(location.lineEnd) ? location.lineEnd : undefined,
  };
}
