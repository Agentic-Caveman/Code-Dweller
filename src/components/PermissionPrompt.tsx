import { useEffect, useMemo, useState } from "react";
import { Shield } from "lucide-react";
import { ensurePermissionSubscription, usePermissionStore, type PermissionRequestEvent } from "../stores/permissionStore";
import type { PermissionDecision } from "../ipc/permissions";
import {
  buildPermissionPromptView,
  logPermissionMissingFields,
  permissionAllowDecision,
  permissionDenyContext,
} from "./permissionPromptModel";

export function PermissionPrompt() {
  const requests = usePermissionStore((state) => state.requests);
  const respondToPermission = usePermissionStore((state) => state.respond);
  const activeRequest = requests[0] ?? null;

  useEffect(() => {
    ensurePermissionSubscription();
  }, []);

  if (!activeRequest) return null;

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
  // Electron-parity model: a single "Always allow" checkbox promotes the primary
  // Allow to a persisted (standing) grant; the deny-context field is hidden until
  // "Deny with Context" is clicked.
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

  const approve = async () => {
    await respondToPermission(activeRequest.requestId, permissionAllowDecision(allowDecision));
  };

  const approveSession = async () => {
    await respondToPermission(activeRequest.requestId, permissionAllowDecision("session"));
  };

  const deny = async () => {
    await respondToPermission(activeRequest.requestId, "deny", permissionDenyContext(context));
  };

  return (
    <div
      className="fixed bottom-[calc(1.75rem+132px)] left-[calc(60px+var(--chat-reflow-left))] right-[var(--chat-reflow-right)] z-[65] flex justify-center px-[clamp(16px,4vw,96px)] transition-[left,right] duration-200 ease-in-out max-[759px]:left-[calc(76px+var(--chat-reflow-left))] max-[759px]:right-[var(--chat-reflow-right)] max-[759px]:px-4"
      role="presentation"
    >
      <section
        data-permission-prompt="true"
        data-permission-action={activeRequest.actionType}
        className="w-full min-w-[560px] max-w-[760px] rounded-[var(--r-lg)] border bg-[var(--glass-bg-strong)] p-4 shadow-[0_12px_48px_rgba(0,0,0,0.5)] backdrop-blur-[40px] max-[700px]:min-w-0"
        style={{ borderColor: "rgba(var(--mode-accent-rgb), 0.3)" }}
        role="dialog"
        aria-labelledby="permission-prompt-title"
      >
        <div className="mb-4 flex items-center gap-3">
          <span className="flex h-9 w-9 items-center justify-center rounded-[9px] border border-[rgba(201,168,76,0.35)] bg-[rgba(201,168,76,0.1)] text-[var(--accent-gold)]">
            <Shield size={16} />
          </span>
          <div className="min-w-0 flex-1">
            <div className="mono flex items-center gap-2 text-[10px] font-semibold uppercase tracking-[1.4px] text-[var(--status-amber)]">
              <span>Permission Required</span>
              {queueTotal > 1 && (
                <span data-permission-queue-count className="rounded-[6px] border border-[rgba(224,130,48,0.32)] px-1.5 py-px text-[9px] tracking-[0.6px]">
                  {queuePosition} of {queueTotal}
                </span>
              )}
            </div>
            <h2 id="permission-prompt-title" className="m-0 break-words text-[16px] font-semibold leading-[1.35] text-[var(--text-primary)]">
              {view.title}
            </h2>
          </div>
        </div>

        <div className="mb-4 grid gap-2 text-[12.5px] leading-[1.55]">
          <p data-permission-assessment="true" className="m-0 whitespace-pre-wrap text-[var(--text-secondary)]">
            {view.assessment}
          </p>
          {view.agentIntentAvailable && (
            <p data-permission-agent-intent="true" className="m-0 whitespace-pre-wrap text-[var(--text-secondary)]">
              <span className="font-semibold text-[var(--text-primary)]">Agent&apos;s reason: </span>
              {view.agentIntentText}
            </p>
          )}
        </div>

        <section className="mb-4" data-permission-detail-section="target">
          <div className="mono mb-2 text-[10px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
            Target
          </div>
          <div className="grid gap-1.5 text-[11px] leading-[1.45] text-[var(--text-secondary)]">
            {view.targetDetails.map((entry, index) =>
              entry.pre ? (
                <pre
                  key={`${entry.label}-${index}`}
                  data-permission-detail={entry.label}
                  className="mono m-0 max-h-[96px] overflow-auto whitespace-pre-wrap break-words rounded-[6px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.48)] px-2 py-1.5 text-[10.5px] leading-[1.5] text-[var(--text-secondary)]"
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

        {!activeRequest.persistenceReview && (
          <label
            className="mb-4 flex cursor-pointer items-start gap-2 text-[12px] leading-[1.45] text-[var(--text-secondary)]"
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
              <span className="font-semibold text-[var(--text-primary)]">
                Always allow “{view.title}”?
              </span>
              <span className="block text-[11px] text-[var(--text-muted)]">
                Persisted until revoked in Settings → Permissions.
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
            className="mb-4 min-h-[72px] w-full resize-none rounded-[8px] border border-[var(--border)] bg-[rgba(16,16,18,0.46)] px-3 py-2 text-[12px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
        )}

        <div className="flex flex-wrap justify-end gap-2">
          <button
            type="button"
            data-permission-allow
            onClick={() => void approve()}
            className="rounded-[8px] border border-[rgba(201,168,76,0.45)] bg-[var(--accent-gold)] px-4 py-2 text-[12px] font-semibold text-[var(--bg-base)]"
          >
            Allow
          </button>
          <button
            type="button"
            data-permission-allow-session
            onClick={() => void approveSession()}
            className="rounded-[8px] border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-4 py-2 text-[12px] font-semibold text-[var(--text-secondary)]"
          >
            Allow for Session
          </button>
          <button
            type="button"
            data-permission-deny
            onClick={() => void deny()}
            className="rounded-[8px] border border-[rgba(217,85,85,0.34)] bg-[rgba(217,85,85,0.08)] px-4 py-2 text-[12px] font-semibold text-[var(--status-red)]"
          >
            Deny
          </button>
          {!contextOpen && (
            <button
              type="button"
              data-permission-deny-with-context
              onClick={() => setContextOpen(true)}
              className="rounded-[8px] border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-4 py-2 text-[12px] font-semibold text-[var(--text-secondary)]"
            >
              Deny with Context
            </button>
          )}
        </div>
      </section>
    </div>
  );
}
