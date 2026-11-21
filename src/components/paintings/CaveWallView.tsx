import { useCallback, useEffect, useRef, useState } from "react";
import {
  ArrowLeft,
  Hand,
  ImagePlus,
  Lock,
  LockOpen,
  PenLine,
  Plus,
  Redo2,
  Save as SaveIcon,
  Send,
  Trash2,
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
import {
  bakeToPng,
  imageAssetDataUrl,
  type ResolvedImageAsset,
  type ResolveImageAsset,
} from "./markRendering";
import {
  IMPORT_IMAGE_ACCEPT,
  buildInsertedImageMark,
  formatImageImportError,
  imageFileFromDataTransfer,
  normalizeRasterToPngBase64,
} from "./imageImport";
import { PaintingLayer } from "./PaintingLayer";
import { PaintingTextEditor } from "./PaintingTextEditor";
import { StylePanel } from "./StylePanel";
import { usePaintingCanvas, type PaintingTool } from "./usePaintingCanvas";
import { caveWallChatAttachmentTarget, focusedChatHistoryStore } from "../../stores/surfaceFocusStore";
import {
  clientToFrame,
  clientToLogicalSurface,
  logicalSurfaceCenter,
  renderedDeltaToLogical,
  surfaceMetricsFromElement,
  viewportInFrame,
  zoomCameraAtLogicalCursor,
} from "./surfaceCoordinateConversion";
import {
  CaveWallTitleCluster,
  DRAWING_TOOL_BY_KEY,
  PaintingToolbarShell,
  SharedDrawingToolButtons,
  ToolbarSeparator,
  toolbarButtonClass,
} from "./SharedPaintingToolbar";
import { describeError } from "../../lib/describeError";
import { useCaveWallStore } from "../../stores/caveWallStore";
import { framelessPaintingExportBounds } from "./paintingExportBounds";
import { captureSurfaceFrame } from "./surfaceCapture";

/**
 * Cave Wall: the persistent whiteboard home for paintings. New blank
 * paintings start here; screenshot annotations arrive from Paint the Cave.
 * The editor runs the same drawing engine as the overlay in a pan/zoom
 * camera, with the same keyboard contract.
 */

const TOOL_BY_KEY: Record<string, PaintingTool> = DRAWING_TOOL_BY_KEY;

const BLANK_WIDTH = 1920;
const BLANK_HEIGHT = 1080;

interface OpenPainting {
  id: string;
  painting: Painting;
  frameBase64: string | null;
}

export function CaveWallView({ onOpenChat }: { onOpenChat: (surfaceId: string) => void }) {
  const [summaries, setSummaries] = useState<PaintingSummaryDto[]>([]);
  const [open, setOpen] = useState<OpenPainting | null>(null);
  const [error, setError] = useState<string | null>(null);
  const rememberedPaintingId = useCaveWallStore((state) => state.openPaintingId);
  const setRememberedPaintingId = useCaveWallStore((state) => state.setOpenPaintingId);
  const [restoringPainting, setRestoringPainting] = useState(Boolean(rememberedPaintingId));

  const refresh = useCallback(() => {
    void paintingList()
      .then(setSummaries)
      .catch((err) => setError(describeError(err)));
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
      setRememberedPaintingId(id);
      setOpen({ id, painting, frameBase64 });
    } catch (err) {
      if (useCaveWallStore.getState().openPaintingId === id) {
        setRememberedPaintingId(null);
      }
      setError(describeError(err));
    } finally {
      setRestoringPainting(false);
    }
  }, [setRememberedPaintingId]);

  useEffect(() => {
    if (!rememberedPaintingId || open) {
      setRestoringPainting(false);
      return;
    }
    setRestoringPainting(true);
    void openPainting(rememberedPaintingId);
  }, [rememberedPaintingId, open, openPainting]);

  const createBlank = useCallback(async () => {
    try {
      const painting: Painting = {
        title: `Painting ${new Date().toLocaleString()}`,
        source: { kind: "caveWall" },
        objects: [],
        objectAnchors: {},
        labelCounters: {},
        privacy: { incognito: focusedChatHistoryStore()?.getState().incognito ?? false, redactionsApplied: false },
      };
      const summary = await paintingSave(null, { schemaVersion: 1, painting: painting as unknown as Record<string, unknown> });
      setRememberedPaintingId(summary.id);
      await openPainting(summary.id);
    } catch (err) {
      setError(describeError(err));
    }
  }, [openPainting, setRememberedPaintingId]);

  if (open) {
    return (
      <WallEditor
        key={open.id}
        source={open}
        onClose={() => {
          setRememberedPaintingId(null);
          setOpen(null);
          refresh();
        }}
        onOpenChat={onOpenChat}
      />
    );
  }

  if (restoringPainting) {
    return (
      <div className="absolute bottom-0 left-[var(--app-nav-width)] right-0 top-0 flex items-center justify-center">
        <div className="mono text-ui text-[var(--text-muted)]">Reopening painting…</div>
      </div>
    );
  }

  return (
    <div className="absolute bottom-0 left-[var(--app-nav-width)] right-0 top-0 overflow-auto">
      <div className="flex h-12 items-center gap-3 border-b border-[var(--glass-border)] px-6">
        <PenLine size={14} className="text-[var(--mode-accent)]" />
        <span className="mono text-body font-semibold uppercase tracking-[2px] text-[var(--text-primary)]">Cave Wall</span>
        <span className="mono text-meta text-[var(--text-muted)]">· Ctrl+Alt+P paints over the current screen</span>
        <span className="flex-1" />
        <button
          type="button"
          onClick={() => void createBlank()}
          className="mono flex h-7 items-center gap-1.5 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(231,229,224,0.12)] px-2.5 text-meta font-semibold uppercase text-[var(--mode-accent)] transition hover:bg-[rgba(var(--mode-accent-rgb),0.2)]"
        >
          <Plus size={12} />
          New painting
        </button>
      </div>
      {error && (
        <div className="mono mx-6 mt-4 rounded-panel border border-[rgba(217,85,85,0.4)] bg-[rgba(217,85,85,0.08)] px-3 py-2 text-ui text-[var(--status-red)]">
          {error}
        </div>
      )}
      {summaries.length === 0 && !error ? (
        <div className="flex h-[60vh] flex-col items-center justify-center gap-2 text-center">
          <PenLine size={28} className="text-[var(--text-muted)]" />
          <div className="mono text-body text-[var(--text-secondary)]">The cave wall is bare.</div>
          <div className="mono max-w-[420px] text-ui leading-[1.7] text-[var(--text-muted)]">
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
      className="group cursor-pointer overflow-hidden rounded-surface border border-[var(--glass-border)] bg-[rgba(22,22,25,0.5)] transition hover:border-[rgba(var(--mode-accent-rgb),0.4)]"
      onClick={onOpen}
    >
      <div className="flex h-[140px] items-center justify-center overflow-hidden bg-[#0b0b0d]">
        {thumb ? (
          <img src={`data:image/png;base64,${thumb}`} alt={summary.title} className="h-full w-full object-cover object-top" />
        ) : (
          <PenLine size={22} className="text-[var(--text-muted)]" />
        )}
      </div>
      <div className="flex items-center gap-2 px-3 py-2.5">
        <div className="min-w-0 flex-1">
          <div className="mono truncate text-ui font-semibold text-[var(--text-primary)]">{summary.title}</div>
          <div className="mono text-label text-[var(--text-muted)]">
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
            className="mono rounded-control border border-[rgba(217,85,85,0.5)] bg-[rgba(217,85,85,0.12)] px-2 py-1 text-label font-semibold uppercase text-[var(--status-red)]"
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
            className="flex h-6 w-6 items-center justify-center rounded-control text-[var(--text-muted)] opacity-0 transition group-hover:opacity-100 hover:text-[var(--status-red)]"
          >
            <Trash2 size={12} />
          </button>
        )}
      </div>
    </div>
  );
}

function WallEditor({ source, onClose, onOpenChat }: { source: OpenPainting; onClose: () => void; onOpenChat: (surfaceId: string) => void }) {
  const [title, setTitle] = useState(source.painting.title);
  const [frameBase64, setFrameBase64] = useState<string | null>(source.frameBase64);
  const [camera, setCamera] = useState({ x: 40, y: 40, zoom: 0.75 });
  const [wallTool, setWallTool] = useState<PaintingTool | "pan">("select");
  const [busy, setBusy] = useState<null | "save" | "send">(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);
  const [dirtyRevision, setDirtyRevision] = useState(0);
  const [imageAssets, setImageAssets] = useState<Record<string, ResolvedImageAsset>>({});
  const surfaceRef = useRef<HTMLDivElement | null>(null);
  const panLast = useRef<{ x: number; y: number } | null>(null);
  const spaceHeld = useRef(false);
  const panningNow = useRef(false);
  const imageAssetsRef = useRef(imageAssets);
  imageAssetsRef.current = imageAssets;
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const dirtyRef = useRef(false);
  const basePaintingRef = useRef<Painting>(source.painting);
  const latestDraftRef = useRef<Painting>(source.painting);
  const draftSaveTimerRef = useRef<number | null>(null);
  const draftSaveInFlightRef = useRef<Promise<unknown> | null>(null);

  const markDirty = useCallback(() => {
    dirtyRef.current = true;
    setDirty(true);
    setDirtyRevision((revision) => revision + 1);
  }, []);

  const canvas = usePaintingCanvas({
    objects: source.painting.objects,
    counters: source.painting.labelCounters,
    onDirty: markDirty,
    zoom: camera.zoom,
    initialTool: "select", // matches wallTool's initial value — no sync effect
  });
  const { editingText } = canvas;

  latestDraftRef.current = {
    ...basePaintingRef.current,
    title,
    objects: canvas.objects,
    labelCounters: canvas.counters,
  };

  // Persist the editable document independently of the expensive thumbnail /
  // redaction bake. This protects marks when the Cave Wall surface is switched
  // away from or remounted; explicit Save and Back still perform the full bake.
  useEffect(() => {
    if (dirtyRevision === 0) return;
    if (draftSaveTimerRef.current !== null) {
      window.clearTimeout(draftSaveTimerRef.current);
    }
    const timer = window.setTimeout(() => {
      draftSaveTimerRef.current = null;
      const pending = paintingSave(source.id, {
        schemaVersion: 1,
        painting: latestDraftRef.current as unknown as Record<string, unknown>,
      });
      draftSaveInFlightRef.current = pending;
      void pending
        .catch((err) => {
          setNotice(`Draft save failed: ${describeError(err)}`);
        })
        .finally(() => {
          if (draftSaveInFlightRef.current === pending) {
            draftSaveInFlightRef.current = null;
          }
        });
    }, 200);
    draftSaveTimerRef.current = timer;
    return () => {
      window.clearTimeout(timer);
      if (draftSaveTimerRef.current === timer) draftSaveTimerRef.current = null;
    };
  }, [dirtyRevision, source.id]);

  // If navigation beats the debounce, issue one final lightweight persistence
  // request from the latest refs. The Tauri command is already queued before
  // React finishes unmounting, so session/view changes cannot silently erase
  // the current marks.
  useEffect(
    () => () => {
      if (!dirtyRef.current) return;
      if (draftSaveTimerRef.current !== null) {
        window.clearTimeout(draftSaveTimerRef.current);
        draftSaveTimerRef.current = null;
      }
      void paintingSave(source.id, {
        schemaVersion: 1,
        painting: latestDraftRef.current as unknown as Record<string, unknown>,
      }).catch(() => undefined);
    },
    [source.id],
  );

  const hasFrame = Boolean(source.painting.frame);
  const frameWidth = source.painting.frame?.cssWidth ?? BLANK_WIDTH;
  const frameHeight = source.painting.frame?.cssHeight ?? BLANK_HEIGHT;
  const dpr = source.painting.frame?.devicePixelRatio ?? 1;

  const resolveImageAsset = useCallback<ResolveImageAsset>(
    (assetId) => imageAssets[assetId] ?? { status: "unavailable", reason: "missing" },
    [imageAssets],
  );

  const resolveImageAssetAsync = useCallback(
    async (assetId: string): Promise<ResolvedImageAsset> => {
      const cached = imageAssetsRef.current[assetId];
      if (cached?.status === "ready" || cached?.status === "unavailable") return cached;
      try {
        const base64 = await paintingReadAsset(source.id, assetId);
        const dataUrl = imageAssetDataUrl(base64, "image/png");
        const ready: ResolvedImageAsset = { status: "ready", dataUrl };
        setImageAssets((prev) => ({ ...prev, [assetId]: ready }));
        return ready;
      } catch {
        const unavailable: ResolvedImageAsset = { status: "unavailable", reason: "read-failed" };
        setImageAssets((prev) => ({ ...prev, [assetId]: unavailable }));
        return unavailable;
      }
    },
    [source.id],
  );

  useEffect(() => {
    const ids = new Set<string>();
    for (const object of canvas.objects) {
      if (object.mark.kind === "image" && object.mark.assetId) ids.add(object.mark.assetId);
    }
    let cancelled = false;
    for (const assetId of ids) {
      const existing = imageAssetsRef.current[assetId];
      if (existing?.status === "ready" || existing?.status === "unavailable") continue;
      setImageAssets((prev) => {
        if (prev[assetId]?.status === "ready" || prev[assetId]?.status === "unavailable" || prev[assetId]?.status === "loading") {
          return prev;
        }
        return { ...prev, [assetId]: { status: "loading" } };
      });
      void paintingReadAsset(source.id, assetId)
        .then((base64) => {
          if (cancelled) return;
          setImageAssets((prev) => ({
            ...prev,
            [assetId]: { status: "ready", dataUrl: imageAssetDataUrl(base64, "image/png") },
          }));
        })
        .catch(() => {
          if (cancelled) return;
          setImageAssets((prev) => ({
            ...prev,
            [assetId]: { status: "unavailable", reason: "read-failed" },
          }));
        });
    }
    return () => {
      cancelled = true;
    };
  }, [canvas.objects, source.id]);

  // Tool selection is imperative — never a render-coupled sync effect. The
  // canvas object is a fresh identity every render, so an effect keyed on it
  // would re-run canvas.setTool per render and wipe the in-progress
  // interaction/marquee/selection mid-gesture (every tool appears dead).
  // "pan" is a wall-only mode; every other tool routes to the shared engine,
  // whose setTool already clears selection, marquee, and interaction.
  const selectWallTool = useCallback(
    (next: PaintingTool | "pan") => {
      setWallTool(next);
      if (next === "pan") canvas.setSelectedIds([]);
      else canvas.setTool(next);
    },
    [canvas],
  );

  /** Live surface metrics: client* for logical size, bounding rect for UI-zoom-aware origin/scale. */
  const readSurfaceMetrics = useCallback(() => surfaceMetricsFromElement(surfaceRef.current), []);

  const toFrame = useCallback(
    (clientX: number, clientY: number) => {
      const metrics = readSurfaceMetrics();
      if (!metrics) {
        return { x: (clientX - camera.x) / camera.zoom, y: (clientY - camera.y) / camera.zoom };
      }
      return clientToFrame(clientX, clientY, metrics, camera);
    },
    [camera, readSurfaceMetrics],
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
      if ((event.key === "Delete" || event.key === "Backspace") && canvas.selectedIds.length > 0) {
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
        selectWallTool(TOOL_BY_KEY[event.key]);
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
  }, [editingText, canvas, selectWallTool]);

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
        const metrics = readSurfaceMetrics();
        const delta = metrics
          ? renderedDeltaToLogical(dx, dy, metrics)
          : { x: dx, y: dy };
        setCamera((cam) => ({ ...cam, x: cam.x + delta.x, y: cam.y + delta.y }));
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

  const zoomAtLogical = useCallback((cursorLogical: { x: number; y: number }, factor: number) => {
    setCamera((cam) => zoomCameraAtLogicalCursor(cam, cursorLogical, factor));
  }, []);

  const onWheel = (event: React.WheelEvent<HTMLDivElement>) => {
    const metrics = readSurfaceMetrics();
    if (!metrics) return;
    const cursor = clientToLogicalSurface(event.clientX, event.clientY, metrics);
    zoomAtLogical(cursor, event.deltaY < 0 ? 1.1 : 0.9);
  };

  /** Toolbar +/- zoom around the viewport center (logical client dimensions). */
  const zoomBy = (factor: number) => {
    const metrics = readSurfaceMetrics();
    if (!metrics) {
      zoomAtLogical({ x: 0, y: 0 }, factor);
      return;
    }
    zoomAtLogical(logicalSurfaceCenter(metrics), factor);
  };

  /** Visible frame-space rect for centering imported images (logical client size). */
  const currentViewportInFrame = useCallback(() => {
    const metrics = readSurfaceMetrics();
    return viewportInFrame(
      metrics ?? { clientWidth: 800, clientHeight: 600 },
      camera,
    );
  }, [camera, readSurfaceMetrics]);

  /**
   * Normalize raster → PNG asset via paintingSaveAsset → durable image mark
   * via insertImageMark (history, labels, dirty, immediate selection).
   */
  const importImageFromBlob = useCallback(
    async (blob: Blob, declaredMime?: string | null) => {
      try {
        const normalized = await normalizeRasterToPngBase64(blob, declaredMime);
        const asset = await paintingSaveAsset(source.id, normalized.pngBase64);
        const mark = buildInsertedImageMark({
          assetId: asset.assetId,
          naturalWidth: normalized.naturalWidth,
          naturalHeight: normalized.naturalHeight,
          viewport: currentViewportInFrame(),
          mimeType: "image/png",
        });
        canvas.insertImageMark(mark);
        setImageAssets((prev) => ({
          ...prev,
          [asset.assetId]: {
            status: "ready",
            dataUrl: imageAssetDataUrl(normalized.pngBase64, "image/png"),
          },
        }));
        setNotice("Image imported");
      } catch (err) {
        setNotice(`Import failed: ${formatImageImportError(err)}`);
      }
    },
    [canvas, currentViewportInFrame, source.id],
  );

  useEffect(() => {
    const onPaste = (event: ClipboardEvent) => {
      const target = event.target as HTMLElement | null;
      if (target?.tagName === "INPUT" || target?.tagName === "TEXTAREA") return;
      if (editingText) return;
      const file = imageFileFromDataTransfer(event.clipboardData);
      if (!file) return;
      event.preventDefault();
      void importImageFromBlob(file, file.type);
    };
    window.addEventListener("paste", onPaste);
    return () => window.removeEventListener("paste", onPaste);
  }, [editingText, importImageFromBlob]);

  const save = useCallback(async (): Promise<boolean> => {
    if (busy) return false;
    setBusy("save");
    try {
      if (draftSaveTimerRef.current !== null) {
        window.clearTimeout(draftSaveTimerRef.current);
        draftSaveTimerRef.current = null;
      }
      if (draftSaveInFlightRef.current) {
        await draftSaveInFlightRef.current.catch(() => undefined);
      }
      const objects = canvas.objects;
      const redactions = objects.filter((object) => object.mark.kind === "redact");
      let nextFrameAssetId = basePaintingRef.current.frame?.assetId ?? "";
      let nextFrame = frameBase64;
      if (redactions.length > 0 && frameBase64 && basePaintingRef.current.frame) {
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
      // Full composition thumbnail: frame + all marks with image asset resolution
      // so imported images appear on the Cave Wall list card after save.
      const exportBounds = hasFrame
        ? { x: 0, y: 0, width: frameWidth, height: frameHeight }
        : framelessPaintingExportBounds(frameWidth, frameHeight, objects.map((object) => object.mark));
      const thumbPng = await bakeToPng({
        frameBase64: hasFrame ? nextFrame : null,
        physicalWidth: Math.round(exportBounds.width * dpr),
        physicalHeight: Math.round(exportBounds.height * dpr),
        devicePixelRatio: dpr,
        marks: objects.map((object) => object.mark),
        originX: exportBounds.x,
        originY: exportBounds.y,
        containerLookup: canvas.lookup,
        resolveImageAsset,
        resolveImageAssetAsync,
      });
      const thumbAsset = await paintingSaveAsset(source.id, thumbPng);
      const editable = objects.filter((object) => object.mark.kind !== "redact");
      const next: Painting = {
        ...basePaintingRef.current,
        title,
        objects: editable,
        labelCounters: canvas.counters,
        frame: basePaintingRef.current.frame
          ? { ...basePaintingRef.current.frame, assetId: nextFrameAssetId }
          : undefined,
        thumbnailAssetId: thumbAsset.assetId,
        privacy: {
          ...basePaintingRef.current.privacy,
          redactionsApplied: basePaintingRef.current.privacy.redactionsApplied || redactions.length > 0,
        },
      };
      await paintingSave(source.id, { schemaVersion: 1, painting: next as unknown as Record<string, unknown> });
      if (nextFrame !== frameBase64) setFrameBase64(nextFrame);
      if (editable.length !== objects.length) canvas.setObjects(editable, canvas.counters);
      basePaintingRef.current = next;
      latestDraftRef.current = next;
      dirtyRef.current = false;
      setDirty(false);
      setNotice("Saved");
      return true;
    } catch (err) {
      setNotice(`Save failed: ${describeError(err)}`);
      return false;
    } finally {
      setBusy(null);
    }
  }, [busy, canvas, frameBase64, frameWidth, frameHeight, dpr, source, title, hasFrame, resolveImageAsset, resolveImageAssetAsync]);

  const closeEditor = useCallback(async () => {
    if (busy) return;
    if (dirtyRef.current) {
      const saved = await save();
      if (!saved) return;
    }
    onClose();
  }, [busy, onClose, save]);

  const sendToAgent = useCallback(async () => {
    if (busy) return;
    setBusy("send");
    try {
      const painting: Painting = {
        ...basePaintingRef.current,
        title,
        objects: canvas.objects,
        labelCounters: canvas.counters,
      };
      // Send the actual visible editor surface, not the fixed 1920x1080
      // painting frame. That frame is a starting canvas, while the editor
      // supports arbitrary pan/zoom and marks outside it. The screenshot is
      // cropped to the surface below the Cave Wall title/header.
      const captured = await captureSurfaceFrame(surfaceRef.current);
      const imageBase64 = captured.pngBase64;
      const target = caveWallChatAttachmentTarget();
      if (!target) {
        throw new Error("No Main chat is available to receive this painting");
      }
      const attachment = await target.store.getState().addPaintingAttachment({
        manifest: buildPaintingManifest(painting),
        imageBase64,
        title,
        objectCount: canvas.objects.length,
        imageMeta: {
          width: captured.physicalWidth,
          height: captured.physicalHeight,
          mimeType: "image/png",
          byteLength: Math.floor((imageBase64.length * 3) / 4),
          source: "painting",
        },
        hasUsefulAnchors: Object.keys(painting.objectAnchors ?? {}).length > 0,
      });
      if (!target.store.getState().smartPasteAttachments.some((item) => item.id === attachment.id)) {
        throw new Error("Painting was not retained in the target chat composer");
      }
      setBusy(null);
      onOpenChat(target.surfaceId);
    } catch (err) {
      setNotice(`Send failed: ${describeError(err)}`);
      setBusy(null);
    }
  }, [busy, canvas, source, title, onOpenChat]);

  return (
    <div className="absolute bottom-0 left-[var(--app-nav-width)] right-0 top-0 flex flex-col overflow-hidden">
      <PaintingToolbarShell
        left={
          <CaveWallTitleCluster
            title={title}
            dirty={dirty}
            onTitleChange={(value) => {
              setTitle(value);
              markDirty();
            }}
            onBack={() => void closeEditor()}
            backIcon={<ArrowLeft size={14} />}
          />
        }
        hint={
          notice ??
          `zoom ${(camera.zoom * 100).toFixed(0)}% · ${canvas.objects.length} mark(s) · arrow/line: click-click places bends · drag midpoint to bend · double-click to label`
        }
        tray={
          <>
            <button
              type="button"
              title="Pan (or hold Space and drag; wheel zooms)"
              data-toolbar-control="pan"
              onClick={() => selectWallTool("pan")}
              className={toolbarButtonClass(wallTool === "pan")}
            >
              <Hand size={15} />
            </button>
            <SharedDrawingToolButtons activeTool={wallTool} onSelect={selectWallTool} />
            <button
              type="button"
              title={canvas.toolLocked ? "Tool stays active after drawing (click to release)" : "Keep tool active after drawing"}
              data-toolbar-control="lock"
              onClick={() => canvas.setToolLocked(!canvas.toolLocked)}
              className={toolbarButtonClass(canvas.toolLocked)}
            >
              {canvas.toolLocked ? <Lock size={14} /> : <LockOpen size={14} />}
            </button>
            <button
              type="button"
              title="Import image (PNG, JPEG, WebP) — or Ctrl+V to paste"
              data-toolbar-control="import-image"
              onClick={() => fileInputRef.current?.click()}
              className={toolbarButtonClass(false)}
            >
              <ImagePlus size={15} />
            </button>
            <input
              ref={fileInputRef}
              type="file"
              accept={IMPORT_IMAGE_ACCEPT}
              className="hidden"
              onChange={(event) => {
                const file = event.target.files?.[0];
                event.target.value = "";
                if (!file) return;
                void importImageFromBlob(file, file.type);
              }}
            />
            <ToolbarSeparator />
            <button
              type="button"
              title="Zoom out"
              data-toolbar-control="zoom-out"
              onClick={() => zoomBy(1 / 1.2)}
              className={toolbarButtonClass(false)}
            >
              <ZoomOut size={15} />
            </button>
            <button
              type="button"
              title="Zoom in"
              data-toolbar-control="zoom-in"
              onClick={() => zoomBy(1.2)}
              className={toolbarButtonClass(false)}
            >
              <ZoomIn size={15} />
            </button>
            <ToolbarSeparator />
            <button
              type="button"
              title="Undo (Ctrl+Z)"
              data-toolbar-control="undo"
              onClick={canvas.undo}
              className={toolbarButtonClass(false)}
            >
              <Undo2 size={15} />
            </button>
            <button
              type="button"
              title="Redo (Ctrl+Y)"
              data-toolbar-control="redo"
              onClick={canvas.redo}
              className={toolbarButtonClass(false)}
            >
              <Redo2 size={15} />
            </button>
            <ToolbarSeparator />
            <button
              type="button"
              title="Send annotations to the agent"
              data-toolbar-control="send"
              disabled={busy !== null}
              onClick={() => void sendToAgent()}
              className="flex h-8 items-center gap-1.5 rounded-panel bg-[rgba(var(--mode-accent-rgb),0.16)] px-2.5 text-[var(--mode-accent)] transition disabled:opacity-50"
            >
              <Send size={14} />
              <span className="mono text-meta font-semibold uppercase tracking-[0.5px]">{busy === "send" ? "Attaching…" : "Send"}</span>
            </button>
            <button
              type="button"
              title="Save painting"
              data-toolbar-control="save"
              disabled={busy !== null}
              onClick={() => void save()}
              className="flex h-8 items-center gap-1.5 rounded-panel px-2.5 text-[var(--text-secondary)] transition hover:text-[var(--text-primary)] disabled:opacity-50"
            >
              <SaveIcon size={14} />
              <span className="mono text-meta font-semibold uppercase tracking-[0.5px]">{busy === "save" ? "Saving…" : "Save"}</span>
            </button>
          </>
        }
      />

      <div className="relative min-h-0 flex-1">
        <div
          ref={surfaceRef}
          data-cave-wall-capture-surface
          className={`absolute inset-0 overflow-hidden bg-[#0b0b0d] ${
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
                className="pointer-events-none absolute inset-0 select-none rounded-control border border-[var(--glass-border)]"
                draggable={false}
              />
            ) : hasFrame ? (
              <div className="mono absolute inset-0 flex items-center justify-center rounded-control border border-dashed border-[var(--glass-border)] text-ui text-[var(--text-muted)]">
                frame asset unavailable
              </div>
            ) : null}
            <svg width={frameWidth} height={frameHeight} className="absolute inset-0 overflow-visible">
              <PaintingLayer
                objects={canvas.objects}
                draft={canvas.draft}
                selectedIds={canvas.selectedIds}
                selectedMark={canvas.selectedMark}
                marquee={canvas.marquee}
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
                resolveImageAsset={resolveImageAsset}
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
