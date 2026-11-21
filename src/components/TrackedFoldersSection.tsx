import { useEffect, useState } from "react";
import { pickProjectRootFolder } from "../ipc/sessions";
import {
  TRACKED_FOLDERS_CHANGED,
  trackedFoldersAdd,
  trackedFoldersList,
  trackedFoldersRemove,
  type TrackedFolderAvailability,
  type TrackedFolderRecord,
} from "../ipc/trackedFolders";
import { describeError } from "../lib/describeError";

export const TRACKED_FOLDER_ADD_TITLE = "Add read-only folder to this workspace";

function trackedFolderName(folder: TrackedFolderRecord): string {
  const projected = folder.displayName?.trim();
  if (projected) return projected;
  const parts = folder.canonicalPath.replace(/[\\/]+$/, "").split(/[\\/]/);
  return parts[parts.length - 1] || folder.canonicalPath;
}

function availabilityLabel(availability: TrackedFolderAvailability): string {
  switch (availability) {
    case "missing":
      return "Missing";
    case "identity_changed":
      return "Identity changed";
    case "unreadable":
      return "Unreadable";
    case "available":
      return "Available";
  }
}

type TrackedFoldersState = {
  sessionId: string | null;
  folders: TrackedFolderRecord[];
  busy: boolean;
  error: string | null;
};

export function useTrackedFolders(sessionId: string | null) {
  const [state, setState] = useState<TrackedFoldersState>({ sessionId: null, folders: [], busy: false, error: null });
  const current = state.sessionId === sessionId ? state : { sessionId, folders: [], busy: false, error: null };

  useEffect(() => {
    if (!sessionId) return;
    let cancelled = false;
    let revision = 0;
    const refresh = () => {
      const request = ++revision;
      void trackedFoldersList(sessionId).then((composition) => {
        if (cancelled || request !== revision) return;
        setState((previous) => previous.sessionId === sessionId
          ? { ...previous, folders: composition.folders, error: null }
          : { sessionId, folders: composition.folders, busy: false, error: null });
      }).catch((listError: unknown) => {
        if (cancelled || request !== revision) return;
        setState((previous) => previous.sessionId === sessionId
          ? { ...previous, error: describeError(listError) }
          : { sessionId, folders: [], busy: false, error: describeError(listError) });
      });
    };
    const changed = (event: Event) => {
      if ((event as CustomEvent<string>).detail === sessionId) refresh();
    };
    window.addEventListener(TRACKED_FOLDERS_CHANGED, changed);
    refresh();
    return () => {
      cancelled = true;
      window.removeEventListener(TRACKED_FOLDERS_CHANGED, changed);
    };
  }, [sessionId]);

  const add = async () => {
    if (!sessionId) return;
    setState({ ...current, sessionId, busy: true, error: null });
    try {
      const path = await pickProjectRootFolder(TRACKED_FOLDER_ADD_TITLE);
      if (!path) return;
      const composition = await trackedFoldersAdd(sessionId, path);
      setState((previous) => previous.sessionId === sessionId ? { ...previous, folders: composition.folders, error: null } : previous);
    } catch (addError) {
      setState((previous) => previous.sessionId === sessionId ? { ...previous, error: describeError(addError) } : previous);
    } finally {
      setState((previous) => previous.sessionId === sessionId ? { ...previous, busy: false } : previous);
    }
  };

  const remove = async (folderId: string) => {
    if (!sessionId) return;
    setState({ ...current, sessionId, busy: true, error: null });
    try {
      const composition = await trackedFoldersRemove(sessionId, folderId);
      setState((previous) => previous.sessionId === sessionId ? { ...previous, folders: composition.folders, error: null } : previous);
    } catch (removeError) {
      setState((previous) => previous.sessionId === sessionId ? { ...previous, error: describeError(removeError) } : previous);
    } finally {
      setState((previous) => previous.sessionId === sessionId ? { ...previous, busy: false } : previous);
    }
  };

  return { folders: current.folders, busy: current.busy, error: current.error, add, remove };
}

export function TrackedFoldersSection({ folders, busy, error, onRemove }: {
  folders: TrackedFolderRecord[];
  busy: boolean;
  error: string | null;
  onRemove: (folderId: string) => void;
}) {
  if (folders.length === 0) {
    return error ? <div data-tracked-folders-error="true" role="alert" className="px-4 py-2 text-meta text-[var(--status-red)]">{error}</div> : null;
  }

  return (
    <section
      data-tracked-folders-section="true"
      className="border-b border-[var(--glass-border)] px-4 py-2.5"
    >
      <div className="mb-2 mono text-micro font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">Tracked folders</div>
      <div className="grid gap-1.5">
          {folders.map((folder) => (
            <div
              key={folder.id}
              data-tracked-folder-id={folder.id}
              data-tracked-folder-availability={folder.availability}
              className="rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)] px-2.5 py-2"
            >
              <div className="flex min-w-0 items-center gap-2">
                <span className="min-w-0 flex-1 truncate text-meta font-semibold text-[var(--text-primary)]">
                  {trackedFolderName(folder)}
                </span>
                <span
                  data-tracked-folder-read-only="true"
                  className="mono shrink-0 rounded-control border border-[var(--glass-border)] px-1.5 py-0.5 text-micro uppercase text-[var(--text-muted)]"
                >
                  Read-only
                </span>
                {folder.availability !== "available" && (
                  <span
                    data-tracked-folder-unavailable={folder.availability}
                    className="mono shrink-0 text-micro text-[var(--status-amber)]"
                  >
                    {availabilityLabel(folder.availability)}
                  </span>
                )}
                <button
                  type="button"
                  data-tracked-folder-remove={folder.id}
                  disabled={busy}
                  onClick={() => onRemove(folder.id)}
                  className="shrink-0 rounded-control text-label font-semibold text-[var(--text-muted)] transition hover:text-[var(--status-red)] disabled:opacity-50"
                >
                  Remove
                </button>
              </div>
              <div
                className="mono mt-1 truncate text-micro text-[var(--text-muted)]"
                title={folder.canonicalPath}
              >
                {folder.canonicalPath}
              </div>
            </div>
          ))}
      </div>

      {error && (
        <div
          data-tracked-folders-error="true"
          role="alert"
          className="mt-2 text-meta text-[var(--status-red)]"
        >
          {error}
        </div>
      )}
    </section>
  );
}
