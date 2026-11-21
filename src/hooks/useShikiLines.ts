import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { requestDocumentHighlight, MAX_HIGHLIGHT_CHARS, type SupportedLanguage } from "../lib/shikiHighlighter";
import { createProgressiveDocumentHighlight } from "../lib/progressiveDocumentHighlight";
import type { TokenLine } from "../lib/lineTokenModel";

/** Files and expanded code share one Shiki tokenizer, grammar and color theme. */
export function useShikiLines(code: string, language: SupportedLanguage | null) {
  const plain = useMemo<TokenLine[]>(
    () => code.split("\n").map((line) => (line.length > 0 ? [{ text: line }] : [])),
    [code],
  );
  const [highlighted, setHighlighted] = useState<{ code: string; language: string; lines: TokenLine[] } | null>(null);
  const activeRange = useRef({ start: 0, end: 80 });
  const progressive = useRef<{ requestRange: (start: number, end: number) => void } | null>(null);
  const onVisibleRangeChange = useCallback((start: number, end: number) => {
    activeRange.current = { start, end };
    progressive.current?.requestRange(start, end);
  }, []);

  useEffect(() => {
    progressive.current = null;
    if (!language || code.length === 0) {
      setHighlighted(null);
      return;
    }
    let cancelled = false;
    const toLines = (result: Array<Array<{ text: string; color: string }>>): TokenLine[] =>
      result.map((line) => line.map((token) => ({ text: token.text, color: token.color || undefined })));

    if (code.length > MAX_HIGHLIGHT_CHARS) {
      // Preserve a stable document skeleton for large files. Tokenize only
      // near the visible viewport and preserve grammar state across batches.
      const accumulated = plain.slice();
      let processedThrough = 0;
      const publish = () => {
        if (!cancelled) setHighlighted({ code, language, lines: [...accumulated] });
      };
      const worker = createProgressiveDocumentHighlight(code, language, (start, batch) => {
        if (cancelled) return;
        const mapped = toLines(batch);
        for (let i = 0; i < mapped.length; i++) accumulated[start + i] = mapped[i];
        processedThrough = start + mapped.length;
        const range = activeRange.current;
        if (start < range.end && processedThrough > range.start) publish();
      });
      const requestRange = (start: number, end: number) => {
        if (processedThrough > start) publish();
        worker.requestThrough(end + 32);
      };
      progressive.current = { requestRange };
      requestRange(activeRange.current.start, activeRange.current.end);
      return () => {
        cancelled = true;
        worker.dispose();
        progressive.current = null;
      };
    }
    const ready = requestDocumentHighlight(code, language, (result) => {
      if (!cancelled) setHighlighted({ code, language, lines: toLines(result) });
    });
    setHighlighted(ready ? { code, language, lines: toLines(ready) } : null);
    return () => { cancelled = true; };
  }, [code, language, plain]);

  return {
    lines: highlighted?.code === code && highlighted.language === language ? highlighted.lines : plain,
    onVisibleRangeChange,
  };
}
