import { useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, FolderOpen, X } from "lucide-react";
import { useDismissableOverlay } from "../lib/useDismissableOverlay";
import { centerStageHeading, useCenterStageStore } from "../stores/centerStageStore";
import { VirtualizedLineSurface } from "./ui/VirtualizedLineSurface";
import type { TokenLine } from "../lib/lineTokenModel";
import { PatchView, isPatchTooLargeToRender } from "./diff/PatchView";
import { languageFromPath, MAX_HIGHLIGHT_CHARS, normalizeLanguage } from "../lib/shikiHighlighter";
import { useShikiLines } from "../hooks/useShikiLines";
import { WrapToggleButton } from "./ui/WrapToggleButton";
import { DiffDisplayControls } from "./diff/DiffDisplayControls";
import { readLiveDiffLayout, readLiveDiffWrap } from "../lib/liveDiffPreferences";
import type { DiffLayout } from "./diff/DiffRowsView";
import { useOptionalContextMenu } from "./contextMenu/ContextMenuProvider";
import { resolveContextMenuTarget } from "./contextMenu/targets";

function CenterStageCode({ content, path, language, wrap }: { content: string; path: string; language?: string; wrap: boolean }) {
  const resolvedLanguage = normalizeLanguage(language ?? "") ?? languageFromPath(path);
  const { lines, onVisibleRangeChange } = useShikiLines(content, resolvedLanguage);
  return <VirtualizedLineSurface lines={lines} wrap={wrap} onVisibleRangeChange={onVisibleRangeChange} />;
}

function diffLineClass(line: string): string | undefined {
  if (line.startsWith("+")) return "bg-[rgba(61,186,110,0.1)] text-[rgba(155,220,182,0.9)]";
  if (line.startsWith("-")) return "bg-[rgba(217,85,85,0.1)] text-[rgba(232,165,165,0.9)]";
  if (line.startsWith("@@")) return "text-[var(--mode-accent)]";
  return "text-[var(--text-secondary)]";
}

function CenterStageDiff({ diff, layout, wrap }: { diff: string; layout: DiffLayout; wrap: boolean }) {
  const rawLines = useMemo(() => diff.replace(/\r\n/g, "\n").split("\n"), [diff]);
  const lines = useMemo<TokenLine[]>(
    () => rawLines.map((text) => (text.length > 0 ? [{ text }] : [])),
    [rawLines],
  );
  // Rendered rows are not virtualized, so an unusually large patch keeps the
  // plain virtualized surface rather than building a row per line.
  if (isPatchTooLargeToRender(diff)) {
    return <VirtualizedLineSurface lines={lines} showLineNumbers={false} lineClassName={(index) => diffLineClass(rawLines[index] ?? "")} />;
  }
  return <PatchView patch={diff} layout={layout} wrap={wrap} />;
}

/**
 * Prose, virtualized. A reasoning stream routinely runs to six figures of
 * characters, so it goes through the same line surface as code rather than a
 * plain scrolling div.
 */
function CenterStageText({ content }: { content: string }) {
  const lines = useMemo<TokenLine[]>(
    () =>
      content
        .replace(/\r\n/g, "\n")
        .split("\n")
        .map((text) => (text.length > 0 ? [{ text }] : [])),
    [content],
  );
  return (
    <VirtualizedLineSurface
      lines={lines}
      showLineNumbers={false}
      lineClassName={() => "text-[var(--text-secondary)]"}
    />
  );
}

/**
 * Focused read-only overlay for expanding a file's code or a diff out of the
 * viewport. No tab strip, no persistence — closing it discards all state;
 * reopening re-reads from the payload the caller passed.
 */
export function CenterStageCard() {
  const payload = useCenterStageStore((state) => state.payload);
  const close = useCenterStageStore((state) => state.closeCenterStage);
  const contextMenu = useOptionalContextMenu();
  const [wrapCode, setWrapCode] = useState(false);
  const [diffLayout, setDiffLayout] = useState<DiffLayout>(readLiveDiffLayout);
  const [diffWrap, setDiffWrap] = useState(readLiveDiffWrap);
  const [fileMenuOpen, setFileMenuOpen] = useState(false);
  const fileActionsRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    setWrapCode(false);
    setFileMenuOpen(false);
    setDiffLayout(readLiveDiffLayout());
    setDiffWrap(readLiveDiffWrap());
  }, [payload]);

  const overlayRef = useDismissableOverlay<HTMLDivElement>(Boolean(payload), close, {
    // Escape closes the file-actions menu first, not the menu AND its parent modal.
    dismissOnEscape: !fileMenuOpen,
  });

  if (!payload) return null;

  const heading = centerStageHeading(payload);
  const codeWrapAvailable = payload.kind === "code" && payload.content.length <= MAX_HIGHLIGHT_CHARS;
  const largeDiff = payload.kind === "diff" && isPatchTooLargeToRender(payload.diff);
  const openFileActions = () => {
    const button = fileActionsRef.current;
    if (!button || !contextMenu) return;
    const target = resolveContextMenuTarget(button);
    if (!target || target.kind !== "code-editor") throw new Error("This source has no file actions.");
    const rect = button.getBoundingClientRect();
    setFileMenuOpen(true);
    contextMenu.openContextMenu(target, {
      x: rect.right - 215,
      y: rect.bottom + 5,
      targetElement: button,
      onClose: () => setFileMenuOpen(false),
    });
  };

  return (
    <div
      ref={overlayRef}
      data-center-stage-overlay="true"
      className="fixed inset-0 z-[200] flex items-center justify-center bg-[rgba(11,11,13,0.62)] backdrop-blur-sm"
    >
      <div
        data-center-stage-card="true"
        data-center-stage-kind={payload.kind}
        data-code-panel={payload.kind === "code" ? "true" : undefined}
        data-code-mode-file={payload.kind === "code" ? payload.path : undefined}
        data-context-session-id={payload.kind === "code" ? payload.sessionId : undefined}
        data-cd-entity="centerStage"
        data-cd-entity-id={`${payload.kind}:${heading}`}
        className="flex h-[80vh] w-[86vw] max-w-[1100px] flex-col overflow-hidden rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.92)] shadow-[0_28px_64px_rgba(0,0,0,0.55)]"
      >
        <div className="flex h-11 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-4">
          <span className="mono truncate text-ui font-semibold text-[var(--text-primary)]">{heading}</span>
          <span className="mono ml-2 shrink-0 rounded-control bg-[rgba(231,229,224,0.12)] px-1.5 py-0.5 text-micro uppercase tracking-[0.5px] text-[var(--mode-accent)]">
            read-only
          </span>
          <div className="ml-auto flex shrink-0 items-center gap-1.5">
            {payload.kind === "code" && <>
              {payload.sessionId && <button
                type="button"
                ref={fileActionsRef}
                data-code-file-actions
                title="File options: Explorer, default application, copy path"
                aria-label="File options"
                aria-haspopup="menu"
                disabled={!contextMenu}
                onClick={openFileActions}
                className="flex h-6 shrink-0 items-center gap-1 rounded-control border border-[var(--glass-border)] px-2 text-meta text-[var(--text-secondary)] hover:text-[var(--mode-accent)]"
              ><FolderOpen size={13}/><ChevronDown size={11}/></button>}
              <WrapToggleButton codePanel wrap={wrapCode && codeWrapAvailable}
                onToggle={() => setWrapCode((current) => !current)}
                disabled={!codeWrapAvailable}
                disabledReason="Wrapping is unavailable for large files because it disables line virtualization" />
            </>}
            {payload.kind === "diff" && <DiffDisplayControls
              layout={diffLayout} wrap={diffWrap} onLayoutChange={setDiffLayout} onWrapChange={setDiffWrap}
              showLayout={!largeDiff} wrapDisabled={largeDiff}
            />}
          <button
            type="button"
            data-center-stage-close="true"
            title="Close (Esc)"
            onClick={close}
            className="flex h-7 w-7 items-center justify-center rounded-control border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--status-red)]"
          >
            <X size={14} />
          </button>
          </div>
        </div>
        <div className="min-h-0 flex-1 py-1.5" aria-readonly="true" data-read-only="true">
          {payload.kind === "code" ? (
            <CenterStageCode content={payload.content} path={payload.path}
              language={payload.language} wrap={wrapCode && codeWrapAvailable} />
          ) : payload.kind === "diff" ? (
            <CenterStageDiff diff={payload.diff} layout={diffLayout} wrap={diffWrap && !largeDiff} />
          ) : (
            <CenterStageText content={payload.content} />
          )}
        </div>
      </div>
    </div>
  );
}
