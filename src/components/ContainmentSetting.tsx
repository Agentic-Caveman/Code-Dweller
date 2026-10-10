import type { ContainmentState } from "../ipc/containment";

export const CONTAINMENT_SETTING_COPY = {
  title: "Containment",
  sub: "Where external programs run. Separate from workspace isolation, which only decides where work happens.",
  rowLabel: "Restricted execution",
  rowDesc:
    "When on, external programs run under a dedicated restricted Windows account. When off, they run under your normal signed-in Windows account and no sandbox account state is touched.",
  note: "This is not the workspace isolation setting. Isolation decides where work happens; Containment decides which account runs it.",
} as const;

/**
 * The Containment setting control.
 *
 * Containment and workspace isolation are independent, separately selectable
 * controls: `isolateMainAgent` / `isolateMutatingSubagents` live in
 * `WorkspaceIsolationControls`, this component only toggles containment.
 */
export function ContainmentSetting({
  state,
  busy,
  onChange,
}: {
  state: ContainmentState | null;
  busy: boolean;
  onChange: (enabled: boolean) => void;
}) {
  return (
    <div className="mt-3 flex flex-col gap-2">
      <label className="flex items-start justify-between gap-3 text-label text-[var(--text-secondary)]">
        <span>
          <span className="block font-semibold text-[var(--text-primary)]">
            {CONTAINMENT_SETTING_COPY.rowLabel}
          </span>
          <span className="block text-meta text-[var(--text-muted)]">
            {CONTAINMENT_SETTING_COPY.rowDesc}
          </span>
        </span>
        <input
          data-containment-control="restricted-execution"
          type="checkbox"
          checked={state?.enabled ?? false}
          disabled={busy || state === null}
          onChange={(event) => onChange(event.currentTarget.checked)}
        />
      </label>
      <p className="text-meta text-[var(--text-muted)]" data-containment-separation-note>
        {CONTAINMENT_SETTING_COPY.note}
      </p>
    </div>
  );
}
