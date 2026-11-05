import type {
  CodeHighlighterPlugin,
  HighlightResult,
} from "@streamdown/code";
import {
  PLAIN_TEXT,
  ensureLanguage,
  getHighlighter,
  normalizeLanguage,
  shikiThemes,
  supportedLanguages,
} from "./shikiHighlighter";

/**
 * Streamdown's code-block highlighter, backed by the app's shared Shiki
 * instance. The grammars, themes and alias table live in `shikiHighlighter`
 * so diff bodies can tokenize against the same loaded state.
 */

const resultCache = new Map<string, HighlightResult>();
/** Every callback waiting on the same in-flight highlight, not just the first.
 *  `highlight` is called again on each re-render while loading, and each call
 *  brings a fresh callback bound to that render's state setter. Keeping only the
 *  latest (or only the first) drops the update that actually repaints. */
const pendingCallbacks = new Map<string, Set<(result: HighlightResult) => void>>();

function themeName(theme: unknown): string {
  if (typeof theme === "string") return theme;
  if (theme && typeof theme === "object" && "name" in theme) {
    return String(theme.name);
  }
  return "theme";
}

export const streamdownCodePlugin: CodeHighlighterPlugin = {
  name: "shiki",
  type: "code-highlighter",
  getSupportedLanguages: () => supportedLanguages,
  getThemes: () => [shikiThemes[0], shikiThemes[1]],
  // Claim every language. Anything unbundled is rendered as plain text rather
  // than declined, so the caller always gets a result to paint.
  supportsLanguage: () => true,
  highlight(options, callback) {
    const language = normalizeLanguage(options.language);
    const lang = language ?? PLAIN_TEXT;
    const key = `${lang}:${themeName(options.themes[0])}:${themeName(options.themes[1])}:${options.code}`;
    const cached = resultCache.get(key);
    if (cached) return cached;

    // Register this render's callback before starting work. If a highlight for
    // the same key is already in flight, join it instead of starting a second.
    let waiting = pendingCallbacks.get(key);
    const alreadyInFlight = waiting !== undefined;
    if (!waiting) {
      waiting = new Set();
      pendingCallbacks.set(key, waiting);
    }
    if (callback) waiting.add(callback);
    if (alreadyInFlight) return null;

    const ready = language ? ensureLanguage(language) : Promise.resolve();
    void ready
      .then(() => getHighlighter())
      .then((highlighter) => {
        const result = highlighter.codeToTokens(options.code, {
          lang,
          themes: { light: options.themes[0], dark: options.themes[1] },
        });
        resultCache.set(key, result);
        const listeners = pendingCallbacks.get(key);
        pendingCallbacks.delete(key);
        listeners?.forEach((listener) => listener(result));
      })
      .catch((error: unknown) => {
        // Drop the listeners too: leaving them registered would make every later
        // render for this key join a batch that will never resolve.
        pendingCallbacks.delete(key);
        console.error("[Code Dweller] code highlighting failed:", error);
      });
    return null;
  },
};
