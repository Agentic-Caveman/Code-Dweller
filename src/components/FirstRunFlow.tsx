import { useEffect, useState } from "react";
import { Check, FolderOpen, Search, ShieldCheck, UserRound } from "lucide-react";
import { invoke } from "../diagnostics/transitionInstrumentation";
import {
  flintCapabilityInitialize,
  flintCapabilityScan,
} from "../ipc/flint";
import { describeError } from "../lib/describeError";
import { usePreferencesStore } from "../stores/preferencesStore";
import {
  blankProgramChoices,
  buildProgramApprovals,
  choicesFromScan,
  INITIAL_PROGRAMS,
  type ProgramDefinition,
  type ProgramSource,
  withAutomaticProgramChoice,
  withManualProgramChoice,
} from "./firstRunProgramList";

export function FirstRunFlow() {
  const preferences = usePreferencesStore((store) => store.preferences);
  const loaded = usePreferencesStore((store) => store.loaded);
  const loadPreferences = usePreferencesStore((store) => store.loadPreferences);
  const updatePreferences = usePreferencesStore((store) => store.updatePreferences);
  const completeFirstRun = usePreferencesStore((store) => store.completeFirstRun);
  const [agentName, setAgentName] = useState("Agent");
  const [userName, setUserName] = useState("User");
  const [mode, setMode] = useState<ProgramSource | null>(null);
  const [choices, setChoices] = useState(() => blankProgramChoices("automatic"));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [scanStatus, setScanStatus] = useState<string | null>(null);

  useEffect(() => {
    void loadPreferences().catch(() => undefined);
  }, [loadPreferences]);

  useEffect(() => {
    if (!preferences) return;
    setAgentName(preferences.agentName || "Agent");
    setUserName(preferences.userName || "User");
  }, [preferences]);

  if (!loaded || !preferences?.firstRun) return null;

  const saveIdentity = async () => {
    setBusy(true);
    setError(null);
    try {
      await updatePreferences({ agentName, userName });
    } catch (caught) {
      setError(describeError(caught));
    } finally {
      setBusy(false);
    }
  };

  const findPrograms = async () => {
    setBusy(true);
    setError(null);
    setScanStatus("Scanning installed programs…");
    try {
      const found = await flintCapabilityScan();
      setChoices(choicesFromScan(found));
      setMode("automatic");
      const matched = found.filter((entry) => Boolean(entry.executable)).length;
      setScanStatus(`Found ${matched} of ${INITIAL_PROGRAMS.length} programs on PATH.`);
    } catch (caught) {
      const message = describeError(caught);
      setError(message);
      setScanStatus(`Automatic scan failed: ${message}`);
    } finally {
      setBusy(false);
    }
  };

  const chooseProgramsManually = () => {
    setChoices(blankProgramChoices("manual"));
    setMode("manual");
    setError(null);
    setScanStatus("Manual selection enabled. Choose an executable for each program you want Flint to use.");
  };

  const chooseExecutable = async (program: ProgramDefinition) => {
    setBusy(true);
    setError(null);
    try {
      const picked = await invoke<string | string[] | null>("plugin:dialog|open", {
        options: {
          directory: false,
          multiple: false,
          title: `Choose ${program.label} program`,
          defaultPath: choices[program.command]?.executable ?? undefined,
        },
      });
      const executable = Array.isArray(picked) ? picked[0] : picked;
      if (!executable) return;
      setChoices((current) => withManualProgramChoice(current, program.command, executable));
    } catch (caught) {
      setError(describeError(caught));
    } finally {
      setBusy(false);
    }
  };

  const toggleAutomaticChoice = (command: string) => {
    setChoices((current) => {
      const choice = current[command];
      if (!choice?.executable) return current;
      return {
        ...current,
        [command]: { ...choice, selected: !choice.selected },
      };
    });
  };

  const chooseAutomaticCandidate = (command: string, executable: string) => {
    setChoices((current) => withAutomaticProgramChoice(current, command, executable));
  };

  const completeSetup = async () => {
    if (!mode) return;
    setBusy(true);
    setError(null);
    try {
      await flintCapabilityInitialize(buildProgramApprovals(choices));
      await updatePreferences({ agentName, userName });
      await completeFirstRun();
    } catch (caught) {
      setError(describeError(caught));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="fixed inset-0 z-[70] flex items-center justify-center bg-[rgba(10,10,12,0.58)] px-5 backdrop-blur-[10px]">
      <section
        data-first-run-flow="true"
        data-approved-program-list="true"
        data-agent-name={preferences.agentName || "Agent"}
        className="w-full max-w-[920px] overflow-hidden rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(17,17,20,0.94)] shadow-[0_22px_70px_rgba(0,0,0,0.45)]"
      >
        <div className="grid gap-0 md:grid-cols-[280px_minmax(0,1fr)]">
          <div className="border-b border-[var(--glass-border)] bg-[rgba(231,229,224,0.065)] p-5 md:border-b-0 md:border-r">
            <div className="mb-4 flex h-10 w-10 items-center justify-center rounded-panel border border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)]">
              <UserRound size={18} />
            </div>
            <h1 className="m-0 text-display font-semibold text-[var(--text-primary)]">First Run</h1>
            <p className="mt-2 text-body leading-5 text-[var(--text-secondary)]">
              Set the display names used in chat, then choose which installed programs agents may run through Flint.
            </p>
            <div className="mt-5 grid gap-3">
              <label className="grid gap-1.5 text-ui font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                Agent
                <input
                  data-first-run-agent-name-input
                  value={agentName}
                  onChange={(event) => setAgentName(event.currentTarget.value)}
                  className="h-9 rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.76)] px-3 text-subhead normal-case tracking-normal text-[var(--text-primary)] outline-none"
                />
              </label>
              <label className="grid gap-1.5 text-ui font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                User
                <input
                  data-first-run-user-name-input
                  value={userName}
                  onChange={(event) => setUserName(event.currentTarget.value)}
                  className="h-9 rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.76)] px-3 text-subhead normal-case tracking-normal text-[var(--text-primary)] outline-none"
                />
              </label>
              <button
                type="button"
                onClick={() => void saveIdentity()}
                disabled={busy}
                className="inline-flex h-9 items-center justify-center gap-2 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.11)] px-3 text-body font-semibold text-[var(--mode-accent)] disabled:opacity-60"
              >
                <Check size={14} />
                Save Names
              </button>
            </div>
          </div>

          <div className="max-h-[78vh] overflow-y-auto p-5" data-first-run-approved-program-panel>
            <div className="mb-4 flex items-center gap-3">
              <div className="flex h-9 w-9 items-center justify-center rounded-panel border border-[rgba(201,168,76,0.32)] bg-[rgba(201,168,76,0.1)] text-[var(--accent-gold)]">
                <ShieldCheck size={17} />
              </div>
              <div>
                <div className="text-title font-semibold text-[var(--text-primary)]">Approved Program List</div>
                <div className="text-ui font-semibold uppercase tracking-[1.3px] text-[var(--text-muted)]">
                  Flint program access
                </div>
              </div>
            </div>

            <p className="m-0 text-body leading-5 text-[var(--text-secondary)]">
              Flint uses an approved program list to control which installed programs agents are allowed to run. Instead
              of searching your computer freely, agents use only the specific programs and locations you approve.
            </p>

            <div className="mt-4 flex flex-wrap gap-2">
              <button
                type="button"
                data-first-run-program-scan
                onClick={() => void findPrograms()}
                disabled={busy}
                className="inline-flex h-9 items-center justify-center gap-2 rounded-panel border border-[rgba(79,157,217,0.3)] bg-[rgba(79,157,217,0.11)] px-3 text-body font-semibold text-[var(--accent-blue)] disabled:opacity-60"
              >
                <Search size={14} />
                Find programs automatically
              </button>
              <button
                type="button"
                data-first-run-program-manual
                onClick={chooseProgramsManually}
                disabled={busy}
                className="inline-flex h-9 items-center justify-center gap-2 rounded-panel border border-[rgba(201,168,76,0.3)] bg-[rgba(201,168,76,0.09)] px-3 text-body font-semibold text-[var(--accent-gold)] disabled:opacity-60"
              >
                Choose programs manually
              </button>
            </div>

            {scanStatus && (
              <p
                className="mt-2 mb-0 text-ui text-[var(--text-secondary)]"
                data-first-run-program-scan-status
              >
                {scanStatus}
              </p>
            )}

            <div className="mt-4 grid gap-2" data-first-run-program-list>
              {INITIAL_PROGRAMS.map((program) => {
                const choice = choices[program.command];
                const found = Boolean(choice?.executable);
                return (
                  <div
                    key={program.command}
                    data-first-run-program={program.command}
                    className="grid gap-2 rounded-panel border border-[var(--border)] bg-[rgba(231,229,224,0.045)] px-3 py-2.5 sm:grid-cols-[110px_minmax(0,1fr)_auto] sm:items-center"
                  >
                    <div>
                      <div className="text-body font-semibold text-[var(--text-primary)]">{program.label}</div>
                      <div className="mono text-meta text-[var(--text-muted)]">{program.command}</div>
                    </div>
                    <div className="flex min-w-0 items-center gap-2">
                      <button
                        type="button"
                        onClick={() => void chooseExecutable(program)}
                        disabled={busy || mode === null}
                        title={`Choose ${program.label} executable`}
                        aria-label={`Choose ${program.label} executable`}
                        data-first-run-program-browse={program.command}
                        className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.42)] text-[var(--text-secondary)] disabled:opacity-40"
                      >
                        <FolderOpen size={14} />
                      </button>
                      {mode === "automatic" && (choice?.candidates?.length ?? 0) > 1 ? (
                        <select
                          value={choice?.executable ?? ""}
                          onChange={(event) => chooseAutomaticCandidate(program.command, event.currentTarget.value)}
                          disabled={busy}
                          data-first-run-program-candidate={program.command}
                          className="min-w-0 flex-1 rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.76)] px-2 py-1.5 mono text-meta text-[var(--text-secondary)] outline-none"
                        >
                          {(choice.candidates ?? []).map((candidate) => (
                            <option key={candidate} value={candidate}>{candidate}</option>
                          ))}
                        </select>
                      ) : (
                        <div
                          className="min-w-0 flex-1 break-all text-ui text-[var(--text-secondary)]"
                          data-first-run-program-path={program.command}
                        >
                          {mode === null
                            ? "Not checked yet"
                            : choice?.executable ?? "Not found / not configured"}
                        </div>
                      )}
                    </div>
                    {found ? (
                      <label className="flex items-center gap-2 text-ui font-semibold text-[var(--text-secondary)]">
                        <input
                          type="checkbox"
                          checked={choice.selected}
                          onChange={() => toggleAutomaticChoice(program.command)}
                          data-first-run-program-selected={program.command}
                        />
                        Use
                      </label>
                    ) : (
                      <span className="text-meta font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
                        {mode === "automatic" ? (found ? "Found" : "Not found") : ""}
                      </span>
                    )}
                  </div>
                );
              })}
            </div>

            {error && (
              <p className="mt-3 rounded-panel border border-[rgba(217,85,85,0.32)] bg-[rgba(217,85,85,0.08)] px-3 py-2 text-ui text-[var(--status-red)]">
                {error}
              </p>
            )}

            <div className="mt-4 rounded-panel border border-[rgba(201,168,76,0.24)] bg-[rgba(201,168,76,0.06)] p-3 text-ui leading-5 text-[var(--text-secondary)]">
              If an approved program is later removed, moved, or changed, Code Dweller will ask you before allowing
              agents to use the new version or location.
            </div>

            {mode && (
              <div className="mt-4 flex justify-end">
                <button
                  type="button"
                  data-first-run-program-confirm
                  onClick={() => void completeSetup()}
                  disabled={busy}
                  className="inline-flex h-9 items-center justify-center gap-2 rounded-panel border border-[rgba(201,168,76,0.45)] bg-[var(--accent-gold)] px-4 text-body font-semibold text-[var(--bg-base)] disabled:opacity-60"
                >
                  <Check size={14} />
                  {busy ? "Saving…" : "Use these programs"}
                </button>
              </div>
            )}
          </div>
        </div>
      </section>
    </div>
  );
}
