import { Fragment, useEffect, useRef, useState, type ButtonHTMLAttributes, type ReactNode } from "react";
import { Brain, Cpu, Download, Eye, ExternalLink, Folder, KeyRound, LogIn, MessageCircle, Mic, Pause, Play, Power, QrCode, RefreshCw, Search, ShieldCheck, Star, Volume2, Wrench, X } from "lucide-react";
import { useFavoritesStore } from "../stores/favoritesStore";
import { openUrl } from "@tauri-apps/plugin-opener";
import { ActiveModelIndicator } from "./ActiveModelIndicator";
import { Dropdown } from "./ui/Dropdown";
import type { FrontierProviderCard, FrontierProviderId } from "../ipc/frontier";
import { deleteLocalModel, planFitPrint } from "../ipc/modelControl";
import type { HuggingFaceExplorerResult, MeasuredModelPlacement, ModelDownloadProgress } from "../ipc/modelControl";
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
import { useActiveModelStore } from "../stores/activeModelStore";
import { useMessagingStore } from "../stores/messagingStore";
import { useChatHistoryStore } from "../stores/chatHistoryStore";
import { useSubscription } from "../hooks/useSubscription";
import { useTts } from "../hooks/useTts";
import { useTransitionLifecycle } from "../diagnostics/transitionInstrumentation";
import { buildVramMeterRows, vramPanelCopy, isComponentizedPlacement } from "./modelVramProjection";
import { MAX_SPEC_DRAFT_N_MAX, MIN_SPEC_DRAFT_N_MAX, normalizeOptionalInteger, normalizeSpecDraftNMax, SPEC_TYPE_OPTIONS } from "./modelControlSettings";
import { ParserProfilesPanel } from "./mcc/ParserProfilesPanel";
import { McpServersSection } from "./McpServersPanel";
import { inferenceActivateFrontierModel, inferenceActivateSubscriptionModel, inferenceClearRoute, inferenceGetStatus } from "../ipc/inference";
import type { FrontierPrice } from "../ipc/frontier";
import { connectTavily, disconnectTavily, getTavilyState, type TavilyIntegrationState } from "../ipc/tavily";
import { connectBrave, disconnectBrave, getBraveState, getDuckDuckGoState, installDuckDuckGo, type WebSearchIntegrationState } from "../ipc/webSearch";
import { messagingInstallBridge } from "../ipc/messaging";
import { dependencyAttributions, installDependency, uninstallDependency, type DepAttribution, type DepInstallProgress } from "../ipc/deps";
import { useDependencyInstall, formatDepProgress } from "../hooks/useDependencyInstall";

type ModelControlTab = "Local" | "Explorer" | "Frontier" | "Integrations" | "Parser";
type ModelRole = "caveman" | "subagent" | "both";

interface UnifiedFrontierModel {
  fmId: string;
  id: string;
  name: string;
  providerId: string;
  providerLabel: string;
  contextWindow: number;
  kind: "api-key" | "subscription";
  pricing?: FrontierPrice;
}

const DEFAULT_MODEL_ROLE: ModelRole = "both";

// The main-agent role is labeled with the user's chosen agent name.
const modelRoleOptions = (agentName: string): Array<{ value: ModelRole; label: string; description: string }> => [
  { value: "caveman", label: agentName, description: "Main chat model with CAVEMAN.md injected as system prompt." },
  { value: "subagent", label: "Sub-agent", description: "Reserved for spawned sub-agent work." },
  { value: "both", label: "Both", description: "Main chat and sub-agents share this model." },
];
type Tone = "accent" | "blue" | "gold" | "green" | "red" | "amber" | "muted";

const toneVar: Record<Tone, string> = {
  accent: "var(--mode-accent)",
  blue: "var(--accent-blue)",
  gold: "var(--accent-gold)",
  green: "var(--status-green)",
  red: "var(--status-red)",
  amber: "var(--status-amber)",
  muted: "var(--text-muted)",
};

const toneRgb: Record<Tone, string> = {
  accent: "var(--mode-accent-rgb)",
  blue: "79, 157, 217",
  gold: "201, 168, 76",
  green: "61, 186, 110",
  red: "217, 85, 85",
  amber: "217, 144, 58",
  muted: "61, 90, 122",
};

const toneAlpha = (tone: Tone, alpha: number) => `rgba(${toneRgb[tone]}, ${alpha})`;

const formatErrorMessage = (error: unknown, fallback: string) => {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) {
    return String((error as { message?: unknown }).message);
  }
  return typeof error === "string" ? error : fallback;
};

export function ModelControlCenter() {
  useTransitionLifecycle("ModelControlCenter");
  // Keeps the local sidecar status (library status dots, Loaded badge) live
  // while the MCC is open — previously driven by the header model indicator.
  useModelPoller();
  const [activeTab, setActiveTab] = useState<ModelControlTab>("Local");
  const refresh = useModelControlStore((state) => state.refresh);
  const error = useModelControlStore((state) => state.error);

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
          <div data-session-title="Model Control Center" className="min-w-[260px] text-[14.5px] font-semibold text-[var(--text-primary)]">
            Model Control Center
          </div>
          <TabSwitcher activeTab={activeTab} onChange={setActiveTab} />
          <RuntimeLanePill />
          <div className="ml-auto flex items-center gap-2">
            {error && <span className="max-w-[360px] truncate text-[11px] font-semibold text-[var(--status-red)]">{error}</span>}
            <ActiveModelIndicator />
          </div>
        </header>
        <ModelControlDomProof />
        {activeTab === "Local" && <LocalModelPanel />}
        {activeTab === "Explorer" && <ExplorerPanel />}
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
  const selected = state?.models.find((model) => model.id === selectedModelId) ?? state?.models.find((model) => !model.isMmproj) ?? null;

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

function RuntimeLanePill() {
  const runtime = useModelControlStore((store) => store.state?.runtime ?? null);
  if (!runtime) return null;
  const ffmpegMissing = !runtime.ffmpegAvailable;
  return (
    <div
      data-runtime-lane-pill="true"
      data-runtime-lane={runtime.resolved.lane}
      data-runtime-binary={runtime.resolved.binaryFile}
      data-ffmpeg-available={runtime.ffmpegAvailable}
      title={runtime.resolved.reason}
      className="mono flex h-12 items-center gap-3 rounded-[11px] border border-[var(--border)] bg-[rgba(22,22,25,0.5)] px-4 text-[12px] font-semibold text-[var(--text-secondary)]"
    >
      <span className="text-[var(--mode-accent)]">{runtime.resolved.laneLabel}</span>
      <span className={ffmpegMissing ? "text-[var(--status-amber)]" : "text-[var(--status-green)]"}>
        ffmpeg {ffmpegMissing ? "missing" : "ok"}
      </span>
      <span>parallel {runtime.recommendedParallel}</span>
    </div>
  );
}

function TabSwitcher({ activeTab, onChange }: { activeTab: ModelControlTab; onChange: (tab: ModelControlTab) => void }) {
  const tabs: ModelControlTab[] = ["Local", "Explorer", "Frontier", "Integrations", "Parser"];
  return (
    <div data-model-switcher className="grid h-12 w-[525px] grid-cols-5 rounded-[14px] border border-[var(--border)] bg-[rgba(16,16,18,0.5)] p-1">
      {tabs.map((tab) => (
        <button
          key={tab}
          type="button"
          data-model-control-tab={tab}
          data-active={activeTab === tab}
          onClick={() => onChange(tab)}
          className={`rounded-[10px] border-0 bg-transparent text-[14px] font-semibold transition ${
            activeTab === tab
              ? "bg-[rgba(28,28,32,0.78)] text-[var(--text-primary)] shadow-[inset_0_0_0_1px_rgba(var(--mode-accent-rgb),0.2)]"
              : "text-[var(--text-muted)]"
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
  const unloadActiveModel = useModelControlStore((store) => store.unloadActiveModel);
  const selectEmbeddingModel = useModelControlStore((store) => store.selectEmbeddingModel);
  const refresh = useModelControlStore((store) => store.refresh);
  const generationParams = useChatHistoryStore((store) => store.generationParams);
  const updateGenerationParams = useChatHistoryStore((store) => store.updateGenerationParams);
  const loadGenerationParamsFromDisk = useChatHistoryStore((store) => store.loadGenerationParamsFromDisk);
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
  const [selectedFrontierModelId, setSelectedFrontierModelId] = useState<string | null>(null);
  const [frontierActivating, setFrontierActivating] = useState(false);
  const [frontierRolePromptModel, setFrontierRolePromptModel] = useState<UnifiedFrontierModel | null>(null);
  const [frontierPendingRole, setFrontierPendingRole] = useState<ModelRole>(DEFAULT_MODEL_ROLE);
  const frontierProviders = useFrontierStore((store) => store.providers);
  const refreshFrontier = useFrontierStore((store) => store.refresh);
  const { status: subscriptionStatus, models: subscriptionModels } = useSubscription();
  const { status: xaiSubscriptionStatus, models: xaiSubscriptionModels } = useSubscription("xai");
  const activeModelStatus = useActiveModelStore((store) => store.status);
  const cavemanReasoningEffort = usePreferencesStore((store) => store.preferences?.cavemanReasoningEffort ?? "medium");
  const subagentReasoningEffort = usePreferencesStore((store) => store.preferences?.subagentReasoningEffort ?? "medium");
  const updatePreferences = usePreferencesStore((store) => store.updatePreferences);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName?.trim() || "Caveman");
  const roleOptions = modelRoleOptions(agentName);

  const { favorites, toggle: toggleFavorite } = useFavoritesStore();

  useEffect(() => {
    void loadGenerationParamsFromDisk();
    void refreshFrontier();
  // Run once on mount.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Sync loaded role from profile when selected model changes.
  useEffect(() => {
    if (profile.role && (profile.role === "caveman" || profile.role === "subagent" || profile.role === "both")) {
      setLoadedModelRole(profile.role as ModelRole);
      setPendingLoadRole(profile.role as ModelRole);
    } else {
      setPendingLoadRole(DEFAULT_MODEL_ROLE);
    }
  }, [profile.role]);
  const models = state?.models ?? [];
  const sortedModels = [...models].sort((a, b) => {
    const af = favorites.has(a.id) ? 0 : 1;
    const bf = favorites.has(b.id) ? 0 : 1;
    if (af !== bf) return af - bf;
    return b.lastModified.localeCompare(a.lastModified);
  });
  const selected = models.find((model) => model.id === selectedModelId) ?? sortedModels.find((model) => !model.isMmproj) ?? null;
  const filtered = sortedModels.filter((model) => model.id.toLowerCase().includes(query.toLowerCase()));
  const layerCount = selected?.layerCount ?? 1;
  const offloadLayers = Math.max(0, Math.min(Number(profile.nGpuLayers ?? 0), layerCount));
  const gpuCount = state?.hardware.gpus.length ?? 0;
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

  const ejectModel = async () => {
    await unloadActiveModel();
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

  const loadWithRole = async (role: ModelRole) => {
    setRolePromptOpen(false);
    setPendingLoadRole(role);
    setLoading(true);
    setLoadProgress(1);
    const progressTimer = window.setInterval(() => {
      setLoadProgress((v) => Math.min(v + 3, 95));
    }, 200);
    try {
      // Persist role into profile before loading so it's saved on disk.
      updateProfile({ role });
      await loadSelectedModel();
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
  const connectedFrontierModels: UnifiedFrontierModel[] = [
    ...frontierProviders.flatMap((p) =>
      p.connected && p.kind === "api-key"
        ? p.models.map((m) => ({
            fmId: `frontier:${p.id}:${m.id}`,
            id: m.id,
            name: m.name,
            providerId: p.id,
            providerLabel: p.label,
            contextWindow: m.contextWindow,
            kind: "api-key" as const,
            pricing: m.pricing,
          }))
        : []
    ),
    ...(subscriptionStatus?.connected
      ? subscriptionModels.map((m) => ({
          fmId: `frontier:chatgpt:${m.id}`,
          id: m.id,
          name: m.label,
          providerId: "chatgpt",
          providerLabel: "ChatGPT Subscription",
          contextWindow: m.context_window,
          kind: "subscription" as const,
          pricing: undefined,
        }))
      : []),
    ...(xaiSubscriptionStatus?.connected
      ? xaiSubscriptionModels.map((m) => ({
          fmId: `frontier:xai:${m.id}`,
          id: m.id,
          name: m.label,
          providerId: "xai" as const,
          providerLabel: "Grok Subscription",
          contextWindow: m.context_window,
          kind: "subscription" as const,
          pricing: undefined,
        }))
      : []),
  ];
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
    setFrontierPendingRole(DEFAULT_MODEL_ROLE);
  };

  const activateFrontierWithRole = async (model: UnifiedFrontierModel, role: ModelRole) => {
    setFrontierRolePromptModel(null);
    setFrontierActivating(true);
    try {
      if (model.kind === "subscription") {
        await inferenceActivateSubscriptionModel(model.id, role, model.providerId);
      } else {
        await inferenceActivateFrontierModel(model.providerId, model.id, model.contextWindow || 128000, role);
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
      await inferenceClearRoute();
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
      <div
        role="presentation"
        style={{ position: "fixed", inset: 0, zIndex: 1000, display: "flex", alignItems: "center", justifyContent: "center", background: "rgba(0,0,0,0.55)" }}
        onClick={() => setFrontierRolePromptModel(null)}
      >
        <div
          role="dialog"
          aria-modal="true"
          aria-labelledby="frontier-role-title"
          style={{ width: 420, maxWidth: "calc(100vw - 32px)" }}
          className="rounded-[12px] border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-6 shadow-[0_24px_80px_rgba(0,0,0,0.45)]"
          onClick={(e) => e.stopPropagation()}
        >
          <div id="frontier-role-title" className="mb-1 text-[15px] font-bold text-[var(--text-primary)]">Activate model for</div>
          <div className="mono mb-4 text-[11px] text-[var(--text-muted)]">{frontierRolePromptModel.name}</div>
          <div className="flex flex-col gap-2">
            {roleOptions.map((option) => (
              <button
                key={`frontier-role-${option.value}`}
                type="button"
                disabled={frontierActivating}
                onClick={() => void activateFrontierWithRole(frontierRolePromptModel, option.value)}
                className={`rounded-[8px] border px-4 py-3 text-left transition ${
                  frontierPendingRole === option.value
                    ? "border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(231,229,224,0.11)]"
                    : "border-[var(--border)] bg-transparent hover:bg-[rgba(231,229,224,0.05)]"
                }`}
              >
                <div className="flex items-center gap-2">
                  <span className="text-[13px] font-semibold text-[var(--text-primary)]">{option.label}</span>
                  {option.value === DEFAULT_MODEL_ROLE && (
                    <span className="mono rounded-[4px] bg-[rgba(var(--mode-accent-rgb),0.15)] px-1.5 py-0.5 text-[9px] font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]">Default</span>
                  )}
                </div>
                <div className="mono mt-0.5 text-[10.5px] text-[var(--text-muted)]">{option.description}</div>
              </button>
            ))}
          </div>
          <div className="mt-4 flex justify-end">
            <button type="button" onClick={() => setFrontierRolePromptModel(null)} className="mono rounded-[6px] border border-[var(--border)] bg-transparent px-3 py-1.5 text-[11px] text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.04)]">Cancel</button>
          </div>
        </div>
      </div>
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
          className="rounded-[12px] border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-6 shadow-[0_24px_80px_rgba(0,0,0,0.45)]"
          onClick={(e) => e.stopPropagation()}
        >
          <div id="model-delete-title" className="mb-1 text-[15px] font-bold text-[var(--text-primary)]">Permanently delete from your hard drive</div>
          <div className="mono mb-1 text-[11px] text-[var(--text-secondary)]">{selected.name}</div>
          <div className="mono mb-4 text-[10.5px] text-[var(--text-muted)]">{formatBytes(selected.sizeBytes)} on disk · this cannot be undone</div>
          {associatedMmproj && (
            <label className="mb-4 flex cursor-pointer items-center gap-2">
              <input type="checkbox" checked={deleteMmproj} onChange={(event) => setDeleteMmproj(event.currentTarget.checked)} />
              <span className="text-[11.5px] text-[var(--text-secondary)]">
                Also delete projector file <span className="mono text-[10px] text-[var(--text-muted)]">({associatedMmproj.id.split(/[\\/]/).pop()})</span>
              </span>
            </label>
          )}
          <div className="flex justify-end gap-2">
            <button
              type="button"
              disabled={deleting}
              onClick={() => setDeleteModalOpen(false)}
              className="mono rounded-[6px] border border-[var(--border)] bg-transparent px-3 py-1.5 text-[11px] text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50"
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
          className="rounded-[12px] border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-6 shadow-[0_24px_80px_rgba(0,0,0,0.45)]"
          onClick={(e) => e.stopPropagation()}
        >
          <div id="model-role-title" className="mb-1 text-[15px] font-bold text-[var(--text-primary)]">Load model for</div>
          <div className="mono mb-4 text-[11px] text-[var(--text-muted)]">{selected.name}</div>
          <div className="flex flex-col gap-2">
            {roleOptions.map((option) => (
              <button
                key={`role-${option.value}`}
                type="button"
                onClick={() => void loadWithRole(option.value)}
                className={`rounded-[8px] border px-4 py-3 text-left transition ${
                  pendingLoadRole === option.value
                    ? "border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(231,229,224,0.11)]"
                    : "border-[var(--border)] bg-transparent hover:bg-[rgba(231,229,224,0.05)]"
                }`}
              >
                <div className="flex items-center gap-2">
                  <span className="text-[13px] font-semibold text-[var(--text-primary)]">{option.label}</span>
                  {option.value === DEFAULT_MODEL_ROLE && (
                    <span className="mono rounded-[4px] bg-[rgba(var(--mode-accent-rgb),0.15)] px-1.5 py-0.5 text-[9px] font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]">Default</span>
                  )}
                </div>
                <div className="mono mt-0.5 text-[10.5px] text-[var(--text-muted)]">{option.description}</div>
              </button>
            ))}
          </div>
          <div className="mt-4 flex justify-end">
            <button type="button" onClick={() => setRolePromptOpen(false)} className="mono rounded-[6px] border border-[var(--border)] bg-transparent px-3 py-1.5 text-[11px] text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.04)]">Cancel</button>
          </div>
        </div>
      </div>
    )}
    <div className="grid min-h-0 flex-1 grid-cols-[300px_minmax(0,1fr)] overflow-hidden" data-model-control-local>
      <aside className="min-h-0 p-2">
        <div className="flex h-full flex-col overflow-hidden rounded-[10px] border border-[var(--glass-border-hi)] bg-[rgba(28,28,32,0.5)] shadow-[0_18px_44px_rgba(0,0,0,0.28)]">
          <div className="flex items-center gap-2 px-3 py-3">
            <Folder size={13} className="text-[var(--mode-accent)]" />
            <span className="mono text-[10px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">Local Models</span>
            <span data-model-library-count className="mono ml-auto text-[10px] text-[var(--text-muted)]">
              {models.length}
            </span>
          </div>
          <label className="mx-2 mb-2 flex h-9 items-center gap-2 rounded-[8px] border border-[var(--border)] bg-[rgba(16,16,18,0.34)] px-3">
            <Search size={12} className="shrink-0 text-[var(--text-muted)]" />
            <input
              value={query}
              onChange={(event) => setQuery(event.currentTarget.value)}
              placeholder="Search models..."
              className="min-w-0 flex-1 border-0 bg-transparent text-[11.5px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </label>
          <div className="rail-scroll flex-1 overflow-auto px-2 pb-3">
            {filtered.map((model) => {
              const isFav = favorites.has(model.id);
              return (
                <div key={model.id} className="group relative mb-1.5">
                  <button
                    type="button"
                    data-model-library-row={model.id}
                    data-active={model.id === selected?.id}
                    onClick={() => { setSelectedFrontierModelId(null); void selectModel(model.id); }}
                    className={`w-full rounded-[8px] border px-3 py-2.5 text-left transition ${
                      model.id === selected?.id && !selectedFrontierModelId
                        ? "border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(231,229,224,0.09)]"
                        : "border-transparent bg-transparent hover:bg-[rgba(231,229,224,0.05)]"
                    }`}
                  >
                    <div className="flex items-center gap-2 pr-4">
                      <StatusDot
                        tone={state?.inferenceStatus.loaded && model.id.replace(/\\/g, "/") === state.inferenceStatus.modelId.replace(/\\/g, "/") ? "green" : "muted"}
                        pulse={state?.inferenceStatus.loaded && model.id.replace(/\\/g, "/") === state.inferenceStatus.modelId.replace(/\\/g, "/")}
                      />
                      <span className="mono min-w-0 flex-1 truncate text-[11px] font-bold text-[var(--text-primary)]">{model.name}</span>
                      <Badge tone={model.isMmproj ? "amber" : "blue"}>{model.isMmproj ? "MMPROJ" : model.quant}</Badge>
                    </div>
                    <div className="mono mt-1.5 flex items-center justify-between text-[9.5px] text-[var(--text-muted)]">
                      <span>{formatBytes(model.sizeBytes)}</span>
                      <span>
                        {state?.inferenceStatus.loaded && model.id.replace(/\\/g, "/") === state.inferenceStatus.modelId.replace(/\\/g, "/")
                          ? (roleOptions.find((o) => o.value === loadedModelRole)?.label ?? "Both")
                          : formatDate(model.lastModified)}
                      </span>
                    </div>
                  </button>
                  <button
                    type="button"
                    onClick={(e) => { e.stopPropagation(); toggleFavorite(model.id); }}
                    className={`absolute right-2 top-2 flex h-5 w-5 items-center justify-center rounded-[5px] transition ${isFav ? "opacity-100" : "opacity-0 group-hover:opacity-60 hover:!opacity-100"}`}
                    title={isFav ? "Remove from favorites" : "Add to favorites"}
                  >
                    <Star size={11} fill={isFav ? "var(--accent-gold)" : "none"} stroke={isFav ? "var(--accent-gold)" : "var(--text-muted)"} />
                  </button>
                </div>
              );
            })}
            {connectedFrontierModels.length > 0 && (
              <>
                <div className="mono mx-1 mb-2 mt-4 text-[9px] font-semibold uppercase tracking-[2px] text-[var(--mode-accent)] opacity-70">Frontier</div>
                {connectedFrontierModels.map((model) => {
                  const isActive = activeFrontierFmId === model.fmId;
                  const isSelected = selectedFrontierModelId === model.fmId;
                  return (
                    <button
                      key={model.fmId}
                      type="button"
                      data-model-library-row={model.fmId}
                      onClick={() => setSelectedFrontierModelId(model.fmId)}
                      className={`mb-1.5 w-full rounded-[8px] border px-3 py-2.5 text-left transition ${
                        isSelected
                          ? "border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(231,229,224,0.09)]"
                          : "border-transparent bg-transparent hover:bg-[rgba(231,229,224,0.05)]"
                      }`}
                    >
                      <div className="flex items-center gap-2">
                        <StatusDot tone={isActive ? "green" : "muted"} pulse={isActive} />
                        <span className="mono min-w-0 flex-1 truncate text-[11px] font-bold text-[var(--text-primary)]">{model.name}</span>
                        <Badge tone={model.kind === "subscription" ? "gold" : "accent"}>{model.kind === "subscription" ? "SUB" : "API"}</Badge>
                      </div>
                      <div className="mono mt-1.5 text-[9.5px] text-[var(--text-muted)]">{model.providerLabel}</div>
                    </button>
                  );
                })}
              </>
            )}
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
                <h1 className="m-0 min-w-0 truncate text-[18px] font-bold text-[var(--text-primary)]">{model.name}</h1>
                <Badge tone={isSub ? "gold" : "accent"}>{isSub ? "Subscription" : "API"}</Badge>
                <span className="mono text-[10px] text-[var(--text-muted)]">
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
              <div className="mono mb-5 text-[10px] text-[var(--text-secondary)]">{model.id}</div>
              {isActive && (
                <div className="inline-flex items-center gap-2 rounded-[6px] bg-[rgba(61,186,110,0.12)] px-3 py-1.5 mb-4">
                  <StatusDot tone="green" pulse />
                  <span className="mono text-[10px] font-semibold text-[var(--status-green)]">Active — inference routed to this model</span>
                </div>
              )}
              <PanelCard title="Model Info">
                <div className="grid grid-cols-[auto_1fr] gap-x-6 gap-y-2">
                  <span className="mono text-[10px] text-[var(--text-muted)]">Provider</span>
                  <span className="mono text-[10px] text-[var(--text-secondary)]">{model.providerLabel}</span>
                  <span className="mono text-[10px] text-[var(--text-muted)]">Access</span>
                  <span className="mono text-[10px] text-[var(--text-secondary)]">{isSub ? "ChatGPT subscription (OAuth)" : "API key"}</span>
                  <span className="mono text-[10px] text-[var(--text-muted)]">Context</span>
                  <span className="mono text-[10px] text-[var(--text-secondary)]">{(model.contextWindow ?? 0).toLocaleString()} tokens</span>
                  {model.pricing && (
                    <>
                      <span className="mono text-[10px] text-[var(--text-muted)]">Input</span>
                      <span className="mono text-[10px] text-[var(--text-secondary)]">${model.pricing.inputPerMillion.toFixed(2)} / M tokens</span>
                      <span className="mono text-[10px] text-[var(--text-muted)]">Output</span>
                      <span className="mono text-[10px] text-[var(--text-secondary)]">${model.pricing.outputPerMillion.toFixed(2)} / M tokens</span>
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
                          <span className="mono text-[10px] text-[var(--text-muted)]">Reasoning</span>
                          <span className="mono text-[10px] text-[var(--text-secondary)]">
                            {efforts.map((value) => REASONING_EFFORT_LABELS[value]).join(" · ")}
                          </span>
                        </>
                      );
                    }
                    return roleRows.map((row) => {
                      const effort = displayReasoningEffort(efforts, row.stored, model.id);
                      return (
                        <Fragment key={row.role}>
                          <span className="mono text-[10px] text-[var(--text-muted)]">{row.label} reasoning</span>
                          <div data-role-reasoning-effort={row.role} data-role-reasoning-value={effort}>
                            <Dropdown
                              value={effort}
                              triggerClassName="h-7 rounded-[6px] px-2 text-[11px]"
                              onChange={(value) =>
                                void updatePreferences(
                                  row.role === "subagent"
                                    ? { subagentReasoningEffort: value as ReasoningEffort }
                                    : { cavemanReasoningEffort: value as ReasoningEffort },
                                ).catch(() => undefined)
                              }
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
              <h1 className="m-0 min-w-0 truncate text-[18px] font-bold text-[var(--text-primary)]">{selected.name}</h1>
              <Badge tone="blue">GGUF</Badge>
              <span className="mono text-[10px] text-[var(--text-muted)]">
                {formatBytes(selected.sizeBytes)} · {selected.layerCount} layers · {selected.contextLength.toLocaleString()} ctx
              </span>
              {selectedModelLoaded && (
                <span className="mono text-[10px] text-[var(--text-secondary)]">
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
                <SmallButton tone="amber" onClick={() => void ejectModel()}>
                  Eject Model
                </SmallButton>
              )}
              <SmallButton
                tone="gold"
                filled
                onClick={handleLoad}
                disabled={loading || (selectedModelLoaded && !loadedProfileDirty) || Boolean(splitError)}
              >
                {loadButtonLabel}
              </SmallButton>
            </div>
            <div className="mono mb-5 truncate text-[10px] text-[var(--text-secondary)]">{selected.path}</div>
            <div className="grid max-w-[1720px] grid-cols-[minmax(0,1fr)_560px] gap-5">
              <div className="col-span-full flex min-w-0 flex-col gap-4">
                <PanelCard title={vramCopy.title}>
                  <VramMeters rows={vramRows} copy={vramCopy} />
                  {loading && (
                    <Meter label="Loading model…" value={`${loadProgress}%`} pct={loadProgress} />
                  )}
                </PanelCard>
                <PanelCard title="GPU Offload">
                  <div className="mb-3 flex items-center justify-between">
                    <span data-offload-layers className="mono text-[10px] text-[var(--text-secondary)]">
                      {offloadLayers} / {layerCount} layers
                    </span>
                    <span data-vram-projection={projectedVramMb} className="mono text-[10px] text-[var(--text-secondary)]">
                      projected {formatMb(projectedVramMb)}
                    </span>
                  </div>
                  <div className="grid h-4 gap-0.5" style={{ gridTemplateColumns: `repeat(${layerCount}, minmax(0, 1fr))` }}>
                    {Array.from({ length: layerCount }).map((_, index) => (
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
                    max={layerCount}
                    value={offloadLayers}
                    onChange={(event) => setOffloadLayers(Number(event.currentTarget.value))}
                    className="mt-3 w-full accent-[var(--accent-gold)]"
                  />
                  {(() => {
                    const gpus = state?.hardware.gpus ?? [];
                    if (gpus.length === 0) return null;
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
                          <span key={gpu.index} className="mono text-[10px] text-[var(--text-secondary)]">{gpu.name} · {perGpuLayers[i] ?? 0}</span>
                        ))}
                        <span className="mono text-[10px] text-[var(--text-secondary)]">CPU · {layerCount - offloadLayers}</span>
                      </div>
                    );
                  })()}
                </PanelCard>
              </div>
              <PanelCard title="Context + Placement">
                <ContextWindowControl
                  value={Number(profile.ctxSize ?? selected.contextLength)}
                  max={selected.contextLength}
                  onChange={(ctxSize) => updateProfile({ ctxSize })}
                  withheld={withheld}
                />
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
                  <p data-tensor-split-error className="mono m-0 text-[10px] font-semibold text-[var(--status-red)]">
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
                      <FieldNumber label="Parallel" value={Number(profile.parallel ?? 2)} min={1} max={16} step={1} onChange={(parallel) => updateProfile({ parallel: normalizeOptionalInteger(parallel, 1) })} />
                      <SelectRow
                        label="Speculative"
                        value={profile.specType ?? "disabled"}
                        options={[...SPEC_TYPE_OPTIONS]}
                        labels={["Disabled", "Draft Simple", "Draft MTP"]}
                        onChange={(specType) => updateProfile({ specType: (SPEC_TYPE_OPTIONS as readonly string[]).includes(specType) && specType !== "disabled" ? specType : "disabled" })}
                      />
                      {profile.specType && profile.specType !== "disabled" && (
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
                            options={["", ...(models.filter((m) => !m.isMmproj).map((m) => m.id))]}
                            labels={["None (embedded heads)", ...(models.filter((m) => !m.isMmproj).map((m) => m.name))]}
                            onChange={(specDraftModel) => updateProfile({ specDraftModel: specDraftModel || null })}
                          />
                        </>
                      )}
                      <FieldNumber label="Batch Size" value={Number(profile.batchSize ?? 2048)} min={1} max={8192} step={64} onChange={(batchSize) => updateProfile({ batchSize: normalizeOptionalInteger(batchSize, 1) })} />
                      <FieldNumber label="Micro Batch Size" value={Number(profile.ubatchSize ?? 512)} min={1} max={4096} step={32} onChange={(ubatchSize) => updateProfile({ ubatchSize: normalizeOptionalInteger(ubatchSize, 1) })} />
                    </div>
                    <div className="flex flex-col gap-3">
                      <SectionLabel>Compute</SectionLabel>
                      <FieldNumber label="Threads" value={Number(profile.threads ?? 0)} min={0} max={64} step={1} onChange={(threads) => updateProfile({ threads: threads > 0 ? normalizeOptionalInteger(threads, 1) : undefined })} />
                      <FieldNumber label="Seed" value={Number(profile.seed ?? -1)} min={-1} max={2147483647} step={1} onChange={(seed) => updateProfile({ seed: normalizeOptionalInteger(seed) })} />
                      <ToggleRow label="Embedding Mode" checked={Boolean(profile.embeddingMode)} onChange={(embeddingMode) => updateProfile({ embeddingMode })} />
                      <SectionLabel>Memory</SectionLabel>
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
                  ctxSize={Number(profile.ctxSize ?? selected.contextLength)}
                  onMaxTokensChange={(maxTokens) => updateGenerationParams({ maxTokens })}
                />
                <FieldNumber label="Top K" value={Number(generationParams.topK ?? 40)} min={0} max={500} step={1} onChange={(topK) => updateGenerationParams({ topK: normalizeOptionalInteger(topK, 0) })} />
                <FieldNumber label="Top P" value={Number(generationParams.topP ?? 0.95)} min={0} max={1} step={0.01} onChange={(topP) => updateGenerationParams({ topP })} />
                <FieldNumber label="Min P" value={Number(generationParams.minP ?? 0.05)} min={0} max={1} step={0.01} onChange={(minP) => updateGenerationParams({ minP })} />
                <FieldNumber label="Repeat Penalty" value={Number(generationParams.repeatPenalty ?? 1.1)} min={0} max={4} step={0.05} onChange={(repeatPenalty) => updateGenerationParams({ repeatPenalty })} />
                <FieldNumber label="Presence Penalty" value={Number(generationParams.presencePenalty ?? 0)} min={-2} max={2} step={0.05} onChange={(presencePenalty) => updateGenerationParams({ presencePenalty })} />
                <input
                  data-generation-stop-input
                  value={(generationParams.stop ?? []).join(", ")}
                  onChange={(event) => updateGenerationParams({ stop: event.currentTarget.value.split(",").map((item) => item.trim()).filter(Boolean) })}
                  placeholder="Stop strings, comma separated"
                  className="h-9 w-full rounded-[8px] border border-[var(--border)] bg-[rgba(28,28,32,0.72)] px-3 text-[12px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
                />
              </PanelCard>
            </div>
          </>
        ) : (
          !selectedFrontierModelId && (
            <div className="rounded-[10px] border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-8 text-[13px] text-[var(--text-secondary)]">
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
      <p data-vram-cpu-only className="mono m-0 text-[10px] text-[var(--text-muted)]">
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
      <p className="mono m-0 pt-1 text-[10px] text-[var(--text-muted)]">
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
        <div className="mono mb-1 text-[10px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Tensor Split</div>
        <p className="mono m-0 text-[10px] text-[var(--text-muted)]">CPU-only mode. Tensor split is unavailable.</p>
      </div>
    );
  }

  if (gpus.length === 1) {
    return (
      <div data-tensor-split-control data-tensor-split-mode="single" data-tensor-split-row-count={1}>
        <div className="mono mb-1 text-[10px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Tensor Split</div>
        <p className="mono m-0 text-[10px] text-[var(--text-muted)]">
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
      <div className="mono mb-1 text-[10px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Tensor Split</div>
      <div className="grid grid-cols-2 gap-2">
        {gpus.map((gpu, index) => (
          <label key={gpu.index} className="grid grid-cols-[1fr_72px] items-center gap-2">
            <span className="truncate text-[11.5px] font-semibold text-[var(--text-primary)]">{gpu.name}</span>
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
              className="h-8 rounded-[7px] border border-[var(--border)] bg-[rgba(28,28,32,0.72)] px-2 text-right text-[12px] font-semibold text-[var(--text-primary)] outline-none"
            />
          </label>
        ))}
      </div>
      {invalid && (
        <p className="mono m-0 pt-1 text-[10px] text-[var(--status-red)]">
          Enter one finite non-negative value per detected GPU.
        </p>
      )}
    </div>
  );
}

function ExplorerPanel() {
  const query = useModelControlStore((store) => store.explorerQuery);
  const fitVramOnly = useModelControlStore((store) => store.fitVramOnly);
  const results = useModelControlStore((store) => store.explorerResults);
  const downloads = useModelControlStore((store) => store.downloads);
  const searchExplorer = useModelControlStore((store) => store.searchExplorer);
  const initDownloadProgress = useModelControlStore((store) => store.initDownloadProgress);
  const totalVramMb = useModelControlStore((store) => store.state?.hardware.totalVramMb ?? 0);
  const [draft, setDraft] = useState(query);

  useEffect(() => {
    initDownloadProgress();
  }, [initDownloadProgress]);

  useEffect(() => {
    void searchExplorer(query, fitVramOnly);
  }, [fitVramOnly, query, searchExplorer]);

  const activeDownloads = Object.values(downloads).filter(
    (download) =>
      download.status === "downloading" ||
      download.status === "resolving" ||
      download.status === "paused" ||
      download.status === "error",
  );

  return (
    <section className="min-h-0 flex-1 overflow-auto px-6 py-5" data-model-control-explorer>
      <div className="mb-4 flex items-center gap-3 rounded-[10px] border border-[rgba(79,157,217,0.22)] bg-[rgba(79,157,217,0.05)] px-4 py-3">
        <Cpu size={13} className="text-[var(--accent-blue)]" />
        <SectionLabel tone="blue">Detected VRAM · {formatMb(totalVramMb)}</SectionLabel>
        <span data-hf-result-count={results.length} className="ml-auto inline-flex items-center gap-1.5 mono text-[10px] text-[var(--text-muted)]">
          <StatusDot tone="green" pulse />
          HuggingFace GGUF explorer · connected
        </span>
      </div>
      <div className="mb-4 grid grid-cols-[minmax(0,1fr)_180px] gap-3">
        <label className="flex h-10 min-w-0 items-center gap-2 rounded-[10px] border border-[var(--border)] bg-[rgba(22,22,25,0.6)] px-3">
          <Search size={13} className="shrink-0 text-[var(--text-muted)]" />
          <input
            value={draft}
            onChange={(event) => setDraft(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") void searchExplorer(draft, fitVramOnly);
            }}
            placeholder="Search HuggingFace GGUF models..."
            className="min-w-0 flex-1 border-0 bg-transparent text-[12.5px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
        </label>
        <button
          type="button"
          data-fit-vram-filter={fitVramOnly}
          onClick={() => void searchExplorer(draft, !fitVramOnly)}
          className={`rounded-[9px] border px-3 text-[12px] font-semibold transition ${
            fitVramOnly
              ? "border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)]"
              : "border-[var(--border)] bg-[rgba(22,22,25,0.6)] text-[var(--text-secondary)]"
          }`}
        >
          Fits VRAM
        </button>
      </div>
      <div className="grid grid-cols-[minmax(0,1fr)_320px] gap-5">
        <div className="flex min-w-0 flex-col gap-3">
          {results.map((model) => (
            <ExplorerModelCard key={model.id} model={model} />
          ))}
        </div>
        <DownloadViewer downloads={activeDownloads} />
      </div>
    </section>
  );
}

function CapabilityIcon({ icon: Icon, active, label }: { icon: typeof Eye; active: boolean; label: string }) {
  return (
    <span
      title={`${label}${active ? "" : " (not supported)"}`}
      data-capability={label.toLowerCase()}
      data-capability-active={active}
      className="flex h-6 w-6 items-center justify-center rounded-[6px] border"
      style={{
        borderColor: toneAlpha(active ? "gold" : "muted", active ? 0.42 : 0.2),
        background: toneAlpha(active ? "gold" : "muted", active ? 0.12 : 0.05),
        color: active ? toneVar.gold : toneVar.muted,
        opacity: active ? 1 : 0.5,
      }}
    >
      <Icon size={12} />
    </span>
  );
}

function ggufDescriptor(quantization?: string | null, name?: string) {
  if (quantization && quantization.trim() && quantization.toUpperCase() !== "GGUF") return quantization;
  return name ?? "GGUF";
}

function ExplorerModelCard({ model }: { model: HuggingFaceExplorerResult }) {
  const logos = useModelControlStore((store) => store.logos);
  const loadLogo = useModelControlStore((store) => store.loadLogo);
  const explorerFiles = useModelControlStore((store) => store.explorerFiles);
  const fileLoading = useModelControlStore((store) => Boolean(store.explorerFileLoading[model.id]));
  const fileError = useModelControlStore((store) => store.explorerFileErrors[model.id]);
  const loadGgufFiles = useModelControlStore((store) => store.loadGgufFiles);
  const startDownload = useModelControlStore((store) => store.startDownload);
  const downloads = useModelControlStore((store) => store.downloads);

  const logoKey = `${model.hfOrg}:${model.provider}:${model.family}`;
  const [logoFailed, setLogoFailed] = useState(false);
  const logo = logos[logoKey];
  const [filesOpen, setFilesOpen] = useState(false);
  const [downloadOpen, setDownloadOpen] = useState(false);
  const [selectedPath, setSelectedPath] = useState("");

  const files = explorerFiles[model.id] ?? [];
  const isRecommended = model.source === "recommended";

  useEffect(() => {
    void loadLogo(logoKey, model.hfOrg || model.provider, model.provider, model.family);
  }, [loadLogo, logoKey, model.hfOrg, model.provider, model.family]);

  useEffect(() => {
    if (files.length === 0 || selectedPath) return;
    const needle = model.quantization?.toLowerCase();
    const match = needle ? files.find((file) => file.name.toLowerCase().includes(needle)) : undefined;
    setSelectedPath((match ?? files[0]).path);
  }, [files, selectedPath, model.quantization]);

  const selectedFile = files.find((file) => file.path === selectedPath);
  const downloadId = `${model.id}:${selectedFile?.path ?? model.quantization ?? "gguf"}`;
  const progress = downloads[downloadId];
  const isDownloading =
    Boolean(progress) &&
    (progress.status === "downloading" || progress.status === "resolving" || progress.status === "paused");

  const openFiles = () => {
    setFilesOpen((open) => !open);
    void loadGgufFiles(model.id, model.hfRepo);
  };

  const openDownload = () => {
    setDownloadOpen((open) => !open);
    void loadGgufFiles(model.id, model.hfRepo);
  };

  const handleDownload = () => {
    void startDownload({
      downloadId,
      hfRepo: model.hfRepo,
      modelName: model.name,
      quantization: selectedFile ? selectedFile.quantization : model.quantization,
      filename: selectedFile?.path ?? null,
      sizeBytes: selectedFile?.sizeBytes ?? null,
    });
  };

  return (
    <article data-hf-result-row={model.id} className="rounded-[12px] border border-[var(--border)] bg-[rgba(22,22,25,0.52)] p-4">
      <div className="grid grid-cols-[44px_minmax(0,1fr)_auto] items-start gap-4">
        {logo && !logoFailed ? (
          <img
            src={logo}
            alt=""
            onError={() => setLogoFailed(true)}
            className="h-11 w-11 rounded-[8px] border border-[var(--border)] bg-[rgba(16,16,18,0.4)] object-contain p-1.5"
          />
        ) : (
          <div className="flex h-11 w-11 items-center justify-center rounded-[8px] border text-[15px] font-bold" style={{ borderColor: toneAlpha("blue", 0.45), background: toneAlpha("blue", 0.14), color: toneVar.blue }}>
            {(model.provider || model.family).slice(0, 1).toUpperCase()}
          </div>
        )}
        <div className="min-w-0">
          <div className="mb-1 flex flex-wrap items-center gap-2">
            <h2 className="m-0 text-[14px] font-semibold text-[var(--text-primary)]">{model.name}</h2>
            <Badge tone="blue">{model.family}</Badge>
            <Badge tone={model.fitsDetectedVram ? "green" : "amber"}>{model.fitsDetectedVram ? "Fits" : "Large"}</Badge>
          </div>
          <p className="m-0 text-[12px] leading-5 text-[var(--text-secondary)]">{model.description}</p>
          <div className="mt-3 flex flex-wrap items-center gap-2">
            {isRecommended && (
              <span className="flex items-center gap-1.5" data-capability-row>
                <CapabilityIcon icon={Eye} active={model.vision} label="Vision" />
                <CapabilityIcon icon={Wrench} active={model.tools} label="Tools" />
                <CapabilityIcon icon={Brain} active={model.reasoning} label="Reasoning" />
              </span>
            )}
            {selectedFile ? (
              <span className="mono text-[10.5px] text-[var(--text-secondary)]" title={selectedFile.name}>
                {ggufDescriptor(selectedFile.quantization, selectedFile.name)} · {formatBytes(selectedFile.sizeBytes)}
              </span>
            ) : (
              <>
                <Badge tone="blue">{model.quantization}</Badge>
                <span className="mono text-[10.5px] text-[var(--text-secondary)]">{model.requiredVramGb.toFixed(1)} GB VRAM</span>
              </>
            )}
          </div>
        </div>
        <div className="flex flex-col items-end gap-2">
          <SmallButton tone="blue" onClick={() => void openUrl(`https://huggingface.co/${model.hfRepo}`).catch(() => undefined)}>
            <span className="inline-flex items-center gap-1.5"><ExternalLink size={10} /> Model Card</span>
          </SmallButton>
          <SmallButton tone="gold" filled onClick={openDownload}>
            <span className="inline-flex items-center gap-1.5"><Download size={10} /> {isDownloading ? "Downloading…" : "Download"}</span>
          </SmallButton>
        </div>
      </div>

      {(model.quantizations.length > 0 || files.length > 0 || fileLoading) && (
        <button
          type="button"
          onClick={openFiles}
          className="mt-3 text-[11px] font-semibold text-[var(--mode-accent)] hover:underline"
        >
          {filesOpen ? "Hide GGUF files" : "Show GGUF files"}
        </button>
      )}

      {filesOpen && (
        <div className="mt-2 flex flex-col gap-1.5 rounded-[8px] border border-[var(--border)] bg-[rgba(16,16,18,0.35)] p-3" data-gguf-file-list>
          {fileLoading && <div className="mono text-[10.5px] text-[var(--text-muted)]">Loading GGUF files…</div>}
          {fileError && <div className="mono text-[10.5px] text-[var(--status-red)]">{fileError}</div>}
          {!fileLoading && files.length > 0
            ? files.map((file) => (
                <div key={file.path} className="flex items-center justify-between gap-3" title={file.name}>
                  <span className="mono min-w-0 flex-1 truncate text-[10.5px] text-[var(--text-secondary)]">{ggufDescriptor(file.quantization, file.name)}</span>
                  <span className="mono text-[10.5px] text-[var(--text-muted)]">{formatBytes(file.sizeBytes)}</span>
                </div>
              ))
            : !fileLoading &&
              model.quantizations.map((quant) => (
                <div key={quant.name} className="flex items-center justify-between gap-3">
                  <span className="mono text-[10.5px] text-[var(--text-secondary)]">{quant.name}{quant.recommended ? " · recommended" : ""}</span>
                  <span className="mono text-[10.5px] text-[var(--text-muted)]">{quant.vramGb.toFixed(1)} GB</span>
                </div>
              ))}
        </div>
      )}

      {downloadOpen && (
        <div className="mt-2 flex flex-wrap items-center gap-3 rounded-[8px] border border-[rgba(201,168,76,0.2)] bg-[rgba(201,168,76,0.05)] p-3" data-download-panel>
          {files.length > 0 ? (
            <Dropdown
              className="min-w-[260px] flex-1"
              value={selectedFile?.path ?? ""}
              onChange={setSelectedPath}
              placeholder="Choose a quantization…"
              triggerClassName="h-8 rounded-[7px] px-2 text-[11.5px]"
              options={[
                { value: "", label: "Choose a quantization…" },
                ...files.map((file) => ({
                  value: file.path,
                  label: `${ggufDescriptor(file.quantization, file.name)} · ${formatBytes(file.sizeBytes)}`,
                })),
              ]}
            />
          ) : fileLoading ? (
            <span className="mono text-[10.5px] text-[var(--text-muted)]">Loading GGUF file list…</span>
          ) : (
            <span className="mono text-[10.5px] text-[var(--text-secondary)]">Recommended quant: {model.quantization} · {model.requiredVramGb.toFixed(1)} GB</span>
          )}
          <SmallButton tone="gold" filled disabled={fileLoading || isDownloading} onClick={handleDownload}>
            <span className="inline-flex items-center gap-1.5"><Download size={10} /> {isDownloading ? "Downloading…" : "Download"}</span>
          </SmallButton>
        </div>
      )}
    </article>
  );
}

function formatEta(seconds?: number | null) {
  if (seconds == null || !Number.isFinite(seconds) || seconds <= 0) return null;
  const total = Math.round(seconds);
  const minutes = Math.floor(total / 60);
  const secs = total % 60;
  if (minutes >= 60) {
    const hours = Math.floor(minutes / 60);
    return `${hours}h ${minutes % 60}m left`;
  }
  return minutes > 0 ? `${minutes}m ${secs}s left` : `${secs}s left`;
}

function DownloadViewer({ downloads }: { downloads: ModelDownloadProgress[] }) {
  const pauseDownload = useModelControlStore((store) => store.pauseDownload);
  const resumeDownload = useModelControlStore((store) => store.resumeDownload);
  const cancelDownload = useModelControlStore((store) => store.cancelDownload);

  return (
    <aside className="sticky top-0 h-fit rounded-[12px] border border-[var(--border)] bg-[rgba(22,22,25,0.62)] p-4">
      <SectionLabel tone="gold">Download Viewer</SectionLabel>
      <div className="mt-3 flex flex-col gap-2" data-download-queue>
        {downloads.length === 0 ? (
          <div className="rounded-[10px] border border-[rgba(201,168,76,0.18)] bg-[rgba(201,168,76,0.06)] p-3 mono text-[10px] text-[var(--text-muted)]">
            No active downloads
          </div>
        ) : (
          downloads.map((download) => {
            const downloading = download.status === "downloading" || download.status === "resolving";
            const eta = formatEta(download.etaSeconds);
            return (
              <div key={download.downloadId} data-download-row={download.downloadId} className="rounded-[10px] border border-[rgba(201,168,76,0.18)] bg-[rgba(201,168,76,0.06)] p-3">
                <div className="flex items-center justify-between gap-2">
                  <span className="mono min-w-0 flex-1 truncate text-[11px] font-semibold text-[var(--text-primary)]" title={download.filename}>
                    {download.filename || download.modelName}
                  </span>
                  <span className="mono text-[10px] text-[var(--text-muted)]">
                    {download.totalBytes > 0 ? formatBytes(download.totalBytes) : "—"}
                  </span>
                </div>
                <Meter label={download.status} value={`${Math.round(download.percent)}%`} pct={download.percent} tone={download.status === "error" ? "red" : "gold"} />
                <div className="mt-1 flex items-center justify-between gap-2">
                  <span className="mono text-[9.5px] text-[var(--text-muted)]">
                    {formatBytes(download.downloadedBytes)} / {download.totalBytes > 0 ? formatBytes(download.totalBytes) : "—"}
                    {downloading && eta ? ` · ${eta}` : ""}
                    {download.status === "paused" ? " · paused" : ""}
                    {download.status === "error" ? " · failed" : ""}
                  </span>
                  <span className="flex items-center gap-1">
                    {downloading ? (
                      <IconButton title="Pause" onClick={() => void pauseDownload(download.downloadId)}><Pause size={11} /></IconButton>
                    ) : (
                      <IconButton title={download.status === "error" ? "Retry" : "Resume"} onClick={() => void resumeDownload(download.downloadId)}><Play size={11} /></IconButton>
                    )}
                    <IconButton title="Cancel" onClick={() => void cancelDownload(download.downloadId)}><X size={11} /></IconButton>
                  </span>
                </div>
                {download.status === "error" && download.error && (
                  <div className="mono mt-1 text-[9.5px] text-[var(--status-red)]">{download.error}</div>
                )}
              </div>
            );
          })
        )}
      </div>
    </aside>
  );
}

function IconButton({ title, onClick, children }: { title: string; onClick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      title={title}
      aria-label={title}
      onClick={onClick}
      className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[var(--border)] bg-[rgba(28,28,32,0.6)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
    >
      {children}
    </button>
  );
}

function FrontierPanel() {
  const providers = useFrontierStore((state) => state.providers);
  const refresh = useFrontierStore((state) => state.refresh);
  const isLoading = useFrontierStore((state) => state.isLoading);
  const isRefreshing = useFrontierStore((state) => state.isRefreshing);
  const error = useFrontierStore((state) => state.error);
  const statusMessage = useFrontierStore((state) => state.statusMessage);
  const { refresh: refreshSubscription, refreshModels: refreshSubscriptionModels, error: subscriptionError, statusMessage: subscriptionStatusMessage } = useSubscription();
  const bannerMessage = error ?? subscriptionError ?? statusMessage ?? subscriptionStatusMessage;
  const bannerTone = error || subscriptionError ? toneVar.red : toneVar.green;

  useEffect(() => {
    void refresh();
    void refreshSubscription();
    void refreshSubscriptionModels();
  }, [refresh, refreshSubscription, refreshSubscriptionModels]);

  return (
    <section
      className="min-h-0 flex-1 overflow-auto px-7 py-6"
      data-model-control-frontier
      data-frontier-panel
      data-frontier-card-count={providers.length}
      data-frontier-loading={isLoading}
      data-frontier-refreshing={isRefreshing}
    >
      <div className="mb-5">
        <h1 className="m-0 text-[18px] font-semibold text-[var(--text-primary)]">Frontier Models</h1>
        <p className="m-0 mt-1 max-w-[760px] text-[12.5px] leading-5 text-[var(--text-muted)]">Connect API keys or an existing subscription while keeping local models as the default runtime.</p>
        {bannerMessage && (
          <div className="mt-2 text-[11.5px] font-semibold" style={{ color: bannerTone }}>
            {bannerMessage}
          </div>
        )}
      </div>
      <div className="grid max-w-[1180px] grid-cols-[minmax(0,1fr)_320px] gap-5">
        <div className="flex min-w-0 flex-col gap-3">
          {providers.length === 0 ? (
            <div className="rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-4 text-[12px] font-semibold text-[var(--text-secondary)]" data-frontier-empty-state>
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
                  <div className="mono mt-1 text-[9px] font-semibold uppercase tracking-[2px] text-[var(--mode-accent)] opacity-70 first:mt-0">
                    {group.label}
                  </div>
                  {group.cards.map((provider) => (
                    <ProviderCard key={provider.id} provider={provider} />
                  ))}
                </div>
              ))
          )}
        </div>
        <PanelCard title="Routing Policy">
          <SelectRow label="Default" value="local-first" options={["local-first", "frontier-first"]} labels={["Local first", "Frontier first"]} onChange={() => undefined} />
          <SelectRow label="Fallback" value="openrouter" options={["openrouter", "none"]} labels={["OpenRouter", "None"]} onChange={() => undefined} />
          <div className="rounded-[8px] border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3" data-frontier-key-storage="keyring">
            <div className="flex items-center gap-2">
              <ShieldCheck size={13} className="text-[var(--mode-accent)]" />
              <span className="text-[12px] font-semibold text-[var(--text-primary)]">Key Storage</span>
            </div>
            <p className="m-0 mt-2 text-[11.5px] leading-5 text-[var(--text-secondary)]">Provider credentials are surfaced here only as connection state.</p>
          </div>
        </PanelCard>
      </div>
    </section>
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
          <h1 className="m-0 text-[18px] font-semibold text-[var(--text-primary)]">Integrations</h1>
          <p className="m-0 mt-1 max-w-[760px] text-[12.5px] leading-5 text-[var(--text-muted)]">{ttsState?.hardwareRecommendation ?? "Voice engines and messaging bridges load through managed sidecars."}</p>
        </div>
        <div className="mono rounded-[8px] border border-[var(--border)] bg-[rgba(16,16,18,0.45)] px-3 py-2 text-[10px] text-[var(--text-secondary)]">
          ffmpeg {ttsState?.ffmpegAvailable ? "ok" : "missing"} · bridge {messagingState?.sidecar.started ? "online" : "idle"}
        </div>
      </div>
      {(ttsStatusMessage || ttsError || bridgeError || messagingStatusMessage || tavilyError || tavilyState?.error || webSearchError || braveState?.error || duckDuckGoState?.error) && (
        <div className={`mb-3 text-[11.5px] font-semibold ${ttsError || bridgeError || tavilyError || tavilyState?.error || webSearchError || braveState?.error || duckDuckGoState?.error ? "text-[var(--status-amber)]" : "text-[var(--status-green)]"}`}>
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
              className="rounded-[11px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4"
            >
              <div className="flex items-start gap-3">
                <div
                  className="flex h-10 w-10 shrink-0 items-center justify-center rounded-[8px] border"
                  style={{
                    borderColor: toneAlpha(tavilyState?.connected ? "green" : "amber", 0.42),
                    background: toneAlpha(tavilyState?.connected ? "green" : "amber", 0.12),
                    color: tavilyState?.connected ? toneVar.green : toneVar.amber,
                  }}
                >
                  <Search size={15} />
                </div>
                <div className="min-w-0 flex-1">
                  <h3 className="m-0 truncate text-[13px] font-semibold text-[var(--text-primary)]">Tavily API</h3>
                  <div className="mono mt-1 text-[10px]" style={{ color: tavilyState?.connected ? toneVar.green : toneVar.amber }}>
                    {tavilyLoading ? "Checking connection" : tavilyState?.connected ? "Connected" : "Not connected"} · live web search
                  </div>
                  <p className="m-0 mt-2 text-[12px] leading-5 text-[var(--text-secondary)]">
                    Connect a Tavily API key for `tavily_search`. The key stays in secure keyring storage and is never returned to the renderer.
                  </p>
                  <div className="mt-2 flex flex-wrap gap-1">
                    <span className="rounded-[6px] border border-[var(--border)] px-2 py-1 text-[10px] text-[var(--text-secondary)]">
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
              className="rounded-[11px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4"
            >
              <div className="flex items-start gap-3">
                <div
                  className="flex h-10 w-10 shrink-0 items-center justify-center rounded-[8px] border"
                  style={{
                    borderColor: toneAlpha(braveState?.connected ? "green" : "amber", 0.42),
                    background: toneAlpha(braveState?.connected ? "green" : "amber", 0.12),
                    color: braveState?.connected ? toneVar.green : toneVar.amber,
                  }}
                >
                  <Search size={15} />
                </div>
                <div className="min-w-0 flex-1">
                  <h3 className="m-0 truncate text-[13px] font-semibold text-[var(--text-primary)]">Brave Search API</h3>
                  <div className="mono mt-1 text-[10px]" style={{ color: braveState?.connected ? toneVar.green : toneVar.amber }}>
                    {braveState?.connected ? "Connected" : "Not connected"} · independent web search API
                  </div>
                  <p className="m-0 mt-2 text-[12px] leading-5 text-[var(--text-secondary)]">
                    Connect a Brave API key for `brave_search`. The key is validated and stored in the secure keyring.
                  </p>
                  <div className="mt-2 flex flex-wrap gap-1">
                    <span className="rounded-[6px] border border-[var(--border)] px-2 py-1 text-[10px] text-[var(--text-secondary)]">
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
              className="rounded-[11px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4"
            >
              <div className="flex items-start gap-3">
                <div
                  className="flex h-10 w-10 shrink-0 items-center justify-center rounded-[8px] border"
                  style={{
                    borderColor: toneAlpha(duckDuckGoState?.connected ? "green" : "muted", 0.42),
                    background: toneAlpha(duckDuckGoState?.connected ? "green" : "muted", 0.12),
                    color: duckDuckGoState?.connected ? toneVar.green : toneVar.muted,
                  }}
                >
                  <Search size={15} />
                </div>
                <div className="min-w-0 flex-1">
                  <h3 className="m-0 truncate text-[13px] font-semibold text-[var(--text-primary)]">DuckDuckGo</h3>
                  <div className="mono mt-1 text-[10px]" style={{ color: duckDuckGoState?.connected ? toneVar.green : toneVar.muted }}>
                    {duckDuckGoState?.connected ? "Available" : "Python library missing"} · local Python bridge
                  </div>
                  <p className="m-0 mt-2 text-[12px] leading-5 text-[var(--text-secondary)]">
                    Enables `duckduckgo_search` when Python can import `duckduckgo_search.DDGS`.
                  </p>
                  <div className="mt-2 flex flex-wrap gap-1">
                    <span className="rounded-[6px] border border-[var(--border)] px-2 py-1 text-[10px] text-[var(--text-secondary)]">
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
              downloadLabel="~658 MB download"
              icon={<Cpu size={15} />}
              attribution={depAttributions.find((entry) => entry.component === "llama-runtime")}
            />
            <DependencyInstallCard
              componentId="chrome-headless"
              title="Headless Browser Engine"
              description="chrome-headless-shell, powering the browser-automation tools. Opt-in download into app data."
              downloadLabel="~270 MB download"
              icon={<Eye size={15} />}
              attribution={depAttributions.find((entry) => entry.component === "chrome-headless")}
            />
          </div>
          <McpServersSection />
          <div className="flex min-w-0 flex-col gap-3">
            <SectionLabel>Messaging Bridges</SectionLabel>
            {messagingBridges.length === 0 ? (
              <div className="rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-4 text-[12px] font-semibold text-[var(--text-secondary)]" data-messaging-empty-state>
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
              className="flex items-center justify-between gap-3 rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.42)] px-3 py-2 text-left"
            >
              <div className="min-w-0">
                <div className="text-[12px] font-semibold text-[var(--text-primary)]">Conversational voice replies</div>
                <div className="mono mt-0.5 text-[10px] text-[var(--text-muted)]">
                  Voice notes: rewrite the answer into natural speech before synthesis (falls back to plain text-to-speech).
                </div>
              </div>
              <span
                className="shrink-0 rounded-[6px] px-2 py-1 text-[10px] font-semibold"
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
              <div className="rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.5)] p-4 text-[12px] font-semibold text-[var(--text-secondary)]" data-tts-empty-state>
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
        <PanelCard title="Runtime">
          <div className="rounded-[8px] border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3" data-messaging-runtime-card="true">
            <div className="flex items-center gap-2">
              <MessageCircle size={14} className="text-[var(--mode-accent)]" />
              <span className="text-[12px] font-semibold text-[var(--text-primary)]">Node Bridge Sidecar</span>
            </div>
            <div className="mono mt-2 text-[10px] text-[var(--text-muted)]">
              {messagingState?.sidecar.localChannel ?? "127.0.0.1:0"} · Rust orchestrated · {messagingState?.sidecar.started ? "online" : "idle"} · spawns {messagingState?.sidecar.managedSpawnCount ?? 0}
            </div>
          </div>
          <div className="flex items-center gap-2 rounded-[8px] border border-[rgba(var(--mode-accent-rgb),0.16)] bg-[rgba(231,229,224,0.06)] p-3">
            <Volume2 size={14} className="text-[var(--mode-accent)]" />
            <div className="min-w-0">
              <div className="text-[12px] font-semibold text-[var(--text-primary)]">
                STT {ttsState?.settings.selectedSttEngine ?? "parakeet"} · TTS {ttsState?.settings.selectedTtsEngine ?? "kokoro"}
              </div>
              <div className="mono mt-1 text-[10px] text-[var(--text-muted)]">
                voice {ttsState?.settings.selectedVoice ?? "kokoro-0"} · {ttsState?.settings.speed?.toFixed(2) ?? "1.00"}× speed
              </div>
            </div>
          </div>
          <div className="rounded-[8px] border border-[rgba(201,168,76,0.18)] bg-[rgba(201,168,76,0.06)] p-3" data-tts-key-storage="keyring">
            <div className="flex items-center gap-2">
              <ShieldCheck size={13} className="text-[var(--accent-gold)]" />
              <span className="text-[12px] font-semibold text-[var(--text-primary)]">Key Storage</span>
            </div>
            <p className="m-0 mt-2 text-[11.5px] leading-5 text-[var(--text-secondary)]">Cloud cards only expose connection state.</p>
          </div>
        </PanelCard>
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
            className="w-full max-w-[460px] rounded-[14px] border border-[var(--glass-border)] bg-[rgba(17,17,20,0.98)] p-5 shadow-[0_20px_80px_rgba(0,0,0,0.45)]"
            onClick={(event) => event.stopPropagation()}
            data-messaging-token-modal={bridgeTokenModal}
          >
            <div className="flex items-start justify-between gap-3">
              <div>
                <div className="text-[15px] font-semibold text-[var(--text-primary)]">
                  Connect {bridgeTokenModal === "telegram" ? "Telegram" : "Discord"} bot
                </div>
                <div className="mt-1 text-[12px] leading-5 text-[var(--text-secondary)]">
                  {bridgeTokenModal === "telegram"
                    ? "Message @BotFather → /newbot → name it → copy the token (123456789:ABC…). The token is validated against Telegram before it is stored in the secure keyring."
                    : "Developer Portal → New Application → Bot → Reset Token (copy) → enable Message Content Intent → OAuth2 URL Generator (bot scope) → invite it or just DM the bot. The token is validated against Discord before it is stored in the secure keyring."}
                </div>
              </div>
              <button
                type="button"
                className="rounded-[8px] border border-[var(--border)] p-2 text-[var(--text-muted)]"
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
              <div className="mb-2 text-[11px] font-semibold uppercase tracking-[0.14em] text-[var(--text-muted)]">Bot Token</div>
              <input
                type="password"
                value={bridgeToken}
                onChange={(event) => setBridgeToken(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter") void handleBridgeTokenConnect();
                }}
                placeholder={bridgeTokenModal === "telegram" ? "123456789:ABC…" : "MTA…"}
                className="w-full rounded-[8px] border border-[var(--border)] bg-[rgba(12,12,14,0.85)] px-3 py-2 text-[12.5px] text-[var(--text-primary)] outline-none"
                autoFocus
              />
            </label>
            {bridgeError && <div className="mt-2 text-[11.5px] font-semibold text-[var(--status-amber)]">{bridgeError}</div>}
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
            className="w-full max-w-[460px] rounded-[14px] border border-[var(--glass-border)] bg-[rgba(17,17,20,0.98)] p-5 shadow-[0_20px_80px_rgba(0,0,0,0.45)]"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="flex items-start justify-between gap-3">
              <div>
                <div className="text-[15px] font-semibold text-[var(--text-primary)]">Connect Tavily</div>
                <div className="mt-1 text-[12px] leading-5 text-[var(--text-secondary)]">
                  Enter your Tavily API key. We validate it first, then store it in the same secure keyring flow used for API-backed providers.
                </div>
              </div>
              <button
                type="button"
                className="rounded-[8px] border border-[var(--border)] p-2 text-[var(--text-muted)]"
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
              <div className="mb-2 text-[11px] font-semibold uppercase tracking-[0.14em] text-[var(--text-muted)]">API Key</div>
              <input
                type="password"
                value={tavilyApiKey}
                onChange={(event) => {
                  setTavilyApiKey(event.target.value);
                  if (tavilyError) setTavilyError(null);
                }}
                placeholder="tvly-..."
                autoFocus
                className="w-full rounded-[10px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-3 py-2 text-[13px] text-[var(--text-primary)] outline-none"
              />
            </label>
            {(tavilyError || tavilyState?.error) && (
              <div className="mt-3 text-[11.5px] font-semibold text-[var(--status-amber)]">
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
            className="w-full max-w-[460px] rounded-[14px] border border-[var(--glass-border)] bg-[rgba(17,17,20,0.98)] p-5 shadow-[0_20px_80px_rgba(0,0,0,0.45)]"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="flex items-start justify-between gap-3">
              <div>
                <div className="text-[15px] font-semibold text-[var(--text-primary)]">Connect Brave Search API</div>
                <div className="mt-1 text-[12px] leading-5 text-[var(--text-secondary)]">
                  Enter your Brave Search API key. We validate it first, then store it in secure keyring storage.
                </div>
              </div>
              <button
                type="button"
                className="rounded-[8px] border border-[var(--border)] p-2 text-[var(--text-muted)]"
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
              <div className="mb-2 text-[11px] font-semibold uppercase tracking-[0.14em] text-[var(--text-muted)]">API Key</div>
              <input
                type="password"
                value={braveApiKey}
                onChange={(event) => {
                  setBraveApiKey(event.target.value);
                  if (webSearchError) setWebSearchError(null);
                }}
                placeholder="BSA..."
                autoFocus
                className="w-full rounded-[10px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-3 py-2 text-[13px] text-[var(--text-primary)] outline-none"
              />
            </label>
            {(webSearchError || braveState?.error) && (
              <div className="mt-3 text-[11.5px] font-semibold text-[var(--status-amber)]">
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
            className="w-full max-w-[460px] rounded-[14px] border border-[var(--glass-border)] bg-[rgba(17,17,20,0.98)] p-5 shadow-[0_20px_80px_rgba(0,0,0,0.45)]"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="flex items-start justify-between gap-3">
              <div>
                <div className="text-[15px] font-semibold text-[var(--text-primary)]">Connect OpenAI gpt-realtime-2</div>
                <div className="mt-1 text-[12px] leading-5 text-[var(--text-secondary)]">
                  One OpenAI API key powers both the cloud STT and TTS lanes. We validate access to the realtime model first, then store the key in secure keyring storage.
                </div>
              </div>
              <button
                type="button"
                className="rounded-[8px] border border-[var(--border)] p-2 text-[var(--text-muted)]"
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
              <div className="mb-2 text-[11px] font-semibold uppercase tracking-[0.14em] text-[var(--text-muted)]">API Key</div>
              <input
                type="password"
                value={voiceApiKey}
                onChange={(event) => {
                  setVoiceApiKey(event.target.value);
                  if (voiceKeyError) setVoiceKeyError(null);
                }}
                placeholder="sk-..."
                autoFocus
                className="w-full rounded-[10px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-3 py-2 text-[13px] text-[var(--text-primary)] outline-none"
              />
            </label>
            {voiceKeyError && (
              <div className="mt-3 text-[11.5px] font-semibold text-[var(--status-amber)]">{voiceKeyError}</div>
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
      className="mt-2 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-[10px] text-[var(--text-muted)]"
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

/** Opt-in install card for a self-hosted manifest dependency (llama-runtime,
 * chrome-headless). Downloads from the pinned R2 manifest via the shared
 * install manager; mirrors the OmniVoice card's install→progress→installed flow. */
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
      className="rounded-[11px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4"
    >
      <div className="flex items-start gap-3">
        <div
          className="flex h-10 w-10 shrink-0 items-center justify-center rounded-[8px] border"
          style={{ borderColor: toneAlpha(tone, 0.42), background: toneAlpha(tone, 0.12), color: toneVar[tone] }}
        >
          {icon}
        </div>
        <div className="min-w-0 flex-1">
          <h3 className="m-0 truncate text-[13px] font-semibold text-[var(--text-primary)]">{title}</h3>
          <div className="mono mt-1 text-[10px]" style={{ color: toneVar[tone] }}>
            {dep.installed ? `installed${dep.state?.version ? ` · ${dep.state.version}` : ""}` : "not installed"}
            {!dep.installed && downloadLabel ? ` · ${downloadLabel}` : ""}
          </div>
          <p className="m-0 mt-2 text-[12px] leading-5 text-[var(--text-secondary)]">{description}</p>
          {dep.installing && dep.progress && (
            <div className="mono mt-2 truncate text-[10px] text-[var(--mode-accent)]" data-dependency-progress={componentId}>
              {formatDepProgress(dep.progress)}
            </div>
          )}
          {dep.progress?.phase === "failed" && (
            <div className="mono mt-2 truncate text-[10px] text-[var(--status-red)]">
              {dep.progress.message ?? "Install failed."}
            </div>
          )}
          {attribution && <AttributionLine attribution={attribution} />}
        </div>
        <div className="flex shrink-0 gap-1">
          {dep.installed ? (
            <SmallButton tone="red" onClick={handleRemove}>
              Remove
            </SmallButton>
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
      className="rounded-[11px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4"
    >
      <div className="flex items-start gap-3">
        <div
          className="flex h-10 w-10 shrink-0 items-center justify-center rounded-[8px] border"
          style={{ borderColor: toneAlpha(tone, 0.42), background: toneAlpha(tone, 0.12), color: toneVar[tone] }}
        >
          {bridge.id === "whatsapp" ? <QrCode size={15} /> : <MessageCircle size={15} />}
        </div>
        <div className="min-w-0 flex-1">
          <h3 className="m-0 truncate text-[13px] font-semibold text-[var(--text-primary)]">{bridge.label}</h3>
          <div className="mono mt-1 text-[10px]" style={{ color: toneVar[tone] }}>
            {installed ? bridge.secondaryStateSignal : "not installed"}
            {bridge.connected ? ` · ${bridge.account}` : ""}
          </div>
          {!installed && (
            <p className="m-0 mt-2 text-[11px] leading-4 text-[var(--text-muted)]" data-bridge-install-note={bridge.id}>
              Opt-in: installs the bridge sidecar dependencies (npm) into app data. Connect unlocks once installed.
            </p>
          )}
          {!installed && installing && installProgress && (
            <div className="mono mt-2 truncate text-[10px] text-[var(--mode-accent)]" data-bridge-install-progress={bridge.id}>
              {formatDepProgress(installProgress)}
            </div>
          )}
          {!installed && installProgress?.phase === "failed" && (
            <div className="mono mt-2 truncate text-[10px] text-[var(--status-red)]">
              {installProgress.message ?? "Install failed."}
            </div>
          )}
          {pairing && bridge.id === "whatsapp" && bridge.whatsappQr && (
            <div className="mt-3 flex items-start gap-3" data-messaging-qr-visible="true">
              <WhatsappQrCanvas payload={bridge.whatsappQr} />
              <p className="m-0 max-w-[260px] text-[11.5px] leading-5 text-[var(--text-secondary)]">
                On your phone: WhatsApp → Settings → Linked Devices → Link a Device → scan this code. It rotates every ~20 seconds.
              </p>
            </div>
          )}
          {loggedOut && bridge.id === "whatsapp" && (
            <p className="m-0 mt-2 text-[11.5px] leading-5 text-[var(--status-amber)]">
              WhatsApp invalidated this session. Re-pair to link again.
            </p>
          )}
          {bridge.id === "whatsapp" && bridge.dedicatedNumberRecommended && !bridge.connected && (
            <p className="m-0 mt-2 text-[11px] leading-4 text-[var(--text-muted)]">
              Unofficial bridge — small ban risk. A dedicated number is recommended; never use it for bulk or outbound-first messaging.
            </p>
          )}
          {bridge.id === "telegram" && (
            <p className="m-0 mt-2 text-[11px] leading-4 text-[var(--text-muted)]">
              Allowlist entries are numeric Telegram user IDs (ask @userinfobot for yours).
            </p>
          )}
          <div className="mt-2 flex flex-wrap items-center gap-1">
            {bridge.allowlist.map((account) => (
              <span key={account} className="rounded-[6px] border border-[var(--border)] px-2 py-1 text-[10px] text-[var(--text-secondary)]">
                {account}
              </span>
            ))}
            <button
              type="button"
              data-messaging-policy-toggle={bridge.id}
              className="rounded-[6px] border border-[var(--border)] px-2 py-1 text-[10px] text-[var(--mode-accent)]"
              onClick={() => onSetPolicy(bridge.dmPolicy === "pairing" ? "allowlist" : "pairing")}
              title="allowlist: only listed senders are processed. pairing: unknown senders receive a code you can approve here."
            >
              policy: {bridge.dmPolicy}
            </button>
          </div>
          {bridge.pendingPairings.length > 0 && (
            <div className="mt-2 flex flex-col gap-1" data-messaging-pending-list={bridge.id}>
              {bridge.pendingPairings.map((pending) => (
                <div key={pending.code} className="flex items-center gap-2 rounded-[6px] border border-[rgba(201,168,76,0.3)] bg-[rgba(201,168,76,0.08)] px-2 py-1">
                  <span className="mono text-[10px] text-[var(--accent-gold)]">{pending.code}</span>
                  <span className="min-w-0 flex-1 truncate text-[10.5px] text-[var(--text-secondary)]">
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
            <div className="mono mt-2 truncate text-[10px] text-[var(--text-muted)]">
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
      className="rounded-[11px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-4"
    >
      <div className="flex items-start gap-3">
        <div
          className="flex h-10 w-10 shrink-0 items-center justify-center rounded-[8px] border text-[15px] font-bold"
          style={{ borderColor: toneAlpha(tone, 0.42), background: toneAlpha(tone, 0.12), color: toneVar[tone] }}
        >
          {provider.group === "stt" ? <Mic size={15} /> : provider.kind === "local" ? <Volume2 size={15} /> : <KeyRound size={15} />}
        </div>
        <div className="min-w-0 flex-1">
          <h3 className="m-0 truncate text-[13px] font-semibold text-[var(--text-primary)]">{provider.label}</h3>
          <div className="mono mt-1 text-[10px]" style={{ color: toneVar[tone] }}>
            {provider.status}
            {provider.downloadLabel ? ` · ${provider.downloadLabel}` : ""}
          </div>
          <p className="m-0 mt-2 text-[12px] leading-5 text-[var(--text-secondary)]">{provider.recommendation}</p>
          {installing && progress && (
            <div className="mono mt-2 truncate text-[10px] text-[var(--mode-accent)]" data-tts-install-progress={provider.id}>
              {formatInstallProgress(progress)}
              {installPct !== null ? ` · ${installPct}%` : ""}
            </div>
          )}
          {progress?.phase === "failed" && (
            <div className="mono mt-2 truncate text-[10px] text-[var(--status-red)]">{progress.message ?? "Install failed."}</div>
          )}
          {provider.voices.length > 1 && (
            <div className="mono mt-2 text-[10px] text-[var(--text-muted)]">
              {provider.voices.length} voices — pick one under Settings → Voice.
            </div>
          )}
          {attribution && <AttributionLine attribution={attribution} />}
        </div>
        <div className="flex shrink-0 gap-1">
          {provider.connected && (
            <SmallButton tone={provider.selected ? "green" : "accent"} onClick={onSelect}>
              {provider.selected ? "Active" : "Use"}
            </SmallButton>
          )}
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
  anthropic: "amber",
  google: "blue",
  openrouter: "gold",
};

const frontierLetter: Record<FrontierProviderId, string> = {
  openai: "O",
  chatgpt: "C",
  xai: "X",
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
      className="rounded-[8px] border p-4"
      style={{ borderColor: connected || subscriptionPending ? toneAlpha(statusTone, 0.32) : "var(--border)", background: connected || subscriptionPending ? toneAlpha(statusTone, 0.06) : "rgba(22,22,25,0.5)" }}
    >
      <div className="flex items-start gap-3">
        {logo && !logoFailed ? (
          <img
            src={logo}
            alt=""
            onError={() => setLogoFailed(true)}
            className="h-9 w-9 shrink-0 rounded-[8px] border border-[var(--border)] bg-[rgba(16,16,18,0.4)] object-contain p-1"
          />
        ) : (
          <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-[8px] border text-[15px] font-bold" style={{ borderColor: toneAlpha(tone, 0.45), background: toneAlpha(tone, 0.14), color: toneVar[tone] }}>
            {frontierLetter[provider.id]}
          </div>
        )}
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="m-0 text-[13.5px] font-semibold text-[var(--text-primary)]">{provider.label}</h2>
            <Badge tone={provider.kind === "subscription" ? "accent" : tone}>{provider.kind === "subscription" ? "subscription" : "api key"}</Badge>
            {isSubscription && <Badge tone="muted">Expert Setup</Badge>}
          </div>
          <p className="m-0 mt-1 text-[11.5px] leading-5 text-[var(--text-muted)]">{provider.description}</p>
          <div className="mt-2 flex flex-wrap items-center gap-2">
            <StatusDot tone={statusTone} pulse={connected || subscriptionPending} />
            <span data-subscription-status={isSubscription ? statusText : undefined} className="mono text-[10.5px]" style={{ color: toneVar[statusTone] }}>{statusText}</span>
            {provider.account && <span className="mono text-[10.5px] text-[var(--text-secondary)]">{provider.account}</span>}
            <span className="mono text-[10.5px] text-[var(--text-secondary)]">{subscriptionModelCount} models</span>
          </div>
          {isSubscription && subscriptionStatus?.pending && (
            <div className="mt-3 flex max-w-[720px] flex-col gap-2 rounded-[8px] border border-[rgba(217,144,58,0.22)] bg-[rgba(217,144,58,0.07)] px-3 py-2">
              <div
                className="flex flex-wrap items-center gap-2"
                data-subscription-pending-code={subscriptionStatus.pending.userCode}
              >
                <span className="mono text-[11px] font-semibold text-[var(--status-amber)]">{subscriptionStatus.pending.userCode}</span>
                <button
                  type="button"
                  onClick={() => void openUrl(subscriptionStatus.pending!.verificationUriComplete).catch(() => undefined)}
                  className="inline-flex items-center gap-1.5 border-0 bg-transparent p-0 text-[11px] font-semibold text-[var(--mode-accent)] hover:underline"
                >
                  <ExternalLink size={10} /> Open
                </button>
              </div>
              {provider.id === "xai" && (
                <div className="flex flex-wrap items-center gap-2" data-subscription-manual-code>
                  <div className="relative min-w-[260px] flex-1">
                    <KeyRound size={12} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--text-muted)]" />
                    <input
                      value={manualCode}
                      spellCheck={false}
                      placeholder="Paste Grok Build code"
                      onChange={(event) => setManualCode(event.currentTarget.value)}
                      onKeyDown={(event) => {
                        if (event.key === "Enter") void handleManualCodeSubmit();
                      }}
                      className="h-9 w-full rounded-[7px] border border-[var(--border)] bg-[rgba(28,28,32,0.72)] pl-8 pr-3 text-[12px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
                    />
                  </div>
                  <SmallButton tone="accent" filled disabled={busy || manualCode.trim().length === 0} onClick={handleManualCodeSubmit}>
                    Submit code
                  </SmallButton>
                </div>
              )}
            </div>
          )}
          {provider.error && <div className="mt-2 text-[11px] font-semibold text-[var(--status-red)]">{provider.error}</div>}
          {isSubscription && subscriptionStatus?.lastError && <div className="mt-2 text-[11px] font-semibold text-[var(--status-red)]">{subscriptionStatus.lastError}</div>}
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
                  className="h-9 w-full rounded-[7px] border border-[var(--border)] bg-[rgba(28,28,32,0.72)] pl-8 pr-3 text-[12px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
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
    <section className="rounded-[12px] border border-[var(--border)] bg-[rgba(22,22,25,0.58)] p-4">
      <div className="mono mb-4 text-[10px] font-semibold uppercase tracking-[1.5px] text-[var(--text-muted)]">{title}</div>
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
        <span data-context-window-tokens className="mono text-[10px] text-[var(--text-secondary)]">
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
          className="h-8 w-[110px] rounded-[7px] border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-[12px] font-semibold text-[var(--text-primary)] outline-none"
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
      <p className="mono m-0 pt-1 text-[10px] text-[var(--text-muted)]">
        {withheld ? "Fit verdict withheld · " : ""}model context up to {clampedMax.toLocaleString()} tokens
      </p>
      <p className="mono m-0 text-[10px] text-[var(--text-muted)]">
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
        <span className="text-[12.5px] font-semibold text-[var(--text-primary)]">Max Tokens</span>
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
          className="h-8 rounded-[7px] border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-[12px] font-semibold text-[var(--text-primary)] outline-none"
        />
      </label>
      <div className="mt-1 flex items-center justify-between">
        <span className="mono text-[10px] text-[var(--text-muted)]">
          {isAuto
            ? `Auto · matches the context window (${ctxSize.toLocaleString()} tokens)`
            : `User-set · context window is ${ctxSize.toLocaleString()} tokens`}
        </span>
        {!isAuto && (
          <button
            type="button"
            onClick={() => onMaxTokensChange(0)}
            className="mono text-[10px] text-[var(--mode-accent)] hover:underline"
          >
            Reset to auto
          </button>
        )}
      </div>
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

function FieldNumber({ label, value, min, max, step, onChange }: { label: string; value: number; min: number; max: number; step: number; onChange: (value: number) => void }) {
  return (
    <label className="grid grid-cols-[1fr_110px] items-center gap-3">
      <span className="text-[12.5px] font-semibold text-[var(--text-primary)]">{label}</span>
      <input
        aria-label={label}
        data-help={`Set ${label}.`}
        value={Number.isFinite(value) ? value : 0}
        min={min}
        max={max}
        step={step}
        type="number"
        onChange={(event) => onChange(Number(event.currentTarget.value))}
        className="h-8 rounded-[7px] border border-[var(--border)] bg-[rgba(28,28,32,0.75)] px-2 text-right text-[12px] font-semibold text-[var(--text-primary)] outline-none"
      />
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
      className="flex items-center gap-2 border-0 bg-transparent p-0 text-left text-[12px] font-semibold text-[var(--text-primary)]"
    >
      <span>{label}</span>
      <span className="mono text-[10px] text-[var(--text-muted)]">{open ? "^" : "v"}</span>
    </button>
  );
}

function SelectRow({ label, value, options, labels, onChange, dataKey }: { label: string; value: string; options: string[]; labels?: string[]; onChange: (value: string) => void; dataKey?: string }) {
  return (
    <label className="block">
      <span className="mono mb-1.5 block text-[10px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">{label}</span>
      <div data-model-control-select={dataKey ?? label}>
        <Dropdown
          value={value}
          onChange={onChange}
          triggerClassName="h-9 rounded-[8px] px-3 text-[12px]"
          options={options.map((option, index) => ({ value: option, label: labels?.[index] ?? option }))}
        />
      </div>
    </label>
  );
}

function ToggleRow({ label, checked, onChange }: { label: string; checked: boolean; onChange: (checked: boolean) => void }) {
  return (
    <label className="flex items-center gap-2 py-2">
      <span className="text-[12px] font-semibold text-[var(--text-primary)]">{label}</span>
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

function Meter({ label, value, pct, tone = "gold" }: { label: string; value: string; pct: number; tone?: "gold" | "red" }) {
  return (
    <div>
      <div className="mono mb-1.5 flex items-center justify-between text-[10px] text-[var(--text-secondary)]">
        <span>{label}</span>
        <span>{value}</span>
      </div>
      <div className="h-1.5 rounded-full bg-[rgba(255,255,255,0.06)]">
        <div className="h-full rounded-full shadow-[0_0_8px_rgba(201,168,76,0.38)]" style={{ width: `${Math.max(0, Math.min(100, pct))}%`, background: toneVar[tone] }} />
      </div>
    </div>
  );
}

function Badge({ children, tone = "accent" }: { children: ReactNode; tone?: Tone }) {
  return (
    <span className="mono inline-flex h-5 items-center rounded-[6px] border px-2 text-[9px] font-semibold uppercase tracking-[0.8px]" style={{ borderColor: toneAlpha(tone, 0.34), color: toneVar[tone], background: toneAlpha(tone, 0.08) }}>
      {children}
    </span>
  );
}

type SmallButtonProps = {
  children: ReactNode;
  tone?: Tone;
  filled?: boolean;
} & Omit<ButtonHTMLAttributes<HTMLButtonElement>, "children" | "type">;

function SmallButton({ children, tone = "accent", filled = false, disabled = false, onClick, ...buttonProps }: SmallButtonProps) {
  return (
    <button
      {...buttonProps}
      type="button"
      disabled={disabled}
      onClick={onClick}
      className="rounded-[7px] border px-3 py-1.5 text-[11px] font-semibold transition disabled:cursor-not-allowed disabled:opacity-50"
      style={{
        borderColor: toneAlpha(tone, 0.34),
        color: filled ? "var(--bg-base)" : toneVar[tone],
        background: filled ? toneVar[tone] : toneAlpha(tone, 0.08),
      }}
    >
      {children}
    </button>
  );
}

function StatusDot({ tone = "green", pulse = false }: { tone?: Tone; pulse?: boolean }) {
  return <span className={`inline-block h-1.5 w-1.5 shrink-0 rounded-full ${pulse ? "animate-pulse" : ""}`} style={{ background: toneVar[tone], boxShadow: pulse ? `0 0 8px ${toneVar[tone]}` : undefined }} />;
}

function SectionLabel({ children, tone = "accent" }: { children: ReactNode; tone?: Tone }) {
  return <span className="mono text-[10px] font-semibold uppercase tracking-[1.3px]" style={{ color: toneVar[tone] }}>{children}</span>;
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
    tensorSplit: profile.tensorSplit ?? null,
    cacheTypeK: profile.cacheTypeK ?? "f16",
    cacheTypeV: profile.cacheTypeV ?? "f16",
    batchSize: Number(profile.batchSize ?? 2048),
    ubatchSize: Number(profile.ubatchSize ?? 512),
    parallel: Number(profile.parallel ?? profile.parallelSlots ?? 1),
    flashAttention: Boolean(profile.flashAttention ?? true),
    mmproj: profile.mmproj ?? null,
    embeddingModelId: profile.embeddingModelId ?? null,
    embeddingMode: Boolean(profile.embeddingMode ?? false),
    specType: profile.specType ?? "disabled",
    specDraftNMax: Math.min(20, Math.max(1, Number(profile.specDraftNMax ?? 2))),
  };
}

function formatBytes(bytes: number) {
  if (bytes >= 1_073_741_824) return `${(bytes / 1_073_741_824).toFixed(1)} GB`;
  if (bytes >= 1_048_576) return `${(bytes / 1_048_576).toFixed(1)} MB`;
  return `${bytes.toLocaleString()} B`;
}

function formatMb(mb: number) {
  if (mb >= 1024) return `${(mb / 1024).toFixed(1)} GB`;
  return `${Math.round(mb).toLocaleString()} MB`;
}

function formatDate(value: string) {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}
