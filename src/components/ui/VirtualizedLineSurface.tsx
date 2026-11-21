import { memo, useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { chalkDark } from "../../lib/chalkSyntaxTheme";
import { highlightLines, maxLineLength, type TokenLine } from "../../lib/lineTokenModel";

const themeStyles = chalkDark;
const tokenStyleCache = new Map<string, CSSProperties | undefined>();

function tokenStyle(className: string | undefined): CSSProperties | undefined {
  if (!className) return undefined;
  const cached = tokenStyleCache.get(className);
  if (cached !== undefined || tokenStyleCache.has(className)) return cached;
  let merged: CSSProperties | undefined;
  for (const name of className.split(" ")) {
    const style = themeStyles[name];
    if (style) merged = merged ? { ...merged, ...style } : style;
  }
  tokenStyleCache.set(className, merged);
  return merged;
}

/**
 * Read-only windowed line renderer: only the visible slice of lines exists in
 * the DOM, so mount cost, resize reflow, and paint stay constant regardless of
 * file size. This is the shared substrate for code previews and large text
 * surfaces; it is not an editor.
 */
export const VirtualizedLineSurface = memo(function VirtualizedLineSurface({
  lines,
  lineHeight = 19,
  overscan = 16,
  showLineNumbers = true,
  lineClassName,
  focusLine,
  lineNumberOffset = 0,
  wrap = false,
  onVisibleRangeChange,
}: {
  lines: TokenLine[];
  lineHeight?: number;
  overscan?: number;
  showLineNumbers?: boolean;
  lineClassName?: (index: number) => string | undefined;
  focusLine?: number | null;
  /** Original-file line offset for a bounded citation slice. */
  lineNumberOffset?: number;
  /**
   * Wrap long lines instead of scrolling horizontally.
   *
   * Windowing here assumes every row is exactly `lineHeight` tall, which a
   * wrapped line is not — so wrapping renders the whole surface instead.
   * Callers only enable it for content already bounded upstream (the Code
   * pane refuses to load a file past its preview limit).
   */
  wrap?: boolean;
  /** Half-open range of currently rendered source lines, including overscan. */
  onVisibleRangeChange?: (start: number, end: number) => void;
}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportHeight, setViewportHeight] = useState(600);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    setViewportHeight(container.clientHeight);
    const observer = new ResizeObserver(() => setViewportHeight(container.clientHeight));
    observer.observe(container);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    const container = containerRef.current;
    const index = focusLine == null ? null : focusLine - lineNumberOffset;
    if (!container || !index || index < 1 || index > lines.length) return;
    const nextScrollTop = Math.max(0, (index - 1) * lineHeight - container.clientHeight / 3);
    container.scrollTop = nextScrollTop;
    setScrollTop(nextScrollTop);
  }, [focusLine, lineHeight, lines.length, lineNumberOffset]);

  const gutterChars = showLineNumbers ? Math.max(3, String(lines.length + lineNumberOffset).length) : 0;
  const contentChars = useMemo(() => maxLineLength(lines), [lines]);
  const start = wrap ? 0 : Math.max(0, Math.floor(scrollTop / lineHeight) - overscan);
  const end = wrap
    ? lines.length
    : Math.min(lines.length, Math.ceil((scrollTop + viewportHeight) / lineHeight) + overscan);
  const visible = lines.slice(start, end);

  useEffect(() => {
    onVisibleRangeChange?.(start, end);
  }, [start, end, onVisibleRangeChange]);

  function renderLine(line: TokenLine, index: number) {
    return (
      <div
        key={index}
        className={`px-3 ${wrap ? "whitespace-pre-wrap break-words" : "whitespace-pre"} ${focusLine === index + lineNumberOffset + 1 ? "bg-[rgba(var(--mode-accent-rgb),0.18)] outline outline-1 outline-[rgba(var(--mode-accent-rgb),0.45)]" : ""} ${lineClassName?.(index) ?? ""}`}
        style={wrap ? { lineHeight: `${lineHeight}px` } : { height: lineHeight, lineHeight: `${lineHeight}px` }}
      >
        {showLineNumbers && (
          <span
            className="inline-block select-none pr-3 text-right text-[var(--text-muted)] opacity-65"
            style={{ width: `${gutterChars + 1}ch` }}
          >
            {index + lineNumberOffset + 1}
          </span>
        )}
        {line.map((token, tokenIndex) => (
          <span
            key={tokenIndex}
            style={token.color ? { color: token.color } : tokenStyle(token.className)}
          >
            {token.text}
          </span>
        ))}
      </div>
    );
  }

  if (wrap) {
    return (
      <div
        ref={containerRef}
        data-virtualized-line-surface="true"
        data-line-count={lines.length}
        data-line-wrap="true"
        onScroll={(event) => setScrollTop(event.currentTarget.scrollTop)}
        className="mono h-full overflow-y-auto overflow-x-hidden text-body text-[var(--text-primary)]"
      >
        {lines.map((line, index) => renderLine(line, index))}
      </div>
    );
  }

  return (
    <div
      ref={containerRef}
      data-virtualized-line-surface="true"
      data-line-count={lines.length}
      data-line-height={lineHeight}
      onScroll={(event) => setScrollTop(event.currentTarget.scrollTop)}
      className="mono h-full overflow-auto text-body text-[var(--text-primary)]"
    >
      <div
        style={{
          position: "relative",
          height: lines.length * lineHeight,
          minWidth: `${gutterChars + contentChars + 4}ch`,
        }}
      >
        <div style={{ position: "absolute", top: start * lineHeight, left: 0, right: 0 }}>
          {visible.map((line, offset) => renderLine(line, start + offset))}
        </div>
      </div>
    </div>
  );
});

/** Convenience wrapper: tokenize once per (code, language) and render virtualized. */
export const VirtualizedCode = memo(function VirtualizedCode({
  code,
  language,
  showLineNumbers = true,
  focusLine,
}: {
  code: string;
  language: string;
  showLineNumbers?: boolean;
  focusLine?: number | null;
}) {
  const lines = useMemo(() => highlightLines(code, language), [code, language]);
  return <VirtualizedLineSurface lines={lines} showLineNumbers={showLineNumbers} focusLine={focusLine} />;
});
