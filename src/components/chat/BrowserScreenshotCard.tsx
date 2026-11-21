import { useEffect, useState } from "react";
import { ImageOff } from "lucide-react";
import { readSessionImageAsset } from "../../ipc/sessionImageAssets";
import { SharedImageViewer } from "./SharedImageViewer";
import type { ToolTimelineItem } from "../../lib/toolTimeline";

type Capture = Extract<ToolTimelineItem, { kind: "browserCapture" }>;

export function BrowserScreenshotCard({ item }: { item: Capture }) {
  const [image, setImage] = useState<string | null>(null);
  const [error, setError] = useState(false);
  const [expanded, setExpanded] = useState(false);

  useEffect(() => {
    let mounted = true;
    setImage(null);
    setError(false);
    void readSessionImageAsset(item.sessionId, item.assetId).then((asset) => {
      if (!mounted) return;
      if (asset.sha256 !== item.sha256) { setError(true); return; }
      setImage(`data:${asset.mimeType};base64,${asset.imageBase64}`);
    }).catch(() => { if (mounted) setError(true); });
    return () => { mounted = false; };
  }, [item.sessionId, item.assetId, item.sha256]);

  return (
    <div data-browser-capture={item.assetId} className="min-w-0 max-w-full">
      {image ? (
        <button
          type="button"
          onClick={() => setExpanded(true)}
          aria-label="Open browser screenshot in image viewer"
          className="block max-w-full cursor-zoom-in border-0 bg-transparent p-0 text-left"
        >
          <img
            src={image}
            alt="Captured browser viewport"
            className="block h-auto max-h-[480px] max-w-full rounded-md object-contain"
            style={{ maxWidth: 520 }}
            draggable={false}
          />
        </button>
      ) : error ? (
        <span className="flex items-center gap-2 text-ui text-[var(--status-amber)]"><ImageOff size={14} /> Screenshot asset is unavailable or failed integrity verification</span>
      ) : <span className="text-ui text-[var(--text-muted)]">Loading screenshot from session evidence...</span>}
      {expanded && image && (
        <SharedImageViewer title="Browser screenshot" images={[{
          src: image, alt: "Full browser screenshot",
          ...(item.url ? { credit: `Captured from: ${item.url}` } : {}),
        }]} downloadName={`browser-evidence-${item.assetId}.png`}
          onClose={() => setExpanded(false)} />
      )}
    </div>
  );
}
