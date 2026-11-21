import { useEffect, useState } from "react";
import { CheckCircle2, CircleDashed, Clock3, Code2 } from "lucide-react";
import {
  applyComponentPlan,
  getComponentStatus,
  getLspGlobalSettings,
  planComponentAction,
  setLspGlobalSettings,
  type ComponentStatus,
  type LanguageKey,
  type LspActivationMode,
  type LspGlobalSettings,
  PROJECT_LSP_LANGUAGES,
} from "../lib/projectLsp";
import { IntegrationIcon } from "./mcc/brandMarks";
import { SmallButton, toneVar } from "./mcc/primitives";
import { ProjectLspServerOverrides } from "./ProjectLspServerOverrides";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : typeof error === "string" ? error : JSON.stringify(error);
}

function languageState(status: ComponentStatus | null, language: LanguageKey) {
  const entry = status?.languages.find((item) => item.language === language);
  if (!entry) return { ready: false, installed: false, upgrade: false, detail: "Checking components…" };
  const ready = entry.components.length > 0 && entry.components.every((component) => component.installed && component.verified);
  // A shared toolchain (e.g. node-runtime) can be installed for a different
  // language. The language itself is installed only if its server is present.
  const server = PROJECT_LSP_LANGUAGES.find((item) => item.id === language)?.server;
  const installed = entry.components.some((component) =>
    component.componentId === server && component.installed);
  const upgrade = installed && !ready && entry.components.some((component) =>
    component.detail?.includes("previous catalog version"));
  return {
    ready,
    installed,
    upgrade,
    detail: ready ? "Installed and verified" : upgrade ? "Upgrade available" :
      installed ? "Repair available" : "Not installed",
  };
}

type InstallationStage = "preparing" | "installing" | "verifying";

/** Operator-controlled integration. No project picker, install permission card, or setup banner. */
export function ProjectLspIntegration() {
  const [global, setGlobal] = useState<LspGlobalSettings | null>(null);
  const [status, setStatus] = useState<ComponentStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [installingLanguage, setInstallingLanguage] = useState<LanguageKey | null>(null);
  const [installStage, setInstallStage] = useState<InstallationStage | null>(null);
  const [installQueue, setInstallQueue] = useState<LanguageKey[]>([]);
  const [enablingAll, setEnablingAll] = useState(false);
  const [failedLanguage, setFailedLanguage] = useState<LanguageKey | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [chooseAll, setChooseAll] = useState(false);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    let active = true;
    setError(null);
    void getLspGlobalSettings().then(async (config) => {
      if (!active) return;
      setGlobal(config);
      if (config.installed) {
        const components = await getComponentStatus();
        if (active) setStatus(components);
      } else {
        setStatus(null);
      }
    }).catch((reason) => { if (active) setError(errorText(reason)); });
    return () => { active = false; };
  }, [reload]);

  const installIntegration = async () => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      // Installing the integration enables the UI; it does not download or
      // enable any language server until the operator chooses what to use.
      setGlobal(await setLspGlobalSettings(true, null));
      setStatus(await getComponentStatus());
    } catch (reason) { setError(errorText(reason)); }
    finally { setBusy(false); }
  };

  const installLanguage = async (language: LanguageKey) => {
    setInstallStage("preparing");
    const action = languageState(status, language).installed ? "repair" : "install";
    const plan = await planComponentAction(action, { language });
    setInstallStage("installing");
    const applied = await applyComponentPlan(plan.token);
    setInstallStage("verifying");
    setStatus(applied.status);
    if (!languageState(applied.status, language).ready) {
      throw new Error(`The ${PROJECT_LSP_LANGUAGES.find((item) => item.id === language)?.label ?? language} installation finished, but its components were not verified.`);
    }
  };

  const installOne = async (language: LanguageKey) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    setFailedLanguage(null);
    setInstallingLanguage(language);
    try { await installLanguage(language); }
    catch (reason) { setFailedLanguage(language); setError(errorText(reason)); }
    finally { setInstallingLanguage(null); setInstallStage(null); setBusy(false); }
  };

  const selectMode = async (mode: LspActivationMode | null) => {
    if (!global?.installed || busy) return;
    if (mode === "alwaysOn") {
      // A verified status snapshot is required to skip already installed
      // languages. Don't queue all four while the initial scan is pending.
      if (!status) return;
      setChooseAll(true);
      return;
    }
    setBusy(true);
    setError(null);
    try { setGlobal(await setLspGlobalSettings(true, mode)); setChooseAll(false); }
    catch (reason) { setError(errorText(reason)); }
    finally { setBusy(false); }
  };

  const installAll = async () => {
    if (busy || !status) return;
    // Confirmation is complete. Installation runs on the original settings
    // page, not behind a modal that obscures its language status rows.
    setChooseAll(false);
    setBusy(true);
    setError(null);
    setFailedLanguage(null);
    setEnablingAll(true);
    const missing = PROJECT_LSP_LANGUAGES.filter(({ id }) => !languageState(status, id).ready);
    setInstallQueue(missing.map(({ id }) => id));
    let currentLanguage: LanguageKey | null = null;
    try {
      // The user's explicit Install all action authorizes the whole verified
      // catalog installation; no agent-specific permission prompt is involved.
      for (const { id } of missing) {
        currentLanguage = id;
        setInstallingLanguage(id);
        await installLanguage(id);
      }
      setGlobal(await setLspGlobalSettings(true, "alwaysOn"));
    } catch (reason) {
      setFailedLanguage(currentLanguage);
      setError(errorText(reason));
      // Stay unconfigured if the installation fails. Installed components are
      // retained and verified independently, never misreported as complete.
    } finally {
      setInstallingLanguage(null);
      setInstallStage(null);
      setInstallQueue([]);
      setEnablingAll(false);
      setBusy(false);
    }
  };

  const verifiedCount = PROJECT_LSP_LANGUAGES.filter(({ id }) => languageState(status, id).ready).length;
  const visibleLanguages = [...PROJECT_LSP_LANGUAGES].sort(
    (left, right) => Number(languageState(status, right.id).ready) - Number(languageState(status, left.id).ready),
  );

  return (
    <div className="flex max-w-[960px] min-w-0 flex-col gap-3" data-project-lsp-integration>
      <article data-flint-lsp-card className="border-b border-[var(--glass-border)] px-1 py-4">
        <div className="flex items-start gap-3">
          <IntegrationIcon><Code2 size={19} /></IntegrationIcon>
          <div className="min-w-0 flex-1">
            <h2 className="m-0 text-subhead font-semibold text-[var(--text-primary)]">Flint LSP</h2>
            <div className="mono mt-1 text-meta" style={{ color: global?.installed ? toneVar.green : toneVar.amber }}>
              {global === null ? "Checking…" : global.installed ? "installed" : "not-installed"}
            </div>
            <p className="m-0 mt-2 text-body leading-5 text-[var(--text-secondary)]">
              Language-aware code intelligence for Rust, Python, TypeScript/JavaScript, and Go.
            </p>
          </div>
          {!global?.installed && (
            <SmallButton data-lsp-install-integration filled disabled={busy || !global} onClick={() => void installIntegration()}>
              {busy ? "Installing…" : "Install"}
            </SmallButton>
          )}
          {global?.installed && (
            <button type="button" data-lsp-refresh disabled={busy} onClick={() => setReload((value) => value + 1)}
              className="text-meta text-[var(--text-muted)] hover:text-[var(--text-primary)]">Refresh</button>
          )}
        </div>
      </article>

      {global?.installed && (
        <>
          <article data-lsp-activation className="border-b border-[var(--glass-border)] px-1 py-3">
            <label htmlFor="flint-lsp-activation" className="block text-body font-semibold text-[var(--text-primary)]">Activation</label>
            <select id="flint-lsp-activation" data-lsp-activation-select value={enablingAll ? "alwaysOn" : global.mode ?? ""} disabled={busy || !status}
              onChange={(event) => void selectMode(event.target.value ? event.target.value as LspActivationMode : null)}
              className="mt-2 rounded-panel border border-[var(--glass-border-hi)] bg-[var(--glass-bg-strong)] px-3 py-2 text-body text-[var(--text-primary)]">
              <option value="">Off</option>
              <option value="alwaysOn">Always on</option>
              <option value="perProject">Per Project</option>
            </select>
            <p className="mt-2 text-meta text-[var(--text-muted)]">
              {enablingAll ? `Installing missing language tools. ${verifiedCount} of ${PROJECT_LSP_LANGUAGES.length} verified; Always on will activate after installation completes.` :
                global.mode === "alwaysOn" ? "All four language tools are installed and available for selected projects." :
                global.mode === "perProject" ? "The model requests missing language tools when needed in the selected project, using existing permissions and FAFO policy." :
                  "Flint LSP is installed but inactive. Choose an activation mode to expose language tools."}
            </p>
          </article>

          <article data-project-lsp-language-tools className="px-1 py-2">
            {visibleLanguages.map(({ id, label }) => {
              const state = languageState(status, id);
              const active = installingLanguage === id;
              const queued = enablingAll && installQueue.includes(id) && !state.ready && !active;
              const failed = failedLanguage === id && !state.ready;
              const phaseLabel = installStage === "preparing" ? "Preparing verified download" :
                installStage === "verifying" ? "Verifying installed components" :
                  "Downloading and installing verified components";
              return (
                <div key={id} data-lsp-language-row={id} className="flex min-w-0 items-start justify-between gap-4 border-b border-[var(--glass-border)] py-3 last:border-b-0">
                  <div className="min-w-0 flex-1">
                    <div className="text-body font-semibold text-[var(--text-primary)]">{label}</div>
                    <div className="mono mt-1 flex items-center gap-2 text-meta" style={{ color: state.ready ? toneVar.green : failed ? "var(--status-red)" : active || queued ? "var(--text-secondary)" : toneVar.amber }}>
                      {state.ready ? <CheckCircle2 size={14} aria-hidden="true" /> :
                        active ? <CircleDashed size={14} className="animate-spin text-[var(--mode-accent)]" aria-hidden="true" /> :
                          queued ? <Clock3 size={14} aria-hidden="true" /> : null}
                      <span data-dependency-status={`lsp-${id}`}>{state.ready ? "Installed and verified" :
                        active ? `Installing ${label}…` : queued ? "Queued" :
                          failed ? "Installation failed" : state.detail}</span>
                    </div>
                    {active && (
                      <div className="mt-2 max-w-[700px]" data-lsp-install-progress={id} role="status">
                        <div className="mb-1 flex flex-wrap justify-between gap-2 text-meta text-[var(--text-secondary)]">
                          <span>{phaseLabel}</span>
                          {enablingAll && <span>{verifiedCount} of {PROJECT_LSP_LANGUAGES.length} languages verified</span>}
                        </div>
                        <div role="progressbar" aria-label={enablingAll ? "Verified language setup progress" : `Installing ${label}`}
                          aria-valuemin={enablingAll ? 0 : undefined} aria-valuemax={enablingAll ? PROJECT_LSP_LANGUAGES.length : undefined}
                          aria-valuenow={enablingAll ? verifiedCount : undefined} aria-valuetext={enablingAll ? `${verifiedCount} of ${PROJECT_LSP_LANGUAGES.length} languages verified` : phaseLabel}
                          className="h-1.5 overflow-hidden rounded-full bg-[rgba(255,255,255,0.08)]">
                          <div className={`h-full rounded-full bg-[var(--mode-accent)] transition-[width] duration-300 ${enablingAll ? "" : "animate-pulse"}`}
                            style={{ width: enablingAll ? `${(verifiedCount / PROJECT_LSP_LANGUAGES.length) * 100}%` : "35%" }} />
                        </div>
                      </div>
                    )}
                    {queued && <div className="mt-1 text-meta text-[var(--text-muted)]">Will install after the current language finishes.</div>}
                  </div>
                  {!state.ready && !active && !queued && (
                    <SmallButton data-lsp-action={`install-${id}`} disabled={busy || !status}
                      onClick={() => void installOne(id)}>{state.upgrade ? "Upgrade" : state.installed ? "Repair" : "Install"}</SmallButton>
                  )}
                  {state.ready && !active && (
                    <SmallButton data-lsp-action={`reinstall-${id}`} disabled={busy || !status}
                      onClick={() => void installOne(id)}>Reinstall</SmallButton>
                  )}
                </div>
              );
            })}
          </article>
          <details className="px-1" data-lsp-advanced>
            <summary className="cursor-pointer py-3 text-body text-[var(--text-secondary)]">Advanced server source settings</summary>
            <ProjectLspServerOverrides />
          </details>
        </>
      )}

      {error && <p role="alert" className="text-meta text-[var(--status-red)]">{error}</p>}

      {chooseAll && (
        <div className="fixed inset-0 z-[110] flex items-center justify-center bg-[rgba(0,0,0,0.7)] px-4" data-lsp-mode-modal>
          <section role="dialog" aria-modal="true" aria-labelledby="flint-mode-title"
            className="w-full max-w-[500px] rounded-panel border border-[var(--glass-border-hi)] bg-[var(--glass-bg-strong)] p-5 shadow-xl">
            <h3 id="flint-mode-title" className="text-subhead font-semibold text-[var(--text-primary)]">Enable Flint LSP for all languages?</h3>
            <p className="mt-3 text-body text-[var(--text-secondary)]">
              Flint LSP supports Rust, Python, TypeScript/JavaScript, and Go. Install all four verified language tools now, or choose Per Project to install only languages needed by a selected project. Per Project installation requests come from the model and use its normal permissions, including FAFO standing policy.
            </p>
            <div className="mt-5 flex flex-wrap justify-end gap-2">
              <SmallButton data-lsp-mode-cancel disabled={busy} onClick={() => setChooseAll(false)}>Cancel</SmallButton>
              <SmallButton data-lsp-mode-per-project disabled={busy} onClick={() => void selectMode("perProject")}>Per Project</SmallButton>
              <SmallButton data-lsp-mode-install-all filled disabled={busy} onClick={() => void installAll()}>Install missing languages</SmallButton>
            </div>
          </section>
        </div>
      )}
    </div>
  );
}
