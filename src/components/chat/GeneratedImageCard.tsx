// ---------------------------------------------------------------------------
// GeneratedImageCard — the display half of image generation
// (docs/specs/image-generation.md §6.3, §6.4).
//
// A generated image is the subject of the turn, not a citation attached to it,
// so it is shown large enough to read at a glance rather than as a thumbnail.
// Three states share one footprint — placeholder, partial frame, result — so
// the transcript never jumps when the image resolves.
// ---------------------------------------------------------------------------

import { useEffect, useState } from "react";
import { Download, ImageOff, X } from "lucide-react";
import type { ImageCardItem } from "../../lib/toolTimeline";
import { generatedImageData } from "../../ipc/imageGeneration";

// §6.3, measured from the reference screenshots and expressed as fractions of
// window width so they hold across displays.
const INLINE_WIDTH = "min(28vw, 100%)";
const EXPANDED_WIDTH = "min(56vw, 92vw)";

function dataUrl(mimeType: string | undefined, base64: string): string {
  return `data:${mimeType ?? "image/png"};base64,${base64}`;
}

function formatBytes(bytes: number | undefined): string {
  if (!bytes) return "";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/** Rehydrate a restored card's bytes from disk. A card that came back from the
 *  session file carries a path and no frame; a live card already has its
 *  frame and never reads the disk. */
function useImageBytes(item: ImageCardItem): { base64?: string; missing: boolean } {
  const [loaded, setLoaded] = useState<string | undefined>(undefined);
  const [missing, setMissing] = useState(false);
  const path = item.path;
  const needsLoad = !item.imageBase64 && item.status === "ready" && Boolean(path);

  useEffect(() => {
    if (!needsLoad || !path) return;
    let cancelled = false;
    void generatedImageData(path)
      .then((stored) => {
        if (cancelled) return;
        // A null result means the file is gone — the session was purged, or the
        // user deleted it. Say so rather than showing a broken image element.
        if (stored) setLoaded(stored.imageBase64);
        else setMissing(true);
      })
      .catch(() => {
        if (!cancelled) setMissing(true);
      });
    return () => {
      cancelled = true;
    };
  }, [needsLoad, path]);

  return { base64: item.imageBase64 ?? loaded, missing };
}

export function GeneratedImageCard({ item }: { item: ImageCardItem }) {
  const [expanded, setExpanded] = useState(false);
  const { base64, missing } = useImageBytes(item);

  if (item.status === "failed") {
    return (
      <div
        data-generated-image-card={item.id}
        data-generated-image-status="failed"
        className="flex items-start gap-2 rounded-surface border border-[rgba(217,85,85,0.32)] bg-[rgba(20,14,14,0.4)] px-3 py-2.5"
        style={{ width: INLINE_WIDTH }}
      >
        <ImageOff size={13} className="mt-0.5 shrink-0 text-[var(--status-red)]" />
        <div className="min-w-0">
          <div className="text-body font-semibold text-[var(--text-primary)]">
            Image generation failed
          </div>
          <div className="mono mt-1 break-words text-meta leading-relaxed text-[var(--text-secondary)]">
            {item.error ?? "The provider returned no image."}
          </div>
        </div>
      </div>
    );
  }

  const showing = base64 && !missing;

  return (
    <>
      <figure
        data-generated-image-card={item.id}
        data-generated-image-status={item.status}
        data-generated-image-partial={item.partial === true}
        className="m-0 flex flex-col gap-1.5"
        style={{ width: INLINE_WIDTH }}
      >
        <button
          type="button"
          data-generated-image-expand={item.id}
          // Nothing to expand until there is a finished image to expand to.
          disabled={!showing || item.status !== "ready"}
          onClick={() => setExpanded(true)}
          title={item.prompt}
          className="group relative block w-full overflow-hidden rounded-surface border border-[rgba(var(--mode-accent-rgb),0.24)] bg-[rgba(16,16,18,0.36)] transition enabled:hover:border-[rgba(var(--mode-accent-rgb),0.5)]"
          // Square: this transport returns 1254x1254 and nothing changes that
          // (spec §2.3), so the placeholder can reserve the real footprint and
          // the card never reflows when the image lands.
          style={{ aspectRatio: item.width && item.height ? `${item.width} / ${item.height}` : "1 / 1" }}
        >
          {showing ? (
            <img
              src={dataUrl(item.mimeType, base64!)}
              alt={item.prompt ?? "Generated image"}
              className="h-full w-full object-cover"
              draggable={false}
            />
          ) : (
            <span
              data-generated-image-placeholder="true"
              className="absolute inset-0 flex items-center justify-center bg-[linear-gradient(110deg,rgba(255,255,255,0.02),rgba(var(--mode-accent-rgb),0.08),rgba(255,255,255,0.02))] bg-[length:220%_100%] motion-safe:animate-[shimmer_1.8s_ease-in-out_infinite]"
            >
              <span className="mono text-meta uppercase tracking-[1.2px] text-[var(--text-muted)]">
                {missing ? "Image no longer on disk" : "Generating"}
              </span>
            </span>
          )}
        </button>
        <figcaption className="mono flex items-center gap-2 text-label text-[var(--text-muted)]">
          {/* §5: the tool row says a network request left the machine. A
              generated image must never be the only evidence of egress. */}
          <span className="shrink-0 uppercase tracking-[1px]">
            {item.providerId === "chatgpt" ? "ChatGPT" : item.providerId}
          </span>
          {item.width && item.height ? <span>{item.width}×{item.height}</span> : null}
          {item.byteLength ? <span>{formatBytes(item.byteLength)}</span> : null}
          {item.prompt ? <span className="min-w-0 flex-1 truncate">{item.prompt}</span> : null}
        </figcaption>
      </figure>

      {expanded && showing && (
        <GeneratedImageOverlay item={item} base64={base64!} onClose={() => setExpanded(false)} />
      )}
    </>
  );
}

/** §6.3 — the expanded view: centred, with a title, a download, and room for a
 *  later Edit affordance without a rewrite. */
function GeneratedImageOverlay({
  item,
  base64,
  onClose,
}: {
  item: ImageCardItem;
  base64: string;
  onClose: () => void;
}) {
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") onClose();
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const filename = item.path?.split(/[\\/]/).pop() ?? `${item.id}.png`;

  return (
    <div
      data-generated-image-overlay={item.id}
      role="dialog"
      aria-modal="true"
      aria-label={item.prompt ?? "Generated image"}
      onClick={onClose}
      className="fixed inset-0 z-50 flex items-center justify-center bg-[rgba(0,0,0,0.72)] p-6 backdrop-blur-sm"
    >
      <div
        onClick={(event) => event.stopPropagation()}
        className="flex max-h-full flex-col gap-2 overflow-hidden rounded-overlay border border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(14,14,16,0.96)] p-3"
        style={{ width: EXPANDED_WIDTH }}
      >
        <div className="flex items-center gap-2">
          <span className="min-w-0 flex-1 truncate text-body text-[var(--text-primary)]">
            {item.prompt ?? "Generated image"}
          </span>
          <a
            data-generated-image-download={item.id}
            href={dataUrl(item.mimeType, base64)}
            download={filename}
            title="Download"
            className="shrink-0 rounded-control p-1 text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
          >
            <Download size={14} />
          </a>
          <button
            type="button"
            data-generated-image-close={item.id}
            onClick={onClose}
            title="Close"
            className="shrink-0 rounded-control p-1 text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
          >
            <X size={14} />
          </button>
        </div>
        <img
          src={dataUrl(item.mimeType, base64)}
          alt={item.prompt ?? "Generated image"}
          className="min-h-0 w-full flex-1 rounded-panel object-contain"
          draggable={false}
        />
        <div className="mono flex items-center gap-3 text-label text-[var(--text-muted)]">
          {item.modelId ? <span>{item.modelId}</span> : null}
          {item.width && item.height ? <span>{item.width}×{item.height}</span> : null}
          {item.byteLength ? <span>{formatBytes(item.byteLength)}</span> : null}
          {/* §6.5: subscription usage is not token-metered, and this codebase
              does not print a cost it did not measure. */}
          <span className="min-w-0 flex-1 truncate">
            Generated through ChatGPT · covered by the connected subscription
          </span>
        </div>
      </div>
    </div>
  );
}
