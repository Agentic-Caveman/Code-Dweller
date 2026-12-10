import { useEffect, useRef, useState } from "react";
import { Check, Code2, ExternalLink, FileText, FolderOpen, Globe, ListPlus, Loader2, MonitorPlay, RotateCcw, X } from "lucide-react";
import { modeExperiencePolicy, type ModeExperiencePolicy } from "../lib/interactionModePolicy";
import { requestBrowserLocalOpen } from "../lib/browserLocalOpen";
import { openPanelDocked } from "../panels/panelController";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { planProjectionForSession, usePlanArtifactStore } from "../stores/planArtifactStore";
import { useChatHistoryStoreForSurface, useOptionalChatHistoryStore } from "../stores/chatHistoryContext";
import { codeModeReadOutputArtifact } from "../ipc/codeMode";
import { describeError } from "../lib/describeError";
import type { AgentRunSource } from "../ipc/agentRuns";
import { artifactOpenExternal, artifactPreviewOpen } from "../ipc/artifactPreview";
import { resolveArtifactCitation } from "../lib/artifactCitation";
import { CITATION_BASE_ORIGIN, parseSourceReference } from "../lib/sourceReference";
import { openAgentRunSource } from "../lib/openAgentRunSource";
import { openCodeSurface } from "../lib/openWorkspaceSurface";
import {
  isDisplayableDeliverable,
  isHtmlDeliverable,
  type DeliverableArtifact,
} from "../lib/deliverableArtifacts";
import { MarkdownView } from "./ui/MarkdownView";
import { PlanResumeSelector, resumablePlanCandidates, type PlanResumeCandidate } from "./PlanResumeSelector";

// PLAN-GATE-001: Artifacts tab. The plan, the work summary, and each produced
// deliverable each render as an inner tab so the panel isn't one long scroll —
// tabs are closeable (and reopenable via the "+" control) so the user keeps
// only what they want in view. While the run is parked at plan acceptance the
// Accept / Reject-with-note / Cancel bar is pinned at the bottom independent of
// the tabs, so closing a tab can never hide the gate. This bar resolves the
// plan gate, not the permission broker.

const STATUS_BADGES: Record<string, { label: string; className: string }> = {
  awaiting_acceptance: {
    label: "AWAITING YOUR REVIEW",
    className: "border-[rgba(var(--mode-accent-rgb),0.5)] bg-[rgba(var(--mode-accent-rgb),0.14)] text-[var(--accent-orange,#e8863c)]",
  },
  accepted: {
    label: "ACCEPTED",
    className: "border-[rgba(94,186,125,0.4)] bg-[rgba(94,186,125,0.12)] text-[var(--accent-green,#5eba7d)]",
  },
  auto_accepted: {
    label: "AUTO-ACCEPTED",
    className: "border-[rgba(94,186,125,0.4)] bg-[rgba(94,186,125,0.12)] text-[var(--accent-green,#5eba7d)]",
  },
  verifying_resume: {
    label: "VERIFYING WORKSPACE",
    className: "border-[rgba(79,157,217,0.5)] bg-[rgba(79,157,217,0.14)] text-[var(--accent-blue,#4f9dd9)]",
  },
  implementing: {
    label: "IMPLEMENTING",
    className: "border-[rgba(232,134,60,0.5)] bg-[rgba(232,134,60,0.14)] text-[var(--accent-orange,#e8863c)]",
  },
  interrupted: {
    label: "INTERRUPTED",
    className: "border-[rgba(217,83,79,0.4)] bg-[rgba(217,83,79,0.12)] text-[var(--accent-red,#d9534f)]",
  },
  complete: {
    label: "COMPLETE",
    className: "border-[rgba(94,186,125,0.4)] bg-[rgba(94,186,125,0.12)] text-[var(--accent-green,#5eba7d)]",
  },
  cancelled: {
    label: "CANCELLED",
    className: "border-[var(--glass-border)] bg-[rgba(255,255,255,0.04)] text-[var(--text-secondary)]",
  },
  rejected: {
    label: "REJECTED — REVISING",
    className: "border-[rgba(217,83,79,0.4)] bg-[rgba(217,83,79,0.12)] text-[var(--accent-red,#d9534f)]",
  },
};

const MARKDOWN_EXTS = new Set(["md", "markdown"]);

/** All Artifacts Markdown surfaces and the file header use the same source
 * navigator as chat. A previewable document supplies its own base path;
 * summaries and plans use the session's workspace-relative citation rules. */
function openArtifactSourceLink(
  href: string,
  sessionId: string | null,
  workspaceRoot: string | null,
  documentPath: string | null,
  onFailure: (message: string) => void,
  options: { preferRawFile?: boolean } = {},
): boolean {
  const reference = documentPath
    ? resolveArtifactCitation(href, documentPath)
    : parseSourceReference(href, true);
  if (!reference || !sessionId) {
    if (href.startsWith(CITATION_BASE_ORIGIN)) {
      onFailure("This local citation cannot be resolved from the artifact.");
      return true;
    }
    return false;
  }
  const source: AgentRunSource = {
    sourceId: `artifact-citation:${href}`,
    toolCallId: `artifact-citation:${href}`,
    toolName: "artifact_citation",
    sourceKind: reference.url ? "web" : "repository",
    label: href,
    sourcePath: reference.path ?? null,
    sourceUrl: reference.url ?? null,
    viewKind: "citation",
    lineStart: reference.lineStart ?? null,
    lineEnd: reference.lineEnd ?? null,
  };
  onFailure("");
  void openAgentRunSource(source, sessionId, workspaceRoot, openCodeSurface, options)
    .catch((failure) => {
      console.error("[artifacts] failed to open citation:", failure);
      onFailure(`Could not open citation: ${String(failure)}`);
    });
  return true;
}

/** One produced file: header with reveal / open-in-editor, plus an inline
 *  preview of its content (best-effort — reveal always works even if the
 *  backend read is denied). */
export function DeliverableCard({
  artifact,
  presentation = "full",
  sessionId,
}: {
  artifact: DeliverableArtifact;
  sessionId?: string | null;
  /**
   * simple (Caveman): the result and how to look at it. workflow (Agentic):
   * plus its type. full (Code): plus the system-browser escape hatch. The
   * same file, the same preview; only the chrome differs.
   */
  presentation?: ModeExperiencePolicy["artifactPresentation"];
}) {
  // The card also renders outside a session surface; the Browser action then
  // simply has no session to open in.
  const ownerStore = useOptionalChatHistoryStore();
  const ownerSessionId = sessionId === undefined ? (ownerStore?.getState().sessionId ?? null) : sessionId;
  const displayable = isDisplayableDeliverable(artifact);
  const [content, setContent] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [linkError, setLinkError] = useState<string | null>(null);
  const [loading, setLoading] = useState(displayable);

  useEffect(() => {
    if (!displayable) return;
    let cancelled = false;
    setLoading(true);
    setError(null);
    if (!ownerSessionId) {
      setContent(null);
      setError("Preview unavailable: no owning session is selected.");
      setLoading(false);
      return;
    }
    codeModeReadOutputArtifact(artifact.path, ownerSessionId)
      .then((file) => {
        if (cancelled) return;
        setContent(file.tooLarge ? null : file.content);
        if (file.tooLarge) setError(file.message ?? "File too large to preview.");
      })
      .catch((caught) => {
        if (!cancelled) {
          setContent(null);
          setError(`Preview unavailable: ${describeError(caught)}. Use “Reveal” to open the file.`);
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [artifact.path, displayable, ownerSessionId]);

  const reveal = () => void revealItemInDir(artifact.path).catch(() => undefined);
  const openInEditor = () => {
    // The header's Open action must navigate through the same workspace
    // hydration/selection barrier as citations in chat and Artifacts.
    openArtifactSourceLink(artifact.path, ownerSessionId,
      ownerStore?.getState().workspaceRoot ?? null, null, setLinkError,
      { preferRawFile: true });
  };
  const htmlPreviewable = isHtmlDeliverable(artifact);
  // Rendered preview lives in a dedicated window served by the sandboxed
  // artifactpreview:// protocol — the main webview's CSP (frame-src 'none',
  // script-src 'self') rightly refuses to run artifact scripts in-process.
  const openPreviewWindow = () => void artifactPreviewOpen(artifact.path).catch(() => undefined);
  const openInSystemBrowser = () => void artifactOpenExternal(artifact.path).catch(() => undefined);
  // The internal Browser is the preferred viewer: authorized loopback, no
  // server started for a static page.
  const openInBrowser = () => {
    if (!ownerSessionId) return;
    requestBrowserLocalOpen(artifact.path, ownerSessionId);
    void openPanelDocked("browser", ownerSessionId).catch(() => undefined);
  };
  const onSourceLink = (href: string): boolean => {
    return openArtifactSourceLink(href, ownerSessionId,
      ownerStore?.getState().workspaceRoot ?? null, artifact.path, setLinkError);
  };
  const full = presentation === "full";

  return (
    <div
      className="rounded-lg border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4"
      data-testid="deliverable-card"
      data-deliverable-path={artifact.path}
    >
      <div className="mb-3 flex items-center gap-2">
        <FileText size={15} className="shrink-0 text-[var(--mode-accent)]" />
        <span className="min-w-0 truncate text-xs font-semibold text-[var(--text-primary)]" title={artifact.path}>
          {artifact.filename}
        </span>
        {presentation !== "simple" && (
          <span className="rounded border border-[var(--glass-border)] px-1.5 py-0.5 text-label uppercase tracking-wider text-[var(--text-secondary)]">
            {artifact.ext || "file"}
          </span>
        )}
        <div className="ml-auto flex shrink-0 gap-1.5">
          {htmlPreviewable ? (
            <>
              <button
                type="button"
                onClick={openInBrowser}
                disabled={!ownerSessionId}
                title="Open in the Browser"
                data-testid="deliverable-open-internal-browser"
                className="flex items-center gap-1 rounded-md border border-[var(--glass-border)] px-2 py-1 text-meta text-[var(--text-secondary)] hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)] disabled:opacity-50"
              >
                <Globe size={12} /> Open in Browser
              </button>
              <button
                type="button"
                onClick={openPreviewWindow}
                title="Render in the sandboxed preview window"
                data-testid="deliverable-preview-window"
                className="flex items-center gap-1 rounded-md border border-[var(--glass-border)] px-2 py-1 text-meta text-[var(--text-secondary)] hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
              >
                <MonitorPlay size={12} /> Preview
              </button>
              {full && (
                <button
                  type="button"
                  onClick={openInSystemBrowser}
                  title="Open in your default browser"
                  data-testid="deliverable-open-browser"
                  className="flex items-center gap-1 rounded-md border border-[var(--glass-border)] px-2 py-1 text-meta text-[var(--text-secondary)] hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
                >
                  <ExternalLink size={12} /> System browser
                </button>
              )}
            </>
          ) : null}
          {/* Not promoted is not forbidden: the Code viewer stays one click
              away in every presentation. */}
          {displayable ? (
            <button
              type="button"
              onClick={openInEditor}
              title="Open in the Code viewer"
              data-testid="deliverable-open"
              className="flex items-center gap-1 rounded-md border border-[var(--glass-border)] px-2 py-1 text-meta text-[var(--text-secondary)] hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
            >
              <Code2 size={12} /> Open
            </button>
          ) : null}
          <button
            type="button"
            onClick={reveal}
            title="Reveal in file explorer"
            data-testid="deliverable-reveal"
            className="flex items-center gap-1 rounded-md border border-[var(--glass-border)] px-2 py-1 text-meta text-[var(--text-secondary)] hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
          >
            <FolderOpen size={12} /> Reveal
          </button>
        </div>
      </div>
      {linkError ? <div role="alert" className="mb-2 text-xs text-[var(--accent-red,#d9534f)]">{linkError}</div> : null}
      {displayable ? (
        loading ? (
          <div className="flex items-center gap-2 py-3 text-xs text-[var(--text-secondary)]">
            <Loader2 size={13} className="animate-spin" /> Loading preview…
          </div>
        ) : error ? (
          <div className="py-2 text-xs text-[var(--text-secondary)] opacity-80">{error}</div>
        ) : content !== null ? (
          MARKDOWN_EXTS.has(artifact.ext) ? (
            <MarkdownView markdown={content} onSourceLink={onSourceLink} />
          ) : (
            <pre className="max-h-[420px] overflow-auto rounded-md bg-[rgba(12,12,14,0.5)] p-3 text-ui leading-[1.5] text-[var(--text-primary)]">
              {content}
            </pre>
          )
        ) : null
      ) : (
        <div className="py-1 text-xs text-[var(--text-secondary)] opacity-80">
          Not previewable here — use “Reveal” to open it.
        </div>
      )}
    </div>
  );
}

type ArtifactKind = "plan" | "summary" | "deliverable";

interface ArtifactTabItem {
  key: string;
  kind: ArtifactKind;
  label: string;
  deliverable?: DeliverableArtifact;
}

export function ArtifactsTab() {
  // This panel renders inside one session's surface, so it projects that
  // session's plan rather than whichever session moved the cursor last.
  const activeSessionId = useChatHistoryStoreForSurface()((state) => state.sessionId);
  const workspaceRoot = useChatHistoryStoreForSurface()((state) => state.workspaceRoot);
  const projection = usePlanArtifactStore((state) => planProjectionForSession(state, activeSessionId));
  const current = projection.current;
  const summary = projection.summary;
  const deliverables = projection.deliverables;
  // Tabs belong to this session: closing one in A used to close it in B.
  const closedKeys = projection.closedArtifactKeys;
  const activeKey = projection.activeArtifactKey;
  const setActiveArtifact = usePlanArtifactStore((state) => state.setActiveArtifact);
  const closeArtifact = usePlanArtifactStore((state) => state.closeArtifact);
  const reopenArtifact = usePlanArtifactStore((state) => state.reopenArtifact);
  const accept = usePlanArtifactStore((state) => state.accept);
  const reject = usePlanArtifactStore((state) => state.reject);
  const cancel = usePlanArtifactStore((state) => state.cancel);
  const projections = usePlanArtifactStore((state) => state.projections);
  const selectPlan = usePlanArtifactStore((state) => state.selectPlan);
  const resumePlan = useChatHistoryStoreForSurface()((state) => state.resumePlan);
  const resumeError = useChatHistoryStoreForSurface()((state) => state.lastError);
  // Produced files present by mode; the /plan gate below does not — plan
  // acceptance, revision and resume are the same explicit workflow everywhere.
  const artifactPresentation = modeExperiencePolicy(
    useChatHistoryStoreForSurface()((state) => state.interactionMode),
  ).artifactPresentation;

  const [noteOpen, setNoteOpen] = useState(false);
  const [note, setNote] = useState("");
  const [resuming, setResuming] = useState(false);
  const [reopenOpen, setReopenOpen] = useState(false);
  const [navigationError, setNavigationError] = useState("");
  const reopenRef = useRef<HTMLDivElement | null>(null);

  // Close the reopen dropdown on an outside click.
  useEffect(() => {
    if (!reopenOpen) return;
    const onPointer = (event: globalThis.PointerEvent) => {
      if (!reopenRef.current?.contains(event.target as Node)) setReopenOpen(false);
    };
    document.addEventListener("pointerdown", onPointer);
    return () => document.removeEventListener("pointerdown", onPointer);
  }, [reopenOpen]);

  const allTabs: ArtifactTabItem[] = [];
  if (current) allTabs.push({ key: "plan", kind: "plan", label: "Plan" });
  if (summary) allTabs.push({ key: "summary", kind: "summary", label: "Summary" });
  for (const artifact of deliverables) {
    allTabs.push({ key: `file:${artifact.path}`, kind: "deliverable", label: artifact.filename, deliverable: artifact });
  }

  // An interrupted plan looks awaiting on disk but has no parked gate to
  // resolve — its Accept/Reject bar would resolve nothing. It gets Resume.
  // All resume entry points use the same session-bound candidates and the
  // chat-store's duplicate-click/backend-checkpoint lock.
  const resumeCandidates = resumablePlanCandidates(projections, activeSessionId);
  const selectedResumeCandidate: PlanResumeCandidate | null =
    resumeCandidates.find(
      (candidate) => candidate.plan.planId === current?.planId && candidate.plan.revision === current?.revision,
    ) ?? (resumeCandidates.length === 1 ? resumeCandidates[0] : null);
  const interrupted = current?.status === "interrupted";
  const awaiting = current?.status === "awaiting_acceptance";

  if (allTabs.length === 0) {
    return (
      // `w-full min-w-0`: the workspace mounts this as a flex item, so without
      // it the tab is only as wide as its text and "centered" centres inside
      // that narrow box rather than in the panel.
      <div className="flex h-full w-full min-w-0 flex-col items-center justify-center gap-2 p-6 text-[var(--text-secondary)]">
        <FileText size={28} strokeWidth={1.5} />
        <div className="text-sm">No artifacts yet</div>
        <div className="max-w-[360px] text-center text-xs opacity-75">
          When the model writes an implementation plan (via /plan or a plan-worthy request in
          Caveman mode) or produces a file, it appears here for review.
        </div>
      </div>
    );
  }

  const closedSet = new Set(closedKeys);
  const openTabs = allTabs.filter((tab) => !closedSet.has(tab.key));
  const closedTabs = allTabs.filter((tab) => closedSet.has(tab.key));
  const activeTab = openTabs.find((tab) => tab.key === activeKey) ?? openTabs[0] ?? null;
  const badge = current ? STATUS_BADGES[current.status] : null;

  return (
    <div className="flex h-full w-full min-w-0 flex-col overflow-hidden" data-testid="artifacts-tab">
      <div className="flex shrink-0 items-center gap-1 overflow-x-auto border-b border-[var(--glass-border)] px-2 py-1.5">
        {openTabs.map((tab) => {
          const isActive = activeTab?.key === tab.key;
          // The plan tab stays open while the run awaits acceptance so the gate
          // (pinned below) always has its context visible.
          const closeable = !(tab.kind === "plan" && awaiting);
          return (
            <div
              key={tab.key}
              data-testid={`artifact-tab-${tab.key}`}
              data-active={isActive}
              className={`group flex shrink-0 items-center gap-1 rounded-md border px-2 py-1 text-ui ${
                isActive
                  ? "border-[rgba(var(--mode-accent-rgb),0.5)] bg-[rgba(var(--mode-accent-rgb),0.12)] text-[var(--text-primary)]"
                  : "border-transparent text-[var(--text-secondary)] hover:border-[var(--glass-border)] hover:text-[var(--text-primary)]"
              }`}
            >
              <button
                type="button"
                onClick={() => setActiveArtifact(activeSessionId, tab.key)}
                className="flex items-center gap-1.5"
              >
                <FileText size={12} className={isActive ? "text-[var(--mode-accent)]" : ""} />
                <span className="max-w-[140px] truncate" title={tab.label}>
                  {tab.label}
                </span>
              </button>
              {closeable ? (
                <button
                  type="button"
                  onClick={() => closeArtifact(activeSessionId, tab.key)}
                  aria-label={`Close ${tab.label} tab`}
                  data-testid="artifact-tab-close"
                  className="rounded p-0.5 text-[var(--text-muted)] opacity-0 transition group-hover:opacity-100 hover:bg-[rgba(231,229,224,0.1)] hover:text-[var(--text-primary)]"
                >
                  <X size={11} />
                </button>
              ) : null}
            </div>
          );
        })}
        {closedTabs.length > 0 ? (
          <div className="relative ml-auto shrink-0" ref={reopenRef}>
            <button
              type="button"
              onClick={() => setReopenOpen((open) => !open)}
              title="Reopen a closed artifact"
              data-testid="artifact-reopen"
              className="flex items-center gap-1 rounded-md border border-[var(--glass-border)] px-1.5 py-1 text-meta text-[var(--text-secondary)] hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
            >
              <ListPlus size={12} /> {closedTabs.length}
            </button>
            {reopenOpen ? (
              <div className="absolute right-0 top-full z-10 mt-1 w-[220px] rounded-md border border-[var(--glass-border)] bg-[rgba(20,20,23,0.96)] p-1 shadow-2xl backdrop-blur">
                <div className="px-2 py-1 text-label font-semibold uppercase tracking-wider text-[var(--text-muted)]">
                  Closed artifacts
                </div>
                {closedTabs.map((tab) => (
                  <button
                    key={tab.key}
                    type="button"
                    onClick={() => {
                      reopenArtifact(activeSessionId, tab.key);
                      setReopenOpen(false);
                    }}
                    className="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left text-ui text-[var(--text-secondary)] hover:bg-[rgba(231,229,224,0.06)] hover:text-[var(--text-primary)]"
                  >
                    <FileText size={12} className="shrink-0" />
                    <span className="truncate" title={tab.label}>
                      {tab.label}
                    </span>
                  </button>
                ))}
              </div>
            ) : null}
          </div>
        ) : null}
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto p-4">
        {!activeTab ? (
          <div className="flex h-full flex-col items-center justify-center gap-1.5 text-center text-[var(--text-secondary)]">
            <ListPlus size={22} strokeWidth={1.5} />
            <div className="text-xs">All artifacts are closed.</div>
            <div className="text-ui opacity-75">Reopen any of them from the list button above.</div>
          </div>
        ) : null}
        {activeTab?.kind === "plan" && current ? (
          <div className="rounded-lg border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4">
            <div className="mb-3 flex items-center gap-2">
              <FileText size={15} className="text-[var(--text-secondary)]" />
              <span className="text-xs font-semibold uppercase tracking-wider text-[var(--text-secondary)]">
                Implementation Plan
              </span>
              {current.revision > 1 ? (
                <span className="rounded border border-[var(--glass-border)] px-1.5 py-0.5 text-meta text-[var(--text-secondary)]">
                  REV {current.revision}
                </span>
              ) : null}
              {interrupted ? (
                <span className="ml-auto rounded border border-[rgba(217,83,79,0.4)] bg-[rgba(217,83,79,0.12)] px-2 py-0.5 text-meta font-semibold text-[var(--accent-red,#d9534f)]">
                  INTERRUPTED
                </span>
              ) : badge ? (
                <span className={`ml-auto rounded border px-2 py-0.5 text-meta font-semibold ${badge.className}`}>
                  {badge.label}
                </span>
              ) : null}
            </div>
            <MarkdownView markdown={current.markdown} onSourceLink={(href) =>
              openArtifactSourceLink(href, activeSessionId, workspaceRoot, null, setNavigationError)} />
          </div>
        ) : null}
        {activeTab?.kind === "summary" && summary ? (
          <div className="rounded-lg border border-[rgba(94,186,125,0.35)] bg-[rgba(94,186,125,0.07)] p-4">
            <div className="mb-3 flex items-center gap-2">
              <Check size={15} className="text-[var(--accent-green,#5eba7d)]" />
              <span className="text-xs font-semibold uppercase tracking-wider text-[var(--accent-green,#5eba7d)]">
                Work Summary
              </span>
            </div>
            <MarkdownView markdown={summary} onSourceLink={(href) =>
              openArtifactSourceLink(href, activeSessionId, workspaceRoot, null, setNavigationError)} />
          </div>
        ) : null}
        {activeTab?.kind === "deliverable" && activeTab.deliverable ? (
          <div data-testid="deliverables-section">
            <DeliverableCard artifact={activeTab.deliverable} presentation={artifactPresentation} sessionId={activeSessionId} />
          </div>
        ) : null}
        {navigationError ? <p role="alert" className="text-xs text-[var(--accent-red,#d9534f)]">{navigationError}</p> : null}
      </div>

      <PlanResumeSelector
        candidates={resumeCandidates}
        selected={selectedResumeCandidate}
        onSelect={(candidate) => selectPlan(activeSessionId, candidate.plan.planId, candidate.plan.revision)}
        onResume={() => {
          if (!selectedResumeCandidate) return;
          selectPlan(activeSessionId, selectedResumeCandidate.plan.planId, selectedResumeCandidate.plan.revision);
          setResuming(true);
          void resumePlan(selectedResumeCandidate.plan.planId).finally(() => setResuming(false));
        }}
        resuming={resuming}
        resumeError={resumeError}
      />

      {awaiting ? (
        <div
          className="border-t border-[var(--glass-border)] bg-[rgba(16,16,18,0.85)] p-3 backdrop-blur"
          data-testid="plan-acceptance-bar"
        >
          {noteOpen ? (
            <div className="mb-2 flex gap-2">
              <input
                autoFocus
                value={note}
                onChange={(event) => setNote(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter" && note.trim()) {
                    void reject(activeSessionId, note.trim());
                    setNoteOpen(false);
                    setNote("");
                  }
                  if (event.key === "Escape") setNoteOpen(false);
                }}
                placeholder="What should change in this plan?"
                className="flex-1 rounded-md border border-[var(--glass-border)] bg-[rgba(12,12,14,0.6)] px-2 py-1.5 text-xs text-[var(--text-primary)] outline-none focus:border-[rgba(var(--mode-accent-rgb),0.5)]"
                data-testid="plan-reject-note"
              />
              <button
                type="button"
                disabled={!note.trim()}
                onClick={() => {
                  void reject(activeSessionId, note.trim());
                  setNoteOpen(false);
                  setNote("");
                }}
                className="rounded-md border border-[rgba(217,83,79,0.4)] bg-[rgba(217,83,79,0.12)] px-3 py-1.5 text-xs font-semibold text-[var(--accent-red,#d9534f)] disabled:opacity-40"
              >
                Send revision note
              </button>
            </div>
          ) : null}
          <div className="flex items-center gap-2">
            <span className="text-xs text-[var(--text-secondary)]">
              The run is paused until you decide on this plan.
            </span>
            <div className="ml-auto flex gap-2">
              <button
                type="button"
                onClick={() => void cancel(activeSessionId)}
                className="flex items-center gap-1.5 rounded-md border border-[var(--glass-border)] px-3 py-1.5 text-xs text-[var(--text-secondary)] hover:bg-[rgba(231,229,224,0.06)]"
                data-testid="plan-cancel"
              >
                <X size={13} /> Cancel run
              </button>
              <button
                type="button"
                onClick={() => setNoteOpen((open) => !open)}
                className="flex items-center gap-1.5 rounded-md border border-[rgba(217,83,79,0.4)] bg-[rgba(217,83,79,0.1)] px-3 py-1.5 text-xs font-semibold text-[var(--accent-red,#d9534f)] hover:bg-[rgba(217,83,79,0.18)]"
                data-testid="plan-reject"
              >
                <RotateCcw size={13} /> Request changes
              </button>
              <button
                type="button"
                onClick={() => void accept(activeSessionId)}
                className="flex items-center gap-1.5 rounded-md border border-[rgba(94,186,125,0.45)] bg-[rgba(94,186,125,0.14)] px-3 py-1.5 text-xs font-semibold text-[var(--accent-green,#5eba7d)] hover:bg-[rgba(94,186,125,0.22)]"
                data-testid="plan-accept"
              >
                <Check size={13} /> Accept plan
              </button>
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
}
