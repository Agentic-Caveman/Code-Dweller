import { useEffect, useState } from "react";
import { ArrowLeft, ArrowRight, Boxes, Check, ChevronRight, Code2, FolderOpen, Info, Layers3, LoaderCircle, Rocket, ScanSearch, ShieldCheck } from "lucide-react";
import { invoke } from "../diagnostics/transitionInstrumentation";
import { flintCapabilityInitialize, flintCapabilityScan } from "../ipc/flint";
import { describeError } from "../lib/describeError";
import { usePreferencesStore } from "../stores/preferencesStore";
import {
  blankProgramChoices, buildProgramApprovals, choicesFromScan, INITIAL_PROGRAMS,
  type ProgramDefinition, type ProgramSource, withAutomaticProgramChoice, withManualProgramChoice,
  withProgramApprovalSelection,
} from "./firstRunProgramList";
import "./FirstRunFlow.css";

type SetupStep = "welcome" | "programs";
const PROGRAM_PURPOSE: Record<string, string> = {
  git: "Inspect repository history, branches, and changes",
  cargo: "Build, test, and manage Rust projects",
  rustc: "Compile Rust source code",
  bun: "Run JavaScript and TypeScript projects",
  node: "Run Node.js applications and tooling",
  python: "Run Python scripts and development tools",
  python3: "Run programs using the Python 3 command",
  rg: "Search project files quickly with Ripgrep",
};
const FEATURES = [
  { title: "AI Agents", description: "Plan, build, and execute real tasks in your projects.", Icon: Code2, tone: "amber" },
  { title: "Local Models", description: "Run powerful open models on your own hardware.", Icon: Layers3, tone: "blue" },
  { title: "Controlled Tools", description: "Secure, configurable access to external programs via Flint.", Icon: ShieldCheck, tone: "purple" },
  { title: "A Unified Workspace", description: "Code, run, test, and iterate in one place.", Icon: Boxes, tone: "green" },
] as const;

export function FirstRunFlow() {
  const preferences = usePreferencesStore((store) => store.preferences);
  const loaded = usePreferencesStore((store) => store.loaded);
  const loadPreferences = usePreferencesStore((store) => store.loadPreferences);
  const completeFirstRun = usePreferencesStore((store) => store.completeFirstRun);
  const [step, setStep] = useState<SetupStep>("welcome");
  const [mode, setMode] = useState<ProgramSource>("automatic");
  const [choices, setChoices] = useState(() => blankProgramChoices("automatic"));
  const [scanAttempted, setScanAttempted] = useState(false);
  const [scanning, setScanning] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [scanStatus, setScanStatus] = useState<string | null>(null);

  useEffect(() => {
    if (!loaded) void loadPreferences().catch(() => undefined);
  }, [loaded, loadPreferences]);

  if (!loaded || !preferences?.firstRun) return null;
  const busy = scanning || saving;
  const selectedCount = buildProgramApprovals(choices).length;
  const foundCount = INITIAL_PROGRAMS.filter((program) => Boolean(choices[program.command]?.executable)).length;

  const findPrograms = async () => {
    if (busy) return;
    setScanAttempted(true);
    setScanning(true);
    setError(null);
    setScanStatus("Scanning installed programs…");
    try {
      const found = await flintCapabilityScan();
      setChoices(choicesFromScan(found));
      setMode("automatic");
      const matched = found.filter((entry) => Boolean(entry.executable)).length;
      setScanStatus(matched
        ? "Found " + matched + " of " + INITIAL_PROGRAMS.length + " programs on PATH. Choose which ones to approve."
        : "No programs found on PATH. External programs are optional; you can continue or choose them manually.");
    } catch (caught) {
      const message = describeError(caught);
      setError("Automatic discovery failed: " + message);
      setScanStatus("You can choose programs manually or continue without external program access.");
    } finally {
      setScanning(false);
    }
  };
  const openProgramAccess = () => {
    setStep("programs");
    if (!scanAttempted) void findPrograms();
  };
  const chooseProgramsManually = () => {
    setMode("manual");
    setError(null);
    setScanStatus("Choose an executable for any program you want to approve. Unconfigured programs are optional.");
  };
  const chooseExecutable = async (program: ProgramDefinition) => {
    if (busy) return;
    setError(null);
    try {
      const picked = await invoke<string | string[] | null>("plugin:dialog|open", {
        options: { directory: false, multiple: false, title: "Choose " + program.label + " program",
          defaultPath: choices[program.command]?.executable ?? undefined },
      });
      const executable = Array.isArray(picked) ? picked[0] : picked;
      if (executable) setChoices((current) => withManualProgramChoice(current, program.command, executable));
    } catch (caught) { setError(describeError(caught)); }
  };
  const toggleChoice = (command: string) => {
    setChoices((current) => withProgramApprovalSelection(current, command, !current[command]?.selected));
  };
  const finishSetup = async (skip: boolean) => {
    if (saving) return;
    setSaving(true);
    setError(null);
    try {
      // Discovery never grants permission. Only this deliberate confirmation
      // writes the approved list; skip writes an explicitly empty list.
      await flintCapabilityInitialize(skip ? [] : buildProgramApprovals(choices));
      await completeFirstRun();
    } catch (caught) {
      setError(describeError(caught));
    } finally { setSaving(false); }
  };

  return (
    <div className="first-run-backdrop" data-first-run-overlay>
      <section className="first-run-shell" role="dialog" aria-modal="true" aria-labelledby="first-run-heading"
        data-first-run-flow="true" data-approved-program-list="true" data-first-run-step={step}
        data-agent-name={preferences.agentName || "Agent"}>
        <aside className="first-run-sidebar">
          <div className="first-run-brand">
            <div className="first-run-emblem-glow" aria-hidden="true">
              <img src="/code-dweller-cave-icon.png" alt="" className="first-run-emblem" />
            </div>
            <div className="first-run-wordmark-frame">
              <img src="/code-dweller-wordmark.png" alt="Code Dweller" className="first-run-wordmark" />
            </div>
            <p>First-Run Setup</p>
          </div>
          <nav className="first-run-steps" aria-label="First-run setup steps">
            <button type="button" className={"first-run-step " + (step === "welcome" ? "is-active" : "")}
              aria-current={step === "welcome" ? "step" : undefined} onClick={() => setStep("welcome")} disabled={saving}>
              <span className="first-run-step-number">{step === "programs" ? <Check size={17} /> : "1"}</span>
              <span><strong>Welcome</strong><small>Get oriented and see what Code Dweller can do.</small></span>
            </button>
            <button type="button" className={"first-run-step " + (step === "programs" ? "is-active" : "")}
              aria-current={step === "programs" ? "step" : undefined} onClick={openProgramAccess} disabled={busy}>
              <span className="first-run-step-number">2</span>
              <span><strong>Program Access</strong><small>Choose which external programs agents can use through Flint.</small></span>
            </button>
          </nav>
          <div className="first-run-about"><Info size={22} aria-hidden="true" />
            <div><strong>About Flint</strong>
              <p>Flint is Code Dweller&apos;s controlled execution layer. Agents use it to run approved external programs with permission checks.</p>
            </div>
          </div>
        </aside>
        <div className="first-run-main">
          {step === "welcome" && <div className="first-run-cave-scene" aria-hidden="true" />}
          {step === "welcome" ? (
            <div className="first-run-welcome">
              <h1 id="first-run-heading" className="sr-only">Welcome</h1>
              <div className="first-run-features">
                {FEATURES.map(({ title, description, Icon, tone }) => (
                  <article className="first-run-feature" key={title}>
                    <Icon size={34} strokeWidth={2} className={"first-run-feature-icon is-" + tone} aria-hidden="true" />
                    <h2>{title}</h2><p>{description}</p>
                  </article>
                ))}
              </div>
              <div className="first-run-intro"><Rocket size={36} aria-hidden="true" />
                <div><h2>Let&apos;s get you set up</h2>
                  <p>Next, we&apos;ll detect developer tools on your system and let you choose which ones Code Dweller&apos;s agents may use. You can change these settings later.</p>
                </div>
              </div>
            </div>
          ) : (
            <div className="first-run-programs" data-first-run-approved-program-panel>
              <div className="first-run-program-header">
                <h1 id="first-run-heading">Approved Program List</h1>
                <p>Choose the external tools you trust. Code Dweller routes agent commands through Flint, which limits execution to the exact programs you approve.</p>
              </div>
              <div className="first-run-scan-controls">
                <button type="button" data-first-run-program-scan onClick={() => void findPrograms()}
                  disabled={busy} className="first-run-utility-button is-primary">
                  {scanning ? <LoaderCircle className="first-run-spin" size={16} /> : <ScanSearch size={16} />}
                  Find programs automatically
                </button>
                <button type="button" data-first-run-program-manual onClick={chooseProgramsManually}
                  disabled={busy} className="first-run-utility-button"><FolderOpen size={16} /> Choose programs manually</button>
              </div>
              <div className="first-run-scan-summary" role="status">
                <span data-first-run-program-scan-status>{scanStatus ?? "Ready to check installed programs."}</span>
                <strong>{selectedCount} approved · {foundCount} found</strong>
              </div>
              <div className="first-run-program-list" data-first-run-program-list>
                {INITIAL_PROGRAMS.map((program) => {
                  const choice = choices[program.command];
                  const found = Boolean(choice?.executable);
                  return (
                    <div className="first-run-program" key={program.command} data-first-run-program={program.command}>
                      <div className="first-run-program-info">
                        <div className="first-run-program-heading">
                          <strong>{program.label}</strong>
                          <span className={"first-run-program-badge " + (found ? "is-found" : "")}>{found ? "Detected" : scanning ? "Checking…" : "Not found"}</span>
                        </div>
                        <p>{PROGRAM_PURPOSE[program.command]}</p>
                        {mode === "automatic" && choice?.source === "automatic" && (choice?.candidates?.length ?? 0) > 1 ? (
                          <select value={choice.executable ?? ""}
                            onChange={(event) => {
                              // React resets currentTarget after dispatch. Capture it
                              // before queuing a potentially deferred state updater.
                              const executable = event.currentTarget.value;
                              setChoices((current) => withAutomaticProgramChoice(current, program.command, executable));
                            }}
                            disabled={busy} data-first-run-program-candidate={program.command} aria-label={program.label + " executable"}>
                            {choice.candidates.map((candidate) => <option key={candidate} value={candidate}>{candidate}</option>)}
                          </select>
                        ) : (
                          <span className="first-run-program-path" data-first-run-program-path={program.command}>
                            {choice?.executable ?? "Not installed or configured · optional"}
                          </span>
                        )}
                      </div>
                      <div className="first-run-program-actions">
                        <button type="button" className="first-run-browse" data-first-run-program-browse={program.command}
                          title={"Choose " + program.label + " executable"} aria-label={"Choose " + program.label + " executable"}
                          onClick={() => void chooseExecutable(program)} disabled={busy}><FolderOpen size={17} /></button>
                        <label className="first-run-program-switch" title={found ? "Approve " + program.label + " for Flint" : "Choose an executable before approving"}>
                          <input type="checkbox" data-first-run-program-selected={program.command}
                            checked={Boolean(choice?.selected)} disabled={!found || busy}
                            onChange={() => toggleChoice(program.command)} aria-label={"Approve " + program.label} />
                          <span aria-hidden="true" />
                        </label>
                      </div>
                    </div>
                  );
                })}
              </div>
              <p className="first-run-security-note"><ShieldCheck size={17} aria-hidden="true" />
                All programs are optional. Flint&apos;s built-in commands still work without external approvals. If an approved program is later removed, moved, or changed, Code Dweller will ask before using the new version or location.
              </p>
            </div>
          )}
          {error && <div className="first-run-error" role="alert">{error}</div>}
          <footer className="first-run-footer">
            {step === "programs" && <button type="button" className="first-run-back" onClick={() => setStep("welcome")} disabled={saving}><ArrowLeft size={16} /> Back</button>}
            <button type="button" className="first-run-skip" onClick={() => void finishSetup(true)} disabled={saving}
              data-first-run-skip>Skip setup · No external programs</button>
            {step === "welcome" ? (
              <button type="button" className="first-run-next" onClick={openProgramAccess} disabled={busy}
                data-first-run-continue>Continue to Program Access <ChevronRight size={21} /></button>
            ) : (
              <button type="button" className="first-run-next" data-first-run-program-confirm
                onClick={() => void finishSetup(false)} disabled={busy}>
                {saving ? "Saving…" : selectedCount === 0 ? "Continue without approved programs" : "Use these programs"}
                <ArrowRight size={19} />
              </button>
            )}
          </footer>
        </div>
      </section>
    </div>
  );
}
