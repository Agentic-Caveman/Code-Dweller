import { Fragment, useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { useDismissableOverlay } from "../lib/useDismissableOverlay";
import { Cloud, Code2, Cpu, Database, ExternalLink, FileAudio, Folder, KeyRound, LogIn, MessageCircle, Mic, Plus, Power, Puzzle, RefreshCw, Search, ShieldCheck, Star, Upload, Volume2, X } from "lucide-react";
import { useFavoritesStore } from "../stores/favoritesStore";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { BridgeOperatorSettings } from "./messaging/BridgeOperatorSettings";
import { BridgeConversationStatus } from "./messaging/BridgeConversationStatus";
import { ActiveModelIndicator } from "./ActiveModelIndicator";
import { Dropdown, MultiDropdown } from "./ui/Dropdown";
import { Badge, formatBytes, formatMb, Meter, SectionLabel, SmallButton, StatusDot, toneAlpha, toneVar, type Tone } from "./mcc/primitives";
import type { FrontierProviderCard } from "../ipc/frontier";
import { addModelDirectory, deleteLocalModel, planFitPrint } from "../ipc/modelControl";
import type { MeasuredModelPlacement, ModelGpuInfo, ModelLoadFailure } from "../ipc/modelControl";
import { WhatsappQrCanvas } from "./messaging/WhatsappQrCanvas";
import type { MessagingBridgeCard as MessagingBridge, MessagingBridgeId } from "../ipc/messaging";
import type { ModelProfile } from "../ipc/sidecar";
import type { TtsProviderCard as TtsProvider, VoiceInstallProgress } from "../ipc/tts";
import { useFrontierStore } from "../stores/frontierStore";
import { supportsQuotaReset, useQuotaResetRetryStore } from "../stores/quotaResetRetryStore";
import { usePreferencesStore } from "../stores/preferencesStore";
import {
  describeReasoningBudget,
  reasoningAutoDescription,
  reasoningBudgetSelectionState,
  reasoningPickerOptionLabel,
  reasoningPickerOptions,
  resolveReasoningCapabilityView,
  reasoningEffortLabel,
  reasoningSelectionState,
} from "../lib/reasoningEfforts";
import type { IpcReasoningCapability } from "../lib/reasoningEfforts";
import { ReasoningBudgetInput } from "./ReasoningBudgetInput";
import { useModelControlStore, useModelPoller, type ModelControlTab } from "../stores/modelControlStore";
import { useActiveModelStore, useActiveModelStatus } from "../stores/activeModelStore";
import { useMessagingStore } from "../stores/messagingStore";
import { uiModelActionSessionId, type ChatHistoryStoreHook } from "../stores/chatHistoryStore";
import { ChatHistoryStoreProvider } from "../stores/chatHistoryContext";
import { allLiveChatHistoryStores, ensureFocusedModelActionSessionId, useFocusedSessionStore } from "../stores/surfaceFocusStore";
import { invalidateSessionCatalog, listSessionCatalog, useSessionListRefreshToken } from "../stores/sessionCatalog";
import { useSubscription } from "../hooks/useSubscription";
import { useSubscriptionStore } from "../stores/subscriptionStore";
import { useModelCatalogStore } from "../models/modelCatalogStore";
import { SUBSCRIPTION_CATALOG_PROVIDERS, subscriptionCatalogSources, subscriptionConfirmedSources } from "../models/subscriptionCatalogSources";
import { useTts } from "../hooks/useTts";
import { useTtsPlaybackStore } from "../stores/ttsPlaybackStore";
import { useTransitionLifecycle } from "../diagnostics/transitionInstrumentation";
import { buildVramMeterRows, vramPanelCopy, isComponentizedPlacement } from "./modelVramProjection";
import { disabledSplitModes, effectiveAdaptiveRamMode, isAdaptivePlacement, RAM_OFFLOAD_POLICIES, RAM_OFFLOAD_LABELS, effectiveSplitMode, MAX_SPEC_DRAFT_N_MAX, MIN_SPEC_DRAFT_N_MAX, normalizeOptionalInteger, normalizeSpecDraftNMax, parseSpecTypes, placementProfileKey, samePlacementProfile, resolveKvContext, serializeSpecTypes, SPEC_NGRAM_MOD_DEFAULTS, SPEC_TYPE_LABELS, SPEC_TYPE_NGRAM_MOD, SPEC_TYPE_SELECTABLE } from "./modelControlSettings";
import { OptimizationPanel, RuntimePlacementDetails } from "./mcc/OptimizationPanel";
import { LlamaMonitorButton } from "./mcc/LlamaServerMonitor";
import { placementLoadLabel, PlacementLoadStatus } from "./mcc/PlacementLoadStatus";
import { residentProfileNeedsReload } from "./mcc/residentProfile";
import { placementEvidence, requestPlacementRecalibration, type PlacementEvidence } from "../ipc/placementOptimization";
import { McpServersSection } from "./McpServersPanel";
import { ExtensionsPanel } from "./ExtensionsPanel";
import { ProjectLspIntegration } from "./ProjectLspIntegration";
import { inferenceActivateFrontierModel, inferenceActivateSubscriptionModel, inferenceClearRoute, inferenceGetStatus, inferenceGetSessionReasoningEffort } from "../ipc/inference";
import type { FrontierPrice } from "../ipc/frontier";
import { connectTavily, disconnectTavily, getTavilyState, type TavilyIntegrationState } from "../ipc/tavily";
import { connectBrave, disconnectBrave, getBraveState, type WebSearchIntegrationState } from "../ipc/webSearch";
import { dependencyAttributions, runtimeDownloadTerms, type RuntimeDownloadTerms, type DepAttribution } from "../ipc/deps";
import { useDependencyInstall, formatDepProgress } from "../hooks/useDependencyInstall";
import { ProviderLogo } from "./model/ProviderLogo";
import clineLogo from "../assets/cline.svg";
import { ModelLogo } from "./model/ModelLogo";
import { FrontierModelsSection } from "./mcc/FrontierModelsSection";
import { ModelRoutingCard } from "./mcc/ModelRoutingCard";
import { CustomProviderEditor, manualRowsOf } from "./mcc/CustomProviderEditor";
import { DEFAULT_MODEL_ROLE, ModelRoleDialog, modelRoleOptions, type ModelActivationRole } from "./mcc/ModelRoleDialog";
import { LocalModelsSection } from "./mcc/LocalModelsSection";
import { ModelStorageDialog, ModelStorageLauncher, chooseDirectory } from "./mcc/ModelStorageSection";
import { LocalModelOnboarding } from "./mcc/LocalModelOnboarding";
import { ExplorerSection } from "./mcc/ExplorerSection";
import { HuggingFaceIntegration } from "./mcc/HuggingFaceIntegration";
import { IntegrationIcon, type BrandKey } from "./mcc/brandMarks";
import { canonicalModelKey, type CanonicalModel } from "../models/modelCatalog";
import {
  executionCapacityApplyAuto,
  executionCapacityCalibrate,
  executionCapacityGet,
  executionCapacityUseCustom,
  executionCapacityUseDefault,
  type ExecutionCapacityMode,
  type ExecutionCapacityRecommendation,
  type ExecutionCapacityStatus,
} from "../ipc/executionCapacity";
import {
  executionCapacityRecommendationIsApplied,
  describeExecutionCapacityLimits,
  validateExecutionCapacityCustom,
} from "../lib/executionCapacitySettings";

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
  isFree?: boolean;
  /** Provider-recorded reasoning-effort levels (OpenRouter), when known. */
  supportedReasoningEfforts?: string[] | null;
  defaultReasoningEffort?: string | null;
  /** §2 ReasoningCapability for this (provider, model, route). */
  reasoningCapability?: IpcReasoningCapability | null;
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

export { requestMccLoadCancellation } from "../stores/modelControlStore";

export function ModelControlCenter({ onOpenSession }: { onOpenSession?: (sessionId: string) => Promise<void> }) {
  const focusedSessionStore = useFocusedSessionStore();
  const centreSessionId = focusedSessionStore((store) => uiModelActionSessionId(store));
  useTransitionLifecycle("ModelControlCenter");
  // Keeps the local sidecar status (library status dots, Loaded badge) live
  // while the MCC is open — previously driven by the header model indicator.
  useModelPoller();
  const activeTab = useModelControlStore((state) => state.activeTab);
  const setActiveTab = useModelControlStore((state) => state.setActiveTab);
  const [requestedIntegrationSection, setRequestedIntegrationSection] = useState<ModelControlIntegrationSectionId | null>(null);
  const consumeIntegrationSectionRequest = useCallback(() => setRequestedIntegrationSection(null), []);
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
      const detail: unknown = (event as CustomEvent<unknown>).detail;
      const request = detail && typeof detail === "object" ? detail as Record<string, unknown> : null;
      const tab = typeof detail === "string" ? detail : request?.tab;
      if (tab === "Parser") {
        setActiveTab("Optimization"); // Compatibility with old navigation events.
      } else if (tab === "Local" || tab === "Explorer" || tab === "Frontier" || tab === "Integrations" || tab === "Optimization") {
        setActiveTab(tab);
      }
      if (tab === "Integrations" && isIntegrationSectionId(request?.integrationSection)) {
        setRequestedIntegrationSection(request.integrationSection);
      }
    };
    window.addEventListener(MODEL_CONTROL_TAB_EVENT, handler);
    return () => window.removeEventListener(MODEL_CONTROL_TAB_EVENT, handler);
  }, [setActiveTab]);

  return (
    <div className="absolute inset-y-0 left-[var(--app-nav-width)] right-0 z-10 flex min-h-0 overflow-hidden bg-[var(--bg-base)]" data-model-control-center>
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
         {activeTab === "Local" && <LocalModelPanel onOpenSession={onOpenSession} />}
        {activeTab === "Explorer" && <ExplorerSection />}
        {activeTab === "Frontier" && <FrontierPanel />}
        {activeTab === "Integrations" && (
          <IntegrationsPanel
            sessionStore={focusedSessionStore}
            requestedSection={requestedIntegrationSection}
            onSectionOpened={consumeIntegrationSectionRequest}
          />
        )}
        {activeTab === "Optimization" && <OptimizationPanel />}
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
  const tabs: ModelControlTab[] = ["Local", "Explorer", "Frontier", "Integrations", "Optimization"];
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

function LocalModelPanel({ onOpenSession }: { onOpenSession?: (sessionId: string) => Promise<void> }) {
  const state = useModelControlStore((store) => store.state);
  const selectedModelId = useModelControlStore((store) => store.selectedModelId);
  const profile = useModelControlStore((store) => store.profile);
  const selectModel = useModelControlStore((store) => store.selectModel);
  const updateProfile = useModelControlStore((store) => store.updateProfile);
  const setOffloadLayers = useModelControlStore((store) => store.setOffloadLayers);
  const setTensorSplitText = useModelControlStore((store) => store.setTensorSplitText);
  const loadMccModel = useModelControlStore((store) => store.loadMccModel);
  const cancelLoad = useModelControlStore((store) => store.cancelMccLoad);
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
  const modelActionSessionDisplayName = focusedStore((store) => store.mainAgentDisplayName);
  const modelActionSessionOrdinal = focusedStore((store) => store.mainAgentOrdinal);
  const updateGenerationParams = focusedStore((store) => store.updateGenerationParams);
  const loadGenerationParamsFromDisk = focusedStore((store) => store.loadGenerationParamsFromDisk);
  const [query, setQuery] = useState("");
  const loadOperation = useModelControlStore((store) => store.mccLoadOperation);
  const loading = loadOperation !== null;
  const loadElapsedSeconds = useModelControlStore((store) => store.mccLoadElapsedSeconds);
  const loadEvidence = useModelControlStore((store) => store.mccLoadEvidence);
  const placementRecovery = useModelControlStore((store) => store.mccPlacementRecovery);
  const clearPlacementRecovery = useModelControlStore((store) => store.clearMccPlacementRecovery);
  const [residentPlacementEvidence, setResidentPlacementEvidence] = useState<PlacementEvidence | null>(null);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [reloadDecisionOpen, setReloadDecisionOpen] = useState(false);
  const [deleteModalOpen, setDeleteModalOpen] = useState(false);
  const [reasoningSelectionError, setReasoningSelectionError] = useState<string | null>(null);
  const [boundSessionActionError, setBoundSessionActionError] = useState<string | null>(null);
  const [pendingUnbindSessionId, setPendingUnbindSessionId] = useState<string | null>(null);
  const [deleteMmproj, setDeleteMmproj] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [storageModalOpen, setStorageModalOpen] = useState(false);
  const [addingModelFolder, setAddingModelFolder] = useState(false);
  const [addModelFolderError, setAddModelFolderError] = useState<string | null>(null);
  // Frontier models are rendered and activated from the dedicated Frontier
  // tab. The Local tab intentionally has no cross-route selection state.
  const selectedFrontierModelId: string | null = null;
  const [frontierActivating, setFrontierActivating] = useState(false);
  const chooseModelFolder = async () => {
    if (addingModelFolder) return;
    setAddModelFolderError(null);
    try {
      const directory = await chooseDirectory("Choose a folder containing GGUF models");
      if (!directory) return;
      setAddingModelFolder(true);
      await addModelDirectory(directory);
      await refresh(false);
    } catch (error) {
      setAddModelFolderError(formatErrorMessage(error, "Could not add this model directory."));
    } finally {
      setAddingModelFolder(false);
    }
  };
  const [frontierRolePromptModel, setFrontierRolePromptModel] = useState<UnifiedFrontierModel | null>(null);
  const refreshFrontier = useFrontierStore((store) => store.refresh);
  const subscriptionCatalogError = useSubscriptionStore((store) => store.error);
  const frontierCatalogError = useFrontierStore((store) => store.error);
  const activeModelStatus = useActiveModelStatus(modelActionSessionId);
  const canonicalCatalog = useModelCatalogStore((store) => store.catalog);
  const sessionCavemanReasoningEffort = focusedStore((store) => store.cavemanReasoningEffort);
  const sessionSubagentReasoningEffort = focusedStore((store) => store.subagentReasoningEffort);
  const setReasoningEffort = focusedStore((store) => store.setReasoningEffort);
  const mainKey = activeModelStatus?.loaded && activeModelStatus.modelId
    ? canonicalModelKey(activeModelStatus.route === "subscription" ? "subscription" : activeModelStatus.route === "local" ? "local" : "frontier",
        activeModelStatus.route === "local" ? "local" : activeModelStatus.providerId ?? "", activeModelStatus.modelId)
    : null;
  const subKey = activeModelStatus?.subagentModelId
    ? canonicalModelKey(activeModelStatus.subagentRoute === "subscription" ? "subscription" : activeModelStatus.subagentRoute === "local" ? "local" : "frontier",
        activeModelStatus.subagentRoute === "local" ? "local" : activeModelStatus.subagentProviderId ?? "", activeModelStatus.subagentModelId)
    : null;
  // The MCC and composer share one session store. Refresh its display after
  // any route switch with the value Rust actually installed, not the value
  // retained by whichever model was previously selected.
  useEffect(() => {
    if (!modelActionSessionId) return;
    let live = true;
    const sync = async (role: "caveman" | "subagent", key: string) => {
      try {
        const value = await inferenceGetSessionReasoningEffort(modelActionSessionId, role, key);
        if (!live || uiModelActionSessionId(focusedStore.getState()) !== modelActionSessionId) return;
        focusedStore.setState(role === "subagent" ? { subagentReasoningEffort: value } : { cavemanReasoningEffort: value });
      } catch (error) {
        if (live) setReasoningSelectionError(`Could not restore ${role} reasoning: ${String(error)}`);
      }
    };
    if (mainKey) void sync("caveman", mainKey);
    if (subKey) void sync("subagent", subKey);
    return () => { live = false; };
  }, [modelActionSessionId, mainKey, subKey, focusedStore]);
  const cavemanReasoningEffort = sessionCavemanReasoningEffort;
  const subagentReasoningEffort = sessionSubagentReasoningEffort;
  const agentName = usePreferencesStore((store) => store.preferences?.agentName?.trim() || "Caveman");
  const modelActionSessionLabel = modelActionSessionId
    ? modelActionSessionDisplayName?.trim() ||
      (modelActionSessionOrdinal != null
        ? `${agentName} ${modelActionSessionOrdinal}`
        : `Session ${modelActionSessionId}`)
    : null;
  const sessionCatalogRevision = useSessionListRefreshToken();
  const [catalogSessionLabels, setCatalogSessionLabels] = useState<Record<string, string>>({});
  useEffect(() => {
    let live = true;
    void listSessionCatalog().then((sessions) => {
      if (!live) return;
      const labels: Record<string, string> = {};
      const byId = new Map(sessions.map((session) => [session.sessionId, session]));
      for (const session of sessions) {
        const parent = session.run && byId.get(session.run.parentSessionId);
        const runLabel = session.run?.displayName?.trim();
        const parentLabel = parent?.mainAgentDisplayName?.trim();
        const label = runLabel
          ? parentLabel ? `${parentLabel} · ${runLabel}` : runLabel
          : session.mainAgentDisplayName?.trim() || session.title?.trim();
        if (label) labels[session.sessionId] = label;
      }
      setCatalogSessionLabels(labels);
    }).catch(() => undefined);
    return () => { live = false; };
  }, [sessionCatalogRevision]);
  // Session stores update sooner than the persisted catalog. Use those
  // identities for currently open panes, including incognito session owners.
  const sessionLabels = { ...catalogSessionLabels };
  for (const store of allLiveChatHistoryStores()) {
    const state = store.getState();
    const id = uiModelActionSessionId(state);
    if (id && state.mainAgentDisplayName?.trim()) sessionLabels[id] = state.mainAgentDisplayName.trim();
  }
  if (modelActionSessionId && modelActionSessionLabel) {
    sessionLabels[modelActionSessionId] = modelActionSessionLabel;
  }
  const roleOptions = modelRoleOptions(agentName);

  const { favorites, toggle: toggleFavorite, toggleModel } = useFavoritesStore();

  // The delete-confirm and reload-decision overlays close on an outside click or
  // Escape. The delete-confirm keeps its busy guard so a running delete cannot
  // be dismissed mid-operation.
  const deleteModalRef = useDismissableOverlay<HTMLDivElement>(deleteModalOpen, () => setDeleteModalOpen(false), { disabled: deleting });
  const reloadDecisionRef = useDismissableOverlay<HTMLDivElement>(reloadDecisionOpen, () => setReloadDecisionOpen(false));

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

  // This view only polls the heavyweight hardware snapshot while visible.
  // The operation and its calibration evidence continue independently.
  useEffect(() => {
    if (!loading) return;
    const pollVram = () => void refresh(true).catch(() => undefined);
    pollVram();
    const timer = window.setInterval(pollVram, 1000);
    return () => window.clearInterval(timer);
  }, [loading, refresh]);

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
  const adaptivePlacement = isAdaptivePlacement(gpuLayersMode);
  const fittingPlacement = gpuLayersMode === "auto" || adaptivePlacement;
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
  const splitError = fittingPlacement ? null : tensorSplitError(profile.tensorSplit, gpuCount);
  const placementProfile = { ...profile, tensorSplit: validTensorSplitForGpuCount(profile.tensorSplit, gpuCount) };
  const runtimeBuildSignature = state?.runtimeBuildSignature ?? "";
  const rawMeasuredPlacement = selected
    ? measuredPlacementForProfile(
        state?.measuredPlacements?.[selected.id] ?? [],
        profile,
        runtimeBuildSignature,
      )
    : null;
  const selectedResidentServer = selected
    ? state?.localServers.find(
        (server) =>
          server.loaded &&
          server.modelId.replace(/\\/g, "/") === selected.id.replace(/\\/g, "/"),
      ) ?? null
    : null;
  const selectedModelLoaded = Boolean(selectedResidentServer);
  const measuredPlacement = selectedModelLoaded
    ? rawMeasuredPlacement
    : fittingPlacement
      ? null
      : isComponentizedPlacement(rawMeasuredPlacement) ? rawMeasuredPlacement : null;
  const planPreloadUnsupportedReason = fitPrintPreloadUnsupportedReason(profile);
  const draftModel = profile.specDraftModel
    ? state?.models.find((model) => model.id === profile.specDraftModel)
    : null;
  const availableVramKey = state?.hardware.gpus
    .map((gpu) => `${gpu.index}:${gpu.vramFreeMb}`)
    .join(",") ?? "";
  // Pre-load planning authority: persisted measured placement (preferred) →
  // llama.cpp fit-print plan for the current profile. The fit-print plan is
  // requested live as the profile changes (see effect below) without
  // re-polling nvidia-smi — the live GPU baseline stays frozen until load.
  const preloadPlanKey = selected && gpuCount > 0 && runtimeBuildSignature && !loading && !selectedModelLoaded && !measuredPlacement && !planPreloadUnsupportedReason
    ? `${selected.id}::${selected.sizeBytes}::${selected.lastModified}::${draftModel?.sizeBytes ?? 0}::${draftModel?.lastModified ?? ""}::${availableVramKey}::${runtimeBuildSignature}::${JSON.stringify(placementProfileKey(profile))}`
    : "";
  const [preloadPlans, setPreloadPlans] = useState<Record<string, MeasuredModelPlacement>>({});
  const [preloadPlanFailures, setPreloadPlanFailures] = useState<Record<string, string>>({});
  const preloadPlan = preloadPlanKey ? preloadPlans[preloadPlanKey] : undefined;

  // While a structural parameter (e.g. GPU offload/layers) is being dragged, the
  // preloadPlanKey changes faster than the debounced fit-print can answer, so
  // `preloadPlan` is briefly undefined for the new key. Retain the last resolved
  // plan for this model and keep showing it (marked updating) instead of dropping
  // to the analytic GGUF estimate, which would spike the projection to 20+ GB.
  // Context is part of the key too: keep the previous profile's estimate
  // unchanged, withhold its fit verdict, and replace it when planning finishes.
  const lastPreloadPlanRef = useRef<{
    modelId: string;
    runtimeSignature: string;
    plan: MeasuredModelPlacement;
  } | null>(null);
  useEffect(() => {
    if (selected && preloadPlan) {
      lastPreloadPlanRef.current = {
        modelId: selected.id,
        runtimeSignature: runtimeBuildSignature,
        plan: preloadPlan,
      };
    }
  }, [runtimeBuildSignature, selected?.id, preloadPlan]);
  const stalePreloadPlan =
    preloadPlanKey
      && !preloadPlan
      && selected
      && lastPreloadPlanRef.current?.modelId === selected.id
      && lastPreloadPlanRef.current.runtimeSignature === runtimeBuildSignature
      && !preloadPlanFailures[preloadPlanKey]
      ? lastPreloadPlanRef.current.plan
      : null;
  const effectivePreloadPlan = preloadPlan ?? stalePreloadPlan ?? undefined;
  const preloadPlanUpdating = Boolean(preloadPlanKey && !preloadPlan && !preloadPlanFailures[preloadPlanKey]);

  const hasFactualSource =
    Boolean(measuredPlacement) ||
    Boolean(effectivePreloadPlan) ||
    selected?.metadataAvailable === true;
  const withheld = (!hasFactualSource || preloadPlanUpdating) && !selectedModelLoaded;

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
          const reason = formatErrorMessage(error, "Pre-load planning failed.");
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
  const lastLoadFailure = selected
    ? (state?.loadFailures?.[selected.id] ?? []).find((failure) =>
        failure.runtimeSignature === runtimeBuildSignature
        && samePlacementProfile(failure.profile, profile)) ?? null
    : null;
  const projectionProfile = stalePreloadPlan
    ? { ...stalePreloadPlan.profile, tensorSplit: validTensorSplitForGpuCount(stalePreloadPlan.profile.tensorSplit, gpuCount) }
    : placementProfile;
  const vramRows = buildVramMeterRows(selected, projectionProfile, state, activePlacement, loading, preloadPlanUpdating);
  const baseVramCopy = vramPanelCopy(vramRows, selectedModelLoaded, activePlacement, selected?.metadataAvailable, adaptivePlacement);
  const preloadPlanError = preloadPlanKey ? preloadPlanFailures[preloadPlanKey] : null;
  const vramCopy = loading
    ? {
        title: "VRAM Usage During Load",
        note: "Showing live GPU allocations during the in-progress load; the prospective estimate is paused to avoid double-counting memory already allocated.",
      }
    : lastLoadFailure
    ? {
        title: "VRAM Usage + Load Estimate (last attempt failed)",
        note: "This exact profile ran out of GPU memory. The saved failure uses free VRAM from before that attempt; the bars below use current live usage.",
      }
    : planPreloadUnsupportedReason
      ? { ...baseVramCopy, note: `${baseVramCopy.note} ${planPreloadUnsupportedReason}` }
      : preloadPlanError
        ? { ...baseVramCopy, note: `${baseVramCopy.note} Planner unavailable: ${preloadPlanError} Fit is unverified.` }
    : baseVramCopy;
  const projectedVramMb = vramRows.reduce((sum, row) => sum + row.estimatedAdditionalMb, 0);
  const resolvedKv = (() => {
    try {
      return resolveKvContext(profile);
    } catch {
      return resolveKvContext({ kvMode: "unified", ctxSize: 4096, parallel: 1 });
    }
  })();

  // The backend owns residency. This survives tab changes, model selection,
  // and loads/reloads initiated elsewhere in the app.
  const loadedProfileDirty = selectedResidentServer !== null
    && residentProfileNeedsReload(selectedResidentServer.loadedProfile, profile, gpuCount);
  const residentPid = selectedResidentServer?.pid;
  useEffect(() => {
    setResidentPlacementEvidence(null);
    if (loading || !selected?.id || !residentPid) return;
    let stopped = false;
    void placementEvidence(selected.id).then(e => {
      if (!stopped && e.attempt?.ready && e.attempt.pid === residentPid) setResidentPlacementEvidence(e);
    }).catch(() => undefined);
    return () => { stopped = true; };
  }, [selected?.id, residentPid, loading]);
  const currentLoadEvidence = loadEvidence?.attempt?.modelId === selected?.id ? loadEvidence : null;
  const selectedLoadEvidence = loading
    ? (loadOperation?.modelId === selected?.id ? currentLoadEvidence : null)
    : !selectedModelLoaded ? currentLoadEvidence : currentLoadEvidence?.attempt?.pid === residentPid
      ? currentLoadEvidence : residentPlacementEvidence?.attempt?.pid === residentPid
        && residentPlacementEvidence?.attempt?.modelId === selected?.id ? residentPlacementEvidence : null;
  const actualAdaptiveLayers = selectedModelLoaded && selectedLoadEvidence?.attempt?.ready
    && selectedLoadEvidence.attempt.selectionSource === "measured_ram"
    ? selectedLoadEvidence.attempt.selected?.reduce((sum, layers) => sum + layers, 0) : undefined;
  const displayedOffloadLayers = actualAdaptiveLayers ?? offloadLayers;
  const loadButtonLabel = loading
    ? (loadOperation?.modelId !== selected?.id ? "Loading another model" : placementLoadLabel(selectedLoadEvidence))
    : selectedModelLoaded
      ? loadedProfileDirty ? "Reload Model" : "Loaded"
      : "Load Model";

  // Graceful eject returns false when generation owns the lifecycle lock; the
  // store then holds the blocking runs and the UI offers Force Eject rather
  // than the request sitting in a queue with nothing to show for it.
  const ejectModel = async () => {
    if (!selectedResidentServer) return;
    const result = await ejectServer(selectedResidentServer.serverId, false);
    if (result.busy || result.orphanProcessRunning || !result.poolRetired) return;
  };

  const forceEjectModel = async () => {
    if (!selectedResidentServer) return;
    const result = await ejectServer(selectedResidentServer.serverId, true);
    if (result.orphanProcessRunning || !result.poolRetired) return;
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

  const loadResident = async (reloadPolicy: "afterCompletion" | "cancelAffectedAndReload" = "afterCompletion") => {
    if (!selected || loading) return;
    setReloadDecisionOpen(false);
    if (await loadMccModel(selected.id, selectedModelLoaded && loadedProfileDirty, reloadPolicy)) {
      invalidateSessionCatalog();
    }
  };

  const handleLoad = () => {
    if (selectedModelLoaded && loadedProfileDirty && activeRuns.length > 0) {
      setReloadDecisionOpen(true);
    } else {
      void loadResident();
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
      isFree: model.isFree,
      supportedReasoningEfforts: model.supportedReasoningEfforts ?? null,
      defaultReasoningEffort: model.defaultReasoningEffort ?? null,
      reasoningCapability: model.reasoningCapability ?? null,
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
      const actionSessionId = await ensureFocusedModelActionSessionId(focusedStore);
      if (model.kind === "subscription") {
        await inferenceActivateSubscriptionModel(model.id, role, model.providerId, actionSessionId);
      } else {
        await inferenceActivateFrontierModel(model.providerId, model.id, model.contextWindow || 128000, role, actionSessionId);
      }
      setActiveFrontierFmId(model.fmId);
      await refresh(false);
    } catch (error) {
      useModelControlStore.setState({ error: formatErrorMessage(error, "Could not activate this model.") });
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
    {storageModalOpen && (
      <ModelStorageDialog
        onClose={() => setStorageModalOpen(false)}
        onLibraryChanged={() => refresh(false)}
      />
    )}
    {placementRecovery && selected?.id === placementRecovery.modelId && !loading && (
      <PlacementRecoveryDialog
        key={placementRecovery.modelId}
        modelName={selected.displayName || selected.name}
        profile={placementRecovery.profile}
        failureStatus={placementRecovery.failureStatus}
        failureDetail={placementRecovery.failureDetail}
        nearMiss={placementRecovery.nearMiss}
        onClose={() => clearPlacementRecovery()}
        onApply={async (patch) => {
          const target = placementRecovery;
          const current = useModelControlStore.getState();
          if (current.selectedModelId !== target.modelId || !samePlacementProfile(current.profile, target.profile)) {
            throw new Error("Model settings changed. Close this dialog and try loading the model again.");
          }
          await requestPlacementRecalibration(target.modelId);
          const live = useModelControlStore.getState();
          if (live.selectedModelId !== target.modelId || !samePlacementProfile(live.profile, target.profile)) {
            throw new Error("Model settings changed. Close this dialog and try loading the model again.");
          }
          updateProfile(patch);
          clearPlacementRecovery();
          void loadResident();
        }}
      />
    )}
    {deleteModalOpen && selected && (
      <div
        ref={deleteModalRef}
        role="presentation"
        style={{ position: "fixed", inset: 0, zIndex: 1000, display: "flex", alignItems: "center", justifyContent: "center", background: "rgba(0,0,0,0.55)" }}
      >
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="model-delete-title"
          data-model-delete-modal
          style={{ width: 460, maxWidth: "calc(100vw - 32px)" }}
          className="rounded-surface border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-6 shadow-[0_24px_80px_rgba(0,0,0,0.45)]"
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
    {reloadDecisionOpen && selected && (
      <div
        ref={reloadDecisionRef}
        role="presentation"
        style={{ position: "fixed", inset: 0, zIndex: 1000, display: "flex", alignItems: "center", justifyContent: "center", background: "rgba(0,0,0,0.55)" }}
      >
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="model-reload-title"
          style={{ width: 420, maxWidth: "calc(100vw - 32px)" }}
          className="rounded-surface border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-6 shadow-[0_24px_80px_rgba(0,0,0,0.45)]"
        >
          <div id="model-reload-title" className="mb-1 text-title font-bold text-[var(--text-primary)]">Reload model with active requests</div>
          <div className="mono mb-4 text-ui text-[var(--text-muted)]">{selected.name}</div>
          <div className="mb-4 text-body text-[var(--text-secondary)]">
            Active requests may be using this server. Reloading is a runtime operation; it does not assign the model to any session.
          </div>
          <div className="flex flex-wrap justify-end gap-2">
            <SmallButton tone="amber" onClick={() => void loadResident("afterCompletion")}>Wait for requests</SmallButton>
            <SmallButton tone="red" filled onClick={() => void loadResident("cancelAffectedAndReload")}>Cancel affected &amp; reload</SmallButton>
            <button type="button" onClick={() => setReloadDecisionOpen(false)} className="mono rounded-control border border-[var(--border)] bg-transparent px-3 py-1.5 text-ui text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.04)]">Cancel</button>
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
            <ModelStorageLauncher onClick={() => setStorageModalOpen(true)} />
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
              const resident = state?.localServers.some(
                (server) =>
                  server.loaded &&
                  server.modelId.replace(/\\/g, "/") === model.id.replace(/\\/g, "/"),
              ) ?? false;
              return (
                <div key={model.id} data-model-library-row={model.id} className="group relative mb-1.5">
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
                        tone={resident ? "green" : "muted"}
                        pulse={resident}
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
                        {resident
                          ? "Loaded"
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
      <section className={selected ? "min-h-0 overflow-auto px-7 py-6" : "min-h-0 overflow-auto px-4 pb-4 pt-0"}>
        {selectedFrontierModelId && (() => {
          const model = connectedFrontierModels.find((m) => m.fmId === selectedFrontierModelId);
          if (!model) return null;
          const isActive = activeFrontierFmId === model.fmId;
          const isSub = model.kind === "subscription";
          return (
            <div>
              <div className="mb-5 flex items-center gap-3">
                <h1 className="m-0 min-w-0 truncate text-display font-bold text-[var(--text-primary)]">{model.name}</h1>
                <Badge tone={model.isFree ? "green" : isSub ? "gold" : "accent"}>{model.isFree ? "Free" : isSub ? "Subscription" : "API"}</Badge>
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
                  <span className="mono text-meta text-[var(--text-secondary)]">{model.isFree ? "Cline free promotion" : isSub ? `${model.providerLabel} (OAuth)` : "API key"}</span>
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
                    // §2 capability drives every branch below; the legacy
                    // efforts array is the fallback until the backend
                    // producer of this shape lands. gateway_vocab yields its
                    // gateway vocabulary, native_budget a numeric control.
                    const thisRoute = isSub ? "subscription" : "frontier";
                    const capability = resolveReasoningCapabilityView(thisRoute, model, null, model.providerId);
                    const efforts = reasoningPickerOptions(capability.options);
                    // Model IDs alone are not identities: the same model can
                    // be reached through a subscription and an API key, or
                    // via different providers. Reasoning must never be edited
                    // for a matching name on the wrong connection.
                    const servesCaveman = Boolean(activeModelStatus?.loaded)
                      && activeModelStatus?.modelId === model.id
                      && activeModelStatus?.providerId === model.providerId
                      && activeModelStatus?.route === thisRoute;
                    const servesSubagent = activeModelStatus?.subagentModelId === model.id
                      && activeModelStatus?.subagentProviderId === model.providerId
                      && activeModelStatus?.subagentRoute === thisRoute;
                    const roleRows = [
                      ...(servesCaveman
                        ? [{ role: "caveman" as const, label: agentName, stored: cavemanReasoningEffort }]
                        : []),
                      ...(servesSubagent
                        ? [{ role: "subagent" as const, label: "Sub-agent", stored: subagentReasoningEffort }]
                        : []),
                    ];
                    const retryMetadata = () => {
                      const retry = isSub
                        ? useSubscriptionStore.getState().refreshModels({ force: true, providerId: model.providerId })
                        : useFrontierStore.getState().refreshModels(model.providerId as import("../ipc/frontier").FrontierProviderRef);
                      void Promise.resolve(retry).catch(() => undefined);
                    };
                    if (roleRows.length === 0) {
                      return (
                        <>
                          <span className="mono text-meta text-[var(--text-muted)]">Reasoning</span>
                          <span className="mono text-meta text-[var(--text-secondary)]">
                            {capability.state === "unknown"
                              ? "Capability unknown — catalog did not report options"
                              : capability.state === "unsupported"
                                ? "No reasoning control reported"
                                : capability.control.kind === "budget"
                                  ? `Numeric thinking budget${describeReasoningBudget(capability.control.budget) ? ` (${describeReasoningBudget(capability.control.budget)})` : ""}`
                                  : efforts.map((value) => reasoningPickerOptionLabel(value, thisRoute)).join(" · ")}
                            {capability.state === "unknown" && (
                              <>
                                <button type="button" onClick={retryMetadata} className="ml-2 text-[var(--mode-accent)] hover:underline">
                                  Refresh models
                                </button>
                                {(isSub ? subscriptionCatalogError : frontierCatalogError) && (
                                  <span role="status" className="ml-2 text-[var(--status-red)]">{isSub ? subscriptionCatalogError : frontierCatalogError}</span>
                                )}
                              </>
                            )}
                          </span>
                        </>
                      );
                    }
                    return roleRows.map((row) => {
                      const selection = capability.control.kind === "budget"
                        ? reasoningBudgetSelectionState(capability.control.budget, row.stored)
                        : reasoningSelectionState(efforts, row.stored);
                      const retainedLabel = selection.kind === "unset"
                        ? ""
                        : reasoningEffortLabel(selection.value, model.providerId);
                      const clearButton = (
                        <button
                          type="button"
                          onClick={() => { setReasoningSelectionError(null); void setReasoningEffort(row.role, null).catch((error) => setReasoningSelectionError(formatErrorMessage(error, "Could not clear reasoning choice."))); }}
                          className="mono text-meta text-[var(--mode-accent)] hover:underline"
                        >
                          Clear saved choice
                        </button>
                      );
                      const commitBudget = (raw: string) => {
                        const trimmed = raw.trim();
                        // Blank input leaves the stored selection alone — only
                        // the explicit Clear unsets it. Non-integer text is
                        // rejected rather than coerced into a default, and
                        // out-of-range numbers pass through verbatim: the
                        // backend owns range enforcement, the frontend never
                        // snaps.
                        if (trimmed === "" || trimmed === row.stored) return;
                        if (!/^-?\d+$/.test(trimmed)) {
                          setReasoningSelectionError("Thinking budget must be a whole number of tokens.");
                          return;
                        }
                        setReasoningSelectionError(null);
                        void setReasoningEffort(row.role, trimmed).catch((error) => setReasoningSelectionError(formatErrorMessage(error, "Could not save reasoning choice.")));
                      };
                      if (capability.state === "unknown") {
                        return (
                          <Fragment key={row.role}>
                            <span className="mono text-meta text-[var(--text-muted)]">{row.label} reasoning</span>
                            <div data-role-reasoning-effort={row.role} data-reasoning-capability="unknown" className="flex items-center gap-2">
                              <span className="mono text-meta text-[var(--text-secondary)]">
                                {selection.kind === "unset" ? "Options unknown" : `Saved ${retainedLabel} · support unknown`}
                              </span>
                              <button type="button" onClick={retryMetadata} className="mono text-meta text-[var(--mode-accent)] hover:underline">Retry discovery</button>
                              {selection.kind !== "unset" && clearButton}
                              {(isSub ? subscriptionCatalogError : frontierCatalogError) && <span role="status" className="text-meta text-[var(--status-red)]">{isSub ? subscriptionCatalogError : frontierCatalogError}</span>}
                              {reasoningSelectionError && <span role="status" className="text-meta text-[var(--status-red)]">{reasoningSelectionError}</span>}
                            </div>
                          </Fragment>
                        );
                      }
                      if (capability.state === "unsupported") {
                        return (
                          <Fragment key={row.role}>
                            <span className="mono text-meta text-[var(--text-muted)]">{row.label} reasoning</span>
                            <div data-role-reasoning-effort={row.role} data-reasoning-capability={capability.state} className="flex items-center gap-2">
                              <span className="mono text-meta text-[var(--text-secondary)]">
                                {selection.kind === "unset"
                                  ? "No reasoning control reported"
                                  : `Saved ${retainedLabel} · not offered by this model`}
                              </span>
                              {selection.kind !== "unset" && clearButton}
                              {(isSub ? subscriptionCatalogError : frontierCatalogError) && <span role="status" className="text-meta text-[var(--status-red)]">{isSub ? subscriptionCatalogError : frontierCatalogError}</span>}
                              {reasoningSelectionError && <span role="status" className="text-meta text-[var(--status-red)]">{reasoningSelectionError}</span>}
                            </div>
                          </Fragment>
                        );
                      }
                      if (capability.control.kind === "budget") {
                        const budget = capability.control.budget;
                        const selectedValue = selection.kind === "selected" ? selection.value : "";
                        return (
                          <Fragment key={row.role}>
                            <span className="mono text-meta text-[var(--text-muted)]">{row.label} reasoning</span>
                            <div data-role-reasoning-effort={row.role} data-role-reasoning-value={selectedValue} data-reasoning-capability="native-budget" className="flex items-center gap-2">
                              <ReasoningBudgetInput
                                key={`${row.role}:${selectedValue}`}
                                role={row.role}
                                budget={budget}
                                selectedValue={selectedValue}
                                commit={commitBudget}
                                ariaLabel={`${row.label} thinking budget (tokens)`}
                                inputClassName="h-7 w-[120px] rounded-control border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-ui font-semibold text-[var(--text-primary)] outline-none"
                                hintClassName="mono text-meta text-[var(--text-muted)]"
                              />
                              {selection.kind === "retained-unavailable" && (
                                <span className="mono text-meta text-[var(--status-amber)]">Retained {retainedLabel} is not a budget value for this model</span>
                              )}
                              {selection.kind !== "unset" && clearButton}
                              {(isSub ? subscriptionCatalogError : frontierCatalogError) && <span role="status" className="text-meta text-[var(--status-red)]">{isSub ? subscriptionCatalogError : frontierCatalogError}</span>}
                              {reasoningSelectionError && <span role="status" className="text-meta text-[var(--status-red)]">{reasoningSelectionError}</span>}
                            </div>
                          </Fragment>
                        );
                      }
                      if (selection.kind === "retained-unavailable") {
                        return (
                          <Fragment key={row.role}>
                            <span className="mono text-meta text-[var(--text-muted)]">{row.label} reasoning</span>
                            <div data-role-reasoning-effort={row.role} data-reasoning-capability="supported" className="flex items-center gap-2">
                              <span className="mono text-meta text-[var(--status-amber)]">Retained {retainedLabel} is not offered by this model</span>
                              {clearButton}
                              <Dropdown
                                value=""
                                placeholder="Choose a supported option"
                                triggerClassName="h-7 rounded-control px-2 text-ui"
                                onChange={(option) => {
                                  setReasoningSelectionError(null);
                                  void setReasoningEffort(row.role, option || null).catch((error) => setReasoningSelectionError(formatErrorMessage(error, "Could not save reasoning choice.")));
                                }}
                                options={[{ value: "", label: `Auto — ${reasoningAutoDescription(thisRoute)}` }, ...efforts.map((option) => ({ value: option, label: reasoningPickerOptionLabel(option, thisRoute) }))]}
                              />
                              {reasoningSelectionError && <span role="status" className="text-meta text-[var(--status-red)]">{reasoningSelectionError}</span>}
                            </div>
                          </Fragment>
                        );
                      }
                      const value = selection.kind === "selected" ? selection.value : "";
                      return (
                        <Fragment key={row.role}>
                          <span className="mono text-meta text-[var(--text-muted)]">{row.label} reasoning</span>
                          <div data-role-reasoning-effort={row.role} data-role-reasoning-value={value} data-reasoning-capability="supported" className="flex items-center gap-2">
                            <Dropdown
                              value={value}
                              placeholder="Not set"
                              triggerClassName="h-7 rounded-control px-2 text-ui"
                              onChange={(option) => {
                                setReasoningSelectionError(null);
                                void setReasoningEffort(row.role, option || null).catch((error) => setReasoningSelectionError(formatErrorMessage(error, "Could not save reasoning choice.")));
                              }}
                              options={[{ value: "", label: `Auto — ${reasoningAutoDescription(thisRoute)}` }, ...efforts.map((option) => ({ value: option, label: reasoningPickerOptionLabel(option, thisRoute) }))]}
                            />
                            {selection.kind === "selected" && clearButton}
                            {reasoningSelectionError && <span role="status" className="text-meta text-[var(--status-red)]">{reasoningSelectionError}</span>}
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
              <span className="ml-auto" />
                {selected.readOnly ? (
                  <span className="mono text-meta text-[var(--text-muted)]" title="Models linked from an additional folder cannot be deleted here">
                    Linked folder · read-only
                  </span>
                ) : (
                  <SmallButton tone="red" onClick={openDeleteModal} data-model-delete-button>
                    Delete
                  </SmallButton>
                )}
              <LlamaMonitorButton />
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
                  {lastLoadFailure && <LoadFailureNotice failure={lastLoadFailure} gpus={state?.hardware.gpus ?? []} />}
                  {(loading || (selectedModelLoaded && selectedLoadEvidence) || ["no_feasible_placement", "load_failed", "calibration_blocked", "calibration_failed"].includes(selectedLoadEvidence?.attempt?.status ?? "")) && (
                    <PlacementLoadStatus loading={loading} evidence={selectedLoadEvidence} elapsedSeconds={loadElapsedSeconds} />
                  )}
                </PanelCard>
                <PanelCard title="Models In Use">
                  {/* Each persistent runtime owner is actionable by its own
                      immutable session id. Focus is only a visual indicator. */}
                  {boundSessionActionError && (
                    <p role="alert" className="mb-2 text-meta text-[var(--status-red)]">{boundSessionActionError}</p>
                  )}
                  <LocalModelsSection
                    models={canonicalCatalog.models.filter(
                      (model) => model.kind === "local" && model.loadedServerIds.length > 0,
                    )}
                    localServers={state?.localServers ?? []}
                    sessionLabels={sessionLabels}
                    focusedSessionId={modelActionSessionId}
                    onSelect={(model: CanonicalModel) => { void selectModel(model.modelId); }}
                    onToggleFavorite={toggleModel}
                    pendingUnbindSessionId={pendingUnbindSessionId}
                    onOpenSession={onOpenSession ? (sessionId) => {
                      setBoundSessionActionError(null);
                      void onOpenSession(sessionId).catch((error) => {
                        setBoundSessionActionError(`Could not open ${sessionLabels[sessionId] ?? sessionId}: ${formatErrorMessage(error, "Unknown error")}`);
                      });
                    } : undefined}
                    onUnbind={(sessionId) => {
                      if (pendingUnbindSessionId) return;
                      setPendingUnbindSessionId(sessionId);
                      setBoundSessionActionError(null);
                      void (async () => {
                        try {
                          await useActiveModelStore.getState().unbind(sessionId);
                          invalidateSessionCatalog();
                          try {
                            await refresh(false);
                          } catch (error) {
                            setBoundSessionActionError(`Unbound ${sessionLabels[sessionId] ?? sessionId}, but couldn't refresh server ownership: ${formatErrorMessage(error, "Unknown error")}`);
                          }
                        } catch (error) {
                          setBoundSessionActionError(`Could not unbind ${sessionLabels[sessionId] ?? sessionId}: ${formatErrorMessage(error, "Unknown error")}`);
                        } finally {
                          setPendingUnbindSessionId(null);
                        }
                      })();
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
                            <LlamaMonitorButton serverId={server.serverId} />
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
                  <div className="max-w-sm">
                    <SelectRow
                      label="GPU Layers"
                      value={gpuLayersMode}
                      options={["manual", "auto", "adaptive", "adaptive_ram", "all"]}
                      labels={["Manual count", "Auto-fit", "Adaptive GPU Placement", "Adaptive GPU + RAM Placement", "All layers"]}
                      onChange={(value) => {
                        const mode = value as ModelProfile["gpuLayersMode"];
                        updateProfile({ gpuLayersMode: mode,
                          ...(!isAdaptivePlacement(mode) ? { contextMode: "custom" as const } : {}),
                          ...(mode === "adaptive_ram" ? { adaptiveRamOffload: true, adaptiveRamMode: effectiveAdaptiveRamMode(profile) === "off" ? "light" as const : effectiveAdaptiveRamMode(profile) }
                            : gpuLayersMode === "adaptive_ram" ? { adaptiveRamOffload: false, adaptiveRamMode: "off" as const } : {}) });
                      }}
                      dataKey="gpu-layers-mode"
                    />
                  </div>
                  <div className="mb-3 flex items-center justify-between">
                    <span data-offload-layers data-offload-mode={gpuLayersMode} className="mono text-meta text-[var(--text-secondary)]">
                      {actualAdaptiveLayers !== undefined ? `${actualAdaptiveLayers} / ${offloadMax} layers (adaptive + RAM)` : adaptivePlacement ? "adaptive / fit" : fittingPlacement ? "auto / fit" : `${offloadLayers} / ${offloadMax} layers`}
                    </span>
                    <span data-vram-projection={projectedVramMb} className="mono text-meta text-[var(--text-secondary)]">
                      {loading ? "live during load" : `projected ${formatMb(projectedVramMb)}`}
                    </span>
                  </div>
                  <div className="grid h-4 gap-0.5" style={{ gridTemplateColumns: `repeat(${offloadMax}, minmax(0, 1fr))` }}>
                    {Array.from({ length: offloadMax }).map((_, index) => (
                      <div key={index} className={index < displayedOffloadLayers ? "bg-[var(--accent-gold)]" : "bg-[rgba(255,255,255,0.06)]"} />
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
                    value={displayedOffloadLayers}
                    disabled={gpuLayersMode !== "manual"}
                    onChange={(event) => setOffloadLayers(Number(event.currentTarget.value))}
                    className="mt-3 w-full accent-[var(--accent-gold)]"
                  />
                  {fittingPlacement && (
                    <p className="mono m-0 pt-1 text-meta text-[var(--text-muted)]">
                      {adaptivePlacement ? "The first compatible load benchmarks GPU placements and saves the results. This may take considerably longer than standard fitting. Later loads reuse valid measurements; hardware, model, or inference setting changes may require recalibration. Unsupported adaptive configurations are rejected rather than silently switching placement modes." : "llama.cpp chooses the layer count within the VRAM target."}
                    </p>
                  )}
                  {(() => {
                    if (selectedResidentServer) return <div className="mono pt-1 text-meta"><RuntimePlacementDetails report={selectedResidentServer.runtimePlacement} /></div>;
                    const gpus = state?.hardware.gpus ?? [];
                    if (gpus.length === 0) return null;
                    if (fittingPlacement) {
                      return <span className="mono text-meta text-[var(--text-secondary)]">GPU placement · fit target</span>;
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
                    value={effectiveSplitMode(profile)}
                    options={["layer", "row", "tensor", "none"]}
                    labels={["Layer", "Row", "Tensor (experimental)", "None (single GPU)"]}
                    disabledOptions={disabledSplitModes(profile)}
                    onChange={(splitMode) => {
                      if (!adaptivePlacement) updateProfile({ splitMode: splitMode as ModelProfile["splitMode"] });
                    }}
                    dataKey="split-mode"
                  />
                  <SelectRow
                    label="Main GPU"
                    value={adaptivePlacement ? "adaptive" : String(profile.mainGpu ?? 0)}
                    options={adaptivePlacement ? ["adaptive"] : mainGpuOptions}
                    labels={adaptivePlacement ? ["Automatic (adaptive)"] : mainGpuLabels}
                    disabled={adaptivePlacement}
                    onChange={(mainGpu) => {
                      if (!adaptivePlacement) updateProfile({ mainGpu: normalizeOptionalInteger(Number(mainGpu), 0) });
                    }}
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
                {adaptivePlacement && <SelectRow label="Context selection" value={profile.contextMode ?? "custom"} options={["recommended", "custom"]} labels={["Recommended", "Custom"]} onChange={(value) => updateProfile({ contextMode: value as "recommended" | "custom" })} />}
                {profile.contextMode === "recommended" && adaptivePlacement ? (
                  <>
                    <RecommendedMinimumControl value={profile.recommendedMinContext} perSlot={resolvedKv.mode === "reserved"} onChange={(recommendedMinContext) => updateProfile({ recommendedMinContext })} />
                    <p data-recommended-context className="mono m-0 text-meta text-[var(--text-secondary)]">Selects a verified context at or above your minimum, without lowering your KV precision. {selectedResidentServer?.effectiveContext ? `Loaded context: ${selectedResidentServer.effectiveContext.toLocaleString()} tokens total.` : "Calculated when loading the model."}</p>
                  </>
                ) : <ContextWindowControl
                  value={resolvedKv.mode === "reserved" ? Number(resolvedKv.contextPerSlot) : resolvedKv.totalContext}
                  max={resolvedKv.mode === "reserved" ? Math.max(1, Math.floor(selected.contextLength / resolvedKv.parallel)) : selected.contextLength}
                  onChange={(context) => resolvedKv.mode === "reserved"
                    ? updateProfile({ contextPerSlot: context })
                    : updateProfile({ ctxSize: context })}
                  withheld={withheld}
                />}
                {(profile.contextMode !== "recommended" || !adaptivePlacement) && <p data-kv-context-summary className="mono m-0 text-meta text-[var(--text-muted)]">
                  {resolvedKv.mode === "reserved"
                    ? `Context per slot · ${resolvedKv.parallel} slots × ${resolvedKv.contextPerSlot?.toLocaleString()} tokens = ${resolvedKv.totalContext.toLocaleString()} total context`
                    : `Unified pool · ${resolvedKv.totalContext.toLocaleString()} total context shared dynamically`}
                </p>}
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
                <SelectRow
                  label="Pipeline parallelism"
                  value={profile.pipelineParallelism === null ? "auto" : profile.pipelineParallelism ? "enabled" : "disabled"}
                  options={["auto", "enabled", "disabled"]}
                  labels={["Auto", "Enabled", "Disabled"]}
                  onChange={(value) => updateProfile({ pipelineParallelism: value === "auto" ? null : value === "enabled" })}
                />
                {selected && (state?.lookupTableArchitectures?.includes(selected.architecture ?? "") || (profile.lookupTablePlacement ?? "auto") !== "auto") && (
                  <div className="flex flex-col gap-1.5" data-lookup-table-placement>
                    <SelectRow label="Engram / PLE lookup table" dataKey="lookup-table-placement"
                      value={profile.lookupTablePlacement ?? "auto"}
                      options={["auto", "ram", "ssd", "hybrid"]}
                      labels={["Auto (runtime policy)", "RAM (resident allocation)", "SSD (read on demand)", "Hybrid (bounded row caches)"]}
                      disabledOptions={state?.lookupTableArchitectures?.includes(selected.architecture ?? "") ? (state?.lookupTableHybridArchitectures?.includes(selected.architecture ?? "") ? [] : ["hybrid"]) : ["ram", "ssd", "hybrid"]}
                      disabled={loading}
                      onChange={(value) => updateProfile({ lookupTablePlacement: value as ModelProfile["lookupTablePlacement"] })} />
                    <p className="m-0 text-meta text-[var(--text-muted)]">Independent of model mmap and layer offload. SSD uses file-backed reads and the OS page cache; RAM allocates the full table in host memory.</p>
                    {profile.lookupTablePlacement === "hybrid" && <>
                      {(["lookupCacheRamMib", "lookupCacheGpuMib"] as const).map((key) => <label key={key} className="flex items-center justify-between gap-2 text-meta">
                        {key === "lookupCacheRamMib" ? "RAM cache payload (MiB)" : "GPU cache payload (MiB)"}
                        <input type="number" min={0} max={2147483647} step={1} value={profile[key] ?? 0} disabled={loading}
                          className="w-28 rounded border border-[var(--border)] bg-[var(--bg-base)] px-2 py-1"
                          onChange={(e) => { const n = Number(e.target.value); if (Number.isInteger(n) && n >= 0 && n <= 2147483647) updateProfile({ [key]: n }); }} />
                      </label>)}
                      <p className="m-0 text-meta text-[var(--text-muted)]">Zero disables a tier. The full table remains file-backed. GPU cache uses the first selected dedicated GPU; cache payloads and host indices are included in placement accounting.</p>
                      {!(profile.lookupCacheRamMib || profile.lookupCacheGpuMib) && <p className="m-0 text-meta text-[var(--status-red)]">Set at least one positive cache budget before loading.</p>}
                      {!state?.lookupTableHybridArchitectures?.includes(selected.architecture ?? "") && <p className="m-0 text-meta text-[var(--status-red)]">Hybrid lookup is not qualified for this architecture in the installed runtime.</p>}
                    </>}
                    {!state?.lookupTableArchitectures?.includes(selected.architecture ?? "") && <p className="m-0 text-meta text-[var(--status-red)]">This runtime does not advertise independent lookup placement for this architecture. Select Auto or install a compatible runtime.</p>}
                  </div>
                )}
                {adaptivePlacement ? <p className="mono m-0 text-meta text-[var(--text-muted)]">Adaptive placement benchmarks GPU layer distribution in Layer mode only. Split Mode is not changed automatically. The pipeline control above is the requested setting; the loaded runtime report shows what took effect. Your manual GPU ratio is preserved.</p> : <TensorSplitControls value={tensorSplit} onChange={setTensorSplitText} />}
                <div className="my-1 h-px bg-[rgba(231,229,224,0.09)]" />
                <CollapsibleRow label="Advanced Settings" open={advancedOpen} onToggle={() => setAdvancedOpen((open) => !open)} />
                {advancedOpen && (
                  <div data-advanced-settings-panel className="grid grid-cols-2 gap-5 pt-1">
                    <div className="flex flex-col gap-3">
                      <SectionLabel>Performance</SectionLabel>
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
                      <FieldNumber
                        label="MoE CPU Expert Layers"
                        value={Number(profile.nCpuMoe ?? 0)}
                        min={0}
                        max={4096}
                        step={1}
                        onChange={(nCpuMoe) => updateProfile({ nCpuMoe: normalizeOptionalInteger(nCpuMoe, 0) })}
                      />
                      <FieldNumber
                        label="MoE Expert GPU Cache (MiB)"
                        value={Number(profile.moeCacheMib ?? 0)}
                        min={0}
                        max={65536}
                        step={128}
                        onChange={(moeCacheMib) => updateProfile({ moeCacheMib: normalizeOptionalInteger(moeCacheMib, 0) })}
                      />
                      {Number(profile.moeCacheMib ?? 0) > 0 && Number(profile.nCpuMoe ?? 0) === 0 && (
                        <div className="text-meta text-[var(--text-secondary)]">
                          The GPU expert cache needs CPU-resident experts. Set MoE CPU Expert Layers above zero;
                          otherwise llama.cpp may disable the cache.
                        </div>
                      )}
                      {Boolean(profile.moeCacheProfile || profile.moeCacheSlots || profile.moeCacheMultiGpu) && (
                        <div className="text-meta text-[var(--text-secondary)]">
                          Previous MoE routing-profile settings are retained in this profile but are no longer used.
                          Set a cache size in MiB to use the updated llama.cpp expert cache.
                        </div>
                      )}
                      <ToggleRow label="Asynchronous CPU Scheduling (pre-v1.0 only)" checked={Boolean(profile.schedAsyncCpu)} onChange={(schedAsyncCpu) => updateProfile({ schedAsyncCpu })} />
                      {Boolean(profile.schedAsyncCpu) && (
                        <div className="text-meta text-[var(--text-secondary)]">
                          llama.cpp v1.0.0 removed this flag. The saved setting applies only to older patched runtimes.
                        </div>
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
                      {adaptivePlacement && <SelectRow label={gpuLayersMode === "adaptive_ram" ? "RAM offload policy" : "Offload to RAM"} value={effectiveAdaptiveRamMode(profile)} options={gpuLayersMode === "adaptive_ram" ? RAM_OFFLOAD_POLICIES : ["off", ...RAM_OFFLOAD_POLICIES]} labels={gpuLayersMode === "adaptive_ram" ? RAM_OFFLOAD_LABELS : ["Full GPU", ...RAM_OFFLOAD_LABELS]} onChange={(value) => updateProfile({ adaptiveRamOffload: value !== "off", adaptiveRamMode: value as ModelProfile["adaptiveRamMode"] })} />}
                      {gpuLayersMode === "adaptive_ram" && <p className="mono m-0 text-meta text-[var(--text-muted)]">Start with partial GPU / RAM placement using the selected offload policy. No full-GPU calibration or failure prerequisite. Uses the same policies as placement recovery.</p>}
                      {!adaptivePlacement && <FieldNumber label="Fit Target (MiB)" value={Number(profile.fitTarget ?? 0)} min={0} max={65536} step={128} onChange={(fitTarget) => updateProfile({ fitTarget: normalizeOptionalInteger(fitTarget, 0) })} />}
                      <ToggleRow label="Prompt Cache" checked={Boolean(profile.cachePrompt ?? true)} onChange={(cachePrompt) => updateProfile({ cachePrompt })} />
                      <FieldNumber label="Cache Reuse Min Chunk" value={Number(profile.cacheReuse ?? 0)} min={0} max={8192} step={16} onChange={(cacheReuse) => updateProfile({ cacheReuse: normalizeOptionalInteger(cacheReuse, 0) })} />
                      <FieldNumber label="Cache RAM (MiB)" value={Number(profile.cacheRam ?? 8192)} min={-1} max={1048576} step={256} onChange={(cacheRam) => updateProfile({ cacheRam: normalizeOptionalInteger(cacheRam, -1) })} />
                      <ToggleRow label="mmap" checked={Boolean(profile.mmap ?? false)} onChange={(mmap) => updateProfile({ mmap })} />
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
                <LocalContinuityProtection
                  keepFullToolTranscript={generationParams.keepFullToolTranscript === true}
                  periodicSynthesis={generationParams.localPeriodicSynthesis !== false}
                  contextCadenceEnabled={generationParams.localPeriodicContextEnabled !== false}
                  contextCadencePercent={generationParams.localPeriodicContextPercent ?? 25}
                  toolCallCadenceEnabled={generationParams.localPeriodicToolCallsEnabled !== false}
                  toolCallCadence={generationParams.localPeriodicToolCalls ?? 24}
                  toolCallCompaction={generationParams.toolCallCompaction === true}
                  onChange={(patch) => updateGenerationParams(patch)}
                />
              </PanelCard>
            </div>
          </>
        ) : (
          !selectedFrontierModelId && (state ? (
            <LocalModelOnboarding
              onDownloadModel={() => useModelControlStore.getState().setActiveTab("Explorer")}
              onChooseFolder={() => void chooseModelFolder()}
              onInstallRuntime={() => window.dispatchEvent(new CustomEvent(MODEL_CONTROL_TAB_EVENT, {
                detail: { tab: "Integrations", integrationSection: "local-runtime" },
              }))}
              onOpenStorage={() => setStorageModalOpen(true)}
              importing={addingModelFolder}
              error={addModelFolderError}
            />
          ) : (
            <p role="status" className="p-6 text-ui text-[var(--text-secondary)]">Scanning local model directories…</p>
          ))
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
        const label = `${row.gpu.name} · ${formatMb(row.liveUsedMb)} live + ${formatMb(row.estimatedAdditionalMb)} selected est${row.estimateUpdating ? " (updating)" : ""}`;
        const value = `${formatMb(cumulativeMb)} / ${formatMb(row.displayTotalMb)}`;
        return (
          <Meter
            key={row.gpu.index}
            label={label}
            value={value}
            pct={row.pct}
            tone={row.overCapacity ? "red" : row.estimateUpdating ? "muted" : row.reserveInsufficient ? "amber" : "gold"}
          />
        );
      })}
      <p className="mono m-0 pt-1 text-meta text-[var(--text-muted)]">
        {copy.note}
      </p>
    </>
  );
}

function LoadFailureNotice({
  failure,
  gpus,
}: {
  failure: ModelLoadFailure;
  gpus: ModelGpuInfo[];
}) {
  const failedGpu = failure.failedGpuIndex == null
    ? null
    : failure.gpusAtStart.find((gpu) => gpu.index === failure.failedGpuIndex);
  const gpuName = failure.failedGpuIndex == null
    ? "a GPU"
    : gpus.find((gpu) => gpu.index === failure.failedGpuIndex)?.name ?? `GPU ${failure.failedGpuIndex}`;
  return (
    <div
      className="rounded-panel border border-[rgba(255,90,90,0.32)] bg-[rgba(255,90,90,0.08)] px-3 py-2 text-meta text-[var(--status-red)]"
      data-last-load-failure={failure.failedGpuIndex ?? "unknown"}
      role="alert"
      title={failure.message}
    >
      Last load for this exact profile ran out of GPU memory on {gpuName}
      {failure.requestedAllocationMiB != null && failedGpu
        ? `: ${formatMb(failedGpu.freeVramMiB)} was free before launch; a ${formatMb(failure.requestedAllocationMiB)} allocation failed during startup.`
        : "."}
      {" "}The failure stays visible until this profile loads successfully.
    </div>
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
  const generationParams = frontierStore((store) => store.generationParams);
  const updateGenerationParams = frontierStore((store) => store.updateGenerationParams);
  const loadGenerationParamsFromDisk = frontierStore((store) => store.loadGenerationParamsFromDisk);
  const providers = useFrontierStore((state) => state.providers);
  const refresh = useFrontierStore((state) => state.refresh);
  const isLoading = useFrontierStore((state) => state.isLoading);
  const isRefreshing = useFrontierStore((state) => state.isRefreshing);
  const error = useFrontierStore((state) => state.error);
  const statusMessage = useFrontierStore((state) => state.statusMessage);
  const { refresh: refreshSubscription, refreshModels: refreshSubscriptionModels, error: subscriptionError, statusMessage: subscriptionStatusMessage } = useSubscription();
  const bannerMessage = error ?? subscriptionError ?? statusMessage ?? subscriptionStatusMessage;
  // Which hand-authored form is open: a new profile ("custom" with no id), an
  // existing profile, or the manual rows overlaying one built-in's catalog.
  const [providerEditor, setProviderEditor] = useState<{ mode: "custom" | "models"; providerId: string | null } | null>(null);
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
    void loadGenerationParamsFromDisk();
  }, [loadGenerationParamsFromDisk, refresh, refreshSubscription, refreshSubscriptionModels]);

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
      className="grid min-h-0 flex-1 grid-cols-[minmax(320px,min(560px,40vw))_minmax(0,1fr)] overflow-hidden"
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
              const actionSessionId = await ensureFocusedModelActionSessionId(frontierStore);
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
      {providerEditor
        ? (() => {
            const editing = providerEditor.providerId
              ? providers.find((provider) => provider.id === providerEditor.providerId) ?? null
              : null;
            // A card that vanished mid-edit (deleted elsewhere) closes the form
            // rather than showing a blank one pointed at nothing.
            if (providerEditor.mode === "models" && !editing) return null;
            return (
              <CustomProviderEditor
                key={`${providerEditor.mode}:${providerEditor.providerId ?? "new"}`}
                card={editing}
                mode={providerEditor.mode}
                onClose={() => setProviderEditor(null)}
              />
            );
          })()
        : null}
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
                providerId={selectedModel.providerId}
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
                { key: "api-key", label: "API Keys", cards: providers.filter((p) => p.kind !== "subscription" && p.source !== "custom") },
                { key: "custom", label: "Custom Providers", cards: providers.filter((p) => p.source === "custom") },
              ]
                // The custom group renders even when empty: it owns the form
                // front door, which must exist before the first profile does.
                .filter((group) => group.cards.length > 0 || group.key === "custom")
                .map((group) => (
                  <div key={group.key} className="flex min-w-0 flex-col gap-3" data-frontier-group={group.key}>
                    <div className="mono mt-1 flex items-center gap-2 text-label font-semibold uppercase tracking-[2px] text-[var(--mode-accent)] opacity-70 first:mt-0">
                      {group.label}
                    </div>
                    {group.cards.map((provider) => (
                      <ProviderCard
                        key={provider.id}
                        provider={provider}
                        onConfigure={(mode) => setProviderEditor({ mode, providerId: provider.id })}
                      />
                    ))}
                    {group.key === "custom" ? (
                      <AddCustomProviderRow onClick={() => setProviderEditor({ mode: "custom", providerId: null })} />
                    ) : null}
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
          <div className="mt-[30px] flex min-w-0 flex-col gap-3 self-start">
            <PanelCard title="Continuity Protection">
              <FrontierContinuityProtection
                keepFullToolTranscript={generationParams.frontierKeepFullToolTranscript === true}
                periodicSynthesis={generationParams.frontierPeriodicSynthesis !== false}
                toolCallCompaction={generationParams.frontierToolCallCompaction !== false}
                onChange={(patch) => updateGenerationParams(patch)}
              />
            </PanelCard>
            <div className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3" data-frontier-key-storage="keyring">
              <div className="flex items-center gap-2">
                <ShieldCheck size={13} className="text-[var(--mode-accent)]" />
                <span className="text-body font-semibold text-[var(--text-primary)]">Key Storage</span>
              </div>
              <p className="m-0 mt-2 text-ui leading-5 text-[var(--text-secondary)]">Provider credentials are surfaced here only as connection state.</p>
            </div>
          </div>
        </div>
      </section>
    </div>
  );
}

export type ModelControlIntegrationSectionId =
  | "web-search"
  | "local-runtime"
  | "model-repositories"
  | "mcp-servers"
  | "extensions"
  | "messaging-bridges"
  | "voice-stt"
  | "voice-tts"
  | "language-server-protocol";

type IntegrationSectionId = ModelControlIntegrationSectionId;

export const MODEL_CONTROL_TAB_EVENT = "codedweller:model-control-tab";

export type ModelControlNavigationRequest = ModelControlTab | {
  tab: "Integrations";
  integrationSection: ModelControlIntegrationSectionId;
};

const INTEGRATION_SECTIONS = [
  {
    id: "web-search",
    label: "Web Search",
    description: "Search providers and their API or local dependency setup.",
    icon: Search,
  },
  {
    id: "local-runtime",
    label: "Local Runtime & Engines",
    description: "Local inference runtime, hardware build, and external-program execution capacity.",
    icon: Cpu,
  },
  {
    id: "model-repositories",
    label: "Model Repositories",
    description: "Connect accounts for authenticated model downloads.",
    icon: Database,
  },
  {
    id: "mcp-servers",
    label: "MCP Servers",
    description: "Tool servers exposed to models through MCP.",
    icon: Power,
  },
  {
    id: "extensions",
    label: "Extensions & Plugins",
    description: "Inspect, install, activate, verify, update, and remove plugin packages.",
    icon: Puzzle,
  },
  {
    id: "messaging-bridges",
    label: "Messaging Bridges",
    description: "Continue a Code Dweller conversation from your messaging app.",
    icon: MessageCircle,
  },
  {
    id: "voice-stt",
    label: "Voice Engines · Speech to Text",
    description: "Speech recognition engines and transcript behavior.",
    icon: Mic,
  },
  {
    id: "voice-tts",
    label: "Voice Engines · Text to Speech",
    description: "Speech synthesis engines, voices, and read-aloud behavior.",
    icon: Volume2,
  },
  {
    id: "language-server-protocol",
    label: "Language Server Protocol",
    description: "Install and manage language tools for Flint LSP.",
    icon: Code2,
  },
] as const satisfies ReadonlyArray<{
  id: IntegrationSectionId;
  label: string;
  description: string;
  icon: typeof Search;
}>;

function isIntegrationSectionId(value: unknown): value is IntegrationSectionId {
  return typeof value === "string" && INTEGRATION_SECTIONS.some((section) => section.id === value);
}

export function IntegrationSectionContent({
  activeSection,
  sessionStore,
}: {
  activeSection: IntegrationSectionId;
  sessionStore: ChatHistoryStoreHook;
}) {
  if (activeSection === "model-repositories") return <HuggingFaceIntegration />;
  if (activeSection === "extensions") {
    return (
      <div className="h-full min-h-0 max-w-[1200px]" data-extensions-management-section>
        <ChatHistoryStoreProvider store={sessionStore}>
          <ExtensionsPanel />
        </ChatHistoryStoreProvider>
      </div>
    );
  }
  return null;
}

const KOKORO_VOICE_LABELS: Record<string, string> = {
  "kokoro-0": "0 · Alloy (US F)",
  "kokoro-1": "1 · Aoede (US F)",
  "kokoro-2": "2 · Bella (US F)",
  "kokoro-3": "3 · Heart (US F)",
  "kokoro-4": "4 · Jessica (US F)",
  "kokoro-5": "5 · Kore (US F)",
  "kokoro-6": "6 · Nicole (US F)",
  "kokoro-7": "7 · Nova (US F)",
  "kokoro-8": "8 · River (US F)",
  "kokoro-9": "9 · Sarah (US F)",
  "kokoro-10": "10 · Sky (US F)",
  "kokoro-11": "11 · Adam (US M)",
  "kokoro-12": "12 · Echo (US M)",
  "kokoro-13": "13 · Eric (US M)",
  "kokoro-14": "14 · Fenrir (US M)",
  "kokoro-15": "15 · Liam (US M)",
  "kokoro-16": "16 · Michael (US M)",
  "kokoro-17": "17 · Onyx (US M)",
  "kokoro-18": "18 · Puck (US M)",
  "kokoro-19": "19 · Santa (US M)",
  "kokoro-20": "20 · Alice (UK F)",
  "kokoro-21": "21 · Emma (UK F)",
  "kokoro-22": "22 · Isabella (UK F)",
  "kokoro-23": "23 · Lily (UK F)",
  "kokoro-24": "24 · Daniel (UK M)",
  "kokoro-25": "25 · Fable (UK M)",
  "kokoro-26": "26 · George (UK M)",
  "kokoro-27": "27 · Lewis (UK M)",
  "kokoro-28": "28 · Dora (ES F)",
  "kokoro-29": "29 · Alex (ES M)",
  "kokoro-30": "30 · Siwis (FR F)",
  "kokoro-31": "31 · Alpha (HI F)",
  "kokoro-32": "32 · Beta (HI F)",
  "kokoro-33": "33 · Omega (HI M)",
  "kokoro-34": "34 · Psi (HI M)",
  "kokoro-35": "35 · Sara (IT F)",
  "kokoro-36": "36 · Nicola (IT M)",
  "kokoro-37": "37 · Alpha (JA F)",
  "kokoro-38": "38 · Gongitsune (JA F)",
  "kokoro-39": "39 · Nezumi (JA F)",
  "kokoro-40": "40 · Tebukuro (JA F)",
  "kokoro-41": "41 · Kumo (JA M)",
  "kokoro-42": "42 · Dora (PT F)",
  "kokoro-43": "43 · Alex (PT M)",
  "kokoro-44": "44 · Santa (PT M)",
  "kokoro-45": "45 · Xiaobei (ZH F)",
  "kokoro-46": "46 · Xiaoni (ZH F)",
  "kokoro-47": "47 · Xiaoxiao (ZH F)",
  "kokoro-48": "48 · Xiaoyi (ZH F)",
  "kokoro-49": "49 · Yunjian (ZH M)",
  "kokoro-50": "50 · Yunxi (ZH M)",
  "kokoro-51": "51 · Yunxia (ZH M)",
  "kokoro-52": "52 · Yunyang (ZH M)",
};

function kokoroVoiceLabel(voice: string): string {
  return KOKORO_VOICE_LABELS[voice] ?? voice;
}

function fileBaseName(path?: string | null): string {
  if (!path) return "";
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

function IntegrationSettingRow({
  label,
  description,
  children,
}: {
  label: ReactNode;
  description?: ReactNode;
  children: ReactNode;
}) {
  return (
    <div className="flex min-h-[58px] items-center gap-4 border-b border-[rgba(255,255,255,0.05)] px-1 py-3 last:border-b-0">
      <div className="min-w-0 flex-1">
        <div className="text-body font-semibold text-[var(--text-primary)]">{label}</div>
        {description && <div className="mt-1 text-ui leading-5 text-[var(--text-muted)]">{description}</div>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

function IntegrationToggle({
  label,
  checked,
  onChange,
  dataKey,
}: {
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
  dataKey: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-label={label}
      aria-checked={checked}
      data-integration-toggle={dataKey}
      data-active={checked}
      onClick={() => onChange(!checked)}
      className="relative h-[22px] w-[38px] rounded-full border border-[var(--border)] transition"
      style={{ background: checked ? "var(--mode-accent)" : "rgba(255,255,255,0.08)" }}
    >
      <span
        className="absolute top-[3px] h-[14px] w-[14px] rounded-full bg-[var(--bg-base)] transition"
        style={{ left: checked ? 19 : 4 }}
      />
    </button>
  );
}

function executionCapacityErrorMessage(error: unknown): string {
  return formatErrorMessage(error, "Execution capacity update failed.");
}

function ExecutionCapacityIntegrationsCard() {
  const [status, setStatus] = useState<ExecutionCapacityStatus | null>(null);
  const [selectedMode, setSelectedMode] = useState<ExecutionCapacityMode>("default");
  const [customHost, setCustomHost] = useState("");
  const [customProject, setCustomProject] = useState("");
  const [recommendation, setRecommendation] = useState<ExecutionCapacityRecommendation | null>(null);
  const [busy, setBusy] = useState<"load" | "save" | "calibrate" | null>("load");
  const [error, setError] = useState<string | null>(null);

  const adoptStatus = useCallback((next: ExecutionCapacityStatus, followMode = true) => {
    setStatus(next);
    if (followMode) setSelectedMode(next.mode);
    setCustomHost(String(next.effectivePerHost));
    setCustomProject(String(next.effectivePerProject));
    if (next.pendingRecommendation) setRecommendation(next.pendingRecommendation);
  }, []);

  useEffect(() => {
    let cancelled = false;
    setBusy("load");
    void executionCapacityGet()
      .then((next) => {
        if (cancelled) return;
        adoptStatus(next);
        setError(null);
      })
      .catch((cause) => {
        if (!cancelled) setError(executionCapacityErrorMessage(cause));
      })
      .finally(() => {
        if (!cancelled) setBusy(null);
      });
    return () => {
      cancelled = true;
    };
  }, [adoptStatus]);

  const chooseMode = async (mode: ExecutionCapacityMode) => {
    setSelectedMode(mode);
    setError(null);
    if (mode !== "default") {
      if (mode === "auto") setRecommendation(status?.pendingRecommendation ?? recommendation);
      return;
    }
    setBusy("save");
    try {
      adoptStatus(await executionCapacityUseDefault());
    } catch (cause) {
      setError(executionCapacityErrorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const applyCustom = async () => {
    const validated = validateExecutionCapacityCustom(customHost, customProject);
    if (!validated.ok) {
      setError(validated.error);
      return;
    }
    setBusy("save");
    setError(null);
    try {
      adoptStatus(await executionCapacityUseCustom(validated.perHost, validated.perProject));
    } catch (cause) {
      setError(executionCapacityErrorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const runCalibration = async () => {
    setBusy("calibrate");
    setError(null);
    try {
      const next = await executionCapacityCalibrate();
      setRecommendation(next);
      adoptStatus(await executionCapacityGet(), false);
      setSelectedMode("auto");
    } catch (cause) {
      setError(executionCapacityErrorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const applyAuto = async () => {
    setBusy("save");
    setError(null);
    try {
      adoptStatus(await executionCapacityApplyAuto());
      setSelectedMode("auto");
    } catch (cause) {
      setError(executionCapacityErrorMessage(cause));
    } finally {
      setBusy(null);
    }
  };

  const activeMode = status?.mode ?? "default";
  const recommendationIsApplied = executionCapacityRecommendationIsApplied(status, recommendation);
  const activeModeLabel = activeMode === "default"
    ? "Default (CPU-based)"
    : activeMode === "custom" ? "Custom" : "Benchmark recommendation";

  return (
    <div className="mt-5" data-execution-capacity-integrations>
      <SectionLabel>Parallel Command Limits</SectionLabel>
      <p className="mt-2 mb-0 text-ui leading-5 text-[var(--text-secondary)]">
        Choose how many external commands Code Dweller can run at once. Extra commands wait for a free slot.
        These limits do not control agents, AI models, or managed services.
      </p>
      <div className="mt-3 rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.45)] px-3">
        <IntegrationSettingRow
          label="How limits are chosen"
          description={
            status
              ? `Active: ${activeModeLabel}. ${describeExecutionCapacityLimits(status.effectivePerHost, status.effectivePerProject)}`
              : "Loading current command limits."
          }
        >
          <select
            aria-label="Execution capacity mode"
            value={selectedMode}
            disabled={busy != null}
            onChange={(event) => void chooseMode(event.target.value as ExecutionCapacityMode)}
            className="mono rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.5)] px-2 py-1 text-label text-[var(--text-primary)] disabled:opacity-50"
          >
            <option value="default">Default (CPU-based)</option>
            <option value="custom">Custom limits</option>
            <option value="auto">Auto (benchmark)</option>
          </select>
        </IntegrationSettingRow>

        {selectedMode === "default" && status && (
          <IntegrationSettingRow
            label="Default limits"
            description={`Uses half this PC's ${status.logicalProcessors} logical CPU thread${status.logicalProcessors === 1 ? "" : "s"}, rounded up. This is a starting estimate, not a performance test.`}
          >
            <div className="text-right text-label text-[var(--text-primary)]">
              {status.defaultPerHost} total · {status.defaultPerProject} per project
            </div>
          </IntegrationSettingRow>
        )}

        {selectedMode === "custom" && (
          <IntegrationSettingRow
            label="Custom limits"
            description="Set the maximum running commands across Code Dweller and within one project. The per-project limit cannot exceed the total."
          >
            <div className="flex flex-wrap items-center justify-end gap-2">
              <label className="mono flex items-center gap-1.5 text-label text-[var(--text-secondary)]">
                Total
                <input
                  aria-label="Maximum simultaneous commands across Code Dweller"
                  inputMode="numeric"
                  type="number"
                  min={1}
                  step={1}
                  value={customHost}
                  disabled={busy != null}
                  onChange={(event) => setCustomHost(event.target.value)}
                  className="w-20 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.5)] px-2 py-1 text-right text-[var(--text-primary)]"
                />
              </label>
              <label className="mono flex items-center gap-1.5 text-label text-[var(--text-secondary)]">
                Per project
                <input
                  aria-label="Maximum simultaneous commands per project"
                  inputMode="numeric"
                  type="number"
                  min={1}
                  step={1}
                  value={customProject}
                  disabled={busy != null}
                  onChange={(event) => setCustomProject(event.target.value)}
                  className="w-20 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.5)] px-2 py-1 text-right text-[var(--text-primary)]"
                />
              </label>
              <SmallButton tone="accent" disabled={busy != null} onClick={() => void applyCustom()}>
                Apply
              </SmallButton>
            </div>
          </IntegrationSettingRow>
        )}

        {selectedMode === "auto" && (
          <IntegrationSettingRow
            label="Benchmark recommendation"
            description="Runs a short test on this PC and suggests command limits. Review the result and click Apply to use it; limits do not change continuously."
          >
            <div className="flex max-w-[520px] flex-col items-end gap-2 text-right">
              {busy === "calibrate" ? (
                <span className="text-label text-[var(--text-secondary)]">Running quick benchmark…</span>
              ) : recommendation ? (
                <>
                  <span className="text-label text-[var(--text-primary)]">
                    Recommended: {recommendation.perHost} total · {recommendation.perProject} per project
                  </span>
                  <div className="flex gap-2">
                    <SmallButton
                      tone="accent"
                      disabled={recommendationIsApplied || busy != null}
                      onClick={() => void applyAuto()}
                    >
                      {recommendationIsApplied ? "Applied" : "Apply"}
                    </SmallButton>
                    <SmallButton tone="muted" disabled={busy != null} onClick={() => void runCalibration()}>
                      Re-run
                    </SmallButton>
                  </div>
                </>
              ) : status?.mode === "auto" ? (
                <>
                  <span className="text-label text-[var(--text-primary)]">
                    Active: {status.effectivePerHost} total · {status.effectivePerProject} per project
                  </span>
                  <SmallButton tone="muted" disabled={busy != null} onClick={() => void runCalibration()}>
                    Re-run
                  </SmallButton>
                </>
              ) : (
                <SmallButton tone="accent" disabled={busy != null} onClick={() => void runCalibration()}>
                  Run quick benchmark
                </SmallButton>
              )}
              {status?.hardwareChanged && (
                <span className="text-label text-[var(--status-amber)]">This PC's hardware has changed since the last benchmark. Run it again for updated limits.</span>
              )}
            </div>
          </IntegrationSettingRow>
        )}

        {error && <div className="px-1 py-3 text-ui font-semibold text-[var(--status-red)]">{error}</div>}
      </div>
    </div>
  );
}

function MessagingBridgeCards({
  bridges,
  busyBridge,
  depAttributions,
  allowlistDrafts,
  allowlistNameDrafts,
  onAllowlistDraftChange,
  onAllowlistNameDraftChange,
  onAddAllowlist,
  onRemoveAllowlist,
  onSetAllowlistName,
  onAction,
  onSetPolicy,
  onRespondPairing,
}: {
  bridges: MessagingBridge[];
  busyBridge: MessagingBridgeId | null;
  depAttributions: DepAttribution[];
  allowlistDrafts: Record<MessagingBridgeId, string>;
  allowlistNameDrafts: Record<MessagingBridgeId, string>;
  onAllowlistDraftChange: (bridge: MessagingBridgeId, value: string) => void;
  onAllowlistNameDraftChange: (bridge: MessagingBridgeId, value: string) => void;
  onAddAllowlist: (bridge: MessagingBridgeId) => void;
  onRemoveAllowlist: (bridge: MessagingBridgeId, account: string) => void;
  onSetAllowlistName: (bridge: MessagingBridgeId, account: string, name: string) => Promise<void>;
  onAction: (bridge: MessagingBridge) => void;
  onSetPolicy: (bridge: MessagingBridgeId, policy: "allowlist" | "pairing") => void;
  onRespondPairing: (bridge: MessagingBridgeId, code: string, approve: boolean) => void;
}) {
  const bridgeInstall = useDependencyInstall("messaging-bridge");

  return (
    <>
      {bridges.map((bridge) => (
        <MessagingBridgeCard
          key={bridge.id}
          bridge={bridge}
          busy={busyBridge === bridge.id}
          installed={bridgeInstall.installed}
          installing={bridgeInstall.installing}
          attribution={depAttributions.find((entry) => entry.name === BRIDGE_LIBRARY[bridge.id])}
          allowlistDraft={allowlistDrafts[bridge.id]}
          allowlistNameDraft={allowlistNameDrafts[bridge.id]}
          onAllowlistDraftChange={(value) => onAllowlistDraftChange(bridge.id, value)}
          onAllowlistNameDraftChange={(value) => onAllowlistNameDraftChange(bridge.id, value)}
          onAddAllowlist={() => onAddAllowlist(bridge.id)}
          onRemoveAllowlist={(account) => onRemoveAllowlist(bridge.id, account)}
          onSetAllowlistName={(account, name) => onSetAllowlistName(bridge.id, account, name)}
          onAction={() => onAction(bridge)}
          onSetPolicy={(policy) => onSetPolicy(bridge.id, policy)}
          onRespondPairing={(code, approve) => onRespondPairing(bridge.id, code, approve)}
        />
      ))}
    </>
  );
}

function IntegrationsPanel({
  sessionStore,
  requestedSection,
  onSectionOpened,
}: {
  sessionStore: ChatHistoryStoreHook;
  requestedSection: IntegrationSectionId | null;
  onSectionOpened: () => void;
}) {
  const [activeSection, setActiveSection] = useState<IntegrationSectionId>("web-search");
  useEffect(() => {
    if (!requestedSection) return;
    setActiveSection(requestedSection);
    onSectionOpened();
  }, [requestedSection, onSectionOpened]);
  const {
    state: ttsState,
    providers,
    sttProviders,
    ttsProviders,
    installProgress,
    lastVoiceCheck,
    refresh: refreshTts,
    setSystemVoice,
    setSttAutoSend,
    setVoice,
    selectEngine,
    connectCloud,
    disconnectCloud,
    importVoiceReference,
    preview,
    statusMessage: ttsStatusMessage,
    error: ttsError,
    isLoading: ttsLoading,
    isRefreshing: ttsRefreshing,
  } = useTts();
  const autoReadAloud = useTtsPlaybackStore((store) => store.autoReadAloud);
  const setAutoReadAloud = useTtsPlaybackStore((store) => store.setAutoReadAloud);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName)?.trim() || "the agent";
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
  const addMessagingAllowlistAccount = useMessagingStore((store) => store.addAllowlistAccount);
  const removeMessagingAllowlistAccount = useMessagingStore((store) => store.removeAllowlistAccount);
  const setMessagingAllowlistName = useMessagingStore((store) => store.setAllowlistName);
  const setConversationalVoice = useMessagingStore((store) => store.setConversationalVoice);
  const conversationalVoiceReplies = useMessagingStore((store) => store.state?.conversationalVoiceReplies ?? true);
  const [bridgeTokenModal, setBridgeTokenModal] = useState<MessagingBridgeId | null>(null);
  const [bridgeToken, setBridgeToken] = useState("");
  const [bridgeBusy, setBridgeBusy] = useState<MessagingBridgeId | null>(null);
  const [bridgeError, setBridgeError] = useState<string | null>(null);
  const [bridgeAllowlistDrafts, setBridgeAllowlistDrafts] = useState<Record<MessagingBridgeId, string>>({
    whatsapp: "",
    telegram: "",
    discord: "",
  });
  const [bridgeAllowlistNameDrafts, setBridgeAllowlistNameDrafts] = useState<Record<MessagingBridgeId, string>>({
    whatsapp: "",
    telegram: "",
    discord: "",
  });
  const [tavilyState, setTavilyState] = useState<TavilyIntegrationState | null>(null);
  const [tavilyLoading, setTavilyLoading] = useState(false);
  const [tavilyApiKey, setTavilyApiKey] = useState("");
  const [tavilyModalOpen, setTavilyModalOpen] = useState(false);
  const [tavilyBusy, setTavilyBusy] = useState(false);
  const [tavilyError, setTavilyError] = useState<string | null>(null);
  const [braveState, setBraveState] = useState<WebSearchIntegrationState | null>(null);
  const [braveApiKey, setBraveApiKey] = useState("");
  const [braveModalOpen, setBraveModalOpen] = useState(false);
  const [webSearchBusy, setWebSearchBusy] = useState<string | null>(null);
  const [webSearchError, setWebSearchError] = useState<string | null>(null);
  const [depAttributions, setDepAttributions] = useState<DepAttribution[]>([]);

  useEffect(() => {
    let cancelled = false;

    if (activeSection === "web-search") {
      setTavilyLoading(true);
      void getTavilyState()
        .then((state) => {
          if (cancelled) return;
          setTavilyState(state);
          setTavilyError(null);
        })
        .catch((error) => {
          if (!cancelled) setTavilyError(formatErrorMessage(error, "Failed to load Tavily state."));
        })
        .finally(() => {
          if (!cancelled) setTavilyLoading(false);
        });
      void getBraveState()
        .then((brave) => {
          if (cancelled) return;
          setBraveState(brave);
          setWebSearchError(null);
        })
        .catch((error) => {
          if (!cancelled) setWebSearchError(formatErrorMessage(error, "Failed to load web search integrations."));
        });
    }

    if (activeSection === "messaging-bridges") {
      void refreshMessaging().catch(() => undefined);
    }

    if (activeSection === "voice-stt" || activeSection === "voice-tts") {
      void refreshTts().catch(() => undefined);
    }

    if (
      activeSection === "local-runtime" ||
      activeSection === "messaging-bridges" ||
      activeSection === "voice-stt" ||
      activeSection === "voice-tts"
    ) {
      void dependencyAttributions()
        .then((entries) => {
          if (!cancelled) setDepAttributions(entries);
        })
        .catch(() => undefined);
    }

    return () => {
      cancelled = true;
    };
  }, [activeSection, refreshMessaging, refreshTts]);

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

  const handleMessagingAllowlistAdd = async (bridge: MessagingBridgeId) => {
    const account = bridgeAllowlistDrafts[bridge].trim();
    if (!account) return;
    setBridgeBusy(bridge);
    setBridgeError(null);
    try {
      await addMessagingAllowlistAccount(bridge, account, bridgeAllowlistNameDrafts[bridge]);
      setBridgeAllowlistDrafts((current) => ({ ...current, [bridge]: "" }));
      setBridgeAllowlistNameDrafts((current) => ({ ...current, [bridge]: "" }));
    } catch (error) {
      setBridgeError(formatErrorMessage(error, "Failed to add messaging allowlist entry."));
    } finally {
      setBridgeBusy(null);
    }
  };

  const handleMessagingAllowlistRemove = async (bridge: MessagingBridgeId, account: string) => {
    setBridgeBusy(bridge);
    setBridgeError(null);
    try {
      await removeMessagingAllowlistAccount(bridge, account);
    } catch (error) {
      setBridgeError(formatErrorMessage(error, "Failed to remove messaging allowlist entry."));
    } finally {
      setBridgeBusy(null);
    }
  };

  const handleMessagingAllowlistName = async (bridge: MessagingBridgeId, account: string, name: string) => {
    setBridgeBusy(bridge);
    setBridgeError(null);
    try {
      await setMessagingAllowlistName(bridge, account, name);
    } catch (error) {
      setBridgeError(formatErrorMessage(error, "Failed to update sender display name."));
      throw error;
    } finally {
      setBridgeBusy(null);
    }
  };

  const ttsSettings = ttsState?.settings;
  const selectedTtsEngine = ttsSettings?.selectedTtsEngine ?? "kokoro";
  const selectedVoice = ttsSettings?.selectedVoice ?? "kokoro-0";
  const kokoroVoices = ttsProviders.find((provider) => provider.id === "kokoro")?.voices ?? [];
  const voiceReferenceName = fileBaseName(ttsSettings?.refAudioPath);

  const chooseVoiceReference = async () => {
    const picked = await invoke<string | string[] | null>("plugin:dialog|open", {
      options: {
        directory: false,
        multiple: false,
        title: "Choose OmniVoice reference audio",
        filters: [{ name: "Audio", extensions: ["wav", "mp3", "m4a", "flac", "ogg", "webm"] }],
      },
    });
    const path = Array.isArray(picked) ? picked[0] : picked;
    if (path) await importVoiceReference(path);
  };

  const sectionError =
    activeSection === "web-search"
      ? webSearchError ?? braveState?.error ?? tavilyError ?? tavilyState?.error
      : activeSection === "messaging-bridges"
        ? bridgeError
        : activeSection === "voice-stt" || activeSection === "voice-tts"
          ? ttsError ?? voiceKeyError
          : null;
  const sectionStatus =
    activeSection === "messaging-bridges"
      ? messagingStatusMessage
      : activeSection === "voice-stt" || activeSection === "voice-tts"
        ? ttsStatusMessage
        : null;
  const activeSectionLabel =
    INTEGRATION_SECTIONS.find((section) => section.id === activeSection)?.label ?? "Integrations";
  const activeSectionDescription =
    INTEGRATION_SECTIONS.find((section) => section.id === activeSection)?.description ?? "";

  return (
    <section
      className="relative min-h-0 flex-1 overflow-hidden"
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
      <div className="grid h-full grid-cols-[250px_minmax(0,1fr)]">
        <nav
          aria-label="Integration sections"
          className="overflow-auto border-r border-[var(--glass-border)] px-3 py-5"
          data-integrations-nav
        >
          <div className="flex flex-col gap-0.5">
            {INTEGRATION_SECTIONS.map((item) => {
              const Icon = item.icon;
              const active = item.id === activeSection;
              return (
                <button
                  key={item.id}
                  type="button"
                  aria-current={active ? "page" : undefined}
                  data-integration-nav-item={item.id}
                  data-active={active}
                  onClick={() => setActiveSection(item.id)}
                  className="flex items-start gap-2.5 rounded-lg border px-3 py-2.5 text-left"
                  style={{
                    background: active ? "rgba(var(--mode-accent-rgb),0.07)" : "transparent",
                    borderColor: active ? "rgba(var(--mode-accent-rgb),0.25)" : "transparent",
                    color: active ? toneVar.accent : "var(--text-secondary)",
                  }}
                >
                  <Icon size={13} className="mt-0.5 shrink-0" />
                  <span className="min-w-0 text-body font-semibold leading-5">{item.label}</span>
                </button>
              );
            })}
          </div>
        </nav>

        <div className="min-w-0 overflow-auto px-6 py-5" data-integration-section={activeSection}>
          <div className="mb-5">
            <h1 className="m-0 text-display font-semibold text-[var(--text-primary)]">{activeSectionLabel}</h1>
            <p className="m-0 mt-1 max-w-[760px] text-body leading-5 text-[var(--text-muted)]">
              {activeSectionDescription}
            </p>
          </div>

          {(sectionError || sectionStatus) && (
            <div className={`mb-3 text-ui font-semibold ${sectionError ? "text-[var(--status-amber)]" : "text-[var(--status-green)]"}`}>
              {sectionError ?? sectionStatus}
            </div>
          )}

          {activeSection === "web-search" && (
            <div className="flex max-w-[960px] min-w-0 flex-col gap-3">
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
                  <SmallButton
                    tone={tavilyState?.connected ? "red" : "amber"}
                    onClick={tavilyState?.connected ? () => void handleTavilyDisconnect() : () => {
                      setTavilyError(null);
                      setTavilyModalOpen(true);
                    }}
                  >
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
                  <SmallButton
                    tone={braveState?.connected ? "red" : "amber"}
                    onClick={braveState?.connected ? () => void handleBraveDisconnect() : () => {
                      setWebSearchError(null);
                      setBraveModalOpen(true);
                    }}
                  >
                    {webSearchBusy === "brave" ? "Working..." : braveState?.connected ? "Disconnect" : "Connect"}
                  </SmallButton>
                </div>
              </article>

            </div>
          )}

          {activeSection === "local-runtime" && (
            <div className="grid max-w-[1320px] grid-cols-[minmax(0,1fr)_360px] gap-5">
              <div className="min-w-0">
                <DependencyInstallCard
                  componentId="llama-runtime"
                  title="Local Inference Runtime (llama.cpp)"
                  description="Code Dweller's patched llama.cpp build for local model inference. Fresh installs ship logic only; this downloads the vetted runtime into app data."
                  downloadLabel="~697 MB download"
                  icon={<Cpu size={15} />}
                  attributions={depAttributions.filter((entry) => entry.component === "llama-runtime")}
                />
                <ExecutionCapacityIntegrationsCard />
              </div>
              <div className="flex min-w-0 flex-col gap-3 self-start">
                <RuntimeBuildCard />
              </div>
            </div>
          )}

          {activeSection === "mcp-servers" && (
            <div className="max-w-[1080px]">
              <McpServersSection />
            </div>
          )}

          {(activeSection === "extensions" || activeSection === "model-repositories") && (
            <IntegrationSectionContent activeSection={activeSection} sessionStore={sessionStore} />
          )}

          {activeSection === "language-server-protocol" && <ProjectLspIntegration />}

          {activeSection === "messaging-bridges" && (
            <div className="max-w-[1080px]" data-messaging-settings-section="true">
              <div className="mb-4 rounded-panel border border-[var(--border)] bg-[rgba(255,255,255,0.025)] p-4" data-messaging-quickstart>
                <h3 className="m-0 text-subhead font-semibold text-[var(--text-primary)]">One conversation per service</h3>
                <p className="mb-0 mt-2 max-w-[76ch] text-body leading-6 text-[var(--text-secondary)]">
                  Connect a service below and allow your account. Open a Code Dweller conversation with a model and a project or Just Chatting selected, then send
                  {" "}<code className="text-[var(--mode-accent)]">/whatsapp</code>, <code className="text-[var(--mode-accent)]">/telegram</code> or <code className="text-[var(--mode-accent)]">/discord</code> there.
                  Using the command in another conversation moves the connection. Keep Code Dweller open while chatting remotely.
                </p>
              </div>
              <DependencyInstallCard
                componentId="messaging-bridge"
                title="Messaging support"
                description="Install once to connect any of the three services below."
                downloadLabel="One-time setup"
                icon={<MessageCircle size={15} />}
                inUse={Boolean(messagingState?.sidecar.started)}
              />
              {messagingBridges.length === 0 ? (
                <div className="py-4 text-body text-[var(--text-secondary)]" data-messaging-empty-state role="status">
                  {messagingLoading ? "Loading services…" : "No services available. Use Refresh to try again."}
                </div>
              ) : (
                <MessagingBridgeCards
                  bridges={messagingBridges}
                  busyBridge={bridgeBusy}
                  depAttributions={depAttributions}
                  allowlistDrafts={bridgeAllowlistDrafts}
                  allowlistNameDrafts={bridgeAllowlistNameDrafts}
                  onAllowlistDraftChange={(bridge, value) => setBridgeAllowlistDrafts((current) => ({ ...current, [bridge]: value }))}
                  onAllowlistNameDraftChange={(bridge, value) => setBridgeAllowlistNameDrafts((current) => ({ ...current, [bridge]: value }))}
                  onAddAllowlist={(bridge) => void handleMessagingAllowlistAdd(bridge)}
                  onRemoveAllowlist={(bridge, account) => void handleMessagingAllowlistRemove(bridge, account)}
                  onSetAllowlistName={handleMessagingAllowlistName}
                  onAction={(bridge) => void handleBridgeAction(bridge)}
                  onSetPolicy={(bridge, policy) => void setMessagingDmPolicy(bridge, policy).catch(() => undefined)}
                  onRespondPairing={(bridge, code, approve) => void respondMessagingPairing(bridge, code, approve).catch(() => undefined)}
                />
              )}
              <details className="mt-4 border-t border-[var(--border)] py-4" data-messaging-advanced>
                <summary className="cursor-pointer text-body font-semibold text-[var(--text-secondary)]">Advanced settings</summary>
                <label className="mt-4 flex items-start gap-3 text-body text-[var(--text-primary)]">
                  <input type="checkbox" className="mt-1" checked={conversationalVoiceReplies}
                    aria-label="Make voice replies sound more conversational"
                    data-messaging-conversational-voice={conversationalVoiceReplies}
                    onChange={(event) => void setConversationalVoice(event.currentTarget.checked).catch(() => undefined)} />
                  <span>Make voice replies sound more conversational
                    <span className="mt-1 block text-ui text-[var(--text-muted)]">Rephrase spoken replies for natural speech. The written answer stays the same.</span>
                  </span>
                </label>
                <BridgeOperatorSettings />
              </details>
            </div>
          )}

          {activeSection === "voice-stt" && (
            <div className="grid max-w-[1320px] grid-cols-[minmax(0,1fr)_360px] gap-5">
              <div className="min-w-0">
                <div className="flex min-w-0 flex-col gap-3">
                  {sttProviders.length === 0 ? (
                    <div
                      className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-4 text-body font-semibold text-[var(--text-secondary)]"
                      data-tts-empty-state
                    >
                      {ttsLoading ? "Loading speech-to-text engines..." : "No speech-to-text engines available."}
                    </div>
                  ) : (
                    sttProviders.map((provider) => (
                      provider.kind === "local" ? <ManagedVoiceProviderCard
                        key={`${provider.group}:${provider.id}`}
                        provider={provider}
                        progress={installProgress[provider.id]}
                        attribution={depAttributions.find((entry) => entry.component === provider.id)}
                        onSelect={() => void selectEngine(provider.id, provider.group)}
                        onUpdated={() => void refreshTts({ force: true })}
                        onConnect={() => { setVoiceKeyError(null); setVoiceKeyModalOpen(true); }}
                        onDisconnect={() => void disconnectCloud(provider.id)}
                      /> : <TtsProviderCard
                        key={`${provider.group}:${provider.id}`}
                        provider={provider}
                        progress={installProgress[provider.id]}
                        attribution={depAttributions.find((entry) => entry.component === provider.id)}
                        onSelect={() => void selectEngine(provider.id, provider.group)}
                        onConnect={() => {
                          setVoiceKeyError(null);
                          setVoiceKeyModalOpen(true);
                        }}
                        onDisconnect={() => void disconnectCloud(provider.id)}
                      />
                    ))
                  )}
                </div>

                <div className="mt-5 rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.45)] px-3">
                  <IntegrationSettingRow
                    label="Send speech straight to agent"
                    description="On: mic transcripts are sent immediately. Off: the transcript drops into the composer so you can review and edit before sending."
                  >
                    <IntegrationToggle
                      label="Send speech straight to agent"
                      checked={ttsSettings?.sttAutoSend ?? false}
                      dataKey="stt-auto-send"
                      onChange={(checked) => void setSttAutoSend(checked)}
                    />
                  </IntegrationSettingRow>
                </div>
              </div>

              <div className="flex min-w-0 flex-col gap-3 self-start">
                <div className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3">
                  <div className="flex items-center gap-2">
                    <Mic size={14} className="text-[var(--mode-accent)]" />
                    <div className="min-w-0">
                      <div className="text-body font-semibold text-[var(--text-primary)]">
                        STT {ttsSettings?.selectedSttEngine ?? "parakeet"}
                      </div>
                      <div className="mono mt-1 text-meta text-[var(--text-muted)]">
                        {ttsSettings?.sttAutoSend ? "auto-send on" : "review before send"}
                      </div>
                    </div>
                  </div>
                </div>
                <FfmpegCard available={ttsState?.ffmpegAvailable ?? false} />
              </div>
            </div>
          )}

          {activeSection === "voice-tts" && (
            <div className="grid max-w-[1320px] grid-cols-[minmax(0,1fr)_360px] gap-5">
              <div className="min-w-0">
                <span
                  className="hidden"
                  data-tts-settings-section="true"
                  data-chat-tts-enabled={ttsSettings?.chatTtsEnabled ?? false}
                  data-system-voice-enabled={ttsSettings?.systemVoiceEnabled ?? false}
                  data-selected-stt-engine={ttsSettings?.selectedSttEngine ?? "parakeet"}
                  data-selected-tts-engine={selectedTtsEngine}
                  data-voice-profile-saved={ttsSettings?.voiceProfileSaved ?? false}
                  data-ref-audio-path={ttsSettings?.refAudioPath ?? ""}
                  data-ref-text={ttsSettings?.refText ?? ""}
                  data-ffmpeg-available={ttsState?.ffmpegAvailable ?? false}
                />

                <div className="flex min-w-0 flex-col gap-3">
                  {ttsProviders.length === 0 ? (
                    <div
                      className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-4 text-body font-semibold text-[var(--text-secondary)]"
                      data-tts-empty-state
                    >
                      {ttsLoading ? "Loading text-to-speech engines..." : "No text-to-speech engines available."}
                    </div>
                  ) : (
                    ttsProviders.map((provider) => (
                      provider.kind === "local" ? <ManagedVoiceProviderCard
                        key={`${provider.group}:${provider.id}`}
                        provider={provider}
                        progress={installProgress[provider.id]}
                        attribution={depAttributions.find((entry) => entry.component === provider.id)}
                        onSelect={() => void selectEngine(provider.id, provider.group)}
                        onUpdated={() => void refreshTts({ force: true })}
                        onConnect={() => { setVoiceKeyError(null); setVoiceKeyModalOpen(true); }}
                        onDisconnect={() => void disconnectCloud(provider.id)}
                      /> : <TtsProviderCard
                        key={`${provider.group}:${provider.id}`}
                        provider={provider}
                        progress={installProgress[provider.id]}
                        attribution={depAttributions.find((entry) => entry.component === provider.id)}
                        onSelect={() => void selectEngine(provider.id, provider.group)}
                        onConnect={() => {
                          setVoiceKeyError(null);
                          setVoiceKeyModalOpen(true);
                        }}
                        onDisconnect={() => void disconnectCloud(provider.id)}
                      />
                    ))
                  )}
                </div>

                <div className="mt-5 rounded-surface border border-[var(--border)] bg-[rgba(22,22,25,0.45)] px-3">
                  <IntegrationSettingRow
                    label="Auto read aloud"
                    description={`${agentName} automatically reads each finished response aloud as a spoken-prose version. Off by default; any message can still be read aloud on demand.`}
                  >
                    <IntegrationToggle
                      label="Auto read aloud"
                      checked={autoReadAloud}
                      dataKey="tts-auto-read"
                      onChange={setAutoReadAloud}
                    />
                  </IntegrationSettingRow>

                  <IntegrationSettingRow
                    label="System voice"
                    description={`Notifications and completion events use ${agentName}'s voice.`}
                  >
                    <IntegrationToggle
                      label="System voice"
                      checked={ttsSettings?.systemVoiceEnabled ?? false}
                      dataKey="tts-system-voice"
                      onChange={(checked) => void setSystemVoice(checked)}
                    />
                  </IntegrationSettingRow>

                  {selectedTtsEngine === "kokoro" && (
                    <IntegrationSettingRow
                      label="Kokoro voice"
                      description="Choose which Kokoro speaker is used for chat and system speech."
                    >
                      <div className="flex items-center gap-2">
                        <div data-tts-kokoro-voice={selectedVoice}>
                          <Dropdown
                            value={selectedVoice}
                            onChange={(value) => void setVoice(value)}
                            options={(kokoroVoices.length > 0 ? kokoroVoices : [selectedVoice]).map((voice) => ({
                              value: voice,
                              label: kokoroVoiceLabel(voice),
                            }))}
                          />
                        </div>
                        <SmallButton
                          tone="gold"
                          onClick={() => void preview(`Hi, this is ${agentName} speaking with the ${kokoroVoiceLabel(selectedVoice)} voice.`)}
                          data-tts-kokoro-voice-preview
                        >
                          Preview
                        </SmallButton>
                      </div>
                    </IntegrationSettingRow>
                  )}

                  {selectedTtsEngine === "omnivoice" && (
                    <IntegrationSettingRow
                      label="OmniVoice clone"
                      description={
                        lastVoiceCheck?.message ??
                        (voiceReferenceName
                          ? `${voiceReferenceName}${ttsSettings?.refText ? " · transcript ready" : " · transcript missing"}`
                          : "Choose a reference audio file. Code Dweller will normalize it and derive the transcript with Parakeet.")
                      }
                    >
                      <div className="flex items-center gap-2">
                        <SmallButton tone="accent" onClick={() => void chooseVoiceReference()} data-tts-clone-reference-picker>
                          <span className="inline-flex items-center gap-1">
                            <Upload size={12} /> Reference
                          </span>
                        </SmallButton>
                        <SmallButton
                          tone="gold"
                          onClick={() => void preview(`Hi, this is ${agentName} speaking with the ${selectedTtsEngine} voice engine.`)}
                          data-tts-system-speak
                        >
                          Preview
                        </SmallButton>
                        <span className="mono text-meta text-[var(--text-muted)]">
                          {ttsSettings?.voiceProfileSaved ? "clone saved" : "no reference"}
                        </span>
                      </div>
                    </IntegrationSettingRow>
                  )}
                </div>
              </div>

              <div className="flex min-w-0 flex-col gap-3 self-start">
                <div className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3">
                  <div className="flex items-center gap-2">
                    <Volume2 size={14} className="text-[var(--mode-accent)]" />
                    <div className="min-w-0">
                      <div className="text-body font-semibold text-[var(--text-primary)]">
                        TTS {selectedTtsEngine}
                      </div>
                      <div className="mono mt-1 text-meta text-[var(--text-muted)]">
                        voice {selectedVoice} · {ttsSettings?.speed?.toFixed(2) ?? "1.00"}× speed
                      </div>
                    </div>
                  </div>
                </div>
                <FfmpegCard available={ttsState?.ffmpegAvailable ?? false} />
              </div>
            </div>
          )}
        </div>
      </div>
      {bridgeTokenModal && (
        <div
          role="dialog"
          aria-modal="true"
          aria-label="Connect messaging bot"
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
                    : "In the Discord Developer Portal, open your application → Bot → Reset Token and copy the bot token—not the Application ID or client secret. Keep it private. Code Dweller validates it against Discord before storing it in the secure keyring. For the remaining steps, see How to connect Discord on the Discord card."}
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
          role="dialog"
          aria-modal="true"
          aria-label="Connect Tavily"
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
          role="dialog"
          aria-modal="true"
          aria-label="Connect Brave Search API"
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
          role="dialog"
          aria-modal="true"
          aria-label="Connect realtime voice"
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
  attributions = [],
  inUse = false,
}: {
  componentId: string;
  title: string;
  description: string;
  downloadLabel: string;
  icon: ReactNode;
  attributions?: DepAttribution[];
  inUse?: boolean;
}) {
  const dep = useDependencyInstall(componentId);
  const requiresVendorTerms = componentId === "llama-runtime";
  const [acceptedVendorTerms, setAcceptedVendorTerms] = useState(false);
  const [reviewedTerms, setReviewedTerms] = useState<RuntimeDownloadTerms | null>(null);
  const [termsError, setTermsError] = useState("");
  const [termsLoading, setTermsLoading] = useState(false);
  const reviewTerms = async () => {
    setAcceptedVendorTerms(false);
    setReviewedTerms(null);
    setTermsError("");
    setTermsLoading(true);
    try { setReviewedTerms(await runtimeDownloadTerms()); }
    catch (error) { setTermsError(String(error)); }
    finally { setTermsLoading(false); }
  };
  const installBlocked = dep.installing || (requiresVendorTerms && (!acceptedVendorTerms || !reviewedTerms || termsLoading));
  const stateKnown = dep.installed !== null && !dep.stateLoading;
  const tone: Tone = dep.installed === true ? "green" : "muted";
  // Ask whether a newer build is published once the card is actually on screen.
  // Not in the hook's own mount effect: that would fire a network round trip per
  // component wherever the hook is used, including places with no card to show
  // the answer on.
  const { installed: depInstalled, checkUpdate } = dep;
  useEffect(() => {
    if (depInstalled === true) void checkUpdate();
  }, [depInstalled, checkUpdate]);
  const handleInstall = () => {
    if (installBlocked) return;
    if (requiresVendorTerms) {
      if (!reviewedTerms) return;
      setAcceptedVendorTerms(false);
      void dep.install(reviewedTerms.acceptanceSha256).catch(() => undefined);
    } else {
      void dep.install().catch(() => undefined);
    }
  };
  const handleRemove = () => {
    void dep.uninstall().catch(() => undefined);
  };
  return (
    <article
      data-dependency-card={componentId}
      data-dependency-installed={stateKnown ? dep.installed : "unknown"}
      data-dependency-installing={dep.installing}
      className="border-b border-[rgba(255,255,255,0.05)] px-1 py-4 last:border-b-0"
    >
      <div className="flex flex-wrap items-start gap-3">
        <IntegrationIcon>{icon}</IntegrationIcon>
        <div className="min-w-0 basis-56 flex-1">
          <h3 className="m-0 truncate text-subhead font-semibold text-[var(--text-primary)]">{title}</h3>
          <div className="mono mt-1 text-meta" style={{ color: toneVar[tone] }}>
            {!stateKnown
              ? "checking installation…"
              : dep.installed
                ? `installed${dep.state?.version ? ` · ${dep.state.version}` : ""}`
                : "not installed"}
            {stateKnown && dep.installed === false && downloadLabel ? ` · ${downloadLabel}` : ""}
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
                : `upgrade available${dep.update?.availableVersion ? ` · ${dep.update.availableVersion}` : ""}`}
            </div>
          )}
          {dep.update?.status === "unknown" && (
            <div className="mono mt-1 text-meta text-[var(--text-muted)]" data-dependency-update-unknown={componentId} title={dep.update.detail ?? undefined}>
              Update check unavailable. Try again later.
            </div>
          )}
          {inUse && (
            <div className="mono mt-1 text-meta text-[var(--status-amber)]" data-dependency-in-use={componentId}>
              Updates briefly reconnect your accounts. Disconnect all accounts before removing messaging support.
            </div>
          )}
          <p className="m-0 mt-2 text-body leading-5 text-[var(--text-secondary)]">{description}</p>
          {dep.installing && dep.progress && (
            <InstallProgressDisplay
              progress={dep.progress}
              label={formatDepProgress(dep.progress)}
              dataAttribute="data-dependency-progress"
              dataValue={componentId}
            />
          )}
          {dep.progress?.phase === "failed" && (
            <div className="mono mt-2 truncate text-meta text-[var(--status-red)]">
              {dep.progress.message ?? "Install failed."}
            </div>
          )}
          {componentId === "llama-runtime" && (
            <p className="mt-2 text-meta text-[var(--text-secondary)]" data-runtime-license-notice="true">
              The selected runtime may include separately licensed vendor libraries. Review the applicable terms below before installing or upgrading. Their terms apply to those libraries, not to Code Dweller's AGPL-licensed application. NVIDIA redistributables are provided for use with this application's runtime, not as a standalone SDK.
            </p>
          )}
          {attributions.map((entry) => <AttributionLine key={entry.name} attribution={entry} />)}
          {requiresVendorTerms && (
            <div className="mt-3 text-meta text-[var(--text-secondary)]" data-runtime-download-terms="true">
              <SmallButton tone="muted" disabled={dep.installing || termsLoading} onClick={() => void reviewTerms()}>
                {termsLoading ? "Loading terms..." : reviewedTerms ? "Refresh download terms" : "Review download terms"}
              </SmallButton>
              {termsError && <p role="alert" className="mt-2 text-[var(--status-red)]">{termsError}</p>}
              {reviewedTerms && <>
                <p className="mono mt-2">{reviewedTerms.lane} / {reviewedTerms.version}</p>
                <p className="mt-2 whitespace-pre-wrap">{reviewedTerms.agreement}</p>
                <div className="mt-2 flex flex-wrap gap-2 text-[var(--mode-accent)]">
                  {reviewedTerms.noticeLinks.map((notice) => (
                    <button key={notice.url} type="button" className="underline" onClick={() => void openUrl(notice.url).catch(() => undefined)}>{notice.name}</button>
                  ))}
                </div>
                <label className="mt-3 flex items-start gap-2">
                  <input type="checkbox" checked={acceptedVendorTerms} disabled={dep.installing || termsLoading}
                    data-runtime-vendor-terms-acceptance="true" onChange={(event) => setAcceptedVendorTerms(event.target.checked)} />
                  <span>I have reviewed and accept this exact runtime download agreement for the separately licensed vendor libraries.</span>
                </label>
              </>}
            </div>
          )}
        </div>
        <div className="flex max-w-full shrink-0 flex-wrap gap-1">
          {!stateKnown ? null : dep.installed ? (
            <>
              {dep.updateAvailable && (
                <SmallButton tone="gold" disabled={installBlocked} onClick={handleInstall}>
                  {dep.installing ? "Upgrading…" : dep.update?.status === "lane-changed" ? "Reinstall" : "Upgrade"}
                </SmallButton>
              )}
              {!dep.updateAvailable && (
                <SmallButton tone="muted" disabled={installBlocked} onClick={handleInstall}>
                  {dep.installing ? "Reinstalling…" : "Reinstall"}
                </SmallButton>
              )}
              {dep.state?.removable !== false && (
                <SmallButton tone="red" disabled={dep.installing || inUse} onClick={handleRemove}>
                  Remove
                </SmallButton>
              )}
            </>
          ) : (
            <SmallButton tone="gold" disabled={installBlocked} onClick={handleInstall}>
              {dep.installing ? "Installing…" : "Install"}
            </SmallButton>
          )}
        </div>
      </div>
    </article>
  );
}

function displayBridgeAccount(bridge: MessagingBridge, account: string): string {
  const prefix = `${bridge.id}:`;
  return account.toLowerCase().startsWith(prefix) ? account.slice(prefix.length) : account;
}

function isConnectedBridgeAccount(bridge: MessagingBridge, account: string): boolean {
  const connected = bridge.account.trim();
  if (!connected) return false;
  const normalized = (value: string) => {
    const identity = displayBridgeAccount(bridge, value);
    return bridge.id === "whatsapp" ? identity.replace(/^\+/, "") : identity;
  };
  return normalized(account) === normalized(connected);
}

function BridgeAllowedSender({
  bridge,
  account,
  name,
  busy,
  onSave,
  onRemove,
}: {
  bridge: MessagingBridge;
  account: string;
  name: string;
  busy: boolean;
  onSave: (account: string, name: string) => Promise<void>;
  onRemove: (account: string) => void;
}) {
  const fallbackName = usePreferencesStore((store) => store.preferences?.userName?.trim() || "User");
  const [draft, setDraft] = useState(name);
  useEffect(() => setDraft(name), [account, name]);
  const changed = draft.trim() !== name;

  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 py-1" data-messaging-sender={account}>
      <span className="w-[88px] shrink-0 text-ui font-medium text-[var(--text-secondary)]">User:</span>
      <span className="mono flex min-h-9 w-[220px] max-w-full items-center rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2.5 text-ui text-[var(--text-secondary)] break-all">{displayBridgeAccount(bridge, account)}</span>
      <input
        type="text"
        aria-label={`Display name for ${bridge.label} sender ${account}`}
        data-messaging-sender-name={`${bridge.id}:${account}`}
        className="h-9 w-[190px] max-w-full rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2.5 text-ui text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)] disabled:opacity-50"
        placeholder={`${fallbackName} (Your name)`}
        value={draft}
        maxLength={120}
        disabled={busy}
        onChange={(event) => setDraft(event.currentTarget.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter" && changed && !busy) void onSave(account, draft).catch(() => undefined);
        }}
      />
      {changed && (
        <button type="button" disabled={busy} onClick={() => void onSave(account, draft).catch(() => undefined)} className="rounded-control px-2 py-1 text-ui font-semibold text-[var(--mode-accent)] disabled:opacity-50">Save</button>
      )}
      <button
        type="button"
        data-messaging-allowlist-remove={`${bridge.id}:${account}`}
        title={`Remove ${account}`}
        aria-label={`Remove ${bridge.label} sender ${account}`}
        disabled={busy}
        onClick={() => onRemove(account)}
        className="inline-flex min-h-6 min-w-6 items-center justify-center rounded-control text-[var(--text-muted)] hover:text-[var(--status-red)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)] disabled:opacity-50"
      >
        <X size={9} />
      </button>
    </div>
  );
}

function MessagingBridgeCard({
  bridge,
  busy,
  installed,
  installing,
  attribution,
  allowlistDraft,
  allowlistNameDraft,
  onAllowlistDraftChange,
  onAllowlistNameDraftChange,
  onAddAllowlist,
  onRemoveAllowlist,
  onSetAllowlistName,
  onAction,
  onSetPolicy,
  onRespondPairing,
}: {
  bridge: MessagingBridge;
  busy: boolean;
  installed: boolean | null;
  installing: boolean;
  attribution?: DepAttribution;
  allowlistDraft: string;
  allowlistNameDraft: string;
  onAllowlistDraftChange: (value: string) => void;
  onAllowlistNameDraftChange: (value: string) => void;
  onAddAllowlist: () => void;
  onRemoveAllowlist: (account: string) => void;
  onSetAllowlistName: (account: string, name: string) => Promise<void>;
  onAction: () => void;
  onSetPolicy: (policy: "allowlist" | "pairing") => void;
  onRespondPairing: (code: string, approve: boolean) => void;
}) {
  const pairing = bridge.status === "pairing";
  const loggedOut = bridge.status === "logged_out";
  const agentName = usePreferencesStore((store) => store.preferences?.agentName?.trim() || "Caveman");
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
      className="border-b border-[var(--border)] px-1 py-5 last:border-b-0"
    >
      <div className="flex flex-wrap items-start gap-3">
        <IntegrationIcon brand={BRIDGE_BRANDS[bridge.id]}>
          <MessageCircle size={15} />
        </IntegrationIcon>
        <div className="min-w-0 basis-56 flex-1">
          <h3 className="m-0 truncate text-subhead font-semibold text-[var(--text-primary)]">{bridge.label}</h3>
          <div className="mono mt-1 text-meta" style={{ color: toneVar[tone] }}>
            {installed === null ? "Checking messaging support…" : !installed ? "Install messaging support above" : bridge.connected ? "Account connected" : pairing ? (bridge.whatsappQr ? "Waiting for QR scan" : "Getting QR code…") : "Not connected"}
          </div>

          {installed === false && (
            <p className="m-0 mt-2 text-ui leading-4 text-[var(--text-muted)]" data-bridge-install-note={bridge.id}>
              Install the shared Messaging Bridge above first, then {bridge.id === "whatsapp" ? "Pair to link your phone" : "Connect to enter your bot token"}.
            </p>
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
              Your WhatsApp connection expired. Click Re-pair to connect again.
            </p>
          )}
          {bridge.id === "whatsapp" && bridge.dedicatedNumberRecommended && (
            <p className="m-0 mt-2 text-ui leading-4 text-[var(--text-muted)]">
              This is an unofficial WhatsApp connection. Use a dedicated number; WhatsApp may restrict the linked account.
            </p>
          )}
          <details className="mt-3 text-ui leading-5 text-[var(--text-secondary)]" data-messaging-setup={bridge.id}>
            <summary className="cursor-pointer font-semibold text-[var(--text-primary)]">How to connect {bridge.label}</summary>
            <ol className="m-0 mt-2 list-decimal space-y-1 pl-5">
              {bridge.id === "whatsapp" ? (
                <>
                  <li>Have WhatsApp set up on your phone, then click Pair here to display a QR code. No bot token is needed.</li>
                  <li>On your phone, open WhatsApp → Settings (iPhone) or the three-dot menu (Android) → Linked devices → Link a device. Scan the QR code here.</li>
                  <li>Add the sender’s phone number under Allowed senders, including the country code. Group chats are not supported.</li>
                  <li>Send a direct message to the linked number from a different, allowed WhatsApp account. Messages sent by the linked account itself are ignored. If the session expires, click Re-pair and scan again.</li>
                </>
              ) : bridge.id === "telegram" ? (
                <>
                  <li>In Telegram, open @BotFather, send /newbot, and follow the prompts to create a bot and receive its token.</li>
                  <li>Click Connect here and paste the bot token. Code Dweller validates it and stores it in the secure keyring.</li>
                  <li>Under Accounts, enter your own numeric Telegram user ID and click Add sender. You can get your ID from @userinfobot.</li>
                  <li>Open the Code Dweller conversation you want to connect and send <code>/telegram</code>. The Telegram card will show the selected conversation.</li>
                  <li>Open your new bot in Telegram, tap Start, then send a message from the allowed account.</li>
                </>
              ) : (
                <>
                  <li><strong>Install messaging support.</strong> In Code Dweller, install the shared Messaging Bridge above if it is not already installed.</li>
                  <li><strong>Create a Discord application.</strong> Open the Discord Developer Portal using the button below and sign in. Click Applications → New Application, enter a name such as Code Dweller Bot, review and accept Discord’s developer terms, then click Create. If you already created the application, open it instead.</li>
                  <li><strong>Set up the bot.</strong> In your application’s left sidebar, click Bot. Under Privileged Gateway Intents, enable Message Content Intent and click Save Changes if shown. In the Token section, click Reset Token, confirm any security prompts, and copy the new bot token immediately. Keep it private; do not paste it into a chat. This is not the Application ID or client secret. Resetting the token invalidates the previous one.</li>
                  <li><strong>Enable server installation.</strong> Open Installation in the application’s left sidebar. Under Installation Contexts, enable Guild Install (Discord’s name for adding an app to a server). Under Install Link, select Discord Provided Link.</li>
                  <li><strong>Select the bot scope.</strong> Under Default Install Settings → Guild Install → Scopes, open the dropdown and click <code>bot</code>. After the dropdown closes, confirm that a <code>bot</code> tag appears in the field; <code>applications.commands</code> alone does not add the bot account. You can leave <code>applications.commands</code> selected too. Leave Permissions empty: this DM-only bridge needs no additional server-channel permissions. Do not select Administrator. Click Save Changes if shown.</li>
                  <li><strong>Add the bot to your server.</strong> On the same Installation page, copy the URL under Install Link and open it in your browser. Choose Add to server, select a server you manage, and complete Continue → Authorize and any verification prompts. You and the bot need a shared server. If you installed the app before selecting the <code>bot</code> scope, open the link again and authorize it with that scope selected.</li>
                  <li><strong>Check that the bot joined.</strong> In Discord—not the Developer Portal—open that server’s Server Settings → Members and find your bot. An entry under Integrations alone does not confirm that its bot account joined. If it is missing from Members, recheck the Guild Install <code>bot</code> scope, save, and authorize the install link again. It does not need access to a private channel.</li>
                  <li><strong>Connect Code Dweller.</strong> Return to this Discord card, click Connect, and paste the bot token. Code Dweller validates it and stores it in the secure keyring. If you reset the token later, reconnect with the replacement token.</li>
                  <li><strong>Allow your Discord account.</strong> In the Discord app or web client, open User Settings (the gear beside your name). Find Developer Mode using the settings search, or open Developer (Advanced in some versions), and turn it on. Close Settings, then right-click your own avatar or username on a message or in a server’s member list → Copy User ID. Back here under Accounts, paste that numeric ID into Your Discord user ID and click Add sender. Use your own user ID—not the bot’s ID, a server ID, or your username. Display name is optional.</li>
                  <li><strong>Choose the Code Dweller conversation.</strong> Open the Code Dweller conversation you want Discord to use, select a working model for it, and send <code>/discord</code> in that conversation—not in Discord. The Discord card should now show the selected conversation. Replies use that conversation’s model and project. Keep Code Dweller running to receive replies.</li>
                  <li><strong>Send a direct message.</strong> In Discord, open the bot’s profile from the shared server’s member list and choose Message. Send a test message from the account you added. If Discord blocks the DM, check that server’s Privacy Settings / Direct Messages setting. This bridge only processes direct messages to the bot—not messages in server channels or threads.</li>
                </>
              )}
            </ol>
            {bridge.id !== "whatsapp" && (
              <button
                type="button"
                className="mt-2 text-[var(--mode-accent)] hover:underline"
                onClick={() => void openUrl(bridge.id === "telegram" ? "https://t.me/BotFather" : "https://discord.com/developers/applications").catch(() => undefined)}
              >
                {bridge.id === "telegram" ? "Open BotFather" : "Open Discord Developer Portal"}
              </button>
            )}
            {attribution && <AttributionLine attribution={attribution} />}
          </details>

          <BridgeConversationStatus bridge={bridge.id} />
          <div className="mt-4 text-ui font-semibold text-[var(--text-primary)]">Accounts</div>
          <p className="mb-2 mt-1 text-ui leading-5 text-[var(--text-muted)]">Allowed users can message the connected account. Leave their display name blank to use Personalization → Your name.</p>
          <div className="mt-2 flex flex-col gap-1">
            {bridge.account.trim() && (
              <div className="flex min-w-0 flex-wrap items-center gap-2 py-1" data-messaging-connected-account={bridge.id}>
                <span className="w-[88px] shrink-0 text-ui font-medium text-[var(--text-secondary)]">{bridge.connected ? "Connected:" : "Account:"}</span>
                <span className="mono flex min-h-9 w-[220px] max-w-full items-center rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2.5 text-ui text-[var(--text-secondary)] break-all">{displayBridgeAccount(bridge, bridge.account)}</span>
                <span className="flex min-h-9 w-[190px] max-w-full items-center rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2.5 text-ui text-[var(--text-primary)]" title="Personalization → Agent name">{agentName}</span>
              </div>
            )}
            {bridge.allowlist.filter((account) => !isConnectedBridgeAccount(bridge, account)).map((account) => (
              <BridgeAllowedSender
                key={account}
                bridge={bridge}
                account={account}
                name={bridge.allowlistNames?.[account] ?? ""}
                busy={busy}
                onSave={onSetAllowlistName}
                onRemove={onRemoveAllowlist}
              />
            ))}

          </div>

          <div className="mt-3 flex max-w-full flex-wrap items-end gap-2">
            <label className="w-[220px] max-w-full text-ui text-[var(--text-secondary)]">
              {bridge.id === "whatsapp" ? "Phone number with country code" : `Your ${bridge.label} user ID`}
            <input
              data-messaging-allowlist-input={bridge.id}
              value={allowlistDraft}
              placeholder={bridge.id === "whatsapp" ? "+14155552671" : "e.g. 123456789"}
              inputMode="numeric"
              disabled={busy}
              onChange={(event) => onAllowlistDraftChange(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && allowlistDraft.trim().length > 0 && !busy) onAddAllowlist();
              }}
              className="mt-1 block h-9 w-full rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2.5 text-ui text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)] disabled:opacity-50"
            />
            </label>
            <label className="w-[190px] max-w-full text-ui text-[var(--text-secondary)]">
              Display name (optional)
              <input
                data-messaging-allowlist-name-input={bridge.id}
                value={allowlistNameDraft}
                placeholder="Your name"
                maxLength={120}
                disabled={busy}
                onChange={(event) => onAllowlistNameDraftChange(event.currentTarget.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter" && allowlistDraft.trim().length > 0 && !busy) onAddAllowlist();
                }}
                className="mt-1 block h-9 w-full rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2.5 text-ui text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)] disabled:opacity-50"
              />
            </label>
            <SmallButton
              tone="gold"
              disabled={allowlistDraft.trim().length === 0 || busy}
              onClick={onAddAllowlist}
              data-messaging-expand-allowlist={bridge.id}
            >
              <span className="inline-flex items-center gap-1">
                <Plus size={10} /> Add sender
              </span>
            </SmallButton>
          </div>

          <label className="mt-3 flex items-start gap-2 text-ui text-[var(--text-secondary)]">
            <input type="checkbox" className="mt-0.5" aria-label={`Let new senders request access to ${bridge.label}`} checked={bridge.dmPolicy === "pairing"} disabled={busy}
              data-messaging-policy-toggle={bridge.id}
              onChange={(event) => onSetPolicy(event.currentTarget.checked ? "pairing" : "allowlist")} />
            Let new senders request access
          </label>
          {bridge.dmPolicy === "pairing" && <p className="mb-0 ml-5 mt-1 text-ui text-[var(--text-muted)]">New senders receive a code. Approve them below before they can chat.</p>}

          {bridge.pendingPairings.length > 0 && (
            <div className="mt-2 flex flex-col gap-1" data-messaging-pending-list={bridge.id}>
              {bridge.pendingPairings.map((pending) => (
                <div
                  key={pending.code}
                  className="flex flex-wrap items-center gap-2 rounded-control border border-[rgba(201,168,76,0.3)] bg-[rgba(201,168,76,0.08)] px-2 py-1"
                >
                  <span className="mono text-meta text-[var(--accent-gold)]">{pending.code}</span>
                  <span className="min-w-0 flex-1 truncate text-meta text-[var(--text-secondary)]">
                    {pending.senderDisplay} ({pending.senderId})
                  </span>
                  <SmallButton tone="green" disabled={busy} onClick={() => onRespondPairing(pending.code, true)}>
                    Approve
                  </SmallButton>
                  <SmallButton tone="red" disabled={busy} onClick={() => onRespondPairing(pending.code, false)}>
                    Deny
                  </SmallButton>
                </div>
              ))}
            </div>
          )}


        </div>

        {installed === null ? null : (
          <SmallButton tone={bridge.connected ? "red" : tone} disabled={!installed || installing || busy || pairing} onClick={onAction}>
            {actionLabel}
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
    return `Downloading ${downloaded}${total}`;
  }
  if (progress.message) return progress.message;
  return progress.phase;
}

type InstallProgressLike = {
  phase: string;
  downloadedBytes: number;
  totalBytes?: number | null;
};

function InstallProgressDisplay({
  progress,
  label,
  dataAttribute,
  dataValue,
}: {
  progress: InstallProgressLike;
  label: string;
  dataAttribute: "data-dependency-progress" | "data-bridge-install-progress" | "data-tts-install-progress";
  dataValue: string;
}) {
  const pct =
    progress.phase === "downloading" && progress.totalBytes
      ? Math.min(100, Math.round((progress.downloadedBytes / progress.totalBytes) * 100))
      : null;
  const dataProps = { [dataAttribute]: dataValue } as Record<string, string>;
  const barDataProps =
    dataAttribute === "data-tts-install-progress"
      ? { "data-tts-install-progress-bar": dataValue }
      : dataAttribute === "data-bridge-install-progress"
        ? { "data-bridge-install-progress-bar": dataValue }
        : { "data-dependency-progress-bar": dataValue };
  return (
    <div className="mt-3" data-install-progress={dataValue} {...dataProps}>
      <div className="mono flex items-center justify-between gap-3 text-meta text-[var(--mode-accent)]">
        <span className="min-w-0 truncate">{label}</span>
        {pct !== null && <span className="shrink-0">{pct}%</span>}
      </div>
      <div
        className="mt-1.5 h-1.5 overflow-hidden rounded-full bg-[rgba(255,255,255,0.08)]"
        data-install-progress-bar={dataValue}
        {...barDataProps}
        role="progressbar"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={pct ?? undefined}
      >
        <div
          className={`h-full rounded-full bg-[var(--mode-accent)] transition-[width] duration-200 ${pct === null ? "animate-pulse" : ""}`}
          style={{ width: pct === null ? "35%" : `${pct}%` }}
        />
      </div>
    </div>
  );
}

/** Local voice engines use the same registered lifecycle as llama.cpp and
 * Messaging Bridges. The cloud voice card never invokes a managed installer. */
function ManagedVoiceProviderCard({
  provider,
  onUpdated,
  ...props
}: Omit<Parameters<typeof TtsProviderCard>[0], "managed"> & {
  onUpdated: () => void;
}) {
  const dep = useDependencyInstall(provider.id);
  const { installed, checkUpdate } = dep;
  const onUpdatedRef = useRef(onUpdated);
  onUpdatedRef.current = onUpdated;
  useEffect(() => {
    if (installed === true) void checkUpdate();
  }, [installed, checkUpdate]);
  useEffect(() => {
    if (dep.progress?.phase === "ready") onUpdatedRef.current();
  }, [dep.progress?.phase]);
  return <TtsProviderCard {...props} provider={provider} managed={dep} />;
}

function TtsProviderCard({
  provider,
  progress,
  attribution,
  onSelect,
  onConnect,
  onDisconnect,
  managed,
}: {
  provider: TtsProvider;
  progress?: VoiceInstallProgress;
  attribution?: DepAttribution;
  onSelect: () => void;
  onConnect: () => void;
  onDisconnect: () => void;
  managed?: ReturnType<typeof useDependencyInstall>;
}) {
  const tone: Tone = provider.selected ? "accent" : provider.connected ? "green" : provider.requiresApiKey ? "amber" : "muted";
  const installing = managed?.installing ?? Boolean(progress && progress.phase !== "ready" && progress.phase !== "failed");
  const installable = managed?.installed === false;
  const voiceProgress = managed?.progress ?? progress;
  return (
    <article
      data-tts-provider-card={provider.id}
      data-tts-provider-group={provider.group}
      data-tts-provider-kind={provider.kind}
      data-tts-connected={provider.connected}
      data-tts-selected={provider.selected}
      data-tts-installing={installing}
      data-tts-allows-clone={provider.allowsClone}
      className="border-b border-[var(--border)] px-1 py-5 last:border-b-0"
    >
      <div className="flex flex-wrap items-start gap-3">
        <IntegrationIcon brand={VOICE_BRANDS[provider.id]}>
          {provider.group === "stt" ? <Mic size={15} /> : <Volume2 size={15} />}
        </IntegrationIcon>
        <div className="min-w-0 flex-1">
          <h3 className="m-0 truncate text-subhead font-semibold text-[var(--text-primary)]">{provider.label}</h3>
          <div className="mono mt-1 text-meta" style={{ color: toneVar[tone] }}>
            {provider.status}
            {provider.downloadLabel ? ` · ${provider.downloadLabel}` : ""}
          </div>
          {managed?.updateAvailable && (
            <div className="mono mt-1 text-meta text-[var(--status-amber)]" data-dependency-update={provider.id}>
              Upgrade available{managed.update?.availableVersion ? ` · ${managed.update.availableVersion}` : ""}
            </div>
          )}
          {managed?.update?.status === "unknown" && (
            <div className="mono mt-1 text-meta text-[var(--text-muted)]" data-dependency-update-unknown={provider.id}>
              Update check unavailable{managed.update.detail ? ` · ${managed.update.detail}` : ""}
            </div>
          )}
          <p className="m-0 mt-2 text-body leading-5 text-[var(--text-secondary)]">{provider.recommendation}</p>
          {installing && voiceProgress && (
            <InstallProgressDisplay
              progress={voiceProgress}
              label={managed?.progress ? formatDepProgress(managed.progress) : formatInstallProgress(progress!)}
              dataAttribute="data-tts-install-progress"
              dataValue={provider.id}
            />
          )}
          {voiceProgress?.phase === "failed" && (
            <div className="mono mt-2 truncate text-meta text-[var(--status-red)]">{voiceProgress.message ?? "Install failed."}</div>
          )}
          {provider.voices.length > 1 && (
            <div className="mono mt-2 text-meta text-[var(--text-muted)]">
              {provider.voices.length} voices — choose the active voice below.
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
            <SmallButton tone="gold" disabled={installing} onClick={() => void managed?.install().catch(() => undefined)}>
              {installing ? "Installing…" : "Install"}
            </SmallButton>
          )}
          {managed?.installed === true && (
            <SmallButton tone={managed.updateAvailable ? "gold" : "muted"} disabled={installing} onClick={() => void managed.install().catch(() => undefined)}>
              {installing ? "Updating…" : managed.updateAvailable ? "Upgrade" : "Reinstall"}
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

const frontierTone: Record<string, Tone> = {
  openai: "green",
  chatgpt: "accent",
  xai: "gold",
  "claude-subscription": "amber",
  anthropic: "amber",
  google: "blue",
  openrouter: "gold",
  nvidia: "green",
};

const frontierLetter: Record<string, string> = {
  openai: "O",
  chatgpt: "C",
  xai: "X",
  "claude-subscription": "C",
  anthropic: "A",
  google: "G",
  openrouter: "R",
  nvidia: "N",
};

// Brand-logo lookup key per frontier provider. The ChatGPT Subscription card
// reuses the OpenAI logo; Google uses the Google AI (Gemini) mark. Custom
// profiles have no fixed logo: the letter avatar is their neutral branding.
const frontierLogoOrg: Record<string, string | undefined> = {
  openai: "openai",
  chatgpt: "openai",
  cline: "cline",
  "cline-pass": "cline",
  xai: "xai",
  "claude-subscription": "anthropic",
  anthropic: "anthropic",
  google: "googleai",
  openrouter: "openrouter",
  nvidia: "nvidia",
};

// The custom-provider section's front door, in the panel's row language
// (hairline rows, no boxes): a dashed placeholder row that opens the editor.
// Custom providers are the one surface here the user authors end to end, so
// the section exists even when it is empty and its entry point is a row, not
// a text link parked in a neighbor's header.
function AddCustomProviderRow({ onClick }: { onClick: () => void }) {
  return (
    <button
      type="button"
      data-add-custom-provider
      onClick={onClick}
      className="flex items-start gap-3 rounded-panel border border-dashed border-[var(--border)] px-1 py-4 text-left transition hover:border-[rgba(var(--mode-accent-rgb),0.5)]"
    >
      <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-panel border border-dashed border-[var(--border)] text-[var(--text-secondary)]">
        <Plus size={15} />
      </div>
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-body font-semibold text-[var(--text-primary)]">Add a custom provider</span>
          <Badge tone="muted">api key</Badge>
        </div>
        <p className="m-0 mt-0.5 text-ui leading-5 text-[var(--text-secondary)]">
          Point Code Dweller at any OpenAI Chat Completions, OpenAI Responses, or Anthropic-compatible endpoint. The key goes to the system keyring.
        </p>
      </div>
    </button>
  );
}

function ProviderCard({
  provider,
  onConfigure,
}: {
  provider: FrontierProviderCard;
  /** Open the hand-authored form: "custom" edits a whole user profile, "models"
   *  edits the rows that overlay its catalog. Absent when there is nothing the
   *  user authors by hand for this provider. */
  onConfigure?: (mode: "custom" | "models") => void;
}) {
  const [apiKey, setApiKey] = useState("");
  const retryOnReset = useQuotaResetRetryStore((state) => Boolean(state.enabled[provider.id]));
  const resetObserved = useQuotaResetRetryStore((state) => state.observed);
  const setRetryOnReset = useQuotaResetRetryStore((state) => state.setEnabled);
  const [manualCode, setManualCode] = useState("");
  const [busy, setBusy] = useState(false);
  const logos = useModelControlStore((state) => state.logos);
  const loadLogo = useModelControlStore((state) => state.loadLogo);
  const logoOrg = frontierLogoOrg[provider.id];
  // Neutral custom branding: letter avatar with a muted tone. `tone`/`letter`
  // fall back when a custom reference is not in the built-in brand maps.
  const tone: Tone = frontierTone[provider.id] ?? "muted";
  const fallbackLetter = provider.label.trim().charAt(0).toUpperCase() || "?";
  const letter = frontierLetter[provider.id] ?? fallbackLetter;
  const logoKey = logoOrg ? `frontier:${logoOrg}` : null;
  const logo = logoOrg === "cline" ? clineLogo : logoKey ? logos[logoKey] : undefined;
  const [logoFailed, setLogoFailed] = useState(false);
  useEffect(() => {
    if (logoKey && logoOrg && logoOrg !== "cline") void loadLogo(logoKey, logoOrg, logoOrg, "provider");
  }, [loadLogo, logoKey, logoOrg]);
  const connect = useFrontierStore((state) => state.connect);
  const disconnect = useFrontierStore((state) => state.disconnect);
  const refreshProviderModels = useFrontierStore((state) => state.refreshModels);
  const setProviderEnabled = useFrontierStore((state) => state.setEnabled);
  const [refreshingModels, setRefreshingModels] = useState(false);
  const isSubscription = provider.kind === "subscription";
  // Custom profiles are user-authored end to end: endpoint, key and models all
  // live in the editor. NVIDIA's own listing states ids only, so the manual
  // rows live there too. For every other built-in the provider's catalog is the
  // whole story and there is nothing to configure.
  const isCustom = provider.source === "custom";
  const supportsManualModels = provider.id === "nvidia";
  const manualModelCount = manualRowsOf(provider).length;
  const { status: subscriptionStatus, startDeviceFlow: startSubscriptionDeviceFlow, cancelDeviceFlow: cancelSubscriptionDeviceFlow, completeManualCode: completeSubscriptionManualCode, disconnect: disconnectSubscription } = useSubscription(isSubscription ? provider.id : "chatgpt");
  const subscriptionPending = Boolean(isSubscription && subscriptionStatus?.pendingAuth);
  const subscriptionConnected = Boolean(isSubscription && subscriptionStatus?.connected);
  const subscriptionNeedsReauth = Boolean(isSubscription && subscriptionStatus?.needsReauth);
  const subscriptionModels = useSubscriptionStore((state) => state.modelsByProvider[provider.id]);
  const subscriptionModelsHydrated = useSubscriptionStore((state) => state.modelsHydratedByProvider[provider.id] === true);
  const subscriptionModelCount = isSubscription
    ? subscriptionModelsHydrated ? subscriptionModels?.length ?? 0 : subscriptionStatus?.modelCount ?? provider.modelCount
    : provider.modelCount;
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
      if (isSubscription) {
        await useSubscriptionStore.getState().refreshModels({ force: true, providerId: provider.id });
      } else {
        await refreshProviderModels(provider.id);
      }
    } catch {
      // Store surfaces the error banner.
    } finally {
      setRefreshingModels(false);
    }
  };

  const handleToggleEnabled = async () => {
    setBusy(true);
    try {
      await setProviderEnabled(provider.id, !provider.enabled);
    } catch {
      // Store surfaces the error banner.
    } finally {
      setBusy(false);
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
            {letter}
          </div>
        )}
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="m-0 text-subhead font-semibold text-[var(--text-primary)]">{provider.label}</h2>
            <Badge tone={provider.kind === "subscription" ? "accent" : tone}>{provider.kind === "subscription" ? "subscription" : "api key"}</Badge>
            {isSubscription && <Badge tone="muted">Expert Setup</Badge>}
          </div>
          <p className="m-0 mt-1 text-ui leading-5 text-[var(--text-muted)]">{provider.description}</p>
          {supportsQuotaReset(provider.id, resetObserved) && (
            <label className="mt-2 flex cursor-pointer items-center gap-2 text-ui text-[var(--text-secondary)]">
              <input
                type="checkbox"
                data-provider-quota-reset-retry={provider.id}
                checked={retryOnReset}
                onChange={(event) => setRetryOnReset(provider.id, event.currentTarget.checked)}
              />
              Try again after usage limit reset
            </label>
          )}
          {provider.id === "claude-subscription" && (
            <div
              data-claude-subscription-notice
              className="mt-3 max-w-[720px] border-l-2 border-[var(--status-amber)] pl-3 text-ui leading-5 text-[var(--text-secondary)]"
            >
              <p className="m-0 font-semibold text-[var(--status-amber)]">Recommendation: DO NOT USE</p>
              <p className="m-0 mt-2">
                Code Dweller uses a standard OAuth connection for Claude subscriptions. No issues have been
                reported with Claude subscription usage through Code Dweller to date.
              </p>
              <p className="m-0 mt-2">
                However, due to Anthropic&apos;s restrictions and policies regarding third-party applications,
                we recommend using your Claude subscription exclusively through the official Claude Code application.
              </p>
              <p className="m-0 mt-2">
                You may still choose to connect your account, but you do so at your own risk. Any additional usage
                charges, account restrictions, suspension, or termination resulting from this connection are your responsibility.
              </p>
            </div>
          )}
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
          {/* A custom profile's endpoint and key are edited in its form, not
              inline here — an inline field for it would be a second, weaker copy
              of the same controls. */}
          {provider.kind === "api-key" && !connected && !isCustom && (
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
          connected || isCustom ? (
            <span className="flex shrink-0 items-center gap-2">
              {provider.modelsFetchedAt && (
                <span className="mono text-label text-[var(--text-muted)]" title={formatDate(provider.modelsFetchedAt)}>
                  Updated {formatRelativeAge(provider.modelsFetchedAt) ?? formatDate(provider.modelsFetchedAt)}
                </span>
              )}
              {supportsManualModels ? (
                <SmallButton tone="accent" disabled={busy} onClick={() => onConfigure?.("models")} data-edit-models={provider.id}>
                  {manualModelCount > 0 ? `Models (${manualModelCount})` : "Add models"}
                </SmallButton>
              ) : null}
              {isCustom ? (
                <>
                  {/* A custom profile has no catalog to refetch and nothing to
                      disconnect: its models are typed, and its key is replaced,
                      cleared or deleted from inside the editor. Both actions
                      below belong to providers Code Dweller ships. */}
                  <SmallButton tone={provider.enabled ? "muted" : "green"} disabled={busy} onClick={handleToggleEnabled} data-toggle-provider={provider.id}>
                    <span className="inline-flex items-center gap-1.5"><Power size={11} /> {provider.enabled ? "Disable" : "Enable"}</span>
                  </SmallButton>
                  <SmallButton tone="accent" disabled={busy} onClick={() => onConfigure?.("custom")} data-edit-provider={provider.id}>
                    Edit
                  </SmallButton>
                </>
              ) : (
                <>
                  <SmallButton tone="accent" disabled={busy || refreshingModels} onClick={handleRefreshModels} data-frontier-refresh-models={provider.id}>
                    <span className="inline-flex items-center gap-1.5"><RefreshCw size={11} className={refreshingModels ? "animate-spin" : undefined} /> {refreshingModels ? "Refreshing…" : "Refresh models"}</span>
                  </SmallButton>
                  <SmallButton tone="red" disabled={busy} onClick={handleDisconnect}>
                    <span className="inline-flex items-center gap-1.5"><Power size={11} /> Disconnect</span>
                  </SmallButton>
                </>
              )}
            </span>
          ) : null
        ) : subscriptionNeedsReauth && !subscriptionPending && !connected ? (
          <span className="flex shrink-0 items-center gap-2">
            <SmallButton
              tone="accent"
              filled
              disabled={busy}
              onClick={handleConnect}
              data-subscription-reauthorize="true"
            >
              <span className="inline-flex items-center gap-1.5"><LogIn size={11} /> Re-authorize</span>
            </SmallButton>
            <SmallButton
              tone="red"
              disabled={busy}
              onClick={handleDisconnect}
              data-subscription-disconnect="true"
            >
              <span className="inline-flex items-center gap-1.5"><Power size={11} /> Disconnect</span>
            </SmallButton>
          </span>
        ) : (
          <span className="flex shrink-0 items-center gap-2">
            {isSubscription && connected && !subscriptionPending && !subscriptionNeedsReauth && (
              <SmallButton
                tone="accent"
                disabled={busy || refreshingModels}
                onClick={handleRefreshModels}
                data-subscription-refresh-models={provider.id}
              >
                <span className="inline-flex items-center gap-1.5">
                  <RefreshCw size={11} className={refreshingModels ? "animate-spin" : undefined} />
                  {refreshingModels ? "Refreshing…" : "Refresh models"}
                </span>
              </SmallButton>
            )}
            <SmallButton
              tone={subscriptionPending ? "amber" : connected ? "red" : "accent"}
              filled={!subscriptionPending && !connected}
              disabled={busy || refreshingModels}
              onClick={subscriptionPending || connected ? handleDisconnect : handleConnect}
              data-subscription-connect={!subscriptionPending && !connected ? "true" : undefined}
              data-subscription-cancel={subscriptionPending ? "true" : undefined}
              data-subscription-disconnect={connected ? "true" : undefined}
            >
              <span className="inline-flex items-center gap-1.5">
                {subscriptionPending || connected ? <Power size={11} /> : <LogIn size={11} />}
                {subscriptionPending ? "Cancel" : connected ? "Disconnect" : "Connect"}
              </span>
            </SmallButton>
          </span>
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

function formatRecoveryBytes(bytes: number, rounding: "down" | "up"): string {
  // Never round a proven lower bound upwards (or available capacity downwards).
  const mib = rounding === "down" ? Math.floor(bytes / 1048576) : Math.ceil(bytes / 1048576);
  return mib === 0 && bytes > 0 ? `${bytes.toLocaleString()} bytes` : `${mib.toLocaleString()} MiB`;
}

function formatRecoveryPci([domain, bus, device, fn]: [number, number, number, number]): string {
  const hex = (value: number, width: number) => value.toString(16).padStart(width, "0");
  return `${hex(domain, 4)}:${hex(bus, 2)}:${hex(device, 2)}.${hex(fn, 1)}`;
}

export function PlacementRecoveryDialog({ modelName, profile, failureStatus, failureDetail, nearMiss, onClose, onApply }: {
  modelName: string;
  profile: ModelProfile;
  failureStatus: "no_feasible_placement" | "calibration_failed";
  failureDetail?: string | null;
  nearMiss: PlacementEvidence["nearMiss"];
  onClose: () => void;
  onApply: (patch: Partial<ModelProfile>) => Promise<void>;
}) {
  const kv = resolveKvContext(profile);
  const originalContext = kv.mode === "reserved" ? kv.contextPerSlot! : kv.totalContext;
  const [context, setContext] = useState(originalContext);
  const recommended = profile.contextMode === "recommended";
  const [minimum, setMinimum] = useState<number | null>(profile.recommendedMinContext ?? null);
  const [cacheTypeK, setK] = useState(profile.cacheTypeK ?? "f16");
  const [cacheTypeV, setV] = useState(profile.cacheTypeV ?? "f16");
  type RamMode = NonNullable<ModelProfile["adaptiveRamMode"]>;
  const originalRam: RamMode = effectiveAdaptiveRamMode(profile);
  const [ram, setRam] = useState<RamMode>(originalRam);
  const originalMmap = profile.mmap ?? false;
  const [mmap, setMmap] = useState(originalMmap);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const provenBound = nearMiss?.weightBound || nearMiss?.actualAllocationBound;
  const constrainedDevices = nearMiss?.devices?.filter(device => device.deficitBytes > 0) ?? [];
  const overlay = useDismissableOverlay<HTMLDivElement>(true, onClose, { disabled: busy });
  const cacheOptions = (current: string) => {
    const order = ["f16", "q8_0", "q5_1", "q4_0"];
    const index = order.indexOf(current);
    return index < 0 ? [current, ...order] : order.slice(index);
  };
  const changed = (recommended && minimum !== (profile.recommendedMinContext ?? null)) || context !== originalContext || cacheTypeK !== (profile.cacheTypeK ?? "f16")
    || cacheTypeV !== (profile.cacheTypeV ?? "f16") || ram !== originalRam || mmap !== originalMmap;
  const retry = async () => {
    if (busy || !changed) return;
    setBusy(true);
    setError(null);
    try {
      await onApply({
        cacheTypeK: ram === "aggressive" ? profile.cacheTypeK ?? "f16" : cacheTypeK,
        cacheTypeV: ram === "aggressive" ? profile.cacheTypeV ?? "f16" : cacheTypeV,
        ...(kv.mode === "reserved" ? { contextPerSlot: ram === "aggressive" ? originalContext : context } : { ctxSize: ram === "aggressive" ? originalContext : context }),
        contextMode: recommended ? "recommended" : ram === "aggressive" || context === originalContext ? profile.contextMode ?? "custom" : "custom",
        ...(recommended ? { recommendedMinContext: ram === "aggressive" ? profile.recommendedMinContext ?? null : minimum } : {}),
        ...(profile.gpuLayersMode === "adaptive_ram" && ram === "off" ? { gpuLayersMode: "adaptive" as const } : {}),
        adaptiveRamOffload: ram !== "off",
        adaptiveRamMode: ram,
        mmap,
      });
    } catch (err) {
      setError(formatErrorMessage(err, "Could not request recalibration."));
      setBusy(false);
    }
  };
  return (
    <div ref={overlay} role="presentation" className="fixed inset-0 z-[1000] flex items-center justify-center bg-black/55">
      <div role="dialog" aria-modal="true" aria-labelledby="placement-recovery-title" data-placement-recovery-modal
        className="w-[520px] max-w-[calc(100vw-32px)] max-h-[calc(100vh-32px)] overflow-y-auto rounded-surface border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-6 shadow-[0_24px_80px_rgba(0,0,0,0.45)]">
        <h2 id="placement-recovery-title" className="mb-1 text-title font-bold text-[var(--text-primary)]">Adjust model placement</h2>
        <div className="mono mb-3 text-meta text-[var(--text-muted)]">{modelName}</div>
        <p className="mb-3 text-body text-[var(--text-secondary)]">
          {failureStatus === "calibration_failed" ? "Calibration failed without establishing full-GPU feasibility." : "No verified full-GPU placement was found."}{" "}
          {nearMiss && nearMiss.deficitBytes > 0
            ? `The closest rejected placement is ${provenBound ? "at least" : "estimated to be"} ${formatRecoveryBytes(nearMiss.deficitBytes, provenBound ? "down" : "up")} short of available VRAM.`
            : "A VRAM shortfall has not been quantified."}{" "}
          Adjust one or more settings and recalibrate.
        </p>
        {failureDetail && <p className="mb-3 break-words text-meta text-[var(--text-secondary)]">{failureDetail}</p>}
        {!!constrainedDevices.length && (
          <div data-placement-recovery-devices className="mb-5 space-y-1 text-meta text-[var(--text-secondary)]">
            <div className="font-semibold">{nearMiss?.weightBound ? "Model weight requirement" : nearMiss?.actualAllocationBound ? "Observed allocation lower bound" : "Estimated allocation"} · constrained GPUs</div>
            {constrainedDevices.map(device => (
              <div key={device.device} data-placement-recovery-device={device.device} className="mono">
                <span className="font-semibold">CUDA{device.device}{device.pci ? ` (PCI ${formatRecoveryPci(device.pci)})` : ""}</span>
                {" · "}{provenBound ? "At least " : "Estimated "}{formatRecoveryBytes(device.requiredBytes, provenBound ? "down" : "up")} required
                {" · "}{formatRecoveryBytes(device.availableBytes, "up")} available (rounded up)
                {" · "}{provenBound ? "at least " : "estimated "}{formatRecoveryBytes(device.deficitBytes, provenBound ? "down" : "up")} short
              </div>
            ))}
          </div>
        )}
        <fieldset disabled={busy} className="m-0 flex min-w-0 flex-col gap-5 border-0 p-0">
          <fieldset className="m-0 flex min-w-0 flex-col gap-3 border-0 p-0">
            <legend className="mb-2 text-body font-semibold text-[var(--text-primary)]">Full GPU residency</legend>
            <div className={ram === "aggressive" ? "pointer-events-none opacity-50" : undefined} inert={ram === "aggressive"}>
              <div className="mb-2 text-body font-semibold text-[var(--text-primary)]">Adjust KV cache precision</div>
              <div className="grid grid-cols-2 gap-3">
                <SelectRow label="K Cache" value={cacheTypeK} options={cacheOptions(profile.cacheTypeK ?? "f16")} onChange={setK} />
                <SelectRow label="V Cache" value={cacheTypeV} options={cacheOptions(profile.cacheTypeV ?? "f16")} onChange={setV} />
              </div>
            </div>
            <div className={ram === "aggressive" ? "pointer-events-none opacity-50" : undefined} inert={ram === "aggressive"}>
              {recommended ? <RecommendedMinimumControl value={minimum} perSlot={kv.mode === "reserved"} onChange={setMinimum} /> : <>
                <div className="mb-2 text-body font-semibold text-[var(--text-primary)]">Reduce model context{kv.mode === "reserved" ? " per slot" : ""}</div>
                <ContextWindowControl value={context} max={originalContext} onChange={setContext} compact />
              </>}
            </div>
            <ToggleRow label="Use mmap for model weights" checked={mmap} onChange={setMmap} />
          </fieldset>
          <fieldset className="m-0 flex min-w-0 flex-col gap-2 border-0 p-0">
            <legend className="mb-2 text-body font-semibold text-[var(--text-primary)]">Partial RAM offload</legend>
            <ToggleRow label="Offload to RAM" checked={ram !== "off"} onChange={enabled => setRam(enabled ? (originalRam === "off" ? "light" : originalRam) : "off")} />
            {ram !== "off" && <SelectRow label="RAM offload policy" value={ram} options={RAM_OFFLOAD_POLICIES} labels={RAM_OFFLOAD_LABELS} onChange={value => setRam(value as RamMode)} />}
            <p className="mt-0 mb-0 text-meta text-[var(--text-muted)]">{ram === "off" ? "Off by default. Keep model weights on GPU and adjust cache, context, or mmap above." : ram === "light" ? "Use the least RAM offloading that completes inference." : ram === "balanced" ? "Measure balanced partial offload while preserving your selected cache and context." : "Keep the original context and KV cache while exploring deeper RAM offload."}</p>
          </fieldset>
        </fieldset>
        {error && <p role="alert" className="mt-3 text-body text-[var(--status-amber)]">{error}</p>}
        <div className="mt-6 flex justify-end gap-2">
          <SmallButton tone="muted" disabled={busy} onClick={onClose}>Cancel</SmallButton>
          <SmallButton tone="amber" filled disabled={busy || !changed} onClick={() => void retry()}>{busy ? "Preparing..." : "Recalibrate"}</SmallButton>
        </div>
      </div>
    </div>
  );
}

export function RecommendedMinimumControl({ value, perSlot, onChange }: { value?: number | null; perSlot: boolean; onChange: (value: number | null) => void }) {
  return (
    <label className="flex items-center justify-between gap-3 text-body text-[var(--text-secondary)]">
      <span>Minimum context{perSlot ? " per slot" : ""}<span className="block text-meta text-[var(--text-muted)]">Optional ? tokens</span></span>
      <input data-recommended-min-context aria-label={perSlot ? "Minimum context per slot" : "Minimum context"} type="number" min={1} max={2147483647} step={1} placeholder="Automatic"
        value={value ?? ""} onChange={(event) => {
          const raw = event.currentTarget.value;
          if (raw === "") onChange(null);
          else { const n = Number(raw); if (Number.isInteger(n) && n > 0 && n <= 2147483647) onChange(n); }
        }}
        className="h-8 w-[130px] rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-body text-[var(--text-primary)] outline-none" />
    </label>
  );
}

function ContextWindowControl({ value, max, onChange, withheld, compact }: { value: number; max: number; onChange: (value: number) => void; withheld?: boolean; compact?: boolean }) {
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
      {!compact && <>
      <p className="mono m-0 pt-1 text-meta text-[var(--text-muted)]">
        {withheld ? "Fit verdict withheld · " : ""}model context up to {clampedMax.toLocaleString()} tokens
      </p>
      <p className="mono m-0 text-meta text-[var(--text-muted)]">
        Shared across all active agents. Each agent can use up to the full pool when others are idle.
      </p>
      </>}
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

function SelectRow({ label, value, options, labels, onChange, dataKey, disabled, disabledOptions }: { label: string; value: string; options: string[]; labels?: string[]; onChange: (value: string) => void; dataKey?: string; disabled?: boolean; disabledOptions?: readonly string[] }) {
  return (
    <label className="block">
      <span className="mono mb-1.5 block text-meta font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">{label}</span>
      <div data-model-control-select={dataKey ?? label}>
        <Dropdown
          ariaLabel={label}
          value={value}
          onChange={onChange}
          triggerClassName="h-9 rounded-panel px-3 text-body"
          disabled={disabled}
          options={options.map((option, index) => ({ value: option, label: labels?.[index] ?? option, disabled: disabledOptions?.includes(option) }))}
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

type LocalContinuityPreset = "aggressive" | "balanced" | "light" | "off" | "custom";

const LOCAL_CONTINUITY_DEFAULT_CONTEXT_PERCENT = 25;
const LOCAL_CONTINUITY_DEFAULT_TOOL_CALLS = 24;

const LOCAL_CONTINUITY_PRESETS: Record<
  Exclude<LocalContinuityPreset, "custom">,
  { keepFullToolTranscript: boolean; periodicSynthesis: boolean; toolCallCompaction: boolean }
> = {
  aggressive: { keepFullToolTranscript: true, periodicSynthesis: true, toolCallCompaction: false },
  balanced: { keepFullToolTranscript: false, periodicSynthesis: true, toolCallCompaction: true },
  light: { keepFullToolTranscript: false, periodicSynthesis: false, toolCallCompaction: true },
  off: { keepFullToolTranscript: false, periodicSynthesis: false, toolCallCompaction: false },
};

const LOCAL_CONTINUITY_PRESET_COPY: Record<LocalContinuityPreset, string> = {
  aggressive: "Keep the full Local tool transcript and synthesize every 25% of context growth or 24 tool calls. No same-turn tool-call compaction.",
  balanced: "Use retrievable tool evidence, synthesize every 25% of context growth or 24 tool calls, and allow same-turn tool-call compaction.",
  light: "Use retrievable tool evidence with same-turn tool-call compaction, but no proactive periodic synthesis.",
  off: "No proactive periodic synthesis and no same-turn tool-call compaction. Exact tool evidence remains retrievable.",
  custom: "Custom Local continuity policy. One or more controls differ from the built-in presets.",
};

function localContinuityPreset(
  keepFullToolTranscript: boolean,
  periodicSynthesis: boolean,
  contextCadenceEnabled: boolean,
  contextCadencePercent: number,
  toolCallCadenceEnabled: boolean,
  toolCallCadence: number,
  toolCallCompaction: boolean,
): LocalContinuityPreset {
  if (!periodicSynthesis) {
    if (!keepFullToolTranscript && toolCallCompaction) return "light";
    if (!keepFullToolTranscript && !toolCallCompaction) return "off";
    return "custom";
  }
  const defaultCadence =
    contextCadenceEnabled &&
    contextCadencePercent === LOCAL_CONTINUITY_DEFAULT_CONTEXT_PERCENT &&
    toolCallCadenceEnabled &&
    toolCallCadence === LOCAL_CONTINUITY_DEFAULT_TOOL_CALLS;
  if (!defaultCadence) return "custom";
  if (keepFullToolTranscript && !toolCallCompaction) return "aggressive";
  if (!keepFullToolTranscript && toolCallCompaction) return "balanced";
  return "custom";
}

type FrontierContinuityPreset = "aggressive" | "balanced" | "light" | "off" | "custom";

const FRONTIER_CONTINUITY_PRESETS: Record<
  Exclude<FrontierContinuityPreset, "custom">,
  { keepFullToolTranscript: boolean; periodicSynthesis: boolean; toolCallCompaction: boolean }
> = {
  aggressive: { keepFullToolTranscript: true, periodicSynthesis: false, toolCallCompaction: false },
  balanced: { keepFullToolTranscript: false, periodicSynthesis: true, toolCallCompaction: true },
  light: { keepFullToolTranscript: false, periodicSynthesis: false, toolCallCompaction: true },
  off: { keepFullToolTranscript: false, periodicSynthesis: false, toolCallCompaction: false },
};

const FRONTIER_CONTINUITY_PRESET_COPY: Record<FrontierContinuityPreset, string> = {
  aggressive: "Keep the full Frontier tool transcript. No proactive synthesis and no same-turn tool-call compaction.",
  balanced: "Use retrievable tool evidence, synthesize after each quarter-window of new conversation or work, and allow same-turn tool-call compaction.",
  light: "Use retrievable tool evidence with same-turn tool-call compaction, but no proactive periodic synthesis.",
  off: "No proactive periodic synthesis and no same-turn tool-call compaction. Exact tool evidence remains retrievable.",
  custom: "Custom Frontier continuity policy. One or more controls differ from the built-in presets.",
};

function frontierContinuityPreset(
  keepFullToolTranscript: boolean,
  periodicSynthesis: boolean,
  toolCallCompaction: boolean,
): FrontierContinuityPreset {
  for (const preset of ["aggressive", "balanced", "light", "off"] as const) {
    const values = FRONTIER_CONTINUITY_PRESETS[preset];
    if (
      values.keepFullToolTranscript === keepFullToolTranscript &&
      values.periodicSynthesis === periodicSynthesis &&
      values.toolCallCompaction === toolCallCompaction
    ) {
      return preset;
    }
  }
  return "custom";
}

function LocalContinuityProtection({
  keepFullToolTranscript,
  periodicSynthesis,
  contextCadenceEnabled,
  contextCadencePercent,
  toolCallCadenceEnabled,
  toolCallCadence,
  toolCallCompaction,
  onChange,
}: {
  keepFullToolTranscript: boolean;
  periodicSynthesis: boolean;
  contextCadenceEnabled: boolean;
  contextCadencePercent: number;
  toolCallCadenceEnabled: boolean;
  toolCallCadence: number;
  toolCallCompaction: boolean;
  onChange: (patch: {
    keepFullToolTranscript?: boolean;
    localPeriodicSynthesis?: boolean;
    localPeriodicContextEnabled?: boolean;
    localPeriodicContextPercent?: number;
    localPeriodicToolCallsEnabled?: boolean;
    localPeriodicToolCalls?: number;
    toolCallCompaction?: boolean;
  }) => void;
}) {
  const preset = localContinuityPreset(
    keepFullToolTranscript,
    periodicSynthesis,
    contextCadenceEnabled,
    contextCadencePercent,
    toolCallCadenceEnabled,
    toolCallCadence,
    toolCallCompaction,
  );
  const presetOptions = [
    { value: "aggressive" as const, label: "Aggressive" },
    { value: "balanced" as const, label: "Balanced" },
    { value: "light" as const, label: "Light" },
    { value: "off" as const, label: "Off" },
    ...(preset === "custom"
      ? [{ value: "custom" as const, label: "Custom", disabled: true }]
      : []),
  ];

  const applyPreset = (next: LocalContinuityPreset) => {
    if (next === "custom") return;
    const values = LOCAL_CONTINUITY_PRESETS[next];
    onChange({
      keepFullToolTranscript: values.keepFullToolTranscript,
      localPeriodicSynthesis: values.periodicSynthesis,
      toolCallCompaction: values.toolCallCompaction,
      ...(values.periodicSynthesis
        ? {
            localPeriodicContextEnabled: true,
            localPeriodicContextPercent: LOCAL_CONTINUITY_DEFAULT_CONTEXT_PERCENT,
            localPeriodicToolCallsEnabled: true,
            localPeriodicToolCalls: LOCAL_CONTINUITY_DEFAULT_TOOL_CALLS,
          }
        : {}),
    });
  };

  const clampContextCadence = (value: number) =>
    Math.min(100, Math.max(1, Math.round(Number.isFinite(value) ? value : LOCAL_CONTINUITY_DEFAULT_CONTEXT_PERCENT)));
  const clampToolCadence = (value: number) =>
    Math.min(10_000, Math.max(1, Math.round(Number.isFinite(value) ? value : LOCAL_CONTINUITY_DEFAULT_TOOL_CALLS)));

  const active = preset;
  const toolCallCompactionDisabled = active === "off";

  return (
    <div data-local-continuity-protection data-local-continuity-preset={preset} className="pt-1">
      <p className="mb-1.5 text-ui leading-snug text-[var(--text-secondary)]">
        Local continuity can synthesize proactively by context growth or tool-call cadence. Auto Compact remains
        session-wide and independent: immediately before it rebuilds context, Code Dweller always creates one fresh
        synthesis and carries it with prior syntheses plus the recent raw tail.
      </p>
      <div data-model-control-select="localContinuityPreset">
        <Dropdown
          value={preset}
          onChange={(next) => applyPreset(next as LocalContinuityPreset)}
          triggerClassName="h-9 rounded-panel px-3 text-body"
          options={presetOptions}
        />
      </div>
      <p className="mt-1.5 text-ui leading-snug text-[var(--text-muted)]">
        {LOCAL_CONTINUITY_PRESET_COPY[preset]}
      </p>

      <label data-local-keep-full-tool-transcript className="mt-2.5 flex items-start gap-2">
        <input
          type="checkbox"
          aria-label="Keep full Local tool transcript"
          checked={keepFullToolTranscript}
          onChange={(event) => onChange({ keepFullToolTranscript: event.currentTarget.checked })}
          className="mt-[2px] h-4 w-4 shrink-0 accent-[var(--accent-gold)]"
        />
        <span className="min-w-0">
          <span className="block text-body font-semibold text-[var(--text-primary)]">
            Keep full tool transcript
          </span>
          <span className="mt-0.5 block text-ui leading-snug text-[var(--text-muted)]">
            {keepFullToolTranscript
              ? "Keep exact Local tool calls and results resident until an enabled compaction mechanism replaces them."
              : "Carry compact, addressable evidence in active context; exact tool outputs remain durably retrievable by tool-call ID."}
          </span>
        </span>
      </label>

      <label data-local-periodic-synthesis className="mt-2.5 flex items-start gap-2">
        <input
          type="checkbox"
          aria-label="Local Periodic Synthesis"
          checked={periodicSynthesis}
          onChange={(event) => onChange({ localPeriodicSynthesis: event.currentTarget.checked })}
          className="mt-[2px] h-4 w-4 shrink-0 accent-[var(--accent-gold)]"
        />
        <span className="min-w-0">
          <span className="block text-body font-semibold text-[var(--text-primary)]">
            Periodic Synthesis
          </span>
          <span className="mt-0.5 block text-ui leading-snug text-[var(--text-muted)]">
            {periodicSynthesis
              ? "Create a synthesis when either enabled Local cadence becomes due; both cadences restart from that checkpoint."
              : "No proactive Local synthesis cadence. Auto Compact still creates its mandatory fresh synthesis immediately before rebuilding context."}
          </span>
        </span>
      </label>

      {periodicSynthesis && (
        <div data-local-periodic-cadences className="mt-2.5 grid grid-cols-2 gap-3 rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.4)] p-3">
          <div>
            <label className="flex items-center gap-2">
              <input
                type="checkbox"
                aria-label="Percentage of Context cadence"
                checked={contextCadenceEnabled}
                onChange={(event) => onChange({ localPeriodicContextEnabled: event.currentTarget.checked })}
                className="h-4 w-4 accent-[var(--accent-gold)]"
              />
              <span className="text-body font-semibold text-[var(--text-primary)]">Percentage of Context</span>
            </label>
            <label className={"mt-2 flex items-center gap-2 text-ui " + (!contextCadenceEnabled ? "opacity-50" : "")}>
              <span className="text-[var(--text-muted)]">Every</span>
              <input
                aria-label="Local context cadence percent"
                type="number"
                min={1}
                max={100}
                step={1}
                disabled={!contextCadenceEnabled}
                value={contextCadencePercent}
                onChange={(event) => onChange({ localPeriodicContextPercent: clampContextCadence(Number(event.currentTarget.value)) })}
                className="h-8 w-[72px] rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-body font-semibold text-[var(--text-primary)] outline-none"
              />
              <span className="text-[var(--text-muted)]">%</span>
            </label>
          </div>
          <div>
            <label className="flex items-center gap-2">
              <input
                type="checkbox"
                aria-label="Number of Tool Calls cadence"
                checked={toolCallCadenceEnabled}
                onChange={(event) => onChange({ localPeriodicToolCallsEnabled: event.currentTarget.checked })}
                className="h-4 w-4 accent-[var(--accent-gold)]"
              />
              <span className="text-body font-semibold text-[var(--text-primary)]">No. of tool calls</span>
            </label>
            <label className={"mt-2 flex items-center gap-2 text-ui " + (!toolCallCadenceEnabled ? "opacity-50" : "")}>
              <span className="text-[var(--text-muted)]">Every</span>
              <input
                aria-label="Local tool-call cadence"
                type="number"
                min={1}
                max={10000}
                step={1}
                disabled={!toolCallCadenceEnabled}
                value={toolCallCadence}
                onChange={(event) => onChange({ localPeriodicToolCalls: clampToolCadence(Number(event.currentTarget.value)) })}
                className="h-8 w-[72px] rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-body font-semibold text-[var(--text-primary)] outline-none"
              />
            </label>
          </div>
        </div>
      )}

      <label data-local-tool-call-compaction data-tool-call-compaction-disabled={toolCallCompactionDisabled} className="mt-2.5 flex items-start gap-2">
        <input
          type="checkbox"
          aria-label="Local Tool Call Compaction"
          checked={toolCallCompaction}
          onChange={(event) => onChange({ toolCallCompaction: event.currentTarget.checked })}
          className="mt-[2px] h-4 w-4 shrink-0 accent-[var(--accent-gold)]"
        />
        <span className="min-w-0">
          <span className="block text-body font-semibold text-[var(--text-primary)]">
            Tool Call Compaction
          </span>
          <span className="mt-0.5 block text-ui leading-snug text-[var(--text-muted)]">
            Under same-turn tool pressure, Code Dweller creates a validated synthesis and may replace the completed
            tool-call pairs it covers. This is separate from periodic synthesis and session-wide Auto Compact.
          </span>
        </span>
      </label>
    </div>
  );
}

function FrontierContinuityProtection({
  keepFullToolTranscript,
  periodicSynthesis,
  toolCallCompaction,
  onChange,
}: {
  keepFullToolTranscript: boolean;
  periodicSynthesis: boolean;
  toolCallCompaction: boolean;
  onChange: (patch: {
    frontierKeepFullToolTranscript?: boolean;
    frontierPeriodicSynthesis?: boolean;
    frontierToolCallCompaction?: boolean;
  }) => void;
}) {
  const preset = frontierContinuityPreset(
    keepFullToolTranscript,
    periodicSynthesis,
    toolCallCompaction,
  );
  const presetOptions = [
    { value: "aggressive" as const, label: "Aggressive" },
    { value: "balanced" as const, label: "Balanced" },
    { value: "light" as const, label: "Light" },
    { value: "off" as const, label: "Off" },
    ...(preset === "custom"
      ? [{ value: "custom" as const, label: "Custom", disabled: true }]
      : []),
  ];

  const applyPreset = (next: FrontierContinuityPreset) => {
    if (next === "custom") return;
    const values = FRONTIER_CONTINUITY_PRESETS[next];
    onChange({
      frontierKeepFullToolTranscript: values.keepFullToolTranscript,
      frontierPeriodicSynthesis: values.periodicSynthesis,
      frontierToolCallCompaction: values.toolCallCompaction,
    });
  };

  const active = preset;
  const toolCallCompactionDisabled = active === "off";

  return (
    <div data-frontier-continuity-protection data-frontier-continuity-preset={preset} className="pt-1">
      <p className="mb-1.5 text-ui leading-snug text-[var(--text-secondary)]">
        Frontier continuity controls what context is retained and whether Code Dweller creates proactive synthesis
        checkpoints. Auto Compact remains session-wide and independent: immediately before it rebuilds context,
        Code Dweller always creates one fresh synthesis and carries it with prior syntheses plus the recent raw tail.
      </p>
      <div data-model-control-select="frontierContinuityPreset">
        <Dropdown
          value={preset}
          onChange={(next) => applyPreset(next as FrontierContinuityPreset)}
          triggerClassName="h-9 rounded-panel px-3 text-body"
          options={presetOptions}
        />
      </div>
      <p className="mt-1.5 text-ui leading-snug text-[var(--text-muted)]">
        {FRONTIER_CONTINUITY_PRESET_COPY[preset]}
      </p>

      <label data-frontier-keep-full-tool-transcript className="mt-2.5 flex items-start gap-2">
        <input
          type="checkbox"
          aria-label="Keep full Frontier tool transcript"
          checked={keepFullToolTranscript}
          onChange={(event) =>
            onChange({ frontierKeepFullToolTranscript: event.currentTarget.checked })
          }
          className="mt-[2px] h-4 w-4 shrink-0 accent-[var(--accent-gold)]"
        />
        <span className="min-w-0">
          <span className="block text-body font-semibold text-[var(--text-primary)]">
            Keep full tool transcript
          </span>
          <span className="mt-0.5 block text-ui leading-snug text-[var(--text-muted)]">
            {keepFullToolTranscript
              ? "Keep exact Frontier tool calls and results resident until an enabled compaction mechanism replaces them."
              : "Carry compact, addressable evidence in active context; exact tool outputs remain durably retrievable by tool-call ID."}
          </span>
        </span>
      </label>

      <label data-frontier-periodic-synthesis className="mt-2.5 flex items-start gap-2">
        <input
          type="checkbox"
          aria-label="Frontier Periodic Synthesis"
          checked={periodicSynthesis}
          onChange={(event) =>
            onChange({ frontierPeriodicSynthesis: event.currentTarget.checked })
          }
          className="mt-[2px] h-4 w-4 shrink-0 accent-[var(--accent-gold)]"
        />
        <span className="min-w-0">
          <span className="block text-body font-semibold text-[var(--text-primary)]">
            Periodic Synthesis
          </span>
          <span className="mt-0.5 block text-ui leading-snug text-[var(--text-muted)]">
            {periodicSynthesis
              ? "Create a synthesis checkpoint after new conversation or work since the last checkpoint fills 25% of the model context window. Startup instructions and tool definitions do not count."
              : "No proactive percentage checkpoints. Auto Compact still creates its mandatory fresh synthesis immediately before rebuilding context."}
          </span>
        </span>
      </label>

      <label data-frontier-tool-call-compaction data-tool-call-compaction-disabled={toolCallCompactionDisabled} className="mt-2.5 flex items-start gap-2">
        <input
          type="checkbox"
          aria-label="Frontier Tool Call Compaction"
          checked={toolCallCompaction}
          disabled={active === "off"}
          onChange={(event) =>
            onChange({ frontierToolCallCompaction: event.currentTarget.checked })
          }
          className="mt-[2px] h-4 w-4 shrink-0 accent-[var(--accent-gold)]"
        />
        <span className="min-w-0">
          <span className="block text-body font-semibold text-[var(--text-primary)]">
            Tool Call Compaction
          </span>
          <span className="mt-0.5 block text-ui leading-snug text-[var(--text-muted)]">
            Under same-turn tool pressure, Code Dweller creates a validated synthesis and may replace the completed
            tool-call pairs it covers. This is separate from periodic synthesis and session-wide Auto Compact.
          </span>
        </span>
      </label>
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

function measuredPlacementForProfile(
  placements: MeasuredModelPlacement[],
  profile: ModelProfile,
  runtimeSignature: string,
): MeasuredModelPlacement | null {
  const matchesProfile = (placement: MeasuredModelPlacement) =>
    samePlacementProfile(placement.profile, profile);
  const currentRuntime = placements.find((placement) =>
    placement.runtimeSignature === runtimeSignature && matchesProfile(placement));
  if (currentRuntime) return currentRuntime;
  const previousRuntime = placements.find((placement) =>
    !placement.runtimeSignature && matchesProfile(placement));
  return previousRuntime
    ? { ...previousRuntime, source: "measured-load-legacy" }
    : null;
}

// Profiles that llama-fit-params cannot plan a pre-load placement for. These
// mirror the backend guard in plan_fit_print so the UI never issues a request
// that is guaranteed to fail.
function fitPrintPreloadUnsupportedReason(profile: ModelProfile): string | null {
  if (effectiveSplitMode(profile) === "tensor") {
    return "Pre-load planning unavailable: llama.cpp fit-params does not support tensor split mode. Fit is unverified.";
  }
  if (profile.specType && profile.specType !== "disabled") {
    return "Pre-load planning unavailable: llama-fit-params does not include draft/MTP allocations. Fit is unverified.";
  }
  if (profile.mmproj) {
    return "Pre-load planning skipped: fit-print does not support local mmproj placement for this profile.";
  }
  if (profile.embeddingMode || profile.embeddingModelId) {
    return "Pre-load planning skipped: fit-print does not support embedding placement for this profile.";
  }
  return null;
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
