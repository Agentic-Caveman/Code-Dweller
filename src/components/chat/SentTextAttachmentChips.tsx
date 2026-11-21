import { FileText } from "lucide-react";
import { generateSmartPasteFilename, type SmartPasteAttachment } from "../../stores/chatHistoryStore";
import { smartPasteVisiblePreview } from "../../lib/smartPastePresentation";

/** Compact sent document/text attachments, aligned with the 136px image tiles. */
export function SentTextAttachmentChips({
  attachments,
  onPreview,
}: {
  attachments: readonly SmartPasteAttachment[];
  onPreview: (attachment: SmartPasteAttachment) => void;
}) {
  const documents = attachments.filter((attachment) => !attachment.imageBase64);
  if (documents.length === 0) return null;

  return (
    <div data-smart-paste-timeline-card-list className="mb-2 flex max-w-[min(936px,92%)] flex-wrap justify-end gap-2 self-end">
      {documents.map((attachment) => {
        const pasted = attachment.sourceKind === "paste"
          || (attachment.sourceKind == null && attachment.filename === generateSmartPasteFilename(attachment.text));
        const summarized = attachment.mode === "summary";
        const preview = smartPasteVisiblePreview(attachment).slice(0, 240);
        const displayName = attachment.displayLabel || attachment.filename;
        const extension = attachment.filename.split(".").pop()?.toUpperCase() || "FILE";
        const label = summarized ? "SUMMARY" : pasted ? "PASTED" : extension.slice(0, 6);
        return (
          <button
            key={attachment.id}
            type="button"
            data-smart-paste-timeline-card
            data-smart-paste-filename={attachment.filename}
            data-smart-paste-mode={attachment.mode}
            data-smart-paste-rag={attachment.rag?.status === "ready"}
            data-smart-paste-retrieved-chunk-count={attachment.retrievedChunkCount ?? 0}
            data-smart-paste-source-kind={attachment.sourceKind ?? "file"}
            onClick={() => onPreview(attachment)}
            aria-label={`View ${summarized ? "summary of " : ""}${pasted ? "pasted text" : displayName}`}
            title={`${displayName} · ${attachment.characterCount.toLocaleString()} chars`}
            className="flex h-[136px] w-[136px] shrink-0 flex-col overflow-hidden rounded-surface border border-[rgba(var(--mode-accent-rgb),0.24)] bg-[rgba(22,22,25,0.65)] p-2.5 text-left transition hover:border-[rgba(var(--mode-accent-rgb),0.5)]"
          >
            {pasted || summarized ? (
              <span data-sent-text-excerpt className="min-h-0 flex-1 overflow-hidden break-words text-body leading-[1.4] text-[var(--text-secondary)] [display:-webkit-box] [-webkit-box-orient:vertical] [-webkit-line-clamp:5]">
                {preview}
              </span>
            ) : (
              <span className="flex min-h-0 flex-1 flex-col gap-2 overflow-hidden">
                <FileText size={16} className="shrink-0 text-[var(--mode-accent)]" aria-hidden="true" />
                <span data-sent-document-name className="overflow-hidden break-all text-body font-semibold leading-[1.3] text-[var(--text-primary)] [display:-webkit-box] [-webkit-box-orient:vertical] [-webkit-line-clamp:4]">
                  {displayName}
                </span>
              </span>
            )}
            <span className="mt-1.5 flex shrink-0 items-center gap-1">
              <span className="mono rounded-control bg-[rgba(255,255,255,0.07)] px-1.5 py-0.5 text-micro font-semibold uppercase text-[var(--text-secondary)]">
                {label}
              </span>
              {attachment.imageAssetStatus === "unavailable" && (
                <span data-image-unavailable-label className="text-micro font-semibold text-[var(--status-red)]">Unavailable</span>
              )}
            </span>
          </button>
        );
      })}
    </div>
  );
}
