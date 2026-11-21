import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ChevronLeft, ChevronRight, ChevronDown, CircleDashed, Plus, Search, Star } from "lucide-react";
import type { CanonicalModel } from "../../models/modelCatalog";
import {
  favoriteModels,
  filterPickerModels,
  groupFrontierProviders,
  orderLocalModels,
  PICKER_SORT_MODES,
  SORTABLE_PROVIDER_ID,
  type PickerSortMode,
} from "./composer/composerModelPickerModel";
import { FastModeToggle } from "../model/FastTierBadge";
import { ProviderLogo } from "../model/ProviderLogo";
import {
  calculateModelPickerPosition,
  MODEL_PICKER_MENU_MAX_HEIGHT,
  MODEL_PICKER_MENU_WIDTH,
} from "./composer/modelPickerPosition";

const useIsomorphicLayoutEffect = typeof window === "undefined" ? useEffect : useLayoutEffect;

export type ComposerModelRole = "caveman" | "subagent" | "both";

export interface ComposerModelPickerProps {
  models: CanonicalModel[];
  activeModelKey?: string | null;
  compact?: boolean;
  open: boolean;
  error?: string | null;
  busyKey?: string | null;
  roleChoice?: { model: CanonicalModel; kind: "local" | "frontier" } | null;
  roleLabels?: { caveman: string; subagent: string };
  /** Optional action label for pickers that add ranked models instead of binding a chat. */
  triggerLabel?: string;
  onToggle: () => void;
  onClose: () => void;
  onSelect: (model: CanonicalModel) => void;
  /** Optional surface-specific gate. Pulse uses this for verified local model
   * pre-picks; normal composer selection never supplies it. */
  modelDisabledReason?: (model: CanonicalModel) => string | null;
  onToggleFavorite: (model: CanonicalModel) => void;
  onCancelRoleChoice?: () => void;
  onChooseRole?: (role: ComposerModelRole) => void;
  /** Clear this session's effective model, even if it owns no server slot. */
  onUnbindSession?: () => void;
  /** Whether this model is marked to run fast — per model, like a favourite. */
  isModelFast?: (model: CanonicalModel) => boolean;
  /** Flip one model's mark. Absent, fast-capable rows show no ⚡. */
  onToggleFastMode?: (model: CanonicalModel) => void;
}

/**
 * What is worth saying about a model in one word.
 *
 * "AVAILABLE" sat on every installed model, which told you nothing, and
 * "UNAVAILABLE" was doing double duty for a disconnected provider and for a
 * favourite whose file had been deleted. Only states that mean something are
 * labelled; a missing file is shown by striking the row through instead.
 */
function availabilityLabel(model: CanonicalModel): string | null {
  if (model.availability === "disconnected") return "DISCONNECTED";
  if (model.availability === "capacity-exhausted") return "AT CAPACITY";
  if (model.loadedServerIds.length > 0) return `IN USE · ${model.loadedServerIds.length}`;
  return null;
}

/** Why a favourite is struck through. Only a local model is backed by a file;
 *  for a hosted one the row is a favourite the provider stopped listing, which
 *  is a catalog fact and often a transient one. */
function missingReason(model: CanonicalModel): string {
  if (model.kind === "local") return "file no longer on disk";
  return `not in ${model.providerLabel}'s catalog`;
}

function roleOptions(labels: { caveman: string; subagent: string }) {
  return [
    { value: "both" as const, label: "Both", description: "Main chat + sub-agents share this model." },
    { value: "caveman" as const, label: labels.caveman, description: "Main chat model only." },
    { value: "subagent" as const, label: labels.subagent, description: "Reserved for spawned sub-agent work." },
  ];
}

export function ComposerModelPicker({
  models,
  activeModelKey = null,
  compact = false,
  open,
  error = null,
  busyKey = null,
  roleChoice = null,
  roleLabels = { caveman: "Caveman", subagent: "Sub-agent" },
  triggerLabel,
  onToggle,
  onClose,
  onSelect,
  modelDisabledReason,
  onToggleFavorite,
  onCancelRoleChoice,
  onChooseRole,
  onUnbindSession,
  isModelFast,
  onToggleFastMode,
}: ComposerModelPickerProps) {
  // Exactly one section can be open, but clicking the open header closes it.
  const [section, setSection] = useState<"favorites" | "local" | "frontier" | null>("favorites");
  const [providerId, setProviderId] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  // Newest first is the default everywhere: a model list is read to find what
  // is new far more often than to find a name alphabetically.
  const [sort, setSort] = useState<PickerSortMode>("newest");
  const ref = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const [menuPosition, setMenuPosition] = useState<{
    left: number;
    top: number;
    width: number;
    maxHeight: number;
    placement: "above" | "below";
  } | null>(null);

  useEffect(() => {
    if (!open) return;
    const handlePointer = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!ref.current?.contains(target) && !menuRef.current?.contains(target)) onClose();
    };
    document.addEventListener("pointerdown", handlePointer);
    return () => document.removeEventListener("pointerdown", handlePointer);
  }, [onClose, open]);

  useIsomorphicLayoutEffect(() => {
    if (!open) {
      setMenuPosition(null);
      return;
    }
    const anchor = triggerRef.current;
    const menu = menuRef.current;
    if (!anchor || !menu) return;

    const updatePosition = () => {
      const anchorRect = anchor.getBoundingClientRect();
      const menuRect = menu.getBoundingClientRect();
      const next = calculateModelPickerPosition(
        anchorRect,
        { width: menuRect.width, contentHeight: Math.max(menu.scrollHeight, menuRect.height) },
        {
          width: document.documentElement.clientWidth || window.innerWidth,
          height: document.documentElement.clientHeight || window.innerHeight,
        },
      );
      setMenuPosition((current) =>
        current && current.left === next.left && current.top === next.top &&
        current.width === next.width && current.maxHeight === next.maxHeight &&
        current.placement === next.placement
          ? current
          : next,
      );
    };

    updatePosition();
    window.addEventListener("resize", updatePosition);
    // Capture scroll from nested panes too; their scrolling moves the trigger
    // even though the portalled menu is no longer inside that scroll container.
    window.addEventListener("scroll", updatePosition, true);
    const visualViewport = window.visualViewport;
    visualViewport?.addEventListener("resize", updatePosition);
    visualViewport?.addEventListener("scroll", updatePosition);

    const resizeObserver = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(updatePosition);
    for (let element: HTMLElement | null = anchor; element && element !== document.body; element = element.parentElement) {
      resizeObserver?.observe(element);
    }
    resizeObserver?.observe(menu);

    return () => {
      window.removeEventListener("resize", updatePosition);
      window.removeEventListener("scroll", updatePosition, true);
      visualViewport?.removeEventListener("resize", updatePosition);
      visualViewport?.removeEventListener("scroll", updatePosition);
      resizeObserver?.disconnect();
    };
  }, [open]);

  const visibleModels = filterPickerModels(models, query);
  const favorites = favoriteModels(visibleModels);
  const local = orderLocalModels(visibleModels);
  const providers = groupFrontierProviders(visibleModels, sort);
  // The drill-in resolves its provider against the unfiltered catalog and
  // filters that provider's own models. Resolving it against the filtered list
  // would make the view collapse back to the provider index the moment a
  // search matched nothing -- while the user was still typing it.
  const selectedProviderBase = providerId
    ? groupFrontierProviders(models, sort).find((provider) => provider.providerId === providerId) ?? null
    : null;
  const selectedProvider = selectedProviderBase
    ? { ...selectedProviderBase, models: filterPickerModels(selectedProviderBase.models, query) }
    : null;

  const renderFavoriteButton = (model: CanonicalModel) => renderModelButton(model, "favorite");
  const renderModelButton = (model: CanonicalModel, prefix: string) => {
    const selected = activeModelKey === model.key;
    const disabledReason = modelDisabledReason?.(model) ?? null;
    const unavailable = Boolean(model.missing || model.pending || disabledReason);
    const label = availabilityLabel(model);
    const status = label && model.loadedServerIds.length > 0
      ? `${label}${model.activeSessionCount > 0 ? ` · ${model.activeSessionCount} session${model.activeSessionCount === 1 ? "" : "s"}` : ""}`
      : label;
    return (
      <div key={`${prefix}:${model.key}`} className="group flex items-center gap-1" data-model-picker-row={model.key} data-model-prepick-disabled={disabledReason ? "true" : undefined}>
        <button
          type="button"
          role="menuitemradio"
          aria-checked={selected}
          // A favourite whose file is gone cannot be loaded; the star is the
          // only thing left to do with the row.
          onClick={() => {
            if (!unavailable) onSelect(model);
          }}
          aria-disabled={unavailable ? true : undefined}
          aria-busy={model.pending ? true : undefined}
          // The row truncates at this width whatever we do, so the whole name
          // and its quantisation are available on hover.
          title={[
            model.label,
            model.detail,
            // "Gone" means something different per kind: a local model is a
            // file that was deleted, a hosted one is a favourite the
            // provider's catalog no longer lists. Saying "file" for a
            // subscription row names a thing that never existed.
            model.missing ? missingReason(model) : null,
            model.pending ? "loading model catalog…" : null,
            disabledReason,
          ]
            .filter(Boolean)
            .join(" · ")}
          className={`flex min-w-0 flex-1 items-center gap-2 rounded-panel px-2.5 py-2 text-left transition ${unavailable ? "cursor-not-allowed opacity-40" : "hover:bg-[rgba(255,255,255,0.05)]"} ${selected ? "bg-[rgba(255,255,255,0.07)]" : ""}`}
        >
          <ProviderLogo logoKey={model.logoKey} providerLabel={model.providerLabel} size="sm" />
          <span className="flex min-w-0 flex-1 flex-col">
            <span
              className={`mono truncate text-meta font-semibold ${
                model.missing
                  ? "text-[var(--text-muted)] line-through"
                  : model.pending || disabledReason
                    ? "text-[var(--text-muted)]"
                    : "text-[var(--text-primary)]"
              }`}
            >
              {model.label}
            </span>
            {/* What distinguishes two builds of the same model: the
                quantisation and its size. Without them the list shows the same
                name several times over. */}
            {model.detail && (
              <span className="mono truncate text-micro text-[var(--text-muted)]">{model.detail}</span>
            )}
            {disabledReason && (
              <span className="mono text-micro leading-snug text-[var(--status-amber)]" data-model-prepick-hint={model.modelId}>
                {disabledReason}
              </span>
            )}
          </span>
          {status && (
            <span className="mono shrink-0 text-micro font-semibold text-[var(--text-secondary)]">
              {status}
            </span>
          )}
        </button>
        {/* Outside the row: the ⚡ is its own switch, and a button cannot sit
            inside the row's select button. The access badge follows it so the
            row still reads ⚡ SUB ☆. */}
        {model.supportsFast && onToggleFastMode && (
          <FastModeToggle
            enabled={isModelFast?.(model) ?? false}
            onToggle={() => onToggleFastMode(model)}
          />
        )}
        {model.kind !== "local" && <AccessPathBadge kind={model.kind} isFree={model.isFree} />}
        {/* Its own column. Overlaying the row put the star on top of the
            status text. */}
        <button
          type="button"
          aria-label={model.favorite ? `Remove ${model.label} from favorites` : `Add ${model.label} to favorites`}
          title={model.favorite ? "Remove from favorites" : "Add to favorites"}
          onClick={(event) => { event.stopPropagation(); onToggleFavorite(model); }}
          className="flex h-6 w-6 shrink-0 items-center justify-center rounded-control"
        >
          <Star size={11} fill={model.favorite ? "var(--accent-gold)" : "none"} stroke={model.favorite ? "var(--accent-gold)" : "var(--text-muted)"} />
        </button>
        {busyKey === model.key && <span className="mono shrink-0 text-micro text-[var(--text-muted)]">working…</span>}
      </div>
    );
  };

  const renderBody = () => {
    if (roleChoice) {
      return (
        <div className="p-1.5">
          <button type="button" onClick={onCancelRoleChoice} className="mono mb-1 flex items-center gap-1 px-2 py-1 text-label uppercase tracking-[1.1px] text-[var(--text-muted)]">
            <ChevronLeft size={11} /> Back
          </button>
          <div className="mono truncate px-2 pb-2 text-meta text-[var(--text-secondary)]">{roleChoice.model.label}</div>
          {roleOptions(roleLabels).map((option) => (
            <button key={option.value} type="button" disabled={Boolean(busyKey)} onClick={() => onChooseRole?.(option.value)} className="mb-1 w-full rounded-panel px-3 py-2 text-left hover:bg-[rgba(255,255,255,0.05)] disabled:opacity-50">
              <div className="text-ui font-semibold text-[var(--text-primary)]">{option.label}</div>
              <div className="mono mt-0.5 text-label text-[var(--text-muted)]">{option.description}</div>
            </button>
          ))}
        </div>
      );
    }
    if (selectedProvider) {
      return (
        <div className="p-1.5">
          <button type="button" onClick={() => setProviderId(null)} className="mono mb-1 flex items-center gap-1 px-2 py-1 text-label uppercase tracking-[1.1px] text-[var(--text-muted)]">
            <ChevronLeft size={11} /> Frontier providers
          </button>
          <div className="mono flex items-center gap-2 px-2 pb-1.5 text-label font-semibold uppercase tracking-[1.1px] text-[var(--mode-accent)]">
            <ProviderLogo logoKey={selectedProvider.providerId} providerLabel={selectedProvider.providerLabel} size="sm" />
            {selectedProvider.providerLabel}
          </div>
          {/* The provider list is where a search box is most needed and was
              the one place it did not exist: OpenRouter alone lists hundreds
              of models, and the only way through them was scrolling. */}
          <label className="mb-1.5 flex h-8 items-center gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.34)] px-2.5">
            <Search size={11} className="shrink-0 text-[var(--text-muted)]" />
            <input
              value={query}
              onChange={(event) => setQuery(event.currentTarget.value)}
              placeholder={`Search ${selectedProvider.providerLabel}…`}
              className="mono min-w-0 flex-1 border-0 bg-transparent text-meta text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </label>
          {selectedProvider.providerId === SORTABLE_PROVIDER_ID && (
          <div role="group" aria-label="Sort models" className="mb-1.5 flex flex-wrap items-center gap-1 px-0.5">
            {PICKER_SORT_MODES.map((option) => (
              <button
                key={option.value}
                type="button"
                aria-pressed={sort === option.value}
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
          {selectedProvider.models.length === 0 ? (
            <div className="px-3 py-2 text-meta text-[var(--text-muted)]">No models match “{query}”.</div>
          ) : (
            selectedProvider.models.map((model) => renderModelButton(model, "provider"))
          )}
        </div>
      );
    }
    return (
      <>
        <label className="mx-1.5 mb-1.5 flex h-8 items-center gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.34)] px-2.5">
          <Search size={11} className="shrink-0 text-[var(--text-muted)]" />
          <input value={query} onChange={(event) => setQuery(event.currentTarget.value)} placeholder="Search models…" className="mono min-w-0 flex-1 border-0 bg-transparent text-meta text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]" />
        </label>
        {activeModelKey && onUnbindSession && (
          <button type="button" data-composer-model-unbind
            disabled={Boolean(busyKey)} onClick={onUnbindSession}
            title="Remove this session's model and release its context slot. The shared server remains running."
            className="mono mb-1 w-full rounded-panel border border-[var(--border)] px-3 py-2 text-left text-meta text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)] disabled:opacity-50">
            No model · Unbind this session
          </button>
        )}
        <AccordionButton label="Favorites" open={section === "favorites"} onClick={() => setSection((current) => current === "favorites" ? null : "favorites")} />
        {section === "favorites" && (
          <div className="px-0.5">
            {favorites.length === 0 ? <div className="px-3 py-2 text-meta text-[var(--text-muted)]">No favorites yet.</div> : favorites.map(renderFavoriteButton)}
          </div>
        )}
        <AccordionButton label="Local" open={section === "local"} onClick={() => setSection((current) => current === "local" ? null : "local")} />
        {section === "local" && (
          <div className="px-0.5">
            {local.length === 0 ? <div className="px-3 py-2 text-meta text-[var(--text-muted)]">No local models found.</div> : local.map((model) => renderModelButton(model, "local"))}
          </div>
        )}
        <AccordionButton label="Frontier" open={section === "frontier"} onClick={() => setSection((current) => current === "frontier" ? null : "frontier")} />
        {section === "frontier" && (
          <div className="px-0.5">
            {providers.length === 0 ? <div className="px-3 py-2 text-meta text-[var(--text-muted)]">No frontier providers available.</div> : providers.map((provider) => (
              <button key={provider.providerId} type="button" onClick={() => setProviderId(provider.providerId)} className="flex w-full items-center gap-2 rounded-panel px-3 py-2 text-left hover:bg-[rgba(255,255,255,0.05)]">
                <ProviderLogo logoKey={provider.providerId} providerLabel={provider.providerLabel} size="sm" />
                <span className="mono min-w-0 flex-1 truncate text-meta font-semibold text-[var(--text-primary)]">{provider.providerLabel}</span>
                <span className="mono text-micro text-[var(--text-muted)]">{provider.models.length}</span>
                <ChevronRight size={12} className="text-[var(--text-muted)]" />
              </button>
            ))}
          </div>
        )}
      </>
    );
  };

  const menuElement = open ? (
    <div
      ref={menuRef}
      role="menu"
      data-composer-model-picker-menu="true"
      data-placement={menuPosition?.placement}
      style={{
        left: menuPosition?.left ?? 0,
        top: menuPosition?.top ?? 0,
        width: menuPosition?.width ?? MODEL_PICKER_MENU_WIDTH,
        maxHeight: menuPosition?.maxHeight ?? MODEL_PICKER_MENU_MAX_HEIGHT,
        visibility: menuPosition ? "visible" : "hidden",
      }}
      className="fixed z-50 max-h-[420px] w-[380px] max-w-[calc(100vw-16px)] overflow-auto rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.94)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48)] backdrop-blur-[28px]"
    >
      {error && <div className="px-3 py-2 text-meta font-semibold text-[var(--status-red)]">{error}</div>}
      {renderBody()}
    </div>
  ) : null;

  return (
    <div className="relative" ref={ref}>
      <button ref={triggerRef} type="button" data-model-picker="true" aria-expanded={open} aria-haspopup="menu" onClick={onToggle} title="Choose model" className={`flex h-7 max-w-[260px] items-center gap-1.5 rounded-panel border border-transparent bg-transparent px-2 transition hover:bg-[rgba(var(--mode-accent-rgb),0.09)] ${compact ? "w-7 justify-center px-1" : ""}`}>
        {(() => {
          const active = models.find((model) => model.key === activeModelKey);
          // No model, no logo. The placeholder used to be the word "Model",
          // which the lettered fallback rendered as "MO".
          return active ? (
            <ProviderLogo logoKey={active.logoKey} providerLabel={active.providerLabel} size="sm" />
          ) : (
            triggerLabel ? <Plus size={13} className="shrink-0 text-[var(--text-muted)]" /> : <CircleDashed size={13} className="shrink-0 text-[var(--text-muted)]" />
          );
        })()}
        {!compact && <span className="mono min-w-0 truncate text-meta font-semibold text-[var(--text-primary)]">{triggerLabel ?? models.find((model) => model.key === activeModelKey)?.label ?? "No model"}</span>}
        {!compact && <ChevronDown size={11} className="shrink-0 text-[var(--text-muted)]" />}
      </button>
      {menuElement && typeof document !== "undefined" ? createPortal(menuElement, document.body) : menuElement}
    </div>
  );
}

/** Which path a frontier model is reached by, stated on the row itself.
 *
 *  Model class and access path are independent, so the same model appears twice
 *  — Claude Opus 5 over an Anthropic API key and over Claude Pro/Max — with the
 *  same label and, because `claude-subscription` shares Anthropic's mark, the
 *  same logo. Under Frontier the provider group headers tell them apart, but
 *  Favorites is the section the picker opens on and it has no headers, so the
 *  two rows were identical and picking the wrong one surfaced as the API-key
 *  route asking for a key that was never the intent.
 *
 *  Same vocabulary and same colours as the Model Control Center's row badge:
 *  two surfaces naming one distinction should not name it twice. */
function AccessPathBadge({ kind, isFree }: { kind: "frontier" | "subscription" | string; isFree?: boolean }) {
  const subscription = kind === "subscription";
  return (
    <span
      data-model-access-path={subscription ? "subscription" : "api-key"}
      title={isFree ? "Cline free promotion; usage limits apply" : subscription ? "Reached through your subscription" : "Reached with an API key"}
      className={`mono shrink-0 rounded-control px-1 py-[1px] text-micro font-semibold uppercase tracking-[0.8px] ${
        isFree
          ? "bg-[rgba(63,185,113,0.14)] text-[var(--status-green)]"
          : subscription
          ? "bg-[rgba(212,175,55,0.14)] text-[var(--accent-gold)]"
          : "bg-[rgba(var(--mode-accent-rgb),0.14)] text-[var(--mode-accent)]"
      }`}
    >
      {isFree ? "Free" : subscription ? "Sub" : "API"}
    </span>
  );
}

function AccordionButton({ label, open, onClick }: { label: string; open: boolean; onClick: () => void }) {
  return (
    <button type="button" onClick={onClick} data-model-picker-section={label.toLowerCase()} aria-expanded={open} className="flex w-full items-center gap-2 rounded-panel px-2.5 py-2 text-left text-label font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.04)]">
      <ChevronDown size={11} className={open ? "rotate-0" : "-rotate-90"} />
      {label}
    </button>
  );
}
