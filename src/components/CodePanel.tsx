import { FileText, Maximize2 } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useCodeModeStoreForSurface } from "../stores/codeModeContext";
import { useCenterStageStore } from "../stores/centerStageStore";
import { useWorkspaceCodeHydration } from "../hooks/useWorkspaceCodeHydration";
import { languageFromPath, requestDocumentHighlight } from "../lib/shikiHighlighter";
import type { TokenLine } from "../lib/lineTokenModel";
import { VirtualizedLineSurface } from "./ui/VirtualizedLineSurface";

/**
 * Reading a file is its own surface.
 *
 * This panel is the file viewer and nothing else, and it shares the
 * diff renderer's highlighter and typography so code looks the same wherever
 * it appears.
 */

/** Tokenizes through the shared Shiki instance, as the diff bodies do. */
function useShikiLines(code: string, language: string | null): TokenLine[] {
  const [tokens, setTokens] = useState<TokenLine[] | null>(null);
  useEffect(() => {
    if (!language || code.length === 0) {
      setTokens(null);
      return;
    }
    let cancelled = false;
    const toLines = (result: Array<Array<{ text: string; color: string }>>): TokenLine[] =>
      result.map((line) => line.map((token) => ({ text: token.text, color: token.color || undefined })));
    const ready = requestDocumentHighlight(code, language, (result) => {
      if (!cancelled) setTokens(toLines(result));
    });
    setTokens(ready ? toLines(ready) : null);
    return () => {
      cancelled = true;
    };
  }, [code, language]);

  // Plain text until the grammar is in: the file is readable immediately and
  // gains colour when it can, rather than blocking the first paint.
  return useMemo(
    () => tokens ?? code.split("\n").map((line) => (line.length > 0 ? [{ text: line }] : [])),
    [code, tokens],
  );
}

export function CodePanel() {
  const codeMode = useCodeModeStoreForSurface();
  const path = codeMode((state) => state.activeFilePath);
  const content = codeMode((state) => state.activeFileContent);
  const preview = codeMode((state) => state.activeFilePreview);
  const observation = codeMode((state) => state.activeFileObservation);
  const focusLine = codeMode((state) => state.codeFocusLine);
  const pendingDiffs = codeMode((state) => state.pendingDiffs);
  const [wrap, setWrap] = useState(false);

  useWorkspaceCodeHydration(true);

  const diff = pendingDiffs.find((entry) => entry.path === path) ?? null;
  const previewTooLarge = Boolean(preview?.tooLarge);
  const language = useMemo(() => languageFromPath(path), [path]);
  const lines = useShikiLines(previewTooLarge ? "" : content, language);
  const observedRange = observation
    ? observation.startLine && observation.endLine
      ? `lines ${observation.startLine}-${observation.endLine}`
      : "observed file slice"
    : null;

  return (
    <div
      data-code-panel="true"
      data-code-mode-file={path ?? ""}
      data-cd-entity={path ? "file" : undefined}
      data-cd-entity-id={path ? `file:${path}` : undefined}
      data-read-only="true"
      aria-readonly="true"
      // `w-full min-w-0` for the same reason as the Live Diff panel: as a
      // flex item its `min-width: auto` is floored by a long source line, and
      // the surface then clips whatever sits at the right edge.
      className="flex h-full min-h-0 w-full min-w-0 flex-col overflow-hidden bg-[var(--bg-base)]"
    >
      <header className="mono flex h-9 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-3 text-meta text-[var(--text-secondary)]">
        <FileText size={12} className="shrink-0 text-[var(--mode-accent)]" />
        <span className="min-w-0 flex-1 truncate" title={path ?? undefined}>
          {path ?? "No file selected"}
        </span>
        {observation && (
          <span
            data-code-observed-read="true"
            className="min-w-0 max-w-[40%] shrink-0 truncate rounded-[var(--r-sm)] border border-[rgba(var(--mode-accent-rgb),0.24)] px-1.5 py-px text-micro text-[var(--mode-accent)]"
            title={`${observation.toolName}${observedRange ? ` · ${observedRange}` : ""}`}
          >
            {observation.toolName} · {observedRange}
          </span>
        )}
        {diff && (
          <span className="shrink-0 rounded-[var(--r-sm)] border border-[rgba(var(--mode-accent-rgb),0.24)] px-1.5 py-px text-micro text-[var(--mode-accent)]">
            +{diff.added} -{diff.removed}
          </span>
        )}
        <button
          type="button"
          data-code-panel-wrap={wrap ? "on" : "off"}
          onClick={() => setWrap((value) => !value)}
          title={wrap ? "Stop wrapping long lines" : "Wrap long lines"}
          className={`shrink-0 rounded-control border px-1.5 py-0.5 text-micro uppercase tracking-[0.4px] transition ${
            wrap
              ? "border-[var(--glass-border-hi)] bg-[rgba(var(--mode-accent-rgb),0.16)] text-[var(--mode-accent)]"
              : "border-[var(--glass-border)] text-[var(--text-muted)] hover:text-[var(--text-primary)]"
          }`}
        >
          Wrap
        </button>
        <span className="shrink-0 rounded-[var(--r-sm)] border border-[var(--glass-border)] px-1.5 py-px text-micro uppercase text-[var(--text-muted)]">
          Read only
        </span>
        {path && !previewTooLarge && (
          <button
            type="button"
            data-center-stage-expand="code"
            title="Expand"
            onClick={() =>
              useCenterStageStore.getState().openCenterStage({
                kind: "code",
                path,
                content: content || "",
                language: language ?? "text",
              })
            }
            className="flex h-5 w-5 shrink-0 items-center justify-center rounded-control border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
          >
            <Maximize2 size={10} />
          </button>
        )}
      </header>
      <div className={`min-h-0 flex-1 ${previewTooLarge ? "overflow-auto p-3" : "py-1.5"}`}>
        {previewTooLarge ? (
          <div
            data-code-preview-too-large="true"
            data-code-preview-size={preview?.sizeBytes ?? 0}
            data-code-preview-limit={preview?.limitBytes ?? 0}
            className="mono rounded-panel border border-[rgba(201,168,76,0.26)] bg-[rgba(201,168,76,0.08)] p-3 text-meta leading-[1.6] text-[var(--accent-gold)]"
          >
            <div className="mb-1 font-semibold uppercase tracking-[0.8px]">File too large for full preview</div>
            <div className="text-[var(--text-secondary)]">
              {preview?.message ?? "The Code pane only shows content the agent actually read for large files."}
            </div>
          </div>
        ) : (
          <VirtualizedLineSurface
            lines={lines}
            showLineNumbers
            focusLine={focusLine}
            wrap={wrap}
          />
        )}
      </div>
    </div>
  );
}
