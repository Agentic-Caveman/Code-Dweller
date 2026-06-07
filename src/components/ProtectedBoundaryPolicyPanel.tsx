import { useEffect, useState } from "react";
import { Lock, ShieldAlert, Trash2 } from "lucide-react";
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

const SELECT_CLASS =
  "rounded-[8px] border border-[var(--border)] bg-[rgba(20,34,54,0.42)] px-2 py-1 text-[12px] font-semibold text-[var(--text-primary)] outline-none focus:border-[var(--accent-blue)]";

function PolicySelect({
  value,
  options,
  onChange,
  testIdValue,
}: {
  value: ProtectedPolicy;
  options: ProtectedPolicyOption[];
  onChange: (next: ProtectedPolicy) => void;
  testIdValue: string;
}) {
  return (
    <select
      className={SELECT_CLASS}
      data-protected-policy-select={testIdValue}
      value={value}
      onChange={(event) => onChange(event.target.value as ProtectedPolicy)}
    >
      {options.map((option) => (
        <option key={option.value} value={option.value}>
          {option.label}
        </option>
      ))}
    </select>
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
    void protectedPolicyGetState().then((next) => {
      if (active) setState(next);
    });
    return () => {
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
      className="mt-3 rounded-[10px] border border-[rgba(219,123,58,0.22)] bg-[rgba(219,123,58,0.05)] p-3"
    >
      <div className="mb-1 flex items-center gap-2">
        <ShieldAlert size={13} className="text-[var(--accent-orange,#db7b3a)]" />
        <span className="mono text-[10px] font-semibold uppercase tracking-[1.3px] text-[var(--accent-orange,#db7b3a)]">
          Protected Boundary Policy
        </span>
      </div>
      <p className="mb-3 text-[11px] text-[var(--text-muted)]">
        Applies in every mode, including Autonomous and FAFO. Read only allows read/list/search and
        prompts for any change.
      </p>

      <div className="flex flex-col gap-2">
        {state.builtins.map((boundary) => (
          <div
            key={boundary.key}
            data-protected-builtin={boundary.key}
            className="flex items-center justify-between gap-3 rounded-[8px] border border-[var(--border)] bg-[rgba(20,34,54,0.42)] px-3 py-2"
          >
            <span className="text-[12px] font-semibold text-[var(--text-primary)]">
              {boundary.label}
            </span>
            <PolicySelect
              value={boundary.policy}
              options={state.states}
              onChange={(policy) => void setBuiltin(boundary.key, policy)}
              testIdValue={boundary.key}
            />
          </div>
        ))}
      </div>

      <div className="mt-3 flex items-center gap-2 text-[11px] font-semibold text-[var(--text-muted)]">
        <Lock size={11} />
        <span>
          Permission, classifier and gate authority stay hard-denied and cannot be configured here.
        </span>
      </div>

      <div className="mt-4">
        <div className="mb-2 text-[11px] font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
          Custom protected files &amp; folders
        </div>
        <div className="flex flex-col gap-2">
          {state.custom.map((entry) => (
            <div
              key={entry.id}
              data-protected-custom={entry.id}
              className="flex items-center justify-between gap-2 rounded-[8px] border border-[var(--border)] bg-[rgba(20,34,54,0.42)] px-3 py-2"
            >
              <div className="flex min-w-0 flex-col">
                <span className="truncate text-[12px] font-semibold text-[var(--text-primary)]">
                  {entry.path}
                </span>
                <span className="text-[10px] uppercase tracking-[1px] text-[var(--text-muted)]">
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
                  className="rounded-[6px] border border-[var(--border)] p-1 text-[var(--text-muted)] hover:text-[var(--accent-red,#e05260)]"
                >
                  <Trash2 size={13} />
                </button>
              </div>
            </div>
          ))}
        </div>

        <div className="mt-2 flex flex-wrap items-center gap-2">
          <input
            type="text"
            value={draftPath}
            placeholder="Path to file or folder"
            data-protected-custom-path-input
            onChange={(event) => setDraftPath(event.target.value)}
            className="min-w-[220px] flex-1 rounded-[8px] border border-[var(--border)] bg-[rgba(20,34,54,0.42)] px-3 py-1.5 text-[12px] text-[var(--text-primary)] outline-none focus:border-[var(--accent-blue)]"
          />
          <select
            className={SELECT_CLASS}
            value={draftKind}
            data-protected-custom-kind-input
            onChange={(event) => setDraftKind(event.target.value as ProtectedCustomKind)}
          >
            <option value="folder">Folder</option>
            <option value="file">File</option>
          </select>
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
            className="rounded-[8px] border border-[var(--accent-blue)] px-3 py-1.5 text-[12px] font-semibold text-[var(--accent-blue)] disabled:opacity-40"
          >
            Add
          </button>
        </div>
      </div>
    </div>
  );
}
