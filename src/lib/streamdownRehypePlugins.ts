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
      const reference = node.tagName === "a" && typeof href === "string" ? parseSourceReference(href) : null;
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
