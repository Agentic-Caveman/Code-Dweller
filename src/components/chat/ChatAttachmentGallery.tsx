import { useState } from "react";
import type { SmartPasteAttachment } from "../../stores/chatHistoryStore";
import { SharedImageViewer } from "./SharedImageViewer";

const VISIBLE_IMAGES = 4;

/** Compact, right-aligned image previews for a sent user message. */
export function ChatAttachmentGallery({ attachments }: { attachments: SmartPasteAttachment[] }) {
  const [selectedIndex, setSelectedIndex] = useState<number | null>(null);
  const images = attachments.filter((attachment) => Boolean(attachment.imageBase64));
  if (images.length === 0) return null;

  const viewedImages = images.map((attachment) => ({
    src: `data:${attachment.imageMeta?.mimeType ?? "image/png"};base64,${attachment.imageBase64}`,
    alt: attachment.displayLabel ?? attachment.filename,
  }));
  const remaining = images.length - VISIBLE_IMAGES;

  return (
    <>
      <div data-chat-attachment-gallery className="mb-2 flex max-w-[min(936px,92%)] flex-wrap justify-end gap-2 self-end">
        {images.slice(0, VISIBLE_IMAGES).map((attachment, index) => (
          <button
            key={attachment.id}
            type="button"
            data-smart-paste-timeline-image={attachment.id}
            data-smart-paste-kind={attachment.kind ?? "document"}
            title={attachment.displayLabel ?? attachment.filename}
            aria-label={`View attached image ${index + 1} of ${images.length}`}
            onClick={() => setSelectedIndex(index)}
            className="h-[136px] w-[136px] shrink-0 overflow-hidden rounded-surface border border-[var(--glass-border)] bg-[rgba(16,16,18,0.32)] transition hover:border-[rgba(var(--mode-accent-rgb),0.5)]"
          >
            <img
              src={viewedImages[index]!.src}
              alt={attachment.displayLabel ?? attachment.filename}
              className="h-full w-full object-cover"
              draggable={false}
            />
          </button>
        ))}
        {remaining > 0 && (
          <button
            type="button"
            data-chat-attachment-overflow={remaining}
            aria-label={`View ${remaining} more attached images`}
            onClick={() => setSelectedIndex(VISIBLE_IMAGES)}
            className="flex h-[136px] w-[136px] shrink-0 items-center justify-center rounded-surface border border-[var(--glass-border)] bg-[rgba(28,28,32,0.8)] text-subhead font-semibold text-[var(--text-primary)] transition hover:border-[rgba(var(--mode-accent-rgb),0.5)]"
          >
            +{remaining} more
          </button>
        )}
      </div>
      {selectedIndex !== null && (
        <SharedImageViewer
          title="Attached images"
          images={viewedImages}
          initialIndex={selectedIndex}
          onClose={() => setSelectedIndex(null)}
        />
      )}
    </>
  );
}
