import { useEffect, useRef, useState } from "react";
import { GitBranch, GitCommitHorizontal, GitPullRequest, LoaderCircle, Sparkles, Upload, X } from "lucide-react";
import {
  codeModeWorkspaceGitActionState,
  codeModeWorkspaceGitCommit,
  codeModeWorkspaceGitCreateAndCheckoutBranch,
  codeModeWorkspaceGitCreatePr,
  codeModeWorkspaceGitPush,
  type WorkspaceGitActionState,
} from "../ipc/codeMode";
import { describeError } from "../lib/describeError";
import { inferGitCommitMessage } from "../ipc/sessions";
import { permissionRequestsForSession, usePermissionStore } from "../stores/permissionStore";
import { PermissionPromptCard } from "./PermissionPrompt";
import type { InteractionMode } from "../stores/chatHistoryStore";

type WorkspaceGitAction = "commit" | "commit-push" | "commit-push-pr";

export function suggestedPrBranch(message: string): string {
  const stem = message
    .split(/\r?\n/, 1)[0]
    .normalize("NFKD")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48)
    .replace(/-+$/g, "");
  return `codedweller/${stem || "change"}`;
}

/** Pin an asynchronous Git entry to the chat and mode of the user's gesture. */
export function useWorkspaceGitEntry({ sessionId, mode, ensureSession }: {
  sessionId: string | null;
  mode: InteractionMode;
  ensureSession: () => Promise<string>;
}) {
  const scope = useRef({ sessionId, mode, generation: 0 });
  if (scope.current.mode !== mode || (scope.current.sessionId !== sessionId && scope.current.sessionId !== null)) {
    scope.current.generation += 1;
  }
  scope.current.sessionId = sessionId; scope.current.mode = mode;
  const [entry, setEntry] = useState<{ owner: string | null; error: string | null } | null>(null);
  useEffect(() => {
    setEntry((previous) => mode === "code" && previous?.owner === sessionId ? previous : null);
  }, [sessionId, mode]);
  const close = () => { scope.current.generation += 1; setEntry(null); };
  const open = async () => {
    if (mode !== "code") return;
    const generation = ++scope.current.generation;
    setEntry(null);
    try {
      const owner = await ensureSession();
      if (generation !== scope.current.generation || scope.current.mode !== "code"
        || (scope.current.sessionId !== null && scope.current.sessionId !== owner)) return;
      setEntry({ owner, error: null });
    } catch (error) {
      if (generation === scope.current.generation) setEntry({ owner: sessionId, error: describeError(error) });
    }
  };
  const visible = mode === "code" && entry?.owner === sessionId;
  return { open, close, owner: visible && !entry.error ? entry.owner : null, error: visible ? entry.error : null };
}

/** Reading this dialog never stages, commits, pushes, or sends a chat prompt. */
export function WorkspaceGitModal({ sessionId, onClose, onChanged }: {
  sessionId: string;
  onClose: () => void;
  onChanged: () => void | Promise<void>;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const running = useRef(false);
  const [snapshot, setSnapshot] = useState<WorkspaceGitActionState | null>(null);
  const [message, setMessage] = useState("");
  const [includeUnstaged, setIncludeUnstaged] = useState(false);
  const [action, setAction] = useState<WorkspaceGitAction>("commit");
  const [selectedRemote, setSelectedRemote] = useState("");
  const [prBaseBranch, setPrBaseBranch] = useState("");
  const [prBranch, setPrBranch] = useState("");
  const [prUrl, setPrUrl] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [generating, setGenerating] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const permission = usePermissionStore((state) => permissionRequestsForSession(state, sessionId)
    .find((request) => request.requestId.startsWith("workspace-git:")) ?? null);
  const respondToPermission = usePermissionStore((state) => state.respond);

  useEffect(() => {
    dialog.current?.showModal();
    return () => dialog.current?.close();
  }, []);

  useEffect(() => {
    let cancelled = false;
    setSnapshot(null);
    void codeModeWorkspaceGitActionState(sessionId).then((state) => {
      if (!cancelled) {
        setSnapshot(state);
        const hasStaged = state.files.some((file) => file.staged);
        const hasUnstaged = state.files.some((file) => file.unstaged);
        // If the session owns only worktree changes, selecting "staged only"
        // creates an empty commit scope and disables message generation for
        // work the session clearly owns. Default to the only useful scope.
        setIncludeUnstaged(!hasStaged && hasUnstaged);
        const initialRemote = state.pushRemote ?? (state.pushTargets.length === 1 ? state.pushTargets[0].remote : "");
        setSelectedRemote(initialRemote);
        const target = state.pushTargets.find((candidate) => candidate.remote === initialRemote);
        setPrBaseBranch(target?.defaultBranch ?? state.prBaseBranch ?? "");
      }
    }).catch((cause) => { if (!cancelled) setError(describeError(cause)); });
    return () => { cancelled = true; };
  }, [sessionId]);

  const files = snapshot?.files.filter((file) => file.staged || (includeUnstaged && file.unstaged)) ?? [];
  const messageFiles = snapshot?.files ?? [];
  const selectedTarget = snapshot?.pushTargets.find((target) => target.remote === selectedRemote) ?? null;
  const commitEnabled = !busy && !generating && Boolean(snapshot?.canCommit && files.length && message.trim());
  const commitPushEnabled = commitEnabled && Boolean(selectedTarget?.canPushAfterCommit);
  const prNeedsFeatureBranch = Boolean(
    snapshot && prBaseBranch && snapshot.status.currentBranch === prBaseBranch,
  );
  const effectivePrBranch = prBranch.trim() || suggestedPrBranch(message);
  const commitPushPrEnabled = commitPushEnabled
    && Boolean(selectedTarget?.githubRepository)
    && Boolean(snapshot?.githubCliAvailable)
    && Boolean(prBaseBranch.trim())
    && (!prNeedsFeatureBranch || Boolean(effectivePrBranch));
  const actionEnabled = action === "commit"
    ? commitEnabled
    : action === "commit-push"
      ? commitPushEnabled
      : commitPushPrEnabled;

  const generateMessage = async () => {
    if (!snapshot || generating || messageFiles.length === 0) return;
    setGenerating(true);
    setError(null);
    try {
      const changeSummary = [
        `Branch: ${snapshot.status.currentBranch || "detached HEAD"}`,
        "Scope: all currently reviewed session-owned changes (message generation does not stage or commit files)",
        ...messageFiles.map((file) => {
          const state = [file.staged && "staged", file.unstaged && "unstaged"].filter(Boolean).join("+");
          return `${file.path} (+${file.addedLines} -${file.removedLines}; ${state || "tracked"})`;
        }),
      ].join("\n");
      const generated = await inferGitCommitMessage(sessionId, changeSummary);
      setMessage(generated.message);
    } catch (cause) {
      setError(`Commit message generation failed: ${describeError(cause)}`);
    } finally {
      setGenerating(false);
    }
  };

  const run = async (requestedAction: WorkspaceGitAction) => {
    if (running.current || !snapshot || requestedAction !== action || !actionEnabled) return;
    running.current = true;
    setBusy(true); setError(null); setPrUrl(null);
    let branched = false;
    let committed = false;
    let pushing = false;
    let creatingPr = false;
    try {
      let revision = snapshot.revision;
      if (requestedAction === "commit-push-pr" && prNeedsFeatureBranch) {
        await codeModeWorkspaceGitCreateAndCheckoutBranch(effectivePrBranch, sessionId);
        branched = true;
        const afterBranch = await codeModeWorkspaceGitActionState(sessionId);
        setSnapshot(afterBranch);
        revision = afterBranch.revision;
      }

      await codeModeWorkspaceGitCommit(sessionId, message.trim(), includeUnstaged, revision);
      committed = true;
      let next = await codeModeWorkspaceGitActionState(sessionId);
      setSnapshot(next);
      revision = next.revision;
      await onChanged();

      if (requestedAction !== "commit") {
        pushing = true;
        await codeModeWorkspaceGitPush(sessionId, revision, selectedRemote);
        next = await codeModeWorkspaceGitActionState(sessionId);
        setSnapshot(next);
        revision = next.revision;
        await onChanged();
      }

      if (requestedAction === "commit-push-pr") {
        creatingPr = true;
        const title = message.trim().split(/\r?\n/, 1)[0];
        const created = await codeModeWorkspaceGitCreatePr(
          sessionId,
          selectedRemote,
          prBaseBranch.trim(),
          title,
          revision,
        );
        setPrUrl(created.url);
        setMessage("");
        await onChanged();
      } else {
        setMessage("");
        onClose();
      }
    } catch (cause) {
      const prefix = creatingPr
        ? "Committed and pushed, but PR creation failed: "
        : pushing && committed
          ? "Committed, but push failed: "
          : committed
            ? "Committed, but refresh failed: "
            : branched
              ? "Feature branch created, but commit failed: "
              : "";
      const actionError = `${prefix}${describeError(cause)}`;
      setError(actionError);
      // A stale review or denied push never silently changes the requested scope.
      try { setSnapshot(await codeModeWorkspaceGitActionState(sessionId)); }
      catch (refreshError) {
        setSnapshot(null);
        setError(`${actionError}. Git state could not be refreshed: ${describeError(refreshError)}`);
      }
      try { await onChanged(); }
      catch (refreshError) { setError(`${actionError}. Workspace state could not be refreshed: ${describeError(refreshError)}`); }
    } finally {
      running.current = false; setBusy(false);
    }
  };

  const button = "flex min-h-10 w-full items-center gap-3 rounded-lg px-3 text-left text-body hover:bg-white/5 disabled:opacity-40 disabled:hover:bg-transparent";
  return (
    <dialog
      ref={dialog}
      aria-label="Commit / Push / PR"
      data-workspace-git-modal
      onCancel={(event) => { event.preventDefault(); if (!busy) onClose(); }}
      className="fixed inset-0 m-auto max-h-[calc(100dvh-3rem)] w-[min(460px,calc(100vw-24px))] overflow-y-auto rounded-2xl border border-[var(--glass-border-hi)] bg-[rgb(24,24,28)] p-0 text-[var(--text-primary)] shadow-2xl backdrop:bg-black/60"
    >
      <div className="flex items-center justify-between px-5 pt-5 pb-3">
        <h2 className="text-[16px] font-medium">Commit / Push / PR</h2>
        <button type="button" aria-label="Close Git dialog" disabled={busy} onClick={onClose} className="rounded-lg p-2 text-[var(--text-muted)] hover:text-[var(--text-primary)] disabled:opacity-40"><X size={16} /></button>
      </div>
      {!snapshot && !error && <p className="px-5 pb-5 text-body text-[var(--text-secondary)]">Loading Git state…</p>}
      {snapshot && <>
        <div className="flex items-center gap-2 px-5 py-2 text-body">
          <GitBranch size={16} className="text-[var(--text-muted)]" />
          <span className="min-w-0 flex-1 truncate">{snapshot.status.currentBranch}</span>
          {snapshot.status.addedLines !== undefined && <span className="text-[var(--status-green)]">{`+${snapshot.status.addedLines}`}</span>}
          {snapshot.status.removedLines !== undefined && <span className="text-[var(--status-red)]">{`-${snapshot.status.removedLines}`}</span>}
        </div>
        <div className="space-y-3 px-5 py-3 text-body">
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={includeUnstaged} disabled={busy || !snapshot.files.some((file) => file.unstaged)} onChange={(event) => setIncludeUnstaged(event.currentTarget.checked)} />
            Include unstaged changes
          </label>
          <div>
            <p className="mb-2 text-[var(--text-muted)]">{includeUnstaged ? "All session-owned changes" : "Staged session-owned changes"}</p>
            {files.length === 0 ? <p className="text-[var(--text-secondary)]">No files selected for commit.</p> :
              <ul className="max-h-40 overflow-y-auto text-[var(--text-secondary)]">
                {files.map((file) => <li key={file.path} className="flex min-h-8 items-center gap-2">
                  <span className="min-w-0 flex-1 truncate" title={file.path}>{file.path}</span>
                  <span className="text-[var(--status-green)]">{`+${includeUnstaged ? file.addedLines : file.stagedAddedLines}`}</span>
                  <span className="text-[var(--status-red)]">{`-${includeUnstaged ? file.removedLines : file.stagedRemovedLines}`}</span>
                </li>)}
              </ul>}
          </div>
          {snapshot.excludedCount > 0 && (
            <div data-git-excluded-changes className="rounded-lg border border-[var(--glass-border)] bg-white/[0.025] px-3 py-2 text-[var(--text-muted)]">
              <p>
                {snapshot.excludedCount} other workspace {snapshot.excludedCount === 1 ? "change is" : "changes are"} excluded because {snapshot.excludedCount === 1 ? "it is" : "they are"} not owned by this session.
              </p>
              <ul className="mt-1 max-h-28 overflow-y-auto">
                {snapshot.excludedFiles.map((file) => (
                  <li key={file.path} className="flex min-h-6 items-center gap-2">
                    <span className="min-w-0 flex-1 truncate" title={file.path}>{file.path}</span>
                    <span className="text-[var(--status-green)]">{`+${file.addedLines}`}</span>
                    <span className="text-[var(--status-red)]">{`-${file.removedLines}`}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
          <label className="block">
            <span className="mb-2 block text-[var(--text-secondary)]">Commit message</span>
            <textarea autoFocus value={message} disabled={busy} rows={3} onChange={(event) => setMessage(event.currentTarget.value)} placeholder="Describe these changes" className="w-full resize-y rounded-lg border border-[var(--glass-border)] bg-white/5 p-3 text-body outline-none focus:border-[var(--mode-accent)]" />
          </label>
          <button
            type="button"
            data-git-generate-message
            disabled={busy || generating || messageFiles.length === 0}
            onClick={() => void generateMessage()}
            className="flex h-9 items-center gap-2 rounded-lg px-2 text-body text-[var(--text-secondary)] hover:bg-white/5 hover:text-[var(--text-primary)] disabled:opacity-40"
          >
            {generating ? <LoaderCircle size={15} className="animate-spin" /> : <Sparkles size={15} />}
            {generating ? "Generating…" : "Generate message"}
          </button>
          <fieldset className="space-y-1.5" disabled={busy}>
            <legend className="mb-2 text-[var(--text-secondary)]">Action</legend>
            <label className="flex min-h-9 items-center gap-2 rounded-lg px-2 hover:bg-white/5">
              <input type="radio" name="git-action" value="commit" checked={action === "commit"} onChange={() => setAction("commit")} />
              <GitCommitHorizontal size={15} className="text-[var(--text-muted)]" />
              <span>Commit</span>
            </label>
            <label className="flex min-h-9 items-center gap-2 rounded-lg px-2 hover:bg-white/5">
              <input type="radio" name="git-action" value="commit-push" checked={action === "commit-push"} onChange={() => setAction("commit-push")} />
              <Upload size={15} className="text-[var(--text-muted)]" />
              <span>Commit + Push</span>
            </label>
            <label className="flex min-h-9 items-center gap-2 rounded-lg px-2 hover:bg-white/5">
              <input type="radio" name="git-action" value="commit-push-pr" checked={action === "commit-push-pr"} onChange={() => setAction("commit-push-pr")} />
              <GitPullRequest size={15} className="text-[var(--text-muted)]" />
              <span>Commit + Push + PR</span>
            </label>
          </fieldset>
          {action !== "commit" && (
            <label className="block">
              <span className="mb-2 block text-[var(--text-secondary)]">Push destination</span>
              <select
                data-git-push-remote
                value={selectedRemote}
                disabled={busy}
                onChange={(event) => {
                  const remote = event.currentTarget.value;
                  setSelectedRemote(remote);
                  const target = snapshot.pushTargets.find((candidate) => candidate.remote === remote);
                  setPrBaseBranch(target?.defaultBranch ?? "");
                }}
                className="w-full rounded-lg border border-[var(--glass-border)] bg-[rgb(30,30,34)] px-3 py-2 text-body outline-none focus:border-[var(--mode-accent)]"
              >
                {snapshot.pushTargets.length !== 1 && <option value="">Choose hosted remote…</option>}
                {snapshot.pushTargets.map((target) => (
                  <option key={target.remote} value={target.remote}>{target.remote} → {target.branch}</option>
                ))}
              </select>
              {selectedTarget && <span className="mt-1 block truncate text-meta text-[var(--text-muted)]" title={selectedTarget.url}>{selectedTarget.url}</span>}
            </label>
          )}
          {action === "commit-push-pr" && (
            <div className="space-y-2 rounded-lg border border-[var(--glass-border)] bg-white/[0.025] p-3">
              <label className="block">
                <span className="mb-1 block text-[var(--text-secondary)]">PR base branch</span>
                <input
                  data-git-pr-base
                  value={prBaseBranch}
                  disabled={busy}
                  onChange={(event) => setPrBaseBranch(event.currentTarget.value)}
                  placeholder="main"
                  className="w-full rounded-lg border border-[var(--glass-border)] bg-white/5 px-3 py-2 text-body outline-none focus:border-[var(--mode-accent)]"
                />
              </label>
              {prNeedsFeatureBranch ? (
                <label className="block">
                  <span className="mb-1 block text-[var(--text-secondary)]">New PR branch</span>
                  <input
                    data-git-pr-branch
                    value={prBranch}
                    disabled={busy}
                    onChange={(event) => setPrBranch(event.currentTarget.value)}
                    placeholder={suggestedPrBranch(message)}
                    className="w-full rounded-lg border border-[var(--glass-border)] bg-white/5 px-3 py-2 text-body outline-none focus:border-[var(--mode-accent)]"
                  />
                  <span className="mt-1 block text-meta text-[var(--text-muted)]">You are on the PR base branch, so Code Dweller will create this feature branch before committing.</span>
                </label>
              ) : (
                <p className="text-meta text-[var(--text-muted)]">PR head: {snapshot.status.currentBranch}</p>
              )}
              {!selectedTarget?.githubRepository && selectedRemote && <p className="text-[var(--accent-gold)]">Create PR currently requires a github.com remote.</p>}
              {!snapshot.githubCliAvailable && <p className="text-[var(--accent-gold)]">GitHub CLI (gh) is required for one-click PR creation.</p>}
            </div>
          )}
          {!snapshot.canCommit && snapshot.commitBlockedReason && (
            <p className="text-[var(--accent-gold)]">{snapshot.commitBlockedReason}</p>
          )}
          {action !== "commit" && !selectedTarget && snapshot.pushBlockedReason && snapshot.pushBlockedReason !== snapshot.commitBlockedReason && (
            <p className="text-[var(--accent-gold)]">{snapshot.pushBlockedReason}</p>
          )}
          {action !== "commit" && selectedTarget && !selectedTarget.canPushAfterCommit && (
            <p className="text-[var(--accent-gold)]">Update this branch from the selected push destination before committing and pushing.</p>
          )}
          {prUrl && (
            <div data-git-pr-created className="rounded-lg border border-[rgba(82,183,136,0.35)] bg-[rgba(82,183,136,0.08)] px-3 py-2 text-[var(--status-green)]">
              Pull request created: <span className="mono break-all">{prUrl}</span>
            </div>
          )}
        </div>
        <div className="border-t border-[var(--glass-border)] p-2 text-[var(--text-primary)]">
          <button type="button" data-git-action={action} disabled={!actionEnabled} onClick={() => void run(action)} className={button}>
            {action === "commit" ? <GitCommitHorizontal size={16} /> : action === "commit-push" ? <Upload size={16} /> : <GitPullRequest size={16} />}
            {action === "commit" ? "Commit" : action === "commit-push" ? "Commit & Push" : "Commit, Push & Create PR"}
          </button>
          {busy && <p role="status" className="px-3 py-2 text-body text-[var(--text-muted)]">{permission ? "Waiting for permission…" : "Running Git action…"}</p>}
        </div>
      </>}
      {error && <p role="alert" className="px-5 pb-5 text-body text-[var(--status-red)]">{error}</p>}
      {permission && <div className="p-3 [&>div]:static [&>div]:p-0">
        <PermissionPromptCard activeRequest={permission} respondToPermission={respondToPermission} />
      </div>}
    </dialog>
  );
}
