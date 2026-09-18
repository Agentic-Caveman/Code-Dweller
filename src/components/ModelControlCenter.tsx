import { Fragment, useEffect, useRef, useState, type ReactNode } from "react";
import { Cloud, Cpu, ExternalLink, FileAudio, Folder, KeyRound, LogIn, MessageCircle, Mic, Power, RefreshCw, Search, ShieldCheck, Star, Volume2, X } from "lucide-react";
import { useFavoritesStore } from "../stores/favoritesStore";
import { openUrl } from "@tauri-apps/plugin-opener";
import { ActiveModelIndicator } from "./ActiveModelIndicator";
import { Dropdown, MultiDropdown } from "./ui/Dropdown";
import { Badge, formatBytes, formatMb, Meter, SectionLabel, SmallButton, StatusDot, toneAlpha, toneVar, type Tone } from "./mcc/primitives";
import type { FrontierProviderCard, FrontierProviderId } from "../ipc/frontier";
import { deleteLocalModel, planFitPrint } from "../ipc/modelControl";
import type { MeasuredModelPlacement } from "../ipc/modelControl";
import { WhatsappQrCanvas } from "./messaging/WhatsappQrCanvas";
import type { MessagingBridgeCard as MessagingBridge, MessagingBridgeId } from "../ipc/messaging";
import { cancelModelLoad } from "../ipc/sidecar";
import type { ModelProfile } from "../ipc/sidecar";
import type { TtsProviderCard as TtsProvider, VoiceInstallProgress } from "../ipc/tts";
import { useFrontierStore } from "../stores/frontierStore";
import { usePreferencesStore } from "../stores/preferencesStore";
import {
  displayReasoningEffort,
  REASONING_EFFORT_LABELS,
  reasoningEffortsForRoute,
  type ReasoningEffort,
} from "../lib/reasoningEfforts";
import { useModelControlStore, useModelPoller } from "../stores/modelControlStore";
import { useActiveModelStore, useActiveModelStatus } from "../stores/activeModelStore";
import { useMessagingStore } from "../stores/messagingStore";
import { ensureUiModelActionSessionId, uiModelActionSessionId } from "../stores/chatHistoryStore";
import { useFocusedSessionStore } from "../stores/surfaceFocusStore";
import { useSubscription } from "../hooks/useSubscription";
import { useSubscriptionStore } from "../stores/subscriptionStore";
import { useModelCatalogStore } from "../models/modelCatalogStore";
import { SUBSCRIPTION_CATALOG_PROVIDERS, subscriptionCatalogSources, subscriptionConfirmedSources } from "../models/subscriptionCatalogSources";
import { useTts } from "../hooks/useTts";
import { useTransitionLifecycle } from "../diagnostics/transitionInstrumentation";
import { buildVramMeterRows, vramPanelCopy, isComponentizedPlacement } from "./modelVramProjection";
import { MAX_SPEC_DRAFT_N_MAX, MIN_SPEC_DRAFT_N_MAX, normalizeOptionalInteger, normalizeSpecDraftNMax, parseSpecTypes, resolveKvContext, serializeSpecTypes, SPEC_NGRAM_MOD_DEFAULTS, SPEC_TYPE_LABELS, SPEC_TYPE_NGRAM_MOD, SPEC_TYPE_SELECTABLE } from "./modelControlSettings";
import { ParserProfilesPanel } from "./mcc/ParserProfilesPanel";
import { McpServersSection } from "./McpServersPanel";
import { inferenceActivateFrontierModel, inferenceActivateSubscriptionModel, inferenceClearRoute, inferenceGetStatus, inferenceSetSessionReasoningEffort } from "../ipc/inference";
import type { FrontierPrice } from "../ipc/frontier";
import { CONTINUITY_HELP, CONTINUITY_TIER_COPY, CONTINUITY_TIER_DEFAULT, type ContinuityTier } from "../ipc/generationConfig";
import { connectTavily, disconnectTavily, getTavilyState, type TavilyIntegrationState } from "../ipc/tavily";
import { connectBrave, disconnectBrave, getBraveState, getDuckDuckGoState, installDuckDuckGo, type WebSearchIntegrationState } from "../ipc/webSearch";
import { messagingInstallBridge } from "../ipc/messaging";
import { dependencyAttributions, installDependency, uninstallDependency, type DepAttribution, type DepInstallProgress } from "../ipc/deps";
import { useDependencyInstall, formatDepProgress } from "../hooks/useDependencyInstall";
import { ProviderLogo } from "./model/ProviderLogo";
import { ModelLogo } from "./model/ModelLogo";
import { FrontierModelsSection } from "./mcc/FrontierModelsSection";
import { ModelRoutingCard } from "./mcc/ModelRoutingCard";
import { DEFAULT_MODEL_ROLE, ModelRoleDialog, modelRoleOptions, type ModelActivationRole } from "./mcc/ModelRoleDialog";
import { LocalModelsSection } from "./mcc/LocalModelsSection";
import { ExplorerSection } from "./mcc/ExplorerSection";
import { IntegrationIcon, type BrandKey } from "./mcc/brandMarks";
import { canonicalModelKey, type CanonicalModel } from "../models/modelCatalog";

/** The bridges and voice engines that are somebody's product. The rest are
 *  open models with no mark to show. */
const BRIDGE_BRANDS: Record<string, BrandKey | undefined> = {
  whatsapp: "whatsapp",
  telegram: "telegram",
  discord: "discord",
};
const VOICE_BRANDS: Record<string, BrandKey | undefined> = {
  "gpt-realtime-2": "openai",
};

type ModelControlTab = "Local" | "Explorer" | "Frontier" | "Integrations" | "Parser";
type ModelRole = ModelActivationRole;

interface UnifiedFrontierModel {
  fmId: string;
  id: string;
  name: string;
  providerId: string;
  providerLabel: string;
  contextWindow: number;
  kind: "api-key" | "subscription";
  pricing?: FrontierPrice;
  /** Provider-recorded reasoning-effort levels (OpenRouter), when known. */
  supportedReasoningEfforts?: string[] | null;
  defaultReasoningEffort?: string | null;
}

// Role vocabulary and the dialog that asks for it live beside each other in
// ModelRoleDialog, so the Local and Frontier tabs cannot drift apart on what
// activating a model means.

const formatErrorMessage = (error: unknown, fallback: string) => {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) {
    return String((error as { message?: unknown }).message);
  }
  return typeof error === "string" ? error : fallback;
};

export function ModelControlCenter() {
  const centreSessionId = useFocusedSessionStore()((store) => uiModelActionSessionId(store));
  useTransitionLifecycle("ModelControlCenter");
  // Keeps the local sidecar status (library status dots, Loaded badge) live
  // while the MCC is open — previously driven by the header model indicator.
  useModelPoller();
  const [activeTab, setActiveTab] = useState<ModelControlTab>("Local");
  const refresh = useModelControlStore((state) => state.refresh);
  const error = useModelControlStore((state) => state.error);
  const localState = useModelControlStore((state) => state.state);
  const frontierProviders = useFrontierStore((state) => state.providers);
  const frontierHydrated = useFrontierStore((state) => state.hydrated);
  const subscriptionState = useSubscriptionStore((state) => state);
  const favorites = useFavoritesStore((state) => state.favorites);
  useEffect(() => {
    useModelCatalogStore.getState().setSources({
      localModels: localState?.models ?? [],
      localServers: localState?.localServers ?? [],
      frontierProviders,
      subscriptionProviders: subscriptionCatalogSources(subscriptionState),
      favorites,
      // Each source vouches for itself. A local library scan or a frontier
      // provider list that has landed makes its own favourites resolvable;
      // neither says anything about a subscription catalog still in flight.
      confirmedSources: new Set([
        ...(localState ? ["local"] : []),
        ...(frontierHydrated ? ["frontier"] : []),
        ...subscriptionConfirmedSources(subscriptionState),
      ]),
    });
  }, [favorites, frontierHydrated, frontierProviders, localState, localState?.localServers, localState?.models, subscriptionState]);

  useEffect(() => {
    void refresh(true);
  }, [refresh]);

  useEffect(() => {
    const handler = (event: Event) => {
      const tab = (event as CustomEvent).detail;
      if (tab === "Local" || tab === "Explorer" || tab === "Frontier" || tab === "Integrations" || tab === "Parser") {
        setActiveTab(tab);
      }
    };
    window.addEventListener("codedweller:model-control-tab", handler);
    return () => window.removeEventListener("codedweller:model-control-tab", handler);
  }, []);

  return (
    <div className="absolute inset-y-0 left-[60px] right-0 z-10 flex min-h-0 overflow-hidden bg-[var(--bg-base)]" data-model-control-center>
      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        <header className="flex h-[72px] shrink-0 items-center gap-7 bg-[rgba(16,16,18,0.35)] px-6">
          <div data-session-title="Model Control Center" className="min-w-[260px] text-title font-semibold text-[var(--text-primary)]">
            Model Control Center
          </div>
          <TabSwitcher activeTab={activeTab} onChange={setActiveTab} />
          <div className="ml-auto flex items-center gap-2">
            {error && <span className="max-w-[360px] truncate text-ui font-semibold text-[var(--status-red)]">{error}</span>}
            <ActiveModelIndicator sessionId={centreSessionId} />
          </div>
        </header>
        <ModelControlDomProof />
         {activeTab === "Local" && <LocalModelPanel />}
        {activeTab === "Explorer" && <ExplorerSection />}
        {activeTab === "Frontier" && <FrontierPanel />}
        {activeTab === "Integrations" && <IntegrationsPanel />}
        {activeTab === "Parser" && <ParserProfilesPanel />}
      </div>
    </div>
  );
}

function ModelControlDomProof() {
  const state = useModelControlStore((store) => store.state);
  const selectedModelId = useModelControlStore((store) => store.selectedModelId);
  const profile = useModelControlStore((store) => store.profile);
  const explorerResults = useModelControlStore((store) => store.explorerResults);
  const selected = state?.models.find((model) => model.id === selectedModelId) ?? state?.models.find((model) => model.role === "llm") ?? null;

  return (
    <span
      className="hidden"
      data-model-control-dom-proof="true"
      data-library-count={state?.models.length ?? 0}
      data-embedding-count={state?.embeddingModels.length ?? 0}
      data-hf-count={Math.max(explorerResults.length, state?.explorerResults.length ?? 0)}
      data-vram-projection={0}
      data-vram-min={0}
      data-vram-max={0}
      data-tensor-split-ready={Boolean(selected)}
      data-tensor-split-parts={Array.isArray(profile.tensorSplit) ? profile.tensorSplit.length : 0}
      data-runtime-lane={state?.runtime.resolved.lane ?? ""}
      data-runtime-binary={state?.runtime.resolved.binaryFile ?? ""}
      data-runtime-ffmpeg={state?.runtime.ffmpegAvailable ?? false}
      data-runtime-parallel={state?.runtime.recommendedParallel ?? 0}
    />
  );
}

/**
 * Which llama.cpp build is loaded, and the GPUs it was chosen for.
 *
 * Was a header pill that rode above every MCC tab alongside a `parallel` count
 * — a number the user sets in a model profile, reported back to them as if it
 * were a finding. The lane is one of seven builds and is worth stating; the
 * detected GPUs are what it was picked from, and the pill never showed them,
 * so a second card in a mixed machine was invisible.
 */
function RuntimeBuildCard() {
  const runtime = useModelControlStore((store) => store.state?.runtime ?? null);
  if (!runtime) return null;
  // Every card, not the first one. `gpus` is nvidia-smi's list and `otherGpus`
  // is everything else, so a machine with a Radeon beside an RTX shows both.
  const gpus = [
    ...(runtime.detection?.gpus ?? []).map((gpu) => gpu.name),
    ...(runtime.detection?.otherGpus ?? []).map((gpu) => gpu.name),
  ].filter(Boolean);
  return (
    <div
      data-runtime-build-card="true"
      data-runtime-lane={runtime.resolved.lane}
      data-runtime-binary={runtime.resolved.binaryFile}
      title={runtime.resolved.reason}
      className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3"
    >
      {/* The lane name led the card and read as a device identifier — and as
          the name of one device, since the lane is named after whichever card
          won selection. It is a build name: `cuda-blackwell` resolves to
          llama-server-cuda-blackwell.exe. So the card says what it is first,
          the build second, and the cards it was chosen for last. */}
      <div className="flex items-center gap-2">
        <Cpu size={14} className="text-[var(--mode-accent)]" />
        <span className="text-body font-semibold text-[var(--text-primary)]">llama.cpp runtime</span>
      </div>
      <div className="mono mt-2 text-meta text-[var(--text-secondary)]">{runtime.resolved.laneLabel}</div>
      {/* One card per line. Joined with a separator they wrapped mid-name, so
          two GPUs read as one mangled string and the second was invisible. */}
      {gpus.length > 0 ? (
        <ul className="m-0 mt-1 list-none p-0">
          {gpus.map((gpu) => (
            <li key={gpu} className="mono text-meta text-[var(--text-muted)]">
              {gpu}
            </li>
          ))}
        </ul>
      ) : (
        <div className="mono mt-1 text-meta text-[var(--text-muted)]">{runtime.resolved.reason}</div>
      )}
    </div>
  );
}

/** Whether ffmpeg was found. It is the voice engines' dependency, so it sits
 *  with them rather than in a header shared by tabs that never touch audio. */
function FfmpegCard({ available }: { available: boolean }) {
  return (
    <div
      data-ffmpeg-card="true"
      data-ffmpeg-available={available}
      className="flex items-center gap-2 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3"
    >
      <FileAudio size={14} className="text-[var(--mode-accent)]" />
      <div className="min-w-0">
        <div className="text-body font-semibold text-[var(--text-primary)]">ffmpeg</div>
        <div
          className="mono mt-1 text-meta"
          style={{ color: available ? "var(--status-green)" : "var(--status-amber)" }}
        >
          {available ? "available" : "missing — voice transcoding unavailable"}
        </div>
      </div>
    </div>
  );
}

function TabSwitcher({ activeTab, onChange }: { activeTab: ModelControlTab; onChange: (tab: ModelControlTab) => void }) {
  const tabs: ModelControlTab[] = ["Local", "Explorer", "Frontier", "Integrations", "Parser"];
  return (
    // Equal columns at a fixed 525px cut "Integrations" into its neighbour;
    // the row sizes to its labels instead.
    // Borderless: the row had a bordered pill around it and a second inset ring
    // around whichever tab was active — two frames to say one thing. The active
    // tab is a fill, the rest light up on hover, and nothing is outlined.
    <div data-model-switcher className="flex h-12 shrink-0 items-stretch gap-1 p-1">
      {tabs.map((tab) => (
        <button
          key={tab}
          type="button"
          data-model-control-tab={tab}
          data-active={activeTab === tab}
          onClick={() => onChange(tab)}
          className={`whitespace-nowrap rounded-surface border-0 px-4 text-title font-semibold transition ${
            activeTab === tab
              ? "bg-[rgba(231,229,224,0.09)] text-[var(--text-primary)]"
              : "bg-transparent text-[var(--text-muted)] hover:bg-[rgba(231,229,224,0.05)] hover:text-[var(--text-secondary)]"
          }`}
        >
          {tab}
        </button>
      ))}
    </div>
  );
}

function LocalModelPanel() {
  const state = useModelControlStore((store) => store.state);
  const selectedModelId = useModelControlStore((store) => store.selectedModelId);
  const profile = useModelControlStore((store) => store.profile);
  const selectModel = useModelControlStore((store) => store.selectModel);
  const updateProfile = useModelControlStore((store) => store.updateProfile);
  const setOffloadLayers = useModelControlStore((store) => store.setOffloadLayers);
  const setTensorSplitText = useModelControlStore((store) => store.setTensorSplitText);
  const loadSelectedModel = useModelControlStore((store) => store.loadSelectedModel);
  const reloadSelectedModel = useModelControlStore((store) => store.reloadSelectedModel);
  const unloadActiveModel = useModelControlStore((store) => store.unloadActiveModel);
  const forceUnloadActiveModel = useModelControlStore((store) => store.forceUnloadActiveModel);
  const ejectServer = useModelControlStore((store) => store.ejectServer);
  const activeRuns = useModelControlStore((store) => store.activeRuns);
  const ejectBlocked = useModelControlStore((store) => store.ejectBlocked);
  const unloadFailed = useModelControlStore((store) => store.unloadFailed);
  const refreshActiveRuns = useModelControlStore((store) => store.refreshActiveRuns);
  const stopRun = useModelControlStore((store) => store.stopRun);
  const stopAllRuns = useModelControlStore((store) => store.stopAllRuns);
  const selectEmbeddingModel = useModelControlStore((store) => store.selectEmbeddingModel);
  const refresh = useModelControlStore((store) => store.refresh);
  const focusedStore = useFocusedSessionStore();
  const generationParams = focusedStore((store) => store.generationParams);
  const visibleSessionId = focusedStore((store) => store.sessionId);
  // The owner of every model action on this screen, taken from the surface's
  // own state rather than rediscovered per call. Incognito sessions bind under
  // their incognito id, which is why this is not just `visibleSessionId`.
  const modelActionSessionId = focusedStore((store) => uiModelActionSessionId(store));
  const updateGenerationParams = focusedStore((store) => store.updateGenerationParams);
  const loadGenerationParamsFromDisk = focusedStore((store) => store.loadGenerationParamsFromDisk);
  const [query, setQuery] = useState("");
  const [loading, setLoading] = useState(false);
  const [loadProgress, setLoadProgress] = useState(0);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [rolePromptOpen, setRolePromptOpen] = useState(false);
  const [pendingLoadRole, setPendingLoadRole] = useState<ModelRole>(DEFAULT_MODEL_ROLE);
  const [loadedModelRole, setLoadedModelRole] = useState<ModelRole>(DEFAULT_MODEL_ROLE);
  // Profile snapshot captured on a successful load, used for Reload-Model
  // dirty detection (parity with the Electron build's loadedProfileDirty).
  const [loadedProfileSnapshot, setLoadedProfileSnapshot] = useState<string | null>(null);
  const [deleteModalOpen, setDeleteModalOpen] = useState(false);
  const [deleteMmproj, setDeleteMmproj] = useState(false);
  const [deleting, setDeleting] = useState(false);
  // Frontier models are rendered and activated from the dedicated Frontier
  // tab. The Local tab intentionally has no cross-route selection state.
  const selectedFrontierModelId: string | null = null;
  const [frontierActivating, setFrontierActivating] = useState(false);
  const [frontierRolePromptModel, setFrontierRolePromptModel] = useState<UnifiedFrontierModel | null>(null);
  const refreshFrontier = useFrontierStore((store) => store.refresh);
  const activeModelStatus = useActiveModelStatus(modelActionSessionId);
  const canonicalCatalog = useModelCatalogStore((store) => store.catalog);
  const defaultCavemanReasoningEffort = usePreferencesStore((store) => store.preferences?.cavemanReasoningEffort ?? "medium");
  const defaultSubagentReasoningEffort = usePreferencesStore((store) => store.preferences?.subagentReasoningEffort ?? "medium");
  const sessionCavemanReasoningEffort = focusedStore((store) => store.cavemanReasoningEffort);
  const sessionSubagentReasoningEffort = focusedStore((store) => store.subagentReasoningEffort);
  const setReasoningEffort = focusedStore((store) => store.setReasoningEffort);
  const cavemanReasoningEffort = sessionCavemanReasoningEffort ?? defaultCavemanReasoningEffort;
  const subagentReasoningEffort = sessionSubagentReasoningEffort ?? defaultSubagentReasoningEffort;
  const agentName = usePreferencesStore((store) => store.preferences?.agentName?.trim() || "Caveman");
  const roleOptions = modelRoleOptions(agentName);

  const { favorites, toggle: toggleFavorite, toggleModel } = useFavoritesStore();

  useEffect(() => {
    void loadGenerationParamsFromDisk();
    void refreshFrontier();
  // Run once on mount.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Active runs are polled rather than event-driven: a run the user needs to
  // stop is often one that is not emitting anything, which is precisely why it
  // needs stopping.
  useEffect(() => {
    void refreshActiveRuns();
    const timer = setInterval(() => void refreshActiveRuns(), 2000);
    return () => clearInterval(timer);
  }, [refreshActiveRuns]);

  // Sync loaded role from profile when selected model changes.
  useEffect(() => {
    if (profile.role && (profile.role === "caveman" || profile.role === "subagent" || profile.role === "both")) {
      setLoadedModelRole(profile.role as ModelRole);
      setPendingLoadRole(profile.role as ModelRole);
    } else {
      setPendingLoadRole(DEFAULT_MODEL_ROLE);
    }
  }, [profile.role]);
  const allFiles = state?.models ?? [];
  // The list is chat models only. Projectors, draft modules and embedding
  // models are companion files chosen through their own selectors below, and
  // showing them here made the library look like it held 44 models when it
  // holds far fewer.
  const models = allFiles.filter((model) => model.role === "llm");
  const draftModels = allFiles.filter((model) => model.role === "draft");
  const canonicalLocalModels = new Map(
    canonicalCatalog.models.filter((model) => model.kind === "local").map((model) => [model.modelId, model]),
  );
  const sortedModels = [...models].sort((a, b) => {
    const af = canonicalLocalModels.get(a.id)?.favorite || favorites.has(a.id) ? 0 : 1;
    const bf = canonicalLocalModels.get(b.id)?.favorite || favorites.has(b.id) ? 0 : 1;
    if (af !== bf) return af - bf;
    return b.lastModified.localeCompare(a.lastModified);
  });
  const selected = models.find((model) => model.id === selectedModelId) ?? sortedModels[0] ?? null;
  const normalizedQuery = query.trim().toLowerCase();
  const filtered = sortedModels.filter((model) => model.id.toLowerCase().includes(normalizedQuery));
  const layerCount = selected?.layerCount ?? 1;
  // llama.cpp's offload budget is one MORE than the model's repeating-layer
  // count: `i_gpu_start = max(n_layer_all + 1 - n_gpu_layers, 0)`, where the
  // extra slot is the output layer. Capping the slider at the GGUF's
  // `block_count` therefore made full offload unreachable — at the maximum
  // setting llama.cpp still left layer 0 on CPU, while this panel reported
  // "CPU · 0" because it derived that figure by subtraction from the same
  // wrong total. The model still has `layerCount` layers; it has
  // `layerCount + 1` offload slots.
  const offloadMax = layerCount + 1;
  const gpuLayersMode = profile.gpuLayersMode ?? "manual";
  const offloadLayers = gpuLayersMode === "manual"
    ? Math.max(0, Math.min(Number(profile.nGpuLayers ?? 0), offloadMax))
    : offloadMax;
  const gpuCount = state?.hardware.gpus.length ?? 0;
  const mainGpuOptions = state?.hardware.gpus.length
    ? state.hardware.gpus.map((gpu) => String(gpu.index))
    : ["0"];
  const mainGpuLabels = state?.hardware.gpus.length
    ? state.hardware.gpus.map((gpu) => gpu.name)
    : ["Default GPU"];
  const tensorSplit = tensorSplitTextForGpuCount(profile.tensorSplit, gpuCount);
  const splitError = tensorSplitError(profile.tensorSplit, gpuCount);
  const placementProfile = { ...profile, tensorSplit: validTensorSplitForGpuCount(profile.tensorSplit, gpuCount) };
  const rawMeasuredPlacement = selected ? measuredPlacementForProfile(state?.measuredPlacements?.[selected.id] ?? [], profile) : null;
  const selectedModelLoaded = Boolean(
    selected &&
    state?.inferenceStatus.loaded &&
    state.inferenceStatus.modelId.replace(/\\/g, "/") === selected.id.replace(/\\/g, "/")
  );
  const measuredPlacement = selectedModelLoaded ? rawMeasuredPlacement : (isComponentizedPlacement(rawMeasuredPlacement) ? rawMeasuredPlacement : null);
  const planPreloadUnsupportedReason = fitPrintPreloadUnsupportedReason(profile);
  // Pre-load planning authority: persisted measured placement (preferred) →
  // llama.cpp fit-print plan for the current profile. The fit-print plan is
  // requested live as the profile changes (see effect below) without
  // re-polling nvidia-smi — the live GPU baseline stays frozen until load.
  const preloadPlanKey = selected && !selectedModelLoaded && !measuredPlacement && !planPreloadUnsupportedReason
    ? `${selected.id}::${JSON.stringify(placementProfileKey(profile))}`
    : "";
  const [preloadPlans, setPreloadPlans] = useState<Record<string, MeasuredModelPlacement>>({});
  const [preloadPlanFailures, setPreloadPlanFailures] = useState<Record<string, string>>({});
  const preloadPlan = preloadPlanKey ? preloadPlans[preloadPlanKey] : undefined;

  // While a structural parameter (e.g. GPU offload/layers) is being dragged, the
  // preloadPlanKey changes faster than the debounced fit-print can answer, so
  // `preloadPlan` is briefly undefined for the new key. Retain the last resolved
  // plan for this model and keep showing it (marked updating) instead of dropping
  // to the analytic GGUF estimate, which would spike the projection to 20+ GB.
  // Context drags never change the key, so they keep using the live plan with
  // pure-math KV scaling.
  const lastPreloadPlanRef = useRef<{ modelId: string; plan: MeasuredModelPlacement } | null>(null);
  useEffect(() => {
    if (selected && preloadPlan) {
      lastPreloadPlanRef.current = { modelId: selected.id, plan: preloadPlan };
    }
  }, [selected?.id, preloadPlan]);
  const stalePreloadPlan =
    preloadPlanKey && !preloadPlan && selected && lastPreloadPlanRef.current?.modelId === selected.id
      ? lastPreloadPlanRef.current.plan
      : null;
  const effectivePreloadPlan = preloadPlan ?? stalePreloadPlan ?? undefined;
  const preloadPlanUpdating = Boolean(stalePreloadPlan);

  const hasFactualSource =
    Boolean(measuredPlacement) ||
    Boolean(effectivePreloadPlan) ||
    selected?.metadataAvailable === true;
  const withheld = !hasFactualSource && !selectedModelLoaded;

  useEffect(() => {
    if (!selected || !preloadPlanKey || gpuCount <= 0) return;
    if (preloadPlans[preloadPlanKey] || preloadPlanFailures[preloadPlanKey]) return;
    let cancelled = false;
    const handle = window.setTimeout(() => {
      void planFitPrint(selected.id, placementProfile)
        .then((plan) => {
          if (cancelled) return;
          setPreloadPlans((prev) => ({ ...prev, [preloadPlanKey]: plan }));
        })
        .catch((error) => {
          if (cancelled) return;
          const reason = error instanceof Error ? error.message : "Pre-load planning failed.";
          setPreloadPlanFailures((prev) => ({ ...prev, [preloadPlanKey]: reason }));
        });
    }, 300);
    return () => {
      cancelled = true;
      window.clearTimeout(handle);
    };
    // placementProfile is derived from preloadPlanKey's inputs, so the key is a
    // sufficient dependency; re-running only when the resolved key changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected?.id, preloadPlanKey, gpuCount]);

  const activePlacement = measuredPlacement ?? effectivePreloadPlan ?? null;
  const vramRows = buildVramMeterRows(selected, placementProfile, state, activePlacement);
  const baseVramCopy = vramPanelCopy(vramRows, selectedModelLoaded, activePlacement, selected?.metadataAvailable);
  const vramCopy = preloadPlanUpdating && !selectedModelLoaded
    ? { ...baseVramCopy, note: `${baseVramCopy.note} Re-planning for the new profile…` }
    : baseVramCopy;
  const projectedVramMb = vramRows.reduce((sum, row) => sum + row.estimatedAdditionalMb, 0);
  const resolvedKv = (() => {
    try {
      return resolveKvContext(profile);
    } catch {
      return resolveKvContext({ kvMode: "unified", ctxSize: 4096, parallel: 1 });
    }
  })();

  const handleLoad = () => {
    setRolePromptOpen(true);
  };

  const loadedProfileDirty = selectedModelLoaded
    && loadedProfileSnapshot !== null
    && loadedProfileSnapshot !== JSON.stringify(profile);
  const loadButtonLabel = loading
    ? "Loading…"
    : selectedModelLoaded
      ? loadedProfileDirty ? "Reload Model" : "Loaded"
      : "Load Model";

  // Graceful eject returns false when generation owns the lifecycle lock; the
  // store then holds the blocking runs and the UI offers Force Eject rather
  // than the request sitting in a queue with nothing to show for it.
  const ejectModel = async () => {
    const ejected = await unloadActiveModel();
    if (!ejected) return;
    setLoadedProfileSnapshot(null);
    setLoadedModelRole(DEFAULT_MODEL_ROLE);
  };

  const forceEjectModel = async () => {
    await forceUnloadActiveModel();
    setLoadedProfileSnapshot(null);
    setLoadedModelRole(DEFAULT_MODEL_ROLE);
  };

  // Cancel an in-flight load. cancel_model_load skips the lifecycle lock (the
  // load holds it) and kills the launching sidecar process immediately; the
  // pending loadSelectedModel() call then rejects and clears the busy state.
  const cancelLoad = async () => {
    await cancelModelLoad().catch(() => undefined);
    setLoadedProfileSnapshot(null);
    setLoadedModelRole(DEFAULT_MODEL_ROLE);
  };

  // Associated mmproj projector file living next to the selected model, parity
  // with the Electron build's isMmprojCandidate matcher.
  const associatedMmproj = selected
    ? models.find((model) => {
        if (!model.isMmproj || model.id === selected.id) return false;
        const dir = selected.id.includes("/") ? selected.id.slice(0, selected.id.lastIndexOf("/") + 1) : "";
        return model.id.startsWith(dir) && /mmproj/i.test(model.id);
      })
    : undefined;

  const openDeleteModal = () => {
    setDeleteMmproj(false);
    setDeleteModalOpen(true);
  };

  const confirmDelete = async () => {
    if (!selected || deleting) return;
    setDeleting(true);
    try {
      if (selectedModelLoaded) {
        await ejectModel();
      }
      await deleteLocalModel(selected.id, {
        deleteMmproj: deleteMmproj && Boolean(associatedMmproj),
        mmprojId: associatedMmproj?.id ?? null,
      });
      await refresh(false);
      setDeleteModalOpen(false);
    } catch {
      // The persistent notification system surfaces backend errors.
    } finally {
      setDeleting(false);
    }
  };

  const loadWithRole = async (role: ModelRole, reloadPolicy: "afterCompletion" | "cancelAffectedAndReload" = "afterCompletion") => {
    setRolePromptOpen(false);
    setPendingLoadRole(role);
    setLoading(true);
    setLoadProgress(1);
    const progressTimer = window.setInterval(() => {
      setLoadProgress((v) => Math.min(v + 3, 95));
    }, 200);
    try {
      const actionSessionId = await ensureUiModelActionSessionId(focusedStore);
      // Persist role into profile before loading so it's saved on disk.
      updateProfile({ role });
      if (selectedModelLoaded && loadedProfileDirty) {
        await reloadSelectedModel(actionSessionId, reloadPolicy);
      } else {
        await loadSelectedModel(actionSessionId);
      }
      setLoadedModelRole(role);
      setLoadedProfileSnapshot(JSON.stringify({ ...profile, role }));
      setLoadProgress(100);
    } catch {
      setLoadProgress(100);
    } finally {
      window.clearInterval(progressTimer);
      setLoading(false);
      setTimeout(() => setLoadProgress(0), 400);
    }
  };

  // Unified frontier model list: API-key providers (OpenAI/Anthropic/Google/
  // OpenRouter) plus ChatGPT Subscription models when signed in. The chatgpt
  // provider card always reports connected:false (it only tracks OAuth config),
  // so subscription connection state comes from the useSubscription hook —
  // mirroring how the chat composer surfaces these models.
  const connectedFrontierModels: UnifiedFrontierModel[] = canonicalCatalog.models
    .filter((model) => model.kind === "frontier" || model.kind === "subscription")
    .map((model) => ({
      fmId: model.key,
      id: model.modelId,
      name: model.label,
      providerId: model.providerId,
      providerLabel: model.providerLabel,
      contextWindow: model.contextMax ?? 0,
      kind: model.kind === "subscription" ? "subscription" as const : "api-key" as const,
      pricing: model.pricing as FrontierPrice | undefined,
      supportedReasoningEfforts: model.supportedReasoningEfforts ?? null,
      defaultReasoningEffort: model.defaultReasoningEffort ?? null,
    }));
  // Track which frontier model is active (set locally on activate, cleared on deactivate).
  const [activeFrontierFmId, setActiveFrontierFmId] = useState<string | null>(null);

  // Reflect a route that was activated elsewhere (e.g. the chat composer): read
  // the backend inference status once the model list is available and mark the
  // matching card active.
  const activeSyncedRef = useRef(false);
  useEffect(() => {
    if (activeSyncedRef.current || connectedFrontierModels.length === 0) return;
    activeSyncedRef.current = true;
    void inferenceGetStatus()
      .then((status) => {
        if (status.route === "frontier" || status.route === "subscription") {
          const match = connectedFrontierModels.find((m) => m.id === status.modelId);
          if (match) setActiveFrontierFmId(match.fmId);
        }
      })
      .catch(() => undefined);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [connectedFrontierModels.length]);

  const openFrontierRoleDialog = (model: UnifiedFrontierModel) => {
    setFrontierRolePromptModel(model);
  };

  const activateFrontierWithRole = async (model: UnifiedFrontierModel, role: ModelRole) => {
    setFrontierRolePromptModel(null);
    setFrontierActivating(true);
    try {
      const actionSessionId = await ensureUiModelActionSessionId(focusedStore);
      if (model.kind === "subscription") {
        await inferenceActivateSubscriptionModel(model.id, role, model.providerId, actionSessionId);
      } else {
        await inferenceActivateFrontierModel(model.providerId, model.id, model.contextWindow || 128000, role, actionSessionId);
      }
      setActiveFrontierFmId(model.fmId);
      await refresh(false);
    } catch {
      // error surfaced via the store
    } finally {
      setFrontierActivating(false);
    }
  };

  const handleActivateFrontierModel = (model: UnifiedFrontierModel) => {
    openFrontierRoleDialog(model);
  };

  const handleDeactivateFrontierModel = async () => {
    setFrontierActivating(true);
    try {
      await inferenceClearRoute(modelActionSessionId);
      setActiveFrontierFmId(null);
      await refresh(false);
    } catch {
      // ignore
    } finally {
      setFrontierActivating(false);
    }
  };

  return (
    <>
    {frontierRolePromptModel && (
      <ModelRoleDialog
        modelName={frontierRolePromptModel.name}
        options={roleOptions}
        defaultRole={DEFAULT_MODEL_ROLE}
        busy={frontierActivating}
        onChoose={(role) => void activateFrontierWithRole(frontierRolePromptModel, role)}
        onCancel={() => setFrontierRolePromptModel(null)}
      />
    )}
    {deleteModalOpen && selected && (
      <div
        role="presentation"
        style={{ position: "fixed", inset: 0, zIndex: 1000, display: "flex", alignItems: "center", justifyContent: "center", background: "rgba(0,0,0,0.55)" }}
        onClick={() => !deleting && setDeleteModalOpen(false)}
      >
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="model-delete-title"
          data-model-delete-modal
          style={{ width: 460, maxWidth: "calc(100vw - 32px)" }}
          className="rounded-surface border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-6 shadow-[0_24px_80px_rgba(0,0,0,0.45)]"
          onClick={(e) => e.stopPropagation()}
        >
          <div id="model-delete-title" className="mb-1 text-title font-bold text-[var(--text-primary)]">Permanently delete from your hard drive</div>
          <div className="mono mb-1 text-ui text-[var(--text-secondary)]">{selected.name}</div>
          <div className="mono mb-4 text-meta text-[var(--text-muted)]">{formatBytes(selected.sizeBytes)} on disk · this cannot be undone</div>
          {associatedMmproj && (
            <label className="mb-4 flex cursor-pointer items-center gap-2">
              <input type="checkbox" checked={deleteMmproj} onChange={(event) => setDeleteMmproj(event.currentTarget.checked)} />
              <span className="text-ui text-[var(--text-secondary)]">
                Also delete projector file <span className="mono text-meta text-[var(--text-muted)]">({associatedMmproj.id.split(/[\\/]/).pop()})</span>
              </span>
            </label>
          )}
          <div className="flex justify-end gap-2">
            <button
              type="button"
              disabled={deleting}
              onClick={() => setDeleteModalOpen(false)}
              className="mono rounded-control border border-[var(--border)] bg-transparent px-3 py-1.5 text-ui text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50"
            >
              Cancel
            </button>
            <SmallButton tone="red" filled disabled={deleting} onClick={() => void confirmDelete()} data-model-delete-confirm>
              {deleting ? "Deleting…" : "Delete"}
            </SmallButton>
          </div>
        </div>
      </div>
    )}
    {rolePromptOpen && selected && (
      <div
        role="presentation"
        style={{ position: "fixed", inset: 0, zIndex: 1000, display: "flex", alignItems: "center", justifyContent: "center", background: "rgba(0,0,0,0.55)" }}
        onClick={() => setRolePromptOpen(false)}
      >
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="model-role-title"
          style={{ width: 420, maxWidth: "calc(100vw - 32px)" }}
          className="rounded-surface border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-6 shadow-[0_24px_80px_rgba(0,0,0,0.45)]"
          onClick={(e) => e.stopPropagation()}
        >
          <div id="model-role-title" className="mb-1 text-title font-bold text-[var(--text-primary)]">Load model for</div>
          <div className="mono mb-4 text-ui text-[var(--text-muted)]">{selected.name}</div>
          {selectedModelLoaded && loadedProfileDirty && activeRuns.length > 0 && (
            <div className="mb-4 rounded-panel border border-[var(--status-amber)]/30 bg-[rgba(217,144,58,0.08)] p-3">
              <div className="text-body font-semibold text-[var(--text-primary)]">Active requests use this server.</div>
              <div className="mono mt-1 text-meta text-[var(--text-muted)]">
                Choose whether to wait for the listed requests or cancel only those requests before reloading.
              </div>
              <div className="mt-2 flex flex-wrap justify-end gap-2">
                <SmallButton tone="amber" onClick={() => void loadWithRole(pendingLoadRole, "afterCompletion")}>
                  Wait for requests
                </SmallButton>
                <SmallButton tone="red" filled onClick={() => void loadWithRole(pendingLoadRole, "cancelAffectedAndReload")}>
                  Cancel affected &amp; reload
                </SmallButton>
              </div>
            </div>
          )}
          <div className="flex flex-col gap-2">
            {roleOptions.map((option) => (
              <button
                key={`role-${option.value}`}
                type="button"
                onClick={() => void loadWithRole(option.value)}
                className={`rounded-panel border px-4 py-3 text-left transition ${
                  pendingLoadRole === option.value
                    ? "border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(231,229,224,0.11)]"
                    : "border-[var(--border)] bg-transparent hover:bg-[rgba(231,229,224,0.05)]"
                }`}
              >
                <div className="flex items-center gap-2">
                  <span className="text-subhead font-semibold text-[var(--text-primary)]">{option.label}</span>
                  {option.value === DEFAULT_MODEL_ROLE && (
                    <span className="mono rounded-control bg-[rgba(var(--mode-accent-rgb),0.15)] px-1.5 py-0.5 text-label font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]">Default</span>
                  )}
                </div>
                <div className="mono mt-0.5 text-meta text-[var(--text-muted)]">{option.description}</div>
              </button>
            ))}
          </div>
          <div className="mt-4 flex justify-end">
            <button type="button" onClick={() => setRolePromptOpen(false)} className="mono rounded-control border border-[var(--border)] bg-transparent px-3 py-1.5 text-ui text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.04)]">Cancel</button>
          </div>
        </div>
      </div>
    )}
    {/* 300px could not fit a name and its quantisation, so two builds of the
        same model looked identical. Wide enough for both, still bounded. */}
    <div className="grid min-h-0 flex-1 grid-cols-[minmax(340px,24%)_minmax(0,1fr)] overflow-hidden" data-model-control-local>
      <aside className="min-h-0 p-2">
        <div className="flex h-full flex-col overflow-hidden rounded-surface border border-[var(--glass-border-hi)] bg-[rgba(28,28,32,0.5)] shadow-[0_18px_44px_rgba(0,0,0,0.28)]">
          <div className="flex items-center gap-2 px-3 py-3">
            <Folder size={13} className="text-[var(--mode-accent)]" />
            <span className="mono text-meta font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">Local Models</span>
            <span data-model-library-count className="mono ml-auto text-meta text-[var(--text-muted)]">
              {models.length}
            </span>
          </div>
          <label className="mx-2 mb-2 flex h-9 items-center gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.34)] px-3">
            <Search size={12} className="shrink-0 text-[var(--text-muted)]" />
            <input
              value={query}
              onChange={(event) => setQuery(event.currentTarget.value)}
              placeholder="Search models..."
              className="min-w-0 flex-1 border-0 bg-transparent text-ui text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </label>
          <div className="rail-scroll flex-1 overflow-auto px-2 pb-3">
            {filtered.map((model) => {
              const canonicalModel = canonicalLocalModels.get(model.id);
              const isFav = canonicalModel?.favorite || favorites.has(model.id);
              return (
                <div key={model.id} className="group relative mb-1.5">
                  <button
                    type="button"
                    data-model-library-row={model.id}
                    data-active={model.id === selected?.id}
                    onClick={() => { void selectModel(model.id); }}
                    className={`w-full rounded-panel border px-3 py-2.5 text-left transition ${
                      model.id === selected?.id
                        ? "border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(231,229,224,0.09)]"
                        : "border-transparent bg-transparent hover:bg-[rgba(231,229,224,0.05)]"
                    }`}
                  >
                    <div className="flex items-center gap-2 pr-4">
                      {/* Logo answers "what model is this?", the dot answers
                          "is it loaded?" — both belong on the row. */}
                      {canonicalModel && <ModelLogo model={canonicalModel} size="sm" />}
                      <StatusDot
                        tone={state?.inferenceStatus.loaded && model.id.replace(/\\/g, "/") === state.inferenceStatus.modelId.replace(/\\/g, "/") ? "green" : "muted"}
                        pulse={state?.inferenceStatus.loaded && model.id.replace(/\\/g, "/") === state.inferenceStatus.modelId.replace(/\\/g, "/")}
                      />
                      <span className="mono min-w-0 flex-1 truncate text-ui font-bold text-[var(--text-primary)]" title={model.name}>
                        {model.displayName || model.name}
                      </span>
                    </div>
                    <div className="mono mt-1.5 flex items-center justify-between gap-2 text-label text-[var(--text-muted)]">
                      <span className="min-w-0 truncate">
                        {[model.paramsLabel, model.quant !== "GGUF" ? model.quant : null, formatBytes(model.sizeBytes)]
                          .filter(Boolean)
                          .join(" · ")}
                      </span>
                      <span>
                        {state?.inferenceStatus.loaded && model.id.replace(/\\/g, "/") === state.inferenceStatus.modelId.replace(/\\/g, "/")
                          ? (roleOptions.find((o) => o.value === loadedModelRole)?.label ?? "Both")
                          : formatDate(model.lastModified)}
                      </span>
                    </div>
                  </button>
                  <button
                    type="button"
                    onClick={(e) => { e.stopPropagation(); canonicalModel ? toggleModel(canonicalModel) : toggleFavorite(model.id); }}
                    className={`absolute right-2 top-2 flex h-5 w-5 items-center justify-center rounded-control transition ${isFav ? "opacity-100" : "opacity-0 group-hover:opacity-60 hover:!opacity-100"}`}
                    title={isFav ? "Remove from favorites" : "Add to favorites"}
                  >
                    <Star size={11} fill={isFav ? "var(--accent-gold)" : "none"} stroke={isFav ? "var(--accent-gold)" : "var(--text-muted)"} />
                  </button>
                </div>
              );
            })}
          </div>
        </div>
      </aside>
      <section className="min-h-0 overflow-auto px-7 py-6">
        {selectedFrontierModelId && (() => {
          const model = connectedFrontierModels.find((m) => m.fmId === selectedFrontierModelId);
          if (!model) return null;
          const isActive = activeFrontierFmId === model.fmId;
          const isSub = model.kind === "subscription";
          return (
            <div>
              <div className="mb-5 flex items-center gap-3">
                <h1 className="m-0 min-w-0 truncate text-display font-bold text-[var(--text-primary)]">{model.name}</h1>
                <Badge tone={isSub ? "gold" : "accent"}>{isSub ? "Subscription" : "API"}</Badge>
                <span className="mono text-meta text-[var(--text-muted)]">
                  {model.providerLabel} · {(model.contextWindow ?? 0).toLocaleString()} ctx
                </span>
                <span className="ml-auto" />
                {isActive && (
                  <SmallButton tone="amber" onClick={() => void handleDeactivateFrontierModel()} disabled={frontierActivating}>
                    Deactivate
                  </SmallButton>
                )}
                <SmallButton tone={isSub ? "gold" : "accent"} filled onClick={() => void handleActivateFrontierModel(model)} disabled={frontierActivating || isActive}>
                  {frontierActivating ? "Activating…" : isActive ? "Active" : "Activate"}
                </SmallButton>
              </div>
              <div className="mono mb-5 text-meta text-[var(--text-secondary)]">{model.id}</div>
              {isActive && (
                <div className="inline-flex items-center gap-2 rounded-control bg-[rgba(61,186,110,0.12)] px-3 py-1.5 mb-4">
                  <StatusDot tone="green" pulse />
                  <span className="mono text-meta font-semibold text-[var(--status-green)]">Active — inference routed to this model</span>
                </div>
              )}
              <PanelCard title="Model Info">
                <div className="grid grid-cols-[auto_1fr] gap-x-6 gap-y-2">
                  <span className="mono text-meta text-[var(--text-muted)]">Provider</span>
                  <span className="mono text-meta text-[var(--text-secondary)]">{model.providerLabel}</span>
                  <span className="mono text-meta text-[var(--text-muted)]">Access</span>
                  <span className="mono text-meta text-[var(--text-secondary)]">{isSub ? "ChatGPT subscription (OAuth)" : "API key"}</span>
                  <span className="mono text-meta text-[var(--text-muted)]">Context</span>
                  <span className="mono text-meta text-[var(--text-secondary)]">{(model.contextWindow ?? 0).toLocaleString()} tokens</span>
                  {model.pricing && (
                    <>
                      <span className="mono text-meta text-[var(--text-muted)]">Input</span>
                      <span className="mono text-meta text-[var(--text-secondary)]">${model.pricing.inputPerMillion.toFixed(2)} / M tokens</span>
                      <span className="mono text-meta text-[var(--text-muted)]">Output</span>
                      <span className="mono text-meta text-[var(--text-secondary)]">${model.pricing.outputPerMillion.toFixed(2)} / M tokens</span>
                    </>
                  )}
                  {(() => {
                    // Reasoning effort is a per-role preference clamped to this
                    // model's documented effort set; the dropdowns appear for
                    // whichever agent role this model currently serves.
                    const efforts = reasoningEffortsForRoute(
                      isSub ? "subscription" : "frontier",
                      model.providerId,
                      model.id,
                      model.supportedReasoningEfforts,
                    );
                    if (efforts.length === 0) return null;
                    const servesCaveman = Boolean(activeModelStatus?.loaded) && activeModelStatus?.modelId === model.id;
                    const servesSubagent = activeModelStatus?.subagentModelId === model.id;
                    const roleRows = [
                      ...(servesCaveman
                        ? [{ role: "caveman" as const, label: agentName, stored: cavemanReasoningEffort }]
                        : []),
                      ...(servesSubagent
                        ? [{ role: "subagent" as const, label: "Sub-agent", stored: subagentReasoningEffort }]
                        : []),
                    ];
                    if (roleRows.length === 0) {
                      return (
                        <>
                          <span className="mono text-meta text-[var(--text-muted)]">Reasoning</span>
                          <span className="mono text-meta text-[var(--text-secondary)]">
                            {efforts.map((value) => REASONING_EFFORT_LABELS[value]).join(" · ")}
                          </span>
                        </>
                      );
                    }
                    return roleRows.map((row) => {
                      const effort = displayReasoningEffort(
                        efforts,
                        row.stored,
                        model.id,
                        model.defaultReasoningEffort,
                      );
                      return (
                        <Fragment key={row.role}>
                          <span className="mono text-meta text-[var(--text-muted)]">{row.label} reasoning</span>
                          <div data-role-reasoning-effort={row.role} data-role-reasoning-value={effort}>
                            <Dropdown
                              value={effort}
                              triggerClassName="h-7 rounded-control px-2 text-ui"
                              onChange={(value) => {
                                // §5.1 — the level belongs to this session. The
                                // preference stays the value a new session is
                                // seeded with (§5.2), so both are written: one
                                // as this session's choice, one as the default.
                                const owner = modelActionSessionId;
                                if (owner) {
                                  void inferenceSetSessionReasoningEffort(
                                    owner,
                                    row.role,
                                    value,
                                  ).catch(() => undefined);
                                }
                                void setReasoningEffort(
                                  row.role,
                                  value as ReasoningEffort,
                                ).catch(() => undefined);
                              }}
                              options={efforts.map((value) => ({ value, label: REASONING_EFFORT_LABELS[value] }))}
                            />
                          </div>
                        </Fragment>
                      );
                    });
                  })()}
                </div>
              </PanelCard>
            </div>
          );
        })()}
        {!selectedFrontierModelId && selected ? (
          <>
            <div className="mb-5 flex items-center gap-3">
              {(() => {
                const canonical = canonicalLocalModels.get(selected.id);
                return canonical ? <ModelLogo model={canonical} size="md" /> : null;
              })()}
              <h1 className="m-0 min-w-0 truncate text-display font-bold text-[var(--text-primary)]">{selected.name}</h1>
              <Badge tone="blue">GGUF</Badge>
              <span className="mono text-meta text-[var(--text-muted)]">
                {formatBytes(selected.sizeBytes)} · {selected.layerCount} layers · {selected.contextLength.toLocaleString()} ctx
              </span>
              {selectedModelLoaded && (
                <span className="mono text-meta text-[var(--text-secondary)]">
                  · {roleOptions.find((o) => o.value === loadedModelRole)?.label ?? "Both"}
                </span>
              )}
              <span className="ml-auto" />
              <SmallButton tone="red" onClick={openDeleteModal} data-model-delete-button>
                Delete
              </SmallButton>
              {loading && (
                <SmallButton tone="amber" onClick={() => void cancelLoad()} data-model-load-cancel>
                  Cancel
                </SmallButton>
              )}
              {!loading && selectedModelLoaded && (
                <SmallButton tone="amber" onClick={() => void ejectModel()} data-model-eject-button>
                  Eject Model
                </SmallButton>
              )}
              {/* Force Eject survives an eject that did not take. The model no
                  longer reads as loaded, but a process is still holding the GPU
                  and retrying is the only way out — so this stays reachable on
                  `unloadFailed` alone. */}
              {!loading && (unloadFailed || (selectedModelLoaded && ejectBlocked)) && (
                <SmallButton tone="red" onClick={() => void forceEjectModel()} data-model-force-eject-button>
                  Force Eject
                </SmallButton>
              )}
              <SmallButton
                tone="gold"
                filled
                onClick={handleLoad}
                disabled={loading || unloadFailed || (selectedModelLoaded && !loadedProfileDirty) || Boolean(splitError)}
              >
                {loadButtonLabel}
              </SmallButton>
            </div>
            <div className="mono mb-5 truncate text-meta text-[var(--text-secondary)]">{selected.path}</div>
            <div className="grid max-w-[1720px] grid-cols-[minmax(0,1fr)_560px] gap-5">
              <div className="col-span-full flex min-w-0 flex-col gap-4">
                <PanelCard title={vramCopy.title}>
                  <VramMeters rows={vramRows} copy={vramCopy} />
                  {loading && (
                    <Meter label="Loading model…" value={`${loadProgress}%`} pct={loadProgress} />
                  )}
                </PanelCard>
                <PanelCard title="Models In Use">
                  {/* §11.2 — the Local list carries active session counts, and
                      §11.3 marks this session's own selection ACTIVE. */}
                  <LocalModelsSection
                    models={canonicalCatalog.models.filter(
                      (model) => model.kind === "local" && model.loadedServerIds.length > 0,
                    )}
                    activeKey={
                      activeModelStatus?.loaded && activeModelStatus.route === "local"
                        ? canonicalModelKey("local", "local", activeModelStatus.modelId)
                        : null
                    }
                    onSelect={(model: CanonicalModel) => { void selectModel(model.modelId); }}
                    onToggleFavorite={toggleModel}
                    onUnbind={() => {
                      const owner = modelActionSessionId;
                      if (!owner) return;
                      void useActiveModelStore.getState().unbind(owner).catch(() => undefined);
                    }}
                    emptyLabel="No local model is loaded."
                  />
                </PanelCard>
                {(state?.localServers?.length ?? 0) > 0 && (
                  <PanelCard title="Local Servers">
                    <div className="flex flex-col gap-2" data-local-server-list>
                      {(state?.localServers ?? []).map((server) => {
                        const ownerCount = server.activeOwners.length;
                        const currentOwner = visibleSessionId
                          ? server.activeOwners.some((owner) => owner.sessionId === visibleSessionId)
                          : false;
                        return (
                          <div
                            key={server.serverId}
                            data-local-server-row={server.serverId}
                            data-local-server-owner-count={ownerCount}
                            className="flex flex-wrap items-center gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.34)] px-2.5 py-2"
                          >
                            <span className="mono text-meta font-semibold text-[var(--text-primary)]">{server.serverId}</span>
                            <span className="min-w-0 truncate text-ui text-[var(--text-secondary)]">{server.modelId || "unloaded"}</span>
                            <span className={`mono text-label ${server.healthy && server.healthReady ? "text-[var(--status-green)]" : "text-[var(--status-amber)]"}`}>
                              {server.healthy && server.healthReady ? "READY" : server.unloadFailed ? "EJECT FAILED" : "UNAVAILABLE"}
                            </span>
                            <span className="mono text-label text-[var(--text-muted)]">
                              {ownerCount} resident {ownerCount === 1 ? "owner" : "owners"}{currentOwner ? " · ACTIVE" : ""}
                            </span>
                            <span className="ml-auto" />
                            <SmallButton tone="amber" onClick={() => void ejectServer(server.serverId, false)} disabled={server.unloadFailed}>
                              Eject
                            </SmallButton>
                            {(ownerCount > 0 || server.unloadFailed) && (
                              <SmallButton tone="red" onClick={() => void ejectServer(server.serverId, true)}>
                                Force Eject
                              </SmallButton>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  </PanelCard>
                )}
                {activeRuns.length > 0 && (
                  <PanelCard title="Active Inference">
                    <div className="flex flex-col gap-1.5" data-active-runs={activeRuns.length}>
                      {activeRuns.map((run) => (
                        <div
                          key={run.requestId}
                          data-active-run-lane={run.lane}
                          className="flex items-center gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.34)] px-2.5 py-1.5"
                        >
                          <span className="min-w-0 truncate text-body font-semibold text-[var(--text-primary)]">
                            {run.label}
                          </span>
                          <span className="mono shrink-0 truncate text-label text-[var(--text-muted)]">
                            {run.requestId}
                          </span>
                          <span className="ml-auto" />
                          <SmallButton
                            tone="amber"
                            disabled={!run.sessionId}
                            onClick={() => run.sessionId && void stopRun(run.requestId, run.sessionId)}
                            title={run.sessionId ? "Stop this session's inference" : "This background run has no session owner; use Stop all inference"}
                          >
                            Stop
                          </SmallButton>
                        </div>
                      ))}
                      <div className="flex">
                        <span className="ml-auto" />
                        <SmallButton tone="red" onClick={() => void stopAllRuns()} data-stop-all-inference>
                          Stop all inference
                        </SmallButton>
                      </div>
                    </div>
                  </PanelCard>
                )}
                <PanelCard title="GPU Offload">
                  <div className="mb-3 flex items-center justify-between">
                    <span data-offload-layers data-offload-mode={gpuLayersMode} className="mono text-meta text-[var(--text-secondary)]">
                      {gpuLayersMode === "auto" ? "auto / fit" : `${offloadLayers} / ${offloadMax} layers`}
                    </span>
                    <span data-vram-projection={projectedVramMb} className="mono text-meta text-[var(--text-secondary)]">
                      projected {formatMb(projectedVramMb)}
                    </span>
                  </div>
                  <div className="grid h-4 gap-0.5" style={{ gridTemplateColumns: `repeat(${offloadMax}, minmax(0, 1fr))` }}>
                    {Array.from({ length: offloadMax }).map((_, index) => (
                      <div key={index} className={index < offloadLayers ? "bg-[var(--accent-gold)]" : "bg-[rgba(255,255,255,0.06)]"} />
                    ))}
                  </div>
                  <input
                    data-offload-slider
                    data-layer-offload-slider
                    aria-label="GPU offload layers"
                    data-help="Adjust how many model layers run on the GPU. Lower this if VRAM pressure makes inference unstable."
                    type="range"
                    min={0}
                    max={offloadMax}
                    value={offloadLayers}
                    disabled={gpuLayersMode !== "manual"}
                    onChange={(event) => setOffloadLayers(Number(event.currentTarget.value))}
                    className="mt-3 w-full accent-[var(--accent-gold)]"
                  />
                  {gpuLayersMode === "auto" && (
                    <p className="mono m-0 pt-1 text-meta text-[var(--text-muted)]">
                      llama.cpp chooses the layer count within the VRAM target.
                    </p>
                  )}
                  {(() => {
                    const gpus = state?.hardware.gpus ?? [];
                    if (gpus.length === 0) return null;
                    if (gpuLayersMode === "auto") {
                      return <span className="mono text-meta text-[var(--text-secondary)]">GPU placement Â· fit target</span>;
                    }
                    const tensorSplitArr = profile.tensorSplit;
                    const totalGpuVram = gpus.reduce((sum, gpu) => sum + gpu.vramTotalMb, 0);
                    const tensorSplitSum = tensorSplitArr?.length ? tensorSplitArr.reduce((s, v) => s + v, 0) : 0;
                    const gpuShares = tensorSplitSum > 0
                      ? gpus.map((_, i) => (tensorSplitArr![i] ?? 0) / tensorSplitSum)
                      : totalGpuVram > 0 ? gpus.map((gpu) => gpu.vramTotalMb / totalGpuVram) : gpus.map(() => 1 / gpus.length);
                    const perGpuLayers = gpuShares.map((share, i) => {
                      if (i === gpuShares.length - 1) {
                        const allocated = gpuShares.slice(0, -1).reduce((sum, _, j) => sum + Math.round(offloadLayers * gpuShares[j]), 0);
                        return offloadLayers - allocated;
                      }
                      return Math.round(offloadLayers * share);
                    });
                    return (
                      <div className="flex flex-wrap gap-4 pt-1">
                        {gpus.map((gpu, i) => (
                          <span key={gpu.index} className="mono text-meta text-[var(--text-secondary)]">{gpu.name} · {perGpuLayers[i] ?? 0}</span>
                        ))}
                        <span className="mono text-meta text-[var(--text-secondary)]">CPU · {offloadMax - offloadLayers}</span>
                      </div>
                    );
                  })()}
                </PanelCard>
              </div>
              <PanelCard title="Context + Placement">
                <div className="grid grid-cols-2 gap-3">
                  <SelectRow
                    label="Split Mode"
                    value={profile.splitMode ?? "layer"}
                    options={["layer", "row", "tensor", "none"]}
                    labels={["Layer (pipelined)", "Row (parallel)", "Tensor (experimental)", "None (single GPU)"]}
                    onChange={(splitMode) => updateProfile({ splitMode: splitMode as ModelProfile["splitMode"] })}
                    dataKey="split-mode"
                  />
                  <SelectRow
                    label="Main GPU"
                    value={String(profile.mainGpu ?? 0)}
                    options={mainGpuOptions}
                    labels={mainGpuLabels}
                    onChange={(mainGpu) => updateProfile({ mainGpu: normalizeOptionalInteger(Number(mainGpu), 0) })}
                    dataKey="main-gpu"
                  />
                </div>
                <div className="grid grid-cols-2 gap-3">
                  <SelectRow
                    label="KV cache mode"
                    value={profile.kvMode ?? "unified"}
                    options={["unified", "reserved"]}
                    labels={["Unified shared pool", "Reserved per slot"]}
                    onChange={(kvMode) => {
                      const parallel = Math.max(1, Number(profile.parallel ?? 4));
                      const maxSlotContext = Math.max(1, Math.floor(selected.contextLength / parallel));
                      const currentSlot = profile.contextPerSlot ?? Math.floor((profile.ctxSize ?? selected.contextLength) / parallel);
                      const initialSlotContext = Math.min(maxSlotContext, Math.max(1, currentSlot));
                      updateProfile(kvMode === "reserved"
                        ? { kvMode: "reserved", contextPerSlot: initialSlotContext }
                        : { kvMode: "unified" });
                    }}
                    dataKey="kv-mode"
                  />
                  <FieldNumber
                    label="Parallel"
                    value={Number(profile.parallel ?? 4)}
                    min={1}
                    step={1}
                    onChange={(parallel) => {
                      const nextParallel = Math.max(1, normalizeOptionalInteger(parallel, 1) ?? 1);
                      if ((profile.kvMode ?? "unified") === "reserved") {
                        const maxSlotContext = Math.max(1, Math.floor(selected.contextLength / nextParallel));
                        const currentSlot = profile.contextPerSlot ?? maxSlotContext;
                        updateProfile({
                          parallel: nextParallel,
                          contextPerSlot: Math.min(maxSlotContext, Math.max(1, currentSlot)),
                        });
                      } else {
                        updateProfile({ parallel: nextParallel });
                      }
                    }}
                  />
                </div>
                <ContextWindowControl
                  value={resolvedKv.mode === "reserved" ? Number(resolvedKv.contextPerSlot) : resolvedKv.totalContext}
                  max={resolvedKv.mode === "reserved" ? Math.max(1, Math.floor(selected.contextLength / resolvedKv.parallel)) : selected.contextLength}
                  onChange={(context) => resolvedKv.mode === "reserved"
                    ? updateProfile({ contextPerSlot: context })
                    : updateProfile({ ctxSize: context })}
                  withheld={withheld}
                />
                <p data-kv-context-summary className="mono m-0 text-meta text-[var(--text-muted)]">
                  {resolvedKv.mode === "reserved"
                    ? `Context per slot · ${resolvedKv.parallel} slots × ${resolvedKv.contextPerSlot?.toLocaleString()} tokens = ${resolvedKv.totalContext.toLocaleString()} total context`
                    : `Unified pool · ${resolvedKv.totalContext.toLocaleString()} total context shared dynamically`}
                </p>
                <ToggleRow label="Flash Attention" checked={Boolean(profile.flashAttention)} onChange={(flashAttention) => updateProfile({ flashAttention })} />
                <div className="grid grid-cols-2 gap-3">
                  <SelectRow label="K Cache" value={profile.cacheTypeK ?? "f16"} options={["f16", "q8_0", "q4_0", "q5_1"]} onChange={(cacheTypeK) => updateProfile({ cacheTypeK })} />
                  <SelectRow label="V Cache" value={profile.cacheTypeV ?? "f16"} options={["f16", "q8_0", "q4_0", "q5_1"]} onChange={(cacheTypeV) => updateProfile({ cacheTypeV })} />
                </div>
                <div className="grid grid-cols-2 gap-3">
                  <SelectRow
                    label="MMProj"
                    value={profile.mmproj ?? ""}
                    options={["", ...(state?.mmprojModels.map((model) => model.id) ?? [])]}
                    labels={["Auto (match in model folder)", ...(state?.mmprojModels.map((model) => model.name) ?? [])]}
                    onChange={(mmproj) => updateProfile({ mmproj: mmproj || null })}
                  />
                  <SelectRow
                    label="Embedding"
                    value={profile.embeddingModelId ?? ""}
                    options={["", ...(state?.embeddingModels.map((model) => model.id) ?? [])]}
                    labels={["None", ...(state?.embeddingModels.map((model) => model.name) ?? [])]}
                    onChange={(embeddingModelId) => void selectEmbeddingModel(embeddingModelId || null)}
                    dataKey="embedding-model-select"
                  />
                </div>
                <SelectRow
                  label="Vision capability"
                  value={profile.vision === true ? "yes" : profile.vision === false ? "no" : ""}
                  options={["", "yes", "no"]}
                  labels={["Auto (detect on load)", "Vision-capable (native multimodal)", "Text-only (never auto-attach projector)"]}
                  onChange={(value) => updateProfile({ vision: value === "" ? null : value === "yes" })}
                />
                <div className="my-1 h-px bg-[rgba(231,229,224,0.09)]" />
                {splitError && (
                  <p data-tensor-split-error className="mono m-0 text-meta font-semibold text-[var(--status-red)]">
                    {splitError}
                  </p>
                )}
                <TensorSplitControls value={tensorSplit} onChange={setTensorSplitText} />
                <div className="my-1 h-px bg-[rgba(231,229,224,0.09)]" />
                <CollapsibleRow label="Advanced Settings" open={advancedOpen} onToggle={() => setAdvancedOpen((open) => !open)} />
                {advancedOpen && (
                  <div data-advanced-settings-panel className="grid grid-cols-2 gap-5 pt-1">
                    <div className="flex flex-col gap-3">
                      <SectionLabel>Performance</SectionLabel>
                      <SelectRow
                        label="GPU Layers"
                        value={gpuLayersMode}
                        options={["manual", "auto", "all"]}
                        labels={["Manual count", "Auto-fit", "All layers"]}
                        onChange={(gpuLayersMode) => updateProfile({ gpuLayersMode: gpuLayersMode as ModelProfile["gpuLayersMode"] })}
                        dataKey="gpu-layers-mode"
                      />
                      <MultiSelectRow
                        label="Speculative"
                        values={parseSpecTypes(profile.specType)}
                        options={[...SPEC_TYPE_SELECTABLE]}
                        labels={SPEC_TYPE_LABELS}
                        placeholder="Disabled"
                        onChange={(specTypes) => updateProfile({ specType: serializeSpecTypes(specTypes) })}
                        dataKey="spec-type"
                      />
                      {/* The draft knobs belong to the draft-* types only.
                          ngram-mod proposes from the context's own ngrams, so
                          it has neither a draft model nor a draft-n-max. */}
                      {parseSpecTypes(profile.specType).some((type) => type !== SPEC_TYPE_NGRAM_MOD) && (
                        <>
                          <FieldNumber
                            label="Draft Max"
                            value={Number(profile.specDraftNMax ?? 2)}
                            min={MIN_SPEC_DRAFT_N_MAX}
                            max={MAX_SPEC_DRAFT_N_MAX}
                            step={1}
                            onChange={(specDraftNMax) => updateProfile({ specDraftNMax: normalizeSpecDraftNMax(specDraftNMax) })}
                          />
                          <SelectRow
                            label="Draft Model"
                            value={profile.specDraftModel ?? ""}
                            options={["", ...draftModels.map((m) => m.id)]}
                            labels={[parseSpecTypes(profile.specType).includes("draft-dflash") ? "Select a DFlash model" : parseSpecTypes(profile.specType).includes("draft-dspark") ? "Select a DSpark model" : "None (embedded heads)", ...draftModels.map((m) => m.name)]}
                            onChange={(specDraftModel) => updateProfile({ specDraftModel: specDraftModel || null })}
                          />
                        </>
                      )}
                      {parseSpecTypes(profile.specType).includes(SPEC_TYPE_NGRAM_MOD) && (
                        <>
                          <FieldNumber
                            label="Ngram Match"
                            value={Number(profile.specNgramModNMatch ?? SPEC_NGRAM_MOD_DEFAULTS.nMatch)}
                            min={1}
                            max={4096}
                            step={1}
                            onChange={(value) => updateProfile({ specNgramModNMatch: normalizeOptionalInteger(value, 1) })}
                          />
                          <FieldNumber
                            label="Ngram Min"
                            value={Number(profile.specNgramModNMin ?? SPEC_NGRAM_MOD_DEFAULTS.nMin)}
                            min={1}
                            max={4096}
                            step={1}
                            onChange={(value) => updateProfile({ specNgramModNMin: normalizeOptionalInteger(value, 1) })}
                          />
                          <FieldNumber
                            label="Ngram Max"
                            value={Number(profile.specNgramModNMax ?? SPEC_NGRAM_MOD_DEFAULTS.nMax)}
                            min={1}
                            max={4096}
                            step={1}
                            onChange={(value) => updateProfile({ specNgramModNMax: normalizeOptionalInteger(value, 1) })}
                          />
                        </>
                      )}
                      <FieldNumber label="Batch Size" value={Number(profile.batchSize ?? 2048)} min={1} max={8192} step={64} onChange={(batchSize) => updateProfile({ batchSize: normalizeOptionalInteger(batchSize, 1) })} />
                      <FieldNumber label="Micro Batch Size" value={Number(profile.ubatchSize ?? 512)} min={1} max={4096} step={32} onChange={(ubatchSize) => updateProfile({ ubatchSize: normalizeOptionalInteger(ubatchSize, 1) })} />
                      <ToggleRow label="Warmup" checked={Boolean(profile.warmup)} onChange={(warmup) => updateProfile({ warmup })} />
                      <ToggleRow label="Perf timings" checked={Boolean(profile.perf)} onChange={(perf) => updateProfile({ perf })} />
                    </div>
                    <div className="flex flex-col gap-3">
                      <SectionLabel>Compute</SectionLabel>
                      <FieldNumber label="Threads" value={Number(profile.threads ?? 0)} min={0} max={64} step={1} onChange={(threads) => updateProfile({ threads: threads > 0 ? normalizeOptionalInteger(threads, 1) : undefined })} />
                      <FieldNumber label="Seed" value={Number(profile.seed ?? -1)} min={-1} max={2147483647} step={1} onChange={(seed) => updateProfile({ seed: normalizeOptionalInteger(seed) })} />
                      <ToggleRow label="Embedding Mode" checked={Boolean(profile.embeddingMode)} onChange={(embeddingMode) => updateProfile({ embeddingMode })} />
                      <SectionLabel>Memory</SectionLabel>
                      <ToggleRow label="Fit to VRAM" checked={Boolean(profile.fit ?? true)} onChange={(fit) => updateProfile({ fit })} />
                      <FieldNumber label="VRAM Reserve (MiB)" value={Number(profile.fitTarget ?? 1024)} min={1} max={65536} step={128} onChange={(fitTarget) => updateProfile({ fitTarget: normalizeOptionalInteger(fitTarget, 1) })} />
                      <ToggleRow label="Prompt Cache" checked={Boolean(profile.cachePrompt ?? true)} onChange={(cachePrompt) => updateProfile({ cachePrompt })} />
                      <FieldNumber label="Cache Reuse Min Chunk" value={Number(profile.cacheReuse ?? 0)} min={0} max={8192} step={16} onChange={(cacheReuse) => updateProfile({ cacheReuse: normalizeOptionalInteger(cacheReuse, 0) })} />
                      <FieldNumber label="Cache RAM (MiB)" value={Number(profile.cacheRam ?? 8192)} min={-1} max={1048576} step={256} onChange={(cacheRam) => updateProfile({ cacheRam: normalizeOptionalInteger(cacheRam, -1) })} />
                      <ToggleRow label="mmap" checked={Boolean(profile.mmap ?? true)} onChange={(mmap) => updateProfile({ mmap })} />
                      <ToggleRow label="Keep in memory" checked={Boolean(profile.mlock)} onChange={(mlock) => updateProfile({ mlock })} />
                    </div>
                  </div>
                )}
              </PanelCard>
              <PanelCard title="Generation">
                <RangeNumber
                  label="Temperature"
                  value={Number(generationParams.temperature ?? 0.7)}
                  min={0}
                  max={2}
                  step={0.05}
                  onChange={(temperature) => updateGenerationParams({ temperature })}
                />
                <MaxTokensControl
                  maxTokens={generationParams.maxTokens ?? 0}
                  ctxSize={resolvedKv.mode === "reserved" ? (resolvedKv.contextPerSlot ?? resolvedKv.totalContext) : resolvedKv.totalContext}
                  onMaxTokensChange={(maxTokens) => updateGenerationParams({ maxTokens })}
                />
                <ReasoningBudgetControl
                  value={generationParams.reasoningBudget ?? null}
                  onChange={(reasoningBudget) => updateGenerationParams({ reasoningBudget })}
                />
                <FieldNumber label="Top K" value={Number(generationParams.topK ?? 40)} min={0} max={500} step={1} onChange={(topK) => updateGenerationParams({ topK: normalizeOptionalInteger(topK, 0) })} />
                <FieldNumber label="Top P" value={Number(generationParams.topP ?? 0.95)} min={0} max={1} step={0.01} onChange={(topP) => updateGenerationParams({ topP })} />
                <FieldNumber label="Min P" value={Number(generationParams.minP ?? 0.05)} min={0} max={1} step={0.01} onChange={(minP) => updateGenerationParams({ minP })} />
                <FieldNumber label="Repeat Penalty" value={Number(generationParams.repeatPenalty ?? 1.1)} min={0} max={4} step={0.05} onChange={(repeatPenalty) => updateGenerationParams({ repeatPenalty })} error={repeatPenaltyError(Number(generationParams.repeatPenalty ?? 1.1))} />
                <FieldNumber label="Presence Penalty" value={Number(generationParams.presencePenalty ?? 0)} min={-2} max={2} step={0.05} onChange={(presencePenalty) => updateGenerationParams({ presencePenalty })} />
                <input
                  data-generation-stop-input
                  value={(generationParams.stop ?? []).join(", ")}
                  onChange={(event) => updateGenerationParams({ stop: event.currentTarget.value.split(",").map((item) => item.trim()).filter(Boolean) })}
                  placeholder="Stop strings, comma separated"
                  className="h-9 w-full rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.72)] px-3 text-body font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
                />
                <ContinuityProtectionRow
                  value={generationParams.continuityTier ?? CONTINUITY_TIER_DEFAULT}
                  onChange={(continuityTier) => updateGenerationParams({ continuityTier })}
                  keepFullToolTranscript={generationParams.keepFullToolTranscript === true}
                  onKeepFullToolTranscriptChange={(keepFullToolTranscript) =>
                    updateGenerationParams({ keepFullToolTranscript })
                  }
                  toolCallCompaction={generationParams.toolCallCompaction === true}
                  onToolCallCompactionChange={(toolCallCompaction) =>
                    updateGenerationParams({ toolCallCompaction })
                  }
                />
              </PanelCard>
            </div>
          </>
        ) : (
          !selectedFrontierModelId && (
            <div className="rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-8 text-subhead text-[var(--text-secondary)]">
              No GGUF models found under the configured data root.
            </div>
          )
        )}
      </section>
    </div>
    </>
  );
}

function VramMeters({ rows, copy }: { rows: ReturnType<typeof buildVramMeterRows>; copy: ReturnType<typeof vramPanelCopy> }) {
  if (rows.length === 0) {
    return (
      <p data-vram-cpu-only className="mono m-0 text-meta text-[var(--text-muted)]">
        CPU-only mode. No detected GPU VRAM allocation is available.
      </p>
    );
  }

  return (
    <>
      {rows.map((row) => {
        const cumulativeMb = row.liveUsedMb + row.estimatedAdditionalMb;
        const label = `${row.gpu.name} · ${formatMb(row.liveUsedMb)} live + ${formatMb(row.estimatedAdditionalMb)} selected est`;
        const value = `${formatMb(cumulativeMb)} / ${formatMb(row.displayTotalMb)}`;
        return <Meter key={row.gpu.index} label={label} value={value} pct={row.pct} tone={row.overCapacity ? "red" : "gold"} />;
      })}
      <p className="mono m-0 pt-1 text-meta text-[var(--text-muted)]">
        {copy.note}
      </p>
    </>
  );
}

function TensorSplitControls({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  const gpus = useModelControlStore((store) => store.state?.hardware.gpus ?? []);
  const [draft, setDraft] = useState(value);
  useEffect(() => setDraft(value), [value]);

  if (gpus.length === 0) {
    return (
      <div data-tensor-split-control data-tensor-split-mode="cpu" data-tensor-split-row-count={0}>
        <div className="mono mb-1 text-meta font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Tensor Split</div>
        <p className="mono m-0 text-meta text-[var(--text-muted)]">CPU-only mode. Tensor split is unavailable.</p>
      </div>
    );
  }

  if (gpus.length === 1) {
    return (
      <div data-tensor-split-control data-tensor-split-mode="single" data-tensor-split-row-count={1}>
        <div className="mono mb-1 text-meta font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Tensor Split</div>
        <p className="mono m-0 text-meta text-[var(--text-muted)]">
          Single GPU detected: {gpus[0]?.name}. Multi-GPU tensor split is unavailable.
        </p>
      </div>
    );
  }

  const parts = draft
    ? draft.split(",").map((part) => part.trim())
    : Array.from({ length: gpus.length }, () => "");
  const invalid = parts.length !== gpus.length || parts.some((part) => {
    const value = Number(part);
    return !Number.isFinite(value) || value < 0;
  });
  const commitDraft = () => onChange(draft);

  return (
    <div data-tensor-split-control data-tensor-split-mode="multi" data-tensor-split-row-count={gpus.length} data-tensor-split-valid={!invalid}>
      <div className="mono mb-1 text-meta font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Tensor Split</div>
      <div className="grid grid-cols-2 gap-2">
        {gpus.map((gpu, index) => (
          <label key={gpu.index} className="grid grid-cols-[1fr_72px] items-center gap-2">
            <span className="truncate text-ui font-semibold text-[var(--text-primary)]">{gpu.name}</span>
            <input
              data-tensor-split-input={index}
              value={parts[index] ?? ""}
              onChange={(event) => {
                const next = [...parts];
                next[index] = event.currentTarget.value;
                setDraft(next.join(","));
              }}
              onBlur={commitDraft}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  commitDraft();
                  event.currentTarget.blur();
                }
              }}
              className="h-8 rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.72)] px-2 text-right text-body font-semibold text-[var(--text-primary)] outline-none"
            />
          </label>
        ))}
      </div>
      {invalid && (
        <p className="mono m-0 pt-1 text-meta text-[var(--status-red)]">
          Enter one finite non-negative value per detected GPU.
        </p>
      )}
    </div>
  );
}

function FrontierPanel() {
  const frontierStore = useFocusedSessionStore();
  const frontierActionSessionId = frontierStore((store) => uiModelActionSessionId(store));
  const providers = useFrontierStore((state) => state.providers);
  const refresh = useFrontierStore((state) => state.refresh);
  const isLoading = useFrontierStore((state) => state.isLoading);
  const isRefreshing = useFrontierStore((state) => state.isRefreshing);
  const error = useFrontierStore((state) => state.error);
  const statusMessage = useFrontierStore((state) => state.statusMessage);
  const { refresh: refreshSubscription, refreshModels: refreshSubscriptionModels, error: subscriptionError, statusMessage: subscriptionStatusMessage } = useSubscription();
  const bannerMessage = error ?? subscriptionError ?? statusMessage ?? subscriptionStatusMessage;
  const bannerTone = error || subscriptionError ? toneVar.red : toneVar.green;
  const catalog = useModelCatalogStore((state) => state.catalog);
  const activeModel = useActiveModelStatus(frontierActionSessionId);
  // Without this the button kept reading a stale route and never flipped to
  // "Active" even when activation had succeeded.
  const refreshActiveModel = useActiveModelStore((state) => state.refresh);
  const toggleFavorite = useFavoritesStore((state) => state.toggleModel);
  const subscriptionStatuses = useSubscriptionStore((state) => state.statusesByProvider);
  const refreshModelsForProvider = useSubscriptionStore((state) => state.refreshModels);
  const [selectedModelKey, setSelectedModelKey] = useState<string | null>(null);
  const [modelBusy, setModelBusy] = useState(false);
  const [activateError, setActivateError] = useState<string | null>(null);
  const [rolePromptOpen, setRolePromptOpen] = useState(false);
  const [query, setQuery] = useState("");
  const agentName = usePreferencesStore((store) => store.preferences?.agentName?.trim() || "Caveman");
  const selectedModel = selectedModelKey ? catalog.modelsByKey[selectedModelKey] ?? null : null;
  // The rail lists every routable frontier model — API-key and subscription
  // alike — because that is the distinction the tab is named for, not one of
  // its two halves.
  const frontierModels = catalog.models.filter((model) => model.kind === "frontier" || model.kind === "subscription");
  const needle = query.trim().toLowerCase();
  const visibleModels = needle
    ? frontierModels.filter((model) =>
        `${model.label} ${model.modelId} ${model.providerLabel}`.toLowerCase().includes(needle),
      )
    : frontierModels;

  useEffect(() => {
    void refresh();
    void refreshSubscription();
    void refreshSubscriptionModels();
  }, [refresh, refreshSubscription, refreshSubscriptionModels]);

  // A provider card reports its model count from the connection status, but the
  // list behind that count was only fetched at connect time. After a restart
  // Grok and Claude read "Connected · 7 models" with no models in the catalog
  // at all — the count was true and the list was never asked for. Fetch each
  // connected provider's list once its status lands; the store dedupes and
  // caches, so a provider is asked once.
  const connectedSubscriptions = SUBSCRIPTION_CATALOG_PROVIDERS
    // A local provider has no status to wait on; its models come from the same
    // provider config every other subscription's do.
    .filter((provider) => provider.local === true || subscriptionStatuses[provider.id]?.connected)
    .map((provider) => provider.id)
    .join(",");
  useEffect(() => {
    for (const providerId of connectedSubscriptions.split(",").filter(Boolean)) {
      void refreshModelsForProvider({ providerId });
    }
  }, [connectedSubscriptions, refreshModelsForProvider]);

  return (
    <div
      className="grid min-h-0 flex-1 grid-cols-[300px_minmax(0,1fr)] overflow-hidden"
      data-model-control-frontier
      data-frontier-panel
      data-frontier-card-count={providers.length}
      data-frontier-loading={isLoading}
      data-frontier-refreshing={isRefreshing}
    >
      {rolePromptOpen && selectedModel && (
        <ModelRoleDialog
          modelName={selectedModel.label}
          options={modelRoleOptions(agentName)}
          defaultRole={DEFAULT_MODEL_ROLE}
          busy={modelBusy}
          onCancel={() => setRolePromptOpen(false)}
          onChoose={(role) => {
            setRolePromptOpen(false);
            setModelBusy(true);
            setActivateError(null);
            void (async () => {
              const actionSessionId = await ensureUiModelActionSessionId(frontierStore);
              if (selectedModel.kind === "subscription") {
                await inferenceActivateSubscriptionModel(selectedModel.modelId, role, selectedModel.providerId, actionSessionId);
              } else {
                await inferenceActivateFrontierModel(selectedModel.providerId, selectedModel.modelId, selectedModel.contextMax ?? 128000, role, actionSessionId);
              }
              await refreshActiveModel(actionSessionId);
            })()
              // A swallowed rejection is why this button could be pressed
              // repeatedly, flicker through "Activating…" and report nothing
              // at all — the failure had nowhere to go.
              .catch((caught) => setActivateError(formatErrorMessage(caught, "Could not activate this model.")))
              .finally(() => setModelBusy(false));
          }}
        />
      )}
      <aside className="min-h-0 p-2">
        <div className="flex h-full flex-col overflow-hidden rounded-surface border border-[var(--glass-border-hi)] bg-[rgba(28,28,32,0.5)] shadow-[0_18px_44px_rgba(0,0,0,0.28)]">
          <div className="flex items-center gap-2 px-3 py-3">
            <Cloud size={13} className="text-[var(--mode-accent)]" />
            <span className="mono text-meta font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">Frontier Models</span>
            <span data-frontier-library-count className="mono ml-auto text-meta text-[var(--text-muted)]">
              {frontierModels.length}
            </span>
          </div>
          <label className="mx-2 mb-2 flex h-9 items-center gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.34)] px-3">
            <Search size={12} className="shrink-0 text-[var(--text-muted)]" />
            <input
              value={query}
              onChange={(event) => setQuery(event.currentTarget.value)}
              placeholder="Search models..."
              className="min-w-0 flex-1 border-0 bg-transparent text-ui text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </label>
          <div className="rail-scroll flex-1 overflow-auto px-2 pb-3">
            <FrontierModelsSection
              models={visibleModels}
              selectedKey={selectedModelKey}
              onSelect={(model) => setSelectedModelKey(model.key)}
              onToggleFavorite={toggleFavorite}
              searching={needle.length > 0}
              emptyLabel={
                frontierModels.length === 0
                  ? isLoading
                    ? "Loading frontier models..."
                    : "No frontier models connected."
                  : "No models match that search."
              }
            />
          </div>
        </div>
      </aside>
      <section className="min-h-0 overflow-auto px-7 py-6">
        <div className="mb-5">
          <h1 className="m-0 text-display font-semibold text-[var(--text-primary)]">Frontier Models</h1>
          <p className="m-0 mt-1 max-w-[760px] text-body leading-5 text-[var(--text-muted)]">Connect your API keys and subscriptions · Choose the model · Rank the providers</p>
          {bannerMessage && (
            <div className="mt-2 text-ui font-semibold" style={{ color: bannerTone }}>
              {bannerMessage}
            </div>
          )}
        </div>
        {/* The selected model and its host table sit above the two-column
            grid rather than inside its left column: the routing table is six
            columns wide, and squeezed beside a 320px sidebar it scrolls away
            the two columns — context ceiling and uptime — that decide whether
            a cheap host is one you can actually rank first. */}
        {selectedModel && (
          <div className="mb-4 flex max-w-[1180px] min-w-0 flex-col gap-3">
            <div className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-3" data-frontier-selected-model={selectedModel.key}>
                <div className="flex items-center gap-2">
                  <ProviderLogo logoKey={selectedModel.logoKey} providerLabel={selectedModel.providerLabel} size="md" />
                  <div className="min-w-0 flex-1">
                    <div className="truncate text-body font-semibold text-[var(--text-primary)]">{selectedModel.label}</div>
                    <div className="mono text-label text-[var(--text-muted)]">{selectedModel.providerLabel} · {selectedModel.contextMax?.toLocaleString() ?? "?"} ctx</div>
                  </div>
                  {/* Loading a model is a role decision — main agent,
                      sub-agents, or both — everywhere else in the app. This
                      button used to answer it silently with "both", so the tab
                      named for frontier models was the one place a model could
                      not be reserved for sub-agent work. */}
                  {activeModel?.modelId === selectedModel.modelId && !modelBusy ? (
                    <Badge tone="green">Active</Badge>
                  ) : (
                    <SmallButton
                      tone="accent"
                      filled
                      disabled={modelBusy || selectedModel.availability !== "available"}
                      onClick={() => {
                        setActivateError(null);
                        setRolePromptOpen(true);
                      }}
                    >
                      {modelBusy ? "Activating…" : "Activate"}
                    </SmallButton>
                  )}
                </div>
                {activateError && (
                  <div className="mt-2 text-ui font-semibold text-[var(--status-red)]" data-frontier-activate-error>
                    {activateError}
                  </div>
                )}
            </div>
            {/* Which host serves this model, and in what order. Rendered only
                for a selected model: the listing is one request per model and
                has no bulk form, so the catalog refresh deliberately does not
                carry it. Returns null for providers that serve their own
                models, where "which host" has no answer. */}
            {selectedModel.kind !== "subscription" && (
              <ModelRoutingCard
                providerId={selectedModel.providerId as FrontierProviderId}
                modelId={selectedModel.modelId}
              />
            )}
          </div>
        )}
        <div className="grid max-w-[1180px] grid-cols-[minmax(0,1fr)_320px] gap-5">
          <div className="flex min-w-0 flex-col gap-3">
            {providers.length === 0 ? (
              <div className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-4 text-body font-semibold text-[var(--text-secondary)]" data-frontier-empty-state>
                {isLoading ? "Loading frontier providers..." : "No frontier providers available."}
              </div>
            ) : (
              [
                { key: "subscription", label: "Subscriptions", cards: providers.filter((p) => p.kind === "subscription") },
                { key: "api-key", label: "API Keys", cards: providers.filter((p) => p.kind !== "subscription") },
              ]
                .filter((group) => group.cards.length > 0)
                .map((group) => (
                  <div key={group.key} className="flex min-w-0 flex-col gap-3" data-frontier-group={group.key}>
                    <div className="mono mt-1 text-label font-semibold uppercase tracking-[2px] text-[var(--mode-accent)] opacity-70 first:mt-0">
                      {group.label}
                    </div>
                    {group.cards.map((provider) => (
                      <ProviderCard key={provider.id} provider={provider} />
                    ))}
                  </div>
                ))
            )}
          </div>
          {/* The Routing Policy selects were inert — hardcoded values with an
              empty onChange, backed by nothing. Removed rather than left
              looking like a setting. */}
          {/* One box, not two. The PanelCard wrapper repeated the heading the
              card inside it already carries — and `self-start` replaces the
              height the wrapper was absorbing, or the grid stretches this box
              down the whole column.

              The 30px is the left column's first group label ("Subscriptions")
              plus the gap-3 beneath it, so this box's top border lines up with
              the first provider card's rather than floating above it. */}
          <div className="mt-[30px] self-start rounded-panel border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3" data-frontier-key-storage="keyring">
            <div className="flex items-center gap-2">
              <ShieldCheck size={13} className="text-[var(--mode-accent)]" />
              <span className="text-body font-semibold text-[var(--text-primary)]">Key Storage</span>
            </div>
            <p className="m-0 mt-2 text-ui leading-5 text-[var(--text-secondary)]">Provider credentials are surfaced here only as connection state.</p>
          </div>
        </div>
      </section>
    </div>
  );
}

function IntegrationsPanel() {
  const { state: ttsState, providers, sttProviders, ttsProviders, installProgress, refresh: refreshTts, selectEngine, installEngine, connectCloud, disconnectCloud, statusMessage: ttsStatusMessage, error: ttsError, isLoading: ttsLoading, isRefreshing: ttsRefreshing } = useTts();
  const [voiceKeyModalOpen, setVoiceKeyModalOpen] = useState(false);
  const [voiceApiKey, setVoiceApiKey] = useState("");
  const [voiceKeyBusy, setVoiceKeyBusy] = useState(false);
  const [voiceKeyError, setVoiceKeyError] = useState<string | null>(null);

  const handleVoiceKeyConnect = async () => {
    setVoiceKeyBusy(true);
    try {
      await connectCloud("gpt-realtime-2", voiceApiKey.trim());
      setVoiceApiKey("");
      setVoiceKeyModalOpen(false);
      setVoiceKeyError(null);
    } catch (error) {
      setVoiceKeyError(formatErrorMessage(error, "OpenAI Realtime connect failed."));
    } finally {
      setVoiceKeyBusy(false);
    }
  };
  const messagingState = useMessagingStore((store) => store.state);
  const messagingBridges = useMessagingStore((store) => store.bridges);
  const messagingLoading = useMessagingStore((store) => store.isLoading);
  const messagingRefreshing = useMessagingStore((store) => store.isRefreshing);
  const refreshMessaging = useMessagingStore((store) => store.refresh);
  const connectMessaging = useMessagingStore((store) => store.connect);
  const disconnectMessaging = useMessagingStore((store) => store.disconnect);
  const messagingStatusMessage = useMessagingStore((store) => store.statusMessage);
  const setMessagingDmPolicy = useMessagingStore((store) => store.setDmPolicy);
  const respondMessagingPairing = useMessagingStore((store) => store.respondPairing);
  const setConversationalVoice = useMessagingStore((store) => store.setConversationalVoice);
  const conversationalVoiceReplies = useMessagingStore((store) => store.state?.conversationalVoiceReplies ?? true);
  const [bridgeTokenModal, setBridgeTokenModal] = useState<MessagingBridgeId | null>(null);
  const [bridgeToken, setBridgeToken] = useState("");
  const [bridgeBusy, setBridgeBusy] = useState<MessagingBridgeId | null>(null);
  const [bridgeError, setBridgeError] = useState<string | null>(null);
  const [tavilyState, setTavilyState] = useState<TavilyIntegrationState | null>(null);
  const [tavilyLoading, setTavilyLoading] = useState(false);
  const [tavilyApiKey, setTavilyApiKey] = useState("");
  const [tavilyModalOpen, setTavilyModalOpen] = useState(false);
  const [tavilyBusy, setTavilyBusy] = useState(false);
  const [tavilyError, setTavilyError] = useState<string | null>(null);
  const [braveState, setBraveState] = useState<WebSearchIntegrationState | null>(null);
  const [duckDuckGoState, setDuckDuckGoState] = useState<WebSearchIntegrationState | null>(null);
  const [braveApiKey, setBraveApiKey] = useState("");
  const [braveModalOpen, setBraveModalOpen] = useState(false);
  const [webSearchBusy, setWebSearchBusy] = useState<string | null>(null);
  const [webSearchError, setWebSearchError] = useState<string | null>(null);
  const bridgeInstall = useDependencyInstall("messaging-bridge");
  const [depAttributions, setDepAttributions] = useState<DepAttribution[]>([]);

  useEffect(() => {
    void refreshTts().catch(() => undefined);
    void refreshMessaging().catch(() => undefined);
    void dependencyAttributions().then(setDepAttributions).catch(() => undefined);
    setTavilyLoading(true);
    void getTavilyState()
      .then((state) => {
        setTavilyState(state);
        setTavilyError(null);
      })
      .catch((error) => {
        setTavilyError(formatErrorMessage(error, "Failed to load Tavily state."));
      })
      .finally(() => setTavilyLoading(false));
    void Promise.all([getBraveState(), getDuckDuckGoState()])
      .then(([brave, duckduckgo]) => {
        setBraveState(brave);
        setDuckDuckGoState(duckduckgo);
        setWebSearchError(null);
      })
      .catch((error) => {
        setWebSearchError(formatErrorMessage(error, "Failed to load web search integrations."));
      });
  }, [refreshMessaging, refreshTts]);

  const handleBridgeInstall = async () => {
    setBridgeError(null);
    bridgeInstall.beginInstall();
    try {
      await messagingInstallBridge();
    } catch (error) {
      setBridgeError(formatErrorMessage(error, "Bridge install failed."));
    }
  };

  const handleBridgeAction = async (bridge: MessagingBridge) => {
    setBridgeError(null);
    if (bridge.connected) {
      setBridgeBusy(bridge.id);
      try {
        await disconnectMessaging(bridge.id);
      } catch (error) {
        setBridgeError(formatErrorMessage(error, "Bridge disconnect failed."));
      } finally {
        setBridgeBusy(null);
      }
      return;
    }
    if (bridge.requiresToken) {
      setBridgeToken("");
      setBridgeTokenModal(bridge.id);
      return;
    }
    // WhatsApp: Pair — starts the Baileys QR flow; QR arrives via events.
    setBridgeBusy(bridge.id);
    try {
      await connectMessaging(bridge.id);
    } catch (error) {
      setBridgeError(formatErrorMessage(error, "Bridge pairing failed."));
    } finally {
      setBridgeBusy(null);
    }
  };

  const handleBridgeTokenConnect = async () => {
    if (!bridgeTokenModal || !bridgeToken.trim()) return;
    setBridgeBusy(bridgeTokenModal);
    setBridgeError(null);
    try {
      await connectMessaging(bridgeTokenModal, bridgeToken.trim());
      setBridgeTokenModal(null);
      setBridgeToken("");
    } catch (error) {
      setBridgeError(formatErrorMessage(error, "Token validation failed."));
    } finally {
      setBridgeBusy(null);
    }
  };

  const handleTavilyConnect = async () => {
    setTavilyBusy(true);
    try {
      const next = await connectTavily({ apiKey: tavilyApiKey });
      setTavilyState(next);
      setTavilyApiKey("");
      setTavilyModalOpen(false);
      setTavilyError(null);
    } catch (error) {
      setTavilyError(formatErrorMessage(error, "Tavily connect failed."));
    } finally {
      setTavilyBusy(false);
    }
  };

  const handleTavilyDisconnect = async () => {
    setTavilyBusy(true);
    try {
      const next = await disconnectTavily();
      setTavilyState(next);
      setTavilyApiKey("");
      setTavilyError(null);
    } catch (error) {
      setTavilyError(formatErrorMessage(error, "Tavily disconnect failed."));
    } finally {
      setTavilyBusy(false);
    }
  };

  const handleBraveConnect = async () => {
    setWebSearchBusy("brave");
    try {
      const next = await connectBrave(braveApiKey);
      setBraveState(next);
      setBraveApiKey("");
      setBraveModalOpen(false);
      setWebSearchError(null);
    } catch (error) {
      setWebSearchError(formatErrorMessage(error, "Brave connect failed."));
    } finally {
      setWebSearchBusy(null);
    }
  };

  const handleBraveDisconnect = async () => {
    setWebSearchBusy("brave");
    try {
      const next = await disconnectBrave();
      setBraveState(next);
      setWebSearchError(null);
    } catch (error) {
      setWebSearchError(formatErrorMessage(error, "Brave disconnect failed."));
    } finally {
      setWebSearchBusy(null);
    }
  };

  const handleDuckDuckGoInstall = async () => {
    setWebSearchBusy("duckduckgo");
    try {
      const next = await installDuckDuckGo();
      setDuckDuckGoState(next);
      setWebSearchError(null);
    } catch (error) {
      setWebSearchError(formatErrorMessage(error, "DuckDuckGo dependency install failed."));
    } finally {
      setWebSearchBusy(null);
    }
  };

  return (
    <section
      className="min-h-0 flex-1 overflow-auto px-6 py-5"
      data-model-control-integrations
      data-tts-panel="true"
      data-tts-provider-count={providers.length}
      data-tts-loading={ttsLoading}
      data-tts-refreshing={ttsRefreshing}
      data-tts-ffmpeg={ttsState?.ffmpegAvailable ?? false}
      data-tts-stt-engine={ttsState?.settings.selectedSttEngine ?? ""}
      data-tts-tts-engine={ttsState?.settings.selectedTtsEngine ?? ""}
      data-messaging-panel="true"
      data-messaging-bridge-count={messagingBridges.length}
      data-messaging-loading={messagingLoading}
      data-messaging-refreshing={messagingRefreshing}
      data-messaging-sidecar-localhost={messagingState?.sidecar.boundToLocalhost ?? false}
      data-messaging-rust-orchestrator={messagingState?.sidecar.rustOrchestrator ?? false}
      data-messaging-lifecycle={messagingState?.sidecar.lifecycleTiedToApp ?? false}
    >
      <div className="mb-5 flex items-start justify-between gap-4">
        <div>
          <h1 className="m-0 text-display font-semibold text-[var(--text-primary)]">Integrations</h1>
          {/* Was `hardwareRecommendation` — a CUDA/VRAM sentence that named one
              GPU, repeated the build card below it, and never said what the tab
              is. A subtitle's job is the tab, so it says the tab. */}
          <p className="m-0 mt-1 max-w-[760px] text-body leading-5 text-[var(--text-muted)]">Web search providers · Voice engines · Messaging bridges</p>
        </div>
        {/* The ffmpeg/bridge chip was a third copy of two facts the cards in
            the right column already state, in more detail. */}
      </div>
      {(ttsStatusMessage || ttsError || bridgeError || messagingStatusMessage || tavilyError || tavilyState?.error || webSearchError || braveState?.error || duckDuckGoState?.error) && (
        <div className={`mb-3 text-ui font-semibold ${ttsError || bridgeError || tavilyError || tavilyState?.error || webSearchError || braveState?.error || duckDuckGoState?.error ? "text-[var(--status-amber)]" : "text-[var(--status-green)]"}`}>
          {ttsError ?? bridgeError ?? webSearchError ?? braveState?.error ?? duckDuckGoState?.error ?? tavilyError ?? tavilyState?.error ?? messagingStatusMessage ?? ttsStatusMessage}
        </div>
      )}
      <div className="grid max-w-[1320px] grid-cols-[minmax(0,1fr)_360px] gap-5">
        <div className="flex min-w-0 flex-col gap-5">
          <div className="flex min-w-0 flex-col gap-3">
            <SectionLabel>Web Search</SectionLabel>
            <article
              data-tavily-card="true"
              data-tavily-connected={tavilyState?.connected ?? false}
              className="border-b border-[rgba(255,255,255,0.05)] px-1 py-4 last:border-b-0"
            >
              <div className="flex items-start gap-3">
                <IntegrationIcon brand="tavily" />
                <div className="min-w-0 flex-1">
                  <h3 className="m-0 truncate text-subhead font-semibold text-[var(--text-primary)]">Tavily API</h3>
                  <div className="mono mt-1 text-meta" style={{ color: tavilyState?.connected ? toneVar.green : toneVar.amber }}>
                    {tavilyLoading ? "Checking connection" : tavilyState?.connected ? "Connected" : "Not connected"} · live web search
                  </div>
                  <p className="m-0 mt-2 text-body leading-5 text-[var(--text-secondary)]">
                    Connect a Tavily API key for `tavily_search`. The key stays in secure keyring storage and is never returned to the renderer.
                  </p>
                  <div className="mt-2 flex flex-wrap gap-1">
                    <span className="rounded-control border border-[var(--border)] px-2 py-1 text-meta text-[var(--text-secondary)]">
                      {tavilyState?.account ?? "API key required"}
                    </span>
                  </div>
                </div>
                <SmallButton tone={tavilyState?.connected ? "red" : "amber"} onClick={tavilyState?.connected ? () => void handleTavilyDisconnect() : () => { setTavilyError(null); setTavilyModalOpen(true); }}>
                  {tavilyBusy ? "Working..." : tavilyState?.connected ? "Disconnect" : "Connect"}
                </SmallButton>
              </div>
            </article>
            <article
              data-brave-card="true"
              data-brave-connected={braveState?.connected ?? false}
              className="border-b border-[rgba(255,255,255,0.05)] px-1 py-4 last:border-b-0"
            >
              <div className="flex items-start gap-3">
                <IntegrationIcon brand="brave" />
                <div className="min-w-0 flex-1">
                  <h3 className="m-0 truncate text-subhead font-semibold text-[var(--text-primary)]">Brave Search API</h3>
                  <div className="mono mt-1 text-meta" style={{ color: braveState?.connected ? toneVar.green : toneVar.amber }}>
                    {braveState?.connected ? "Connected" : "Not connected"} · independent web search API
                  </div>
                  <p className="m-0 mt-2 text-body leading-5 text-[var(--text-secondary)]">
                    Connect a Brave API key for `brave_search`. The key is validated and stored in the secure keyring.
                  </p>
                  <div className="mt-2 flex flex-wrap gap-1">
                    <span className="rounded-control border border-[var(--border)] px-2 py-1 text-meta text-[var(--text-secondary)]">
                      {braveState?.account ?? "API key required"}
                    </span>
                  </div>
                </div>
                <SmallButton tone={braveState?.connected ? "red" : "amber"} onClick={braveState?.connected ? () => void handleBraveDisconnect() : () => { setWebSearchError(null); setBraveModalOpen(true); }}>
                  {webSearchBusy === "brave" ? "Working..." : braveState?.connected ? "Disconnect" : "Connect"}
                </SmallButton>
              </div>
            </article>
            <article
              data-duckduckgo-card="true"
              data-duckduckgo-connected={duckDuckGoState?.connected ?? false}
              className="border-b border-[rgba(255,255,255,0.05)] px-1 py-4 last:border-b-0"
            >
              <div className="flex items-start gap-3">
                <IntegrationIcon brand="duckduckgo" />
                <div className="min-w-0 flex-1">
                  <h3 className="m-0 truncate text-subhead font-semibold text-[var(--text-primary)]">DuckDuckGo</h3>
                  <div className="mono mt-1 text-meta" style={{ color: duckDuckGoState?.connected ? toneVar.green : toneVar.muted }}>
                    {duckDuckGoState?.connected ? "Available" : "Python library missing"} · local Python bridge
                  </div>
                  <p className="m-0 mt-2 text-body leading-5 text-[var(--text-secondary)]">
                    Enables `duckduckgo_search` when Python can import `duckduckgo_search.DDGS`.
                  </p>
                  <div className="mt-2 flex flex-wrap gap-1">
                    <span className="rounded-control border border-[var(--border)] px-2 py-1 text-meta text-[var(--text-secondary)]">
                      {duckDuckGoState?.account ?? "Managed dependency not installed"}
                    </span>
                  </div>
                </div>
                {!duckDuckGoState?.connected && (
                  <SmallButton tone="amber" onClick={() => void handleDuckDuckGoInstall()}>
                    {webSearchBusy === "duckduckgo" ? "Installing..." : "Install"}
                  </SmallButton>
                )}
              </div>
            </article>
          </div>
          <div className="flex min-w-0 flex-col gap-3">
            <SectionLabel>Local Runtime & Engines</SectionLabel>
            <DependencyInstallCard
              componentId="llama-runtime"
              title="Local Inference Runtime (llama.cpp)"
              description="Code Dweller's patched llama.cpp build for local model inference. Fresh installs ship logic only; this downloads the vetted runtime into app data."
              downloadLabel="~697 MB download"
              icon={<Cpu size={15} />}
              attribution={depAttributions.find((entry) => entry.component === "llama-runtime")}
            />
          </div>
          <McpServersSection />
          <div className="flex min-w-0 flex-col gap-3">
            <SectionLabel>Messaging Bridges</SectionLabel>
            {messagingBridges.length === 0 ? (
              <div className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-4 text-body font-semibold text-[var(--text-secondary)]" data-messaging-empty-state>
                {messagingLoading ? "Loading messaging bridges..." : "No messaging bridges available."}
              </div>
            ) : (
              messagingBridges.map((bridge) => (
                <MessagingBridgeCard
                  key={bridge.id}
                  bridge={bridge}
                  busy={bridgeBusy === bridge.id}
                  installed={bridgeInstall.installed}
                  installing={bridgeInstall.installing}
                  installProgress={bridgeInstall.progress}
                  attribution={depAttributions.find((entry) => entry.name === BRIDGE_LIBRARY[bridge.id])}
                  onInstall={() => void handleBridgeInstall()}
                  onAction={() => void handleBridgeAction(bridge)}
                  onSetPolicy={(policy) => void setMessagingDmPolicy(bridge.id, policy).catch(() => undefined)}
                  onRespondPairing={(code, approve) => void respondMessagingPairing(bridge.id, code, approve).catch(() => undefined)}
                />
              ))
            )}
            <button
              type="button"
              data-messaging-conversational-voice={conversationalVoiceReplies}
              onClick={() => void setConversationalVoice(!conversationalVoiceReplies).catch(() => undefined)}
              className="flex items-center justify-between gap-3 border-b border-[rgba(255,255,255,0.05)] px-1 py-4 text-left last:border-b-0"
            >
              <div className="min-w-0">
                <div className="text-body font-semibold text-[var(--text-primary)]">Conversational voice replies</div>
                {/* Two actors, and earlier wordings named neither. The inbound
                    `isVoiceTranscript` is a contact's voice note; the same flag
                    becomes `voiceOut`, so the agent answers in kind. This only
                    changes the outgoing wording, and the fallback is the
                    `?? reply` in routeBridgeChat, not a second speech engine. */}
                <div className="mono mt-0.5 text-meta text-[var(--text-muted)]">
                  A contact's voice note is answered with one. This rewrites the answer to sound spoken before it is synthesised; if the rewrite fails, the original wording is spoken instead.
                </div>
              </div>
              <span
                className="shrink-0 rounded-control px-2 py-1 text-meta font-semibold"
                style={{
                  color: conversationalVoiceReplies ? toneVar.green : toneVar.muted,
                  background: toneAlpha(conversationalVoiceReplies ? "green" : "muted", 0.12),
                  border: `1px solid ${toneAlpha(conversationalVoiceReplies ? "green" : "muted", 0.42)}`,
                }}
              >
                {conversationalVoiceReplies ? "On" : "Off"}
              </span>
            </button>
          </div>
          <div className="flex min-w-0 flex-col gap-3">
            <SectionLabel>Voice Engines · Speech to Text</SectionLabel>
            {providers.length === 0 ? (
              <div className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-4 text-body font-semibold text-[var(--text-secondary)]" data-tts-empty-state>
                {ttsLoading ? "Loading voice engines..." : "No voice engines available."}
              </div>
            ) : (
              sttProviders.map((provider) => (
                <TtsProviderCard
                  key={`${provider.group}:${provider.id}`}
                  provider={provider}
                  progress={installProgress[provider.id]}
                  attribution={depAttributions.find((entry) => entry.component === provider.id)}
                  onSelect={() => void selectEngine(provider.id, provider.group)}
                  onInstall={() => void installEngine(provider.id)}
                  onConnect={() => {
                    setVoiceKeyError(null);
                    setVoiceKeyModalOpen(true);
                  }}
                  onDisconnect={() => void disconnectCloud(provider.id)}
                />
              ))
            )}
          </div>
          <div className="flex min-w-0 flex-col gap-3">
            <SectionLabel>Voice Engines · Text to Speech</SectionLabel>
            {ttsProviders.map((provider) => (
              <TtsProviderCard
                key={`${provider.group}:${provider.id}`}
                provider={provider}
                progress={installProgress[provider.id]}
                attribution={depAttributions.find((entry) => entry.component === provider.id)}
                onSelect={() => void selectEngine(provider.id, provider.group)}
                onInstall={() => void installEngine(provider.id)}
                onConnect={() => {
                  setVoiceKeyError(null);
                  setVoiceKeyModalOpen(true);
                }}
                onDisconnect={() => void disconnectCloud(provider.id)}
              />
            ))}
          </div>
        </div>
        {/* No "Runtime" wrapper: these are not runtimes, they are the four
            things this tab has running, and the label boxed them under a name
            that fit none of them. */}
        <div className="flex min-w-0 flex-col gap-3 self-start">
          {/* Was "Node Bridge Sidecar — 127.0.0.1:54766 · Rust orchestrated ·
              online · spawns 1": four implementation facts and no statement of
              what the thing is or why you would look at it. The name is what it
              runs; the numbers stay because a climbing spawn count is how a
              respawn loop shows itself. */}
          <div className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3" data-messaging-runtime-card="true">
            <div className="flex items-center gap-2">
              <MessageCircle size={14} className="text-[var(--mode-accent)]" />
              <span className="text-body font-semibold text-[var(--text-primary)]">Bridge process</span>
              <span
                className="mono ml-auto shrink-0 text-meta font-semibold"
                style={{ color: messagingState?.sidecar.started ? "var(--status-green)" : "var(--text-muted)" }}
              >
                {messagingState?.sidecar.started ? "running" : "stopped"}
              </span>
            </div>
            <div className="mt-2 text-ui leading-5 text-[var(--text-secondary)]">
              Runs your WhatsApp, Telegram and Discord connections. Started and stopped with the app.
            </div>
            {/* The port is only a fact while it is listening; stopped, it read
                "127.0.0.1:0", which is a number that means nothing. */}
            <div className="mono mt-1.5 text-meta text-[var(--text-muted)]">
              {[
                messagingState?.sidecar.started ? messagingState.sidecar.localChannel : null,
                (messagingState?.sidecar.managedSpawnCount ?? 0) > 0
                  ? `started ${messagingState?.sidecar.managedSpawnCount === 1 ? "once" : `${messagingState?.sidecar.managedSpawnCount} times`}`
                  : "not started this session",
              ]
                .filter(Boolean)
                .join(" · ")}
            </div>
          </div>
          <div className="flex items-center gap-2 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3">
            <Volume2 size={14} className="text-[var(--mode-accent)]" />
            <div className="min-w-0">
              <div className="text-body font-semibold text-[var(--text-primary)]">
                STT {ttsState?.settings.selectedSttEngine ?? "parakeet"} · TTS {ttsState?.settings.selectedTtsEngine ?? "kokoro"}
              </div>
              <div className="mono mt-1 text-meta text-[var(--text-muted)]">
                voice {ttsState?.settings.selectedVoice ?? "kokoro-0"} · {ttsState?.settings.speed?.toFixed(2) ?? "1.00"}× speed
              </div>
            </div>
          </div>
          {/* Both moved off the header pill that sat above every MCC tab. The
              GPU build belongs beside the other things that are loaded, and
              ffmpeg belongs with the voice engines that need it. */}
          <RuntimeBuildCard />
          <FfmpegCard available={ttsState?.ffmpegAvailable ?? false} />
        </div>
      </div>
      {bridgeTokenModal && (
        <div
          className="absolute inset-0 z-20 flex items-center justify-center bg-[rgba(13,13,15,0.72)] px-4"
          onClick={() => {
            if (!bridgeBusy) {
              setBridgeTokenModal(null);
              setBridgeError(null);
            }
          }}
        >
          <div
            className="w-full max-w-[460px] rounded-overlay border border-[var(--glass-border)] bg-[rgba(17,17,20,0.98)] p-5 shadow-[0_20px_80px_rgba(0,0,0,0.45)]"
            onClick={(event) => event.stopPropagation()}
            data-messaging-token-modal={bridgeTokenModal}
          >
            <div className="flex items-start justify-between gap-3">
              <div>
                <div className="text-title font-semibold text-[var(--text-primary)]">
                  Connect {bridgeTokenModal === "telegram" ? "Telegram" : "Discord"} bot
                </div>
                <div className="mt-1 text-body leading-5 text-[var(--text-secondary)]">
                  {bridgeTokenModal === "telegram"
                    ? "Message @BotFather → /newbot → name it → copy the token (123456789:ABC…). The token is validated against Telegram before it is stored in the secure keyring."
                    : "Developer Portal → New Application → Bot → Reset Token (copy) → enable Message Content Intent → OAuth2 URL Generator (bot scope) → invite it or just DM the bot. The token is validated against Discord before it is stored in the secure keyring."}
                </div>
              </div>
              <button
                type="button"
                className="rounded-panel border border-[var(--border)] p-2 text-[var(--text-muted)]"
                onClick={() => {
                  if (!bridgeBusy) {
                    setBridgeTokenModal(null);
                    setBridgeError(null);
                  }
                }}
              >
                <X size={14} />
              </button>
            </div>
            <label className="mt-4 block">
              <div className="mb-2 text-ui font-semibold uppercase tracking-[0.14em] text-[var(--text-muted)]">Bot Token</div>
              <input
                type="password"
                value={bridgeToken}
                onChange={(event) => setBridgeToken(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter") void handleBridgeTokenConnect();
                }}
                placeholder={bridgeTokenModal === "telegram" ? "123456789:ABC…" : "MTA…"}
                className="w-full rounded-panel border border-[var(--border)] bg-[rgba(12,12,14,0.85)] px-3 py-2 text-body text-[var(--text-primary)] outline-none"
                autoFocus
              />
            </label>
            {bridgeError && <div className="mt-2 text-ui font-semibold text-[var(--status-amber)]">{bridgeError}</div>}
            <div className="mt-4 flex justify-end gap-2">
              <SmallButton tone="muted" onClick={() => { if (!bridgeBusy) { setBridgeTokenModal(null); setBridgeError(null); } }}>
                Cancel
              </SmallButton>
              <SmallButton tone="amber" onClick={() => void handleBridgeTokenConnect()}>
                {bridgeBusy ? "Validating..." : "Validate & Connect"}
              </SmallButton>
            </div>
          </div>
        </div>
      )}
      {tavilyModalOpen && (
        <div
          className="absolute inset-0 z-20 flex items-center justify-center bg-[rgba(13,13,15,0.72)] px-4"
          onClick={() => {
            if (!tavilyBusy) {
              setTavilyModalOpen(false);
              setTavilyError(null);
            }
          }}
        >
          <div
            className="w-full max-w-[460px] rounded-overlay border border-[var(--glass-border)] bg-[rgba(17,17,20,0.98)] p-5 shadow-[0_20px_80px_rgba(0,0,0,0.45)]"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="flex items-start justify-between gap-3">
              <div>
                <div className="text-title font-semibold text-[var(--text-primary)]">Connect Tavily</div>
                <div className="mt-1 text-body leading-5 text-[var(--text-secondary)]">
                  Enter your Tavily API key. We validate it first, then store it in the same secure keyring flow used for API-backed providers.
                </div>
              </div>
              <button
                type="button"
                className="rounded-panel border border-[var(--border)] p-2 text-[var(--text-muted)]"
                onClick={() => {
                  if (!tavilyBusy) {
                    setTavilyModalOpen(false);
                    setTavilyError(null);
                  }
                }}
              >
                <X size={14} />
              </button>
            </div>
            <label className="mt-4 block">
              <div className="mb-2 text-ui font-semibold uppercase tracking-[0.14em] text-[var(--text-muted)]">API Key</div>
              <input
                type="password"
                value={tavilyApiKey}
                onChange={(event) => {
                  setTavilyApiKey(event.target.value);
                  if (tavilyError) setTavilyError(null);
                }}
                placeholder="tvly-..."
                autoFocus
                className="w-full rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-3 py-2 text-subhead text-[var(--text-primary)] outline-none"
              />
            </label>
            {(tavilyError || tavilyState?.error) && (
              <div className="mt-3 text-ui font-semibold text-[var(--status-amber)]">
                {tavilyError || tavilyState?.error}
              </div>
            )}
            <div className="mt-4 flex justify-end gap-2">
              <SmallButton
                tone="muted"
                onClick={() => {
                  setTavilyModalOpen(false);
                  setTavilyError(null);
                }}
              >
                Cancel
              </SmallButton>
              <SmallButton tone="amber" onClick={() => void handleTavilyConnect()}>
                {tavilyBusy ? "Connecting..." : "Validate & Save"}
              </SmallButton>
            </div>
          </div>
        </div>
      )}
      {braveModalOpen && (
        <div
          className="absolute inset-0 z-20 flex items-center justify-center bg-[rgba(13,13,15,0.72)] px-4"
          onClick={() => {
            if (webSearchBusy !== "brave") {
              setBraveModalOpen(false);
              setWebSearchError(null);
            }
          }}
        >
          <div
            className="w-full max-w-[460px] rounded-overlay border border-[var(--glass-border)] bg-[rgba(17,17,20,0.98)] p-5 shadow-[0_20px_80px_rgba(0,0,0,0.45)]"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="flex items-start justify-between gap-3">
              <div>
                <div className="text-title font-semibold text-[var(--text-primary)]">Connect Brave Search API</div>
                <div className="mt-1 text-body leading-5 text-[var(--text-secondary)]">
                  Enter your Brave Search API key. We validate it first, then store it in secure keyring storage.
                </div>
              </div>
              <button
                type="button"
                className="rounded-panel border border-[var(--border)] p-2 text-[var(--text-muted)]"
                onClick={() => {
                  if (webSearchBusy !== "brave") {
                    setBraveModalOpen(false);
                    setWebSearchError(null);
                  }
                }}
              >
                <X size={14} />
              </button>
            </div>
            <label className="mt-4 block">
              <div className="mb-2 text-ui font-semibold uppercase tracking-[0.14em] text-[var(--text-muted)]">API Key</div>
              <input
                type="password"
                value={braveApiKey}
                onChange={(event) => {
                  setBraveApiKey(event.target.value);
                  if (webSearchError) setWebSearchError(null);
                }}
                placeholder="BSA..."
                autoFocus
                className="w-full rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-3 py-2 text-subhead text-[var(--text-primary)] outline-none"
              />
            </label>
            {(webSearchError || braveState?.error) && (
              <div className="mt-3 text-ui font-semibold text-[var(--status-amber)]">
                {webSearchError || braveState?.error}
              </div>
            )}
            <div className="mt-4 flex justify-end gap-2">
              <SmallButton
                tone="muted"
                onClick={() => {
                  setBraveModalOpen(false);
                  setWebSearchError(null);
                }}
              >
                Cancel
              </SmallButton>
              <SmallButton tone="amber" onClick={() => void handleBraveConnect()}>
                {webSearchBusy === "brave" ? "Connecting..." : "Validate & Save"}
              </SmallButton>
            </div>
          </div>
        </div>
      )}
      {voiceKeyModalOpen && (
        <div
          className="absolute inset-0 z-20 flex items-center justify-center bg-[rgba(13,13,15,0.72)] px-4"
          onClick={() => {
            if (!voiceKeyBusy) {
              setVoiceKeyModalOpen(false);
              setVoiceKeyError(null);
            }
          }}
        >
          <div
            className="w-full max-w-[460px] rounded-overlay border border-[var(--glass-border)] bg-[rgba(17,17,20,0.98)] p-5 shadow-[0_20px_80px_rgba(0,0,0,0.45)]"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="flex items-start justify-between gap-3">
              <div>
                <div className="text-title font-semibold text-[var(--text-primary)]">Connect OpenAI gpt-realtime-2</div>
                <div className="mt-1 text-body leading-5 text-[var(--text-secondary)]">
                  One OpenAI API key powers both the cloud STT and TTS lanes. We validate access to the realtime model first, then store the key in secure keyring storage.
                </div>
              </div>
              <button
                type="button"
                className="rounded-panel border border-[var(--border)] p-2 text-[var(--text-muted)]"
                onClick={() => {
                  if (!voiceKeyBusy) {
                    setVoiceKeyModalOpen(false);
                    setVoiceKeyError(null);
                  }
                }}
              >
                <X size={14} />
              </button>
            </div>
            <label className="mt-4 block">
              <div className="mb-2 text-ui font-semibold uppercase tracking-[0.14em] text-[var(--text-muted)]">API Key</div>
              <input
                type="password"
                value={voiceApiKey}
                onChange={(event) => {
                  setVoiceApiKey(event.target.value);
                  if (voiceKeyError) setVoiceKeyError(null);
                }}
                placeholder="sk-..."
                autoFocus
                className="w-full rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-3 py-2 text-subhead text-[var(--text-primary)] outline-none"
              />
            </label>
            {voiceKeyError && (
              <div className="mt-3 text-ui font-semibold text-[var(--status-amber)]">{voiceKeyError}</div>
            )}
            <div className="mt-4 flex justify-end gap-2">
              <SmallButton
                tone="muted"
                onClick={() => {
                  setVoiceKeyModalOpen(false);
                  setVoiceKeyError(null);
                }}
              >
                Cancel
              </SmallButton>
              <SmallButton tone="amber" onClick={() => void handleVoiceKeyConnect()}>
                {voiceKeyBusy ? "Connecting..." : "Validate & Save"}
              </SmallButton>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}

// Which upstream library powers each bridge — for the per-card credit line.
const BRIDGE_LIBRARY: Record<string, string> = {
  whatsapp: "Baileys",
  telegram: "grammY",
  discord: "discord.js",
};

/** Curated, visible credit for an opt-in dependency. Links back to the maker
 * (and their sponsor page if any) so installs route traffic to the author. */
function AttributionLine({ attribution }: { attribution: DepAttribution }) {
  return (
    <div
      className="mt-2 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-meta text-[var(--text-muted)]"
      data-attribution={attribution.component}
    >
      <span>Powered by</span>
      <button
        type="button"
        className="text-[var(--mode-accent)] underline-offset-2 hover:underline"
        onClick={() => void openUrl(attribution.repoUrl).catch(() => undefined)}
        title={attribution.repoUrl}
      >
        {attribution.name}
      </button>
      <span>by {attribution.author}</span>
      <span className="opacity-70">· {attribution.license}</span>
      {attribution.sourceKind === "registry" && <span className="opacity-70">· pulled from source</span>}
      {attribution.sponsorUrl && (
        <button
          type="button"
          className="text-[var(--accent-gold)] hover:underline"
          onClick={() => void openUrl(attribution.sponsorUrl as string).catch(() => undefined)}
        >
          ♥ sponsor
        </button>
      )}
    </div>
  );
}

/** Opt-in install card for a self-hosted manifest dependency (llama-runtime).
 * Downloads from the pinned R2 manifest via the shared install manager;
 * mirrors the OmniVoice card's install→progress→installed flow. */
function DependencyInstallCard({
  componentId,
  title,
  description,
  downloadLabel,
  icon,
  attribution,
}: {
  componentId: string;
  title: string;
  description: string;
  downloadLabel: string;
  icon: ReactNode;
  attribution?: DepAttribution;
}) {
  const dep = useDependencyInstall(componentId);
  const tone: Tone = dep.installed ? "green" : "muted";
  // Ask whether a newer build is published once the card is actually on screen.
  // Not in the hook's own mount effect: that would fire a network round trip per
  // component wherever the hook is used, including places with no card to show
  // the answer on.
  const { installed: depInstalled, checkUpdate } = dep;
  useEffect(() => {
    if (depInstalled) void checkUpdate();
  }, [depInstalled, checkUpdate]);
  const handleInstall = () => {
    dep.beginInstall();
    void installDependency(componentId).catch(() => undefined);
  };
  const handleRemove = () => {
    void uninstallDependency(componentId)
      .then(() => dep.refresh())
      .catch(() => undefined);
  };
  return (
    <article
      data-dependency-card={componentId}
      data-dependency-installed={dep.installed}
      data-dependency-installing={dep.installing}
      className="border-b border-[rgba(255,255,255,0.05)] px-1 py-4 last:border-b-0"
    >
      <div className="flex items-start gap-3">
        <IntegrationIcon>{icon}</IntegrationIcon>
        <div className="min-w-0 flex-1">
          <h3 className="m-0 truncate text-subhead font-semibold text-[var(--text-primary)]">{title}</h3>
          <div className="mono mt-1 text-meta" style={{ color: toneVar[tone] }}>
            {dep.installed ? `installed${dep.state?.version ? ` · ${dep.state.version}` : ""}` : "not installed"}
            {!dep.installed && downloadLabel ? ` · ${downloadLabel}` : ""}
          </div>
          {/* Only ever shown when we positively know a different build is
            * published. A failed check stays silent rather than claiming either
            * "up to date" or "update available" -- see DependencyUpdateStatus. */}
          {dep.updateAvailable && (
            <div
              className="mono mt-1 text-meta text-[var(--status-amber)]"
              data-dependency-update={componentId}
            >
              {dep.update?.status === "lane-changed"
                ? `this machine now uses the ${dep.update.resolvedLane ?? "current"} backend · reinstall to switch`
                : `update available${dep.update?.availableVersion ? ` · ${dep.update.availableVersion}` : ""}`}
            </div>
          )}
          <p className="m-0 mt-2 text-body leading-5 text-[var(--text-secondary)]">{description}</p>
          {dep.installing && dep.progress && (
            <div className="mono mt-2 truncate text-meta text-[var(--mode-accent)]" data-dependency-progress={componentId}>
              {formatDepProgress(dep.progress)}
            </div>
          )}
          {dep.progress?.phase === "failed" && (
            <div className="mono mt-2 truncate text-meta text-[var(--status-red)]">
              {dep.progress.message ?? "Install failed."}
            </div>
          )}
          {attribution && <AttributionLine attribution={attribution} />}
        </div>
        <div className="flex shrink-0 gap-1">
          {dep.installed ? (
            <>
              {dep.updateAvailable && (
                <SmallButton tone="gold" onClick={dep.installing ? () => undefined : handleInstall}>
                  {dep.installing ? "Updating…" : "Update"}
                </SmallButton>
              )}
              <SmallButton tone="red" onClick={handleRemove}>
                Remove
              </SmallButton>
            </>
          ) : (
            <SmallButton tone="gold" onClick={dep.installing ? () => undefined : handleInstall}>
              {dep.installing ? "Installing…" : "Install"}
            </SmallButton>
          )}
        </div>
      </div>
    </article>
  );
}

function MessagingBridgeCard({
  bridge,
  busy,
  installed,
  installing,
  installProgress,
  attribution,
  onInstall,
  onAction,
  onSetPolicy,
  onRespondPairing,
}: {
  bridge: MessagingBridge;
  busy: boolean;
  installed: boolean;
  installing: boolean;
  installProgress: DepInstallProgress | null;
  attribution?: DepAttribution;
  onInstall: () => void;
  onAction: () => void;
  onSetPolicy: (policy: "allowlist" | "pairing") => void;
  onRespondPairing: (code: string, approve: boolean) => void;
}) {
  const pairing = bridge.status === "pairing";
  const loggedOut = bridge.status === "logged_out";
  const tone: Tone = bridge.connected ? "green" : pairing ? "accent" : bridge.requiresToken ? "amber" : "accent";
  const actionLabel = busy
    ? "Working..."
    : bridge.connected
      ? "Disconnect"
      : bridge.id === "whatsapp"
        ? loggedOut
          ? "Re-pair"
          : pairing
            ? "Pairing…"
            : "Pair"
        : "Connect";
  return (
    <article
      data-messaging-bridge-card={bridge.id}
      data-messaging-connected={bridge.connected}
      data-messaging-status={bridge.status}
      data-messaging-allowlist-default={bridge.allowlistDefaultOnly}
      data-messaging-warning={bridge.allowlistExpansionWarning}
      data-messaging-keyring-target={bridge.tokenKeyringTarget ?? ""}
      data-messaging-secret-returned={bridge.tokenReturnedToRenderer}
      data-messaging-whatsapp-qr={bridge.whatsappQr ?? ""}
      data-messaging-managed-sidecar={bridge.managedSidecar}
      data-messaging-sidecar-localhost={bridge.sidecarBoundToLocalhost}
      data-messaging-secondary-state={bridge.secondaryStateSignal}
      data-messaging-dm-policy={bridge.dmPolicy}
      data-messaging-pending-pairings={bridge.pendingPairings.length}
      className="border-b border-[rgba(255,255,255,0.05)] px-1 py-4 last:border-b-0"
    >
      <div className="flex items-start gap-3">
        <IntegrationIcon brand={BRIDGE_BRANDS[bridge.id]}>
          <MessageCircle size={15} />
        </IntegrationIcon>
        <div className="min-w-0 flex-1">
          <h3 className="m-0 truncate text-subhead font-semibold text-[var(--text-primary)]">{bridge.label}</h3>
          <div className="mono mt-1 text-meta" style={{ color: toneVar[tone] }}>
            {installed ? bridge.secondaryStateSignal : "not installed"}
            {bridge.connected ? ` · ${bridge.account}` : ""}
          </div>
          {!installed && (
            <p className="m-0 mt-2 text-ui leading-4 text-[var(--text-muted)]" data-bridge-install-note={bridge.id}>
              Opt-in: installs the bridge sidecar dependencies (npm) into app data. Connect unlocks once installed.
            </p>
          )}
          {!installed && installing && installProgress && (
            <div className="mono mt-2 truncate text-meta text-[var(--mode-accent)]" data-bridge-install-progress={bridge.id}>
              {formatDepProgress(installProgress)}
            </div>
          )}
          {!installed && installProgress?.phase === "failed" && (
            <div className="mono mt-2 truncate text-meta text-[var(--status-red)]">
              {installProgress.message ?? "Install failed."}
            </div>
          )}
          {pairing && bridge.id === "whatsapp" && bridge.whatsappQr && (
            <div className="mt-3 flex items-start gap-3" data-messaging-qr-visible="true">
              <WhatsappQrCanvas payload={bridge.whatsappQr} />
              <p className="m-0 max-w-[260px] text-ui leading-5 text-[var(--text-secondary)]">
                On your phone: WhatsApp → Settings → Linked Devices → Link a Device → scan this code. It rotates every ~20 seconds.
              </p>
            </div>
          )}
          {loggedOut && bridge.id === "whatsapp" && (
            <p className="m-0 mt-2 text-ui leading-5 text-[var(--status-amber)]">
              WhatsApp invalidated this session. Re-pair to link again.
            </p>
          )}
          {bridge.id === "whatsapp" && bridge.dedicatedNumberRecommended && !bridge.connected && (
            <p className="m-0 mt-2 text-ui leading-4 text-[var(--text-muted)]">
              Unofficial bridge — small ban risk. A dedicated number is recommended; never use it for bulk or outbound-first messaging.
            </p>
          )}
          {bridge.id === "telegram" && (
            <p className="m-0 mt-2 text-ui leading-4 text-[var(--text-muted)]">
              Allowlist entries are numeric Telegram user IDs (ask @userinfobot for yours).
            </p>
          )}
          <div className="mt-2 flex flex-wrap items-center gap-1">
            {bridge.allowlist.map((account) => (
              <span key={account} className="rounded-control border border-[var(--border)] px-2 py-1 text-meta text-[var(--text-secondary)]">
                {account}
              </span>
            ))}
            <button
              type="button"
              data-messaging-policy-toggle={bridge.id}
              className="rounded-control border border-[var(--border)] px-2 py-1 text-meta text-[var(--mode-accent)]"
              onClick={() => onSetPolicy(bridge.dmPolicy === "pairing" ? "allowlist" : "pairing")}
              title="allowlist: only listed senders are processed. pairing: unknown senders receive a code you can approve here."
            >
              policy: {bridge.dmPolicy}
            </button>
          </div>
          {bridge.pendingPairings.length > 0 && (
            <div className="mt-2 flex flex-col gap-1" data-messaging-pending-list={bridge.id}>
              {bridge.pendingPairings.map((pending) => (
                <div key={pending.code} className="flex items-center gap-2 rounded-control border border-[rgba(201,168,76,0.3)] bg-[rgba(201,168,76,0.08)] px-2 py-1">
                  <span className="mono text-meta text-[var(--accent-gold)]">{pending.code}</span>
                  <span className="min-w-0 flex-1 truncate text-meta text-[var(--text-secondary)]">
                    {pending.senderDisplay} ({pending.senderId})
                  </span>
                  <SmallButton tone="green" onClick={() => onRespondPairing(pending.code, true)}>
                    Approve
                  </SmallButton>
                  <SmallButton tone="red" onClick={() => onRespondPairing(pending.code, false)}>
                    Deny
                  </SmallButton>
                </div>
              ))}
            </div>
          )}
          {(bridge.lastInboundMessage || bridge.lastOutboundMessage) && (
            <div className="mono mt-2 truncate text-meta text-[var(--text-muted)]">
              {bridge.lastInboundMessage ? `in: ${bridge.lastInboundMessage}` : ""}
              {bridge.lastInboundMessage && bridge.lastOutboundMessage ? " · " : ""}
              {bridge.lastOutboundMessage ? `out: ${bridge.lastOutboundMessage}` : ""}
            </div>
          )}
          {attribution && <AttributionLine attribution={attribution} />}
        </div>
        {installed ? (
          <SmallButton tone={bridge.connected ? "red" : tone} onClick={onAction}>
            {actionLabel}
          </SmallButton>
        ) : (
          <SmallButton tone="gold" onClick={installing ? () => undefined : onInstall}>
            {installing ? "Installing…" : "Install"}
          </SmallButton>
        )}
      </div>
    </article>
  );
}

function formatInstallProgress(progress: VoiceInstallProgress): string {
  if (progress.phase === "downloading") {
    const downloaded = (progress.downloadedBytes / (1024 * 1024)).toFixed(0);
    const total = progress.totalBytes ? ` / ${(progress.totalBytes / (1024 * 1024)).toFixed(0)} MB` : " MB";
    return `Downloading ${downloaded}${progress.totalBytes ? total : total}`;
  }
  if (progress.message) return progress.message;
  return progress.phase;
}

function TtsProviderCard({
  provider,
  progress,
  attribution,
  onSelect,
  onInstall,
  onConnect,
  onDisconnect,
}: {
  provider: TtsProvider;
  progress?: VoiceInstallProgress;
  attribution?: DepAttribution;
  onSelect: () => void;
  onInstall: () => void;
  onConnect: () => void;
  onDisconnect: () => void;
}) {
  const tone: Tone = provider.selected ? "accent" : provider.connected ? "green" : provider.requiresApiKey ? "amber" : "muted";
  const installing = Boolean(progress && progress.phase !== "ready" && progress.phase !== "failed");
  const installable = provider.kind === "local" && !provider.connected;
  const installPct =
    progress?.phase === "downloading" && progress.totalBytes
      ? Math.min(100, Math.round((progress.downloadedBytes / progress.totalBytes) * 100))
      : null;
  return (
    <article
      data-tts-provider-card={provider.id}
      data-tts-provider-group={provider.group}
      data-tts-provider-kind={provider.kind}
      data-tts-connected={provider.connected}
      data-tts-selected={provider.selected}
      data-tts-installing={installing}
      data-tts-allows-clone={provider.allowsClone}
      className="border-b border-[rgba(255,255,255,0.05)] px-1 py-4 last:border-b-0"
    >
      <div className="flex items-start gap-3">
        <IntegrationIcon brand={VOICE_BRANDS[provider.id]}>
          {provider.group === "stt" ? <Mic size={15} /> : <Volume2 size={15} />}
        </IntegrationIcon>
        <div className="min-w-0 flex-1">
          <h3 className="m-0 truncate text-subhead font-semibold text-[var(--text-primary)]">{provider.label}</h3>
          <div className="mono mt-1 text-meta" style={{ color: toneVar[tone] }}>
            {provider.status}
            {provider.downloadLabel ? ` · ${provider.downloadLabel}` : ""}
          </div>
          <p className="m-0 mt-2 text-body leading-5 text-[var(--text-secondary)]">{provider.recommendation}</p>
          {installing && progress && (
            <div className="mono mt-2 truncate text-meta text-[var(--mode-accent)]" data-tts-install-progress={provider.id}>
              {formatInstallProgress(progress)}
              {installPct !== null ? ` · ${installPct}%` : ""}
            </div>
          )}
          {progress?.phase === "failed" && (
            <div className="mono mt-2 truncate text-meta text-[var(--status-red)]">{progress.message ?? "Install failed."}</div>
          )}
          {provider.voices.length > 1 && (
            <div className="mono mt-2 text-meta text-[var(--text-muted)]">
              {provider.voices.length} voices — pick one under Settings → Voice.
            </div>
          )}
          {attribution && <AttributionLine attribution={attribution} />}
        </div>
        <div className="flex shrink-0 gap-1">
          {/* Selected is a state, not an action. It used to be the same button
              as "Use", wired to the same `onSelect` — so the engine already in
              use offered a click that re-selected it and changed nothing. A
              badge cannot be clicked and cannot disappoint. */}
          {provider.connected &&
            (provider.selected ? (
              <Badge tone="green">Active</Badge>
            ) : (
              <SmallButton tone="accent" onClick={onSelect}>
                Use
              </SmallButton>
            ))}
          {installable && (
            <SmallButton tone="gold" onClick={installing ? () => undefined : onInstall}>
              {installing ? "Installing…" : "Install"}
            </SmallButton>
          )}
          {provider.requiresApiKey && (
            <SmallButton tone={provider.connected ? "red" : "gold"} onClick={provider.connected ? onDisconnect : onConnect}>
              {provider.connected ? "Disconnect" : "Connect"}
            </SmallButton>
          )}
        </div>
      </div>
    </article>
  );
}

const frontierTone: Record<FrontierProviderId, Tone> = {
  openai: "green",
  chatgpt: "accent",
  xai: "gold",
  "claude-subscription": "amber",
  anthropic: "amber",
  google: "blue",
  openrouter: "gold",
};

const frontierLetter: Record<FrontierProviderId, string> = {
  openai: "O",
  chatgpt: "C",
  xai: "X",
  "claude-subscription": "C",
  anthropic: "A",
  google: "G",
  openrouter: "R",
};

// Brand-logo lookup key per frontier provider. The ChatGPT Subscription card
// reuses the OpenAI logo; Google uses the Google AI (Gemini) mark.
const frontierLogoOrg: Record<FrontierProviderId, string> = {
  openai: "openai",
  chatgpt: "openai",
  xai: "xai",
  "claude-subscription": "anthropic",
  anthropic: "anthropic",
  google: "googleai",
  openrouter: "openrouter",
};

function ProviderCard({ provider }: { provider: FrontierProviderCard }) {
  const [apiKey, setApiKey] = useState("");
  const [manualCode, setManualCode] = useState("");
  const [busy, setBusy] = useState(false);
  const logos = useModelControlStore((state) => state.logos);
  const loadLogo = useModelControlStore((state) => state.loadLogo);
  const logoOrg = frontierLogoOrg[provider.id];
  const logoKey = `frontier:${logoOrg}`;
  const logo = logos[logoKey];
  const [logoFailed, setLogoFailed] = useState(false);
  useEffect(() => {
    void loadLogo(logoKey, logoOrg, logoOrg, "provider");
  }, [loadLogo, logoKey, logoOrg]);
  const connect = useFrontierStore((state) => state.connect);
  const disconnect = useFrontierStore((state) => state.disconnect);
  const refreshProviderModels = useFrontierStore((state) => state.refreshModels);
  const [refreshingModels, setRefreshingModels] = useState(false);
  const isSubscription = provider.kind === "subscription";
  const { status: subscriptionStatus, startDeviceFlow: startSubscriptionDeviceFlow, cancelDeviceFlow: cancelSubscriptionDeviceFlow, completeManualCode: completeSubscriptionManualCode, disconnect: disconnectSubscription } = useSubscription(isSubscription ? provider.id : "chatgpt");
  const tone = frontierTone[provider.id];
  const subscriptionPending = Boolean(isSubscription && subscriptionStatus?.pendingAuth);
  const subscriptionConnected = Boolean(isSubscription && subscriptionStatus?.connected);
  const subscriptionNeedsReauth = Boolean(isSubscription && subscriptionStatus?.needsReauth);
  const subscriptionModelCount = isSubscription ? subscriptionStatus?.modelCount ?? provider.modelCount : provider.modelCount;
  const subscriptionEndpoint = isSubscription ? subscriptionStatus?.responsesEndpoint ?? "" : "";
  const connected = isSubscription ? subscriptionConnected : provider.connected;
  const statusTone: Tone = connected ? tone : subscriptionPending ? "amber" : subscriptionNeedsReauth ? "red" : "muted";
  const statusText = isSubscription
    ? subscriptionPending
      ? "Device flow pending"
      : connected
        ? "Connected"
        : subscriptionNeedsReauth
          ? "Re-auth needed"
          : "Not connected"
    : connected
      ? "Connected"
      : "Not connected";

  const handleConnect = async () => {
    setBusy(true);
    try {
      if (isSubscription) {
        const status = await startSubscriptionDeviceFlow();
        if (status.pending?.verificationUriComplete) {
          void openUrl(status.pending.verificationUriComplete).catch(() => undefined);
        }
      } else {
        await connect(provider.id, apiKey);
        setApiKey("");
      }
    } finally {
      setBusy(false);
    }
  };

  const handleDisconnect = async () => {
    setBusy(true);
    try {
      if (isSubscription) {
        if (subscriptionPending) {
          await cancelSubscriptionDeviceFlow();
        } else {
          await disconnectSubscription();
        }
      } else {
        await disconnect(provider.id);
      }
    } finally {
      setBusy(false);
    }
  };

  const handleRefreshModels = async () => {
    setRefreshingModels(true);
    try {
      await refreshProviderModels(provider.id);
    } catch {
      // Store surfaces the error banner.
    } finally {
      setRefreshingModels(false);
    }
  };

  const handleManualCodeSubmit = async () => {
    const code = manualCode.trim();
    if (!code) return;
    setBusy(true);
    try {
      await completeSubscriptionManualCode(code, subscriptionStatus?.pending?.manualExchange);
      setManualCode("");
    } finally {
      setBusy(false);
    }
  };

  // No box and no tint. The border and fill were painted in the provider's own
  // brand colour whenever it was connected, which made a row look graded when
  // the only thing the colour ever meant was connected-or-not — and the card
  // already says which in words. A hairline between rows does the separating
  // the box was there for.
  return (
    <article
      data-frontier-card={provider.id}
      data-provider-kind={provider.kind}
      data-provider-connected={connected}
      data-model-count={subscriptionModelCount}
      data-subscription-oauth-card={isSubscription ? provider.id : undefined}
      data-subscription-connected={isSubscription ? connected : undefined}
      data-subscription-pending={isSubscription ? subscriptionPending : undefined}
      data-subscription-reauth={isSubscription ? subscriptionNeedsReauth : undefined}
      data-subscription-model-count={isSubscription ? subscriptionModelCount : undefined}
      data-subscription-responses-endpoint={isSubscription ? subscriptionEndpoint : undefined}
      className="border-b border-[rgba(255,255,255,0.05)] px-1 py-4 last:border-b-0"
    >
      <div className="flex items-start gap-3">
        {logo && !logoFailed ? (
          <img
            src={logo}
            alt=""
            onError={() => setLogoFailed(true)}
            className="h-9 w-9 shrink-0 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.4)] object-contain p-1"
          />
        ) : (
          <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-panel border text-title font-bold" style={{ borderColor: toneAlpha(tone, 0.45), background: toneAlpha(tone, 0.14), color: toneVar[tone] }}>
            {frontierLetter[provider.id]}
          </div>
        )}
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="m-0 text-subhead font-semibold text-[var(--text-primary)]">{provider.label}</h2>
            <Badge tone={provider.kind === "subscription" ? "accent" : tone}>{provider.kind === "subscription" ? "subscription" : "api key"}</Badge>
            {isSubscription && <Badge tone="muted">Expert Setup</Badge>}
          </div>
          <p className="m-0 mt-1 text-ui leading-5 text-[var(--text-muted)]">{provider.description}</p>
          <div className="mt-2 flex flex-wrap items-center gap-2">
            <StatusDot tone={statusTone} pulse={connected || subscriptionPending} />
            <span data-subscription-status={isSubscription ? statusText : undefined} className="mono text-meta" style={{ color: toneVar[statusTone] }}>{statusText}</span>
            {provider.account && <span className="mono text-meta text-[var(--text-secondary)]">{provider.account}</span>}
            <span className="mono text-meta text-[var(--text-secondary)]">{subscriptionModelCount} models</span>
          </div>
          {isSubscription && subscriptionStatus?.pending && (
            <div className="mt-3 flex max-w-[720px] flex-col gap-2 rounded-panel border border-[rgba(217,144,58,0.22)] bg-[rgba(217,144,58,0.07)] px-3 py-2">
              <div
                className="flex flex-wrap items-center gap-2"
                data-subscription-pending-code={subscriptionStatus.pending.userCode}
              >
                <span className="mono text-ui font-semibold text-[var(--status-amber)]">{subscriptionStatus.pending.userCode}</span>
                <button
                  type="button"
                  onClick={() => void openUrl(subscriptionStatus.pending!.verificationUriComplete).catch(() => undefined)}
                  className="inline-flex items-center gap-1.5 border-0 bg-transparent p-0 text-ui font-semibold text-[var(--mode-accent)] hover:underline"
                >
                  <ExternalLink size={10} /> Open
                </button>
              </div>
              {(provider.id === "xai" || provider.id === "claude-subscription") && (
                <div className="flex flex-wrap items-center gap-2" data-subscription-manual-code>
                  <div className="relative min-w-[260px] flex-1">
                    <KeyRound size={12} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--text-muted)]" />
                    <input
                      value={manualCode}
                      spellCheck={false}
                      placeholder={provider.id === "claude-subscription" ? "Paste Claude authorization code" : "Paste Grok Build code"}
                      onChange={(event) => setManualCode(event.currentTarget.value)}
                      onKeyDown={(event) => {
                        if (event.key === "Enter") void handleManualCodeSubmit();
                      }}
                      className="h-9 w-full rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.72)] pl-8 pr-3 text-body font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
                    />
                  </div>
                  <SmallButton tone="accent" filled disabled={busy || manualCode.trim().length === 0} onClick={handleManualCodeSubmit}>
                    Submit code
                  </SmallButton>
                </div>
              )}
            </div>
          )}
          {provider.error && <div className="mt-2 text-ui font-semibold text-[var(--status-red)]">{provider.error}</div>}
          {isSubscription && subscriptionStatus?.lastError && <div className="mt-2 text-ui font-semibold text-[var(--status-red)]">{subscriptionStatus.lastError}</div>}
          {provider.kind === "api-key" && !connected && (
            <div className="mt-3 flex max-w-[560px] flex-wrap items-center gap-2">
              <div className="relative min-w-[220px] flex-1">
                <KeyRound size={12} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--text-muted)]" />
                <input
                  data-frontier-key-input={provider.id}
                  value={apiKey}
                  type="password"
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={`${provider.label} key`}
                  onChange={(event) => setApiKey(event.currentTarget.value)}
                  className="h-9 w-full rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.72)] pl-8 pr-3 text-body font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
                />
              </div>
              <SmallButton tone={tone} filled disabled={busy || apiKey.trim().length === 0} onClick={handleConnect}>
                <span className="inline-flex items-center gap-1.5"><KeyRound size={11} /> Connect</span>
              </SmallButton>
            </div>
          )}
        </div>
        {provider.kind === "api-key" ? (
          connected ? (
            <span className="flex shrink-0 items-center gap-2">
              {provider.modelsFetchedAt && (
                <span className="mono text-label text-[var(--text-muted)]" title={formatDate(provider.modelsFetchedAt)}>
                  Updated {formatRelativeAge(provider.modelsFetchedAt) ?? formatDate(provider.modelsFetchedAt)}
                </span>
              )}
              <SmallButton tone="accent" disabled={busy || refreshingModels} onClick={handleRefreshModels} data-frontier-refresh-models={provider.id}>
                <span className="inline-flex items-center gap-1.5"><RefreshCw size={11} className={refreshingModels ? "animate-spin" : undefined} /> {refreshingModels ? "Refreshing…" : "Refresh models"}</span>
              </SmallButton>
              <SmallButton tone="red" disabled={busy} onClick={handleDisconnect}>
                <span className="inline-flex items-center gap-1.5"><Power size={11} /> Disconnect</span>
              </SmallButton>
            </span>
          ) : null
        ) : (
          <SmallButton
            tone={subscriptionPending ? "amber" : connected ? "red" : "accent"}
            filled={!subscriptionPending && !connected}
            disabled={busy}
            onClick={subscriptionPending || connected ? handleDisconnect : handleConnect}
            data-subscription-connect={!subscriptionPending && !connected ? "true" : undefined}
            data-subscription-cancel={subscriptionPending ? "true" : undefined}
            data-subscription-disconnect={connected ? "true" : undefined}
          >
            <span className="inline-flex items-center gap-1.5">
              {subscriptionPending || connected ? <Power size={11} /> : <LogIn size={11} />}
              {subscriptionPending ? "Cancel" : connected ? "Disconnect" : subscriptionNeedsReauth ? "Re-authorize" : "Connect"}
            </span>
          </SmallButton>
        )}
      </div>
    </article>
  );
}

function PanelCard({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.58)] p-4">
      <div className="mono mb-4 text-meta font-semibold uppercase tracking-[1.5px] text-[var(--text-muted)]">{title}</div>
      <div className="flex flex-col gap-3">{children}</div>
    </section>
  );
}

function ContextWindowControl({ value, max, onChange, withheld }: { value: number; max: number; onChange: (value: number) => void; withheld?: boolean }) {
  const step = 512;
  const clampedMax = Math.max(step, Math.floor(max / step) * step);
  const clampedValue = Math.min(clampedMax, Math.max(step, Math.floor(value / step) * step));
  const [draft, setDraft] = useState(String(clampedValue));

  useEffect(() => {
    setDraft(String(clampedValue));
  }, [clampedValue]);

  const commitDraft = () => {
    const parsed = Number.parseInt(draft.replace(/,/g, ""), 10);
    if (!Number.isFinite(parsed)) {
      setDraft(String(clampedValue));
      return;
    }
    const next = Math.min(clampedMax, Math.max(step, Math.round(parsed / step) * step));
    onChange(next);
    setDraft(String(next));
  };

  return (
    <div data-context-window-control>
      <div className="mb-2 flex items-center justify-between gap-3">
        <span data-context-window-tokens className="mono text-meta text-[var(--text-secondary)]">
          {clampedValue.toLocaleString()} tokens
        </span>
        <input
          data-context-window-input
          aria-label="Context window tokens"
          inputMode="numeric"
          value={draft}
          onChange={(event) => setDraft(event.currentTarget.value.replace(/[^\d,]/g, ""))}
          onBlur={commitDraft}
          onKeyDown={(event) => {
            if (event.key === "Enter") {
              event.currentTarget.blur();
            } else if (event.key === "Escape") {
              setDraft(String(clampedValue));
              event.currentTarget.blur();
            }
          }}
          className="h-8 w-[110px] rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-body font-semibold text-[var(--text-primary)] outline-none"
        />
      </div>
      <input
        data-context-window-slider
        aria-label="Context window slider"
        type="range"
        min={step}
        max={clampedMax}
        step={step}
        value={clampedValue}
        onChange={(event) => {
          const next = Number(event.currentTarget.value);
          onChange(next);
          setDraft(String(next));
        }}
        className="w-full accent-[var(--mode-accent)]"
      />
      <p className="mono m-0 pt-1 text-meta text-[var(--text-muted)]">
        {withheld ? "Fit verdict withheld · " : ""}model context up to {clampedMax.toLocaleString()} tokens
      </p>
      <p className="mono m-0 text-meta text-[var(--text-muted)]">
        Shared across all active agents. Each agent can use up to the full pool when others are idle.
      </p>
    </div>
  );
}

function MaxTokensControl({
  maxTokens,
  ctxSize,
  onMaxTokensChange,
}: {
  maxTokens: number;
  ctxSize: number;
  onMaxTokensChange: (value: number) => void;
}) {
  const isAuto = !maxTokens || maxTokens <= 0;
  const displayValue = isAuto ? ctxSize : maxTokens;
  return (
    <div data-max-tokens-control data-max-tokens-auto={isAuto}>
      <label className="grid grid-cols-[1fr_110px] items-center gap-3">
        <span className="text-body font-semibold text-[var(--text-primary)]">Max Tokens</span>
        <input
          aria-label="Max Tokens"
          data-help="Maximum number of tokens the model generates per response. 0 follows the context window."
          value={Number.isFinite(displayValue) ? displayValue : 0}
          min={0}
          max={ctxSize}
          step={1}
          type="number"
          onChange={(event) => {
            const v = Math.max(0, Math.floor(Number(event.currentTarget.value) || 0));
            onMaxTokensChange(v);
          }}
          className="h-8 rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-body font-semibold text-[var(--text-primary)] outline-none"
        />
      </label>
      <div className="mt-1 flex items-center justify-between">
        <span className="mono text-meta text-[var(--text-muted)]">
          {isAuto
            ? `Auto · matches the context window (${ctxSize.toLocaleString()} tokens)`
            : `User-set · context window is ${ctxSize.toLocaleString()} tokens`}
        </span>
        {!isAuto && (
          <button
            type="button"
            onClick={() => onMaxTokensChange(0)}
            className="mono text-meta text-[var(--mode-accent)] hover:underline"
          >
            Reset to auto
          </button>
        )}
      </div>
    </div>
  );
}

const REASONING_BUDGET_PRESETS = [1024, 2048, 4096, 8192, 16384, 32768] as const;

function ReasoningBudgetControl({
  value,
  onChange,
}: {
  value: number | null;
  onChange: (value: number | null) => void;
}) {
  const isCustom = value !== null && value !== -1 && !(REASONING_BUDGET_PRESETS as readonly number[]).includes(value);
  const selectValue = value === null ? "auto" : value === -1 ? "unlimited" : isCustom ? "custom" : String(value);
  return (
    <div data-reasoning-budget-control data-reasoning-budget-auto={value === null}>
      <label className="grid grid-cols-[1fr_110px] items-center gap-3">
        <span className="text-body font-semibold text-[var(--text-primary)]">Reasoning Budget</span>
        <select
          aria-label="Reasoning Budget"
          data-help="Maximum thinking tokens per local request. Auto omits the per-request budget so llama.cpp's default applies; Unlimited lets reasoning run as long as it needs. Reasoning on/off lives in the composer control beside the model."
          value={selectValue}
          onChange={(event) => {
            const next = event.currentTarget.value;
            if (next === "auto") onChange(null);
            else if (next === "unlimited") onChange(-1);
            else if (next === "custom") onChange(4096);
            else onChange(Number(next));
          }}
          className="h-8 rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-body font-semibold text-[var(--text-primary)] outline-none"
        >
          <option value="auto">Auto</option>
          {REASONING_BUDGET_PRESETS.map((preset) => (
            <option key={preset} value={String(preset)}>{preset.toLocaleString()}</option>
          ))}
          <option value="unlimited">Unlimited</option>
          <option value="custom">Custom…</option>
        </select>
      </label>
      {isCustom && (
        <div className="mt-1 flex items-center justify-between gap-3">
          <span className="mono text-meta text-[var(--text-muted)]">Custom budget · tokens</span>
          <input
            aria-label="Custom Reasoning Budget tokens"
            data-generation-reasoning-budget-input
            inputMode="numeric"
            type="number"
            min={1}
            step={1}
            value={value ?? ""}
            onChange={(event) => {
              const parsed = Math.floor(Number(event.currentTarget.value));
              onChange(Number.isFinite(parsed) && parsed > 0 ? parsed : null);
            }}
            className="h-8 w-[110px] rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-body font-semibold text-[var(--text-primary)] outline-none"
          />
        </div>
      )}
      <p className="mono m-0 pt-1 text-meta text-[var(--text-muted)]">
        {value === null
          ? "Auto · no explicit per-request budget (llama.cpp default)"
          : value === -1
            ? "Unlimited · explicit llama.cpp unlimited (-1)"
            : `Max ${value.toLocaleString()} thinking tokens per local request`}
      </p>
    </div>
  );
}

function RangeNumber({ label, value, min, max, step, onChange }: { label: string; value: number; min: number; max: number; step: number; onChange: (value: number) => void }) {
  return (
    <div>
      <FieldNumber label={label} value={value} min={min} max={max} step={step} onChange={onChange} />
      <input
        aria-label={`${label} slider`}
        type="range"
        min={min}
        max={max}
        step={step}
        value={Number.isFinite(value) ? value : min}
        onChange={(event) => onChange(Number(event.currentTarget.value))}
        className="mt-2 w-full accent-[var(--mode-accent)]"
      />
    </div>
  );
}

function FieldNumber({ label, value, min, max, step, onChange, error }: { label: string; value: number; min: number; max?: number; step: number; onChange: (value: number) => void; error?: string | null }) {
  return (
    <label className="grid grid-cols-[1fr_110px] items-center gap-x-3 gap-y-1">
      <span className="text-body font-semibold text-[var(--text-primary)]">{label}</span>
      <input
        aria-label={label}
        data-help={`Set ${label}.`}
        aria-invalid={error ? true : undefined}
        value={Number.isFinite(value) ? value : 0}
        min={min}
        max={max}
        step={step}
        type="number"
        onChange={(event) => onChange(Number(event.currentTarget.value))}
        className={`h-8 rounded-panel border bg-[rgba(28,28,32,0.75)] px-2 text-right text-body font-semibold text-[var(--text-primary)] outline-none ${error ? "border-[var(--status-red)]" : "border-[var(--border)]"}`}
      />
      {error && (
        <p data-field-number-error className="mono col-span-2 m-0 text-meta font-semibold text-[var(--status-red)]">
          {error}
        </p>
      )}
    </label>
  );
}

function CollapsibleRow({ label, open, onToggle }: { label: string; open: boolean; onToggle: () => void }) {
  return (
    <button
      type="button"
      data-advanced-settings-toggle
      data-open={open}
      onClick={onToggle}
      className="flex items-center gap-2 border-0 bg-transparent p-0 text-left text-body font-semibold text-[var(--text-primary)]"
    >
      <span>{label}</span>
      <span className="mono text-meta text-[var(--text-muted)]">{open ? "^" : "v"}</span>
    </button>
  );
}

function SelectRow({ label, value, options, labels, onChange, dataKey }: { label: string; value: string; options: string[]; labels?: string[]; onChange: (value: string) => void; dataKey?: string }) {
  return (
    <label className="block">
      <span className="mono mb-1.5 block text-meta font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">{label}</span>
      <div data-model-control-select={dataKey ?? label}>
        <Dropdown
          value={value}
          onChange={onChange}
          triggerClassName="h-9 rounded-panel px-3 text-body"
          options={options.map((option, index) => ({ value: option, label: labels?.[index] ?? option }))}
        />
      </div>
    </label>
  );
}

/** Speculative decoding is not one-of. llama.cpp appends every `--spec-type`
 *  it is given and runs them together (common/arg.cpp), so this is a set, not a
 *  choice, and a single-select dropdown made valid combinations unreachable.
 *  Kept as a dropdown rather than a chip row so it matches every other control
 *  in this panel. */
function MultiSelectRow({
  label,
  values,
  options,
  labels,
  placeholder,
  onChange,
  dataKey,
}: {
  label: string;
  values: string[];
  options: string[];
  labels?: Record<string, string>;
  placeholder?: string;
  onChange: (values: string[]) => void;
  dataKey?: string;
}) {
  return (
    <label className="block">
      <span className="mono mb-1.5 block text-meta font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">{label}</span>
      <div data-model-control-select={dataKey ?? label}>
        <MultiDropdown
          values={values}
          onChange={onChange}
          placeholder={placeholder}
          triggerClassName="h-9 rounded-panel px-3 text-body"
          options={options.map((option) => ({ value: option, label: labels?.[option] ?? option }))}
        />
      </div>
    </label>
  );
}

const CONTINUITY_TIER_ORDER: ContinuityTier[] = ["aggressive", "balanced", "light", "off"];

/** Spec §6.4: continuity is TWO controls, because it answers two questions
 *  that vary independently — the tier sets how often synthesis runs, the
 *  checkbox sets what the transcript carries. They were briefly one dial with
 *  verbatim welded to Aggressive; that hid a second meaning inside a label
 *  that reads as a single intensity axis, and made a reasonable want (full
 *  transcript, rare synthesis) unreachable. */
function ContinuityProtectionRow({
  value,
  onChange,
  keepFullToolTranscript,
  onKeepFullToolTranscriptChange,
  toolCallCompaction,
  onToolCallCompactionChange,
}: {
  value: ContinuityTier;
  onChange: (value: ContinuityTier) => void;
  keepFullToolTranscript: boolean;
  onKeepFullToolTranscriptChange: (value: boolean) => void;
  toolCallCompaction: boolean;
  onToolCallCompactionChange: (value: boolean) => void;
}) {
  const active = value ?? CONTINUITY_TIER_DEFAULT;
  return (
    <div data-continuity-protection-row className="pt-1">
      <span className="mono mb-1 block text-meta font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
        Continuity Protection
      </span>
      <p className="mb-1.5 text-ui leading-snug text-[var(--text-secondary)]">
        {CONTINUITY_HELP.tier}
      </p>
      <div data-model-control-select="continuityTier">
        <Dropdown
          value={active}
          onChange={(next) => onChange(next as ContinuityTier)}
          triggerClassName="h-9 rounded-panel px-3 text-body"
          options={CONTINUITY_TIER_ORDER.map((tier) => ({ value: tier, label: CONTINUITY_TIER_COPY[tier].label }))}
        />
      </div>
      <p className="mt-1.5 text-ui leading-snug text-[var(--text-muted)]">
        {CONTINUITY_TIER_COPY[active].description}
      </p>
      {active === "off" && (
        <p data-continuity-off-warning className="mt-1.5 text-ui leading-snug text-[var(--accent-red,#e5484d)]">
          Warning: continuity anchors are disabled. Long-running tool loops will not periodically checkpoint
          progress and may lose state or repeat work if interrupted. Tool evidence stays indexed and
          retrievable either way — that floor is not affected by this setting.
        </p>
      )}
      <label data-keep-full-tool-transcript className="mt-2.5 flex items-start gap-2">
        <input
          type="checkbox"
          aria-label="Keep full tool transcript on all routes"
          checked={keepFullToolTranscript}
          onChange={(event) => onKeepFullToolTranscriptChange(event.currentTarget.checked)}
          className="mt-[2px] h-4 w-4 shrink-0 accent-[var(--accent-gold)]"
        />
        <span className="min-w-0">
          <span className="block text-body font-semibold text-[var(--text-primary)]">
            Keep full tool transcript
          </span>
          <span className="mt-0.5 block text-ui leading-snug text-[var(--text-muted)]">
            {keepFullToolTranscript
              ? CONTINUITY_HELP.transcriptChecked
              : CONTINUITY_HELP.transcriptUnchecked}
          </span>
        </span>
      </label>
      <label
        data-tool-call-compaction
        data-tool-call-compaction-disabled={active === "off" ? "true" : undefined}
        className={`mt-2.5 flex items-start gap-2 ${active === "off" ? "opacity-60" : ""}`}
      >
        <input
          type="checkbox"
          aria-label="Tool Call Compaction (experimental)"
          disabled={active === "off"}
          checked={toolCallCompaction}
          onChange={(event) => onToolCallCompactionChange(event.currentTarget.checked)}
          className="mt-[2px] h-4 w-4 shrink-0 accent-[var(--accent-gold)]"
        />
        <span className="min-w-0">
          <span className="block text-body font-semibold text-[var(--text-primary)]">
            Tool Call Compaction (experimental)
          </span>
          <span className="mt-0.5 block text-ui leading-snug text-[var(--text-muted)]">
            {active === "off" ? CONTINUITY_HELP.toolCallCompactionDisabled : CONTINUITY_HELP.toolCallCompaction}
          </span>
        </span>
      </label>
      {keepFullToolTranscript && active === "aggressive" && (
        <p data-continuity-compounding-warning className="mt-1.5 text-ui leading-snug text-[var(--accent-red,#e5484d)]">
          Aggressive checkpoints plus a full transcript is the corner where both costs compound: the most
          frequent synthesis passes over the largest payload.
        </p>
      )}
    </div>
  );
}

function ToggleRow({ label, checked, onChange }: { label: string; checked: boolean; onChange: (checked: boolean) => void }) {
  return (
    <label className="flex items-center gap-2 py-2">
      <span className="text-body font-semibold text-[var(--text-primary)]">{label}</span>
      <span className="ml-auto" />
      <input
        type="checkbox"
        aria-label={label}
        data-help={`Toggle ${label}.`}
        checked={checked}
        onChange={(event) => onChange(event.currentTarget.checked)}
        className="h-4 w-4 accent-[var(--accent-gold)]"
      />
    </label>
  );
}






function tensorSplitTextForGpuCount(tensorSplit: number[] | null | undefined, gpuCount: number) {
  return gpuCount > 1 && tensorSplit?.length ? tensorSplit.join(", ") : "";
}

function validTensorSplitForGpuCount(tensorSplit: number[] | null | undefined, gpuCount: number) {
  if (!tensorSplit?.length) return null;
  if (gpuCount <= 1) return null;
  if (tensorSplit.length !== gpuCount) return null;
  if (tensorSplit.some((value) => !Number.isFinite(value) || value < 0)) return null;
  return tensorSplit;
}

// llama.cpp divides logits by this penalty, so its "disabled" value is 1, not 0
// — a 0 divides by zero and every local model degenerates into prompt fragments
// with no visible answer. Model cards writing `repeat_penalty=disabled` mean 1,
// which makes a typed 0 an easy and silent mistake worth naming outright.
function repeatPenaltyError(value: number): string | null {
  if (Number.isFinite(value) && value > 0) return null;
  return "Repeat penalty can't be 0 — use 1 to disable it. 0 divides by zero and breaks generation.";
}

function tensorSplitError(tensorSplit: number[] | null | undefined, gpuCount: number) {
  if (gpuCount <= 1 || !tensorSplit?.length) return null;
  if (tensorSplit.length !== gpuCount) {
    return `Tensor split has ${tensorSplit.length} entries for ${gpuCount} detected GPUs.`;
  }
  if (tensorSplit.some((value) => !Number.isFinite(value) || value < 0)) {
    return "Tensor split values must be finite non-negative numbers.";
  }
  return null;
}

function measuredPlacementForProfile(placements: MeasuredModelPlacement[], profile: ModelProfile): MeasuredModelPlacement | null {
  return placements.find((placement) => samePlacementProfile(placement.profile, profile)) ?? null;
}

// Profiles that llama-fit-params cannot plan a pre-load placement for. These
// mirror the backend guard in plan_fit_print so the UI never issues a request
// that is guaranteed to fail.
function fitPrintPreloadUnsupportedReason(profile: ModelProfile): string | null {
  if (profile.mmproj) {
    return "Pre-load planning skipped: fit-print does not support local mmproj placement for this profile.";
  }
  if (profile.embeddingMode || profile.embeddingModelId) {
    return "Pre-load planning skipped: fit-print does not support embedding placement for this profile.";
  }
  return null;
}

function samePlacementProfile(left: ModelProfile, right: ModelProfile) {
  return JSON.stringify(placementProfileKey(left)) === JSON.stringify(placementProfileKey(right));
}

function placementProfileKey(profile: ModelProfile) {
  return {
    nGpuLayers: Number(profile.nGpuLayers ?? 0),
    gpuLayersMode: profile.gpuLayersMode ?? "manual",
    tensorSplit: profile.tensorSplit ?? null,
    splitMode: profile.splitMode ?? "layer",
    mainGpu: Number(profile.mainGpu ?? 0),
    cacheTypeK: profile.cacheTypeK ?? "f16",
    cacheTypeV: profile.cacheTypeV ?? "f16",
    batchSize: Number(profile.batchSize ?? 2048),
    ubatchSize: Number(profile.ubatchSize ?? 512),
    parallel: Number(profile.parallel ?? profile.parallelSlots ?? 1),
    kvMode: profile.kvMode ?? "unified",
    contextPerSlot: Number(profile.contextPerSlot ?? 0),
    flashAttention: Boolean(profile.flashAttention ?? true),
    fit: Boolean(profile.fit ?? true),
    fitTarget: Number(profile.fitTarget ?? 1024),
    mmproj: profile.mmproj ?? null,
    embeddingModelId: profile.embeddingModelId ?? null,
    embeddingMode: Boolean(profile.embeddingMode ?? false),
    specType: profile.specType ?? "disabled",
    specDraftNMax: Math.min(20, Math.max(1, Number(profile.specDraftNMax ?? 2))),
    // Null-preserving, like the launcher: an unset knob is a distinct state
    // from one that happens to equal llama.cpp's default, so re-planning is
    // triggered by the user setting it, not by the number it lands on.
    specNgramModNMatch: profile.specNgramModNMatch ?? null,
    specNgramModNMin: profile.specNgramModNMin ?? null,
    specNgramModNMax: profile.specNgramModNMax ?? null,
  };
}



function formatDate(value: string) {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function formatRelativeAge(value: string) {
  const then = Date.parse(value);
  if (Number.isNaN(then)) return null;
  const minutes = Math.max(0, Math.round((Date.now() - then) / 60_000));
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.round(hours / 24);
  return `${days}d ago`;
}
