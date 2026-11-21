import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { ChevronDown, ChevronRight, FileText, Folder, GitBranch, RefreshCw } from "lucide-react";
import type { WorkspaceDirectoryEntry } from "../ipc/codeMode";
import {
  writableFolderDirectory, writableFolderFileContent, writableFolderGitDiff,
  type WritableFolderDiffView, type WritableFolderGitView,
} from "../ipc/workspaceLocations";
import { describeError } from "../lib/describeError";
import { copyableWorkspacePath } from "../lib/workspacePathIdentity";

const VIEWS: { value: WritableFolderDiffView; label: string }[] = [
  { value: "uncommitted", label: "Uncommitted" },
  { value: "unstaged", label: "Unstaged" },
  { value: "staged", label: "Staged" },
  { value: "committed", label: "Committed" },
  { value: "branch", label: "Branch" },
];

/** The Git index uses repository-relative paths, while this tree uses the
 * write grant's relative paths. Never show another part of the parent repo. */
export function writableFolderRelativeDiffPath(repositoryPath: string, prefix: string): string | null {
  const clean = prefix.replace(/\\/g, "/").replace(/\/+$/, "");
  if (!clean) return repositoryPath;
  return repositoryPath.startsWith(clean + "/") ? repositoryPath.slice(clean.length + 1) : null;
}

function folderName(path: string) {
  return copyableWorkspacePath(path).replace(/[\\/]+$/, "").split(/[\\/]/).pop() || path;
}

function WritableFolderFiles({ sessionId, root, onSelectFile }: {
  sessionId: string;
  root: string;
  onSelectFile: (path: string) => void;
}) {
  const [entries, setEntries] = useState<Record<string, WorkspaceDirectoryEntry[]>>({});
  const [opened, setOpened] = useState<ReadonlySet<string>>(new Set());
  const [loading, setLoading] = useState<ReadonlySet<string>>(new Set());
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async (path: string) => {
    setLoading((previous) => new Set(previous).add(path));
    try {
      const listing = await writableFolderDirectory(sessionId, root, path);
      setEntries((previous) => ({ ...previous, [path]: listing.entries }));
      setError(null);
    } catch (failure) {
      setError(describeError(failure));
    } finally {
      setLoading((previous) => {
        const next = new Set(previous);
        next.delete(path);
        return next;
      });
    }
  }, [root, sessionId]);

  useEffect(() => {
    setOpened(new Set());
    setEntries({});
    setError(null);
    void load("");
  }, [load]);

  const rows = (parent: string, depth: number): ReactNode =>
    (entries[parent] ?? []).map((entry) => {
      const expanded = opened.has(entry.path);
      return <div key={entry.path}>
        <button
          type="button"
          data-write-folder-file={entry.path}
          data-write-folder-kind={entry.isDirectory ? "folder" : "file"}
          data-folder-collapsed={entry.isDirectory ? !expanded : undefined}
          aria-expanded={entry.isDirectory ? expanded : undefined}
          onClick={() => {
            if (!entry.isDirectory) {
              onSelectFile(entry.path);
              return;
            }
            setOpened((previous) => {
              const next = new Set(previous);
              if (next.has(entry.path)) next.delete(entry.path);
              else next.add(entry.path);
              return next;
            });
            if (!expanded && !Object.prototype.hasOwnProperty.call(entries, entry.path)) void load(entry.path);
          }}
          className="mono flex h-7 w-full items-center gap-1.5 rounded-control text-left text-meta text-[var(--text-secondary)] hover:bg-[var(--glass-bg-hover)] hover:text-[var(--text-primary)]"
          style={{ paddingLeft: 6 + depth * 13 }}
        >
          {entry.isDirectory
            ? expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />
            : <FileText size={12} className="ml-3" />}
          {entry.isDirectory && <Folder size={13} className="text-[var(--accent-blue)]" />}
          <span className="min-w-0 truncate">{entry.name}</span>
        </button>
        {expanded && (loading.has(entry.path)
          ? <p className="ml-5 text-meta text-[var(--text-muted)]">Loading files…</p>
          : rows(entry.path, depth + 1))}
      </div>;
    });

  return <div data-write-folder-file-tree="true" className="mt-2">
    {error && <p role="alert" className="text-meta text-[var(--status-red)]">{error}</p>}
    {loading.has("") && !entries[""] && <p className="text-meta text-[var(--text-muted)]">Loading files…</p>}
    {entries[""]?.length === 0 && <p className="text-meta text-[var(--text-muted)]">No files in this folder.</p>}
    {rows("", 0)}
  </div>;
}

export function WritableFolderExplorer({ sessionId, path, busy, onRemove }: {
  sessionId: string;
  path: string;
  busy: boolean;
  onRemove: () => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const [view, setView] = useState<WritableFolderDiffView>("uncommitted");
  const [git, setGit] = useState<WritableFolderGitView | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [chosenFile, setChosenFile] = useState<string | null>(null);
  const [fileDiff, setFileDiff] = useState("");
  const [fileContent, setFileContent] = useState<{ content: string | null; message: string | null } | null>(null);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [fileLoading, setFileLoading] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const activeFileRequest = useRef(0);

  const refresh = useCallback(async () => {
    setRefreshing(true);
    try {
      setGit(await writableFolderGitDiff(sessionId, path, view));
      setError(null);
    } catch (failure) {
      setError(describeError(failure));
    } finally {
      setRefreshing(false);
    }
  }, [sessionId, path, view]);

  useEffect(() => {
    setChosenFile(null);
    setFileDiff("");
    void refresh();
    // Poll only while the panel is visible. Also refresh when it regains focus.
    const interval = window.setInterval(() => {
      if (document.visibilityState === "visible") void refresh();
    }, 15000);
    const onFocus = () => { void refresh(); };
    window.addEventListener("focus", onFocus);
    return () => {
      window.clearInterval(interval);
      window.removeEventListener("focus", onFocus);
    };
  }, [refresh]);

  const openFileDiff = async (relative: string, cursor?: string) => {
    const request = ++activeFileRequest.current;
    setFileLoading(true);
    setFileError(null);
    if (!cursor) {
      setChosenFile(relative);
      setFileDiff("");
      setNextCursor(null);
      setFileContent(null);
    }
    try {
      if (!cursor) {
        // File browsing remains useful for non-Git folders and unchanged files.
        const preview = await writableFolderFileContent(sessionId, path, relative);
        if (request !== activeFileRequest.current) return;
        setFileContent(preview);
      }
      if (git?.branch) {
        const result = await writableFolderGitDiff(sessionId, path, view, relative, cursor);
        if (request !== activeFileRequest.current) return;
        const diff = result.diff;
        if (diff) {
          setFileDiff((previous) => cursor ? previous + diff.diff : diff.diff);
          setNextCursor(diff.nextCursor ?? null);
        }
      }
    } catch (failure) {
      if (request === activeFileRequest.current) setFileError(describeError(failure));
    } finally {
      if (request === activeFileRequest.current) setFileLoading(false);
    }
  };

  const files = (git?.diff?.fileIndex ?? []).flatMap((file) => {
    const relative = writableFolderRelativeDiffPath(file.path, git?.folderPrefix ?? "");
    return relative ? [{ ...file, relative }] : [];
  });

  return <li data-writable-folder-path={path} data-context-session-id={sessionId} className="rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)]">
    <div className="flex min-h-9 items-center gap-1 px-2">
      <button type="button" aria-label={`Toggle files for ${folderName(path)}`}
        data-write-folder-root="true"
        data-write-folder-name={folderName(path)}
        data-folder-collapsed={!expanded}
        aria-expanded={expanded}
        onClick={() => setExpanded((previous) => !previous)}
        className="mono flex min-w-0 flex-1 items-center gap-1.5 text-left text-meta text-[var(--text-primary)]">
        {expanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
        <Folder size={13} className="text-[var(--accent-blue)]" />
        <span className="min-w-0 flex-1 truncate" title={copyableWorkspacePath(path)}>{folderName(path)}</span>
        <span className="flex shrink-0 items-center gap-1 text-micro text-[var(--text-muted)]">
          <GitBranch size={11} />
          {git?.branch ?? (refreshing ? "…" : "No Git")}
        </span>
        {git?.branch && <>
          <span className="text-micro text-[var(--status-green)]">+{git.added}</span>
          <span className="text-micro text-[var(--status-red)]">−{git.removed}</span>
        </>}
      </button>
      <button type="button" aria-label={`Refresh ${folderName(path)} diff`} title="Refresh files and Git changes"
        onClick={() => void refresh()} disabled={refreshing}
        className="rounded-control p-1 text-[var(--text-muted)] disabled:opacity-50"><RefreshCw size={12}/></button>
      <button type="button" disabled={busy} aria-label={`Remove write access to ${copyableWorkspacePath(path)}`}
        onClick={onRemove} className="rounded-control px-1.5 text-micro text-[var(--text-muted)] hover:text-[var(--status-red)] disabled:opacity-50">Remove</button>
    </div>
    {error && <p role="alert" className="mx-2 mb-2 text-meta text-[var(--status-red)]">{error}</p>}
    {expanded && <div className="border-t border-[var(--glass-border)] px-2.5 py-2">
      <p className="mono m-0 break-all text-micro text-[var(--text-muted)]">{copyableWorkspacePath(path)}</p>
      <div className="mono mt-2 text-micro font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">Files</div>
      <WritableFolderFiles sessionId={sessionId} root={path} onSelectFile={(name) => void openFileDiff(name)} />
      <div className="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-[var(--glass-border)] pt-2">
        <span className="mono text-micro font-semibold uppercase text-[var(--text-muted)]">Changes</span>
        {git?.branch && <select aria-label={`Diff scope for ${folderName(path)}`} value={view}
          onChange={(event) => setView(event.target.value as WritableFolderDiffView)}
          className="rounded-control border border-[var(--glass-border)] bg-[var(--bg-raised)] px-1.5 py-1 text-meta">
          {VIEWS.map((option) => <option key={option.value} value={option.value}>{option.label}</option>)}
        </select>}
      </div>
      {!git?.branch ? <p className="mt-1 text-meta text-[var(--text-muted)]">No Git repository. Files remain browseable.</p>
        : files.length === 0 ? <p className="mt-1 text-meta text-[var(--text-muted)]">No changes in this scope.</p>
        : <div className="mt-1 max-h-44 overflow-y-auto">
          {files.map((file) => <button type="button" key={file.path} aria-label={`View diff for ${file.relative}`}
            data-write-folder-file={file.relative} data-write-folder-kind="file"
            onClick={() => void openFileDiff(file.relative)}
            className="mono flex w-full items-center justify-between gap-2 rounded-control px-1 py-1 text-left text-meta hover:bg-[var(--glass-bg-hover)]">
            <span className="min-w-0 truncate">{file.relative}</span>
            <span className="shrink-0"><span className="text-[var(--status-green)]">+{file.addedLines}</span>{" "}<span className="text-[var(--status-red)]">−{file.removedLines}</span></span>
          </button>)}
        </div>}
      {chosenFile && <div className="mt-2 border-t border-[var(--glass-border)] pt-2">
        <div className="mono mb-1 break-all text-meta text-[var(--text-secondary)]">{chosenFile}</div>
        {fileError && <p role="alert" className="text-meta text-[var(--status-red)]">{fileError}</p>}
        {fileLoading && <p className="text-meta text-[var(--text-muted)]">Loading diff…</p>}
        {fileDiff && <pre data-write-folder-diff="true" className="mono max-h-72 overflow-auto whitespace-pre text-micro text-[var(--text-secondary)]">{fileDiff}</pre>}
        {fileContent && <details open={!fileDiff} className="mt-1">
          <summary className="cursor-pointer text-meta text-[var(--text-secondary)]">{fileDiff ? "File contents" : "Text preview"}</summary>
          {fileContent.message
            ? <p className="text-meta text-[var(--text-muted)]">{fileContent.message}</p>
            : <pre data-write-folder-file-content="true" className="mono max-h-72 overflow-auto whitespace-pre text-micro text-[var(--text-secondary)]">{fileContent.content}</pre>}
        </details>}
        {nextCursor && <button type="button" disabled={fileLoading} onClick={() => void openFileDiff(chosenFile, nextCursor)}
          className="rounded-control border border-[var(--glass-border)] px-2 py-1 text-meta">Load more diff</button>}
      </div>}
    </div>}
  </li>;
}
