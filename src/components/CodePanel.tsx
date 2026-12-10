import { ChevronDown, ChevronRight, Code2, Eye, FileText, FolderOpen, Maximize2 } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useCodeModeStoreForSurface } from "../stores/codeModeContext";
import { useCenterStageStore } from "../stores/centerStageStore";
import { useWorkspaceCodeHydration } from "../hooks/useWorkspaceCodeHydration";
import { languageFromPath, MAX_HIGHLIGHT_CHARS } from "../lib/shikiHighlighter";
import { useShikiLines } from "../hooks/useShikiLines";
import { WrapToggleButton } from "./ui/WrapToggleButton";
import { VirtualizedLineSurface } from "./ui/VirtualizedLineSurface";
import { usePlanArtifactStore, planProjectionForSession } from "../stores/planArtifactStore";
import { pathIdentity } from "../lib/deliverableArtifacts";
import { MarkdownView } from "./ui/MarkdownView";
import { useOptionalContextMenu } from "./contextMenu/ContextMenuProvider";
import { resolveContextMenuTarget } from "./contextMenu/targets";
import { parseSourceReference } from "../lib/sourceReference";
import { openAgentRunSource } from "../lib/openAgentRunSource";
import { openCodeSurface } from "../lib/openWorkspaceSurface";
import type { AgentRunSource } from "../ipc/agentRuns";

/**
 * Reading a file is its own surface.
 *
 * This panel is the file viewer and nothing else, and it shares the
 * diff renderer's highlighter and typography so code looks the same wherever
 * it appears.
 */

export function CodePanel() {
  const codeMode = useCodeModeStoreForSurface();
  const path = codeMode((state) => state.activeFilePath);
  const content = codeMode((state) => state.activeFileContent);
  const preview = codeMode((state) => state.activeFilePreview);
  const observation = codeMode((state) => state.activeFileObservation);
  const lastError = codeMode((state) => state.lastError);
  const sessionId = codeMode((state) => state.sessionId);
  const resolvedDocument = usePlanArtifactStore((state) => {
    if (!sessionId || !path) return null;
    const key = pathIdentity(path);
    const matching = planProjectionForSession(state, sessionId).deliverables.filter(
      (item) => pathIdentity(item.path) === key ||
        pathIdentity(item.path).endsWith("/" + key),
    );
    return matching.length === 1 ? matching[0].path : null;
  });
  const focusLine = codeMode((state) => state.codeFocusLine);
  const citationLineOffset = codeMode((state) => state.activeCitationLineOffset);
  const citationPath = codeMode((state) => state.activeCitationPath);
  const pendingDiffs = codeMode((state) => state.pendingDiffs);
  const contextMenu = useOptionalContextMenu();
  const [wrap, setWrap] = useState(false);
  const [rendered, setRendered] = useState(false);
  const root = codeMode((state) => state.tree?.root ?? state.workspaceRoot);
  const isMarkdown = /\.(md|markdown)$/i.test(path ?? "");
  const isHtml = /\.(html|htm)$/i.test(path ?? "");
  const canRender = isMarkdown || isHtml;
  useEffect(() => {
    setRendered(false);
    contextMenu?.closeContextMenu();
  }, [contextMenu, path]);
  const pathParts = path?.replace(/\\/g, "/").split("/").filter(Boolean) ?? [];
  const absolutePreview = Boolean(path && /^(?:[a-z]:[\\/]|[\\/])/i.test(path));
  const rootLabel = root?.replace(/\\/g, "/").replace(/\/$/, "").split("/").pop() || "Workspace";
  const localDocumentLink = (href: string): string => {
    // Explicit ./ and ../ links in a Markdown document are relative to that
    // document, not to the session's project root. Project-relative citations
    // without those prefixes keep using the existing source router unchanged.
    if (!/^\.\.?\//.test(href) || !path) return href;
    const pieces = path.replace(/\\/g, "/").split("/").slice(0, -1);
    for (const piece of href.split("/")) {
      if (piece === "..") pieces.pop();
      else if (piece && piece !== ".") pieces.push(piece);
    }
    return pieces.join("/");
  };

  useWorkspaceCodeHydration(true);
  useEffect(() => {
    // A Files link may be opened before historical Artifacts receipts finish
    // hydrating. Once the owning session's verified document appears, retry
    // the previously failed read against its session-owned artifact path.
    if (!path || !lastError || !resolvedDocument || preview) return;
    void codeMode.getState().selectFile(path);
  }, [codeMode, lastError, path, preview, resolvedDocument]);

  const diff = pendingDiffs.find((entry) => entry.path === path) ?? null;
  const previewTooLarge = Boolean(preview?.tooLarge);
  const language = useMemo(() => languageFromPath(path), [path]);
  const { lines, onVisibleRangeChange } = useShikiLines(previewTooLarge ? "" : content, language);
  const wrapAvailable = content.length <= MAX_HIGHLIGHT_CHARS;
  const effectiveWrap = wrap && wrapAvailable;
  const observedRange = observation
    ? observation.startLine && observation.endLine
      ? `lines ${observation.startLine}-${observation.endLine}`
      : "observed file slice"
    : null;

  return (
    <div
      data-code-panel="true"
      data-code-mode-file={path ?? ""}
      data-context-session-id={sessionId ?? ""}
      data-cd-entity={path ? "file" : undefined}
      data-cd-entity-id={path ? `file:${path}` : undefined}
      data-read-only="true"
      aria-readonly="true"
      // `w-full min-w-0` for the same reason as the Live Diff panel: as a
      // flex item its `min-width: auto` is floored by a long source line, and
      // the surface then clips whatever sits at the right edge.
      className="flex h-full min-h-0 w-full min-w-0 flex-col overflow-hidden bg-[var(--bg-base)]"
    >
      <header className="mono flex h-10 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-3 text-meta text-[var(--text-secondary)]">
        <FileText size={12} className="shrink-0 text-[var(--mode-accent)]" />
        <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto whitespace-nowrap [scrollbar-width:none]" title={root && path && !absolutePreview ? root.replace(/[\\/]$/, "") + "/" + path : path ?? undefined}>
          {!absolutePreview && <span className="shrink-0 text-[var(--text-muted)]">{rootLabel}</span>}
          {pathParts.length ? pathParts.map((part, index) => (
            <span className={index === pathParts.length - 1 ? "flex shrink-0 items-center gap-1 font-semibold text-[var(--text-primary)]" : "flex shrink-0 items-center gap-1"} key={index}>
              <ChevronRight size={12} className="text-[var(--text-muted)]" />
              {part}
            </span>
          )) : <span>No file selected</span>}
        </div>
        {observation && (
          <span
            data-code-observed-read="true"
            className="min-w-0 max-w-[40%] shrink-0 truncate rounded-[var(--r-sm)] border border-[rgba(var(--mode-accent-rgb),0.24)] px-1.5 py-px text-micro text-[var(--mode-accent)]"
            title={`${observation.toolName}${observedRange ? ` · ${observedRange}` : ""}`}
          >
            {observation.toolName} · {observedRange}
          </span>
        )}
        {path && citationPath === path && preview?.message && !preview.tooLarge && (
          <span data-code-citation-slice="true" title={preview.message} className="shrink-0 text-micro text-[var(--text-muted)]">
            Partial source
          </span>
        )}
        {diff && (
          <span className="shrink-0 rounded-[var(--r-sm)] border border-[rgba(var(--mode-accent-rgb),0.24)] px-1.5 py-px text-micro text-[var(--mode-accent)]">
            +{diff.added} -{diff.removed}
          </span>
        )}
        {path && preview && !lastError && <button
          type="button"
          data-code-file-actions
          aria-haspopup="menu"
          title="File options: Explorer, default application, copy path"
          onClick={(event) => {
            if (!contextMenu) throw new Error("ContextMenuProvider is not mounted.");
            const target = resolveContextMenuTarget(event.currentTarget);
            if (!target || target.kind !== "code-editor") throw new Error("This file has no Code menu actions.");
            const rect = event.currentTarget.getBoundingClientRect();
            contextMenu.openContextMenu(target, {
              x: rect.right - 215,
              y: rect.bottom + 5,
              targetElement: event.currentTarget,
              focusFirst: event.detail === 0,
            });
          }}
          className="flex h-6 shrink-0 items-center gap-1 rounded-control border border-[var(--glass-border)] px-2 hover:text-[var(--mode-accent)]"
        ><FolderOpen size={13}/><ChevronDown size={11}/></button>}
        {canRender && !previewTooLarge && !lastError && <button
          type="button"
          data-code-render-toggle={rendered ? "rendered" : "source"}
          title={rendered ? "Show source" : isMarkdown ? "Show rendered Markdown" : "Show static HTML preview"}
          onClick={() => setRendered((value) => !value)}
          className="flex h-6 shrink-0 items-center gap-1 rounded-control border border-[var(--glass-border)] px-2 hover:text-[var(--mode-accent)]"
        >{rendered ? <Code2 size={13}/> : <Eye size={13}/>}<span>{rendered ? "Source" : "Preview"}</span></button>}
        <WrapToggleButton
          codePanel
          wrap={effectiveWrap}
          onToggle={() => setWrap((value) => !value)}
          disabled={!wrapAvailable}
          disabledReason="Wrapping is unavailable for large files because it disables line virtualization"
        />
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
                sessionId: sessionId ?? undefined,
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
        {path && !preview && lastError ? (
          <div role="alert" data-code-file-read-error className="m-3 rounded-panel border border-[rgba(217,83,79,0.4)] p-3 text-sm text-[var(--accent-red,#d9534f)]">
            Could not load this file: {lastError}
          </div>
        ) : previewTooLarge ? (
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
        ) : path && canRender && rendered ? (
          isMarkdown ? (
            <div data-code-rendered-markdown="true" className="h-full overflow-y-auto px-5 py-4">
              <MarkdownView markdown={content} onSourceLink={(href) => {
                const ref = parseSourceReference(href, true);
                if (!ref || !sessionId) return false;
                const source: AgentRunSource = {
                  sourceId: `file-preview:${href}`,
                  toolCallId: `file-preview:${href}`,
                  toolName: "file_preview_citation",
                  sourceKind: ref.url ? "web" : "repository",
                  label: href,
                  sourcePath: ref.path ? localDocumentLink(ref.path) : null,
                  sourceUrl: ref.url ?? null,
                  viewKind: "citation",
                  lineStart: ref.lineStart ?? null,
                  lineEnd: ref.lineEnd ?? null,
                };
                void openAgentRunSource(source, sessionId, root, openCodeSurface)
                  .catch((error) => console.error("[files-preview] failed to open citation", error));
                return true;
              }}/>
            </div>
          ) : (
            // Files is a read-only static inspector, not a second web runtime.
            // Interactive HTML remains in the existing Browser panel.
            <iframe
              data-code-rendered-html="true"
              title={`Static HTML preview: ${path}`}
              sandbox=""
              referrerPolicy="no-referrer"
              className="h-full w-full border-0 bg-white"
              srcDoc={`<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'">${content}`}
            />
          )
        ) : (
          <VirtualizedLineSurface
            lines={lines}
            showLineNumbers
            focusLine={focusLine}
            lineNumberOffset={citationPath === path ? citationLineOffset : 0}
            wrap={effectiveWrap}
            onVisibleRangeChange={onVisibleRangeChange}
          />
        )}
      </div>
    </div>
  );
}
