import {
  Ban,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  LoaderCircle,
  ShieldAlert,
  Terminal,
  XCircle,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type {
  ToolCall,
  ToolCallStatus,
  ToolOutputView,
  ToolTargetView,
  ToolTimeline,
} from "../../lib/toolTimeline";

type DetailEntry = {
  label: string;
  value: string;
  pre?: boolean;
  tone?: "default" | "error";
};

type StatusMeta = {
  label: string;
  className: string;
  Icon: typeof Clock;
};

const STATUS_META: Record<ToolCallStatus, StatusMeta> = {
  pending: {
    label: "pending",
    className: "border-[rgba(148,176,212,0.28)] bg-[rgba(148,176,212,0.08)] text-[var(--text-secondary)]",
    Icon: Clock,
  },
  permission_required: {
    label: "permission required",
    className: "border-[rgba(201,168,76,0.38)] bg-[rgba(201,168,76,0.1)] text-[var(--accent-gold)]",
    Icon: ShieldAlert,
  },
  running: {
    label: "running",
    className: "border-[rgba(77,184,200,0.34)] bg-[rgba(77,184,200,0.1)] text-[var(--accent-cyan)]",
    Icon: LoaderCircle,
  },
  success: {
    label: "success",
    className: "border-[rgba(78,201,139,0.34)] bg-[rgba(78,201,139,0.08)] text-[var(--status-green)]",
    Icon: CheckCircle2,
  },
  failed: {
    label: "failed",
    className: "border-[rgba(217,85,85,0.36)] bg-[rgba(217,85,85,0.08)] text-[var(--status-red)]",
    Icon: XCircle,
  },
  denied: {
    label: "denied",
    className: "border-[rgba(217,85,85,0.36)] bg-[rgba(217,85,85,0.08)] text-[var(--status-red)]",
    Icon: Ban,
  },
  cancelled: {
    label: "cancelled",
    className: "border-[rgba(217,144,58,0.34)] bg-[rgba(217,144,58,0.08)] text-[var(--status-amber)]",
    Icon: XCircle,
  },
};

function preview(value: string, maxLength = 900): string {
  if (value.length <= maxLength) return value;
  return `${value.slice(0, maxLength).trimEnd()}\n... truncated`;
}

function maybeEntry(label: string, value: string | number | undefined, pre = false): DetailEntry | null {
  if (typeof value === "number") return { label, value: String(value), pre };
  if (!value) return null;
  return { label, value: pre ? preview(value) : value, pre };
}

export function toolTargetEntries(target: ToolTargetView): DetailEntry[] {
  return [
    maybeEntry("summary", target.summary),
    maybeEntry("path", target.path),
    maybeEntry("cwd", target.cwd),
    maybeEntry("commandPreview", target.commandPreview, true),
    maybeEntry("url", target.url),
    maybeEntry("query", target.query),
  ].filter((entry): entry is DetailEntry => entry !== null);
}

function outputEntries(output: ToolOutputView | undefined): DetailEntry[] {
  if (!output) return [];
  return [
    maybeEntry("stdout", output.stdout, true),
    maybeEntry("stderr", output.stderr, true),
    maybeEntry("text", output.text, true),
    maybeEntry("exitCode", output.exitCode),
    maybeEntry("matchCount", output.matchCount),
    maybeEntry("entryCount", output.entryCount),
  ].filter((entry): entry is DetailEntry => entry !== null);
}

export function toolOutputEntries(tool: ToolCall): DetailEntry[] {
  return [
    maybeEntry("runtime", tool.runtime),
    ...outputEntries(tool.output),
    tool.error ? { label: "error", value: preview(tool.error), pre: true, tone: "error" as const } : null,
  ].filter((entry): entry is DetailEntry => entry !== null);
}

function permissionEntries(tool: ToolCall): DetailEntry[] {
  const permission = tool.permission;
  if (!permission) return [];
  return [
    maybeEntry("permissionTitle", permission.userFacingTitle),
    maybeEntry("permissionRisk", permission.userFacingRisk),
    maybeEntry("permissionReason", permission.reason),
    maybeEntry("actionClass", permission.actionClass),
    maybeEntry("decision", permission.decision),
    maybeEntry("scope", permission.scope),
  ].filter((entry): entry is DetailEntry => entry !== null);
}

function uniqueTools(tools: ToolCall[]): ToolCall[] {
  const seen = new Set<string>();
  const visible: ToolCall[] = [];
  for (const tool of tools) {
    if (seen.has(tool.toolCallId)) continue;
    seen.add(tool.toolCallId);
    visible.push(tool);
  }
  return visible;
}

function DetailList({ entries }: { entries: DetailEntry[] }) {
  if (entries.length === 0) return null;
  return (
    <dl className="mt-2 grid gap-1.5">
      {entries.map((entry) => (
        <div
          key={entry.label}
          data-tool-detail={entry.label}
          className="grid min-w-0 grid-cols-[108px_minmax(0,1fr)] gap-2 text-[10.5px] leading-[1.45]"
        >
          <dt className="mono truncate text-[var(--text-muted)]">{entry.label}</dt>
          <dd className="m-0 min-w-0">
            {entry.pre ? (
              <pre
                className={`mono m-0 max-h-[140px] overflow-auto whitespace-pre-wrap break-words rounded-[6px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.46)] px-2 py-1.5 text-[10px] leading-[1.5] ${
                  entry.tone === "error" ? "text-[var(--status-red)]" : "text-[var(--text-secondary)]"
                }`}
              >
                {entry.value}
              </pre>
            ) : (
              <span className="break-words text-[var(--text-secondary)]">{entry.value}</span>
            )}
          </dd>
        </div>
      ))}
    </dl>
  );
}

const LIVE_STATUSES = new Set<ToolCallStatus>(["pending", "running", "permission_required"]);

function ToolRow({ tool }: { tool: ToolCall }) {
  const status = STATUS_META[tool.status];
  const Icon = status.Icon;
  const [open, setOpen] = useState(false);
  const targetEntries = toolTargetEntries(tool.target);
  const resultEntries = toolOutputEntries(tool);
  const auditEntries = permissionEntries(tool);
  const Chevron = open ? ChevronDown : ChevronRight;

  return (
    <article
      data-tool-timeline-row="true"
      data-tool-call-id={tool.toolCallId}
      data-tool-name={tool.toolName}
      data-tool-status={tool.status}
      className="overflow-hidden rounded-[8px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.34)]"
    >
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex min-w-0 w-full items-center gap-2 px-3 py-2 text-left transition hover:bg-[rgba(77,184,200,0.04)]"
      >
        <Chevron size={11} className="shrink-0 text-[var(--text-muted)]" />
        <Terminal size={12} className="shrink-0 text-[var(--accent-cyan)]" />
        <span className="mono min-w-0 flex-1 truncate text-[11px] font-semibold text-[var(--text-primary)]">
          {tool.target.summary || tool.toolName}
        </span>
        <span
          data-tool-status-label={tool.status}
          className={`mono inline-flex shrink-0 items-center gap-1 rounded-[6px] border px-2 py-0.5 text-[9px] font-semibold uppercase ${status.className}`}
        >
          <Icon size={10} className={tool.status === "running" ? "animate-spin" : undefined} />
          {status.label}
        </span>
      </button>
      {open && (
        <div className="border-t border-[var(--glass-border)] px-3 py-2.5">
          <div className="mono flex min-w-0 flex-wrap gap-x-3 gap-y-1 text-[9.5px] text-[var(--text-muted)]">
            <span>toolName: <span className="text-[var(--accent-cyan)]">{tool.toolName}</span></span>
            <span>toolCallId: <span className="text-[var(--text-secondary)]">{tool.toolCallId}</span></span>
          </div>
          <DetailList entries={targetEntries} />
          <DetailList entries={resultEntries} />
          <DetailList entries={auditEntries} />
        </div>
      )}
    </article>
  );
}

function ToolGroup({ item }: { item: { id: string; title: string; tools: ToolCall[] } }) {
  const tools = uniqueTools(item.tools);
  const isLive = tools.some((t) => LIVE_STATUSES.has(t.status));
  const [open, setOpen] = useState(() => tools.some((t) => LIVE_STATUSES.has(t.status)));
  const userToggledRef = useRef(false);

  useEffect(() => {
    if (userToggledRef.current) return;
    if (!isLive) setOpen(false);
  }, [isLive]);

  const Chevron = open ? ChevronDown : ChevronRight;

  return (
    <div data-tool-timeline-group="true" className="flex min-w-0 flex-col">
      <button
        type="button"
        onClick={() => { userToggledRef.current = true; setOpen((v) => !v); }}
        className="mono inline-flex items-center gap-1.5 self-start text-[10px] font-semibold uppercase tracking-[1px] text-[var(--text-secondary)] transition-colors hover:text-[var(--text-primary)]"
      >
        <Chevron size={10} className="shrink-0" />
        {item.title}
      </button>
      {open && (
        <div className="mt-2 flex flex-col gap-2">
          {tools.map((tool) => (
            <ToolRow key={tool.toolCallId} tool={tool} />
          ))}
        </div>
      )}
    </div>
  );
}

export function ToolTimelineBlock({ timeline }: { timeline?: ToolTimeline }) {
  if (!timeline || timeline.items.length === 0) return null;

  return (
    <div data-tool-timeline-block="true" className="mb-3 flex min-w-0 flex-col gap-2">
      {timeline.items.map((item) => {
        if (item.kind === "progress") {
          return (
            <div
              key={item.id}
              data-tool-timeline-progress="true"
              className="border-l-2 border-[var(--accent-cyan)] py-1.5 pl-3 text-[13px] font-semibold leading-[1.65] text-[var(--text-primary)]"
            >
              {item.content}
            </div>
          );
        }

        return <ToolGroup key={item.id} item={item} />;
      })}
    </div>
  );
}
