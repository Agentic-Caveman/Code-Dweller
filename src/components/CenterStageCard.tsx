import { useMemo } from "react";
import { X } from "lucide-react";
import { useDismissableOverlay } from "../lib/useDismissableOverlay";
import { centerStageHeading, useCenterStageStore } from "../stores/centerStageStore";
import { VirtualizedCode, VirtualizedLineSurface } from "./ui/VirtualizedLineSurface";
import type { TokenLine } from "../lib/lineTokenModel";
import { PatchView, isPatchTooLargeToRender } from "./diff/PatchView";

function languageFromPath(path: string): string {
  const ext = path.split(".").pop()?.toLowerCase();
  const map: Record<string, string> = {
    css: "css",
    html: "html",
    js: "javascript",
    jsx: "jsx",
    json: "json",
    md: "markdown",
    py: "python",
    rs: "rust",
    ts: "typescript",
    tsx: "tsx",
    yml: "yaml",
    yaml: "yaml",
  };
  return (ext && map[ext]) || "text";
}

function diffLineClass(line: string): string | undefined {
  if (line.startsWith("+")) return "bg-[rgba(61,186,110,0.1)] text-[rgba(155,220,182,0.9)]";
  if (line.startsWith("-")) return "bg-[rgba(217,85,85,0.1)] text-[rgba(232,165,165,0.9)]";
  if (line.startsWith("@@")) return "text-[var(--mode-accent)]";
  return "text-[var(--text-secondary)]";
}

function CenterStageDiff({ diff }: { diff: string }) {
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
  return <PatchView patch={diff} />;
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

  const overlayRef = useDismissableOverlay<HTMLDivElement>(Boolean(payload), close);

  if (!payload) return null;

  const heading = centerStageHeading(payload);

  return (
    <div
      ref={overlayRef}
      data-center-stage-overlay="true"
      className="fixed inset-0 z-[200] flex items-center justify-center bg-[rgba(11,11,13,0.62)] backdrop-blur-sm"
    >
      <div
        data-center-stage-card="true"
        data-center-stage-kind={payload.kind}
        data-cd-entity="centerStage"
        data-cd-entity-id={`${payload.kind}:${heading}`}
        className="flex h-[80vh] w-[86vw] max-w-[1100px] flex-col overflow-hidden rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.92)] shadow-[0_28px_64px_rgba(0,0,0,0.55)]"
      >
        <div className="flex h-11 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-4">
          <span className="mono truncate text-ui font-semibold text-[var(--text-primary)]">{heading}</span>
          <span className="mono ml-2 shrink-0 rounded-control bg-[rgba(231,229,224,0.12)] px-1.5 py-0.5 text-micro uppercase tracking-[0.5px] text-[var(--mode-accent)]">
            read-only
          </span>
          <button
            type="button"
            data-center-stage-close="true"
            title="Close (Esc)"
            onClick={close}
            className="ml-auto flex h-7 w-7 items-center justify-center rounded-control border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--status-red)]"
          >
            <X size={14} />
          </button>
        </div>
        <div className="min-h-0 flex-1 py-1.5" aria-readonly="true" data-read-only="true">
          {payload.kind === "code" ? (
            <VirtualizedCode code={payload.content} language={payload.language ?? languageFromPath(payload.path)} />
          ) : payload.kind === "diff" ? (
            <CenterStageDiff diff={payload.diff} />
          ) : (
            <CenterStageText content={payload.content} />
          )}
        </div>
      </div>
    </div>
  );
}
