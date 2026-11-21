import { useEffect, useRef, useState } from "react";
import { ArrowDown, ArrowUp, Trash2 } from "lucide-react";
import { ComposerModelPicker } from "./chat/ComposerModelPicker";
import { ProviderLogo } from "./model/ProviderLogo";
import { Dropdown } from "./ui/Dropdown";
import type { CanonicalModel } from "../models/modelCatalog";
import type { SoulModelPreference, SoulView } from "../ipc/souls";
import { getLocalModelPrepickStatuses, type LocalModelPrepickStatuses } from "../ipc/modelProfiles";
import { LOCAL_PULSE_PREPICK_HINT, localPulsePrepickEligibility } from "./PulsePanel";
import { useModelCatalogStore } from "../models/modelCatalogStore";
import { useFavoritesStore } from "../stores/favoritesStore";
import { useModelControlStore } from "../stores/modelControlStore";
import { useFrontierStore } from "../stores/frontierStore";
import { useSubscriptionStore } from "../stores/subscriptionStore";
import { useActiveModelStore } from "../stores/activeModelStore";
import { useWorkshopStore } from "../stores/workshopStore";
import {
  reasoningAutoDescription,
  reasoningPickerOptionLabel,
  reasoningPickerOptions,
  reasoningSelectionForControl,
  resolveReasoningCapabilityView,
  type LocalReasoningCapability,
} from "../lib/reasoningEfforts";

export const SOUL_NO_MODEL_PREFERENCE = "No model preference — use the session's selected model.";
export const SOUL_LOCAL_PREPICK_HINT = "Load this model successfully once in Model Control Center before selecting it for this Soul.";

function soulLocalPrepickEligibility(model: CanonicalModel, statuses: LocalModelPrepickStatuses | null) {
  const result = localPulsePrepickEligibility(model, statuses);
  if (result.ready) return result;
  return { ready: false as const, reason: result.reason.replace(LOCAL_PULSE_PREPICK_HINT, SOUL_LOCAL_PREPICK_HINT) };
}

/** The same Pulse pre-pick gate, without Pulse's role chooser. A local
 * model's GGUF contextLength is never used as its scheduled model context. */
export function soulPreferenceForModel(
  model: CanonicalModel,
  statuses: LocalModelPrepickStatuses | null,
  previous?: SoulModelPreference | null,
): { preference: SoulModelPreference; error: null } | { preference: null; error: string } {
  if (model.missing || model.pending || model.availability !== "available") {
    return { preference: null, error: `${model.label} is unavailable. Restore or reconnect the model before selecting it.` };
  }
  const eligible = soulLocalPrepickEligibility(model, statuses);
  if (!eligible.ready) return { preference: null, error: eligible.reason };
  const existing = previous?.modelBinding;
  const sameModel = existing?.kind === model.kind && existing.providerId === model.providerId && existing.modelId === model.modelId;
  return {
    preference: {
      modelBinding: {
        kind: model.kind,
        providerId: model.providerId,
        modelId: model.modelId,
        // Pulse's local readiness helper returns a placeholder of 1 for
        // frontier models without a catalog context window. A Soul snapshot
        // must not persist that as a one-token usable model; follow the
        // composer's existing remote-model default instead.
        contextMax: model.kind === "local" ? eligible.contextMax : model.contextMax ?? 128_000,
      },
      reasoningEffort: sameModel ? previous?.reasoningEffort ?? null : null,
    },
    error: null,
  };
}

function preferenceModelKey(preference: SoulModelPreference): string {
  const binding = preference.modelBinding;
  return `${binding.kind === "api_key" ? "frontier" : binding.kind}:${binding.providerId}:${binding.modelId}`;
}

function refreshSoulModelCatalogs(): void {
  if (!useModelControlStore.getState().state) {
    void useModelControlStore.getState().refresh(false).catch(() => undefined);
  }
  void useFrontierStore.getState().refresh().catch(() => undefined);
  const subscription = useSubscriptionStore.getState();
  void subscription.refresh().catch(() => undefined);
  void subscription.refreshModels().catch(() => undefined);
}

/** Priority rank is array order; no per-role grouping exists for Souls. */
export function reorderSoulModelPreferences(
  preferences: readonly SoulModelPreference[], from: number, delta: -1 | 1,
): SoulModelPreference[] {
  const to = from + delta;
  const ranked = [...preferences];
  if (from < 0 || from >= ranked.length || to < 0 || to >= ranked.length) return ranked;
  [ranked[from], ranked[to]] = [ranked[to], ranked[from]];
  return ranked;
}

export function SoulModelPreferencePicker({ soul }: { soul: SoulView }) {
  const catalog = useModelCatalogStore((state) => state.catalog);
  const toggleFavorite = useFavoritesStore((state) => state.toggleModel);
  const activeStatuses = useActiveModelStore((state) => state.bySession);
  const busy = useWorkshopStore((state) => state.soulModelBusy[soul.id] ?? false);
  const saveError = useWorkshopStore((state) => state.soulModelErrors[soul.id]);
  const save = useWorkshopStore((state) => state.setSoulModelPreferences);
  const [open, setOpen] = useState(false);
  const [pickerError, setPickerError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const requestInFlight = useRef(false);
  const [prepickSnapshot, setPrepickSnapshot] = useState<{
    catalogModels: CanonicalModel[];
    statuses: LocalModelPrepickStatuses;
  } | null>(null);
  const localStatuses = prepickSnapshot?.catalogModels === catalog.models ? prepickSnapshot.statuses : null;
  const blocked = busy || pending;
  // Accept an old SoulView during transition; the new backend always returns modelPreferences.
  const preferences = soul.modelPreferences ?? (soul.modelPreference ? [soul.modelPreference] : []);

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    setPrepickSnapshot(null);
    void getLocalModelPrepickStatuses()
      .then((statuses) => {
        if (!cancelled) setPrepickSnapshot({ catalogModels: catalog.models, statuses });
      })
      .catch(() => {
        // A status lookup failure must not permit raw GGUF context lengths.
        if (!cancelled) setPrepickSnapshot(null);
      });
    return () => { cancelled = true; };
  }, [open, catalog.models]);

  const modelDisabledReason = (model: CanonicalModel): string | null => {
    if (model.kind !== "local") return null;
    const result = soulLocalPrepickEligibility(model, localStatuses);
    return result.ready ? null : result.reason;
  };

  const localCapabilityFor = (model: CanonicalModel | null): LocalReasoningCapability | null => {
    if (model?.kind !== "local") return null;
    for (const status of Object.values(activeStatuses)) {
      if (status?.loaded && status.route === "local" && status.modelId === model.modelId) {
        return status.localReasoning ?? null;
      }
    }
    return null;
  };

  /** Every write rechecks local profiles and contextMax. This also detects a
   * local model that became stale after its row was first added. */
  async function verifiedPreferences(next: readonly SoulModelPreference[]): Promise<
    { preferences: SoulModelPreference[]; error: null } | { preferences: null; error: string }
  > {
    if (!next.some((entry) => entry.modelBinding.kind === "local")) {
      return { preferences: [...next], error: null };
    }
    try {
      const statuses = await getLocalModelPrepickStatuses();
      setPrepickSnapshot({ catalogModels: catalog.models, statuses });
      const verified: SoulModelPreference[] = [];
      for (const entry of next) {
        if (entry.modelBinding.kind !== "local") {
          verified.push(entry);
          continue;
        }
        const check = soulLocalPrepickEligibility(
          { kind: "local", modelId: entry.modelBinding.modelId } as CanonicalModel, statuses,
        );
        if (!check.ready) {
          return { preferences: null, error: entry.modelBinding.modelId + ": " + check.reason };
        }
        verified.push({ ...entry, modelBinding: { ...entry.modelBinding, contextMax: check.contextMax } });
      }
      return { preferences: verified, error: null };
    } catch {
      setPrepickSnapshot(null);
      return { preferences: null, error: "Could not verify local model readiness. Load it successfully in Model Control Center before choosing it." };
    }
  }

  async function persistPreferences(next: SoulModelPreference[]): Promise<boolean> {
    if (busy || requestInFlight.current) return false;
    requestInFlight.current = true;
    setPending(true);
    try {
      const verified = await verifiedPreferences(next);
      if (verified.error || !verified.preferences) {
        setPickerError(verified.error ?? "A model is not ready for this Soul.");
        return false;
      }
      setPickerError(null);
      return await save(soul.id, verified.preferences);
    } finally {
      requestInFlight.current = false;
      setPending(false);
    }
  }

  async function chooseModel(model: CanonicalModel) {
    if (busy || requestInFlight.current) return;
    if (preferences.some((entry) => preferenceModelKey(entry) === model.key)) {
      setPickerError(model.label + " is already in this Soul's fallback list.");
      return;
    }
    const result = soulPreferenceForModel(model, localStatuses);
    if (result.error || !result.preference) {
      setPickerError(result.error ?? "Model is not ready for this Soul.");
      return;
    }
    if (await persistPreferences([...preferences, result.preference])) setOpen(false);
  }

  return (
    <div data-soul-model-preference={soul.id} className="space-y-1.5">
      <div className="flex items-center justify-between gap-2">
        <div className="mono text-label font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">Model preference</div>
        {preferences.length > 1 && <span className="mono text-micro text-[var(--text-muted)]">Priority order · fallback top to bottom</span>}
      </div>
      <div className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1">
        {preferences.length === 0 && (
          <div className="py-2 text-meta text-[var(--text-muted)]">{SOUL_NO_MODEL_PREFERENCE}</div>
        )}
        {preferences.map((entry, index) => {
          const modelKey = preferenceModelKey(entry);
          const model = catalog.modelsByKey[modelKey] ?? null;
          const isLocal = entry.modelBinding.kind === "local";
          const localReadiness = isLocal
            ? soulLocalPrepickEligibility({ kind: "local", modelId: entry.modelBinding.modelId } as CanonicalModel, localStatuses)
            : null;
          const localUnverifiedReason = localReadiness && !localReadiness.ready ? localReadiness.reason : null;
          const modelRoute = isLocal ? "local" : entry.modelBinding.kind === "api_key" ? "frontier" : entry.modelBinding.kind;
          const capability = resolveReasoningCapabilityView(
            modelRoute,
            model ?? undefined,
            localCapabilityFor(model),
            entry.modelBinding.providerId,
          );
          const reasoningOptions = capability.control.kind === "level" ? reasoningPickerOptions(capability.options) : [];
          const stored = entry.reasoningEffort ?? "";
          const selectedReasoning = reasoningSelectionForControl(capability.control, stored);
          const outsideOptions = selectedReasoning.kind === "retained-unavailable";
          const invalidChoice = capability.state === "supported" && outsideOptions;
          const storedLabel = capability.state === "unknown" ? "unverified" : capability.state === "unsupported" ? "not supported" : "unavailable";
          const label = model?.label ?? entry.modelBinding.modelId;
          return (
            <div key={modelKey} data-soul-model-rank={index + 1} data-soul-local-unverified={localUnverifiedReason ? "true" : undefined} className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1.5 border-b border-[var(--glass-border)] py-2 last:border-b-0">
              <span className="mono w-5 shrink-0 text-center text-meta tabular-nums text-[var(--text-muted)]">{index + 1}</span>
              {model && <ProviderLogo logoKey={model.logoKey} providerLabel={model.providerLabel} size="sm" />}
              <div className="min-w-[150px] flex-1">
                <div className="truncate text-ui font-semibold text-[var(--text-primary)]" title={entry.modelBinding.modelId}>{label}</div>
                <div className="mono truncate text-micro text-[var(--text-muted)]">{model?.providerLabel ?? entry.modelBinding.providerId}</div>
              </div>
              {reasoningOptions.length > 0 || outsideOptions ? (
                <Dropdown
                  ariaLabel={"Model " + (index + 1) + " reasoning for Soul " + soul.displayName}
                  disabled={blocked}
                  value={stored}
                  onChange={(reasoningEffort) => { void persistPreferences(preferences.map((item, i) => i === index ? { ...item, reasoningEffort: reasoningEffort || null } : item)); }}
                  options={[
                    { value: "", label: `Auto — ${reasoningAutoDescription(modelRoute)}` },
                    ...(outsideOptions ? [{ value: stored, label: stored + " (" + storedLabel + ")" }] : []),
                    ...reasoningOptions.map((effort) => ({ value: effort, label: reasoningPickerOptionLabel(effort, modelRoute) })),
                  ]}
                  className="w-[116px] shrink-0"
                  triggerClassName="!min-w-0 !border-transparent !bg-transparent px-1.5 text-meta"
                />
              ) : (
                <span className="w-[116px] shrink-0 truncate px-1.5 text-meta text-[var(--text-muted)]" title={capability.control.kind === "budget" ? "Numeric reasoning budget is configured in Model Control Center" : capability.state === "unknown" ? "Reasoning choices have not been discovered for this model" : "Model does not expose a reasoning control"}>
                  {capability.control.kind === "budget" ? "Native budget" : capability.state === "unknown" ? "Auto · unknown" : "Auto"}
                </span>
              )}
              <div className="flex shrink-0 items-center gap-1">
                <button type="button" disabled={blocked || index === 0} title="Move model up" aria-label={"Move " + label + " up in Soul " + soul.displayName} onClick={() => { void persistPreferences(reorderSoulModelPreferences(preferences, index, -1)); }} className="rounded-control p-1 text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)] disabled:opacity-30"><ArrowUp size={13} /></button>
                <button type="button" disabled={blocked || index === preferences.length - 1} title="Move model down" aria-label={"Move " + label + " down in Soul " + soul.displayName} onClick={() => { void persistPreferences(reorderSoulModelPreferences(preferences, index, 1)); }} className="rounded-control p-1 text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)] disabled:opacity-30"><ArrowDown size={13} /></button>
                <button type="button" disabled={blocked} title="Remove model" aria-label={"Remove " + label + " from Soul " + soul.displayName} onClick={() => { void persistPreferences(preferences.filter((_, i) => i !== index)); }} className="rounded-control p-1 text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)] disabled:opacity-30"><Trash2 size={13} /></button>
              </div>
              {invalidChoice && <div className="basis-full pl-7 text-micro text-[var(--status-amber)]">Reasoning “{stored}” is unavailable. Select Auto or a supported option.</div>}
              {localUnverifiedReason && <div className="basis-full pl-7 text-micro text-[var(--status-amber)]">Unverified local model: {localUnverifiedReason}</div>}
            </div>
          );
        })}
        <div className={"py-1.5 " + (blocked ? "pointer-events-none opacity-40" : "")}>
          <ComposerModelPicker
            models={catalog.models}
            triggerLabel="Add model"
            open={open}
            roleChoice={null}
            error={pickerError ?? saveError}
            modelDisabledReason={modelDisabledReason}
            onToggle={() => {
              if (blocked || requestInFlight.current) return;
              if (!open) {
                refreshSoulModelCatalogs();
                setPrepickSnapshot(null);
              }
              setPickerError(null);
              setOpen(!open);
            }}
            onClose={() => { setOpen(false); setPickerError(null); }}
            onSelect={(model) => { void chooseModel(model); }}
            onToggleFavorite={toggleFavorite}
          />
        </div>
      </div>
      {pickerError && !open && <div role="alert" className="text-meta text-[var(--status-amber)]">{pickerError}</div>}
      {saveError && <div role="alert" className="text-meta text-[var(--status-red)]">{saveError}</div>}
      {blocked && <div className="mono text-micro text-[var(--text-muted)]">Checking or saving Soul model preferences…</div>}
    </div>
  );
}
