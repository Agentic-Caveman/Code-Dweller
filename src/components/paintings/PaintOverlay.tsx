import { useCallback, useEffect, useRef, useState } from "react";
import {
  Crosshair,
  Eye,
  LayoutTemplate,
  Lock,
  LockOpen,
  Redo2,
  Send,
  Undo2,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import { captureAppFrame, paintingSave, paintingSaveAsset, type CapturedFrame } from "../../ipc/paintings";
import { suppressNativeSurfaces } from "../../lib/nativeOverlaySuppression";
import {
  buildPaintingManifest,
  markBounds,
  rankAnchorMatches,
  snapshotEntityAnchors,
  type AnchorMatch,
  type EntityAnchor,
  type Painting,
  type PaintingObject,
} from "../../lib/paintingModel";
import { bakeToPng } from "./markRendering";
import { PaintingLayer } from "./PaintingLayer";
import { PaintingTextEditor } from "./PaintingTextEditor";
import { StylePanel } from "./StylePanel";
import { usePaintingCanvas, type PaintingTool } from "./usePaintingCanvas";
import {
  DRAWING_TOOL_BY_KEY,
  DRAWING_TOOLS,
  SharedDrawingToolButtons,
  ToolbarSeparator,
  TOOLBAR_SHELL,
} from "./SharedPaintingToolbar";
import { useSessionUiStore } from "../../stores/sessionUiStore";
import { focusedChatHistoryStore } from "../../stores/surfaceFocusStore";
import { describeError } from "../../lib/describeError";
import { containedFrameRect } from "./containedFrameGeometry";

/**
 * Paint the Cave: freeze the current app frame, annotate it with Excalidraw-
 * grade hand-drawn marks, then hand the marks to the agent (composer
 * attachment) or save to the Cave Wall. Escape is never destructive — it
 * walks the ladder (commit text → finalize line → cancel draft → exit point
 * editing → deselect). Closing with marks present asks first.
 * Entry: Ctrl+Alt+P.
 */

/** Shared DRAWING_TOOLS identity keeps overlay keyboard map aligned with the dual-surface tray. */
type SharedDrawingTool = (typeof DRAWING_TOOLS)[number]["tool"];
const TOOL_BY_KEY: Record<string, SharedDrawingTool & PaintingTool> = DRAWING_TOOL_BY_KEY;

type OverlayState =
  | { step: "closed" }
  | { step: "detachedWarning" }
  | { step: "capturing" }
  | { step: "ready"; frame: CapturedFrame; anchors: EntityAnchor[]; fitToViewport?: boolean }
  | { step: "error"; message: string };

/** Where a supplied frame came from, when it was not a freeze of the app. */
export interface PaintProvenance {
  surface: "browser";
  url: string | null;
  /** The element the user had picked when the freeze was taken, if any. */
  element?: {
    html: string;
    selector: string;
    generation: number;
  };
}

function buildPainting(input: {
  title: string;
  frame: CapturedFrame;
  anchors: EntityAnchor[];
  objects: PaintingObject[];
  counters: Record<string, number>;
  incognito: boolean;
  provenance?: PaintProvenance | null;
}): Painting {
  const objectAnchors: Record<string, AnchorMatch[]> = {};
  for (const object of input.objects) {
    if (object.mark.kind === "redact") continue;
    const matches = rankAnchorMatches(markBounds(object.mark), input.anchors);
    if (matches.length > 0) objectAnchors[object.id] = matches;
  }
  return {
    title: input.title,
    source: input.provenance
      ? {
          kind: "overlay",
          surface: input.provenance.surface,
          url: input.provenance.url ?? undefined,
          element: input.provenance.element,
        }
      : { kind: "overlay", surface: "app" },
    frame: {
      assetId: "",
      // Derived from the capture itself — the live window may have been
      // resized (or UI-zoomed) since the freeze, and mark coordinates are in
      // captured-frame css px.
      cssWidth: input.frame.physicalWidth / input.frame.devicePixelRatio,
      cssHeight: input.frame.physicalHeight / input.frame.devicePixelRatio,
      devicePixelRatio: input.frame.devicePixelRatio,
      capturedAt: input.frame.capturedAt,
    },
    objects: input.objects,
    objectAnchors,
    labelCounters: input.counters,
    privacy: {
      incognito: input.incognito,
      redactionsApplied: input.objects.some((object) => object.mark.kind === "redact"),
    },
  };
}

export function PaintOverlay() {
  const [state, setState] = useState<OverlayState>({ step: "closed" });
  const [showOutlines, setShowOutlines] = useState(false);
  const [busy, setBusy] = useState<null | "send" | "save">(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [confirmClose, setConfirmClose] = useState(false);
  // Zooms the painting layer only — the frozen frame underneath keeps its own
  // scale, so this sets the drawing size of new marks.
  const [paintZoom, setPaintZoom] = useState(1);
  // Hide parks the painting and hands the app back live; Show re-freezes the
  // current screen under the existing marks.
  const [hidden, setHidden] = useState(false);
  const [provenance, setProvenance] = useState<PaintProvenance | null>(null);

  // While the overlay is up, the live browser's child webview has to stand
  // down: the OS composites it above the page, so marks drawn here would land
  // beneath it. Released when the overlay closes or is temporarily hidden.
  const overlayShowing = state.step !== "closed" && !hidden;
  useEffect(() => {
    if (!overlayShowing) return;
    return suppressNativeSurfaces();
  }, [overlayShowing]);
  const svgRef = useRef<SVGSVGElement | null>(null);

  const canvas = usePaintingCanvas({ zoom: paintZoom });
  const { tool, setTool, undo, redo, deleteSelected, setSelectedId, selectedIds, editingText } = canvas;

  const reset = useCallback(() => {
    setState({ step: "closed" });
    setShowOutlines(false);
    setBusy(null);
    setNotice(null);
    setConfirmClose(false);
    setPaintZoom(1);
    setHidden(false);
    canvas.setObjects([]);
  }, [canvas]);

  /** Closing with marks present must be deliberate — never a stray keypress. */
  const requestClose = useCallback(() => {
    if (state.step === "ready" && canvas.objects.length > 0) setConfirmClose(true);
    else reset();
  }, [state.step, canvas.objects.length, reset]);

  const beginCapture = useCallback(() => {
    const anchors = snapshotEntityAnchors();
    setState({ step: "capturing" });
    requestAnimationFrame(() =>
      requestAnimationFrame(() => {
        void captureAppFrame()
          .then((frame) => setState({ step: "ready", frame, anchors }))
          .catch((error) =>
            setState({ step: "error", message: describeError(error) }),
          );
      }),
    );
  }, []);

  /** Bring the painting back over a fresh freeze of whatever the user did meanwhile. */
  const showAgain = useCallback(() => {
    setHidden(false);
    beginCapture();
  }, [beginCapture]);

  const activate = useCallback(
    (supplied?: { frame: CapturedFrame; provenance?: PaintProvenance | null; fitToViewport?: boolean }) => {
      canvas.setObjects([]);
      setNotice(null);
      // A supplied frame is already a freeze of something specific (the browser
      // child), so skip the app capture and its detached-panel caveat entirely.
      if (supplied?.frame) {
        setProvenance(supplied.provenance ?? null);
        setState({ step: "ready", frame: supplied.frame, anchors: [], fitToViewport: supplied.fitToViewport });
        return;
      }
      setProvenance(null);
      const panels = useSessionUiStore.getState().panels;
      const hasDetached = Object.values(panels).some((panel) => panel.mode === "detached");
      if (hasDetached) setState({ step: "detachedWarning" });
      else beginCapture();
    },
    [beginCapture, canvas],
  );

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.ctrlKey && event.altKey && event.key.toLowerCase() === "p") {
        event.preventDefault();
        if (state.step === "closed") activate();
        else requestClose();
        return;
      }
      if (hidden) return; // the app underneath is live — keys belong to it
      if (state.step !== "ready") {
        if (event.key === "Escape" && state.step !== "closed") {
          event.preventDefault();
          reset(); // nothing drawn yet in warning/error states
        }
        return;
      }
      if (editingText) return; // the editor owns its keys
      if (event.key === "Escape") {
        event.preventDefault();
        if (confirmClose) setConfirmClose(false);
        else canvas.escape(); // never closes, never deletes
        return;
      }
      if (event.key === "Enter" && canvas.multiActive) {
        event.preventDefault();
        canvas.finalizeMulti();
        return;
      }
      if ((event.key === "Delete" || event.key === "Backspace") && selectedIds.length > 0) {
        event.preventDefault();
        deleteSelected();
        return;
      }
      if (event.ctrlKey && !event.shiftKey && event.key.toLowerCase() === "z") {
        event.preventDefault();
        undo();
        return;
      }
      if ((event.ctrlKey && event.key.toLowerCase() === "y") || (event.ctrlKey && event.shiftKey && event.key.toLowerCase() === "z")) {
        event.preventDefault();
        redo();
        return;
      }
      if (!event.ctrlKey && !event.altKey && TOOL_BY_KEY[event.key]) {
        setTool(TOOL_BY_KEY[event.key]);
        setSelectedId(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [state.step, hidden, activate, requestClose, reset, confirmClose, editingText, selectedIds, canvas, deleteSelected, undo, redo, setTool, setSelectedId]);

  // The Tools drawer's Cave Painting entry opens the overlay without the
  // keyboard shortcut. Two rAFs in beginCapture let the drawer unmount first.
  useEffect(() => {
    const onOpen = (event: Event) => {
      if (state.step !== "closed") return;
      const detail = (event as CustomEvent<{
        frame?: CapturedFrame;
        provenance?: PaintProvenance | null;
        fitToViewport?: boolean;
      }>).detail;
      activate(detail?.frame ? { frame: detail.frame, provenance: detail.provenance, fitToViewport: detail.fitToViewport } : undefined);
    };
    window.addEventListener("cave-paintings:open", onOpen);
    return () => window.removeEventListener("cave-paintings:open", onOpen);
  }, [state.step, activate]);

  const sendToAgent = useCallback(async () => {
    if (state.step !== "ready" || busy) return;
    setBusy("send");
    try {
      const incognito = focusedChatHistoryStore()?.getState().incognito ?? false;
      const painting = buildPainting({
        title: `Painted screen ${new Date().toLocaleTimeString()}`,
        frame: state.frame,
        anchors: state.anchors,
        objects: canvas.objects,
        counters: canvas.counters,
        incognito,
        provenance,
      });
      // Attach the annotated raster too; the send path delivers it to the model
      // when the active model supports vision, and the manifest carries it
      // otherwise.
      const baked = await bakeToPng({
        frameBase64: state.frame.pngBase64,
        physicalWidth: state.frame.physicalWidth,
        physicalHeight: state.frame.physicalHeight,
        devicePixelRatio: state.frame.devicePixelRatio,
        marks: canvas.objects.map((object) => object.mark),
        marksScale: paintZoom,
        containerLookup: canvas.lookup,
      });
      await focusedChatHistoryStore()?.getState().addPaintingAttachment({
        manifest: buildPaintingManifest(painting),
        imageBase64: baked,
        title: painting.title,
        objectCount: canvas.objects.length,
        imageMeta: {
          width: state.frame.physicalWidth,
          height: state.frame.physicalHeight,
          mimeType: "image/png",
          byteLength: Math.floor((baked.length * 3) / 4),
          source: "painting",
        },
        hasUsefulAnchors: Object.keys(painting.objectAnchors).length > 0,
      });
      reset();
    } catch (error) {
      setNotice(`Send failed: ${describeError(error)}`);
      setBusy(null);
    }
  }, [state, busy, canvas, reset]);

  const saveToWall = useCallback(async () => {
    if (state.step !== "ready" || busy) return;
    setBusy("save");
    try {
      const incognito = focusedChatHistoryStore()?.getState().incognito ?? false;
      const bakedFrame = await bakeToPng({
        frameBase64: state.frame.pngBase64,
        physicalWidth: state.frame.physicalWidth,
        physicalHeight: state.frame.physicalHeight,
        devicePixelRatio: state.frame.devicePixelRatio,
        marks: canvas.objects.map((object) => object.mark),
        marksScale: paintZoom,
        redactionsOnly: true,
      });
      const editable = canvas.objects.filter((object) => object.mark.kind !== "redact");
      const painting = buildPainting({
        title: `Painting ${new Date().toLocaleString()}`,
        frame: state.frame,
        anchors: state.anchors,
        objects: editable,
        counters: canvas.counters,
        incognito,
      });
      const summary = await paintingSave(null, { schemaVersion: 1, painting: painting as unknown as Record<string, unknown> });
      const asset = await paintingSaveAsset(summary.id, bakedFrame);
      painting.frame = { ...painting.frame!, assetId: asset.assetId };
      painting.thumbnailAssetId = asset.assetId;
      await paintingSave(summary.id, { schemaVersion: 1, painting: painting as unknown as Record<string, unknown> });
      setNotice("Saved to Cave Wall");
      setBusy(null);
    } catch (error) {
      setNotice(`Save failed: ${describeError(error)}`);
      setBusy(null);
    }
  }, [state, busy, canvas]);

  if (state.step === "closed") return null;

  if (state.step === "detachedWarning") {
    return (
      <div className="fixed inset-0 z-[400] flex items-center justify-center bg-[rgba(11,11,13,0.7)]">
        <div className="max-w-[440px] rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.96)] p-5">
          <div className="mono mb-2 text-ui font-semibold uppercase tracking-[1.5px] text-[var(--accent-gold)]">
            Detached panels are not included in this capture
          </div>
          <p className="mb-4 text-body leading-[1.6] text-[var(--text-secondary)]">
            One or more panels are open in separate windows. Paint the Cave captures the main window
            only, so those panels will be missing from the frozen frame.
          </p>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={reset}
              className="mono rounded-panel border border-[var(--glass-border)] px-3 py-1.5 text-ui text-[var(--text-secondary)]"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={beginCapture}
              className="mono rounded-panel border border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(231,229,224,0.12)] px-3 py-1.5 text-ui font-semibold text-[var(--mode-accent)]"
            >
              Continue
            </button>
          </div>
        </div>
      </div>
    );
  }

  if (state.step === "capturing") return null;

  if (state.step === "error") {
    return (
      <div className="fixed inset-0 z-[400] flex items-center justify-center bg-[rgba(11,11,13,0.7)]" onClick={reset}>
        <div className="mono max-w-[520px] rounded-overlay border border-[rgba(217,85,85,0.4)] bg-[rgba(22,22,25,0.96)] p-5 text-body text-[var(--status-red)]">
          Capture failed: {state.message}
          <div className="mt-2 text-[var(--text-muted)]">Click anywhere or press Esc to dismiss.</div>
        </div>
      </div>
    );
  }

  if (hidden) {
    return (
      <div className="fixed right-4 top-4 z-[400]">
        <button
          type="button"
          title="Bring the painting back over a fresh capture of the current screen"
          onClick={showAgain}
          className="mono flex h-8 items-center gap-1.5 rounded-surface border border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(22,22,25,0.94)] px-3 text-meta font-semibold uppercase tracking-[0.5px] text-[var(--mode-accent)] shadow-[0_12px_36px_rgba(0,0,0,0.5)]"
        >
          <Eye size={13} />
          Show painting ({canvas.objects.length})
        </button>
      </div>
    );
  }

  const { frame, anchors, fitToViewport = false } = state;
  // Captured-frame css size, derived from the capture itself (not the live
  // window, which may have been resized since the freeze).
  const frameCssWidth = frame.physicalWidth / frame.devicePixelRatio;
  const frameCssHeight = frame.physicalHeight / frame.devicePixelRatio;
  // Overlay marks live in CAPTURED-FRAME css px (frameCssWidth space): that
  // is what the bake (dpr × paintZoom) and Cave Wall reopen assume. Pointer
  // clientX/Y are rendered viewport px, which equal frame px only at 100% UI
  // zoom with an unresized window — so map through the svg's live bounding
  // rect. The svg's viewBox pins its user units to the same frame space, so
  // what the pointer places is exactly what renders (no drift under
  // documentElement.style.zoom, and marks stay glued to the stretched frame
  // image if the window is resized after capture).
  const framePoint = (event: React.PointerEvent | React.MouseEvent) => {
    const rect = svgRef.current?.getBoundingClientRect();
    const image = fitToViewport && rect
      ? containedFrameRect(rect.width, rect.height, frameCssWidth, frameCssHeight)
      : { left: 0, top: 0, width: rect?.width ?? frameCssWidth, height: rect?.height ?? frameCssHeight };
    const sx = image.width > 0 ? frameCssWidth / image.width : 1;
    const sy = image.height > 0 ? frameCssHeight / image.height : 1;
    return {
      x: ((event.clientX - (rect?.left ?? 0) - image.left) * sx) / paintZoom,
      y: ((event.clientY - (rect?.top ?? 0) - image.top) * sy) / paintZoom,
    };
  };
  // Frame px → overlay-local css px (the coordinate space of HTML siblings
  // like the text editor). Inverse of the rendered↔logical UI-zoom factor.
  const frameToLocalScale = () => {
    const svg = svgRef.current;
    const rect = svg?.getBoundingClientRect();
    const image = fitToViewport && rect
      ? containedFrameRect(rect.width, rect.height, frameCssWidth, frameCssHeight)
      : { left: 0, top: 0, width: rect?.width ?? frameCssWidth, height: rect?.height ?? frameCssHeight };
    const renderToLocalX = svg && rect && rect.width > 0 ? svg.clientWidth / rect.width : 1;
    const renderToLocalY = svg && rect && rect.height > 0 ? svg.clientHeight / rect.height : 1;
    return {
      x: image.width * renderToLocalX / frameCssWidth,
      y: image.height * renderToLocalY / frameCssHeight,
      left: image.left * renderToLocalX,
      top: image.top * renderToLocalY,
    };
  };
  const modifiers = (event: React.PointerEvent) => ({ ctrlKey: event.ctrlKey, altKey: event.altKey });
  const showBindingHint = tool === "arrow" || tool === "line" || canvas.multiActive;

  return (
    <div data-paint-overlay="true" className="fixed inset-0 z-[400] select-none bg-[#0b0b0d]">
      <img
        src={`data:image/png;base64,${frame.pngBase64}`}
        alt="Frozen app frame"
        className={`absolute inset-0 h-full w-full ${fitToViewport ? "object-contain" : ""}`}
        draggable={false}
      />
      <div className="pointer-events-none absolute inset-0 border-2 border-[rgba(255,92,56,0.55)]" />
      <svg
        ref={svgRef}
        viewBox={`0 0 ${frameCssWidth} ${frameCssHeight}`}
        preserveAspectRatio={fitToViewport ? "xMidYMid meet" : "none"}
        className={`absolute inset-0 h-full w-full ${tool === "select" ? "cursor-default" : "cursor-crosshair"}`}
        onPointerDown={(event) => {
          event.currentTarget.setPointerCapture(event.pointerId);
          canvas.handlePointerDown(framePoint(event), modifiers(event));
        }}
        onPointerMove={(event) => canvas.handlePointerMove(framePoint(event), modifiers(event))}
        onPointerUp={(event) => canvas.handlePointerUp(framePoint(event), modifiers(event))}
        onDoubleClick={(event) => {
          if (canvas.multiActive) canvas.finalizeMulti();
          else canvas.handleDoubleClick(framePoint(event));
        }}
      >
        {showOutlines &&
          anchors.map((anchor, index) => (
            <g key={`${anchor.entityId}-${index}`}>
              <rect
                x={anchor.rect.x}
                y={anchor.rect.y}
                width={anchor.rect.width}
                height={anchor.rect.height}
                fill="none"
                stroke="rgba(var(--mode-accent-rgb),0.85)"
                strokeWidth={1.5}
                strokeDasharray="6 4"
              />
              <text x={anchor.rect.x + 6} y={anchor.rect.y + 16} fill="rgba(var(--mode-accent-rgb),0.85)" fontSize={11} fontFamily="monospace">
                {anchor.entityId}
              </text>
            </g>
          ))}
        <g transform={`scale(${paintZoom})`}>
          <PaintingLayer
            objects={canvas.objects}
            draft={canvas.draft}
            selectedIds={canvas.selectedIds}
            selectedMark={canvas.selectedMark}
            marquee={canvas.marquee}
            bindCandidateId={canvas.bindCandidateId}
            zoom={paintZoom}
            showLabels={showOutlines}
            editingLabel={
              editingText
                ? {
                    containerId: editingText.containerId,
                    existingId: editingText.existingId,
                    value: editingText.value,
                    fontSize: canvas.style.fontSize,
                  }
                : null
            }
            lookup={canvas.lookup}
          />
        </g>
      </svg>

      {editingText && (() => {
        // The editor is an HTML sibling of the svg, so its px are overlay-local
        // css px — convert from frame space or it drifts under UI zoom exactly
        // like the marks used to.
        const s = frameToLocalScale();
        return (
          <PaintingTextEditor
            editing={{ ...editingText, x: s.left + editingText.x * paintZoom * s.x, y: s.top + editingText.y * paintZoom * s.y }}
            fontSize={canvas.style.fontSize * paintZoom * s.x}
            color={canvas.style.strokeColor}
            onChange={(value) => canvas.setEditingText({ ...editingText, value })}
            onCommit={canvas.commitEditingText}
          />
        );
      })()}

      <div className="absolute left-4 top-16">
        <StylePanel style={canvas.style} onChange={canvas.setStyle} />
      </div>

      <div className="absolute left-1/2 top-4 flex -translate-x-1/2 flex-col items-center gap-1">
        <div className={TOOLBAR_SHELL.trayClass} data-testid="overlay-painting-toolbar-tray">
          <SharedDrawingToolButtons
            activeTool={tool}
            onSelect={(option) => {
              setTool(option);
              setSelectedId(null);
            }}
          />
          <button
            type="button"
            title={canvas.toolLocked ? "Tool stays active after drawing (click to release)" : "Keep tool active after drawing"}
            onClick={() => canvas.setToolLocked(!canvas.toolLocked)}
            className={`flex h-8 w-8 items-center justify-center rounded-panel transition ${
              canvas.toolLocked ? "bg-[rgba(var(--mode-accent-rgb),0.18)] text-[var(--mode-accent)]" : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            }`}
          >
            {canvas.toolLocked ? <Lock size={14} /> : <LockOpen size={14} />}
          </button>
          <ToolbarSeparator />
          <button
            type="button"
            title="Alignment check: outlines entity anchors over the captured pixels (dev)"
            onClick={() => setShowOutlines((value) => !value)}
            className={`flex h-8 w-8 items-center justify-center rounded-panel transition ${
              showOutlines ? "bg-[rgba(var(--mode-accent-rgb),0.18)] text-[var(--mode-accent)]" : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            }`}
          >
            <Crosshair size={15} />
          </button>
          <button
            type="button"
            title="Zoom the painting layer out (frame underneath is unaffected)"
            onClick={() => setPaintZoom((value) => Math.max(0.25, Math.round(value / 1.25 / 0.05) * 0.05))}
            className="flex h-8 w-8 items-center justify-center rounded-panel text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
          >
            <ZoomOut size={15} />
          </button>
          <button
            type="button"
            title="Zoom the painting layer in (frame underneath is unaffected)"
            onClick={() => setPaintZoom((value) => Math.min(4, Math.round((value * 1.25) / 0.05) * 0.05))}
            className="flex h-8 w-8 items-center justify-center rounded-panel text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
          >
            <ZoomIn size={15} />
          </button>
          <button
            type="button"
            title="Hide the painting and work with the live app; Show re-freezes the screen"
            onClick={() => setHidden(true)}
            className="flex h-8 w-8 items-center justify-center rounded-panel text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
          >
            <Eye size={15} />
          </button>
          <button type="button" title="Undo (Ctrl+Z)" onClick={undo} className="flex h-8 w-8 items-center justify-center rounded-panel text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]">
            <Undo2 size={15} />
          </button>
          <button type="button" title="Redo (Ctrl+Y)" onClick={redo} className="flex h-8 w-8 items-center justify-center rounded-panel text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]">
            <Redo2 size={15} />
          </button>
          <ToolbarSeparator />
          <button
            type="button"
            title="Send annotations to the agent"
            disabled={busy !== null}
            onClick={() => void sendToAgent()}
            className="flex h-8 items-center gap-1.5 rounded-panel bg-[rgba(var(--mode-accent-rgb),0.16)] px-2.5 text-[var(--mode-accent)] transition disabled:opacity-50"
          >
            <Send size={14} />
            <span className="mono text-meta font-semibold uppercase tracking-[0.5px]">{busy === "send" ? "Attaching…" : "Send to Agent"}</span>
          </button>
          <button
            type="button"
            title="Save to Cave Wall (redactions baked into stored pixels)"
            disabled={busy !== null}
            onClick={() => void saveToWall()}
            className="flex h-8 items-center gap-1.5 rounded-panel px-2.5 text-[var(--text-secondary)] transition hover:text-[var(--text-primary)] disabled:opacity-50"
          >
            <LayoutTemplate size={14} />
            <span className="mono text-meta font-semibold uppercase tracking-[0.5px]">{busy === "save" ? "Saving…" : "Save"}</span>
          </button>
          <button type="button" title="Close overlay" onClick={requestClose} className="flex h-8 w-8 items-center justify-center rounded-panel text-[var(--text-secondary)] transition hover:text-[var(--status-red)]">
            <X size={15} />
          </button>
        </div>
        {showBindingHint && (
          <div className="mono rounded-panel border border-[var(--glass-border)] bg-[rgba(22,22,25,0.85)] px-2.5 py-1 text-meta text-[var(--text-muted)]">
            Drop inside a shape to pin the tip there · near an edge to attach at the border · hold{" "}
            <kbd className="rounded bg-[rgba(255,255,255,0.06)] px-1">Ctrl</kbd> for no attachment
            {canvas.multiActive && (
              <>
                {" "}· click to bend · <kbd className="rounded bg-[rgba(255,255,255,0.06)] px-1">Enter</kbd>/
                <kbd className="rounded bg-[rgba(255,255,255,0.06)] px-1">Esc</kbd> to finish
              </>
            )}
          </div>
        )}
      </div>

      {confirmClose && (
        <div className="absolute inset-0 z-20 flex items-center justify-center bg-[rgba(11,11,13,0.6)]">
          <div className="max-w-[380px] rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.97)] p-5">
            <div className="mono mb-2 text-ui font-semibold uppercase tracking-[1.5px] text-[var(--accent-gold)]">
              Discard {canvas.objects.length} mark(s)?
            </div>
            <p className="mb-4 text-body leading-[1.6] text-[var(--text-secondary)]">
              Closing throws this painting away. Send it to the agent or Save it to the Cave Wall to keep it.
            </p>
            <div className="flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setConfirmClose(false)}
                className="mono rounded-panel border border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(231,229,224,0.12)] px-3 py-1.5 text-ui font-semibold text-[var(--mode-accent)]"
              >
                Keep painting
              </button>
              <button
                type="button"
                onClick={reset}
                className="mono rounded-panel border border-[rgba(217,85,85,0.5)] bg-[rgba(217,85,85,0.1)] px-3 py-1.5 text-ui font-semibold text-[var(--status-red)]"
              >
                Discard
              </button>
            </div>
          </div>
        </div>
      )}

      {notice && (
        <div role="status" className="mono absolute right-4 top-16 max-w-[380px] rounded-surface border border-[var(--glass-border)] bg-[rgba(22,22,25,0.92)] px-3 py-1.5 text-meta text-[var(--text-muted)]">
          {notice}
        </div>
      )}
    </div>
  );
}
