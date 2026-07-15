import { useEffect, useMemo, useState } from "react";
import { Check, Cpu, Search, UserRound } from "lucide-react";
import { useModelControlStore } from "../stores/modelControlStore";
import { usePreferencesStore } from "../stores/preferencesStore";

type FirstRunView = "models";

export function FirstRunFlow({ setActiveView }: { setActiveView: (view: FirstRunView) => void }) {
  const preferences = usePreferencesStore((store) => store.preferences);
  const loaded = usePreferencesStore((store) => store.loaded);
  const loadPreferences = usePreferencesStore((store) => store.loadPreferences);
  const updatePreferences = usePreferencesStore((store) => store.updatePreferences);
  const completeFirstRun = usePreferencesStore((store) => store.completeFirstRun);
  const searchExplorer = useModelControlStore((store) => store.searchExplorer);
  const refreshModels = useModelControlStore((store) => store.refresh);
  const explorerResults = useModelControlStore((store) => store.explorerResults);
  const [agentName, setAgentName] = useState("Agent");
  const [userName, setUserName] = useState("User");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    void loadPreferences().catch(() => undefined);
  }, [loadPreferences]);

  useEffect(() => {
    if (!preferences) return;
    setAgentName(preferences.agentName || "Agent");
    setUserName(preferences.userName || "User");
  }, [preferences]);

  useEffect(() => {
    if (!preferences?.firstRun) return;
    void refreshModels().catch(() => undefined);
    void searchExplorer("nomic embed", false).catch(() => undefined);
  }, [preferences?.firstRun, refreshModels, searchExplorer]);

  const nomicResult = useMemo(
    () =>
      explorerResults.find((model) =>
        [model.id, model.name, model.hfRepo, model.filename].join(" ").toLowerCase().includes("nomic"),
      ),
    [explorerResults],
  );

  if (!loaded || !preferences?.firstRun) return null;

  const saveIdentity = async () => {
    setBusy(true);
    try {
      await updatePreferences({ agentName, userName });
    } finally {
      setBusy(false);
    }
  };

  const openNomicSearch = async () => {
    setBusy(true);
    try {
      setActiveView("models");
      await refreshModels().catch(() => undefined);
      await searchExplorer("nomic embed", false);
    } finally {
      setBusy(false);
    }
  };

  const skipEmbeddingSetup = async () => {
    setBusy(true);
    try {
      await updatePreferences({ agentName, userName });
      await completeFirstRun();
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="fixed inset-0 z-[70] flex items-center justify-center bg-[rgba(10,10,12,0.58)] px-5 backdrop-blur-[10px]">
      <section
        data-first-run-flow="true"
        data-embedding-step="true"
        data-nomic-offer={Boolean(nomicResult)}
        data-skip-setup="true"
        data-agent-name={preferences.agentName || "Agent"}
        className="w-full max-w-[760px] overflow-hidden rounded-[8px] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(17,17,20,0.94)] shadow-[0_22px_70px_rgba(0,0,0,0.45)]"
      >
        <div className="grid gap-0 md:grid-cols-[280px_minmax(0,1fr)]">
          <div className="border-b border-[var(--glass-border)] bg-[rgba(231,229,224,0.065)] p-5 md:border-b-0 md:border-r">
            <div className="mb-4 flex h-10 w-10 items-center justify-center rounded-[8px] border border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)]">
              <UserRound size={18} />
            </div>
            <h1 className="m-0 text-[18px] font-semibold text-[var(--text-primary)]">First Run</h1>
            <p className="mt-2 text-[12.5px] leading-5 text-[var(--text-secondary)]">
              Set the display names used in chat, then choose whether to add a local embedding model now.
            </p>
            <div className="mt-5 grid gap-3">
              <label className="grid gap-1.5 text-[11px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                Agent
                <input
                  data-first-run-agent-name-input
                  value={agentName}
                  onChange={(event) => setAgentName(event.currentTarget.value)}
                  className="h-9 rounded-[7px] border border-[var(--border)] bg-[rgba(22,22,25,0.76)] px-3 text-[13px] normal-case tracking-normal text-[var(--text-primary)] outline-none"
                />
              </label>
              <label className="grid gap-1.5 text-[11px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                User
                <input
                  data-first-run-user-name-input
                  value={userName}
                  onChange={(event) => setUserName(event.currentTarget.value)}
                  className="h-9 rounded-[7px] border border-[var(--border)] bg-[rgba(22,22,25,0.76)] px-3 text-[13px] normal-case tracking-normal text-[var(--text-primary)] outline-none"
                />
              </label>
              <button
                type="button"
                onClick={() => void saveIdentity()}
                disabled={busy}
                className="inline-flex h-9 items-center justify-center gap-2 rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.11)] px-3 text-[12px] font-semibold text-[var(--mode-accent)] disabled:opacity-60"
              >
                <Check size={14} />
                Save Names
              </button>
            </div>
          </div>
          <div className="p-5" data-first-run-embedding-panel>
            <div className="mb-4 flex items-center gap-3">
              <div className="flex h-9 w-9 items-center justify-center rounded-[8px] border border-[rgba(79,157,217,0.32)] bg-[rgba(79,157,217,0.12)] text-[var(--accent-blue)]">
                <Cpu size={17} />
              </div>
              <div>
                <div className="text-[14px] font-semibold text-[var(--text-primary)]">Embedding Model</div>
                <div className="text-[11px] font-semibold uppercase tracking-[1.3px] text-[var(--text-muted)]">
                  Local retrieval setup
                </div>
              </div>
            </div>
            <p className="m-0 text-[12.5px] leading-5 text-[var(--text-secondary)]">
              Embeddings turn long notes, pasted files, and memory into searchable vectors. They help Code Dweller
              retrieve the right context without stuffing every document into the chat. The app works without one.
            </p>
            <div className="mt-4 rounded-[8px] border border-[rgba(79,157,217,0.22)] bg-[rgba(79,157,217,0.06)] p-3">
              <div className="text-[12.5px] font-semibold text-[var(--text-primary)]" data-first-run-nomic-title>
                {nomicResult?.name ?? "Nomic Embed Text"}
              </div>
              <div className="mt-1 text-[11.5px] leading-5 text-[var(--text-secondary)]">
                {nomicResult?.filename ?? "nomic-embed-text-v1.5.Q4_K_M.gguf"}
              </div>
            </div>
            <div className="mt-5 flex flex-wrap items-center gap-2">
              <button
                type="button"
                data-first-run-nomic-search="true"
                onClick={() => void openNomicSearch()}
                disabled={busy}
                className="inline-flex h-9 items-center justify-center gap-2 rounded-[7px] border border-[rgba(79,157,217,0.3)] bg-[rgba(79,157,217,0.11)] px-3 text-[12px] font-semibold text-[var(--accent-blue)] disabled:opacity-60"
              >
                <Search size={14} />
                Find Nomic
              </button>
              <button
                type="button"
                data-first-run-skip-embedding="true"
                onClick={() => void skipEmbeddingSetup()}
                disabled={busy}
                className="inline-flex h-9 items-center justify-center gap-2 rounded-[7px] border border-[rgba(201,168,76,0.3)] bg-[rgba(201,168,76,0.09)] px-3 text-[12px] font-semibold text-[var(--accent-gold)] disabled:opacity-60"
              >
                <Check size={14} />
                Set up later
              </button>
            </div>
          </div>
        </div>
      </section>
    </div>
  );
}
