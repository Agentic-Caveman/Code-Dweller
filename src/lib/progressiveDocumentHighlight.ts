import type { GrammarState } from "@shikijs/types";
import {
  ensureLanguage,
  getHighlighter,
  shikiThemes,
  type HighlightToken,
  type SupportedLanguage,
} from "./shikiHighlighter";

// A whole-file Shiki pass blocks the renderer on large source files. Process
// just enough lines to reach the viewport, yielding between bounded chunks.
// Shiki's grammarState carries multi-line comment/string context through each
// chunk, so a scroll into the middle of a Rust block comment stays correct.
const CHUNK_MAX_LINES = 128;
const CHUNK_MAX_CHARS = 12_000;
const MAX_TOKENIZE_LINE_LENGTH = 20_000;

export interface ProgressiveDocumentHighlight {
  requestThrough(endExclusive: number): void;
  dispose(): void;
}

export function createProgressiveDocumentHighlight(
  code: string,
  language: SupportedLanguage,
  onBatch: (start: number, lines: HighlightToken[][]) => void,
  schedule: (work: () => void) => void = (work) => { setTimeout(work, 0); },
): ProgressiveDocumentHighlight {
  const source = code.split("\n");
  let requestedEnd = 0;
  let nextLine = 0;
  let grammarState: GrammarState | undefined;
  let highlighter: Awaited<ReturnType<typeof getHighlighter>> | null = null;
  let scheduled = false;
  let disposed = false;

  const queue = () => {
    if (disposed || scheduled || !highlighter || nextLine >= requestedEnd) return;
    scheduled = true;
    schedule(runBatch);
  };

  const runBatch = () => {
    scheduled = false;
    if (disposed || !highlighter || nextLine >= requestedEnd) return;

    const start = nextLine;
    let chars = 0;
    let end = start;
    while (end < requestedEnd && end - start < CHUNK_MAX_LINES) {
      const length = source[end].length + (end === start ? 0 : 1);
      if (end > start && chars + length > CHUNK_MAX_CHARS) break;
      chars += length;
      end++;
    }
    try {
      const result = highlighter.codeToTokens(source.slice(start, end).join("\n"), {
        lang: language,
        theme: shikiThemes[1],
        grammarState,
        tokenizeMaxLineLength: MAX_TOKENIZE_LINE_LENGTH,
      });
      grammarState = result.grammarState;
      nextLine = end;
      onBatch(start, result.tokens.map((line) =>
        line.map((token) => ({ text: token.content, color: token.color ?? "" })),
      ));
    } catch (error) {
      disposed = true;
      console.error("[Code Dweller] progressive source highlighting failed:", error);
      return;
    }
    queue();
  };

  void ensureLanguage(language).then(getHighlighter).then((loaded) => {
    if (disposed) return;
    highlighter = loaded;
    queue();
  }).catch((error: unknown) => {
    if (!disposed) console.error("[Code Dweller] source highlighting grammar failed:", error);
  });

  return {
    requestThrough(endExclusive) {
      if (disposed) return;
      requestedEnd = Math.max(requestedEnd, Math.min(source.length, Math.max(0, Math.ceil(endExclusive))));
      queue();
    },
    dispose() {
      disposed = true;
    },
  };
}
