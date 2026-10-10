import { useDismissableOverlay } from "../../lib/useDismissableOverlay";

/** Which agents a loaded model answers for. */
export type ModelActivationRole = "caveman" | "subagent" | "both";

export const DEFAULT_MODEL_ROLE: ModelActivationRole = "both";

/** The main-agent role is labeled with the user's chosen agent name. */
export const modelRoleOptions = (
  agentName: string,
): Array<{ value: ModelActivationRole; label: string; description: string }> => [
  { value: "caveman", label: agentName, description: "Main chat model with CAVEMAN.md injected as system prompt." },
  { value: "subagent", label: "Sub-agent", description: "Reserved for spawned sub-agent work." },
  { value: "both", label: "Both", description: "Main chat and sub-agents share this model." },
];

/**
 * "Load this model as what?" — the choice every model activation makes.
 *
 * Loading a model has always been a role decision: the main agent, sub-agents,
 * or both. The composer picker asks it, the Local tab asks it, and the Frontier
 * tab used to skip it and silently pick "both" — so the tab named for frontier
 * models was the one place you could not reserve one for sub-agent work. Both
 * panels now open this.
 */
export function ModelRoleDialog({
  modelName,
  options,
  defaultRole,
  busy = false,
  onChoose,
  onCancel,
}: {
  modelName: string;
  options: Array<{ value: ModelActivationRole; label: string; description: string }>;
  defaultRole: ModelActivationRole;
  busy?: boolean;
  onChoose: (role: ModelActivationRole) => void;
  onCancel: () => void;
}) {
  const overlayRef = useDismissableOverlay<HTMLDivElement>(true, onCancel);

  return (
    <div
      ref={overlayRef}
      className="fixed inset-0 z-[120] flex items-center justify-center bg-[rgba(0,0,0,0.55)] backdrop-blur-[2px]"
      data-model-role-dialog={modelName}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="model-role-title"
        style={{ width: 420, maxWidth: "calc(100vw - 32px)" }}
        className="rounded-surface border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-6 shadow-[0_24px_80px_rgba(0,0,0,0.45)]"
      >
        <div id="model-role-title" className="mb-1 text-title font-bold text-[var(--text-primary)]">
          Activate model for
        </div>
        <div className="mono mb-4 text-ui text-[var(--text-muted)]">{modelName}</div>
        <div className="flex flex-col gap-2">
          {options.map((option) => (
            <button
              key={`model-role-${option.value}`}
              type="button"
              disabled={busy}
              data-model-role-option={option.value}
              onClick={() => onChoose(option.value)}
              className="rounded-panel border border-[var(--border)] bg-transparent px-4 py-3 text-left transition hover:bg-[rgba(231,229,224,0.05)] disabled:cursor-not-allowed disabled:opacity-50"
            >
              <div className="flex items-center gap-2">
                <span className="text-subhead font-semibold text-[var(--text-primary)]">{option.label}</span>
                {option.value === defaultRole && (
                  <span className="mono rounded-control bg-[rgba(var(--mode-accent-rgb),0.15)] px-1.5 py-0.5 text-label font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]">
                    Default
                  </span>
                )}
              </div>
              <div className="mono mt-0.5 text-meta text-[var(--text-muted)]">{option.description}</div>
            </button>
          ))}
        </div>
        <div className="mt-4 flex justify-end">
          <button
            type="button"
            onClick={onCancel}
            className="mono rounded-control border border-[var(--border)] bg-transparent px-3 py-1.5 text-ui text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.04)]"
          >
            Cancel
          </button>
        </div>
      </div>
    </div>
  );
}
