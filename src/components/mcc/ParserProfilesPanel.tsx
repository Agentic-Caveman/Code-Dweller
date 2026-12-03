import { useEffect } from "react";
import { RefreshCw, SlidersHorizontal } from "lucide-react";
import { useParserProfilesStore } from "../../stores/parserProfilesStore";
import { Dropdown } from "../ui/Dropdown";
import { ParserProfilesOpenUIPreview } from "./ParserProfilesOpenUIPreview";

export function ParserProfilesPanel() {
  const profiles = useParserProfilesStore((state) => state.profiles);
  const detail = useParserProfilesStore((state) => state.detail);
  const selectedProfileKey = useParserProfilesStore((state) => state.selectedProfileKey);
  const loading = useParserProfilesStore((state) => state.loading);
  const error = useParserProfilesStore((state) => state.error);
  const load = useParserProfilesStore((state) => state.load);
  const select = useParserProfilesStore((state) => state.select);
  const setEnabled = useParserProfilesStore((state) => state.setEnabled);
  const reset = useParserProfilesStore((state) => state.reset);
  const qualifyReplay = useParserProfilesStore((state) => state.qualifyReplay);

  useEffect(() => {
    void load();
  }, [load]);

  const selectedDetail = detail?.profileKey === selectedProfileKey ? detail : null;

  return (
    <section className="rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-4">
            <div className="mb-4 flex items-center gap-2 text-title font-semibold text-[var(--text-primary)]">
              <SlidersHorizontal size={15} className="text-[var(--mode-accent)]" />
              <span>Adaptive Parsing</span>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <Dropdown
                className="min-w-[280px] flex-1"
                value={selectedProfileKey ?? ""}
                onChange={(value) => void select(value || null)}
                placeholder={profiles.length ? "Select a parser profile" : "No profiles"}
                triggerClassName="h-9 rounded-panel px-3 text-body"
                options={profiles.map((profile) => ({
                  value: profile.profileKey,
                  label: `${profile.provider} / ${profile.modelId}`,
                }))}
              />
              <button
                type="button"
                onClick={() => void load()}
                className="inline-flex h-9 items-center justify-center gap-1.5 rounded-panel border border-[var(--border)] bg-[var(--bg-base)] px-3 text-body font-semibold text-[var(--mode-accent)]"
              >
                <RefreshCw size={13} className={loading ? "animate-spin" : ""} />
                Refresh
              </button>
            </div>

            {error ? <div className="mt-3 text-body font-semibold text-[var(--status-amber)]">{error}</div> : null}

            {!profiles.length && !loading ? (
              <div className="mt-4 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-base)] px-4 py-3 text-body text-[var(--text-secondary)]">
                No parser profiles recorded yet. Parser profiles are created automatically as models are used.
              </div>
            ) : null}

            {selectedDetail ? (
              <div className="mt-4">
                <button type="button" disabled={loading || !selectedDetail.enabled} onClick={() => void qualifyReplay(selectedDetail.profileKey)}
                  className="mb-2 rounded-panel border border-[var(--border)] bg-[var(--bg-base)] px-3 py-2 text-body font-semibold text-[var(--mode-accent)] disabled:opacity-50">
                  Qualify reviewed replay
                </button>
                <p className="mb-3 text-body text-[var(--text-secondary)]">Requires independently reviewed, held-out cases for this exact profile in its local parser-replays directory. Observations alone never activate an adjustment.</p>
                <ParserProfilesOpenUIPreview
                  key={selectedDetail.profileKey}
                  profile={selectedDetail}
                  onToggleEnabled={() => setEnabled(selectedDetail.profileKey, !selectedDetail.enabled)}
                  onReset={() => reset(selectedDetail.profileKey)}
                />
              </div>
            ) : null}
    </section>
  );
}
