import type { SmartPasteAttachment } from "../../stores/chatHistoryStore";
import { smartPasteVisiblePreview } from "../../lib/smartPastePresentation";
import { MarkdownView } from "../ui/MarkdownView";

export function SmartPasteTextPreview({ attachment }: { attachment: SmartPasteAttachment }) {
  const summary = attachment.mode === "summary" ? attachment.summary?.trim() : null;
  if (summary) {
    return (
      <div className="mt-3 flex min-h-0 flex-1 flex-col gap-3">
        <div className="min-h-0 flex-1 overflow-y-auto rounded-surface border border-[rgba(201,168,76,0.32)] bg-[rgba(201,168,76,0.055)] p-4">
          <div className="mono mb-2 text-label font-semibold uppercase tracking-wide text-[var(--accent-gold)]">Generated summary</div>
          <div data-smart-paste-generated-summary className="min-w-0 break-words text-body leading-[1.6] text-[var(--text-primary)]">
            <MarkdownView markdown={smartPasteVisiblePreview(attachment)} />
          </div>
        </div>
        <details className="shrink-0 rounded-surface border border-[var(--glass-border)] bg-[rgba(28,28,32,0.34)]">
          <summary className="cursor-pointer px-4 py-2 text-ui font-semibold text-[var(--text-secondary)]">View original pasted text</summary>
          <pre data-smart-paste-original-text className="mono max-h-[46vh] overflow-auto whitespace-pre-wrap break-words border-t border-[var(--glass-border)] p-4 text-body leading-[1.6] text-[var(--text-secondary)]">
            {attachment.text}
          </pre>
        </details>
      </div>
    );
  }
  return (
    <pre data-smart-paste-original-text className="mono mt-3 min-h-0 flex-1 overflow-auto whitespace-pre-wrap break-words rounded-surface border border-[var(--glass-border)] bg-[rgba(28,28,32,0.34)] p-4 text-body leading-[1.6] text-[var(--text-secondary)]">
      {attachment.text}
    </pre>
  );
}
