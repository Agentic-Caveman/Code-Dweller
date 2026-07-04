import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import {
  ArrowUpRight,
  Circle,
  Crosshair,
  Diamond,
  Eye,
  EyeOff,
  LayoutTemplate,
  Lock,
  LockOpen,
  Minus,
  MousePointer2,
  Pencil,
  Redo2,
  Send,
  Square,
  Type,
  Undo2,
  X,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import { captureAppFrame, paintingSave, paintingSaveAsset, type CapturedFrame } from "../../ipc/paintings";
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
import { useSessionUiStore } from "../../stores/sessionUiStore";
import { useChatHistoryStore } from "../../stores/chatHistoryStore";

/**
 * Paint the Cave: freeze the current app frame, annotate it with Excalidraw-
 * grade hand-drawn marks, then hand the marks to the agent (composer
 * attachment) or save to the Cave Wall. Escape is never destructive — it
 * walks the ladder (commit text → finalize line → cancel draft → exit point
 * editing → deselect). Closing with marks present asks first.
 * Entry: Ctrl+Alt+P.
 */

const TOOL_ORDER: Array<{ tool: PaintingTool; icon: ReactNode; label: string; key: string }> = [
  { tool: "select", icon: <MousePointer2 size={15} />, label: "Select / move (1)", key: "1" },
  { tool: "pen", icon: <Pencil size={15} />, label: "Pen (2)", key: "2" },
  { tool: "rect", icon: <Square size={15} />, label: "Rectangle (3)", key: "3" },
  { tool: "ellipse", icon: <Circle size={15} />, label: "Ellipse (4)", key: "4" },
  { tool: "diamond", icon: <Diamond size={15} />, label: "Diamond (5)", key: "5" },
  { tool: "arrow", icon: <ArrowUpRight size={15} />, label: "Arrow (6) — drag for straight, or click-click to place bends (Enter/Esc to finish)", key: "6" },
  { tool: "line", icon: <Minus size={15} />, label: "Line (7) — drag for straight, or click-click to place bends (Enter/Esc to finish)", key: "7" },
  { tool: "text", icon: <Type size={15} />, label: "Text (8) — or double-click anywhere", key: "8" },
  { tool: "redact", icon: <EyeOff size={15} />, label: "Redact (9) — baked opaque before send/save", key: "9" },
];

const TOOL_BY_KEY: Record<string, PaintingTool> = Object.fromEntries(TOOL_ORDER.map((entry) => [entry.key, entry.tool]));

type OverlayState =
  | { step: "closed" }
  | { step: "detachedWarning" }
  | { step: "capturing" }
  | { step: "ready"; frame: CapturedFrame; anchors: EntityAnchor[] }
  | { step: "error"; message: string };

function buildPainting(input: {
  title: string;
  frame: CapturedFrame;
  anchors: EntityAnchor[];
  objects: PaintingObject[];
  counters: Record<string, number>;
  incognito: boolean;
}): Painting {
  const objectAnchors: Record<string, AnchorMatch[]> = {};
  for (const object of input.objects) {
    if (object.mark.kind === "redact") continue;
    const matches = rankAnchorMatches(markBounds(object.mark), input.anchors);
    if (matches.length > 0) objectAnchors[object.id] = matches;
  }
  return {
    title: input.title,
    source: { kind: "overlay", surface: "app" },
    frame: {
      assetId: "",
      cssWidth: window.innerWidth,
      cssHeight: window.innerHeight,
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
  const svgRef = useRef<SVGSVGElement | null>(null);

  const canvas = usePaintingCanvas({ zoom: paintZoom });
  const { tool, setTool, undo, redo, deleteSelected, setSelectedId, selectedId, editingText } = canvas;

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
            setState({ step: "error", message: error instanceof Error ? error.message : String(error) }),
          );
      }),
    );
  }, []);

  /** Bring the painting back over a fresh freeze of whatever the user did meanwhile. */
  const showAgain = useCallback(() => {
    setHidden(false);
    beginCapture();
  }, [beginCapture]);

  const activate = useCallback(() => {
    canvas.setObjects([]);
    setNotice(null);
    const panels = useSessionUiStore.getState().panels;
    const hasDetached = Object.values(panels).some((panel) => panel.mode === "detached");
    if (hasDetached) setState({ step: "detachedWarning" });
    else beginCapture();
  }, [beginCapture, canvas]);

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
      if ((event.key === "Delete" || event.key === "Backspace") && selectedId) {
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
  }, [state.step, hidden, activate, requestClose, reset, confirmClose, editingText, selectedId, canvas, deleteSelected, undo, redo, setTool, setSelectedId]);

  // The Tools drawer's Cave Painting entry opens the overlay without the
  // keyboard shortcut. Two rAFs in beginCapture let the drawer unmount first.
  useEffect(() => {
    const onOpen = () => {
      if (state.step === "closed") activate();
    };
    window.addEventListener("cave-paintings:open", onOpen);
    return () => window.removeEventListener("cave-paintings:open", onOpen);
  }, [state.step, activate]);

  const sendToAgent = useCallback(async () => {
    if (state.step !== "ready" || busy) return;
    setBusy("send");
    try {
      const incognito = useChatHistoryStore.getState().incognito;
      const painting = buildPainting({
        title: `Painted screen ${new Date().toLocaleTimeString()}`,
        frame: state.frame,
        anchors: state.anchors,
        objects: canvas.objects,
        counters: canvas.counters,
        incognito,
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
      await useChatHistoryStore.getState().addPaintingAttachment({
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
      setNotice(`Send failed: ${error instanceof Error ? error.message : String(error)}`);
      setBusy(null);
    }
  }, [state, busy, canvas, reset]);

  const saveToWall = useCallback(async () => {
    if (state.step !== "ready" || busy) return;
    setBusy("save");
    try {
      const incognito = useChatHistoryStore.getState().incognito;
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
      setNotice(`Save failed: ${error instanceof Error ? error.message : String(error)}`);
      setBusy(null);
    }
  }, [state, busy, canvas]);

  if (state.step === "closed") return null;

  if (state.step === "detachedWarning") {
    return (
      <div className="fixed inset-0 z-[400] flex items-center justify-center bg-[rgba(4,8,14,0.7)]">
        <div className="max-w-[440px] rounded-[14px] border border-[var(--glass-border-hi)] bg-[rgba(13,27,46,0.96)] p-5">
          <div className="mono mb-2 text-[11px] font-semibold uppercase tracking-[1.5px] text-[var(--accent-gold)]">
            Detached panels are not included in this capture
          </div>
          <p className="mb-4 text-[12px] leading-[1.6] text-[var(--text-secondary)]">
            One or more panels are open in separate windows. Paint the Cave captures the main window
            only, so those panels will be missing from the frozen frame.
          </p>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={reset}
              className="mono rounded-[8px] border border-[var(--glass-border)] px-3 py-1.5 text-[11px] text-[var(--text-secondary)]"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={beginCapture}
              className="mono rounded-[8px] border border-[rgba(77,184,200,0.4)] bg-[rgba(77,184,200,0.12)] px-3 py-1.5 text-[11px] font-semibold text-[var(--accent-cyan)]"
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
      <div className="fixed inset-0 z-[400] flex items-center justify-center bg-[rgba(4,8,14,0.7)]" onClick={reset}>
        <div className="mono max-w-[520px] rounded-[14px] border border-[rgba(217,85,85,0.4)] bg-[rgba(13,27,46,0.96)] p-5 text-[12px] text-[var(--status-red)]">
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
          className="mono flex h-8 items-center gap-1.5 rounded-[10px] border border-[rgba(77,184,200,0.4)] bg-[rgba(13,27,46,0.94)] px-3 text-[10px] font-semibold uppercase tracking-[0.5px] text-[var(--accent-cyan)] shadow-[0_12px_36px_rgba(0,0,0,0.5)]"
        >
          <Eye size={13} />
          Show painting ({canvas.objects.length})
        </button>
      </div>
    );
  }

  const { frame, anchors } = state;
  const framePoint = (event: React.PointerEvent | React.MouseEvent) => ({
    x: event.clientX / paintZoom,
    y: event.clientY / paintZoom,
  });
  const modifiers = (event: React.PointerEvent) => ({ ctrlKey: event.ctrlKey, altKey: event.altKey });
  const showBindingHint = tool === "arrow" || tool === "line" || canvas.multiActive;

  return (
    <div data-paint-overlay="true" className="fixed inset-0 z-[400] select-none bg-[#04080e]">
      <img
        src={`data:image/png;base64,${frame.pngBase64}`}
        alt="Frozen app frame"
        className="absolute inset-0 h-full w-full"
        draggable={false}
      />
      <div className="pointer-events-none absolute inset-0 border-2 border-[rgba(255,92,56,0.55)]" />
      <svg
        ref={svgRef}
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
                stroke="rgba(77,184,200,0.85)"
                strokeWidth={1.5}
                strokeDasharray="6 4"
              />
              <text x={anchor.rect.x + 6} y={anchor.rect.y + 16} fill="rgba(77,184,200,0.85)" fontSize={11} fontFamily="monospace">
                {anchor.entityId}
              </text>
            </g>
          ))}
        <g transform={`scale(${paintZoom})`}>
          <PaintingLayer
            objects={canvas.objects}
            draft={canvas.draft}
            selectedId={canvas.selectedId}
            selectedMark={canvas.selectedMark}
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

      {editingText && (
        <PaintingTextEditor
          editing={{ ...editingText, x: editingText.x * paintZoom, y: editingText.y * paintZoom }}
          fontSize={canvas.style.fontSize * paintZoom}
          color={canvas.style.strokeColor}
          onChange={(value) => canvas.setEditingText({ ...editingText, value })}
          onCommit={canvas.commitEditingText}
        />
      )}

      <div className="absolute left-4 top-16">
        <StylePanel style={canvas.style} onChange={canvas.setStyle} />
      </div>

      <div className="absolute left-1/2 top-4 flex -translate-x-1/2 flex-col items-center gap-1">
        <div className="flex items-center gap-0.5 rounded-[12px] border border-[var(--glass-border-hi)] bg-[rgba(13,27,46,0.94)] px-1.5 py-1.5 shadow-[0_12px_36px_rgba(0,0,0,0.5)]">
          {TOOL_ORDER.map(({ tool: option, icon, label, key }) => (
            <button
              key={option}
              type="button"
              title={label}
              onClick={() => {
                setTool(option);
                setSelectedId(null);
              }}
              className={`relative flex h-8 w-8 items-center justify-center rounded-[8px] transition ${
                tool === option
                  ? "bg-[rgba(77,184,200,0.18)] text-[var(--accent-cyan)]"
                  : "text-[var(--text-secondary)] hover:bg-[rgba(77,184,200,0.08)] hover:text-[var(--text-primary)]"
              }`}
            >
              {icon}
              <span className="absolute bottom-0.5 right-1 text-[8px] text-[var(--text-muted)]">{key}</span>
            </button>
          ))}
          <button
            type="button"
            title={canvas.toolLocked ? "Tool stays active after drawing (click to release)" : "Keep tool active after drawing"}
            onClick={() => canvas.setToolLocked(!canvas.toolLocked)}
            className={`flex h-8 w-8 items-center justify-center rounded-[8px] transition ${
              canvas.toolLocked ? "bg-[rgba(77,184,200,0.18)] text-[var(--accent-cyan)]" : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            }`}
          >
            {canvas.toolLocked ? <Lock size={14} /> : <LockOpen size={14} />}
          </button>
          <span className="mx-1 h-5 w-px bg-[var(--glass-border)]" />
          <button
            type="button"
            title="Alignment check: outlines entity anchors over the captured pixels (dev)"
            onClick={() => setShowOutlines((value) => !value)}
            className={`flex h-8 w-8 items-center justify-center rounded-[8px] transition ${
              showOutlines ? "bg-[rgba(77,184,200,0.18)] text-[var(--accent-cyan)]" : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            }`}
          >
            <Crosshair size={15} />
          </button>
          <button
            type="button"
            title="Zoom the painting layer out (frame underneath is unaffected)"
            onClick={() => setPaintZoom((value) => Math.max(0.25, Math.round(value / 1.25 / 0.05) * 0.05))}
            className="flex h-8 w-8 items-center justify-center rounded-[8px] text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
          >
            <ZoomOut size={15} />
          </button>
          <button
            type="button"
            title="Zoom the painting layer in (frame underneath is unaffected)"
            onClick={() => setPaintZoom((value) => Math.min(4, Math.round((value * 1.25) / 0.05) * 0.05))}
            className="flex h-8 w-8 items-center justify-center rounded-[8px] text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
          >
            <ZoomIn size={15} />
          </button>
          <button
            type="button"
            title="Hide the painting and work with the live app; Show re-freezes the screen"
            onClick={() => setHidden(true)}
            className="flex h-8 w-8 items-center justify-center rounded-[8px] text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
          >
            <Eye size={15} />
          </button>
          <button type="button" title="Undo (Ctrl+Z)" onClick={undo} className="flex h-8 w-8 items-center justify-center rounded-[8px] text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]">
            <Undo2 size={15} />
          </button>
          <button type="button" title="Redo (Ctrl+Y)" onClick={redo} className="flex h-8 w-8 items-center justify-center rounded-[8px] text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]">
            <Redo2 size={15} />
          </button>
          <span className="mx-1 h-5 w-px bg-[var(--glass-border)]" />
          <button
            type="button"
            title="Send annotations to the agent"
            disabled={busy !== null}
            onClick={() => void sendToAgent()}
            className="flex h-8 items-center gap-1.5 rounded-[8px] bg-[rgba(77,184,200,0.16)] px-2.5 text-[var(--accent-cyan)] transition disabled:opacity-50"
          >
            <Send size={14} />
            <span className="mono text-[10px] font-semibold uppercase tracking-[0.5px]">{busy === "send" ? "Attaching…" : "Send to Agent"}</span>
          </button>
          <button
            type="button"
            title="Save to Cave Wall (redactions baked into stored pixels)"
            disabled={busy !== null}
            onClick={() => void saveToWall()}
            className="flex h-8 items-center gap-1.5 rounded-[8px] px-2.5 text-[var(--text-secondary)] transition hover:text-[var(--text-primary)] disabled:opacity-50"
          >
            <LayoutTemplate size={14} />
            <span className="mono text-[10px] font-semibold uppercase tracking-[0.5px]">{busy === "save" ? "Saving…" : "Save"}</span>
          </button>
          <button type="button" title="Close overlay" onClick={requestClose} className="flex h-8 w-8 items-center justify-center rounded-[8px] text-[var(--text-secondary)] transition hover:text-[var(--status-red)]">
            <X size={15} />
          </button>
        </div>
        {showBindingHint && (
          <div className="mono rounded-[8px] border border-[var(--glass-border)] bg-[rgba(13,27,46,0.85)] px-2.5 py-1 text-[10px] text-[var(--text-muted)]">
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
        <div className="absolute inset-0 z-20 flex items-center justify-center bg-[rgba(4,8,14,0.6)]">
          <div className="max-w-[380px] rounded-[14px] border border-[var(--glass-border-hi)] bg-[rgba(13,27,46,0.97)] p-5">
            <div className="mono mb-2 text-[11px] font-semibold uppercase tracking-[1.5px] text-[var(--accent-gold)]">
              Discard {canvas.objects.length} mark(s)?
            </div>
            <p className="mb-4 text-[12px] leading-[1.6] text-[var(--text-secondary)]">
              Closing throws this painting away. Send it to the agent or Save it to the Cave Wall to keep it.
            </p>
            <div className="flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setConfirmClose(false)}
                className="mono rounded-[8px] border border-[rgba(77,184,200,0.4)] bg-[rgba(77,184,200,0.12)] px-3 py-1.5 text-[11px] font-semibold text-[var(--accent-cyan)]"
              >
                Keep painting
              </button>
              <button
                type="button"
                onClick={reset}
                className="mono rounded-[8px] border border-[rgba(217,85,85,0.5)] bg-[rgba(217,85,85,0.1)] px-3 py-1.5 text-[11px] font-semibold text-[var(--status-red)]"
              >
                Discard
              </button>
            </div>
          </div>
        </div>
      )}

      <div className="mono absolute bottom-4 left-1/2 -translate-x-1/2 rounded-[10px] border border-[var(--glass-border)] bg-[rgba(13,27,46,0.92)] px-3 py-1.5 text-[10px] text-[var(--text-muted)]">
        {notice ??
          `dpr ${frame.devicePixelRatio} · paint zoom ${(paintZoom * 100).toFixed(0)}% · ${canvas.objects.length} mark(s) · arrow/line: click-click places bends · drag midpoint to bend · double-click to label · Esc never deletes`}
      </div>
    </div>
  );
}
