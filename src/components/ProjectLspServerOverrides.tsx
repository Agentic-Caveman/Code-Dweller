import { useEffect, useState } from "react";
import {
  defaultLanguageSourceModes,
  getLanguageSourceModes,
  pickExplicitLanguageSource,
  PROJECT_LSP_LANGUAGES,
  setLanguageSourceMode,
  type LanguageKey,
  type LanguageSourceMode,
  type LanguageSourceModeView,
} from "../lib/projectLsp";

const SOURCE_OPTIONS: Array<{ value: LanguageSourceMode["mode"]; label: string }> = [
  { value: "auto", label: "Auto" },
  { value: "managed", label: "Code Dweller managed" },
  { value: "custom", label: "Custom upstream version" },
];

const CUSTOM_UNAVAILABLE_FALLBACK = "No trusted alternate catalog metadata is available for this build.";

type CustomVersion = {
  version: string;
  catalogPath: string;
  catalogSha256: string;
};

type SourceChoice = LanguageSourceModeView & {
  customVersions?: CustomVersion[];
  customUnavailableReason?: string | null;
};

const errorText = (error: unknown) => error instanceof Error ? error.message : String(error);
const sourceError = (error: unknown) =>
  `Could not update language server settings. Changes were not saved. ${errorText(error)}`;

function ServerChoiceRow({
  language,
  label,
  choice,
  adapterAvailable,
  onSaved,
}: {
  language: LanguageKey;
  label: string;
  choice: SourceChoice;
  adapterAvailable: boolean;
  onSaved: (next: SourceChoice) => void;
}) {
  const [mode, setMode] = useState<LanguageSourceMode["mode"]>(choice.mode.mode);
  const [selectedVersion, setSelectedVersion] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const versions = choice.customVersions ?? [];
  const customUnavailableReason = choice.customUnavailableReason ?? CUSTOM_UNAVAILABLE_FALLBACK;

  useEffect(() => {
    setMode(choice.mode.mode);
    setSelectedVersion(choice.mode.mode === "custom" ? choice.mode.version : versions[0]?.version ?? "");
    setError(null);
  }, [choice.mode, choice.customVersions]);

  const selectMode = async (next: LanguageSourceMode["mode"]) => {
    setError(null);
    if (next === "explicit") {
      if (language !== "rust" && language !== "go") {
        setMode(choice.mode.mode);
        return;
      }
      if (!adapterAvailable) {
        setMode(choice.mode.mode);
        setError("Language server settings are unavailable. Changes were not saved.");
        return;
      }
      setBusy(true);
      try {
        const selected = await pickExplicitLanguageSource(language);
        if (!selected) {
          setMode(choice.mode.mode);
          return;
        }
        setMode("explicit");
        onSaved(await setLanguageSourceMode(language, selected));
      } catch (reason) {
        setMode(choice.mode.mode);
        setError(sourceError(reason));
      } finally {
        setBusy(false);
      }
      return;
    }
    setMode(next);
    if (next === "custom") {
      if (versions.length === 0) {
        setMode(choice.mode.mode);
        setError(customUnavailableReason);
        return;
      }
      setSelectedVersion(choice.mode.mode === "custom" ? choice.mode.version : versions[0].version);
      return;
    }
    if (!adapterAvailable) {
      setMode(choice.mode.mode);
      setError("Language server settings are unavailable. Changes were not saved.");
      return;
    }
    setBusy(true);
    try {
      onSaved(await setLanguageSourceMode(language, { mode: next }));
    } catch (reason) {
      setMode(choice.mode.mode);
      setError(sourceError(reason));
    } finally {
      setBusy(false);
    }
  };

  const connectCustom = async () => {
    const selected = versions.find((candidate) => candidate.version === selectedVersion);
    if (!selected) {
      setError(customUnavailableReason);
      return;
    }
    if (!adapterAvailable) {
      setError("Language server settings are unavailable. Changes were not saved.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      onSaved(await setLanguageSourceMode(language, {
        mode: "custom",
        version: selected.version,
        catalog_path: selected.catalogPath,
        catalogSha256: selected.catalogSha256,
      }) as SourceChoice);
    } catch (reason) {
      setError(sourceError(reason));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex flex-col gap-2 border-b border-[var(--glass-border)] py-3 last:border-b-0" data-lsp-server-override={language}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-body font-semibold text-[var(--text-primary)]">{label}</span>
        <select
          aria-label={`${label} source`}
          value={mode}
          disabled={busy}
          onChange={(event) => void selectMode(event.target.value as LanguageSourceMode["mode"])}
          className="w-72 max-w-full shrink-0 rounded-panel border border-[var(--glass-border-hi)] bg-[var(--surface-raised)] px-2 py-1.5 text-meta text-[var(--text-primary)]"
        >
          {SOURCE_OPTIONS.filter((option) => option.value !== "custom" || versions.length > 0 || choice.mode.mode === "custom").map((option) => (
            <option key={option.value} value={option.value} disabled={option.value === "custom" && versions.length === 0}>
              {option.label}
            </option>
          ))}
          {(language === "rust" || language === "go") && (
            <option value="explicit">Verified system executable</option>
          )}
        </select>
      </div>
      {mode === "explicit" && choice.mode.mode === "explicit" && (
        <p data-lsp-explicit-source={language} className="m-0 break-all text-micro text-[var(--text-muted)]">
          Pinned executable: {choice.mode.executable} · SHA-256: {choice.mode.expectedSha256}
        </p>
      )}
      {mode === "custom" && versions.length === 0 && (
        <p data-lsp-custom-unavailable={language} className="m-0 text-micro text-[var(--status-amber)]">
          Custom unavailable: {customUnavailableReason}
        </p>
      )}
      {mode === "custom" && (
        <div className="flex flex-col gap-2 rounded-panel border border-[var(--glass-border-hi)] p-2">
          <p className="m-0 text-meta text-[var(--text-muted)]">Custom is another verified upstream version of this LSP, not an arbitrary executable.</p>
          {versions.length > 0 && (
            <>
              <label className="flex min-w-0 flex-col gap-1 text-micro text-[var(--text-muted)]">
                Version
                <select
                  aria-label={`${label} custom version`}
                  value={selectedVersion}
                  disabled={busy}
                  onChange={(event) => { setSelectedVersion(event.target.value); setError(null); }}
                  className="rounded-panel border border-[var(--glass-border-hi)] bg-[var(--surface-raised)] px-2 py-1.5 text-meta text-[var(--text-primary)]"
                >
                  {versions.map((candidate) => <option key={candidate.version} value={candidate.version}>{candidate.version}</option>)}
                </select>
              </label>
              <div>
                <button
                  type="button"
                  aria-label={`${label} install custom version`}
                  disabled={busy}
                  onClick={() => void connectCustom()}
                  className="rounded-panel border border-[var(--glass-border-hi)] px-3 py-1.5 text-meta font-semibold text-[var(--text-primary)]"
                >
                  {busy ? "Installing..." : "Install and use"}
                </button>
              </div>
            </>
          )}
        </div>
      )}
      {error && <p role="alert" className="m-0 text-meta text-[var(--status-red)]">{error}</p>}
    </div>
  );
}

/** Four-language source modes, persisted and validated by the backend. */
export function ProjectLspServerOverrides() {
  const [choices, setChoices] = useState<SourceChoice[]>(() => defaultLanguageSourceModes() as SourceChoice[]);
  const [adapterError, setAdapterError] = useState<string | null>(null);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    let cancelled = false;
    setAdapterError(null);
    void getLanguageSourceModes().then((next) => {
      if (cancelled) return;
      const byLanguage = new Map(next.map((choice) => [choice.language, choice]));
      setChoices((defaultLanguageSourceModes() as SourceChoice[]).map((fallback) => byLanguage.get(fallback.language) as SourceChoice ?? fallback));
    }).catch((reason) => {
      if (!cancelled) {
        setChoices(defaultLanguageSourceModes() as SourceChoice[]);
        setAdapterError(sourceError(reason));
      }
    });
    return () => { cancelled = true; };
  }, [reload]);

  return (
    <div data-lsp-source-choices="true" className="flex flex-col gap-1">
      <p className="text-meta text-[var(--text-secondary)]">
        Code Dweller managed is preferred for compatibility. Rust and Go can also use a directly verified system executable; Custom is another catalog-verified upstream version. Every server launch still uses the normal Run permission.
      </p>
      {adapterError && (
        <div data-lsp-source-adapter-error="true" className="flex items-center gap-3 text-meta text-[var(--status-amber)]" role="status">
          <span>{adapterError}</span>
          <button type="button" className="underline" onClick={() => setReload((value) => value + 1)}>Retry</button>
        </div>
      )}
      {PROJECT_LSP_LANGUAGES.map((language) => {
        const choice = choices.find((item) => item.language === language.id) ?? {
          language: language.id,
          mode: { mode: "auto" as const },
          customVersions: [],
          customUnavailableReason: CUSTOM_UNAVAILABLE_FALLBACK,
        };
        return (
          <ServerChoiceRow
            key={language.id}
            language={language.id}
            label={language.label}
            choice={choice}
            adapterAvailable={!adapterError}
            onSaved={(next) => {
              setAdapterError(null);
              setChoices((current) => current.map((value) => value.language === next.language ? next as SourceChoice : value));
            }}
          />
        );
      })}
    </div>
  );
}
