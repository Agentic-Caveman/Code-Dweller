import { ChevronDown, ChevronRight, Star } from "lucide-react";
import { useState } from "react";
import {
  favoriteModels,
  groupFrontierProviders,
  PICKER_SORT_MODES,
  SORTABLE_PROVIDER_ID,
  type PickerSortMode,
} from "../chat/composer/composerModelPickerModel";
import type { CanonicalModel } from "../../models/modelCatalog";
import { FastTierBadge } from "../model/FastTierBadge";
import { ProviderLogo } from "../model/ProviderLogo";

/**
 * The Frontier tab's model list, sitting where the Local tab keeps its library:
 * a rail on the left, grouped by provider.
 *
 * Ordering, favourites and collapsing all come from the composer picker's
 * model rather than a second implementation here. They were different for a
 * while — this rail sorted alphabetically with no control, so a model released
 * this week sat between two from last year, and the only way to a favourite was
 * to remember its name. The two lists are the same question asked in two
 * places, so they answer it the same way.
 */
export function FrontierModelsSection({
  models,
  selectedKey,
  onSelect,
  onToggleFavorite,
  emptyLabel = "No frontier models connected.",
  searching = false,
}: {
  models: CanonicalModel[];
  selectedKey?: string | null;
  onSelect?: (model: CanonicalModel) => void;
  onToggleFavorite?: (model: CanonicalModel) => void;
  emptyLabel?: string;
  searching?: boolean;
}) {
  const [overrides, setOverrides] = useState<Record<string, boolean>>({});
  const [sort, setSort] = useState<PickerSortMode>("newest");
  const [favoritesOpen, setFavoritesOpen] = useState(true);
  const groups = groupFrontierProviders(models, sort);
  const favorites = favoriteModels(models);
  // The sort control is OpenRouter's, the same as in the picker: it is the one
  // list long and heterogeneous enough for the ordering to be a question.
  const showSort = groups.some((group) => group.providerId === SORTABLE_PROVIDER_ID);
  return (
    <section data-frontier-models-section data-frontier-model-count={models.length} className="flex min-w-0 flex-col gap-2">
      {showSort && (
        <div role="group" aria-label="Sort models" className="flex flex-wrap items-center gap-1 px-0.5">
          {PICKER_SORT_MODES.map((option) => (
            <button
              key={option.value}
              type="button"
              aria-pressed={sort === option.value}
              data-frontier-sort={option.value}
              onClick={() => setSort(option.value)}
              className={`mono rounded-control px-2 py-1 text-micro font-semibold uppercase tracking-[1.1px] transition ${
                sort === option.value
                  ? "bg-[rgba(var(--mode-accent-rgb),0.16)] text-[var(--mode-accent)]"
                  : "text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.05)]"
              }`}
            >
              {option.label}
            </button>
          ))}
        </div>
      )}
      {groups.length === 0 && <div className="px-1 py-2 text-ui text-[var(--text-muted)]">{emptyLabel}</div>}
      {favorites.length > 0 && (
        <div data-frontier-provider-group="favorites" data-open={favoritesOpen} className="flex min-w-0 flex-col gap-1">
          <GroupHeader
            open={favoritesOpen}
            count={favorites.length}
            label="Favorites"
            onClick={() => setFavoritesOpen((open) => !open)}
            icon={<Star size={11} className="shrink-0" fill="var(--accent-gold)" stroke="var(--accent-gold)" />}
          />
          {favoritesOpen &&
            favorites.map((model) => (
              <FrontierModelRow
                key={`favorite:${model.key}`}
                model={model}
                selected={selectedKey === model.key}
                onSelect={onSelect}
                onToggleFavorite={onToggleFavorite}
              />
            ))}
        </div>
      )}
      {groups.map((group) => {
        // Collapsed by default, every provider. Four hundred OpenRouter rows
        // pushed the short lists off the screen entirely, so the rail opened
        // on a wall of one provider's catalogue rather than on the providers.
        // A search has already narrowed the list, so it opens what it matched.
        const open = overrides[group.providerId] ?? searching;
        return (
          <div key={group.providerId} data-frontier-provider-group={group.providerId} data-open={open} className="flex min-w-0 flex-col gap-1">
            <GroupHeader
              open={open}
              count={group.models.length}
              label={group.providerLabel}
              onClick={() => setOverrides((current) => ({ ...current, [group.providerId]: !open }))}
              icon={<ProviderLogo logoKey={group.providerId} providerLabel={group.providerLabel} size="sm" />}
            />
            {open &&
              group.models.map((model) => (
                <FrontierModelRow
                  key={model.key}
                  model={model}
                  selected={selectedKey === model.key}
                  onSelect={onSelect}
                  onToggleFavorite={onToggleFavorite}
                />
              ))}
          </div>
        );
      })}
    </section>
  );
}

function GroupHeader({
  open,
  count,
  label,
  icon,
  onClick,
}: {
  open: boolean;
  count: number;
  label: string;
  icon: React.ReactNode;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-expanded={open}
      className="mono flex items-center gap-2 rounded-control px-1 py-1 text-left text-label font-semibold uppercase tracking-[1.5px] text-[var(--text-muted)] hover:bg-[rgba(231,229,224,0.05)]"
    >
      {open ? <ChevronDown size={11} className="shrink-0" /> : <ChevronRight size={11} className="shrink-0" />}
      {icon}
      <span className="min-w-0 flex-1 truncate">{label}</span>
      <span>{count}</span>
    </button>
  );
}

function FrontierModelRow({
  model,
  selected,
  onSelect,
  onToggleFavorite,
}: {
  model: CanonicalModel;
  selected: boolean;
  onSelect?: (model: CanonicalModel) => void;
  onToggleFavorite?: (model: CanonicalModel) => void;
}) {
  const reachable = model.availability === "available";
  return (
    <div className="group relative mb-1">
      <button
        type="button"
        data-frontier-model-row={model.key}
        data-active={selected}
        onClick={() => onSelect?.(model)}
        className={`w-full rounded-panel border px-3 py-2.5 text-left transition ${
          selected
            ? "border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(231,229,224,0.09)]"
            : "border-transparent bg-transparent hover:bg-[rgba(231,229,224,0.05)]"
        }`}
      >
        <div className="flex items-center gap-2 pr-4">
          <span
            aria-hidden
            className={`h-[6px] w-[6px] shrink-0 rounded-full ${reachable ? "bg-[var(--status-green)]" : "bg-[var(--text-muted)]"}`}
          />
          <span className="mono min-w-0 flex-1 truncate text-ui font-bold text-[var(--text-primary)]">{model.label}</span>
          {model.supportsFast && <FastTierBadge />}
          <span
            className={`mono shrink-0 rounded-control px-1.5 py-0.5 text-micro font-semibold uppercase tracking-[1px] ${
              model.isFree
                ? "bg-[rgba(63,185,113,0.14)] text-[var(--status-green)]"
                : model.kind === "subscription"
                ? "bg-[rgba(212,175,55,0.14)] text-[var(--accent-gold)]"
                : "bg-[rgba(var(--mode-accent-rgb),0.14)] text-[var(--mode-accent)]"
            }`}
          >
            {model.isFree ? "Free" : model.kind === "subscription" ? "Sub" : "API"}
          </span>
        </div>
        <div className="mono mt-1.5 flex items-center justify-between text-label text-[var(--text-muted)]">
          <span className="min-w-0 truncate">{model.modelId}</span>
          <span className="shrink-0">{model.contextMax ? `${model.contextMax.toLocaleString()} ctx` : model.availability}</span>
        </div>
      </button>
      <button
        type="button"
        aria-label={model.favorite ? `Remove ${model.label} from favorites` : `Add ${model.label} to favorites`}
        title={model.favorite ? "Remove from favorites" : "Add to favorites"}
        onClick={(event) => {
          event.stopPropagation();
          onToggleFavorite?.(model);
        }}
        className={`absolute right-2 top-2 flex h-5 w-5 items-center justify-center rounded-control transition ${
          model.favorite ? "opacity-100" : "opacity-0 group-hover:opacity-60 hover:!opacity-100"
        }`}
      >
        <Star size={11} fill={model.favorite ? "var(--accent-gold)" : "none"} stroke={model.favorite ? "var(--accent-gold)" : "var(--text-muted)"} />
      </button>
    </div>
  );
}
