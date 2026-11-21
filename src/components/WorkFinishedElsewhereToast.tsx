import type { AttentionRecord } from "../stores/sessionAttentionStore";

export interface WorkFinishedElsewhereToastProps {
  record: AttentionRecord;
  sessionLabel?: string;
  onOpen: (record: AttentionRecord) => void;
  onDismiss: (attentionId: string) => void;
}

export function WorkFinishedElsewhereToast({
  record,
  sessionLabel,
  onOpen,
  onDismiss,
}: WorkFinishedElsewhereToastProps) {
  const visibleSessionLabel = sessionLabel ?? "Another session";
  return (
    <section
      role="status"
      aria-label={record.kind === "permissionRequired"
        ? `Action needed in ${visibleSessionLabel}`
        : sessionLabel ? `Work finished elsewhere in ${sessionLabel}` : "Work finished elsewhere"}
      className="pointer-events-auto w-[min(360px,calc(100vw-2rem))] rounded-overlay border border-[var(--glass-border)] bg-[rgba(18,18,22,0.96)] p-3.5 shadow-[0_16px_36px_rgba(0,0,0,0.55),0_0_0_1px_rgba(255,255,255,0.06)] backdrop-blur-[24px]"
    >
      <div className="flex items-start gap-2">
        <div className="min-w-0 flex-1">
          <p className="mono text-meta font-bold uppercase tracking-[0.16em] text-[var(--text-muted)]">
            {visibleSessionLabel}
          </p>
          <h2 className="mt-1 text-label font-semibold text-[var(--text-primary)]">{record.title}</h2>
          <p className="mt-1 line-clamp-3 text-body text-[var(--text-secondary)]">{record.bodyPreview}</p>
        </div>
        <button
          type="button"
          aria-label="Dismiss"
          className="rounded px-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]"
          onClick={() => onDismiss(record.attentionId)}
        >
          ×
        </button>
      </div>
      <button
        type="button"
        className="mt-3 rounded border border-[var(--accent)] px-2.5 py-1 text-label font-semibold text-[var(--accent)] transition hover:bg-[rgba(var(--accent-rgb),0.1)]"
        onClick={() => onOpen(record)}
      >
        Open
      </button>
    </section>
  );
}
