import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ChevronLeft, ChevronRight, Download, Minus, Paintbrush, Plus, X } from "lucide-react";
import { captureSurfaceFrame } from "../paintings/surfaceCapture";
import { saveViewerImage } from "../../ipc/viewerImageSave";

export interface ViewedImage {
  src: string;
  alt?: string;
  credit?: string;
  sourceUrl?: string;
}

/**
 * One viewer for app-hosted images (OpenUI, POIs, attachments, generated
 * images and screenshots). The browser's separately composited WebView still
 * draws its ink inside the page, but both paths use Cave Paintings data.
 *
 * The displayed image URL stays fixed while the viewer is open. Background
 * upgrades to a differently sized thumbnail cannot cause spontaneous zooms.
 */
export function SharedImageViewer({ images, initialIndex = 0, title, onClose, onOpenSource, downloadName }: {
  images: ViewedImage[];
  initialIndex?: number;
  title: string;
  onClose: () => void;
  onOpenSource?: (url: string) => void;
  downloadName?: string;
}) {
  const [index, setIndex] = useState(Math.max(0, Math.min(initialIndex, images.length - 1)));
  const [zoom, setZoom] = useState(1);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const [annotating, setAnnotating] = useState(false);
  const [paintingCapture, setPaintingCapture] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const drag = useRef<{ x: number; y: number; startX: number; startY: number } | null>(null);
  const photo = images[index];
  useEffect(() => {
    setZoom(1);
    setPan({ x: 0, y: 0 });
  }, [index]);
  useEffect(() => {
    const oldOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    closeRef.current?.focus();
    const keydown = (event: KeyboardEvent) => {
      if (event.key === "Escape") { event.stopPropagation(); onClose(); }
      if (event.key === "ArrowLeft") setIndex((value) => (value + images.length - 1) % images.length);
      if (event.key === "ArrowRight") setIndex((value) => (value + 1) % images.length);
    };
    document.addEventListener("keydown", keydown, true);
    return () => {
      document.body.style.overflow = oldOverflow;
      document.removeEventListener("keydown", keydown, true);
    };
  }, [onClose, images.length]);
  if (!photo) return null;
  const setClampedZoom = (value: number) => {
    const next = Math.min(4, Math.max(1, value));
    setZoom(next);
    if (next === 1) setPan({ x: 0, y: 0 });
  };
  const saveImage = async () => {
    if (!downloadName || !photo || saving) return;
    setSaving(true);
    setError(null);
    try {
      await saveViewerImage(photo.src, downloadName);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(false);
    }
  };
  const annotate = async () => {
    setAnnotating(true);
    setError(null);
    try {
      // Freeze the viewer scene, not its toolbar/metadata/navigation. Keeping
      // the hidden chrome in layout preserves the exact image position and
      // size the user was looking at when they started annotating.
      setPaintingCapture(true);
      // Allow the chrome-free state to commit and reach the WebView compositor
      // before CapturePreview reads its pixels.
      await new Promise<void>((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
      );
      const frame = await captureSurfaceFrame(contentRef.current);
      onClose();
      requestAnimationFrame(() => {
        window.dispatchEvent(new CustomEvent("cave-paintings:open", { detail: { frame, fitToViewport: true } }));
      });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
      setAnnotating(false);
    } finally {
      setPaintingCapture(false);
    }
  };
  return createPortal(
    <div role="dialog" aria-modal="true" aria-label={title}
      data-shared-image-viewer
      data-painting-capture={paintingCapture}
      className="fixed inset-0 z-[1400] flex flex-col bg-[#11161e]/95 text-white"
      onMouseDown={(event) => { if (event.target === event.currentTarget) onClose(); }}>
      <header data-image-viewer-chrome className={`flex shrink-0 items-center justify-between gap-3 border-b border-white/15 px-4 py-3 ${paintingCapture ? "invisible" : ""}`}>
        <span className="min-w-0 truncate text-sm font-semibold">{title}{images.length > 1 ? ` · ${index + 1} of ${images.length}` : ""}</span>
        <div className="flex items-center gap-2">
          {downloadName && <button type="button" onClick={() => void saveImage()} disabled={saving}
            title="Save image" aria-label="Download image"
            className="rounded p-2 hover:bg-white/15 disabled:opacity-50">
            <Download size={18}/></button>}
          <button type="button" title="Annotate with Cave Paintings" aria-label="Annotate image"
            disabled={annotating} onClick={() => void annotate()}
            className="rounded p-2 hover:bg-white/15 disabled:opacity-50"><Paintbrush size={18} /></button>
          <button type="button" aria-label="Zoom out" disabled={zoom === 1}
            onClick={() => setClampedZoom(zoom - 0.5)}
            className="rounded p-2 hover:bg-white/15 disabled:opacity-30"><Minus size={18}/></button>
          <span className="min-w-10 text-center text-xs">{Math.round(zoom * 100)}%</span>
          <button type="button" aria-label="Zoom in" disabled={zoom === 4}
            onClick={() => setClampedZoom(zoom + 0.5)}
            className="rounded p-2 hover:bg-white/15 disabled:opacity-30"><Plus size={18}/></button>
          <button ref={closeRef} type="button" aria-label="Close photo viewer"
            onClick={onClose} className="rounded p-2 hover:bg-white/15"><X size={20}/></button>
        </div>
      </header>
      {error && <p role="alert" className="px-4 py-2 text-xs text-red-300">{error}</p>}
      <div ref={contentRef} data-image-viewer-surface className="relative flex min-h-0 flex-1 items-center justify-center overflow-hidden">
        <img src={photo.src} alt={photo.alt ?? title} draggable={false}
          onPointerDown={(event) => {
            if (zoom <= 1) return;
            event.currentTarget.setPointerCapture(event.pointerId);
            drag.current = { x: event.clientX, y: event.clientY, startX: pan.x, startY: pan.y };
          }}
          onPointerMove={(event) => {
            if (!drag.current) return;
            setPan({ x: drag.current.startX + event.clientX - drag.current.x,
              y: drag.current.startY + event.clientY - drag.current.y });
          }}
          onPointerUp={() => { drag.current = null; }}
          onPointerCancel={() => { drag.current = null; }}
          style={{ transform: `translate(${pan.x}px, ${pan.y}px) scale(${zoom})`, touchAction: "none" }}
          className={`max-h-full max-w-full select-none object-contain ${zoom > 1 ? "cursor-grab active:cursor-grabbing" : ""}`} />
        {images.length > 1 && !paintingCapture && <>
          <button type="button" aria-label="Previous photo"
            onClick={() => setIndex((value) => (value + images.length - 1) % images.length)}
            className="absolute left-3 top-1/2 rounded-full bg-black/65 p-3 hover:bg-black"><ChevronLeft size={22}/></button>
          <button type="button" aria-label="Next photo"
            onClick={() => setIndex((value) => (value + 1) % images.length)}
            className="absolute right-3 top-1/2 rounded-full bg-black/65 p-3 hover:bg-black"><ChevronRight size={22}/></button>
        </>}
      </div>
      {(photo.credit || images.length > 1) && (
        <footer data-image-viewer-chrome className={`flex shrink-0 flex-col items-center gap-2 border-t border-white/15 px-4 py-3 ${paintingCapture ? "invisible" : ""}`}>
          {photo.credit && (photo.sourceUrl && onOpenSource
            ? <button type="button" onClick={() => onOpenSource(photo.sourceUrl!)}
                className="max-w-full truncate text-xs text-white/75 hover:underline">{photo.credit} · View source</button>
            : <span className="max-w-full truncate text-xs text-white/75">{photo.credit}</span>)}
          {images.length > 1 && <div className="flex max-w-full gap-2 overflow-x-auto py-1">
            {images.map((item, position) => <button key={`${item.src}:${position}`} type="button"
              aria-label={`Show photo ${position + 1}`} aria-pressed={index === position}
              onClick={() => setIndex(position)}
              className={`shrink-0 rounded border-2 ${index === position ? "border-white" : "border-transparent"}`}>
              <img src={item.src} alt="" loading="lazy" className="h-12 w-16 rounded object-cover"/>
            </button>)}
          </div>}
        </footer>
      )}
    </div>, document.body,
  );
}
