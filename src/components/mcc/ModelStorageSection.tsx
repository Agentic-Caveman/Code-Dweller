import { useEffect, useState } from "react";
import { Download, FolderOpen, FolderPlus, HardDrive, LoaderCircle, Settings, X } from "lucide-react";
import { invoke } from "../../diagnostics/transitionInstrumentation";
import { ForegroundDialog } from "../ui/ForegroundDialog";
import {
  addModelDirectory, getModelStorageState, removeModelDirectory, setModelDownloadDirectory,
  type ModelStorageState,
} from "../../ipc/modelControl";

const buttonClass = "inline-flex items-center gap-1.5 rounded-control border border-[var(--border)] bg-[rgba(255,255,255,0.035)] px-2.5 py-1.5 text-ui font-medium text-[var(--text-secondary)] hover:border-[var(--mode-accent)] hover:text-[var(--text-primary)] disabled:opacity-50";

/** The Local Models rail is the only permanent entry point for storage settings. */
export function ModelStorageLauncher({ onClick }: { onClick: () => void }) {
  return (
    <button
      type="button"
      aria-label="Model storage settings"
      title="Model Storage"
      data-model-storage-open
      onClick={onClick}
      className="ml-auto flex h-7 w-7 items-center justify-center rounded-control text-[var(--text-secondary)] transition hover:bg-[rgba(255,255,255,0.06)] hover:text-[var(--mode-accent)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)]"
    >
      <Settings size={15} />
    </button>
  );
}

export async function chooseDirectory(title: string): Promise<string | null> {
  const result = await invoke<string | string[] | null>("plugin:dialog|open", {
    options: { directory: true, multiple: false, title },
  });
  return Array.isArray(result) ? result[0] ?? null : result;
}

/**
 * Download storage and library discovery are deliberately independent:
 * choosing a folder never moves, copies or deletes an existing GGUF.
 */
export function ModelStorageSection({
  onLibraryChanged,
}: {
  onLibraryChanged: () => Promise<unknown>;
}) {
  const [storage, setStorage] = useState<ModelStorageState | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    void getModelStorageState()
      .then((state) => { if (active) setStorage(state); })
      .catch((reason) => { if (active) setError(String(reason)); });
    return () => { active = false; };
  }, []);

  const update = async (action: () => Promise<ModelStorageState>) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const next = await action();
      setStorage(next);
      await onLibraryChanged();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  };

  const changeDownload = async () => {
    try {
      const folder = await chooseDirectory("Choose where Code Dweller downloads new GGUF models");
      if (folder) await update(() => setModelDownloadDirectory(folder));
    } catch (reason) { setError(String(reason)); }
  };
  const addDirectory = async () => {
    try {
      const folder = await chooseDirectory("Choose an existing GGUF model directory (scan only)");
      if (folder) await update(() => addModelDirectory(folder));
    } catch (reason) { setError(String(reason)); }
  };

  return (
    <section className="flex flex-col gap-5" data-model-storage-section>
          <div className="flex flex-wrap items-start justify-between gap-3" data-model-download-location>
            <div className="min-w-0 flex-1">
              <h3 className="m-0 text-body font-semibold text-[var(--text-primary)]">Download location</h3>
              <p className="my-1 text-ui text-[var(--text-secondary)]">New GGUF downloads are saved here. Changing this does not move existing files.</p>
              <p className="mono m-0 break-all text-meta text-[var(--text-muted)]">{storage?.downloadLocation ?? "Loading configured download location..."}</p>
            </div>
            <div className="flex shrink-0 flex-wrap gap-2">
              <button type="button" className={buttonClass} disabled={busy} onClick={() => void changeDownload()} data-model-storage-choose-download>
                <Download size={14} /> Choose folder
              </button>
              {storage && !storage.usingDefaultDownloadLocation && (
                <button type="button" className={buttonClass} disabled={busy}
                  onClick={() => void update(() => setModelDownloadDirectory(null))}
                  data-model-storage-reset-download>Use default</button>
              )}
            </div>
          </div>
          <div className="border-t border-[var(--glass-border)] pt-3" data-model-additional-directories>
            <div className="flex flex-wrap items-start justify-between gap-3">
              <div>
                <h3 className="m-0 text-body font-semibold text-[var(--text-primary)]">Additional model directories</h3>
                <p className="my-1 text-ui text-[var(--text-secondary)]">Scan existing GGUF folders without copying files. Linked folders are read-only inside Code Dweller.</p>
              </div>
              <button type="button" className={buttonClass} disabled={busy} onClick={() => void addDirectory()} data-model-storage-add-directory>
                <FolderPlus size={14} /> Add folder
              </button>
            </div>
            {storage?.additionalModelDirectories.length ? (
              <div className="mt-3 flex flex-col gap-2">
                {storage.additionalModelDirectories.map((folder) => (
                  <div key={folder.id} className="flex items-center gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.34)] px-3 py-2" data-model-storage-directory={folder.id}>
                    <FolderOpen size={15} className="shrink-0 text-[var(--mode-accent)]" />
                    <span className="mono min-w-0 flex-1 break-all text-meta text-[var(--text-secondary)]">{folder.path}</span>
                    <button type="button" disabled={busy} className={buttonClass} data-model-storage-remove-directory={folder.id}
                      title="Stop scanning this directory; keep all files"
                      onClick={() => void update(() => removeModelDirectory(folder.id))}><X size={13} /> Unlink</button>
                  </div>
                ))}
              </div>
            ) : <p className="m-0 text-meta text-[var(--text-muted)]">No additional directories configured.</p>}
          </div>
          {busy && <div role="status" className="flex items-center gap-2 text-ui text-[var(--text-secondary)]"><LoaderCircle size={13} className="animate-spin" /> Updating model storage...</div>}
          {error && <p role="alert" className="m-0 break-words text-ui text-[var(--status-red)]">{error}</p>}
    </section>
  );
}

/** Keep storage management out of the local model detail view until requested. */
export function ModelStorageDialog({
  onClose,
  onLibraryChanged,
}: {
  onClose: () => void;
  onLibraryChanged: () => Promise<unknown>;
}) {
  return (
    <ForegroundDialog
      ariaLabel="Model Storage"
      onClose={onClose}
      className="w-[min(860px,calc(100vw-32px))] rounded-surface p-0"
    >
      <div className="flex min-h-0 flex-col" data-model-storage-dialog>
        <div className="flex shrink-0 items-center gap-3 border-b border-[var(--glass-border-hi)] px-6 py-4">
          <HardDrive size={18} className="text-[var(--mode-accent)]" aria-hidden />
          <h2 className="m-0 text-title font-bold text-[var(--text-primary)]">Model Storage</h2>
          <button
            type="button"
            aria-label="Close Model Storage"
            title="Close"
            data-model-storage-close
            onClick={onClose}
            className="ml-auto flex h-8 w-8 items-center justify-center rounded-control text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.07)] hover:text-[var(--text-primary)]"
          >
            <X size={17} />
          </button>
        </div>
        <div className="min-h-0 overflow-y-auto px-6 py-5">
          <ModelStorageSection onLibraryChanged={onLibraryChanged} />
        </div>
      </div>
    </ForegroundDialog>
  );
}
