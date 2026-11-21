import { createHighlighterCore, type HighlighterCore } from "@shikijs/core";
import { createJavaScriptRegexEngine } from "@shikijs/engine-javascript";
import type { BundledLanguage } from "shiki";
import type { LanguageRegistration } from "@shikijs/types";
import githubDarkDefault from "@shikijs/themes/github-dark-default";
import githubLightDefault from "@shikijs/themes/github-light-default";

/**
 * The app's single Shiki highlighter.
 *
 * Chat code blocks and diff bodies both need syntax highlighting, and a second
 * `createHighlighterCore` would mean a second copy of every grammar and theme
 * in memory plus a second cold start for a language both surfaces use. This
 * module owns the instance, the lazy grammar loading, and the alias table; the
 * Streamdown plugin and the diff renderer are both consumers.
 */

export type SupportedLanguage =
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
  cts: "typescript",
  h: "c",
  htm: "html",
  js: "javascript",
  mjs: "javascript",
  mts: "typescript",
  md: "markdown",
  ps: "powershell",
  ps1: "powershell",
  rs: "rust",
  py: "python",
  sh: "bash",
  shell: "shellscript",
  ts: "typescript",
  yml: "yaml",
};

/** Shiki renders "text" without a grammar, so it needs no dynamic import. */
export const PLAIN_TEXT = "text";

export const supportedLanguages = Object.keys(languageLoaders) as BundledLanguage[];
export const shikiThemes = [githubLightDefault, githubDarkDefault] as const;

const highlighterPromise = createHighlighterCore({
  engine: createJavaScriptRegexEngine({ forgiving: true }),
  themes: [...shikiThemes],
  langs: [],
});
const languagePromises = new Map<SupportedLanguage, Promise<void>>();

export function getHighlighter(): Promise<HighlighterCore> {
  return highlighterPromise;
}

export function normalizeLanguage(language: string): SupportedLanguage | null {
  const normalized = language.trim().toLowerCase();
  if (normalized in languageLoaders) return normalized as SupportedLanguage;
  return aliases[normalized] ?? null;
}

/** The grammar to use for a file, by extension or by whole filename. */
export function languageFromPath(path: string | null | undefined): SupportedLanguage | null {
  if (!path) return null;
  const name = path.split(/[\\/]/).pop()?.toLowerCase() ?? "";
  if (name === "dockerfile") return "dockerfile";
  const extension = name.includes(".") ? name.slice(name.lastIndexOf(".") + 1) : name;
  return normalizeLanguage(extension);
}

export function ensureLanguage(language: SupportedLanguage): Promise<void> {
  const existing = languagePromises.get(language);
  if (existing) return existing;
  const loading = highlighterPromise.then((highlighter) =>
    highlighter.loadLanguage(languageLoaders[language]()),
  );
  languagePromises.set(language, loading);
  return loading;
}

export interface HighlightToken {
  text: string;
  color: string;
}

/**
 * Tokenizing whole documents rather than single lines is what makes a template
 * literal, a block comment or a JSX body keep one colour across the lines it
 * spans. Results are keyed by language and text; the cap keeps a long review
 * session from retaining every file ever opened.
 */
const documentCache = new Map<string, HighlightToken[][]>();
const DOCUMENT_CACHE_LIMIT = 48;
/** Past this, tokenizing costs more than the colour is worth. */
export const MAX_HIGHLIGHT_CHARS = 400_000;

const pendingDocuments = new Map<string, Set<(lines: HighlightToken[][]) => void>>();

function remember(key: string, lines: HighlightToken[][]): void {
  documentCache.set(key, lines);
  while (documentCache.size > DOCUMENT_CACHE_LIMIT) {
    const oldest = documentCache.keys().next();
    if (oldest.done) break;
    documentCache.delete(oldest.value);
  }
}

/**
 * Returns one token array per line of `code`, or null while the grammar loads
 * — in which case `onReady` fires once tokens exist. Callers render plain text
 * until then, so highlighting never blocks a first paint.
 */
export function requestDocumentHighlight(
  code: string,
  language: string,
  onReady: (lines: HighlightToken[][]) => void,
): HighlightToken[][] | null {
  const normalized = normalizeLanguage(language);
  if (!normalized || code.length > MAX_HIGHLIGHT_CHARS) return null;

  const key = `${normalized}:${code}`;
  const cached = documentCache.get(key);
  if (cached) return cached;

  // Join an in-flight tokenization rather than starting a second one; each
  // render passes a fresh callback bound to that render's state setter, so
  // every waiter must be kept, not just the first or the latest.
  let waiting = pendingDocuments.get(key);
  const alreadyInFlight = waiting !== undefined;
  if (!waiting) {
    waiting = new Set();
    pendingDocuments.set(key, waiting);
  }
  waiting.add(onReady);
  if (alreadyInFlight) return null;

  void ensureLanguage(normalized)
    .then(() => highlighterPromise)
    .then((highlighter) => {
      const { tokens } = highlighter.codeToTokens(code, {
        lang: normalized,
        theme: githubDarkDefault,
      });
      const lines: HighlightToken[][] = tokens.map((line) =>
        line.map((token) => ({ text: token.content, color: token.color ?? "" })),
      );
      remember(key, lines);
      const listeners = pendingDocuments.get(key);
      pendingDocuments.delete(key);
      listeners?.forEach((listener) => listener(lines));
    })
    .catch((error: unknown) => {
      // Drop the listeners too: leaving them registered would make every later
      // render for this key join a batch that will never resolve.
      pendingDocuments.delete(key);
      console.error("[Code Dweller] diff highlighting failed:", error);
    });
  return null;
}
