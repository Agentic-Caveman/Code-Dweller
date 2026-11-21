import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Check, Copy, Expand, X } from "lucide-react";
import { requestDocumentHighlight, type HighlightToken } from "../../lib/shikiHighlighter";
import { WrapToggleButton } from "../ui/WrapToggleButton";

export const CODE_BLOCK_VISIBLE_LINES = 24;

/** Shared code treatment for chat Markdown and model-authored OpenUI.
 * This is the same Shiki grammar/theme instance as Code Dweller's file viewer,
 * not the vendored OpenUI Prism highlighter.
 */
export function CavemanCodeBlock({ codeString, language }: { codeString: string; language: string }) {
  const code = useMemo(() => codeString.replace(/\r\n?/g, "\n").replace(/\n$/, ""), [codeString]);
  const [highlighted, setHighlighted] = useState<{
    code: string; language: string; lines: HighlightToken[][];
  } | null>(null);
  const [wrap, setWrap] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [copied, setCopied] = useState(false);
  const expandRef = useRef<HTMLButtonElement>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const plain = useMemo(() => code.split("\n"), [code]);

  useEffect(() => {
    let cancelled = false;
    const result = requestDocumentHighlight(code, language, (lines) => {
      if (!cancelled) setHighlighted({ code, language, lines });
    });
    setHighlighted(result ? { code, language, lines: result } : null);
    return () => { cancelled = true; };
  }, [code, language]);

  useEffect(() => {
    if (!expanded) return;
    const oldOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    closeRef.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        setExpanded(false);
      } else if (event.key === "Tab") {
        const focusable = Array.from(dialogRef.current?.querySelectorAll<HTMLButtonElement>("button:not([disabled])") ?? []);
        if (!focusable.length) return;
        if (event.shiftKey && document.activeElement === focusable[0]) {
          event.preventDefault();
          focusable[focusable.length - 1].focus();
        } else if (!event.shiftKey && document.activeElement === focusable[focusable.length - 1]) {
          event.preventDefault();
          focusable[0].focus();
        }
      }
    };
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.body.style.overflow = oldOverflow;
      document.removeEventListener("keydown", onKeyDown, true);
      expandRef.current?.focus();
    };
  }, [expanded]);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1200);
    return () => window.clearTimeout(timer);
  }, [copied]);

  const lines = highlighted?.code === code && highlighted.language === language
    ? highlighted.lines : null;
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
    } catch (error) {
      console.warn("[code] Copy failed:", error);
      setCopied(false);
    }
  };
  const displayLanguage = language.trim().toLowerCase() || "text";

  const controls = (modal: boolean) => (
    <div className="flex shrink-0 items-center gap-1.5">
      <WrapToggleButton dataKey="code-wrap" wrap={wrap} onToggle={() => setWrap((current) => !current)} />
      <button type="button" onClick={() => void copy()} title="Copy code"
        aria-label={copied ? "Copied code" : "Copy code"}
        className="rounded-control p-1.5 text-[var(--text-secondary)] hover:bg-[var(--glass-bg-faint)] hover:text-[var(--text-primary)]">
        {copied ? <Check size={15} /> : <Copy size={15} />}
      </button>
      {modal
        ? <button ref={closeRef} type="button" onClick={() => setExpanded(false)}
            title="Close code viewer" aria-label="Close code viewer"
            className="rounded-control p-1.5 text-[var(--text-secondary)] hover:bg-[var(--glass-bg-faint)] hover:text-[var(--text-primary)]">
            <X size={16} />
          </button>
        : <button ref={expandRef} type="button" onClick={() => setExpanded(true)}
            title="Expand code" aria-label="Expand code"
            className="rounded-control p-1.5 text-[var(--text-secondary)] hover:bg-[var(--glass-bg-faint)] hover:text-[var(--text-primary)]">
            <Expand size={15} />
          </button>}
    </div>
  );

  const viewer = (modal: boolean) => (
    <div className={`min-w-0 overflow-hidden rounded-panel border border-[var(--glass-border)] bg-[var(--bg-elevated)] ${modal ? "flex max-h-full flex-col" : ""}`}
      data-caveman-code-block data-expanded={modal} data-word-wrap={wrap} data-visible-lines={CODE_BLOCK_VISIBLE_LINES}>
      <div className="flex min-h-9 shrink-0 items-center justify-between gap-2 border-b border-[var(--glass-border)] px-2.5 text-meta">
        <span className="mono min-w-0 truncate text-[var(--text-secondary)]">{displayLanguage}</span>
        {controls(modal)}
      </div>
      <div className={`min-w-0 overflow-auto px-3 py-2 ${modal ? "min-h-0 flex-1" : ""}`}
        style={modal ? undefined : { maxHeight: "calc(504px * var(--ui-scale, 1) + 1rem)" }}>
        <div className={`mono text-[length:var(--text-ui)] leading-[1.5] ${wrap ? "w-full" : "min-w-full w-max"}`}>
          {plain.map((content, line) => (
            <div key={line} className="flex min-w-0">
              <span aria-hidden="true" data-code-line-number
                className="sticky left-0 box-content w-8 shrink-0 select-none whitespace-nowrap [overflow-wrap:normal] [word-break:normal] pr-3 text-right text-[var(--text-muted)]">
                {line + 1}
              </span>
              <span className={`min-w-0 flex-1 ${wrap ? "whitespace-pre-wrap break-words [overflow-wrap:anywhere]" : "whitespace-pre"}`}>
                {lines?.[line]?.length
                  ? lines[line].map((token, index) => <span key={index}
                      style={token.color ? { color: token.color } : undefined}>{token.text}</span>)
                  : content || "\u00a0"}
              </span>
            </div>
          ))}
        </div>
      </div>
    </div>
  );

  return (
    <>
      {viewer(false)}
      {expanded && typeof document !== "undefined" && createPortal(
        <div className="fixed inset-0 z-[1400] flex items-center justify-center bg-black/75 p-6 backdrop-blur-sm"
          onMouseDown={(event) => { if (event.target === event.currentTarget) setExpanded(false); }}>
          <div ref={dialogRef} role="dialog" aria-modal="true" aria-label={`${displayLanguage} code`}
            className="flex max-h-[88vh] w-full max-w-[1100px] flex-col rounded-overlay border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-3 shadow-2xl">
            {viewer(true)}
          </div>
        </div>, document.body,
      )}
    </>
  );
}
