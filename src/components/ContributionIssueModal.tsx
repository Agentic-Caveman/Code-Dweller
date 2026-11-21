import { useEffect, useRef, useState } from "react";
import { invoke } from "../diagnostics/transitionInstrumentation";
import { describeError } from "../lib/describeError";

type PublishResult = { url: string; repository: string };

/**
 * Exact-payload issue review, independent of Git and of session permission
 * modes. A separate native dialog in the backend confirms publication again.
 */
export function ContributionIssueModal({
  sessionId,
  onClose,
}: {
  sessionId: string;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const running = useRef(false);
  const [repository, setRepository] = useState("");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [approved, setApproved] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [url, setUrl] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const manifest = JSON.stringify({ repository: repository.trim(), title: title.trim(), body });
  const validRepository = /^[A-Za-z0-9][A-Za-z0-9_.-]*\/[A-Za-z0-9][A-Za-z0-9_.-]*$/.test(repository.trim());
  const lengthValid = new TextEncoder().encode(body).length <= 64 * 1024;
  const canPublish = !busy && validRepository && Boolean(title.trim()) && Boolean(body.trim())
    && title.trim().length <= 256 && !/[\r\n\0]/.test(title) && lengthValid && approved === manifest;

  useEffect(() => {
    dialog.current?.showModal();
    return () => dialog.current?.close();
  }, []);

  const publish = async () => {
    if (!canPublish || running.current) return;
    running.current = true;
    setBusy(true);
    setError(null);
    try {
      const scan = await invoke<{ hadSecrets: boolean }>("secret_detect_text", { text: title.trim() + "\n" + body });
      if (scan.hadSecrets || title.includes("{{secret:") || body.includes("{{secret:")) {
        throw new Error("Secret-shaped content or an unresolved secret handle was detected; sanitize the report before publishing.");
      }
      const result = await invoke<PublishResult>("github_create_issue", {
        sessionId, repository: repository.trim(), title: title.trim(), body,
      });
      setUrl(result.url);
    } catch (cause) {
      setError(describeError(cause));
    } finally {
      running.current = false;
      setBusy(false);
    }
  };
  return (
    <dialog ref={dialog} aria-label="Publish Code Dweller issue"
      onCancel={(event) => { event.preventDefault(); if (!busy) onClose(); }}
      className="fixed inset-0 m-auto max-h-[calc(100dvh-3rem)] w-[min(720px,calc(100vw-24px))] overflow-y-auto rounded-2xl border border-[var(--glass-border-hi)] bg-[rgb(24,24,28)] p-5 text-[var(--text-primary)] shadow-2xl backdrop:bg-black/60">
      <div className="flex items-center justify-between gap-3">
        <h2 className="text-[16px] font-medium">Publish a Code Dweller issue</h2>
        <button type="button" disabled={busy} onClick={onClose} className="text-[var(--text-muted)]">Close</button>
      </div>
      <p className="my-3 text-sm text-[var(--text-secondary)]">
        Paste the report drafted with /issue, including optional structured JSON. Ordinary GitHub issues are also supported. Nothing is submitted until you approve.
      </p>
      <div className="space-y-3">
        <label className="block text-sm">Exact destination (GitHub owner/repository)
          <input data-issue-repository value={repository} disabled={busy || Boolean(url)}
            onChange={(event) => setRepository(event.currentTarget.value)}
            placeholder="owner/code-dweller"
            className="mt-1 w-full rounded-lg border border-[var(--glass-border)] bg-white/5 p-2" />
        </label>
        <label className="block text-sm">Title
          <input data-issue-title value={title} disabled={busy || Boolean(url)}
            onChange={(event) => setTitle(event.currentTarget.value)}
            className="mt-1 w-full rounded-lg border border-[var(--glass-border)] bg-white/5 p-2" />
        </label>
        <label className="block text-sm">Full issue body
          <textarea data-issue-body value={body} disabled={busy || Boolean(url)} rows={9}
            onChange={(event) => setBody(event.currentTarget.value)}
            className="mt-1 w-full resize-y rounded-lg border border-[var(--glass-border)] bg-white/5 p-2" />
        </label>
        <p className="text-xs text-[var(--text-muted)]">The report will be visible to everyone with access to the destination GitHub repository. Check for sensitive paths, proprietary content, logs and credentials.</p>
        <div data-issue-preview className="rounded-lg border border-[var(--glass-border)] p-3">
          <strong className="text-sm">Exact outbound preview</strong>
          <p className="text-xs text-[var(--text-secondary)]">Destination: {repository.trim() || "not selected"}</p>
          <pre className="mt-2 max-h-52 overflow-auto whitespace-pre-wrap break-words text-xs">{`Title: ${title.trim()}\n\n${body}`}</pre>
        </div>
        {!url && <label className="flex items-start gap-2 text-sm">
          <input data-issue-approve type="checkbox" checked={approved === manifest} disabled={busy || !validRepository || !title.trim() || !body.trim() || /[\r\n\0]/.test(title) || !lengthValid}
            onChange={(event) => setApproved(event.currentTarget.checked ? manifest : null)} />
          I approve publishing this exact title, body and destination to GitHub. Editing any field invalidates approval.
        </label>}
        {!lengthValid && <p role="alert">Issue body exceeds 64 KiB.</p>}
        {error && <p role="alert" className="text-[var(--status-red)]">{error}</p>}
        {url ? <p data-issue-published className="break-all text-[var(--status-green)]">Issue published: {url}</p> :
          <button type="button" data-issue-submit disabled={!canPublish} onClick={() => void publish()}
            className="rounded-lg border border-[var(--mode-accent)] px-4 py-2 disabled:opacity-40">
            {busy ? "Publishing…" : "Publish reviewed issue"}
          </button>}
      </div>
    </dialog>
  );
}
