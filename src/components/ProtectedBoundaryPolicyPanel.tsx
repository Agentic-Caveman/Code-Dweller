import { useEffect, useState } from "react";
import { ShieldAlert, Trash2 } from "lucide-react";
import {
  protectedPolicyGetState,
  protectedPolicySetBuiltin,
  protectedPolicySetCustomEntries,
  type ProtectedCustomEntry,
  type ProtectedCustomKind,
  type ProtectedPolicy,
  type ProtectedPolicyOption,
  type ProtectedPolicyStateView,
} from "../ipc/permissions";
import { Dropdown } from "./ui/Dropdown";

function PolicySelect({
  value,
  options,
  onChange,
  testIdValue,
  className,
}: {
  value: ProtectedPolicy;
  options: ProtectedPolicyOption[];
  onChange: (next: ProtectedPolicy) => void;
  testIdValue: string;
  className?: string;
}) {
  return (
    <div data-protected-policy-select={testIdValue}>
      <Dropdown
        className={className}
        triggerClassName="rounded-panel px-2 py-1 text-body"
        value={value}
        onChange={(next) => onChange(next as ProtectedPolicy)}
        options={options}
      />
    </div>
  );
}

function newId(): string {
  const cryptoRef = (globalThis as { crypto?: { randomUUID?: () => string } }).crypto;
  if (cryptoRef?.randomUUID) return cryptoRef.randomUUID();
  return `entry-${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

export function ProtectedBoundaryPolicyPanel() {
  const [state, setState] = useState<ProtectedPolicyStateView | null>(null);
  const [draftPath, setDraftPath] = useState("");
  const [draftKind, setDraftKind] = useState<ProtectedCustomKind>("folder");
  const [draftPolicy, setDraftPolicy] = useState<ProtectedPolicy>("prompt");

  useEffect(() => {
    let active = true;
    const id = setTimeout(() => {
      void protectedPolicyGetState().then((next) => {
        if (active) setState(next);
      });
    }, 0);
    return () => {
      clearTimeout(id);
      active = false;
    };
  }, []);

  if (!state) return null;

  const setBuiltin = async (key: string, policy: ProtectedPolicy) => {
    // Optimistic update so the select reflects the choice immediately.
    setState((prev) =>
      prev
        ? { ...prev, builtins: prev.builtins.map((b) => (b.key === key ? { ...b, policy } : b)) }
        : prev,
    );
    setState(await protectedPolicySetBuiltin(key, policy));
  };

  const locations = state.builtins.filter((boundary) => boundary.kind === "protected_location");
  const actions = state.builtins.filter((boundary) => boundary.kind === "protected_action");
  const optionsFor = (values: ProtectedPolicy[]) =>
    state.states.filter((option) => values.includes(option.value));

  const renderBoundary = (boundary: ProtectedPolicyStateView["builtins"][number]) => (
    <div
      key={boundary.key}
      data-protected-builtin={boundary.key}
      title={boundary.description}
      className="flex items-center justify-between gap-3 rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-3 py-2"
    >
      <span className="text-body font-semibold text-[var(--text-primary)]">{boundary.label}</span>
      <PolicySelect
        value={boundary.policy}
        options={optionsFor(boundary.validPolicies)}
        onChange={(policy) => void setBuiltin(boundary.key, policy)}
        testIdValue={boundary.key}
      />
    </div>
  );

  const commitCustom = async (entries: ProtectedCustomEntry[]) => {
    setState(await protectedPolicySetCustomEntries(entries));
  };

  const updateCustom = async (id: string, policy: ProtectedPolicy) => {
    await commitCustom(state.custom.map((entry) => (entry.id === id ? { ...entry, policy } : entry)));
  };

  const removeCustom = async (id: string) => {
    await commitCustom(state.custom.filter((entry) => entry.id !== id));
  };

  const addCustom = async () => {
    const path = draftPath.trim();
    if (!path) return;
    await commitCustom([
      ...state.custom,
      { id: newId(), path, kind: draftKind, policy: draftPolicy },
    ]);
    setDraftPath("");
    setDraftKind("folder");
    setDraftPolicy("prompt");
  };

  return (
    <div
      data-protected-policy-panel="true"
      className="mt-3 rounded-surface border border-[rgba(219,123,58,0.22)] bg-[rgba(219,123,58,0.05)] p-3"
    >
      <div className="mb-1 flex items-center gap-2">
        <ShieldAlert size={13} className="text-[var(--accent-orange,#db7b3a)]" />
        <span className="mono text-meta font-semibold uppercase tracking-[1.3px] text-[var(--accent-orange,#db7b3a)]">
          Protected locations &amp; actions
        </span>
      </div>
      <p className="mb-3 text-ui text-[var(--text-muted)]">
        Applies in every mode, including Autonomous and FAFO. Protected locations can be read only;
        protected actions use allow, prompt, or deny.
      </p>

      <div className="mb-2 text-ui font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
        Protected locations
      </div>
      <div className="grid grid-cols-2 gap-2">
        {locations.map(renderBoundary)}
      </div>

      <div className="mb-2 mt-4 text-ui font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
        Protected actions
      </div>
      <div className="grid grid-cols-2 gap-2">
        {actions.map(renderBoundary)}
      </div>

      {/* Custom protected files & folders, in two columns to avoid empty space. */}
      <div className="mt-4">
        <div className="mb-2 text-ui font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
          Custom protected files &amp; folders
        </div>
        {state.custom.length > 0 && (
          <div className="grid grid-cols-2 gap-2">
            {state.custom.map((entry) => (
              <div
                key={entry.id}
                data-protected-custom={entry.id}
                className="flex items-center justify-between gap-2 rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-3 py-2"
              >
                <div className="flex min-w-0 flex-col">
                  <span className="truncate text-body font-semibold text-[var(--text-primary)]">
                    {entry.path}
                  </span>
                  <span className="text-meta uppercase tracking-[1px] text-[var(--text-muted)]">
                    {entry.kind}
                  </span>
                </div>
                <div className="flex items-center gap-2">
                  <PolicySelect
                    value={entry.policy}
                    options={state.states}
                    onChange={(policy) => void updateCustom(entry.id, policy)}
                    testIdValue={`custom-${entry.id}`}
                  />
                  <button
                    type="button"
                    aria-label="Remove entry"
                    data-protected-custom-remove={entry.id}
                    onClick={() => void removeCustom(entry.id)}
                    className="rounded-control border border-[var(--border)] p-1 text-[var(--text-muted)] hover:text-[var(--accent-red,#e05260)]"
                  >
                    <Trash2 size={13} />
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}

        {/* Add row, constrained to half width so it does not stretch. */}
        <div className="mt-2 flex w-1/2 items-center gap-2 pr-1">
          <input
            type="text"
            value={draftPath}
            placeholder="Path to file or folder"
            data-protected-custom-path-input
            onChange={(event) => setDraftPath(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void addCustom();
            }}
            className="min-w-0 flex-1 rounded-panel border border-[var(--border)] bg-[#1e1e22] px-3 py-1.5 text-body text-[var(--text-primary)] outline-none focus:border-[var(--accent-blue)]"
          />
          <div data-protected-custom-kind-input={draftKind}>
            <Dropdown
              triggerClassName="rounded-panel px-2 py-1 text-body"
              value={draftKind}
              onChange={(value) => setDraftKind(value as ProtectedCustomKind)}
              options={[
                { value: "folder", label: "Folder" },
                { value: "file", label: "File" },
              ]}
            />
          </div>
          <PolicySelect
            value={draftPolicy}
            options={state.states}
            onChange={setDraftPolicy}
            testIdValue="custom-draft"
          />
          <button
            type="button"
            data-protected-custom-add
            onClick={() => void addCustom()}
            disabled={draftPath.trim() === ""}
            className="rounded-panel border border-[var(--accent-blue)] px-3 py-1.5 text-body font-semibold text-[var(--accent-blue)] disabled:opacity-40"
          >
            Add
          </button>
        </div>
      </div>
    </div>
  );
}
