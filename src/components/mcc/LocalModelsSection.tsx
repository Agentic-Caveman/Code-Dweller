import { Star } from "lucide-react";
import type { CanonicalModel } from "../../models/modelCatalog";
import { ProviderLogo } from "../model/ProviderLogo";
import { localModelViews } from "./modelControlViews";

/**
 * The Local tab's in-use list (§11.2): loaded servers' models with their active
 * session counts, and the current session's own selection marked ACTIVE (§11.3).
 *
 * This component existed and was imported by nothing, so the counts it renders
 * were never on screen — a model in use by three sessions looked the same as an
 * idle one.
 */
export function LocalModelsSection({
  models,
  selectedKey,
  activeKey,
  onSelect,
  onToggleFavorite,
  onUnbind,
  emptyLabel = "No local models loaded or installed.",
}: {
  models: CanonicalModel[];
  selectedKey?: string | null;
  /** The displayed session's binding — rendered as ACTIVE (§11.3). */
  activeKey?: string | null;
  onSelect?: (model: CanonicalModel) => void;
  onToggleFavorite?: (model: CanonicalModel) => void;
  /** §7.4 unbind — removes this session's selection, stops no server. */
  onUnbind?: (model: CanonicalModel) => void;
  emptyLabel?: string;
}) {
  const catalog = { models, providers: [], modelsByKey: Object.fromEntries(models.map((model) => [model.key, model])), providersById: {} } as Parameters<typeof localModelViews>[0];
  const views = localModelViews(catalog);
  return (
    <section data-local-models-section className="flex min-w-0 flex-col gap-2">
      <div className="mono text-label font-semibold uppercase tracking-[2px] text-[var(--mode-accent)]">Local models</div>
      {views.length === 0 && <div className="text-ui text-[var(--text-muted)]">{emptyLabel}</div>}
      {views.map(({ model, loaded, serverIds, activeSessionCount, capacity }) => (
        <div key={model.key} data-local-model-row={model.key} className={`group relative flex items-center gap-2 rounded-panel border px-3 py-2 ${selectedKey === model.key ? "border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(var(--mode-accent-rgb),0.08)]" : "border-transparent bg-[rgba(22,22,25,0.42)]"}`}>
          <button type="button" onClick={() => onSelect?.(model)} className="flex min-w-0 flex-1 items-center gap-2 text-left">
            <ProviderLogo logoKey={model.logoKey} providerLabel={model.providerLabel} size="sm" />
            <span className="mono min-w-0 flex-1 truncate text-meta font-semibold text-[var(--text-primary)]">{model.label}</span>
            <span className="mono shrink-0 text-micro text-[var(--text-muted)]">{loaded ? `IN USE · ${serverIds.length}` : capacity.toUpperCase()}</span>
            {loaded && activeSessionCount > 0 && <span className="mono shrink-0 text-micro text-[var(--status-green)]">{activeSessionCount} session{activeSessionCount === 1 ? "" : "s"}</span>}
            {activeKey === model.key && (
              <span data-local-model-active className="mono shrink-0 rounded-control bg-[rgba(var(--mode-accent-rgb),0.16)] px-1.5 py-0.5 text-micro font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]">Active</span>
            )}
          </button>
          {onUnbind && activeKey === model.key && (
            <button
              type="button"
              data-local-model-unbind={model.key}
              title="Remove this session's selection. The server keeps running for any other session using it."
              onClick={() => onUnbind(model)}
              className="mono shrink-0 rounded-control border border-[var(--border)] px-1.5 py-0.5 text-micro font-semibold uppercase tracking-[1px] text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)]"
            >
              Unbind
            </button>
          )}
          <button type="button" aria-label={model.favorite ? `Remove ${model.label} from favorites` : `Add ${model.label} to favorites`} title={model.favorite ? "Remove from favorites" : "Add to favorites"} onClick={() => onToggleFavorite?.(model)} className="flex h-6 w-6 shrink-0 items-center justify-center rounded-control opacity-70 hover:opacity-100">
            <Star size={11} fill={model.favorite ? "var(--accent-gold)" : "none"} stroke={model.favorite ? "var(--accent-gold)" : "var(--text-muted)"} />
          </button>
        </div>
      ))}
    </section>
  );
}
