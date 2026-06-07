import { useEffect, useMemo, useState } from "react";
import { Shield, X } from "lucide-react";
import { ensurePermissionSubscription, usePermissionStore } from "../stores/permissionStore";
import type { PermissionDecision } from "../ipc/permissions";

function actionLabel(actionType: string): string {
  return actionType.replace(/^process:/, "Run ").replace(/[-:]/g, " ");
}

export function PermissionPrompt() {
  const requests = usePermissionStore((state) => state.requests);
  const respondToPermission = usePermissionStore((state) => state.respond);
  const dismiss = usePermissionStore((state) => state.dismiss);
  const [scope, setScope] = useState<Exclude<PermissionDecision, "deny">>("allow");
  const [context, setContext] = useState("");
  const activeRequest = requests[0] ?? null;

  useEffect(() => {
    ensurePermissionSubscription();
  }, []);

  useEffect(() => {
    setScope("allow");
    setContext("");
  }, [activeRequest?.requestId]);

  const label = useMemo(() => (activeRequest ? actionLabel(activeRequest.actionType) : ""), [activeRequest]);

  if (!activeRequest) return null;

  const approve = async () => {
    await respondToPermission(activeRequest.requestId, scope);
  };

  const deny = async () => {
    await respondToPermission(activeRequest.requestId, "deny", context.trim());
  };

  return (
    <div className="fixed bottom-[150px] left-[calc(60px+min(18vw,360px))] right-[min(18vw,360px)] z-[65] flex justify-center max-[759px]:left-[76px] max-[759px]:right-4" role="presentation">
      <section
        data-permission-prompt="true"
        data-permission-action={activeRequest.actionType}
        className="w-full max-w-[760px] rounded-[12px] border border-[rgba(201,168,76,0.36)] bg-[rgba(11,22,38,0.96)] p-4 shadow-[0_18px_52px_rgba(0,0,0,0.5)] backdrop-blur-[30px]"
        role="dialog"
        aria-labelledby="permission-prompt-title"
      >
        <div className="mb-4 flex items-center gap-3">
          <span className="flex h-9 w-9 items-center justify-center rounded-[9px] border border-[rgba(201,168,76,0.35)] bg-[rgba(201,168,76,0.1)] text-[var(--accent-gold)]">
            <Shield size={16} />
          </span>
          <div className="min-w-0 flex-1">
            <div className="mono text-[10px] font-semibold uppercase tracking-[1.4px] text-[var(--accent-gold)]">Permission Required</div>
            <h2 id="permission-prompt-title" className="m-0 truncate text-[16px] font-semibold text-[var(--text-primary)]">
              {label}
            </h2>
          </div>
          <button
            type="button"
            className="flex h-8 w-8 items-center justify-center rounded-[8px] border border-[var(--border)] bg-transparent text-[var(--text-muted)]"
            onClick={() => dismiss(activeRequest.requestId)}
            title="Dismiss"
          >
            <X size={14} />
          </button>
        </div>

        <p className="mb-4 whitespace-pre-wrap text-[12.5px] leading-[1.55] text-[var(--text-secondary)]">{activeRequest.description}</p>

        <div className="mb-4 grid grid-cols-3 gap-2" data-permission-scope="true">
          {(["allow", "session", "standing"] as const).map((option) => (
            <button
              key={option}
              type="button"
              data-permission-scope-option={option}
              data-active={scope === option}
              onClick={() => setScope(option)}
              className="rounded-[8px] border px-3 py-2 text-[11px] font-semibold capitalize"
              style={{
                borderColor: scope === option ? "rgba(201,168,76,0.45)" : "var(--border)",
                color: scope === option ? "var(--accent-gold)" : "var(--text-secondary)",
                background: scope === option ? "rgba(201,168,76,0.1)" : "rgba(20,34,54,0.42)",
              }}
            >
              {option === "allow" ? "Once" : option}
            </button>
          ))}
        </div>

        <textarea
          value={context}
          onChange={(event) => setContext(event.currentTarget.value)}
          placeholder="Optional denial context"
          className="mb-4 min-h-[72px] w-full resize-none rounded-[8px] border border-[var(--border)] bg-[rgba(8,14,24,0.46)] px-3 py-2 text-[12px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
        />

        <div className="flex justify-end gap-2">
          <button
            type="button"
            data-permission-deny
            onClick={() => void deny()}
            className="rounded-[8px] border border-[rgba(217,85,85,0.34)] bg-[rgba(217,85,85,0.08)] px-4 py-2 text-[12px] font-semibold text-[var(--status-red)]"
          >
            Deny
          </button>
          <button
            type="button"
            data-permission-allow
            onClick={() => void approve()}
            className="rounded-[8px] border border-[rgba(201,168,76,0.45)] bg-[var(--accent-gold)] px-4 py-2 text-[12px] font-semibold text-[var(--bg-base)]"
          >
            Allow
          </button>
        </div>
      </section>
    </div>
  );
}
