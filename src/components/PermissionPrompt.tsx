import { useEffect, useMemo, useState } from "react";
import { AlertTriangle, Shield } from "lucide-react";
import {
  ensurePermissionSubscription,
  permissionRequestsForSession,
  usePermissionStore,
  type PermissionRequestEvent,
} from "../stores/permissionStore";
import { useChatHistoryStoreForSurface } from "../stores/chatHistoryContext";
import type { PermissionDecision } from "../ipc/permissions";
import { releaseOverlayFocus } from "../lib/overlayFocus";
import {
  buildPermissionPromptView,
  logPermissionMissingFields,
  permissionAllowDecision,
  permissionDenyContext,
} from "./permissionPromptModel";

export function PermissionPrompt() {
  const chatStore = useChatHistoryStoreForSurface();
  const sessionId = chatStore((state) => state.sessionId);
  const requests = usePermissionStore((state) => permissionRequestsForSession(state, sessionId));
  const respondToPermission = usePermissionStore((state) => state.respond);
  const activeRequest = requests[0] ?? null;

  useEffect(() => {
    void ensurePermissionSubscription(sessionId);
  }, [sessionId]);

  if (!sessionId || !activeRequest) return null;

  return (
    <PermissionPromptCard
      activeRequest={activeRequest}
      respondToPermission={respondToPermission}
      queuePosition={1}
      queueTotal={requests.length}
    />
  );
}

export function PermissionPromptCard({
  activeRequest,
  respondToPermission,
  queuePosition = 1,
  queueTotal = 1,
}: {
  activeRequest: PermissionRequestEvent;
  respondToPermission: (requestId: string, decision: PermissionDecision, context?: string) => Promise<void>;
  queuePosition?: number;
  queueTotal?: number;
}) {
  // The three approval scopes are explicit: Allow is one call, Always Allow for
  // This Session lasts until the app closes, and the checkbox promotes the
  // primary button to a permanent global Standing Permission. The deny-context
  // field is hidden until "Deny with Context" is clicked.
  const [standingChecked, setStandingChecked] = useState(false);
  const [contextOpen, setContextOpen] = useState(false);
  const [context, setContext] = useState("");

  useEffect(() => {
    setStandingChecked(false);
    setContextOpen(false);
    setContext("");
  }, [activeRequest?.requestId]);

  const view = useMemo(
    () => (activeRequest ? buildPermissionPromptView(activeRequest) : null),
    [activeRequest],
  );
  const missingFieldSignature = view?.missingFields.join("|") ?? "";

  useEffect(() => {
    if (view && view.missingFields.length > 0) {
      logPermissionMissingFields(view.missingFields);
    }
  }, [activeRequest?.requestId, missingFieldSignature, view]);

  if (!view) return null;

  const allowDecision: Exclude<PermissionDecision, "deny"> = standingChecked ? "standing" : "allow";

  // A run_command standing grant is scoped by the backend to one exact command
  // in one exact folder, so naming the capability here would promise far more
  // than the checkbox delivers. Say what is actually being trusted.
  const { label, command, cwd } = view.standing;
  const standingScope =
    view.presentation
      ? {
          headline: `Always allow ${view.presentation.languageServer} for ${view.presentation.operation} in ${view.presentation.project}`,
          covers: "Allows this exact, reviewed server launch for this project",
        }
      : command && cwd
      ? {
          headline: `Always allow "${command}" in ${cwd}`,
          covers: "Allows this exact command in this exact folder",
        }
      : command
        ? {
            headline: `Always allow "${command}"`,
            covers: "Allows this exact command",
          }
        : label
          ? {
              headline: `Add "${label}" to global Standing Permissions`,
              covers: "Allows this capability",
            }
          : {
              headline: "Add this permission to global Standing Permissions",
              covers: "Allows this permission",
            };

  // Blur before the card unmounts: removing a focused element from the DOM
  // makes the browser reassign focus itself (typically to <body>), which
  // commonly drags the page's scroll position along with it. Blurring first,
  // while the element is still attached, releases focus without triggering
  // that implicit scroll.
  const releaseFocus = () => {
    releaseOverlayFocus("[data-permission-prompt]");
  };

  const respondWithoutStealingScroll = async (decision: PermissionDecision, contextNote?: string) => {
    // The timeline already owns bottom-follow and user reading position. A
    // delayed modal-level scroll restore races resumed tool results, pulling
    // the conversation back to its pre-approval position after a valid scroll.
    // Only release DOM focus before dismissing the prompt; never move a chat
    // surface from here (including a different mounted worker surface).
    releaseFocus();
    await respondToPermission(activeRequest.requestId, decision, contextNote);
  };

  const approve = async () => {
    await respondWithoutStealingScroll(permissionAllowDecision(allowDecision));
  };

  const approveSession = async () => {
    await respondWithoutStealingScroll(permissionAllowDecision("session"));
  };

  const deny = async () => {
    await respondWithoutStealingScroll("deny", permissionDenyContext(context));
  };

  return (
    <div
      className="absolute bottom-[calc(1.75rem+132px)] left-[var(--chat-reflow-left)] right-[var(--chat-reflow-right)] z-[65] flex justify-center px-[clamp(12px,3vw,48px)] transition-[left,right] duration-200 ease-in-out"
      role="presentation"
    >
      {/* A protected/unresolved request carries the warning colour on the card
          itself, so it reads as different from an ordinary prompt before any of
          the copy is read. */}
      <section
        data-permission-prompt="true"
        data-permission-session-id={activeRequest.sessionId}
        data-permission-action={activeRequest.actionType}
        data-permission-protected={view.warning ? "true" : undefined}
        className="w-full min-w-0 max-w-[760px] rounded-[var(--r-lg)] border bg-[var(--glass-bg-strong)] p-4 shadow-[0_12px_48px_rgba(0,0,0,0.5)] backdrop-blur-[40px]"
        style={{ borderColor: view.warning ? "rgba(217,85,85,0.55)" : "rgba(var(--mode-accent-rgb), 0.3)" }}
        role="dialog"
        aria-labelledby="permission-prompt-title"
      >
        <div className="mb-4 flex items-center gap-3">
          <span className="flex h-9 w-9 items-center justify-center rounded-panel border border-[rgba(201,168,76,0.35)] bg-[rgba(201,168,76,0.1)] text-[var(--accent-gold)]">
            <Shield size={16} />
          </span>
          <div className="min-w-0 flex-1">
            <div className="mono flex items-center gap-2 text-meta font-semibold uppercase tracking-[1.4px] text-[var(--status-amber)]">
              <span>Permission Required</span>
              {queueTotal > 1 && (
                <span data-permission-queue-count className="rounded-control border border-[rgba(224,130,48,0.32)] px-1.5 py-px text-label tracking-[0.6px]">
                  {queuePosition} of {queueTotal}
                </span>
              )}
            </div>
            <h2
              id="permission-prompt-title"
              data-permission-action-title="true"
              className="m-0 break-words text-display font-semibold leading-[1.35] text-[var(--text-primary)]"
            >
              {view.title}
            </h2>
          </div>
        </div>

        {view.presentation && (
          <section className="mb-4 grid gap-1 text-body leading-[1.5] text-[var(--text-secondary)]" data-permission-presentation>
            <p className="m-0" data-permission-presentation-server>
              <span className="font-semibold text-[var(--text-primary)]">Language server:</span> {view.presentation.languageServer}
            </p>
            <p className="m-0" data-permission-presentation-purpose>
              <span className="font-semibold text-[var(--text-primary)]">Purpose:</span> {view.presentation.purpose}
            </p>
            <p className="m-0" data-permission-presentation-project>
              <span className="font-semibold text-[var(--text-primary)]">Project:</span> {view.presentation.project}
            </p>
            <p className="m-0" data-permission-presentation-operation>
              <span className="font-semibold text-[var(--text-primary)]">Operation:</span> {view.presentation.operation}
            </p>
            <p className="m-0" data-permission-presentation-scope>
              <span className="font-semibold text-[var(--text-primary)]">Permission scope:</span> {view.presentation.permissionScope}
            </p>
          </section>
        )}

        {view.targetDetails.length > 0 && (
          <section className="mb-4" data-permission-detail-section="target">
            <div className="mono grid gap-1 text-meta leading-[1.5] text-[var(--text-muted)]">
              {view.targetDetails.map((entry, index) =>
                entry.pre ? (
                  <pre
                    key={`${entry.label}-${index}`}
                    data-permission-detail={entry.label}
                    className="m-0 max-h-[96px] overflow-auto whitespace-pre-wrap break-words rounded-control border border-[var(--glass-border)] bg-[rgba(16,16,18,0.48)] px-2 py-1.5 leading-[1.5]"
                  >
                    {entry.value}
                  </pre>
                ) : (
                  <p key={`${entry.label}-${index}`} data-permission-detail={entry.label} className="m-0 break-words">
                    {entry.value}
                  </p>
                ),
              )}
            </div>
          </section>
        )}

        {view.technicalDetails.length > 0 && (
          <details className="mb-4 rounded-panel border border-[var(--glass-border)] px-3 py-2" data-permission-technical-details>
            <summary className="cursor-pointer text-meta font-semibold text-[var(--text-secondary)]">Technical details</summary>
            <div className="mt-2 grid gap-1 mono text-meta leading-[1.5] text-[var(--text-muted)]">
              {view.technicalDetails.map((entry, index) =>
                entry.pre ? (
                  <pre
                    key={`${entry.label}-${index}`}
                    data-permission-technical-detail={entry.label}
                    className="m-0 max-h-[160px] overflow-auto whitespace-pre-wrap break-words rounded-control border border-[var(--glass-border)] bg-[rgba(16,16,18,0.48)] px-2 py-1.5 leading-[1.5]"
                  >
                    <span className="font-semibold">{entry.label}: </span>{entry.value}
                  </pre>
                ) : (
                  <p key={`${entry.label}-${index}`} data-permission-technical-detail={entry.label} className="m-0 break-all">
                    <span className="font-semibold">{entry.label}: </span>{entry.value}
                  </p>
                ),
              )}
            </div>
          </details>
        )}

        {view.agentIntentAvailable && (
          <p
            data-permission-agent-intent="true"
            className="mb-4 m-0 whitespace-pre-wrap text-body leading-[1.55] text-[var(--text-secondary)]"
          >
            <span className="font-semibold text-[var(--text-primary)]">Agent&apos;s reason: </span>
            {view.agentIntentText}
          </p>
        )}

        {/* Exceptional only. An ordinary request has no warning at all, so the
            presence of this block is itself the signal — it must never be
            possible for the agent's own explanation above to outweigh it. */}
        {view.warning && (
          <section
            data-permission-warning="true"
            className="mb-4 flex items-start gap-2.5 rounded-panel border border-[rgba(217,85,85,0.55)] bg-[rgba(217,85,85,0.12)] px-3 py-2.5"
          >
            <span className="mt-0.5 shrink-0 text-[var(--status-red)]">
              <AlertTriangle size={16} />
            </span>
            <div className="min-w-0">
              <div
                data-permission-warning-title="true"
                className="text-body font-semibold leading-[1.4] text-[var(--status-red)]"
              >
                {view.warning.title}
              </div>
              <div
                data-permission-warning-body="true"
                className="mt-0.5 whitespace-pre-wrap break-words text-ui leading-[1.5] text-[var(--text-secondary)]"
              >
                {view.warning.body}
              </div>
            </div>
          </section>
        )}

        {!activeRequest.persistenceReview && activeRequest.grantScopeCeiling !== "session" && (
          <label
            className="mb-4 flex cursor-pointer items-start gap-2 text-body leading-[1.45] text-[var(--text-secondary)]"
            data-permission-standing-toggle="true"
          >
            <input
              type="checkbox"
              data-permission-standing-checkbox
              checked={standingChecked}
              onChange={(event) => setStandingChecked(event.currentTarget.checked)}
              className="mt-0.5"
            />
            <span>
              <span data-permission-standing-scope="true" className="font-semibold text-[var(--text-primary)]">
                {standingScope.headline}
              </span>
              <span className="block text-ui text-[var(--text-muted)]">
                Permanent and app-wide. {standingScope.covers} for the main agent and all subagents in
                every session, including after Code Dweller restarts. Remove it in Settings &rarr;
                Permissions under Standing Permissions.
              </span>
            </span>
          </label>
        )}

        {contextOpen && (
          <textarea
            value={context}
            onChange={(event) => setContext(event.currentTarget.value)}
            placeholder="Why are you denying this? (optional, shared with the model)"
            data-permission-deny-context
            autoFocus
            className="mb-4 min-h-[72px] w-full resize-none rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.46)] px-3 py-2 text-body text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
        )}

        <div className="flex flex-wrap justify-end gap-2">
          <button
            type="button"
            data-permission-allow
            onClick={() => void approve()}
            title={standingChecked ? "Add a permanent global Standing Permission and allow this call" : "Allow this call once"}
            className="rounded-panel border border-[rgba(201,168,76,0.45)] bg-[var(--accent-gold)] px-4 py-2 text-body font-semibold text-[var(--bg-base)]"
          >
            {standingChecked ? "Add Standing Permission & Allow" : "Allow"}
          </button>
          {activeRequest.sessionId && <button
            type="button"
            data-permission-allow-session
            onClick={() => void approveSession()}
            title="Allow this capability for this session until Code Dweller closes"
            className="rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-4 py-2 text-body font-semibold text-[var(--text-secondary)]"
          >
            Always Allow for This Session
          </button>}
          <button
            type="button"
            data-permission-deny
            onClick={() => void deny()}
            className="rounded-panel border border-[rgba(217,85,85,0.34)] bg-[rgba(217,85,85,0.08)] px-4 py-2 text-body font-semibold text-[var(--status-red)]"
          >
            Deny
          </button>
          {!contextOpen && (
            <button
              type="button"
              data-permission-deny-with-context
              onClick={() => setContextOpen(true)}
              className="rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-4 py-2 text-body font-semibold text-[var(--text-secondary)]"
            >
              Deny with Context
            </button>
          )}
        </div>
      </section>
    </div>
  );
}
