import { useCallback, useEffect, useState } from "react";
import { FolderPlus, X } from "lucide-react";
import { useDismissableOverlay } from "../lib/useDismissableOverlay";
import {
  addAdditionalWritableLocation,
  listAdditionalWritableLocations,
  removeAdditionalWritableLocation,
  type AdditionalWritableLocation,
} from "../ipc/workspaceLocations";

/**
 * Additional writable locations for one session's project workspace.
 *
 * These are user-selected filesystem capabilities for the agent — nothing
 * more. They never change workspace composition: not project roots, not
 * R/M/Wi, not git integration, not ownership. The store is backend-owned;
 * this dialog only reads and calls the add/remove commands.
 */
export function AdditionalWritableLocationsDialog({
  workspaceRoot,
  onClose,
}: {
  workspaceRoot: string;
  onClose: () => void;
}) {
  const [locations, setLocations] = useState<AdditionalWritableLocation[]>([]);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      setLocations(await listAdditionalWritableLocations(workspaceRoot));
      setError(null);
    } catch (listError) {
      setError(String(listError));
    }
  }, [workspaceRoot]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const add = async () => {
    // Path entry follows the same input convention as "Attach to project"
    // in the session menu until a native folder picker lands.
    const path = window.prompt("Folder to allow the agent to write to", "")?.trim();
    if (!path) return;
    try {
      await addAdditionalWritableLocation(workspaceRoot, path);
      await refresh();
    } catch (addError) {
      setError(String(addError));
    }
  };

  const remove = async (path: string) => {
    try {
      await removeAdditionalWritableLocation(workspaceRoot, path);
      await refresh();
    } catch (removeError) {
      setError(String(removeError));
    }
  };

  const overlayRef = useDismissableOverlay<HTMLDivElement>(true, onClose);

  return (
    <div
      ref={overlayRef}
      className="fixed inset-0 z-50 flex items-center justify-center bg-[rgba(0,0,0,0.55)]"
      role="dialog"
      aria-label="Additional writable locations"
    >
      <div className="w-[420px] rounded-panel border border-[var(--glass-border-hi)] bg-[rgba(24,24,28,0.99)] p-4 shadow-[0_12px_34px_rgba(0,0,0,0.46)]">
        <div className="mb-2 flex items-center justify-between">
          <h3 className="text-ui font-semibold text-[var(--text-primary)]">
            Additional writable locations
          </h3>
          <button type="button" aria-label="Close" onClick={onClose} className="text-[var(--text-muted)] hover:text-[var(--text-primary)]">
            <X size={16} />
          </button>
        </div>
        <p className="mb-3 text-meta text-[var(--text-muted)]">
          Folders the agent may write to beyond this project. They are extra
          permissions only — they never become part of the project, its git
          integration, or its workspace identity.
        </p>
        {locations.length === 0 ? (
          <p className="mb-3 text-meta text-[var(--text-muted)]">
            None yet. The agent asks before it needs one.
          </p>
        ) : (
          <ul className="mb-3 flex max-h-56 flex-col gap-1 overflow-auto">
            {locations.map((location) => (
              <li key={location.path} className="flex items-center justify-between gap-2 rounded-control px-2 py-1.5 hover:bg-[rgba(255,255,255,0.05)]">
                <span className="mono truncate text-meta text-[var(--text-primary)]" title={location.path}>
                  {location.path}
                </span>
                <button
                  type="button"
                  aria-label={`Remove ${location.path}`}
                  onClick={() => void remove(location.path)}
                  className="shrink-0 text-subhead text-[var(--text-muted)] hover:text-[var(--status-red)]"
                >
                  Remove
                </button>
              </li>
            ))}
          </ul>
        )}
        {error ? (
          <p className="mb-2 text-meta text-[var(--status-red)]" role="alert">
            {error}
          </p>
        ) : null}
        <button
          type="button"
          onClick={() => void add()}
          className="flex w-full items-center justify-center gap-2 rounded-control border border-[var(--glass-border-hi)] px-2 py-1.5 text-meta font-semibold text-[var(--text-primary)] hover:bg-[rgba(255,255,255,0.06)]"
        >
          <FolderPlus size={15} aria-hidden />
          Add folder…
        </button>
      </div>
    </div>
  );
}
