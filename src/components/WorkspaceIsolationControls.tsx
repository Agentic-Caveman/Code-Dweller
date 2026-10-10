export interface WorkspaceIsolationPolicyView {
  isolateMainAgent: boolean;
  isolateMutatingSubagents: boolean;
}

export function WorkspaceIsolationControls({
  policy,
  busy,
  bound,
  onChange,
}: {
  policy: WorkspaceIsolationPolicyView;
  busy: boolean;
  bound: boolean;
  onChange: (
    field: "isolateMainAgent" | "isolateMutatingSubagents",
    value: boolean,
  ) => void;
}) {
  return (
    <div className="mt-3 flex flex-col gap-2">
      <label className="flex items-start justify-between gap-3 text-label text-[var(--text-secondary)]">
        <span>
          <span className="block font-semibold text-[var(--text-primary)]">Isolate Main Agent</span>
          <span className="block text-meta text-[var(--text-muted)]">
            When on, Main works in a private workspace. Your project stays unchanged until you apply Main&apos;s changes.
          </span>
        </span>
        <input
          data-workspace-control="isolate-main"
          type="checkbox"
          checked={policy.isolateMainAgent}
          disabled={busy || bound}
          onChange={(event) => onChange("isolateMainAgent", event.currentTarget.checked)}
        />
      </label>
      <label className="flex items-start justify-between gap-3 text-label text-[var(--text-secondary)]">
        <span>
          <span className="block font-semibold text-[var(--text-primary)]">Isolate subagents that edit files</span>
          <span className="block text-meta text-[var(--text-muted)]">
            When on, each file-changing subagent works separately. Its changes stay separate until you or Main accepts them.
          </span>
        </span>
        <input
          data-workspace-control="isolate-subagents"
          type="checkbox"
          checked={policy.isolateMutatingSubagents}
          disabled={busy || bound}
          onChange={(event) => onChange("isolateMutatingSubagents", event.currentTarget.checked)}
        />
      </label>
    </div>
  );
}
