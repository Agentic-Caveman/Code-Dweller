import { defaultRehypePlugins } from "streamdown";
import { CITATION_BASE_ORIGIN, parseSourceReference } from "./sourceReference";

interface CitationNode {
  tagName?: string;
  properties?: { href?: unknown };
  children?: CitationNode[];
}

// Windows drive letters look like URL schemes to the sanitizer. Encode local
// destinations before sanitizing, preserving the href rather than its label.
function preserveFileCitations() {
  return (tree: CitationNode) => {
    const visit = (node: CitationNode) => {
      const href = node.properties?.href;
      const reference = node.tagName === "a" && typeof href === "string" ? parseSourceReference(href, true) : null;
      if (reference?.path) {
        const location = reference.lineStart === undefined ? "" : `#L${reference.lineStart}-L${reference.lineEnd}`;
        node.properties!.href = `${CITATION_BASE_ORIGIN}/${encodeURIComponent(reference.path + location)}`;
      }
      node.children?.forEach(visit);
    };
    visit(tree);
  };
}

/** APPEND to Streamdown's defaults, never replace them.
 *
 *  Same hazard as the remark list: the `rehypePlugins` prop overwrites
 *  Streamdown's defaults outright, and those defaults are what sanitize the
 *  HTML. Rebuild the list from `defaultRehypePlugins` so `raw` and `sanitize`
 *  keep running in their original order, and change only `harden`.
 *
 *  `harden` blocks any link it cannot parse as a URL. Streamdown leaves its
 *  `defaultOrigin` unset, so a relative path — every file citation the model
 *  writes — failed to parse, lost its anchor, and rendered as plain text with
 *  " [blocked]" appended. Giving harden a base to resolve against makes those
 *  links parse and survive; `parseSourceReference` strips the base back off
 *  before deciding whether a citation points at a file or the web.
 *
 *  Absolute http(s) links are unaffected: they already parse on their own, so
 *  the base is never consulted for them.
 */
type RehypePlugin = (typeof defaultRehypePlugins)[string];

export const REHYPE_PLUGINS: RehypePlugin[] = [preserveFileCitations, ...Object.entries(defaultRehypePlugins).map(
  ([name, plugin]) => {
    if (name !== "harden" || !Array.isArray(plugin)) return plugin;
    const [hardenPlugin, options] = plugin;
    return [
      hardenPlugin,
      { ...(options as Record<string, unknown>), defaultOrigin: CITATION_BASE_ORIGIN },
    ] as RehypePlugin;
  },
)];

/** Model-card media is resolved before the existing sanitizer and URL hardener.
 * Only the Explorer supplies a repository; chat and other Markdown stay unchanged.
 */
interface RepositoryMediaNode {
  tagName?: string;
  properties?: { src?: unknown; srcSet?: unknown; href?: unknown };
  children?: RepositoryMediaNode[];
}

export function resolveHuggingFaceImageUrl(value: string, repo: string): string | undefined {
  if (!/^[\w.-]+\/[\w.-]+$/.test(repo) || repo.split("/").some((part) => part === "." || part === "..")) return;
  const input = value.trim();
  if (!input || /[\\\u0000-\u001f\u007f]/.test(input)) return;
  const base = `https://huggingface.co/${repo}/resolve/main/`;
  try {
    const url = new URL(input, base);
    if (url.protocol !== "https:" || url.username || url.password) return;
    // A repo-relative asset must remain within that repository's resolve path.
    // Explicit HTTPS and hub-root links retain their normal web semantics.
    if (!/^(?:https:|\/)/i.test(input) && !url.href.startsWith(base)) return;
    return url.href;
  } catch { return undefined; }
}

/** Resolve links as Hub pages, not as application-local file citations. */
export function resolveHuggingFaceLinkUrl(value: string, repo: string): string | undefined {
  if (!/^[\w.-]+\/[\w.-]+$/.test(repo) || repo.split("/").some((part) => part === "." || part === "..")) return;
  const input = value.trim();
  if (!input || /[\\\u0000-\u001f\u007f]/.test(input)) return;
  const page = `https://huggingface.co/${repo}`;
  try {
    const url = new URL(input, input.startsWith("#") || input.startsWith("?") ? page : `${page}/blob/main/`);
    if ((url.protocol !== "https:" && url.protocol !== "http:") || url.username || url.password || url.origin === CITATION_BASE_ORIGIN) return;
    return url.href;
  } catch { return undefined; }
}

function repositoryMediaPlugin({ repo }: { repo: string }) {
  return (tree: RepositoryMediaNode) => {
    const visit = (node: RepositoryMediaNode) => {
      const props = node.properties;
      if (props && node.tagName === "a" && typeof props.href === "string") {
        props.href = resolveHuggingFaceLinkUrl(props.href, repo);
      }
      if (props && node.tagName === "img" && typeof props.src === "string") {
        props.src = resolveHuggingFaceImageUrl(props.src, repo);
      }
      if (props && (node.tagName === "source" || node.tagName === "img") && typeof props.srcSet === "string") {
        // Preserve normal width/density candidates; reject malformed or unsafe URLs.
        const candidates = props.srcSet.split(",").map((item) => {
          const match = /^(\S+)(?:\s+(\d+w|\d+(?:\.\d+)?x))?$/.exec(item.trim());
          const src = match && resolveHuggingFaceImageUrl(match[1], repo);
          return src ? `${src}${match?.[2] ? ` ${match[2]}` : ""}` : null;
        }).filter(Boolean);
        props.srcSet = candidates.length ? candidates.join(", ") : undefined;
      }
      node.children?.forEach(visit);
    };
    visit(tree);
  };
}

export function huggingFaceRehypePlugins(repo: string): RehypePlugin[] {
  // Hub cards are never local file citations. Resolve both HTML and Markdown
  // after raw parsing and before the unchanged sanitizer and URL hardener.
  // Streamdown caches processors by plugin name and serialized options; the
  // repo must be an explicit option, not hidden in a closure.
  return Object.entries(defaultRehypePlugins).flatMap(([name, plugin]) =>
    name === "raw" ? [plugin, [repositoryMediaPlugin, { repo }] as RehypePlugin] : [plugin]);
}
