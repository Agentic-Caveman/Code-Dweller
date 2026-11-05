import { Fragment, useState, type ReactNode } from "react";
import { useStore } from "zustand";
import {
  Check,
  ChevronDown,
  ChevronRight,
  CircleHelp,
  Diff,
  FileText,
  GitBranch,
  GitCommitHorizontal,
  Minus,
  Plus,
  RefreshCw,
  X,
} from "lucide-react";
import { cn } from "../lib/cn";
import { modeExperiencePolicy } from "../lib/interactionModePolicy";
import { BackgroundTasksSection } from "./BackgroundTasksSection";
import { useChatHistoryStoreForSurface } from "../stores/chatHistoryContext";
import type { InteractionMode } from "../stores/chatHistoryStore";
import type {
  WorkspaceAttention,
  WorkspacePanelModel,
  WorkspacePanelRow,
  WorkspacePanelSection,
  WorkspaceRowAction,
  WorkspaceRowTone,
  WorkspaceSectionId,
} from "../lib/workspacePanelProjection";

export interface WorkspaceCardProps {
  model: WorkspacePanelModel;
  mode: InteractionMode;
  projectLabel: string | null;
  workspaceLabel?: string | null;
  compact?: boolean;
  currentTaskId?: string | null;
  menu?: ReactNode;
  sourceActions?: ReactNode;
  sourceActionsOpen?: boolean;
  onAddSource: () => void;
  onRowAction: (action: WorkspaceRowAction) => void;
  isSourceBusy?: (id: string) => boolean;
  sectionOpen: (section: WorkspacePanelSection) => boolean;
  onToggleSection: (id: WorkspaceSectionId, open: boolean) => void;
  onExpandSection: (id: WorkspaceSectionId, expanded: boolean) => void;
  historyOpen: boolean;
  onToggleHistory: (open: boolean) => void;
  onEscalate: () => void;
  branchPicker?: ReactNode;
}

const ROW_TONE: Record<WorkspaceRowTone, string> = {
  live: "text-[var(--mode-accent)]",
  attention: "text-[var(--accent-gold)]",
  error: "text-[var(--status-red)]",
  done: "text-[var(--status-green)]",
  muted: "text-[var(--text-muted)]",
};

const TASK_ICON = {
  done: Check,
  error: X,
  attention: CircleHelp,
  live: RefreshCw,
  muted: Minus,
} satisfies Record<WorkspaceRowTone, typeof Check>;

function attentionColor(attention: WorkspaceAttention) {
  return attention === "error" ? "bg-[var(--status-red)]" : "bg-[var(--accent-gold)]";
}

function hasSectionContent(section: WorkspacePanelSection, sourceActionsOpen: boolean, sourceActions: ReactNode) {
  return Boolean(
    section.rows.length
    || section.history?.length
    || (section.expandable && (section.expandable.hiddenCount > 0 || section.expandable.expanded))
    || (section.id === "sources" && sourceActionsOpen && sourceActions),
  );
}

export function WorkspaceCard({
  model,
  mode,
  projectLabel,
  workspaceLabel,
  compact = false,
  currentTaskId = null,
  menu,
  sourceActions,
  sourceActionsOpen = false,
  onAddSource,
  onRowAction,
  isSourceBusy,
  sectionOpen,
  onToggleSection,
  onExpandSection,
  historyOpen,
  onToggleHistory,
  onEscalate,
  branchPicker,
}: WorkspaceCardProps) {
  const chatStore = useChatHistoryStoreForSurface();
  const sessionId = useStore(chatStore, (state) => state.sessionId);
  const workspace = useStore(chatStore, (state) => state.workspaceRoot);
  const [backgroundTasksScrollable, setBackgroundTasksScrollable] = useState(false);
  const sections = model.sections;
  const policy = modeExperiencePolicy(mode);
  const scrolling = backgroundTasksScrollable || (Boolean(branchPicker) && sections.some((section) => section.id === "git" && sectionOpen(section))) || sections.some((section) => {
    const open = sectionOpen(section);
    return open && (
      section.expandable?.expanded
      || (historyOpen && Boolean(section.history?.length))
    );
  });

  const sectionHeader = (section: WorkspacePanelSection, open: boolean) => {
    const hasContent = hasSectionContent(section, sourceActionsOpen, sourceActions);
    const title = section.id === "git" ? "Git tools" : section.title;
    const heading = (
      <>
        {section.attention !== "normal" && (
          <span aria-hidden className={cn("h-1.5 w-1.5 shrink-0 rounded-full", attentionColor(section.attention))} />
        )}
        <span className="truncate">{title}</span>
        {section.summary && (
          <span className="ml-auto shrink-0 truncate text-body text-[var(--text-muted)]">{section.summary}</span>
        )}
      </>
    );
    return (
      <div className="flex h-10 min-w-0 items-center gap-2 px-2">
        {hasContent ? (
          <button
            type="button"
            data-workspace-section-toggle={section.id}
            aria-expanded={open}
            onClick={() => onToggleSection(section.id, !open)}
            className="flex h-10 min-w-0 flex-1 items-center gap-2 text-left text-body text-[var(--text-secondary)] transition-colors hover:text-[var(--text-primary)]"
          >
            {heading}
          </button>
        ) : (
          <div className="flex h-10 min-w-0 flex-1 items-center gap-2 text-left text-body text-[var(--text-secondary)]">
            {heading}
          </div>
        )}
      {section.id === "sources" && (
        <button
          type="button"
          data-workspace-source-add
          aria-label="Add a source"
          title="Add a source"
          aria-expanded={sourceActionsOpen}
          onClick={onAddSource}
          className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg text-[var(--text-muted)] transition hover:bg-[rgba(255,255,255,0.06)] hover:text-[var(--mode-accent)]"
        >
          <Plus size={16} />
        </button>
      )}
      </div>
    );
  };

  const renderRow = (row: WorkspacePanelRow) => {
    const action = row.action;
    const busy = action?.kind === "open_source" && Boolean(isSourceBusy?.(action.sourceId));
    const BranchIcon = action?.kind === "open_branch" ? GitBranch : null;
    const CommitIcon = action?.kind === "open_git" ? GitCommitHorizontal : null;
    const DiffIcon = action?.kind === "open_diff" ? Diff : null;
    const OutputIcon = action?.kind === "open_output" ? FileText : null;
    const children = (
      <>
        {BranchIcon && <BranchIcon size={16} className="shrink-0 text-[var(--text-muted)]" />}
        {CommitIcon && <CommitIcon size={16} className="shrink-0 text-[var(--text-muted)]" />}
        {DiffIcon && <DiffIcon size={16} className="shrink-0 text-[var(--text-muted)]" />}
        {OutputIcon && <OutputIcon size={16} className="shrink-0 text-[var(--text-muted)]" />}
        <span className={cn("min-w-0 flex-1 truncate text-body", !row.detail && row.tone && ROW_TONE[row.tone])}>{row.label}</span>
        {row.stats && (
          <span className="flex shrink-0 items-center gap-1.5 text-body tabular-nums">
            <span className="text-[var(--status-green)]">+{row.stats.added}</span>
            <span className="text-[var(--status-red)]">-{row.stats.removed}</span>
          </span>
        )}
        {row.detail && <span className={cn("shrink-0 truncate text-body", ROW_TONE[row.tone ?? "muted"])}>{row.detail}</span>}
        {BranchIcon && (
          <ChevronDown size={14} className="shrink-0 text-[var(--text-muted)]" />
        )}
      </>
    );
    const className = "flex h-10 w-full min-w-0 items-center gap-2 rounded-lg px-2 text-left text-body text-[var(--text-secondary)] transition hover:bg-[rgba(255,255,255,0.05)] hover:text-[var(--text-primary)] disabled:opacity-60";
    const rowProps = {
      "data-workspace-row": row.id,
      "data-workspace-row-attention": row.attention,
      title: row.label,
    };

    if (!action) return <div key={row.id} {...rowProps} className={className}>{children}</div>;
    return (
      <Fragment key={row.id}>
      <button
        type="button"
        {...rowProps}
        disabled={busy}
        onClick={() => onRowAction(action)}
        className={className}
      >
        {children}
      </button>
      {action.kind === "open_branch" && branchPicker && <div data-workspace-branch-picker className="pb-2">{branchPicker}</div>}
      </Fragment>
    );
  };

  const renderTask = (row: WorkspacePanelRow, section: WorkspacePanelSection) => {
    const tone = row.tone ?? "muted";
    const Icon = TASK_ICON[tone];
    const current = row.id === `task:${currentTaskId}`;
    const canExpand = section.id === "progress" && row.id === "progress:completed";
    const content = (
      <>
        <Icon size={15} className={cn("mt-0.5 shrink-0", ROW_TONE[tone], tone === "live" && "animate-spin [animation-duration:2.4s]")} />
        <span className={cn("min-w-0 flex-1 line-clamp-2 text-body leading-snug", tone === "done" && "text-[var(--text-muted)]")}>{row.label}</span>
        {row.detail && <span className={cn("shrink-0 text-body", ROW_TONE[tone])}>{row.detail}</span>}
      </>
    );
    const common = {
      "data-workspace-task": row.id,
      "data-workspace-task-current": current,
      title: row.label,
      className: "flex min-h-10 w-full min-w-0 items-start gap-2 rounded-lg px-2 py-2 text-left text-body text-[var(--text-secondary)]",
    };
    if (canExpand) {
      return (
        <button
          type="button"
          key={row.id}
          {...common}
          data-workspace-progress-row={row.id}
          onClick={() => onExpandSection(section.id, true)}
        >
          {content}
        </button>
      );
    }
    return <div key={row.id} {...common}>{content}</div>;
  };

  const sectionBody = (section: WorkspacePanelSection) => {
    const rows = section.id === "progress"
      ? section.rows.map((row) => renderTask(row, section))
      : section.rows.map(renderRow);
    const showHistory = historyOpen && Boolean(section.history?.length);
    const expandable = section.expandable;
    const canExpand = Boolean(expandable);

    return (
      <div className="space-y-0.5 px-2 pb-2">
        {section.id === "sources" && sourceActionsOpen && sourceActions && (
          <div data-workspace-source-actions className="pb-1">{sourceActions}</div>
        )}
        {rows}
        {section.history && section.history.length > 0 && (
          <>
            <button
              type="button"
              data-workspace-history-toggle
              aria-expanded={historyOpen}
              onClick={() => onToggleHistory(!historyOpen)}
              className="h-10 px-2 text-left text-body text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
            >
              {section.history.length} completed
            </button>
            {showHistory && section.history.map(renderRow)}
          </>
        )}
        {canExpand && (
          <button
            type="button"
            data-workspace-expand-section={section.id}
            aria-expanded={expandable!.expanded}
            onClick={() => onExpandSection(section.id, !expandable!.expanded)}
            className="h-10 px-2 text-left text-body text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
          >
            {expandable!.expanded ? "Show less" : section.id === "progress" ? "Show all" : "View all"}
          </button>
        )}
      </div>
    );
  };

  return (
    <aside
      data-main-workspace-pane
      data-workspace-card
      data-workspace-mode={mode}
      data-workspace-interface={policy.workspaceInterface}
      data-workspace-compact={compact}
      data-workspace-section-count={sections.length}
      style={{ right: "calc(var(--chat-reflow-right, 0px) + 12px)" }}
      className={cn(
        "absolute top-14 z-20 flex w-80 max-w-[calc(100%-24px)] flex-col rounded-2xl border border-[var(--glass-border-hi)] bg-[rgba(24,24,28,0.94)] text-[var(--text-primary)] shadow-[0_18px_44px_rgba(0,0,0,0.42)] backdrop-blur-[28px] transition-[right] duration-200 ease-in-out",
        compact && "w-[min(320px,calc(100%-24px))]",
        scrolling && "max-h-[calc(100%-4.5rem)]",
      )}
    >
      <header className="flex shrink-0 items-start justify-between gap-3 px-4 pb-2 pt-3">
        <div className="min-w-0 flex-1">
          <div className="truncate text-body font-semibold text-[var(--text-primary)]">{projectLabel ?? "Workspace"}</div>
          {workspaceLabel && <div className="mt-0.5 truncate text-body text-[var(--text-muted)]">{workspaceLabel}</div>}
        </div>
        {menu}
      </header>
      <div
        data-workspace-content
        className={cn("space-y-3 px-2 pb-2", scrolling && "min-h-0 flex-1 overflow-y-auto")}
      >
        {model.escalation && (
          <button
            type="button"
            data-workspace-escalation
            onClick={onEscalate}
            className="mb-1 flex h-10 w-full min-w-0 items-center gap-2 rounded-lg border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(var(--mode-accent-rgb),0.07)] px-2 text-left text-body text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
          >
            <span className="min-w-0 flex-1 truncate">{model.escalation.label}</span>
            <span className="shrink-0 text-[var(--mode-accent)]">{model.escalation.actionLabel}</span>
            <ChevronRight size={14} className="shrink-0 text-[var(--mode-accent)]" />
          </button>
        )}
        {sections.map((section) => {
          const open = sectionOpen(section);
          const hasContent = hasSectionContent(section, sourceActionsOpen, sourceActions);
          return (
            <section
              key={section.id}
              data-workspace-section={section.id}
              data-workspace-section-open={open}
            >
              {sectionHeader(section, open)}
              {open && hasContent && sectionBody(section)}
            </section>
          );
        })}
        <BackgroundTasksSection
          key={`${sessionId ?? "no-session"}:${workspace ?? ""}`}
          sessionId={sessionId}
          workspace={workspace}
          onScrollChange={setBackgroundTasksScrollable}
        />
      </div>
    </aside>
  );
}
