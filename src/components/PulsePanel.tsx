import { useCallback, useEffect, useMemo, useState } from "react";
import { ArrowDown, ArrowUp, Clock, Info, Pencil, Pause, Play, Plus, RotateCw, Trash2 } from "lucide-react";
import { ensurePulseSubscription, usePulseStore } from "../stores/pulseStore";
import type { Pulse, PulseBehaviorId, PulseMode, PulseModelRoutingEntry, PulseRunStatus } from "../ipc/pulse";
import { useModelCatalogStore } from "../models/modelCatalogStore";
import { useFavoritesStore } from "../stores/favoritesStore";
import { useActiveModelStore } from "../stores/activeModelStore";
import { useModelControlStore } from "../stores/modelControlStore";
import { useFrontierStore } from "../stores/frontierStore";
import { useSubscriptionStore } from "../stores/subscriptionStore";
import { ComposerModelPicker } from "./chat/ComposerModelPicker";
import { Dropdown } from "./ui/Dropdown";
import { modeTheme } from "../lib/modeTheme";
import { ProviderLogo } from "./model/ProviderLogo";
import type { CanonicalModel } from "../models/modelCatalog";
import { getLocalModelPrepickStatuses, type LocalModelPrepickStatus, type LocalModelPrepickStatuses } from "../ipc/modelProfiles";
import {
  reasoningAutoDescription,
  reasoningPickerOptionLabel,
  reasoningPickerOptions,
  resolveReasoningCapabilityView,
  reasoningSelectionForControl,
  type LocalReasoningCapability,
} from "../lib/reasoningEfforts";
import { addOrUpdatePulseModel, pulseModelRoutingFrom, reorderPulseModel, replacePulseModelLane, routingModelKey, splitPulseModelRouting, type PulseRoutingLane } from "./pulseModelRouting";
import { openSessionInFocusedSurface } from "../stores/sessionCatalog";

export { pulseModelRoutingFrom } from "./pulseModelRouting";

export const LOCAL_PULSE_PREPICK_HINT = "Load this model successfully once in Model Control Center before adding it to Pulse.";

/** Fail closed until the backend has attested a successful load and supplied
 * the validated saved ctxSize. GGUF contextLength is never an authority here. */
export function localPulsePrepickEligibility(
  model: CanonicalModel,
  statuses: LocalModelPrepickStatuses | null,
): { ready: true; contextMax: number } | { ready: false; reason: string } {
  if (model.kind !== "local") return { ready: true, contextMax: model.contextMax ?? 1 };
  const status: LocalModelPrepickStatus | undefined = statuses?.[model.modelId];
  if (status?.ready === true && typeof status.contextMax === "number" && Number.isSafeInteger(status.contextMax) && status.contextMax > 0) {
    return { ready: true, contextMax: status.contextMax! };
  }
  const issue = status?.reason?.trim().toLowerCase();
  const detail = issue === "profile_changed"
    ? "Model profile changed since the last successful load. Load it again in Model Control Center to verify the new settings."
      : issue === "profile_missing" || issue === "no_profile"
      ? "No verified model profile is available."
      : issue === "invalid_profile"
        ? "The saved model profile is invalid. Fix and successfully load it in Model Control Center."
      : issue === "never_loaded" || issue === "not_loaded" || issue === "not_validated"
        ? "This model has not been successfully loaded with its saved settings."
        : status?.ready && (typeof status.contextMax !== "number" || !Number.isSafeInteger(status.contextMax) || status.contextMax <= 0)
          ? "The validated context size is missing or invalid."
          : null;
  return { ready: false, reason: detail ? `${detail} ${LOCAL_PULSE_PREPICK_HINT}` : LOCAL_PULSE_PREPICK_HINT };
}

/** Rebinds even an existing selected route to the backend-verified ctxSize. */
function addVerifiedPulseModel(
  current: PulseModelRoutingEntry[], model: CanonicalModel, role: PulseModelRoutingEntry["role"],
): PulseModelRoutingEntry[] {
  const next = addOrUpdatePulseModel(current, model, role);
  if (model.kind !== "local") return next;
  return next.map((entry) => entry.role === role && routingModelKey(entry) === model.key
    ? { ...entry, modelBinding: { ...entry.modelBinding, contextMax: model.contextMax! } }
    : entry);
}

export function validatePulsePrepickedRoutes(
  routes: readonly PulseModelRoutingEntry[], statuses: LocalModelPrepickStatuses | null,
): { routes: PulseModelRoutingEntry[]; error: string | null } {
  const resolved: PulseModelRoutingEntry[] = [];
  for (const entry of routes) {
    if (entry.modelBinding.kind !== "local") {
      resolved.push({ ...entry });
      continue;
    }
    const check = localPulsePrepickEligibility({ kind: "local", modelId: entry.modelBinding.modelId } as CanonicalModel, statuses);
    if (!check.ready) return { routes: [], error: `${entry.modelBinding.modelId}: ${check.reason}` };
    resolved.push({ ...entry, modelBinding: { ...entry.modelBinding, contextMax: check.contextMax } });
  }
  return { routes: resolved, error: null };
}

const STATUS_LABELS: Record<PulseRunStatus, string> = {
  queued: "queued",
  skipped_busy: "skipped",
  deferred: "deferred",
  running: "running",
  completed: "completed",
  failed: "failed",
  needs_review: "review",
  cancelled: "cancelled",
};

function formatTime(value: string | null) {
  if (!value) return "-";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
}

function intervalLabel(pulse: Pulse) {
  return `${pulse.intervalCount} ${pulse.intervalUnit}`;
}

function statusTone(status: PulseRunStatus) {
  if (status === "failed") return "var(--status-red)";
  if (status === "deferred" || status === "skipped_busy") return "var(--status-amber)";
  if (status === "completed" || status === "needs_review") return "var(--status-green)";
  return "var(--accent-blue)";
}

/** Same three interaction modes as the composer, independently stored on the
 * Pulse rather than changing the currently focused chat's mode. */
export function PulseInteractionModePicker({
  value,
  onChange,
  disabled = false,
}: {
  value: PulseMode;
  onChange: (mode: PulseMode) => void;
  disabled?: boolean;
}) {
  return (
    <div data-pulse-interaction-mode={value} className="space-y-1">
      <div className="mono text-label font-semibold uppercase tracking-[0.8px] text-[var(--text-muted)]">Interaction mode</div>
      <Dropdown<PulseMode>
        ariaLabel="Pulse interaction mode"
        value={value}
        onChange={onChange}
        disabled={disabled}
        options={(["caveman", "agentic", "code"] as const).map((mode) => ({ value: mode, label: modeTheme[mode].label }))}
        className="w-full min-w-0"
      />
    </div>
  );
}

/** Reusable by the compact Pulse panel and the Workshop Pulse form. The
 * composer owns the source ordering, provider grouping, favorites and search;
 * Pulse only owns its independently ordered fallback list. */
export function PulseModelRoutingPicker({
  value,
  onChange,
  disabled = false,
}: {
  value: PulseModelRoutingEntry[];
  onChange: (value: PulseModelRoutingEntry[]) => void;
  disabled?: boolean;
}) {
  const catalog = useModelCatalogStore((state) => state.catalog);
  const toggleModelFavorite = useFavoritesStore((state) => state.toggleModel);
  const activeStatuses = useActiveModelStore((state) => state.bySession);
  const [pickerLane, setPickerLane] = useState<PulseRoutingLane | null>(null);
  const [roleChoice, setRoleChoice] = useState<CanonicalModel | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [prepickSnapshot, setPrepickSnapshot] = useState<{
    catalogModels: CanonicalModel[]; statuses: LocalModelPrepickStatuses;
  } | null>(null);
  const localStatuses = prepickSnapshot?.catalogModels === catalog.models ? prepickSnapshot.statuses : null;
  const lanes = splitPulseModelRouting(value);

  // Only Pulse pre-picks request this status. Every open/refresh invalidates
  // the prior snapshot immediately: pending, failed and stale requests all
  // remain unselectable rather than falling back to raw GGUF context lengths.
  useEffect(() => {
    if (!pickerLane) return;
    let cancelled = false;
    setPrepickSnapshot(null);
    void getLocalModelPrepickStatuses()
      .then((statuses) => { if (!cancelled) setPrepickSnapshot({ catalogModels: catalog.models, statuses }); })
      .catch(() => { if (!cancelled) setPrepickSnapshot(null); });
    return () => { cancelled = true; };
  }, [pickerLane, catalog.models]);

  const localEligibility = (model: CanonicalModel) => localPulsePrepickEligibility(model, localStatuses);
  const modelDisabledReason = (model: CanonicalModel) => {
    if (model.kind !== "local") return null;
    const result = localEligibility(model);
    return result.ready ? null : result.reason;
  };

  const refreshCatalogs = () => {
    if (!useModelControlStore.getState().state) void useModelControlStore.getState().refresh(false).catch(() => undefined);
    void useFrontierStore.getState().refresh().catch(() => undefined);
    const subscription = useSubscriptionStore.getState();
    void subscription.refresh().catch(() => undefined);
    void subscription.refreshModels().catch(() => undefined);
  };

  const localCapabilityFor = (model: CanonicalModel): LocalReasoningCapability | null => {
    if (model.kind !== "local") return null;
    for (const status of Object.values(activeStatuses)) {
      if (status?.loaded && status.route === "local" && status.modelId === model.modelId) {
        return status.localReasoning ?? null;
      }
    }
    return null;
  };

  const chooseModel = (model: CanonicalModel, lane: PulseRoutingLane) => {
    if (model.missing || model.pending || model.availability !== "available") {
      setError(`${model.label} is unavailable. Connect the provider or restore the model before selecting it.`);
      return;
    }
    // Defensive gate: the picker also disables the row, but stale callbacks,
    // keyboard selection or direct calls must never bypass local readiness.
    const eligibility = localEligibility(model);
    if (!eligibility.ready) {
      setError(eligibility.reason);
      return;
    }
    const verifiedModel = model.kind === "local" ? { ...model, contextMax: eligibility.contextMax } : model;
    if (lane === "subagent") {
      onChange(addVerifiedPulseModel(value, verifiedModel, "subagent"));
      setPickerLane(null);
      setRoleChoice(null);
    } else {
      // ComposerModelPicker's generic three-role page is not suitable for
      // Pulse's Main list. Show only Caveman and Both below instead.
      setRoleChoice(verifiedModel);
    }
    setError(null);
  };

  const chooseRole = (role: "caveman" | "both") => {
    if (!roleChoice) return;
    const eligibility = localEligibility(roleChoice);
    if (!eligibility.ready) {
      setRoleChoice(null);
      setError(eligibility.reason);
      return;
    }
    const verifiedModel = roleChoice.kind === "local" ? { ...roleChoice, contextMax: eligibility.contextMax } : roleChoice;
    onChange(addVerifiedPulseModel(value, verifiedModel, role));
    setRoleChoice(null);
    setPickerLane(null);
    setError(null);
  };

  return (
    <div data-pulse-model-routing="true" data-pulse-model-selector="true" className="space-y-3">
      {(["main", "subagent"] as const).map((lane) => {
        const ranked = lanes[lane];
        const updateLane = (entries: PulseModelRoutingEntry[]) => onChange(replacePulseModelLane(value, lane, entries));
        return <section key={lane} data-pulse-model-lane={lane} className={`space-y-1.5 ${lane === "subagent" ? "border-t border-[var(--glass-border)] pt-3" : ""}`}>
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-1.5">
              <span className="text-ui font-semibold text-[var(--text-primary)]">{lane === "main" ? "Main agent" : "Sub-agents"}</span>
              {lane === "main" && <span title="A Main model set to Both also runs Sub-agents while it is active, overriding the separate Sub-agent list."><Info size={12} className="text-[var(--text-muted)]" /></span>}
            </div>
            {ranked.length > 1 && <span className="mono text-micro text-[var(--text-muted)]">Priority order</span>}
          </div>
          {ranked.length === 0 && lane === "subagent" && <p className="text-meta text-[var(--text-muted)]">No separate models configured. Main models set to Both handle Sub-agent work.</p>}
          {ranked.map((entry, index) => {
        const modelKey = routingModelKey(entry);
        const model = catalog.modelsByKey[modelKey];
        const isLocal = entry.modelBinding.kind === "local";
        const localReadiness = isLocal
          ? localPulsePrepickEligibility({ kind: "local", modelId: entry.modelBinding.modelId } as CanonicalModel, localStatuses)
          : null;
        const localUnverifiedReason = localReadiness && !localReadiness.ready ? localReadiness.reason : null;
        const modelRoute = isLocal ? "local" : entry.modelBinding.kind === "api_key" ? "frontier" : entry.modelBinding.kind;
        const capability = resolveReasoningCapabilityView(
          modelRoute,
          model,
          model ? localCapabilityFor(model) : null,
          entry.modelBinding.providerId,
        );
        const reasoningOptions = capability.control.kind === "level" ? reasoningPickerOptions(capability.options) : [];
        const stored = entry.reasoningEffort ?? "";
        const selection = reasoningSelectionForControl(capability.control, stored);
        const storedOutsideOptions = selection.kind === "retained-unavailable";
        const invalidChoice = capability.state === "supported" && storedOutsideOptions;
        const storedLabel = capability.state === "unknown" ? "unverified" : capability.state === "unsupported" ? "not supported" : "unavailable";
        return (
          <div key={modelKey} data-pulse-model-rank={index + 1} data-pulse-local-unverified={localUnverifiedReason ? "true" : undefined} className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1.5 border-b border-[var(--glass-border)] py-2 last:border-b-0">
            <span className="mono w-5 shrink-0 text-center text-meta tabular-nums text-[var(--text-muted)]">{index + 1}</span>
            {model && <ProviderLogo logoKey={model.logoKey} providerLabel={model.providerLabel} size="sm" />}
            <div className="min-w-[150px] flex-1">
              <div className="truncate text-ui font-semibold text-[var(--text-primary)]" title={model?.label ?? entry.modelBinding.modelId}>{model?.label ?? entry.modelBinding.modelId}</div>
              <div className="mono truncate text-micro text-[var(--text-muted)]">{model?.providerLabel ?? entry.modelBinding.providerId}</div>
            </div>
            {lane === "main" && <Dropdown<"both" | "caveman">
              ariaLabel={`Model ${index + 1} role`}
              disabled={disabled}
              value={entry.role === "both" ? "both" : "caveman"}
              onChange={(role) => updateLane(ranked.map((item, i) => i === index ? { ...item, role } : item))}
              options={[{ value: "both", label: "Both" }, { value: "caveman", label: "Caveman" }]}
              className="w-[116px] shrink-0"
              triggerClassName="!min-w-0 !border-transparent !bg-transparent px-1.5 text-meta"
            />}
            {reasoningOptions.length > 0 || storedOutsideOptions ? (
              <Dropdown
                ariaLabel={`Model ${index + 1} reasoning`}
                disabled={disabled}
                value={stored}
                onChange={(reasoningEffort) => updateLane(ranked.map((item, i) => i === index ? { ...item, reasoningEffort: reasoningEffort || null } : item))}
                options={[
                  { value: "", label: `Auto — ${reasoningAutoDescription(modelRoute)}` },
                  ...(storedOutsideOptions ? [{ value: stored, label: `${stored} (${storedLabel})` }] : []),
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
              <button type="button" disabled={disabled || index === 0} title="Move model up" aria-label={`Move ${model?.label ?? entry.modelBinding.modelId} up in ${lane}`} onClick={() => updateLane(reorderPulseModel(ranked, index, -1))} className="rounded-control p-1 text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)] disabled:opacity-30"><ArrowUp size={13} /></button>
              <button type="button" disabled={disabled || index === ranked.length - 1} title="Move model down" aria-label={`Move ${model?.label ?? entry.modelBinding.modelId} down in ${lane}`} onClick={() => updateLane(reorderPulseModel(ranked, index, 1))} className="rounded-control p-1 text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)] disabled:opacity-30"><ArrowDown size={13} /></button>
              <button type="button" disabled={disabled} title="Remove model" aria-label={`Remove ${model?.label ?? entry.modelBinding.modelId} from ${lane}`} onClick={() => updateLane(ranked.filter((_, i) => i !== index))} className="rounded-control p-1 text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)] disabled:opacity-30"><Trash2 size={13} /></button>
            </div>
            {invalidChoice && <div className="basis-full pl-7 text-micro text-[var(--status-amber)]">Reasoning “{stored}” is unavailable. Select Auto or a supported option.</div>}
            {localUnverifiedReason && <div className="basis-full pl-7 text-micro text-[var(--status-amber)]">Unverified local model: {localUnverifiedReason}</div>}
          </div>
        );
          })}
          <div className={disabled ? "pointer-events-none opacity-40" : ""}>
        <ComposerModelPicker
          models={catalog.models}
          triggerLabel={lane === "main" ? "Add main model" : "Add sub-agent model"}
          open={pickerLane === lane && roleChoice === null}
          roleChoice={null}
          error={pickerLane === lane ? error : null}
          modelDisabledReason={modelDisabledReason}
          onToggle={() => { setPrepickSnapshot(null); if (pickerLane !== lane) refreshCatalogs(); setPickerLane((open) => open === lane ? null : lane); setRoleChoice(null); setError(null); }}
          onClose={() => { setPickerLane(null); setRoleChoice(null); setError(null); }}
          onSelect={(model) => chooseModel(model, lane)}
          onToggleFavorite={toggleModelFavorite}
        />
          </div>
          {lane === "main" && roleChoice && pickerLane === "main" && (
            <div data-pulse-main-role-choice="true" className="space-y-1.5 py-1">
              <div className="mb-1 truncate text-meta text-[var(--text-secondary)]">{roleChoice.label} · Use model for</div>
              <div className="flex gap-2">
                <button type="button" disabled={disabled} onClick={() => chooseRole("both")} className="rounded-panel bg-[rgba(255,255,255,0.06)] px-3 py-1.5 text-ui text-[var(--text-primary)] hover:bg-[rgba(255,255,255,0.10)]">Both</button>
                <button type="button" disabled={disabled} onClick={() => chooseRole("caveman")} className="rounded-panel bg-[rgba(255,255,255,0.06)] px-3 py-1.5 text-ui text-[var(--text-primary)] hover:bg-[rgba(255,255,255,0.10)]">Caveman</button>
                <button type="button" disabled={disabled} onClick={() => { setRoleChoice(null); setPickerLane("main"); }} className="rounded-panel px-3 py-1.5 text-ui text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.05)]">Back</button>
              </div>
            </div>
          )}
        </section>;
      })}
    </div>
  );
}

export function PulsePanel() {
  const { pulses, runs, behaviors, loaded, loading, lastError, loadSnapshot, createPulse, updatePulse, setEnabled, deletePulse, runNow } =
    usePulseStore();
  const [creating, setCreating] = useState(false);
  const [title, setTitle] = useState("Custom pulse");
  const [description, setDescription] = useState("");
  const [intervalCount, setIntervalCount] = useState(1);
  const [intervalUnit, setIntervalUnit] = useState<"minutes" | "hours" | "days">("hours");
  const [interactionMode, setInteractionMode] = useState<PulseMode>("caveman");
  const [modelRouting, setModelRouting] = useState<PulseModelRoutingEntry[]>([]);
  const [permissionMode, setPermissionMode] = useState<"" | "autonomous" | "fafo">("");
  const [editingPulse, setEditingPulse] = useState<string | null>(null);
  const [editingInteractionMode, setEditingInteractionMode] = useState<PulseMode>("caveman");
  const [editingModelRouting, setEditingModelRouting] = useState<PulseModelRoutingEntry[]>([]);
  const [mutationError, setMutationError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  // Opening a session from Pulse targets the surface on screen. Presentation
  // choice about where to open, not an ownership claim about the session.
  const loadSessionById = useCallback(async (sessionId: string) => {
    await openSessionInFocusedSurface(sessionId, { refreshFromDisk: true });
  }, []);

  useEffect(() => {
    ensurePulseSubscription();
  }, []);

  const availableBehavior = useMemo(
    () => behaviors.find((behavior) => behavior.id === "custom_task") ?? behaviors.find((behavior) => behavior.available),
    [behaviors],
  );
  const runningCount = pulses.filter((pulse) => pulse.enabled).length;

  async function validatedPulseRoutes(routes: PulseModelRoutingEntry[]): Promise<PulseModelRoutingEntry[] | null> {
    if (!routes.some((entry) => entry.modelBinding.kind === "local")) return routes;
    // Recheck at submission even when a previously-open picker declared a
    // model ready; profiles can change between the pick and the Save click.
    let statuses: LocalModelPrepickStatuses;
    try {
      statuses = await getLocalModelPrepickStatuses();
    } catch {
      setMutationError(`Cannot verify local model readiness. ${LOCAL_PULSE_PREPICK_HINT}`);
      return null;
    }
    const checked = validatePulsePrepickedRoutes(routes, statuses);
    if (checked.error) {
      setMutationError(checked.error);
      return null;
    }
    return checked.routes;
  }

  async function submitCreate() {
    const behavior = availableBehavior?.id as PulseBehaviorId | undefined;
    const primary = modelRouting.find((route) => route.role !== "subagent");
    if (!behavior || !description.trim() || !primary || !permissionMode) return;
    setBusy("create");
    setMutationError(null);
    try {
      const verifiedRoutes = await validatedPulseRoutes(modelRouting);
      if (!verifiedRoutes) return;
      const verifiedPrimary = verifiedRoutes.find((route) => route.role !== "subagent")!;
      const result = await createPulse({
        title,
        behavior,
        intervalCount,
        intervalUnit,
        startAtHour: new Date().getHours(),
        startAtMinute: 0,
        missedRunBehavior: "run_on_startup",
        taskDescription: description,
        interactionMode,
        modelBinding: verifiedPrimary.modelBinding,
        modelRouting: verifiedRoutes,
        permissionMode,
        deferWhenBusy: true,
        failureThreshold: 3,
        enabled: true,
      });
      if (result.ok) {
        setCreating(false);
        setDescription("");
        setInteractionMode("caveman");
        setModelRouting([]);
      } else {
        setMutationError(result.reason ?? "Could not create Pulse");
      }
    } catch (error) {
      setMutationError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(null);
    }
  }

  async function submitRoutingUpdate(pulseId: string) {
    if (!editingModelRouting.some((route) => route.role !== "subagent")) return;
    setBusy(pulseId);
    setMutationError(null);
    try {
      const verifiedRoutes = await validatedPulseRoutes(editingModelRouting);
      if (!verifiedRoutes) return;
      const result = await updatePulse(pulseId, {
        interactionMode: editingInteractionMode,
        modelBinding: verifiedRoutes.find((route) => route.role !== "subagent")!.modelBinding,
        modelRouting: verifiedRoutes,
      });
      if (result.ok) setEditingPulse(null);
      else setMutationError(result.reason ?? "Could not update Pulse models");
    } catch (error) {
      setMutationError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(null);
    }
  }

  return (
    <section
      data-pulse-panel="true"
      data-loaded={loaded}
      data-pulses={pulses.length}
      data-runs={runs.length}
      data-running={runningCount}
      data-custom-task-type={behaviors.some((behavior) => behavior.id === "custom_task" && behavior.available)}
      className="rounded-panel border border-[var(--glass-border)] bg-[rgba(255,255,255,0.025)] p-4"
    >
      <div className="mb-3 flex items-center gap-2">
        <Clock size={14} className="text-[var(--accent-blue)]" />
        <div className="min-w-0 flex-1">
          <div className="text-subhead font-semibold text-[var(--text-primary)]">Pulse</div>
          <div className="mono text-meta text-[var(--text-muted)]">
            {runningCount} running · {runs.length} ticks
          </div>
        </div>
        <button
          type="button"
          title="Refresh"
          onClick={() => void loadSnapshot()}
          className="flex h-7 w-7 items-center justify-center rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] text-[var(--mode-accent)]"
        >
          <RotateCw size={13} />
        </button>
        <button
          type="button"
          title="New pulse"
          onClick={() => setCreating((value) => !value)}
          className="flex h-7 w-7 items-center justify-center rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] text-[var(--mode-accent)]"
        >
          <Plus size={14} />
        </button>
      </div>

      {lastError && <div className="mb-2 text-ui text-[var(--status-red)]">{lastError}</div>}
      {mutationError && <div role="alert" className="mb-2 text-ui text-[var(--status-red)]">{mutationError}</div>}
      {loading && !loaded && <div className="text-ui text-[var(--text-muted)]">loading...</div>}

      {creating && (
        <div className="mb-3 space-y-2 border-b border-[var(--glass-border)] pb-3">
          <input
            value={title}
            onChange={(event) => setTitle(event.target.value)}
            className="w-full rounded-panel border border-[var(--glass-border)] bg-[rgba(255,255,255,0.035)] px-2 py-1.5 text-body text-[var(--text-primary)] outline-none"
          />
          <textarea
            value={description}
            onChange={(event) => setDescription(event.target.value)}
            rows={3}
            className="w-full resize-none rounded-panel border border-[var(--glass-border)] bg-[rgba(255,255,255,0.035)] px-2 py-1.5 text-body text-[var(--text-primary)] outline-none"
          />
          <div className="grid grid-cols-2 gap-2">
            <input type="number" min={1} value={intervalCount} onChange={(event) => setIntervalCount(Math.max(1, Number(event.target.value) || 1))} className="rounded-panel border border-[var(--glass-border)] bg-[rgba(255,255,255,0.035)] px-2 py-1.5 text-body text-[var(--text-primary)] outline-none" />
            <Dropdown<typeof intervalUnit>
              ariaLabel="Pulse interval unit"
              value={intervalUnit}
              onChange={setIntervalUnit}
              options={[{ value: "minutes", label: "minutes" }, { value: "hours", label: "hours" }, { value: "days", label: "days" }]}
              className="w-full min-w-0"
            />
          </div>
          <PulseInteractionModePicker value={interactionMode} onChange={setInteractionMode} disabled={busy === "create"} />
          <PulseModelRoutingPicker value={modelRouting} onChange={setModelRouting} disabled={busy === "create"} />
          <Dropdown<typeof permissionMode | "ask">
            ariaLabel="Pulse permission mode"
            value={permissionMode}
            onChange={(mode) => { if (mode !== "ask") setPermissionMode(mode); }}
            options={[{ value: "", label: "Select permission mode" }, { value: "ask", label: "Ask — unavailable for Pulse", disabled: true }, { value: "autonomous", label: "Autonomous" }, { value: "fafo", label: "FAFO" }]}
            className="w-full min-w-0"
          />
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setCreating(false)}
              className="rounded-panel border border-[var(--glass-border)] px-3 py-1 text-ui text-[var(--text-muted)]"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={() => void submitCreate()}
              disabled={!description.trim() || !modelRouting.some((route) => route.role !== "subagent") || !permissionMode || busy === "create"}
              className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.34)] px-3 py-1 text-ui font-semibold text-[var(--mode-accent)] disabled:opacity-40"
            >
              Save
            </button>
          </div>
        </div>
      )}

      <div className="space-y-2">
        {pulses.length === 0 ? (
          <div className="text-ui text-[var(--text-muted)]">No pulses</div>
        ) : (
          pulses.slice(0, 4).map((pulse) => (
            <div key={pulse.id} className="rounded-panel border border-[var(--glass-border)] px-3 py-2">
              <div className="flex items-start gap-2">
                <div className="min-w-0 flex-1">
                  <div className="truncate text-body font-semibold text-[var(--text-primary)]">Pulse {pulse.ordinal} · {pulse.title}</div>
                  <div className="mono mt-0.5 text-meta text-[var(--text-muted)]">
                    every {intervalLabel(pulse)} · next {formatTime(pulse.nextRunAt)}
                  </div>
                  {pulse.pausedReason && <div className="mt-1 text-meta text-[var(--status-red)]">{pulse.pausedReason}</div>}
                </div>
                <button
                  type="button"
                  title="Open session"
                  onClick={() => void loadSessionById(pulse.sessionId)}
                  className="rounded-panel border border-[var(--glass-border)] px-2 text-meta text-[var(--text-secondary)]"
                >
                  Open
                </button>
                <button
                  type="button"
                  title="Edit models"
                  aria-label={`Edit Pulse ${pulse.ordinal} models`}
                  onClick={() => {
                    if (editingPulse === pulse.id) setEditingPulse(null);
                    else {
                      setEditingPulse(pulse.id);
                      setEditingInteractionMode(pulse.interactionMode ?? "caveman");
                      setEditingModelRouting(pulseModelRoutingFrom(pulse));
                    }
                    setMutationError(null);
                  }}
                  className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)]"
                >
                  <Pencil size={12} />
                </button>
                <button
                  type="button"
                  title={pulse.enabled ? "Pause" : "Resume"}
                  onClick={() => void setEnabled(pulse.id, !pulse.enabled)}
                  className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)]"
                >
                  {pulse.enabled ? <Pause size={12} /> : <Play size={12} />}
                </button>
                <button
                  type="button"
                  title="Run now"
                  onClick={() => void runNow(pulse.id)}
                  disabled={!pulse.enabled}
                  className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)] disabled:opacity-40"
                >
                  <RotateCw size={12} />
                </button>
                <button
                  type="button"
                  title="Delete"
                  onClick={() => void deletePulse(pulse.id)}
                  className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)]"
                >
                  <Trash2 size={12} />
                </button>
              </div>
              {editingPulse === pulse.id && (
                <div className="mt-2 space-y-2 border-t border-[var(--glass-border)] pt-2">
                  <PulseInteractionModePicker value={editingInteractionMode} onChange={setEditingInteractionMode} disabled={busy === pulse.id} />
                  <PulseModelRoutingPicker value={editingModelRouting} onChange={setEditingModelRouting} disabled={busy === pulse.id} />
                  <div className="flex justify-end gap-2">
                    <button type="button" onClick={() => setEditingPulse(null)} className="rounded-panel border border-[var(--glass-border)] px-3 py-1 text-ui text-[var(--text-muted)]">Cancel</button>
                    <button type="button" onClick={() => void submitRoutingUpdate(pulse.id)} disabled={!editingModelRouting.some((route) => route.role !== "subagent") || busy === pulse.id} className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.34)] px-3 py-1 text-ui font-semibold text-[var(--mode-accent)] disabled:opacity-40">Save models</button>
                  </div>
                </div>
              )}
            </div>
          ))
        )}
      </div>

      <div className="mt-3 border-t border-[var(--glass-border)] pt-2">
        {runs.slice(0, 4).map((run) => (
          <div key={run.id} className="flex items-center gap-2 py-1 text-meta">
            <span className="mono min-w-[74px]" style={{ color: statusTone(run.status) }}>
              {STATUS_LABELS[run.status]}
            </span>
            <span className="truncate text-[var(--text-muted)]">{formatTime(run.scheduledAt)}</span>
            {(run.initialModelId || run.completedModelId) && <span className="truncate text-[var(--text-muted)]" title={`First choice: ${run.initialModelId ?? "unknown"}; completed: ${run.completedModelId ?? "not completed"}`}>
              {run.initialModelId ?? "?"}{run.completedModelId && run.completedModelId !== run.initialModelId ? ` → ${run.completedModelId}` : ""}
            </span>}
            {(run.deferReason || run.error) && <span className="truncate text-[var(--text-muted)]">{run.deferReason || run.error}</span>}
            {run.runId && <span className="mono truncate text-[var(--text-muted)]">{run.runId}</span>}
          </div>
        ))}
      </div>
    </section>
  );
}
