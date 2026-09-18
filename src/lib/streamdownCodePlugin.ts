import { createHighlighterCore } from "@shikijs/core";
import { createJavaScriptRegexEngine } from "@shikijs/engine-javascript";
import type { BundledLanguage } from "shiki";
import type { LanguageRegistration } from "@shikijs/types";
import type {
  CodeHighlighterPlugin,
  HighlightResult,
} from "@streamdown/code";
import githubDarkDefault from "@shikijs/themes/github-dark-default";
import githubLightDefault from "@shikijs/themes/github-light-default";

type SupportedLanguage =
  | "bash"
  | "c"
  | "css"
  | "dockerfile"
  | "go"
  | "html"
  | "java"
  | "javascript"
  | "jsx"
  | "json"
  | "jsonc"
  | "markdown"
  | "powershell"
  | "python"
  | "rust"
  | "shellscript"
  | "sql"
  | "tsx"
  | "typescript"
  | "xml"
  | "yaml";

const languageLoaders: Record<
  SupportedLanguage,
  () => Promise<LanguageRegistration | LanguageRegistration[]>
> = {
  bash: () => import("@shikijs/langs/bash").then((module) => module.default),
  c: () => import("@shikijs/langs/c").then((module) => module.default),
  css: () => import("@shikijs/langs/css").then((module) => module.default),
  dockerfile: () => import("@shikijs/langs/dockerfile").then((module) => module.default),
  go: () => import("@shikijs/langs/go").then((module) => module.default),
  html: () => import("@shikijs/langs/html").then((module) => module.default),
  java: () => import("@shikijs/langs/java").then((module) => module.default),
  javascript: () => import("@shikijs/langs/javascript").then((module) => module.default),
  jsx: () => import("@shikijs/langs/jsx").then((module) => module.default),
  json: () => import("@shikijs/langs/json").then((module) => module.default),
  jsonc: () => import("@shikijs/langs/jsonc").then((module) => module.default),
  markdown: () => import("@shikijs/langs/markdown").then((module) => module.default),
  powershell: () => import("@shikijs/langs/powershell").then((module) => module.default),
  python: () => import("@shikijs/langs/python").then((module) => module.default),
  rust: () => import("@shikijs/langs/rust").then((module) => module.default),
  shellscript: () => import("@shikijs/langs/shellscript").then((module) => module.default),
  sql: () => import("@shikijs/langs/sql").then((module) => module.default),
  tsx: () => import("@shikijs/langs/tsx").then((module) => module.default),
  typescript: () => import("@shikijs/langs/typescript").then((module) => module.default),
  xml: () => import("@shikijs/langs/xml").then((module) => module.default),
  yaml: () => import("@shikijs/langs/yaml").then((module) => module.default),
};

const aliases: Record<string, SupportedLanguage> = {
  cjs: "javascript",
  htm: "html",
  js: "javascript",
  mjs: "javascript",
  md: "markdown",
  ps: "powershell",
  ps1: "powershell",
  sh: "bash",
  shell: "shellscript",
  ts: "typescript",
  yml: "yaml",
};

const supportedLanguages = Object.keys(languageLoaders) as BundledLanguage[];
const themes = [githubLightDefault, githubDarkDefault] as const;
const highlighterPromise = createHighlighterCore({
  engine: createJavaScriptRegexEngine({ forgiving: true }),
  themes: [...themes],
  langs: [],
});
const languagePromises = new Map<SupportedLanguage, Promise<void>>();
const resultCache = new Map<string, HighlightResult>();
/** Every callback waiting on the same in-flight highlight, not just the first.
 *  `highlight` is called again on each re-render while loading, and each call
 *  brings a fresh callback bound to that render's state setter. Keeping only the
 *  latest (or only the first) drops the update that actually repaints. */
const pendingCallbacks = new Map<string, Set<(result: HighlightResult) => void>>();

function normalizeLanguage(language: string): SupportedLanguage | null {
  const normalized = language.trim().toLowerCase();
  if (normalized in languageLoaders) return normalized as SupportedLanguage;
  return aliases[normalized] ?? null;
}

function themeName(theme: unknown): string {
  if (typeof theme === "string") return theme;
  if (theme && typeof theme === "object" && "name" in theme) {
    return String(theme.name);
  }
  return "theme";
}

function ensureLanguage(language: SupportedLanguage): Promise<void> {
  const existing = languagePromises.get(language);
  if (existing) return existing;
  const loading = highlighterPromise.then((highlighter) =>
    highlighter.loadLanguage(languageLoaders[language]()),
  );
  languagePromises.set(language, loading);
  return loading;
}

/** Shiki renders "text" without a grammar, so it is always available and needs
 *  no dynamic import. Used for fenced blocks with no language and for languages
 *  we do not bundle -- previously those returned null and never called back, so
 *  the block was left holding whatever it had rendered with. */
const PLAIN_TEXT = "text";

export const streamdownCodePlugin: CodeHighlighterPlugin = {
  name: "shiki",
  type: "code-highlighter",
  getSupportedLanguages: () => supportedLanguages,
  getThemes: () => [themes[0], themes[1]],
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
      .then(() => highlighterPromise)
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
