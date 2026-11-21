import type { MouseEvent } from "react";
import { X } from "lucide-react";
import type { SessionMetadata } from "../../ipc/sessions";
import { toneAlpha, toneVar } from "./tones";
import { SessionBridgeTags } from "../messaging/SessionBridgeTags";

function formatSessionTimestamp(value: string): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "unknown";
  const diffMs = Date.now() - date.getTime();
  const minutes = Math.floor(diffMs / 60_000);
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  if (days < 7) return `${days}d`;
  return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function formatSessionTokenCount(tokens: number): string {
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}k`;
  return String(tokens);
}

function formatSessionMeta(session: SessionMetadata): string {
  const messageLabel = session.messageCount === 1 ? "msg" : "msgs";
  return `${session.messageCount} ${messageLabel} · ${formatSessionTokenCount(session.tokenCount)} tokens`;
}

export function SessionCard({
  session,
  active = false,
  compact = false,
  showPreview,
  onLoad,
  onOpenWorkstation,
  onDelete,
  className = "",
}: {
  session: SessionMetadata;
  active?: boolean;
  compact?: boolean;
  showPreview?: boolean;
  onLoad: () => void;
  onOpenWorkstation?: () => void;
  onDelete?: (event: MouseEvent<HTMLButtonElement>) => void;
  className?: string;
}) {
  const previewVisible = showPreview ?? !compact;
  const rootClasses = [
    "group relative flex flex-col border border-[var(--glass-border)] text-left transition",
    compact ? "min-h-[70px] rounded-[var(--r-md)] px-3 py-2.5" : "min-h-[118px] rounded-[var(--r-md)] px-3.5 py-3",
    active
      ? "border-[rgba(var(--mode-accent-rgb),0.42)] bg-[rgba(231,229,224,0.09)]"
      : "bg-[rgba(28,28,32,0.4)] hover:border-[rgba(var(--mode-accent-rgb),0.34)] hover:bg-[rgba(28,28,32,0.56)]",
    className,
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <article
      data-session-row
      data-session-id={session.sessionId}
      data-session-title={session.title}
      data-session-updated-at={session.updatedAt}
      data-active={active}
      className={rootClasses}
    >
      <button onClick={onLoad} className="flex min-h-0 flex-1 flex-col gap-[7px] text-left">
        <div className="flex items-center gap-2">
          <span
            aria-hidden="true"
            className="h-[7px] w-[7px] rounded-full"
            style={{
              background: active ? toneVar.accent : toneVar.muted,
              boxShadow: active ? `0 0 0 4px ${toneAlpha("accent", 0.11)}` : "none",
            }}
          />
          <span className="mono text-meta font-semibold uppercase tracking-[0.7px] text-[var(--text-muted)]">
            Session
          </span>
          {session.contextSize > 0 && !compact && (
            <span className="mono rounded-[var(--r-sm)] bg-[rgba(224,130,48,0.14)] px-[5px] py-px text-meta font-semibold tracking-[0.5px] text-[var(--status-amber)]">
              {formatSessionTokenCount(session.contextSize)} ctx
            </span>
          )}
          <span className="flex-1" />
          <span title={session.updatedAt} className="mono shrink-0 text-meta text-[var(--text-muted)]">
            {formatSessionTimestamp(session.updatedAt)}
          </span>
        </div>
        <div
          className={[
            compact ? "truncate text-body" : "line-clamp-2 text-subhead",
            "font-semibold leading-[1.4] text-[var(--text-primary)]",
          ].join(" ")}
        >
          {session.title}
        </div>
        <SessionBridgeTags sessionId={session.sessionId} />
        <div
          className={[
            "mono text-meta leading-[1.45] tracking-[0.3px] text-[var(--text-muted)]",
            previewVisible ? "line-clamp-2" : "truncate",
          ].join(" ")}
        >
          {previewVisible ? session.preview : formatSessionMeta(session)}
        </div>
      </button>
      <div className="mt-auto flex items-center gap-1.5 pt-2">
        {previewVisible && (
          <>
            <span className="mono rounded-[var(--r-sm)] border border-[var(--border)] px-1.5 py-px text-meta tracking-[0.3px] text-[var(--text-muted)]">
              {session.messageCount} msgs
            </span>
            <span className="mono rounded-[var(--r-sm)] border border-[var(--border)] px-1.5 py-px text-meta tracking-[0.3px] text-[var(--text-muted)]">
              {formatSessionTokenCount(session.tokenCount)} tokens
            </span>
          </>
        )}
        <span className="flex-1" />
        {onOpenWorkstation && (
          <button type="button" onClick={onOpenWorkstation} data-session-open-workstation className="rounded-control px-2 py-1 text-meta text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.06)]">
            Open in Workstation
          </button>
        )}
        {onDelete && (
          <button
            title="Delete session"
            onClick={onDelete}
            data-session-delete
            data-requires-confirmation="true"
            className="flex h-7 w-7 items-center justify-center rounded-[var(--r-sm)] text-[var(--text-muted)] opacity-70 transition hover:bg-[rgba(255,91,91,0.12)] hover:text-[var(--status-red)] group-hover:opacity-100"
          >
            <X size={13} />
          </button>
        )}
      </div>
    </article>
  );
}
