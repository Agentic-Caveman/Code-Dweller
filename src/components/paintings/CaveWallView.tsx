import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import {
  ArrowLeft,
  ArrowUpRight,
  Circle,
  Diamond,
  EyeOff,
  Hand,
  Lock,
  LockOpen,
  Minus,
  MousePointer2,
  Pencil,
  PenLine,
  Plus,
  Redo2,
  Save as SaveIcon,
  Send,
  Square,
  Trash2,
  Type,
  Undo2,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import {
  paintingDelete,
  paintingList,
  paintingOpen,
  paintingReadAsset,
  paintingSave,
  paintingSaveAsset,
  type PaintingSummaryDto,
} from "../../ipc/paintings";
import {
  buildPaintingManifest,
  migratePainting,
  type Painting,
} from "../../lib/paintingModel";
import { bakeToPng } from "./markRendering";
import { PaintingLayer } from "./PaintingLayer";
import { PaintingTextEditor } from "./PaintingTextEditor";
import { StylePanel } from "./StylePanel";
import { usePaintingCanvas, type PaintingTool } from "./usePaintingCanvas";
import { useChatHistoryStore } from "../../stores/chatHistoryStore";

/**
 * Cave Wall: the persistent whiteboard home for paintings. New blank
 * paintings start here; screenshot annotations arrive from Paint the Cave.
 * The editor runs the same drawing engine as the overlay in a pan/zoom
 * camera, with the same keyboard contract.
 */

const TOOLS: Array<{ tool: PaintingTool | "pan"; icon: ReactNode; label: string; key?: string }> = [
  { tool: "pan", icon: <Hand size={15} />, label: "Pan (or hold Space and drag; wheel zooms)" },
  { tool: "select", icon: <MousePointer2 size={15} />, label: "Select / move (1)", key: "1" },
  { tool: "pen", icon: <Pencil size={15} />, label: "Pen (2)", key: "2" },
  { tool: "rect", icon: <Square size={15} />, label: "Rectangle (3)", key: "3" },
  { tool: "ellipse", icon: <Circle size={15} />, label: "Ellipse (4)", key: "4" },
  { tool: "diamond", icon: <Diamond size={15} />, label: "Diamond (5)", key: "5" },
  { tool: "arrow", icon: <ArrowUpRight size={15} />, label: "Arrow (6) — drag for straight, or click-click to place bends (Enter/Esc to finish)", key: "6" },
  { tool: "line", icon: <Minus size={15} />, label: "Line (7) — drag for straight, or click-click to place bends (Enter/Esc to finish)", key: "7" },
  { tool: "text", icon: <Type size={15} />, label: "Text (8) — or double-click anywhere", key: "8" },
  { tool: "redact", icon: <EyeOff size={15} />, label: "Redact (9) — baked into pixels on save", key: "9" },
];

const TOOL_BY_KEY: Record<string, PaintingTool> = Object.fromEntries(
  TOOLS.filter((entry): entry is typeof entry & { key: string; tool: PaintingTool } => entry.key !== undefined && entry.tool !== "pan").map(
    (entry) => [entry.key, entry.tool],
  ),
);

const BLANK_WIDTH = 1920;
const BLANK_HEIGHT = 1080;

interface OpenPainting {
  id: string;
  painting: Painting;
  frameBase64: string | null;
}

export function CaveWallView({ onOpenChat }: { onOpenChat: () => void }) {
  const [summaries, setSummaries] = useState<PaintingSummaryDto[]>([]);
  const [open, setOpen] = useState<OpenPainting | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(() => {
    void paintingList()
      .then(setSummaries)
      .catch((err) => setError(err instanceof Error ? err.message : String(err)));
  }, []);

  useEffect(() => {
    refresh();
  }, [refresh]);

  const openPainting = useCallback(async (id: string) => {
    try {
      const document = await paintingOpen(id);
      const painting = migratePainting(document.painting as unknown as Painting);
      let frameBase64: string | null = null;
      if (painting.frame?.assetId) {
        frameBase64 = await paintingReadAsset(id, painting.frame.assetId).catch(() => null);
      }
      setOpen({ id, painting, frameBase64 });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }, []);

  const createBlank = useCallback(async () => {
    try {
      const painting: Painting = {
        title: `Painting ${new Date().toLocaleString()}`,
        source: { kind: "caveWall" },
        objects: [],
        objectAnchors: {},
        labelCounters: {},
        privacy: { incognito: useChatHistoryStore.getState().incognito, redactionsApplied: false },
      };
      const summary = await paintingSave(null, { schemaVersion: 1, painting: painting as unknown as Record<string, unknown> });
      await openPainting(summary.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }, [openPainting]);

  if (open) {
    return (
      <WallEditor
        key={open.id}
        source={open}
        onClose={() => {
          setOpen(null);
          refresh();
        }}
        onOpenChat={onOpenChat}
      />
    );
  }

  return (
    <div className="absolute bottom-0 left-[60px] right-0 top-0 overflow-auto">
      <div className="flex h-12 items-center gap-3 border-b border-[var(--glass-border)] px-6">
        <PenLine size={14} className="text-[var(--accent-cyan)]" />
        <span className="mono text-[12px] font-semibold uppercase tracking-[2px] text-[var(--text-primary)]">Cave Wall</span>
        <span className="mono text-[10px] text-[var(--text-muted)]">· Ctrl+Alt+P paints over the current screen</span>
        <span className="flex-1" />
        <button
          type="button"
          onClick={() => void createBlank()}
          className="mono flex h-7 items-center gap-1.5 rounded-[7px] border border-[rgba(77,184,200,0.4)] bg-[rgba(77,184,200,0.12)] px-2.5 text-[10px] font-semibold uppercase text-[var(--accent-cyan)] transition hover:bg-[rgba(77,184,200,0.2)]"
        >
          <Plus size={12} />
          New painting
        </button>
      </div>
      {error && (
        <div className="mono mx-6 mt-4 rounded-[8px] border border-[rgba(217,85,85,0.4)] bg-[rgba(217,85,85,0.08)] px-3 py-2 text-[11px] text-[var(--status-red)]">
          {error}
        </div>
      )}
      {summaries.length === 0 && !error ? (
        <div className="flex h-[60vh] flex-col items-center justify-center gap-2 text-center">
          <PenLine size={28} className="text-[var(--text-muted)]" />
          <div className="mono text-[12px] text-[var(--text-secondary)]">The cave wall is bare.</div>
          <div className="mono max-w-[420px] text-[11px] leading-[1.7] text-[var(--text-muted)]">
            Start a New painting right here, or press Ctrl+Alt+P anywhere to paint over what you're
            looking at and Save to hang it here.
          </div>
        </div>
      ) : (
        <div className="grid grid-cols-[repeat(auto-fill,minmax(260px,1fr))] gap-4 p-6">
          {summaries.map((summary) => (
            <PaintingCard key={summary.id} summary={summary} onOpen={() => void openPainting(summary.id)} onDeleted={refresh} />
          ))}
        </div>
      )}
    </div>
  );
}

function PaintingCard({ summary, onOpen, onDeleted }: { summary: PaintingSummaryDto; onOpen: () => void; onDeleted: () => void }) {
  const [thumb, setThumb] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);

  useEffect(() => {
    if (!summary.thumbnailAsset) return;
    void paintingReadAsset(summary.id, summary.thumbnailAsset).then(setThumb).catch(() => undefined);
  }, [summary.id, summary.thumbnailAsset]);

  return (
    <div
      data-painting-card={summary.id}
      className="group cursor-pointer overflow-hidden rounded-[12px] border border-[var(--glass-border)] bg-[rgba(13,27,46,0.5)] transition hover:border-[rgba(77,184,200,0.4)]"
      onClick={onOpen}
    >
      <div className="flex h-[140px] items-center justify-center overflow-hidden bg-[#04080e]">
        {thumb ? (
          <img src={`data:image/png;base64,${thumb}`} alt={summary.title} className="h-full w-full object-cover object-top" />
        ) : (
          <PenLine size={22} className="text-[var(--text-muted)]" />
        )}
      </div>
      <div className="flex items-center gap-2 px-3 py-2.5">
        <div className="min-w-0 flex-1">
          <div className="mono truncate text-[11px] font-semibold text-[var(--text-primary)]">{summary.title}</div>
          <div className="mono text-[9.5px] text-[var(--text-muted)]">
            {summary.objectCount} mark(s) · {summary.updatedAt ? new Date(summary.updatedAt).toLocaleString() : ""}
            {summary.incognito ? " · incognito" : ""}
          </div>
        </div>
        {confirming ? (
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              void paintingDelete(summary.id).then(onDeleted).catch(() => undefined);
            }}
            className="mono rounded-[6px] border border-[rgba(217,85,85,0.5)] bg-[rgba(217,85,85,0.12)] px-2 py-1 text-[9px] font-semibold uppercase text-[var(--status-red)]"
          >
            Confirm
          </button>
        ) : (
          <button
            type="button"
            title="Delete painting"
            onClick={(event) => {
              event.stopPropagation();
              setConfirming(true);
            }}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] text-[var(--text-muted)] opacity-0 transition group-hover:opacity-100 hover:text-[var(--status-red)]"
          >
            <Trash2 size={12} />
          </button>
        )}
      </div>
    </div>
  );
}

function WallEditor({ source, onClose, onOpenChat }: { source: OpenPainting; onClose: () => void; onOpenChat: () => void }) {
  const [title, setTitle] = useState(source.painting.title);
  const [frameBase64, setFrameBase64] = useState<string | null>(source.frameBase64);
  const [camera, setCamera] = useState({ x: 40, y: 40, zoom: 0.75 });
  const [wallTool, setWallTool] = useState<PaintingTool | "pan">("select");
  const [busy, setBusy] = useState<null | "save" | "send">(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);
  const surfaceRef = useRef<HTMLDivElement | null>(null);
  const panLast = useRef<{ x: number; y: number } | null>(null);
  const spaceHeld = useRef(false);
  const panningNow = useRef(false);

  const canvas = usePaintingCanvas({
    objects: source.painting.objects,
    counters: source.painting.labelCounters,
    onDirty: () => setDirty(true),
    zoom: camera.zoom,
  });
  const { editingText } = canvas;

  const hasFrame = Boolean(source.painting.frame);
  const frameWidth = source.painting.frame?.cssWidth ?? BLANK_WIDTH;
  const frameHeight = source.painting.frame?.cssHeight ?? BLANK_HEIGHT;
  const dpr = source.painting.frame?.devicePixelRatio ?? 1;

  // Keep the drawing tool in sync: "pan" is a wall-only mode; every other tool
  // routes straight to the shared engine.
  useEffect(() => {
    if (wallTool !== "pan") canvas.setTool(wallTool);
  }, [wallTool, canvas]);

  const toFrame = useCallback(
    (clientX: number, clientY: number) => {
      const rect = surfaceRef.current?.getBoundingClientRect();
      return {
        x: (clientX - (rect?.left ?? 0) - camera.x) / camera.zoom,
        y: (clientY - (rect?.top ?? 0) - camera.y) / camera.zoom,
      };
    },
    [camera],
  );

  useEffect(() => {
    const isTyping = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      return target?.tagName === "INPUT" || target?.tagName === "TEXTAREA";
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (editingText || isTyping(event)) return;
      if (event.key === " ") {
        spaceHeld.current = true;
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        canvas.escape(); // never destructive; back-out of the editor is the ← button
        return;
      }
      if (event.key === "Enter" && canvas.multiActive) {
        event.preventDefault();
        canvas.finalizeMulti();
        return;
      }
      if ((event.key === "Delete" || event.key === "Backspace") && canvas.selectedId) {
        event.preventDefault();
        canvas.deleteSelected();
        return;
      }
      if (event.ctrlKey && !event.shiftKey && event.key.toLowerCase() === "z") {
        event.preventDefault();
        canvas.undo();
        return;
      }
      if ((event.ctrlKey && event.key.toLowerCase() === "y") || (event.ctrlKey && event.shiftKey && event.key.toLowerCase() === "z")) {
        event.preventDefault();
        canvas.redo();
        return;
      }
      if (!event.ctrlKey && !event.altKey && TOOL_BY_KEY[event.key]) {
        setWallTool(TOOL_BY_KEY[event.key]);
        canvas.setSelectedId(null);
      }
    };
    const onKeyUp = (event: KeyboardEvent) => {
      if (event.key === " ") spaceHeld.current = false;
    };
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
    };
  }, [editingText, canvas]);

  const modifiers = (event: React.PointerEvent) => ({ ctrlKey: event.ctrlKey, altKey: event.altKey });

  const onPointerDown = (event: React.PointerEvent<HTMLDivElement>) => {
    event.currentTarget.setPointerCapture(event.pointerId);
    if (wallTool === "pan" || spaceHeld.current || event.button === 1) {
      panningNow.current = true;
      panLast.current = { x: event.clientX, y: event.clientY };
      return;
    }
    canvas.handlePointerDown(toFrame(event.clientX, event.clientY), modifiers(event));
  };

  const onPointerMove = (event: React.PointerEvent<HTMLDivElement>) => {
    if (panningNow.current) {
      if (panLast.current) {
        const dx = event.clientX - panLast.current.x;
        const dy = event.clientY - panLast.current.y;
        panLast.current = { x: event.clientX, y: event.clientY };
        setCamera((cam) => ({ ...cam, x: cam.x + dx, y: cam.y + dy }));
      }
      return;
    }
    canvas.handlePointerMove(toFrame(event.clientX, event.clientY), modifiers(event));
  };

  const onPointerUp = (event: React.PointerEvent<HTMLDivElement>) => {
    if (panningNow.current) {
      panningNow.current = false;
      panLast.current = null;
      return;
    }
    canvas.handlePointerUp(toFrame(event.clientX, event.clientY), modifiers(event));
  };

  const zoomAt = useCallback((cursor: { x: number; y: number }, factor: number) => {
    setCamera((cam) => {
      const zoom = Math.min(3, Math.max(0.15, cam.zoom * factor));
      const scale = zoom / cam.zoom;
      return { zoom, x: cursor.x - (cursor.x - cam.x) * scale, y: cursor.y - (cursor.y - cam.y) * scale };
    });
  }, []);

  const onWheel = (event: React.WheelEvent<HTMLDivElement>) => {
    const rect = surfaceRef.current?.getBoundingClientRect();
    zoomAt({ x: event.clientX - (rect?.left ?? 0), y: event.clientY - (rect?.top ?? 0) }, event.deltaY < 0 ? 1.1 : 0.9);
  };

  /** Toolbar +/- zoom around the viewport center. */
  const zoomBy = (factor: number) => {
    const rect = surfaceRef.current?.getBoundingClientRect();
    zoomAt({ x: (rect?.width ?? 0) / 2, y: (rect?.height ?? 0) / 2 }, factor);
  };

  const save = useCallback(async () => {
    if (busy) return;
    setBusy("save");
    try {
      const objects = canvas.objects;
      const redactions = objects.filter((object) => object.mark.kind === "redact");
      let nextFrameAssetId = source.painting.frame?.assetId ?? "";
      let nextFrame = frameBase64;
      if (redactions.length > 0 && frameBase64 && source.painting.frame) {
        const baked = await bakeToPng({
          frameBase64,
          physicalWidth: Math.round(frameWidth * dpr),
          physicalHeight: Math.round(frameHeight * dpr),
          devicePixelRatio: dpr,
          marks: redactions.map((object) => object.mark),
          redactionsOnly: true,
        });
        const asset = await paintingSaveAsset(source.id, baked);
        nextFrameAssetId = asset.assetId;
        nextFrame = baked;
      }
      const editable = objects.filter((object) => object.mark.kind !== "redact");
      const next: Painting = {
        ...source.painting,
        title,
        objects: editable,
        labelCounters: canvas.counters,
        frame: source.painting.frame ? { ...source.painting.frame, assetId: nextFrameAssetId } : undefined,
        thumbnailAssetId: nextFrameAssetId || source.painting.thumbnailAssetId,
        privacy: { ...source.painting.privacy, redactionsApplied: source.painting.privacy.redactionsApplied || redactions.length > 0 },
      };
      await paintingSave(source.id, { schemaVersion: 1, painting: next as unknown as Record<string, unknown> });
      if (nextFrame !== frameBase64) setFrameBase64(nextFrame);
      if (editable.length !== objects.length) canvas.setObjects(editable, canvas.counters);
      setDirty(false);
      setNotice("Saved");
    } catch (err) {
      setNotice(`Save failed: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setBusy(null);
    }
  }, [busy, canvas, frameBase64, frameWidth, frameHeight, dpr, source, title]);

  const sendToAgent = useCallback(async () => {
    if (busy) return;
    setBusy("send");
    try {
      const painting: Painting = { ...source.painting, title, objects: canvas.objects, labelCounters: canvas.counters };
      // Frameless paintings bake over a plain dark ground so the agent sees
      // exactly what the wall shows.
      const imageBase64 = await bakeToPng({
        frameBase64: hasFrame ? frameBase64 : null,
        physicalWidth: Math.round(frameWidth * dpr),
        physicalHeight: Math.round(frameHeight * dpr),
        devicePixelRatio: dpr,
        marks: canvas.objects.map((object) => object.mark),
        containerLookup: canvas.lookup,
      });
      await useChatHistoryStore.getState().addPaintingAttachment({
        manifest: buildPaintingManifest(painting),
        imageBase64,
        title,
        objectCount: canvas.objects.length,
        imageMeta: {
          width: Math.round(frameWidth * dpr),
          height: Math.round(frameHeight * dpr),
          mimeType: "image/png",
          byteLength: Math.floor((imageBase64.length * 3) / 4),
          source: "painting",
        },
        hasUsefulAnchors: Object.keys(painting.objectAnchors ?? {}).length > 0,
      });
      setBusy(null);
      onOpenChat();
    } catch (err) {
      setNotice(`Send failed: ${err instanceof Error ? err.message : String(err)}`);
      setBusy(null);
    }
  }, [busy, canvas, frameBase64, hasFrame, frameWidth, frameHeight, dpr, source, title, onOpenChat]);

  return (
    <div className="absolute bottom-0 left-[60px] right-0 top-0 flex flex-col overflow-hidden">
      <div className="flex h-12 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-4">
        <button type="button" title="Back to Cave Wall" onClick={onClose} className="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]">
          <ArrowLeft size={14} />
        </button>
        <input
          value={title}
          onChange={(event) => {
            setTitle(event.target.value);
            setDirty(true);
          }}
          className="mono min-w-0 flex-1 border-none bg-transparent text-[12px] font-semibold text-[var(--text-primary)] outline-none"
        />
        {dirty && <span className="mono text-[9px] uppercase tracking-[1px] text-[var(--accent-gold)]">unsaved</span>}
        <button type="button" title="Undo (Ctrl+Z)" onClick={canvas.undo} className="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--text-secondary)] hover:text-[var(--text-primary)]">
          <Undo2 size={13} />
        </button>
        <button type="button" title="Redo (Ctrl+Y)" onClick={canvas.redo} className="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--text-secondary)] hover:text-[var(--text-primary)]">
          <Redo2 size={13} />
        </button>
        <button
          type="button"
          disabled={busy !== null}
          onClick={() => void save()}
          className="mono flex h-7 items-center gap-1.5 rounded-[7px] border border-[var(--glass-border)] px-2.5 text-[10px] font-semibold uppercase text-[var(--text-secondary)] transition hover:text-[var(--text-primary)] disabled:opacity-50"
        >
          <SaveIcon size={12} />
          {busy === "save" ? "Saving…" : "Save"}
        </button>
        <button
          type="button"
          disabled={busy !== null}
          onClick={() => void sendToAgent()}
          className="mono flex h-7 items-center gap-1.5 rounded-[7px] bg-[rgba(77,184,200,0.16)] px-2.5 text-[10px] font-semibold uppercase text-[var(--accent-cyan)] transition disabled:opacity-50"
        >
          <Send size={12} />
          {busy === "send" ? "Attaching…" : "Send to Agent"}
        </button>
      </div>

      <div className="flex shrink-0 items-center gap-0.5 border-b border-[var(--glass-border)] px-4 py-1.5">
        {TOOLS.map(({ tool: option, icon, label, key }) => (
          <button
            key={option}
            type="button"
            title={label}
            onClick={() => {
              setWallTool(option);
              canvas.setSelectedId(null);
            }}
            className={`relative flex h-7 w-7 items-center justify-center rounded-[7px] transition ${
              wallTool === option ? "bg-[rgba(77,184,200,0.18)] text-[var(--accent-cyan)]" : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            }`}
          >
            {icon}
            {key && <span className="absolute bottom-0 right-0.5 text-[7px] text-[var(--text-muted)]">{key}</span>}
          </button>
        ))}
        <button
          type="button"
          title={canvas.toolLocked ? "Tool stays active after drawing (click to release)" : "Keep tool active after drawing"}
          onClick={() => canvas.setToolLocked(!canvas.toolLocked)}
          className={`flex h-7 w-7 items-center justify-center rounded-[7px] transition ${
            canvas.toolLocked ? "bg-[rgba(77,184,200,0.18)] text-[var(--accent-cyan)]" : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
          }`}
        >
          {canvas.toolLocked ? <Lock size={13} /> : <LockOpen size={13} />}
        </button>
        <span className="mx-1 h-5 w-px bg-[var(--glass-border)]" />
        <button
          type="button"
          title="Zoom out"
          onClick={() => zoomBy(1 / 1.2)}
          className="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
        >
          <ZoomOut size={13} />
        </button>
        <button
          type="button"
          title="Zoom in"
          onClick={() => zoomBy(1.2)}
          className="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
        >
          <ZoomIn size={13} />
        </button>
        <span className="mono ml-3 text-[9.5px] text-[var(--text-muted)]">
          {notice ?? `zoom ${(camera.zoom * 100).toFixed(0)}% · ${canvas.objects.length} mark(s) · arrow/line: click-click places bends · drag midpoint to bend · double-click to label`}
        </span>
      </div>

      <div className="relative min-h-0 flex-1">
        <div
          ref={surfaceRef}
          className={`absolute inset-0 overflow-hidden bg-[#04080e] ${
            wallTool === "pan" ? "cursor-grab active:cursor-grabbing" : wallTool === "select" ? "cursor-default" : "cursor-crosshair"
          }`}
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={onPointerUp}
          onWheel={onWheel}
          onDoubleClick={(event) => {
            if (wallTool === "pan") return;
            if (canvas.multiActive) {
              canvas.finalizeMulti();
              return;
            }
            canvas.handleDoubleClick(toFrame(event.clientX, event.clientY));
          }}
        >
          <div
            style={{
              position: "absolute",
              left: 0,
              top: 0,
              width: frameWidth,
              height: frameHeight,
              transform: `translate(${camera.x}px, ${camera.y}px) scale(${camera.zoom})`,
              transformOrigin: "0 0",
            }}
          >
            {frameBase64 ? (
              <img
                src={`data:image/png;base64,${frameBase64}`}
                alt={title}
                width={frameWidth}
                height={frameHeight}
                className="pointer-events-none absolute inset-0 select-none rounded-[6px] border border-[var(--glass-border)]"
                draggable={false}
              />
            ) : hasFrame ? (
              <div className="mono absolute inset-0 flex items-center justify-center rounded-[6px] border border-dashed border-[var(--glass-border)] text-[11px] text-[var(--text-muted)]">
                frame asset unavailable
              </div>
            ) : (
              <div className="pointer-events-none absolute inset-0 rounded-[6px] border border-dashed border-[rgba(77,184,200,0.18)]" />
            )}
            <svg width={frameWidth} height={frameHeight} className="absolute inset-0 overflow-visible">
              <PaintingLayer
                objects={canvas.objects}
                draft={canvas.draft}
                selectedId={canvas.selectedId}
                selectedMark={canvas.selectedMark}
                bindCandidateId={canvas.bindCandidateId}
                zoom={camera.zoom}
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
            </svg>
            {editingText && (
              <PaintingTextEditor
                editing={editingText}
                fontSize={canvas.style.fontSize}
                color={canvas.style.strokeColor}
                onChange={(value) => canvas.setEditingText({ ...editingText, value })}
                onCommit={canvas.commitEditingText}
              />
            )}
          </div>
        </div>
        <div className="absolute left-3 top-3 z-10">
          <StylePanel style={canvas.style} onChange={canvas.setStyle} />
        </div>
      </div>
    </div>
  );
}
