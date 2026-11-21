import { useEffect, useState } from "react";
import { KeyRound } from "lucide-react";
import {
  ensureFlintCapabilitySubscription,
  useFlintCapabilityStore,
} from "../stores/flintCapabilityStore";
import {
  flintCapabilityDismiss,
  flintCapabilityDenyAlways,
  flintCapabilityGrant,
  flintCapabilityPreview,
  flintCapabilityResolveReviewed,
  flintWingetConsoleCommand,
  type FlintCapabilityRequest,
  type FlintCapabilityPreviewEntry,
} from "../ipc/flint";
import { consoleStart, consoleStateSnapshot, consoleSubmitCommand, consoleWrite } from "../ipc/console";
import { describeError } from "../lib/describeError";
import { releaseOverlayFocus } from "../lib/overlayFocus";
import { exitMarkerCommand } from "../lib/consoleCommands";

/** Poll the built-in console for the exit of a submitted command (same
 *  machinery as the MCP runtime remediation). */
async function waitForConsoleExit(commandId: string, timeoutMs = 10 * 60 * 1000): Promise<number | null> {
  const startedAt = Date.now();
  while (Date.now() - startedAt < timeoutMs) {
    await new Promise((resolve) => setTimeout(resolve, 2000));
    try {
      const state = await consoleStateSnapshot();
      const record = state.commands.find((entry) => entry.id === commandId);
      if (record && record.exitCode !== null) return record.exitCode;
    } catch {
      // Console not available; keep waiting.
    }
  }
  return null;
}

export function flintCapabilityRequestPresentation(request: FlintCapabilityRequest): {
  message: string;
  approveLabel: string;
} {
  if (request.presentation) {
    return {
      message: `Approve the ${request.presentation.languageServer} runtime for ${request.presentation.operation}?`,
      approveLabel: request.candidatePath && request.candidateSha256
        ? "Approve exact executable"
        : "Review executable",
    };
  }
  const legacyFingerprintMigration =
    request.kind === "invalid"
    && request.detail.includes("predates executable fingerprinting");
  const replacement = request.candidatePath && request.approvedPath
    && request.candidatePath.toLowerCase() !== request.approvedPath.toLowerCase();
  const message =
    request.kind === "missing"
      ? `The previously approved ${request.command} program is no longer available.`
      : request.kind === "changed"
        ? `${request.command} has changed since it was approved.`
        : legacyFingerprintMigration
          ? replacement
            ? `${request.command}'s legacy approval cannot be reused. Review the replacement program and its SHA-256 before approving it.`
            : `${request.command} needs a one-time approval upgrade. Its saved path predates executable fingerprinting; approving it pins the current SHA-256. You will not be asked again unless that executable identity changes.`
        : request.kind === "invalid"
          ? `The saved ${request.command} approval can no longer be used safely.`
          : `${request.command} is not currently in the Approved Program List.`;
  const approveLabel =
    request.kind === "changed"
      ? "Approve this version"
      : request.kind === "missing"
        ? "Find replacement"
        : legacyFingerprintMigration
          ? replacement ? "Approve replacement" : "Upgrade approval"
        : request.kind === "invalid"
          ? "Re-approve program"
          : "Approve from PATH";
  return { message, approveLabel };
}

/** WS-D: the capability airlock's grant card. The agent hit a
 *  registry-recognized external command with no grant; the user resolves it
 *  from PATH, installs it via winget, or denies it permanently with a reason
 *  the denial will teach back. */
export function FlintGrantCard() {
  const requests = useFlintCapabilityStore((state) => state.requests);
  const remove = useFlintCapabilityStore((state) => state.remove);
  const active = requests[0] ?? null;

  useEffect(() => {
    ensureFlintCapabilitySubscription();
  }, []);

  if (!active) return null;
  return <FlintGrantCardBody key={active.command} request={active} onSettled={remove} />;
}

function FlintGrantCardBody({
  request,
  onSettled,
}: {
  request: FlintCapabilityRequest;
  onSettled: (request: FlintCapabilityRequest) => void;
}) {
  const [busy, setBusy] = useState<null | "path" | "winget" | "deny" | "dismiss">(null);
  const [status, setStatus] = useState<string | null>(null);
  const [candidates, setCandidates] = useState<FlintCapabilityPreviewEntry[] | null>(null);
  const [selectedPath, setSelectedPath] = useState("");
  const [denyOpen, setDenyOpen] = useState(false);
  const [denyReason, setDenyReason] = useState("");

  // Do not let disabling/removing a focused approval button move the chat.
  const releaseFocus = () => releaseOverlayFocus("[data-flint-grant-card]");

  const resolveFromPath = async (
    method: "path-grant" | "winget-grant",
    executable?: string | null,
    expectedSha256?: string | null,
  ) => {
    if (request.requestId && request.candidatePath && request.candidateSha256 && method === "path-grant") {
      const resolved = await flintCapabilityResolveReviewed(request, "approve");
      if (resolved) onSettled(request);
      else setStatus("This request has already closed. Refresh pending requests if needed.");
      return;
    }
    const report = await flintCapabilityGrant(request.command, method, executable, request.requestId, expectedSha256);
    if (report.granted) {
      onSettled(request);
    } else {
      setStatus(report.detail);
    }
  };

  const handlePath = async () => {
    releaseFocus();
    setBusy("path");
    setStatus(null);
    try {
      if (request.requestId && request.candidatePath && request.candidateSha256) {
        await resolveFromPath("path-grant");
        return;
      }
      const selected = candidates?.find((candidate) => candidate.executable === selectedPath);
      if (selected) {
        await resolveFromPath("path-grant", selected.executable, selected.sha256);
        return;
      }
      const discovered = await flintCapabilityPreview(request.command, request.approvedPath);
      if (discovered.length === 0) {
        setStatus("No executable could be safely opened and fingerprinted. Install a usable program or repair PATH, then try again.");
        return;
      }
      setCandidates(discovered);
      setSelectedPath(discovered[0].executable);
    } catch (error) {
      setStatus(describeError(error));
      // A candidate may have changed since its preview. Do not offer the
      // stale fingerprint for repeated approval attempts; require a new read.
      setCandidates(null);
      setSelectedPath("");
    } finally {
      setBusy(null);
    }
  };

  const handleWinget = async () => {
    if (!request.wingetId) return;
    releaseFocus();
    setBusy("winget");
    setStatus("Installing via winget in the built-in console…");
    try {
      const consoleState = await consoleStart();
      const command = flintWingetConsoleCommand(request.wingetId);
      const record = await consoleSubmitCommand({
        command,
      });
      const submitKey = consoleState.shell === "wslBash" ? "\n" : "\r";
      await consoleWrite({ data: `${command}${submitKey}` });
      await consoleWrite({ data: exitMarkerCommand(consoleState.shell) });
      const exitCode = await waitForConsoleExit(record.id);
      if (exitCode === 0) {
        await resolveFromPath("winget-grant", null);
      } else {
        setStatus(
          exitCode === null
            ? "Install did not finish; check the built-in console output."
            : `Install exited with code ${exitCode}; check the built-in console output.`,
        );
      }
    } catch (error) {
      setStatus(describeError(error));
    } finally {
      setBusy(null);
    }
  };

  const presentation = flintCapabilityRequestPresentation(request);
  const selectedCandidate = candidates?.find((candidate) => candidate.executable === selectedPath);

  const handleDeny = async () => {
    releaseFocus();
    setBusy("deny");
    setStatus(null);
    try {
      if (request.requestId) await flintCapabilityResolveReviewed(request, "deny", denyReason.trim());
      else await flintCapabilityDenyAlways(request.command, denyReason.trim());
      onSettled(request);
    } catch (error) {
      setStatus(describeError(error));
    } finally {
      setBusy(null);
    }
  };

  const handleDismiss = async () => {
    releaseFocus();
    setBusy("dismiss");
    setStatus(null);
    try {
      if (request.requestId) await flintCapabilityResolveReviewed(request, "dismiss");
      else await flintCapabilityDismiss(request.command);
      onSettled(request);
    } catch (error) {
      setStatus(describeError(error));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div
      className="fixed bottom-[calc(1.75rem+132px)] left-[calc(var(--app-nav-width)+var(--chat-reflow-left))] right-[var(--chat-reflow-right)] z-[64] flex justify-center px-[clamp(16px,4vw,96px)] transition-[left,right] duration-200 ease-in-out max-[759px]:left-[calc(var(--app-nav-width)+16px+var(--chat-reflow-left))] max-[759px]:right-[var(--chat-reflow-right)] max-[759px]:px-4"
      role="presentation"
    >
      <section
        data-flint-grant-card={request.command}
        data-flint-grant-kind={request.kind}
        className="w-full min-w-[560px] max-w-[760px] rounded-[var(--r-lg)] border bg-[var(--glass-bg-strong)] p-4 shadow-[0_12px_48px_rgba(0,0,0,0.5)] backdrop-blur-[40px] max-[700px]:min-w-0"
        style={{ borderColor: "rgba(var(--mode-accent-rgb), 0.3)" }}
        role="dialog"
        aria-labelledby="flint-grant-title"
      >
        <div className="mb-3 flex items-center gap-3">
          <span className="flex h-9 w-9 items-center justify-center rounded-panel border border-[rgba(201,168,76,0.35)] bg-[rgba(201,168,76,0.1)] text-[var(--accent-gold)]">
            <KeyRound size={16} />
          </span>
          <div className="min-w-0 flex-1">
            <div className="mono text-meta font-semibold uppercase tracking-[1.4px] text-[var(--status-amber)]">
              Approved Program Request
            </div>
            <h2
              id="flint-grant-title"
              className="m-0 break-words text-display font-semibold leading-[1.35] text-[var(--text-primary)]"
            >
              {presentation.message}
            </h2>
          </div>
        </div>

        {request.presentation ? (
          <div className="mb-3 grid gap-1.5 text-body leading-[1.5] text-[var(--text-secondary)]" data-flint-prompt-presentation>
            <p className="m-0"><span className="font-semibold text-[var(--text-primary)]">Language server:</span> {request.presentation.languageServer}</p>
            <p className="m-0"><span className="font-semibold text-[var(--text-primary)]">Purpose:</span> {request.presentation.purpose}</p>
            <p className="m-0"><span className="font-semibold text-[var(--text-primary)]">Project:</span> {request.presentation.project}</p>
            <p className="m-0"><span className="font-semibold text-[var(--text-primary)]">Operation:</span> {request.presentation.operation}</p>
            <p className="m-0" data-flint-permission-scope><span className="font-semibold text-[var(--text-primary)]">Permission scope:</span> {request.presentation.permissionScope}</p>
            <details className="mt-1 rounded-control border border-[var(--glass-border)] px-2 py-1.5" data-flint-technical-details>
              <summary className="cursor-pointer text-meta font-semibold">Technical details</summary>
              <div className="mt-1 grid gap-1 mono text-meta leading-[1.5] text-[var(--text-muted)]">
                <p className="m-0 break-all"><span className="font-semibold">Program alias: </span>{request.command}</p>
                {request.approvedPath && <p className="m-0 break-all" data-flint-grant-approved-path><span className="font-semibold">Approved location: </span>{request.approvedPath}</p>}
                {request.candidatePath && <p className="m-0 break-all" data-flint-reviewed-candidate><span className="font-semibold">Executable: </span>{request.candidatePath}</p>}
                {request.candidateSha256 && <p className="m-0 break-all"><span className="font-semibold">Executable SHA-256: </span>{request.candidateSha256}</p>}
                {(request.presentation.technicalDetails ?? []).map((detail, index) => (
                  <p key={`${detail.label}-${index}`} className="m-0 break-all" data-flint-technical-detail={detail.label}>
                    <span className="font-semibold">{detail.label}: </span>{detail.value}
                  </p>
                ))}
                <p className="m-0 break-words">{request.detail}</p>
              </div>
            </details>
          </div>
        ) : (
          <div className="mb-3 grid gap-1.5 text-body leading-[1.5] text-[var(--text-secondary)]">
            <p className="m-0" data-flint-grant-category>
              <span className="font-semibold text-[var(--text-primary)]">Category:</span> {request.category}
              <span className="ml-3 font-semibold text-[var(--text-primary)]">Risk class:</span> {request.risk}
            </p>
            {request.approvedPath && (
              <p className="m-0 break-all text-ui text-[var(--text-secondary)]" data-flint-grant-approved-path>
                <span className="font-semibold text-[var(--text-primary)]">Approved location:</span>{" "}
                <span className="mono">{request.approvedPath}</span>
              </p>
            )}
            {request.candidatePath && request.candidateSha256 && (
              <p className="m-0 break-all text-ui text-[var(--text-secondary)]" data-flint-reviewed-candidate>
                <span className="font-semibold text-[var(--text-primary)]">Version being reviewed:</span>{" "}
                <span className="mono">{request.candidatePath}</span><br />
                <span className="mono text-meta">SHA-256: {request.candidateSha256}</span>
              </p>
            )}
            <p className="m-0 text-ui text-[var(--text-muted)]">
              {request.detail} Approval records the exact program location and SHA-256 in the Approved Program List.
              A changed or replacement program is never trusted automatically.
            </p>
          </div>
        )}
        {candidates && selectedCandidate && (
          <div className="mb-3 grid gap-2 text-ui text-[var(--text-primary)]" data-flint-preview>
            <label htmlFor="flint-candidate-select" className="font-semibold">Program to approve</label>
            <select
              id="flint-candidate-select"
              value={selectedPath}
              onChange={(event) => setSelectedPath(event.currentTarget.value)}
              disabled={busy !== null}
              className="w-full rounded-panel border border-[var(--border)] bg-[var(--bg-base)] p-2 text-ui"
            >
              {candidates.map((candidate) => (
                <option key={candidate.executable} value={candidate.executable}>{candidate.executable}</option>
              ))}
            </select>
            <p className="m-0 break-all text-meta text-[var(--text-secondary)]">SHA-256: {selectedCandidate.sha256}</p>
            <p className="m-0 text-meta text-[var(--text-muted)]">This is a preview. Approval pins only the selected path and exact fingerprint.</p>
          </div>
        )}

        {status && (
          <p
            data-flint-grant-status
            className="mb-3 rounded-panel border border-[rgba(224,130,48,0.32)] bg-[rgba(224,130,48,0.08)] px-3 py-2 text-ui text-[var(--status-amber)]"
          >
            {status}
          </p>
        )}

        {denyOpen && (
          <textarea
            value={denyReason}
            onChange={(event) => setDenyReason(event.currentTarget.value)}
            placeholder="Why deny this permanently? (shared with the agent on every retry)"
            data-flint-grant-deny-reason
            autoFocus
            className="mb-3 min-h-[64px] w-full resize-none rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.46)] px-3 py-2 text-body text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
        )}

        <div className="flex flex-wrap justify-end gap-2">
          <button
            type="button"
            data-flint-grant-path
            disabled={busy !== null}
            onClick={() => void handlePath()}
            className="rounded-panel border border-[rgba(201,168,76,0.45)] bg-[var(--accent-gold)] px-4 py-2 text-body font-semibold text-[var(--bg-base)] disabled:opacity-60"
          >
            {busy === "path" ? "Checking…" : selectedCandidate ? "Approve selected program" : presentation.approveLabel}
          </button>
          {request.wingetId && (
            <button
              type="button"
              data-flint-grant-winget
              disabled={busy !== null}
              onClick={() => void handleWinget()}
              className="rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-4 py-2 text-body font-semibold text-[var(--text-secondary)] disabled:opacity-60"
            >
              {busy === "winget" ? "Installing…" : "Install via winget"}
            </button>
          )}
          {denyOpen ? (
            <button
              type="button"
              data-flint-grant-deny
              disabled={busy !== null}
              onClick={() => void handleDeny()}
              className="rounded-panel border border-[rgba(217,85,85,0.34)] bg-[rgba(217,85,85,0.08)] px-4 py-2 text-body font-semibold text-[var(--status-red)] disabled:opacity-60"
            >
              {busy === "deny" ? "Recording…" : "Confirm deny always"}
            </button>
          ) : (
            <button
              type="button"
              data-flint-grant-deny-open
              disabled={busy !== null}
              onClick={() => setDenyOpen(true)}
              className="rounded-panel border border-[rgba(217,85,85,0.34)] bg-[rgba(217,85,85,0.08)] px-4 py-2 text-body font-semibold text-[var(--status-red)] disabled:opacity-60"
            >
              Deny always
            </button>
          )}
          <button
            type="button"
            data-flint-grant-dismiss
            disabled={busy !== null}
            onClick={() => void handleDismiss()}
            className="rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-4 py-2 text-body font-semibold text-[var(--text-secondary)] disabled:opacity-60"
          >
            {busy === "dismiss" ? "Closing…" : "Not now"}
          </button>
        </div>
      </section>
    </div>
  );
}
