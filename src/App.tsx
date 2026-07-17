import { AnimatePresence, motion } from "framer-motion";
import clsx, { type ClassValue } from "clsx";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  memo,
  type ButtonHTMLAttributes,
  type ChangeEvent,
  type CSSProperties,
  type ClipboardEvent,
  type DragEvent,
  type FormEvent,
  type KeyboardEvent,
  type MouseEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import {
  ArrowUp,
  ArchiveRestore,
  Box,
  Brain,
  Check,
  ClipboardPaste,
  ChevronDown,
  ChevronRight,
  CircleHelp,
  Clock,
  Code2,
  Copy,
  Cpu,
  Diff,
  Download,
  Eye,
  ExternalLink,
  FileText,
  Folder,
  FolderPlus,
  GitBranch,
  GitFork,
  Ghost,
  Grid2X2,
  History,
  KeyRound,
  Layers,
  ListTree,
  Mic,
  Minus,
  Pause,
  PenLine,
  Play,
  Plus,
  Pencil,
  QrCode,
  RefreshCw,
  RotateCcw,
  Search,
  Send,
  Settings,
  Shield,
  Sparkles,
  Star,
  MessageCircle,
  Terminal,
  Trash2,
  Upload,
  Volume2,
  VolumeX,
  X,
  type LucideIcon,
} from "lucide-react";
import { clampPanelWidth, useSessionUiStore } from "./stores/sessionUiStore";
import { useWorkshopStore } from "./stores/workshopStore";
import { ensurePulseSubscription, usePulseStore } from "./stores/pulseStore";
import type { SoulView } from "./ipc/souls";
import { skillsList, skillsRead, type SkillSummary } from "./ipc/skills";
import type { Pulse as PulseRecord, PulseBehaviorDescriptor, PulseCreateInput, PulseUpdateInput } from "./ipc/pulse";
import { useFavoritesStore } from "./stores/favoritesStore";
import { useZoomStore } from "./stores/zoomStore";

import {
  addProject,
  listProjects,
  pickProjectRootFolder,
  updateSessionOrganization,
  type ProjectRecord,
  type SessionMetadata,
  type TrashSessionMetadata,
} from "./ipc/sessions";
import { useTts } from "./hooks/useTts";
import { useTtsPlaybackStore, initTtsPlaybackFinishedListener } from "./stores/ttsPlaybackStore";
import { getSpokenText } from "./lib/speechRewrite";
import { startMicCapture, type MicCapture } from "./lib/micCapture";
import { initBridgeChatRouter } from "./lib/bridgeChatRouter";
import { describeError } from "./lib/describeError";
import { SttWaveIndicator } from "./components/chat/SttWaveIndicator";
import { useSessionTrash } from "./hooks/useSessionTrash";
import { useDataPortability } from "./hooks/useDataPortability";

import { twMerge } from "tailwind-merge";
import { ErrorNotification } from "./components/ErrorNotification";
import { PlanTasksPanel } from "./components/PlanTasksPanel";
import { PlanDagSurface } from "./components/PlanDagSurface";

import { FirstRunFlow } from "./components/FirstRunFlow";
import { HelpTooltipLayer } from "./components/HelpTooltipLayer";
import { HintEngine } from "./components/HintEngine";
import { AutonomousPreApprovalPanel } from "./components/AutonomousPreApprovalPanel";
import { ProtectedBoundaryPolicyPanel } from "./components/ProtectedBoundaryPolicyPanel";
import { AccessibilityRuntime } from "./components/AccessibilityRuntime";
import { AgentViewportPanel } from "./components/AgentViewportPanel";
import { CenterStageCard } from "./components/CenterStageCard";
import { PaintOverlay } from "./components/paintings/PaintOverlay";
import { CaveWallView } from "./components/paintings/CaveWallView";
import { BuiltInConsolePanel } from "./components/BuiltInConsolePanel";
import { PermissionPrompt } from "./components/PermissionPrompt";
import { PulsePanel as LivePulsePanel } from "./components/PulsePanel";
import { SecurityTamperBanner } from "./components/SecurityTamperBanner";
import { SessionSecurityBanner } from "./components/SessionSecurityBanner";
import { SubAgentLanePanel } from "./components/SubAgentLanePanel";
import { LogsWorkspace } from "./components/LogsWorkspace";
import { ActiveModelIndicator, shortModelId } from "./components/ActiveModelIndicator";
import { ModelControlCenter } from "./components/ModelControlCenter";
import { contextRingMetrics } from "./components/chat/contextMetrics";
import { ToolTimelineBlock } from "./components/chat/ToolTimelineBlock";
import { TokenCounter } from "./components/chat/TokenCounter";
import { Button } from "./components/ui/Button";
import { Card } from "./components/ui/Card";
import { Chip } from "./components/ui/Chip";
import { Dropdown } from "./components/ui/Dropdown";
import { CodeBlock } from "./components/ui/CodeBlock";
import { Menu } from "./components/ui/Menu";
import { PanelHeader } from "./components/ui/PanelHeader";
import { WhatsappQrCanvas } from "./components/messaging/WhatsappQrCanvas";
import { PopMotion } from "./components/ui/PopMotion";
import { SessionCard } from "./components/ui/SessionCard";
import { toneAlpha, toneVar, type Tone } from "./components/ui/tones";
import type { AppAccentColor } from "./ipc/boot";
import {
  displayReasoningEffort,
  REASONING_EFFORT_LABELS,
  reasoningEffortsForRoute,
  type ReasoningEffort,
} from "./lib/reasoningEfforts";
import { buildToolsDrawerItems, type ToolsDrawerAction } from "./components/toolsDrawerModel";
import { buildWorkspaceTreeNodes, filterWorkspaceTreeNodes, isFolderExpanded, toggleFolderExpansion, type WorkspaceTreeFileNode, type WorkspaceTreeNode } from "./lib/workspaceTreeModel";
import { branchEntries, canOfferCreateBranch, checkoutTargetFor, filterBranches, type BranchListEntry } from "./lib/gitBranchModel";
import { modeTheme } from "./lib/modeTheme";
import { stripPlanDelimitedRegion } from "./lib/agenticPlanParser";
import { agenticPlanRequest } from "./ipc/agenticPlanner";
import { formatGenerationDuration } from "./lib/chatGenerationMetrics";
import { userMessageDisplay } from "./lib/chatMessageDisplay";
import {
  closePanel,
  detachPanel,
  listenForPanelDockRequests,
  openPanelDocked,
  requestDockFromDetached,
} from "./panels/panelController";
import { PANEL_CONFIG, PANEL_IDS, isPanelId, type PanelId } from "./panels/types";
import {
  dispatchSlashCommand,
  filterSlashCommands,
  skillSlashCommandDefinitions,
  type SlashCommandContext,
  type SlashCommandDefinition,
  type SlashLoopEntry,
  type SlashSkillEntry,
} from "./lib/slashCommands";
import { slashRecordRuntimeEvent } from "./ipc/slash";
import { fafoWarningText } from "./lib/fafoWarning";

import { usePermissionStore } from "./stores/permissionStore";
import { usePreferencesStore } from "./stores/preferencesStore";
import { usePlanArtifactStore } from "./stores/planArtifactStore";
import { useCodeModeStore } from "./stores/codeModeStore";
import {
  codeModeReadWorkspaceFile,
  codeModeRevealWorkspacePath,
  codeModeWorkspaceAbsolutePath,
  type WorkspaceFileEntry,
} from "./ipc/codeMode";
import { consoleCdCommand } from "./lib/consoleCommands";
import { invoke, measureSetActiveView, useTransitionLifecycle } from "./diagnostics/transitionInstrumentation";

import { ensureTaskBoardSubscription, useTaskBoardStore } from "./stores/taskBoardStore";
import { useMessagingStore } from "./stores/messagingStore";
import {
  getStreamingMessageProvider,
  useStreamingMessageStore,
  type StreamTailChunk,
} from "./stores/streamingMessageStore";



import {
  PAINTING_NEEDS_VISION_MESSAGE,
  SMART_PASTE_NO_MODEL_SUMMARY_ERROR,
  SMART_PASTE_THRESHOLD,
  useChatHistoryStore,
  type InteractionMode,
  type ChatTimelineMessage,
  type SmartPasteAttachment,
} from "./stores/chatHistoryStore";
import type { MessagingBridgeId } from "./ipc/messaging";

import type { EvidenceKind, TaskBoardTask, TaskCancellationScope, TaskStatus } from "./ipc/taskBoard";
import { EVIDENCE_KIND_OPTIONS } from "./ipc/taskBoard";
import {
  isStalledTask,
  repairReplacedStaleCard,
  taskCardControls,
  taskDisplayTitle,
  taskReviewDetails,
  taskStatusMeta,
  taskStatusOrder,
} from "./components/taskBoardModel";
import { inferenceGetStatus, listenTokenCount, type TokenCountPayload } from "./ipc/inference";
import { listenExecutionEvents } from "./ipc/executionStream";
import { useAutonomousModeStore, deriveMode, type PermissionMode } from "./stores/autonomousModeStore";
import { useModelControlStore } from "./stores/modelControlStore";
import { useActiveModelStore, useActiveModelPoller } from "./stores/activeModelStore";
import { useSubscriptionStore } from "./stores/subscriptionStore";
import { useFrontierStore } from "./stores/frontierStore";
import { inferenceActivateFrontierModel, inferenceActivateSubscriptionModel } from "./ipc/inference";
import "./App.css";

type ViewId =
  | "dashboard"
  | "chat"
  | "models"
  | "logs"
  | "sessions"
  | "workshop"
  | "paintings"
  | "settings";

type ChatMode = InteractionMode;

const cn = (...inputs: ClassValue[]) => twMerge(clsx(inputs));
const EMPTY_SUBSCRIPTION_MODELS: [] = [];

const modeIcons: Record<ChatMode, LucideIcon> = {
  caveman: MessageCircle,
  agentic: Grid2X2,
  code: Code2,
};

// Single persistent rail used everywhere. Tools is a drawer toggle in chat,
// a no-op elsewhere (kept in list so the icon never disappears between views).
const navItems = [
  { id: "dashboard", icon: Grid2X2, label: "Dashboard" },
  { id: "chat", icon: MessageCircle, label: "Chat" },
  { id: "tools", icon: Box, label: "Tools" },
  { id: "sessions", icon: History, label: "Sessions" },
  { id: "logs", icon: ListTree, label: "Runtime Logs" },
  { id: "models", icon: Cpu, label: "Model Control Center" },
  { id: "workshop", icon: Layers, label: "Cave Workshop" },
  { id: "paintings", icon: PenLine, label: "Cave Paintings" },
];


function AppearanceSync() {
  const preferences = usePreferencesStore((store) => store.preferences);
  const loadPreferences = usePreferencesStore((store) => store.loadPreferences);

  useEffect(() => {
    if (!preferences) void loadPreferences().catch(() => undefined);
  }, [preferences, loadPreferences]);

  useEffect(() => {
    const root = document.documentElement;
    // Light mode is hidden until the app is light-mode ready; force dark even if
    // a saved preference says light.
    root.setAttribute("data-theme", "dark");
    root.setAttribute("data-accent", preferences?.accentColor ?? "orange");
    root.setAttribute("data-density", preferences?.density ?? "balanced");
  }, [preferences?.theme, preferences?.accentColor, preferences?.density]);

  return null;
}

function App() {
  const [activeView, setActiveView] = useStoredView();
  const panelRoute = getDetachedPanelRoute();
  // Messaging bridges: route accepted inbound messages through the live chat
  // session and reply on the originating channel. Idempotent; main window only.
  useEffect(() => {
    if (!panelRoute) void initBridgeChatRouter();
  }, [panelRoute]);
  // Subscribe to the backend's real "audio finished" signal so the Read Aloud /
  // stop controls clear when the speaker actually goes silent (main window only).
  useEffect(() => {
    if (!panelRoute) initTtsPlaybackFinishedListener();
  }, [panelRoute]);
  useEffect(() => {
    if (panelRoute) return;
    let active = true;
    let unlisten: (() => void) | undefined;
    void listenExecutionEvents((event) => {
      // Cancelling board work cannot stop a live chat-lane run — surface the
      // backend's warning as a visible error toast so the user knows the
      // unbound run continues until they hit Stop.
      if (event.type === "planSurface" && event.kind === "unbound_run_survives_cancellation") {
        const warning = typeof event.message === "string"
          ? event.message
          : "Task cancellation does not stop the live chat run. Use Stop to halt it.";
        useCodeModeStore.setState({ lastError: warning });
        return;
      }
      const isPlanSurface = event.type === "planSurface" && event.kind === "agentic_plan_ready";
      const isParentReview = event.type === "parentPendingUserReview";
      if (!isPlanSurface && !isParentReview) return;
      const taskId = typeof event.taskId === "string" ? event.taskId : "";
      const hostMessageId = typeof event.hostMessageId === "string" ? event.hostMessageId : null;
      const message = typeof event.message === "string"
        ? event.message
        : typeof event.summary === "string"
          ? event.summary
          : "";
      void useChatHistoryStore
        .getState()
        .appendAgenticCompletion(taskId, hostMessageId, message);
    }).then((nextUnlisten) => {
      if (!active) {
        nextUnlisten();
        return;
      }
      unlisten = nextUnlisten;
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [panelRoute]);
  useConsoleShortcut(panelRoute);
  useZoomShortcuts();
  useNewSessionShortcut(panelRoute);
  // Tool panels are only meaningful inside chat, where each mode restores the
  // panels it needs on entry. Leaving chat for any other section auto-closes
  // every open panel so they don't overlay the section being viewed; switching
  // between non-chat sections keeps them closed. They can be re-opened from the
  // Tools rail, and re-entering chat restores that mode's default panels.
  useEffect(() => {
    if (panelRoute) return;
    if (activeView === "chat") return;
    for (const panelId of PANEL_IDS) {
      void closePanel(panelId).catch(() => undefined);
    }
  }, [activeView, panelRoute]);
  // Publish the chat reflow insets at the app root so global overlays (e.g. the
  // permission prompt) share the exact horizontal coordinate system as the
  // composer — keeping the modal centered on the composer through panel reflow.
  const reflowStyle = useChatReflowStyle();

  if (panelRoute) {
    return (
      <>
        <AppearanceSync />
        <DetachedPanelShell panelId={panelRoute} />
      </>
    );
  }

  return (
    <main
      className="relative h-full w-full overflow-hidden bg-[var(--bg-base)] text-[var(--text-primary)]"
      style={reflowStyle}
    >
      <AppearanceSync />
      <AccessibilityRuntime />
      <ErrorNotification />
      <SecurityTamperBanner />
      <SessionSecurityBanner />
      <PermissionPrompt />
      <PlanTasksPanel />
      <PlanDagSurface />

      <HintEngine />
      <HelpTooltipLayer />
      <CenterStageCard />
      <PaintOverlay />
      <VisionWarningDialog />
      <FirstRunFlow setActiveView={setActiveView} />
      {activeView === "chat" ? (
        <ChatSurface setActiveView={setActiveView} />
      ) : (
        <Frame activeView={activeView} setActiveView={setActiveView}>
          <ViewContent view={activeView} setActiveView={setActiveView} />
        </Frame>
      )}
      {/* Tool panels (viewports, task board, project root, terminal) overlay
          every view, so they open no matter which section is being viewed. */}
      <PanelOverlay />
    </main>
  );
}

function PanelOverlay() {
  const projectRootOpen = useSessionUiStore((state) => state.panels.projectRoot.mode === "docked");

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let active = true;
    void listenForPanelDockRequests((panelId) => {
      void openPanelDocked(panelId);
    }).then((nextUnlisten) => {
      if (!active) {
        nextUnlisten();
        return;
      }
      unlisten = nextUnlisten;
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  return (
    <>
      {projectRootOpen && <CodeFilesDrawer />}
      <PanelDockLayer />
    </>
  );
}

function getDetachedPanelRoute(): PanelId | null {
  const panel = new URLSearchParams(window.location.search).get("panel");
  return isPanelId(panel) ? panel : null;
}

function useStoredView(): [ViewId, (view: ViewId) => void] {
  const [activeView, setActiveView] = useState<ViewId>("chat");
  const measuredSetActiveView = (view: ViewId) => {
    measureSetActiveView(activeView, view, () => setActiveView(view));
  };
  return [activeView, measuredSetActiveView];
}

function useConsoleShortcut(panelRoute: PanelId | null) {
  useEffect(() => {
    if (panelRoute) return undefined;
    const handler = (event: globalThis.KeyboardEvent) => {
      if (!event.ctrlKey || event.altKey || event.shiftKey) return;
      if (event.key !== "`" && event.code !== "Backquote") return;
      event.preventDefault();
      const mode = useSessionUiStore.getState().panels.console.mode;
      void (mode === "closed" ? openPanelDocked("console") : closePanel("console"));
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [panelRoute]);
}

function useZoomShortcuts() {
  useEffect(() => {
    const { step, reset } = useZoomStore.getState();
    const handler = (e: globalThis.KeyboardEvent) => {
      if (!e.ctrlKey || e.altKey || e.shiftKey) return;
      if (e.key === "=" || e.key === "+") { e.preventDefault(); step(1); }
      else if (e.key === "-") { e.preventDefault(); step(-1); }
      else if (e.key === "0") { e.preventDefault(); reset(); }
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, []);
}

function useNewSessionShortcut(panelRoute: PanelId | null) {
  useEffect(() => {
    if (panelRoute) return undefined;
    const handler = (event: globalThis.KeyboardEvent) => {
      if (!event.ctrlKey || event.altKey || event.shiftKey) return;
      const isNewSessionShortcut = event.key.toLowerCase() === "n";
      if (!isNewSessionShortcut) return;
      event.preventDefault();
      void useChatHistoryStore.getState().createNewSession();
      useSessionUiStore.getState().setOpenDrawer(null);
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [panelRoute]);
}

// Most panels are independent open/closed states. The two viewport identities
// share one dock slot, so opening one closes the other.
async function togglePanelDocked(panelId: PanelId): Promise<void> {
  const mode = useSessionUiStore.getState().panels[panelId].mode;
  await (mode === "closed" ? openPanelDocked(panelId) : closePanel(panelId));
}

function Frame({
  activeView,
  setActiveView,
  children,
}: {
  activeView: ViewId;
  setActiveView: (view: ViewId) => void;
  children: ReactNode;
}) {
  useTransitionLifecycle("Frame", { activeView });
  return (
    <div className="relative h-full w-full overflow-hidden bg-[var(--bg-base)]">
      <Ambient />
      <LeftRail activeView={activeView} setActiveView={setActiveView} />
      {children}
    </div>
  );
}

function Ambient() {
  return (
    <div
      aria-hidden
      className="pointer-events-none absolute inset-0 transition-[background] duration-[250ms] ease-in-out"
      style={{
        background:
          "radial-gradient(90% 60% at 50% 110%, rgba(var(--mode-accent-rgb), 0.07), transparent 60%), radial-gradient(50% 40% at 50% -10%, rgba(79,157,217,0.043), transparent 60%)",
      }}
    />
  );
}

function LeftRail({
  activeView,
  setActiveView,
  chatChrome = false,
}: {
  activeView: ViewId;
  setActiveView: (view: ViewId) => void;
  chatChrome?: boolean;
}) {
  const activeDrawer = useSessionUiStore((state) => state.openDrawer);
  const setOpenDrawer = useSessionUiStore((state) => state.setOpenDrawer);
  const toggleOpenDrawer = useSessionUiStore((state) => state.toggleOpenDrawer);
  const helpMode = useSessionUiStore((state) => state.helpMode);
  const toggleHelpMode = useSessionUiStore((state) => state.toggleHelpMode);

  return (
    <>
      <aside
        data-left-rail
        className={cn(
          "absolute bottom-0 left-0 top-0 z-20 flex w-[60px] flex-col items-center border-r border-[var(--glass-border)] bg-[rgba(16,16,18,0.5)] pb-3 pt-3 backdrop-blur-[20px]",
          chatChrome && "z-30",
        )}
      >
        <div className="flex h-12 w-full items-center justify-center">
          <img
            src="/code-dweller-wordmark.png"
            alt=""
            className="h-auto w-[52px] object-contain brightness-110 drop-shadow-[0_0_14px_rgba(var(--mode-accent-rgb),0.35)]"
          />
        </div>
        <div className="h-3.5" />
        <nav className="rail-scroll flex max-h-[calc(100vh-128px)] flex-col gap-1 overflow-y-auto">
          {navItems.map((item) => {
            const Icon = item.icon;
            const inChatView = activeView === "chat";
            // Tools always toggles its drawer from any view. Chat toggles the
            // sessions drawer only when you're already in chat; from anywhere
            // else the chat button navigates you into chat.
            const isToolsItem = item.id === "tools";
            const chatActsAsDrawer = item.id === "chat" && inChatView;
            const isActive =
              isToolsItem
                ? activeDrawer === "tools"
                : item.id === "chat"
                  ? inChatView || activeDrawer === "chat"
                  : item.id === activeView;
            const isRealView = ["dashboard", "chat", "models", "logs", "sessions", "workshop", "paintings"].includes(item.id);

            return (
              <button
                key={item.id}
                title={item.label}
                onClick={() => {
                  if (isToolsItem) {
                    toggleOpenDrawer("tools");
                    return;
                  }
                  if (chatActsAsDrawer) {
                    toggleOpenDrawer("chat");
                    return;
                  }
                  if (isRealView) {
                    setOpenDrawer(null);
                    setActiveView(item.id as ViewId);
                  }
                }}
                className={cn(
                  "relative flex h-10 w-10 items-center justify-center rounded-[11px] border border-transparent bg-transparent text-[var(--text-muted)] transition",
                  "hover:bg-[rgba(231,229,224,0.09)] hover:text-[var(--mode-accent)]",
                  isActive &&
                    "bg-[rgba(var(--mode-accent-rgb),0.13)] text-[var(--mode-accent)] shadow-[inset_0_0_0_1px_rgba(var(--mode-accent-rgb),0.27)]",
                )}
              >
                <Icon size={16} strokeWidth={1.7} />
                {isActive && (
                  <motion.span
                    layoutId="rail-active"
                    className="absolute bottom-2 left-[-1px] top-2 w-0.5 rounded-sm bg-[var(--mode-accent)] shadow-[0_0_8px_var(--mode-accent)]"
                  />
                )}
              </button>
            );
          })}
        </nav>
        <div className="flex-1" />
        <button
          title="Help Mode"
          type="button"
          data-help-mode-toggle
          data-active={helpMode}
          aria-pressed={helpMode}
          onClick={toggleHelpMode}
          className={cn(
            "relative mb-1 flex h-10 w-10 items-center justify-center rounded-[11px] bg-transparent text-[var(--text-muted)] transition hover:bg-[rgba(231,229,224,0.09)]",
            helpMode && "bg-[rgba(201,168,76,0.13)] text-[var(--accent-gold)] shadow-[inset_0_0_0_1px_rgba(201,168,76,0.26)]",
          )}
        >
          <CircleHelp size={16} strokeWidth={1.7} />
          {helpMode && (
            <span
              data-help-mode-indicator
              className="absolute right-1.5 top-1.5 h-1.5 w-1.5 rounded-full bg-[var(--accent-gold)] shadow-[0_0_8px_rgba(201,168,76,0.75)]"
            />
          )}
        </button>
        <button
          title="Settings"
          onClick={() => setActiveView("settings")}
          className={cn(
            "flex h-10 w-10 items-center justify-center rounded-[11px] bg-transparent text-[var(--text-muted)] transition hover:bg-[rgba(231,229,224,0.09)]",
            activeView === "settings" && "bg-[rgba(var(--mode-accent-rgb),0.13)] text-[var(--mode-accent)]",
          )}
        >
          <Settings size={16} strokeWidth={1.7} />
        </button>
      </aside>
      {activeDrawer === "chat" && (
        <ChatSessionsDrawer
          onClose={() => setOpenDrawer(null)}
          onOpenLibrary={() => {
            setOpenDrawer(null);
            setActiveView("sessions");
          }}
        />
      )}
      {activeDrawer === "tools" && <ToolsDrawer onClose={() => setOpenDrawer(null)} setActiveView={setActiveView} />}
    </>
  );
}

function TopStrip({
  title,
  subtitle,
  titleMeta,
  right,
  showActiveModel = true,
}: {
  title: string;
  subtitle?: string;
  titleMeta?: ReactNode;
  right?: ReactNode;
  showActiveModel?: boolean;
}) {
  return (
    <header className="absolute left-[60px] right-0 top-0 z-10 flex h-12 items-center justify-between bg-[rgba(16,16,18,0.35)] px-6 backdrop-blur-[20px]">
      <div className="flex items-center gap-3">
        <span data-session-title={title} className="text-[var(--font-body)] font-semibold text-[var(--text-primary)]">
          {title}
        </span>
        {titleMeta}
        {subtitle && <span className="mono text-[var(--font-label)] text-[var(--dashboard-muted,var(--text-muted))]">{subtitle}</span>}
      </div>
      <div className="flex items-center gap-2.5">
        {showActiveModel && <ActiveModelIndicator />}
        {right}
      </div>
    </header>
  );
}

function ViewContent({
  view,
  setActiveView,
}: {
  view: ViewId;
  setActiveView: (view: ViewId) => void;
}) {
  useTransitionLifecycle("ViewContent", { view });
  return (
    <>
      <div className={view === "models" ? "contents" : "hidden"}>
        <ModelCenter />
      </div>
      {view === "dashboard" && <Dashboard />}
      {view === "logs" && (
        <>
          <TopStrip title="Runtime Logs" subtitle="indexed local event store" />
          <LogsWorkspace />
        </>
      )}
      {view === "sessions" && <SessionsView setActiveView={setActiveView} />}
      {view === "workshop" && <WorkshopView />}
      {view === "paintings" && <CaveWallView onOpenChat={() => setActiveView("chat")} />}
      {view === "settings" && <SettingsView />}
    </>
  );
}

function StatusDot({ tone = "green", pulse = false, size = 6, dim = false }: { tone?: Tone; pulse?: boolean; size?: number; dim?: boolean }) {
  return (
    <motion.span
      className="inline-block shrink-0 rounded-full"
      animate={pulse ? { opacity: [1, 0.45, 1] } : undefined}
      transition={pulse ? { duration: 2, repeat: Infinity, ease: "easeInOut" } : undefined}
      style={{
        width: size,
        height: size,
        background: toneVar[tone],
        boxShadow: dim ? "none" : `0 0 ${size}px ${toneVar[tone]}`,
        opacity: dim ? 0.22 : 1,
      }}
    />
  );
}

function IncognitoBadge() {
  return (
    <div
      data-chat-incognito-badge
      className="mono flex h-7 items-center gap-1.5 rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.09)] px-2 text-[10px] font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]"
    >
      <Ghost size={12} />
      private
    </div>
  );
}

function SectionLabel({ children, tone = "muted" }: { children: ReactNode; tone?: Tone }) {
  return (
    <span
      className="mono text-[10px] font-semibold uppercase tracking-[1.4px]"
      style={{ color: tone === "muted" ? "var(--dashboard-muted, var(--text-muted))" : toneVar[tone] }}
    >
      {children}
    </span>
  );
}

function ChatSurface({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
  useTransitionLifecycle("ChatSurface");
  const [showContextDetails, setShowContextDetails] = useState(false);
  const sessionTitle = useChatHistoryStore((state) => state.sessionTitle);
  const incognito = useChatHistoryStore((state) => state.incognito);
  const interactionMode = useChatHistoryStore((state) => state.interactionMode);
  const setInteractionMode = useChatHistoryStore((state) => state.setInteractionMode);
  const messages = useChatHistoryStore((state) => state.messages);
  const agentViewportOpenByDefault = usePreferencesStore(
    (state) => state.preferences?.agentViewportOpenByDefault ?? true,
  );
  const theme = modeTheme[interactionMode];
  const ModeIcon = modeIcons[interactionMode];
  const reflowStyle = useChatReflowStyle();
  const modeStyle = {
    "--mode-accent": theme.accentVar,
    "--mode-accent-rgb": theme.accentRgb,
    ...reflowStyle,
  } as CSSProperties;
  const handleModeChange = (mode: ChatMode) => {
    void setInteractionMode(mode).catch(() => undefined);
  };

  // Mode changes open the panels that mode needs. There is a single unified
  // viewport panel; only the side panel (task board vs project root) differs.
  useEffect(() => {
    if (interactionMode === "agentic") {
      // Task board opens first so the viewport (the wider panel) takes the
      // rightmost slot and the board sits to its left.
      void openPanelDocked("taskBoard");
      if (agentViewportOpenByDefault) void openPanelDocked("viewport");
    }
    if (interactionMode === "code") {
      if (agentViewportOpenByDefault) void openPanelDocked("viewport");
      void openPanelDocked("projectRoot");
      // The built-in console stays opt-in via the tools rail; code mode no
      // longer auto-opens or auto-starts it.
    }
  }, [agentViewportOpenByDefault, interactionMode]);

  return (
    <div
      data-chat-surface="true"
      data-interaction-mode={interactionMode}
      style={modeStyle}
      className="relative h-full w-full overflow-hidden bg-[var(--bg-base)]"
    >
      <Ambient />
      <div
        aria-hidden
        className="pointer-events-none absolute left-[60px] right-0 top-0 z-20 h-[2px] bg-[linear-gradient(90deg,transparent,rgba(var(--mode-accent-rgb),0.55),transparent)] transition-[background] duration-[250ms] ease-in-out"
      />
      <LeftRail activeView="chat" setActiveView={setActiveView} chatChrome />
      {messages.length === 0 ? (
        <NewSessionEmptyState />
      ) : (
        <>
          <TopStrip
            title={sessionTitle || "New session"}
            titleMeta={
              <span data-mode-topstrip-chip="true">
                <Chip tone={theme.tone} icon={<ModeIcon size={11} />} label={theme.label} />
              </span>
            }
            subtitle={incognito ? "· private" : "· active"}
            right={incognito ? <IncognitoBadge /> : undefined}
            showActiveModel={false}
          />
          <ActiveCavemanSession />
        </>
      )}
      <ChatBubble
        mode={interactionMode}
        isEmptySession={messages.length === 0}
        contextOpen={showContextDetails}
        onContextToggle={() => setShowContextDetails((value) => !value)}
        onModeChange={handleModeChange}
        onOpenModelCenter={() => setActiveView("models")}
      />
    </div>
  );
}

function PanelDockLayer() {
  useTransitionLifecycle("PanelDockLayer");
  const panels = useSessionUiStore((state) => state.panels);
  const dockOrder = useSessionUiStore((state) => state.dockOrder);
  const panelDockWidth = useSessionUiStore((state) => state.panelDockWidth);
  // Project Root docks on the left edge (rendered by PanelOverlay); every other
  // docked panel stacks against the right edge. The most recently opened panel
  // takes the rightmost slot and earlier ones shift left, so e.g. Task Board
  // and Viewport sit side by side.
  const ordered = [...dockOrder];
  for (const panelId of PANEL_IDS) {
    if (panels[panelId].mode === "docked" && !ordered.includes(panelId)) ordered.push(panelId);
  }
  const rightDocked = ordered
    .reverse()
    .filter((panelId) => panelId !== "projectRoot" && panels[panelId].mode === "docked");
  let rightOffset = 0;

  return (
    <AnimatePresence initial={false}>
      {rightDocked.map((panelId) => {
        const currentOffset = rightOffset;
        rightOffset += panelDockWidth(panelId);
        return <DockedPanel key={panelId} panelId={panelId} rightOffset={currentOffset} />;
      })}
    </AnimatePresence>
  );
}

function useChatReflowStyle(): CSSProperties {
  const panels = useSessionUiStore((state) => state.panels);
  const dockOrder = useSessionUiStore((state) => state.dockOrder);
  const panelDockWidth = useSessionUiStore((state) => state.panelDockWidth);
  const ordered = [...dockOrder];
  for (const panelId of PANEL_IDS) {
    if (panels[panelId].mode === "docked" && !ordered.includes(panelId)) ordered.push(panelId);
  }
  const rightDocked = ordered.filter((panelId) => panelId !== "projectRoot" && panels[panelId].mode === "docked");
  const rightInset = rightDocked.length > 0 ? rightDocked.reduce((sum, panelId) => sum + panelDockWidth(panelId), 24) : 0;
  const leftInset = panels.projectRoot.mode === "docked" ? 288 : 0;
  return {
    "--chat-reflow-left": `${leftInset}px`,
    "--chat-reflow-right": `${rightInset}px`,
  } as CSSProperties;
}

function DockedPanel({ panelId, rightOffset }: { panelId: PanelId; rightOffset: number }) {
  if (panelId === "viewport") return <AgentViewportPanel panelId="viewport" mode="docked" rightOffset={rightOffset} PanelChrome={PanelChrome} />;
  if (panelId === "taskBoard") return <TaskBoardDrawer mode="docked" rightOffset={rightOffset} />;
  if (panelId === "console") return <BuiltInConsolePanel mode="docked" rightOffset={rightOffset} PanelChrome={PanelChrome} />;
  return <TaskDetailsPanel mode="docked" rightOffset={rightOffset} />;
}

function DetachedPanelShell({ panelId }: { panelId: PanelId }) {
  return (
    <main
      data-detached-panel-shell={panelId}
      className="relative h-full w-full overflow-hidden bg-[var(--bg-base)] text-[var(--text-primary)]"
    >
      <AccessibilityRuntime />
      <Ambient />
      {panelId === "viewport" && <AgentViewportPanel panelId="viewport" mode="detached" PanelChrome={PanelChrome} />}
      {panelId === "taskBoard" && <TaskBoardDrawer mode="detached" />}
      {panelId === "taskDetails" && <TaskDetailsPanel mode="detached" />}
      {panelId === "console" && <BuiltInConsolePanel mode="detached" PanelChrome={PanelChrome} />}
    </main>
  );
}

function PanelChrome({
  panelId,
  mode,
  rightOffset = 0,
  children,
}: {
  panelId: PanelId;
  mode: "docked" | "detached";
  rightOffset?: number;
  children: ReactNode;
}) {
  const config = PANEL_CONFIG[panelId];
  const Icon = config.icon;
  const panelRef = useRef<HTMLElement | null>(null);
  const codeActiveFilePath = useCodeModeStore((state) => state.activeFilePath);
  const panelWidth = useSessionUiStore((state) => state.panelDockWidth(panelId));
  const setPanelWidth = useSessionUiStore((state) => state.setPanelWidth);
  const showViewportCodePath = panelId === "viewport" && Boolean(codeActiveFilePath);
  const panelStyle = mode === "docked" ? { right: 24 + rightOffset, width: panelWidth } : undefined;
  const dockedInset =
    panelId === "taskBoard" || panelId === "viewport" || panelId === "console"
      ? "absolute bottom-4 top-4 rounded-[18px]"
      : "absolute bottom-6 top-[60px] rounded-[18px]";
  const startPanelResize = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (mode !== "docked") return;
    event.preventDefault();
    event.stopPropagation();

    const startX = event.clientX;
    const startWidth = panelWidth;
    const aside = panelRef.current;
    // Drag writes styles directly and commits to the store once on release;
    // routing every pointermove through Zustand re-renders the panel subtree
    // at pointer-event rate and stutters under heavy tab content.
    const myRight = 24 + rightOffset;
    const leftSiblings: Array<{ el: HTMLElement; right: number }> = [];
    document.querySelectorAll<HTMLElement>('aside[data-panel-mode="docked"]').forEach((el) => {
      if (el === aside) return;
      const right = Number.parseFloat(el.style.right);
      if (Number.isFinite(right) && right > myRight) leftSiblings.push({ el, right });
    });
    const previousUserSelect = document.body.style.userSelect;
    const previousCursor = document.body.style.cursor;
    document.body.style.userSelect = "none";
    document.body.style.cursor = "ew-resize";

    let latestWidth = startWidth;
    const onPointerMove = (moveEvent: PointerEvent) => {
      latestWidth = clampPanelWidth(panelId, startWidth + (startX - moveEvent.clientX));
      if (aside) aside.style.width = `${latestWidth}px`;
      const delta = latestWidth - startWidth;
      for (const sibling of leftSiblings) {
        sibling.el.style.right = `${sibling.right + delta}px`;
      }
    };
    const onPointerUp = () => {
      document.removeEventListener("pointermove", onPointerMove);
      document.removeEventListener("pointerup", onPointerUp);
      document.body.style.userSelect = previousUserSelect;
      document.body.style.cursor = previousCursor;
      setPanelWidth(panelId, latestWidth);
    };

    document.addEventListener("pointermove", onPointerMove);
    document.addEventListener("pointerup", onPointerUp, { once: true });
  };

  return (
    <motion.aside
      ref={panelRef}
      data-panel-id={panelId}
      data-panel-mode={mode}
      data-anchored-flex-column={mode === "docked" ? "true" : "false"}
      initial={false}
      animate={mode === "docked" ? { x: 0, opacity: 1 } : undefined}
      exit={mode === "docked" ? { x: 24, opacity: 0 } : undefined}
      transition={{ duration: 0.18, ease: "easeOut" }}
      style={panelStyle}
      className={cn(
        "relative z-20 flex flex-col overflow-hidden border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.58)] shadow-[0_16px_48px_rgba(0,0,0,0.5),0_0_0_1px_rgba(231,229,224,0.05)] backdrop-blur-[32px]",
        mode === "docked" ? dockedInset : "absolute inset-0 rounded-none border-l-0",
      )}
    >
      {mode === "docked" && (panelId === "viewport" || panelId === "taskBoard") && (
        <div
          aria-hidden
          data-panel-resize-edge="left"
          onPointerDown={startPanelResize}
          className="absolute bottom-0 left-[-4px] top-0 z-10 w-2 cursor-ew-resize bg-transparent"
        />
      )}
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-3.5">
        <Icon size={13} style={{ color: toneVar[config.tone] }} />
        <span className="mono min-w-0 shrink-0 truncate text-[10px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">
          {config.chromeTitle}
        </span>
        {showViewportCodePath ? (
          <span className="mono min-w-0 flex-1 truncate text-[10px] font-semibold tracking-[0.3px] text-[var(--text-muted)]">
            &middot; {codeActiveFilePath}
          </span>
        ) : (
          <span className="min-w-0 flex-1" />
        )}
        {mode === "docked" ? (
          <button
            data-panel-popout={panelId}
            title={`Pop out ${config.chromeTitle}`}
            onClick={() => void detachPanel(panelId)}
            className="flex h-[22px] w-[22px] items-center justify-center rounded-[6px] border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
          >
            <ExternalLink size={11} />
          </button>
        ) : (
          <button
            data-panel-dock={panelId}
            title={`Dock ${config.chromeTitle}`}
            onClick={() => void requestDockFromDetached(panelId)}
            className="mono rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.09)] px-2 py-1 text-[10px] font-semibold uppercase text-[var(--mode-accent)]"
          >
            Dock
          </button>
        )}
        <button
          data-panel-close={panelId}
          title={`Close ${config.chromeTitle}`}
          onClick={() => void closePanel(panelId)}
          className="flex h-[22px] w-[22px] items-center justify-center rounded-[6px] border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--status-red)]"
        >
          <X size={11} />
        </button>
      </div>
      {children}
    </motion.aside>
  );
}

function CodeFilesDrawer() {
  useTransitionLifecycle("CodeFilesDrawer");
  const interactionMode = useChatHistoryStore((state) => state.interactionMode);
  const sessionWorkspaceRoot = useChatHistoryStore((state) => state.workspaceRoot);
  const workspaceRoot = useCodeModeStore((state) => state.workspaceRoot);
  const tree = useCodeModeStore((state) => state.tree);
  const activeFilePath = useCodeModeStore((state) => state.activeFilePath);
  const loadWorkspace = useCodeModeStore((state) => state.loadWorkspace);
  const selectFile = useCodeModeStore((state) => state.selectFile);
  const setDiffScope = useCodeModeStore((state) => state.setDiffScope);
  const pickWorkspaceRoot = useCodeModeStore((state) => state.pickWorkspaceRoot);
  const editPolicy = useCodeModeStore((state) => state.editPolicy);
  const setEditPolicy = useCodeModeStore((state) => state.setEditPolicy);
  const gitStatus = useCodeModeStore((state) => state.gitStatus);
  const gitBranches = useCodeModeStore((state) => state.gitBranches);
  const gitBranchError = useCodeModeStore((state) => state.gitBranchError);
  const gitBranchLoading = useCodeModeStore((state) => state.gitBranchLoading);
  const refreshGitStatus = useCodeModeStore((state) => state.refreshGitStatus);
  const refreshGitBranches = useCodeModeStore((state) => state.refreshGitBranches);
  const checkoutBranch = useCodeModeStore((state) => state.checkoutBranch);
  const createAndCheckoutBranch = useCodeModeStore((state) => state.createAndCheckoutBranch);
  const lastError = useCodeModeStore((state) => state.lastError);
  const files = tree?.files ?? [];
  const nodes = useMemo(
    () => buildWorkspaceTreeNodes(files, tree?.directoryStats),
    [files, tree?.directoryStats],
  );
  const branchLabel = gitStatus?.currentBranch || gitBranches?.current || tree?.branch || "no-root";
  // Folders start collapsed: the set holds only folders the user opened, so a
  // tree refresh can never re-expand anything the user didn't open themselves.
  const [expandedFolders, setExpandedFolders] = useState<ReadonlySet<string>>(new Set());
  const [branchPickerOpen, setBranchPickerOpen] = useState(false);
  const [treeSearch, setTreeSearch] = useState("");
  const { nodes: searchedNodes, matchedFolders } = useMemo(
    () => filterWorkspaceTreeNodes(nodes, treeSearch),
    [nodes, treeSearch],
  );
  const visibleNodes = treeSearch.trim() ? searchedNodes : nodes;
  const effectiveExpandedFolders = treeSearch.trim()
    ? new Set([...expandedFolders, ...matchedFolders])
    : expandedFolders;
  const [treeContextMenu, setTreeContextMenu] = useState<TreeContextMenuState | null>(null);

  useEffect(() => {
    void loadWorkspace(sessionWorkspaceRoot);
  }, [loadWorkspace, sessionWorkspaceRoot]);

  useEffect(() => {
    // A different root is a different tree; the previous root's expansion
    // paths are not user intent for this one.
    setExpandedFolders(new Set());
  }, [workspaceRoot]);

  useEffect(() => {
    if (!branchPickerOpen) return;
    void refreshGitStatus();
    void refreshGitBranches();
  }, [branchPickerOpen, refreshGitBranches, refreshGitStatus]);

  const handleFolderClick = (path: string) => {
    setExpandedFolders((current) => toggleFolderExpansion(current, path));
    // Selecting a folder scopes the diff area to the combined diffs of every
    // changed file beneath it; selecting a file narrows to that file alone.
    setDiffScope({ path, kind: "folder" });
  };

  const requestCodeTabFocus = useCodeModeStore((state) => state.requestCodeTabFocus);

  const handleFileClick = (path: string) => {
    setDiffScope({ path, kind: "file" });
    void selectFile(path);
    void openPanelDocked("viewport").catch(() => undefined);
    requestCodeTabFocus();
  };

  return (
    <motion.aside
      initial={false}
      animate={{ x: 0, opacity: 1 }}
      transition={{ duration: 0.22, ease: "easeOut" }}
      data-code-files-drawer="true"
      data-panel-id="projectRoot"
      data-workspace-root={workspaceRoot ?? ""}
      data-branch={tree?.branch ?? ""}
      data-aggregate-added={tree?.aggregateAdded ?? 0}
      data-aggregate-removed={tree?.aggregateRemoved ?? 0}
      className="absolute bottom-4 left-[60px] top-10 z-20 flex w-[288px] flex-col overflow-hidden rounded-[18px] border border-[var(--glass-border-hi)] bg-[rgba(28,28,32,0.66)] shadow-[0_22px_52px_rgba(0,0,0,0.44),0_0_0_1px_rgba(201,168,76,0.04)] backdrop-blur-[34px]"
    >
      <div className="flex items-center gap-2 border-b border-[var(--glass-border)] px-4 py-3">
        <Folder size={12} className="text-[var(--mode-accent)]" />
        <span className="mono min-w-0 flex-1 truncate text-[10px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">
          Project Root
        </span>
        <button
          data-panel-close="projectRoot"
          title="Close Project Root"
          onClick={() => void closePanel("projectRoot")}
          className="flex h-[22px] w-[22px] items-center justify-center rounded-[6px] border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--status-red)]"
        >
          <X size={11} />
        </button>
      </div>
      {workspaceRoot && interactionMode === "code" && (
        <div
          data-project-root-path={workspaceRoot}
          title={workspaceRoot}
          className="mono flex items-center gap-2 border-b border-[var(--glass-border)] px-4 py-2 text-[10.5px] text-[var(--accent-gold)]"
        >
          <Folder size={11} style={{ color: toneVar.gold }} />
          <span className="min-w-0 flex-1 truncate font-semibold">{rootLabel(workspaceRoot)}</span>
        </div>
      )}
      {workspaceRoot && (
        <div
          data-edit-policy-control="true"
          data-edit-policy={editPolicy}
          className="mono flex items-center gap-1 border-b border-[var(--glass-border)] px-4 py-2"
        >
          {(["ledger", "staging"] as const).map((policy) => (
            <button
              key={policy}
              type="button"
              data-edit-policy-option={policy}
              data-active={editPolicy === policy}
              title={policy === "ledger" ? "Apply edits with undo tracking." : "Stage edits for review before writing."}
              onClick={() => void setEditPolicy(policy).catch(() => undefined)}
              className={`h-6 flex-1 rounded-[7px] border px-2 text-[9px] font-semibold uppercase tracking-[0.5px] transition ${
                editPolicy === policy
                  ? "border-[rgba(var(--mode-accent-rgb),0.38)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)]"
                  : "border-[var(--glass-border)] bg-[rgba(16,16,18,0.28)] text-[var(--text-secondary)] hover:border-[var(--glass-border-hi)]"
              }`}
            >
              {policy}
            </button>
          ))}
        </div>
      )}
      {workspaceRoot && nodes.length > 0 && (
        <div className="border-b border-[var(--glass-border)] px-3 py-2">
          <div className="relative">
            <Search size={11} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--text-muted)]" />
            <input
              data-project-root-search="true"
              value={treeSearch}
              onChange={(event) => setTreeSearch(event.currentTarget.value)}
              placeholder="Search files"
              className="mono h-7 w-full rounded-[7px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.4)] pl-7 pr-2 text-[10px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </div>
        </div>
      )}
      {tree?.truncated && (
        <div data-project-root-truncated="true" className="mono border-b border-[rgba(201,168,76,0.24)] bg-[rgba(201,168,76,0.06)] px-3 py-1.5 text-[9.5px] text-[var(--accent-gold)]">
          Showing {tree.files.length} of {tree.totalFiles} files
        </div>
      )}
      <div className="flex-1 overflow-auto px-3 py-3">
        {lastError && (
          <div className="mb-2 rounded-[7px] border border-[rgba(217,85,85,0.28)] bg-[rgba(217,85,85,0.08)] px-2 py-1.5 text-[10px] font-semibold text-[var(--status-red)]">
            {lastError}
          </div>
        )}
        {!workspaceRoot ? (
          <div data-project-root-empty-state="true" className="flex flex-col gap-2.5 rounded-[10px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.35)] px-3 py-3">
            <span className="text-[11.5px] font-semibold leading-[1.5] text-[var(--text-secondary)]">
              Select a project root folder to begin.
            </span>
            <button
              type="button"
              data-project-root-select="true"
              onClick={() => void pickWorkspaceRoot().catch(() => undefined)}
              className="mono self-start rounded-[8px] border border-[rgba(201,168,76,0.32)] bg-[rgba(201,168,76,0.08)] px-2.5 py-1.5 text-[10px] font-semibold uppercase tracking-[0.5px] text-[var(--accent-gold)] transition hover:border-[rgba(201,168,76,0.52)]"
            >
              Select root
            </button>
          </div>
        ) : nodes.length === 0 ? (
          <div className="mono rounded-[7px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.35)] px-2.5 py-2 text-[10px] text-[var(--text-muted)]">
            This folder has no files to show.
          </div>
        ) : visibleNodes.length === 0 ? (
          <div className="mono rounded-[7px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.35)] px-2.5 py-2 text-[10px] text-[var(--text-muted)]">
            No files match "{treeSearch}".
          </div>
        ) : (
          <WorkspaceTreeRows
            nodes={visibleNodes}
            depth={0}
            expandedFolders={effectiveExpandedFolders}
            activeFilePath={activeFilePath}
            onFolderClick={handleFolderClick}
            onFileClick={handleFileClick}
            onContextMenu={(event, node) => {
              event.preventDefault();
              setTreeContextMenu({ x: event.clientX, y: event.clientY, node });
            }}
          />
        )}
      </div>
      {treeContextMenu && workspaceRoot && (
        <TreeRowContextMenu
          state={treeContextMenu}
          onClose={() => setTreeContextMenu(null)}
          onScopeLiveDiff={(node) => {
            setDiffScope({ path: node.path, kind: node.kind === "folder" ? "folder" : "file" });
            void openPanelDocked("viewport").catch(() => undefined);
            useCodeModeStore.getState().requestLiveDiffFocus();
          }}
        />
      )}
      {branchPickerOpen && workspaceRoot && (
        <BranchPicker
          branches={gitBranches}
          loading={gitBranchLoading}
          error={gitBranchError}
          onClose={() => setBranchPickerOpen(false)}
          onCheckout={async (branchName) => {
            await checkoutBranch(branchName);
            setBranchPickerOpen(false);
          }}
          onCreate={async (branchName) => {
            await createAndCheckoutBranch(branchName);
            setBranchPickerOpen(false);
          }}
        />
      )}
      <div className="mono flex items-center gap-2 border-t border-[var(--glass-border)] px-4 py-3 text-[10px] text-[var(--text-secondary)]">
        <GitBranch size={11} />
        <button
          type="button"
          data-project-root-branch-trigger="true"
          data-branch-picker-open={branchPickerOpen}
          disabled={!workspaceRoot}
          onClick={() => setBranchPickerOpen((open) => !open)}
          className="min-w-0 flex-1 truncate rounded-[5px] text-left font-semibold text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-default disabled:hover:text-[var(--text-secondary)]"
          title={branchLabel}
        >
          {branchLabel}
        </button>
        <span className="text-[var(--status-green)]">+{tree?.aggregateAdded ?? 0}</span>
        <span className="text-[var(--status-red)]">-{tree?.aggregateRemoved ?? 0}</span>
      </div>
    </motion.aside>
  );
}

interface TreeContextMenuState {
  x: number;
  y: number;
  node: WorkspaceTreeNode;
}

function WorkspaceTreeRows({
  nodes,
  depth,
  expandedFolders,
  activeFilePath,
  onFolderClick,
  onFileClick,
  onContextMenu,
}: {
  nodes: WorkspaceTreeNode[];
  depth: number;
  expandedFolders: ReadonlySet<string>;
  activeFilePath: string | null;
  onFolderClick: (path: string) => void;
  onFileClick: (path: string) => void;
  onContextMenu: (event: MouseEvent<HTMLElement>, node: WorkspaceTreeNode) => void;
}) {
  return (
    <>
      {nodes.map((node) =>
        node.kind === "folder" ? (
          <div key={node.path}>
            <button
              type="button"
              data-code-mode-folder={node.path}
              data-folder-collapsed={!isFolderExpanded(expandedFolders, node.path)}
              onClick={() => onFolderClick(node.path)}
              onContextMenu={(event) => onContextMenu(event, node)}
              className="mono flex h-7 w-full items-center gap-1.5 rounded-[6px] px-2 text-left text-[11px] font-semibold text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              style={{ paddingLeft: 8 + depth * 14 }}
            >
              <ChevronDown
                size={9}
                className={cn("shrink-0 text-[var(--text-muted)] transition-transform", !isFolderExpanded(expandedFolders, node.path) && "-rotate-90")}
              />
              <Folder size={11} className="shrink-0 text-[var(--mode-accent)]" />
              <span className="min-w-0 flex-1 truncate">{node.name}</span>
              {(node.added > 0 || node.removed > 0) && !isFolderExpanded(expandedFolders, node.path) && (
                <span className="shrink-0 text-[10px]">
                  <span className="text-[var(--status-green)]">+{node.added}</span>{" "}
                  <span className="text-[var(--status-red)]">-{node.removed}</span>
                </span>
              )}
            </button>
            {isFolderExpanded(expandedFolders, node.path) && (
              <WorkspaceTreeRows
                nodes={node.children}
                depth={depth + 1}
                expandedFolders={expandedFolders}
                activeFilePath={activeFilePath}
                onFolderClick={onFolderClick}
                onFileClick={onFileClick}
                onContextMenu={onContextMenu}
              />
            )}
          </div>
        ) : (
          <FileRow
            key={node.path}
            node={node}
            depth={depth}
            active={activeFilePath === node.path}
            onSelect={() => onFileClick(node.path)}
            onContextMenu={(event) => onContextMenu(event, node)}
          />
        ),
      )}
    </>
  );
}

function FileRow({
  node,
  depth,
  active = false,
  onSelect,
  onContextMenu,
}: {
  node: WorkspaceTreeFileNode;
  depth: number;
  active?: boolean;
  onSelect?: () => void;
  onContextMenu?: (event: MouseEvent<HTMLElement>) => void;
}) {
  const tone: Tone = node.pending ? "gold" : node.untracked ? "accent" : node.added > 0 || node.removed > 0 ? "green" : "muted";
  const delta = node.added || node.removed ? `+${node.added} -${node.removed}` : "";
  return (
    <button
      type="button"
      data-code-mode-file={node.path}
      data-cd-entity="treeFile"
      data-cd-entity-id={`file:${node.path}`}
      data-pending={node.pending}
      data-added={node.added}
      data-removed={node.removed}
      data-untracked={node.untracked}
      data-modified={node.modified}
      draggable
      onDragStart={(event) => {
        event.dataTransfer.setData("application/x-code-dweller-workspace-file", node.path);
        event.dataTransfer.effectAllowed = "copy";
      }}
      className={cn(
        "mono flex h-7 w-full items-center gap-2 rounded-[6px] px-2 text-left text-[11px] font-semibold",
        active ? "bg-[rgba(231,229,224,0.09)] text-[var(--text-primary)]" : "text-[var(--text-secondary)]",
      )}
      style={{ paddingLeft: 8 + (depth + 1) * 14 }}
      onClick={onSelect}
      onContextMenu={onContextMenu}
    >
      <FileText size={10} style={{ color: toneVar[tone] }} />
      <span className="min-w-0 flex-1 truncate">{node.name}</span>
      {node.untracked && !delta && <span className="text-[9px] uppercase tracking-[0.4px]" style={{ color: toneVar.accent }}>U</span>}
      {delta && <span style={{ color: toneVar[tone] }}>{delta}</span>}
    </button>
  );
}

function TreeRowContextMenu({
  state,
  onClose,
  onScopeLiveDiff,
}: {
  state: TreeContextMenuState;
  onClose: () => void;
  onScopeLiveDiff: (node: WorkspaceTreeNode) => void;
}) {
  const { node } = state;
  const [busyAction, setBusyAction] = useState<string | null>(null);

  useEffect(() => {
    const dismiss = () => onClose();
    window.addEventListener("click", dismiss);
    window.addEventListener("blur", dismiss);
    return () => {
      window.removeEventListener("click", dismiss);
      window.removeEventListener("blur", dismiss);
    };
  }, [onClose]);

  async function openInTerminal() {
    setBusyAction("terminal");
    try {
      const targetDir = node.kind === "folder" ? node.path : node.path.split("/").slice(0, -1).join("/");
      const absolute = await codeModeWorkspaceAbsolutePath(targetDir || ".");
      const uiState = useSessionUiStore.getState();
      await openPanelDocked("console").catch(() => undefined);
      if (!uiState.consoleSnapshot?.running) {
        await uiState.startConsole().catch(() => undefined);
      }
      const shell = useSessionUiStore.getState().consoleSnapshot?.shell ?? "wslBash";
      await uiState.submitConsole(consoleCdCommand(shell, absolute)).catch(() => undefined);
    } finally {
      setBusyAction(null);
      onClose();
    }
  }

  async function copyPath() {
    setBusyAction("copy-path");
    try {
      const absolute = await codeModeWorkspaceAbsolutePath(node.path);
      await navigator.clipboard.writeText(absolute).catch(() => undefined);
    } finally {
      setBusyAction(null);
      onClose();
    }
  }

  async function copyAsMention() {
    if (node.kind !== "file") {
      onClose();
      return;
    }
    setBusyAction("mention");
    try {
      await navigator.clipboard.writeText(`@${node.path}`).catch(() => undefined);
      const file = await codeModeReadWorkspaceFile(node.path);
      await useChatHistoryStore.getState().addSmartPasteAttachment(file.content, node.name);
    } finally {
      setBusyAction(null);
      onClose();
    }
  }

  async function revealInExplorer() {
    setBusyAction("reveal");
    try {
      await codeModeRevealWorkspacePath(node.path);
    } finally {
      setBusyAction(null);
      onClose();
    }
  }

  const items: Array<{ key: string; label: string; icon: LucideIcon; run: () => void }> = [
    { key: "terminal", label: "Open in Terminal", icon: Terminal, run: () => void openInTerminal() },
    { key: "copy-path", label: "Copy path", icon: Copy, run: () => void copyPath() },
    ...(node.kind === "file" ? [{ key: "mention", label: "Copy as @-mention", icon: FileText, run: () => void copyAsMention() }] : []),
    { key: "scope-diff", label: "Scope Live Diff here", icon: Diff, run: () => { onScopeLiveDiff(node); onClose(); } },
    { key: "reveal", label: "Reveal in Explorer", icon: ExternalLink, run: () => void revealInExplorer() },
  ];

  return createPortal(
    <div
      data-tree-context-menu="true"
      onClick={(event) => event.stopPropagation()}
      style={{ position: "fixed", left: Math.min(state.x, window.innerWidth - 220), top: Math.min(state.y, window.innerHeight - 200), zIndex: 300 }}
      className="flex w-[210px] flex-col gap-0.5 rounded-[10px] border border-[var(--glass-border-hi)] bg-[rgba(24,24,27,0.96)] p-1.5 shadow-[0_16px_40px_rgba(0,0,0,0.5)] backdrop-blur-[24px]"
    >
      {items.map((item) => (
        <button
          key={item.key}
          type="button"
          data-tree-context-menu-item={item.key}
          disabled={busyAction !== null}
          onClick={item.run}
          className="mono flex h-7 items-center gap-2 rounded-[6px] px-2 text-left text-[10.5px] font-semibold text-[var(--text-secondary)] transition hover:bg-[rgba(231,229,224,0.11)] hover:text-[var(--text-primary)] disabled:opacity-50"
        >
          <item.icon size={11} />
          <span className="min-w-0 flex-1 truncate">{item.label}</span>
        </button>
      ))}
    </div>,
    document.body,
  );
}

function BranchPicker({
  branches,
  loading,
  error,
  onClose,
  onCheckout,
  onCreate,
}: {
  branches: ReturnType<typeof useCodeModeStore.getState>["gitBranches"];
  loading: boolean;
  error: string | null;
  onClose: () => void;
  onCheckout: (branchName: string) => Promise<void>;
  onCreate: (branchName: string) => Promise<void>;
}) {
  const [query, setQuery] = useState("");
  const entries = useMemo(() => branchEntries(branches), [branches]);
  const filtered = useMemo(() => filterBranches(entries, query), [entries, query]);
  const createName = query.trim();
  const offerCreate = canOfferCreateBranch(createName, entries);

  const runCheckout = async (entry: BranchListEntry) => {
    if (entry.isCurrent) return;
    await onCheckout(checkoutTargetFor(entry)).catch(() => undefined);
  };

  const runCreate = async () => {
    if (!offerCreate) return;
    await onCreate(createName).catch(() => undefined);
  };

  return (
    <div
      data-branch-picker="true"
      className="border-t border-[var(--glass-border)] bg-[rgba(16,16,18,0.58)] px-3 py-3"
    >
      <div className="mb-2 flex items-center gap-2">
        <div className="relative min-w-0 flex-1">
          <Search size={11} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--text-muted)]" />
          <input
            data-branch-search="true"
            value={query}
            onChange={(event) => setQuery(event.currentTarget.value)}
            placeholder="Search branches"
            className="mono h-8 w-full rounded-[7px] border border-[var(--glass-border)] bg-[rgba(28,28,32,0.56)] pl-8 pr-2 text-[10.5px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
        </div>
        <button
          type="button"
          title="Close branch picker"
          onClick={onClose}
          className="flex h-8 w-8 shrink-0 items-center justify-center rounded-[7px] border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--status-red)]"
        >
          <X size={12} />
        </button>
      </div>
      {error && (
        <div data-branch-error="true" className="mb-2 rounded-[7px] border border-[rgba(217,85,85,0.28)] bg-[rgba(217,85,85,0.08)] px-2 py-1.5 text-[10px] font-semibold text-[var(--status-red)]">
          {error}
        </div>
      )}
      <div className="flex max-h-[188px] flex-col gap-1 overflow-auto">
        {filtered.map((entry) => (
          <button
            key={`${entry.isRemote ? "remote" : "local"}:${entry.name}`}
            type="button"
            data-branch-option={entry.name}
            data-branch-current={entry.isCurrent}
            data-branch-remote={entry.isRemote}
            disabled={entry.isCurrent || loading}
            onClick={() => void runCheckout(entry)}
            className={cn(
              "grid h-8 grid-cols-[14px_minmax(0,1fr)_auto] items-center gap-2 rounded-[7px] border px-2 text-left text-[10.5px] transition",
              entry.isCurrent
                ? "border-[rgba(var(--mode-accent-rgb),0.36)] bg-[rgba(231,229,224,0.11)] text-[var(--mode-accent)]"
                : "border-[var(--glass-border)] bg-[rgba(28,28,32,0.36)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]",
              loading && "opacity-60",
            )}
          >
            {entry.isCurrent ? <Check size={11} /> : <GitBranch size={11} />}
            <span className="min-w-0 truncate">{entry.name}</span>
            <span className="text-[9px] uppercase tracking-[0.6px] text-[var(--text-muted)]">
              {entry.isCurrent ? "current" : entry.isRemote ? "remote" : ""}
            </span>
          </button>
        ))}
        {filtered.length === 0 && !offerCreate && (
          <div className="rounded-[7px] border border-[var(--glass-border)] bg-[rgba(28,28,32,0.32)] px-2 py-2 text-[10px] text-[var(--text-muted)]">
            No matching branches.
          </div>
        )}
        {offerCreate && (
          <button
            type="button"
            data-branch-create={createName}
            disabled={loading}
            onClick={() => void runCreate()}
            className="grid h-8 grid-cols-[14px_minmax(0,1fr)] items-center gap-2 rounded-[7px] border border-[rgba(201,168,76,0.34)] bg-[rgba(201,168,76,0.08)] px-2 text-left text-[10.5px] font-semibold text-[var(--accent-gold)] transition hover:border-[rgba(201,168,76,0.52)] disabled:opacity-60"
          >
            <Plus size={11} />
            <span className="min-w-0 truncate">Create {createName}</span>
          </button>
        )}
      </div>
    </div>
  );
}

function rootLabel(path: string) {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : path;
}

function projectKey(path: string) {
  return path
    .replace(/\\/g, "/")
    .replace(/^\/\/\?\//, "")
    .replace(/\/+$/, "")
    .toLowerCase();
}

function filterSessions(sessions: SessionMetadata[], query: string): SessionMetadata[] {
  const normalized = query.trim().toLowerCase();
  if (!normalized) return sessions;
  return sessions.filter((session) =>
    [session.title, session.preview, session.updatedAt, String(session.messageCount)]
      .join(" ")
      .toLowerCase()
      .includes(normalized),
  );
}

function formatSessionTimestamp(value: string): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "unknown";
  const diffMs = Date.now() - date.getTime();
  const minutes = Math.floor(diffMs / 60_000);
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  if (days < 7) return `${days}d`;
  return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function formatSessionTokenCount(tokens: number): string {
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}k`;
  return String(tokens);
}

function ChatSessionsDrawer({ onClose, onOpenLibrary }: { onClose: () => void; onOpenLibrary?: () => void }) {
  const activeSessionId = useChatHistoryStore((state) => state.sessionId);
  const isStreaming = useChatHistoryStore((state) => state.isStreaming);
  const refreshToken = useChatHistoryStore((state) => state.sessionListRefreshToken);
  const createNewSession = useChatHistoryStore((state) => state.createNewSession);
  const loadSessionById = useChatHistoryStore((state) => state.loadSessionById);
  const deleteSessionById = useChatHistoryStore((state) => state.deleteSessionById);
  const listSessions = useChatHistoryStore((state) => state.listSessions);
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);
  const [registeredProjects, setRegisteredProjects] = useState<ProjectRecord[]>([]);
  const [query, setQuery] = useState("");
  const [tab, setTab] = useState<"chats" | "projects">("chats");
  const [collapsedProjects, setCollapsedProjects] = useState<Set<string>>(() => new Set());
  const [addingProject, setAddingProject] = useState(false);
  const [projectError, setProjectError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void Promise.all([listSessions(), listProjects()]).then(([nextSessions, nextProjects]) => {
      if (cancelled) return;
      setSessions(nextSessions);
      setRegisteredProjects(nextProjects);
    });
    return () => {
      cancelled = true;
    };
  }, [listSessions, refreshToken]);

  const filtered = filterSessions(sessions, query)
    .filter((session) => !session.archived)
    .sort((left, right) => Number(right.pinned) - Number(left.pinned));
  const chats = filtered.filter((session) => !session.workspaceRoot);
  const projectGroups = new Map<string, { workspaceRoot: string; sessions: SessionMetadata[] }>();
  for (const project of registeredProjects) {
    projectGroups.set(projectKey(project.workspaceRoot), {
      workspaceRoot: project.workspaceRoot,
      sessions: [],
    });
  }
  for (const session of filtered) {
    if (!session.workspaceRoot) continue;
    const key = projectKey(session.workspaceRoot);
    const group = projectGroups.get(key) ?? {
      workspaceRoot: session.workspaceRoot,
      sessions: [],
    };
    group.sessions.push(session);
    projectGroups.set(key, group);
  }
  const normalizedQuery = query.trim().toLowerCase();
  const projects = Array.from(projectGroups.values())
    .filter((project) => !normalizedQuery
      || project.workspaceRoot.toLowerCase().includes(normalizedQuery)
      || rootLabel(project.workspaceRoot).toLowerCase().includes(normalizedQuery)
      || project.sessions.length > 0)
    .sort((left, right) => rootLabel(left.workspaceRoot).localeCompare(rootLabel(right.workspaceRoot)));

  const handleNewSession = async (workspaceRoot?: string) => {
    await createNewSession(workspaceRoot ?? null);
    setSessions(await listSessions());
    onClose();
  };

  const handleLoad = async (sessionId: string) => {
    await loadSessionById(sessionId);
    onClose();
  };

  const handleUpdate = async (patch: Parameters<typeof updateSessionOrganization>[0]) => {
    const updated = await updateSessionOrganization(patch);
    if (patch.sessionId === activeSessionId && patch.setWorkspaceRoot) {
      await useChatHistoryStore.getState().setWorkspaceRootForSession(
        updated.workspaceRoot ?? null,
        { persist: false },
      );
      await useCodeModeStore.getState().loadWorkspace(updated.workspaceRoot ?? null);
    }
    setSessions(await listSessions());
    setRegisteredProjects(await listProjects());
  };

  const handleAddProject = async () => {
    setProjectError(null);
    setAddingProject(true);
    try {
      const workspaceRoot = await pickProjectRootFolder();
      if (!workspaceRoot) return;
      await addProject(workspaceRoot);
      setRegisteredProjects(await listProjects());
      setTab("projects");
    } catch (error) {
      setProjectError(describeError(error));
    } finally {
      setAddingProject(false);
    }
  };

  const handleDelete = async (session: SessionMetadata) => {
    if (!window.confirm(`Delete session "${session.title}"?`)) return;
    await deleteSessionById(session.sessionId);
    setSessions(await listSessions());
  };

  return (
    <motion.aside
      initial={false}
      animate={{ x: 0, opacity: 1 }}
      transition={{ duration: 0.2, ease: "easeOut" }}
      data-session-sidebar="chat"
      className="absolute bottom-4 left-[60px] top-4 z-40 flex w-[clamp(340px,32vw,380px)] flex-col overflow-hidden rounded-[var(--r-lg)] border border-[var(--glass-border-hi)] bg-[var(--glass-bg-strong)] shadow-[0_20px_52px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[36px]"
    >
      <div className="flex items-center gap-3 px-4 pb-3 pt-4">
        <MessageCircle size={15} className="text-[var(--mode-accent)]" />
        <span className="text-[var(--font-label)] font-semibold uppercase tracking-[1.5px] text-[var(--text-secondary)]">Sessions</span>
        {onOpenLibrary && (
          <button type="button" data-open-chat-library onClick={onOpenLibrary} className="mono ml-auto text-[9px] uppercase tracking-[1px] text-[var(--text-muted)] hover:text-[var(--mode-accent)]">
            Library
          </button>
        )}
        <button title="Close sessions" onClick={onClose} className={cn("text-[var(--text-secondary)] hover:text-[var(--mode-accent)]", !onOpenLibrary && "ml-auto")}>
          <X size={18} />
        </button>
      </div>
      <div className="grid grid-cols-2 border-y border-[var(--glass-border)] px-3">
        {(["chats", "projects"] as const).map((value) => (
          <button key={value} type="button" onClick={() => setTab(value)} className={cn("h-9 border-b text-[10px] font-semibold uppercase tracking-[1.2px]", tab === value ? "border-[var(--mode-accent)] text-[var(--mode-accent)]" : "border-transparent text-[var(--text-muted)]")}>
            {value === "chats" ? "Chats" : "Projects"}
          </button>
        ))}
      </div>
      <div className="flex-1 overflow-auto px-3 py-3">
        {tab === "chats" && (
          <button onClick={() => void handleNewSession()} data-session-new className="mb-3 flex h-10 w-full items-center gap-2 rounded-[8px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.04)] px-3 text-left text-[11px] font-semibold text-[var(--text-primary)]">
            <Plus size={13} className="text-[var(--accent-gold)]" /> New chat
          </button>
        )}
        {tab === "projects" && (
          <button
            type="button"
            onClick={() => void handleAddProject()}
            disabled={addingProject}
            data-project-add
            className="mb-3 flex h-10 w-full items-center gap-2 rounded-[8px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.04)] px-3 text-left text-[11px] font-semibold text-[var(--text-primary)] disabled:opacity-50"
          >
            <FolderPlus size={13} className="text-[var(--accent-gold)]" />
            {addingProject ? "Selecting project folder..." : "Add project"}
          </button>
        )}
        {tab === "projects" && projectError && (
          <div className="mb-3 rounded-[8px] border border-[rgba(217,85,85,0.28)] bg-[rgba(217,85,85,0.08)] px-3 py-2 text-[10px] font-semibold text-[var(--status-red)]">
            {projectError}
          </div>
        )}
        <div className="mb-2 flex h-9 items-center rounded-[8px] border border-[rgba(168,166,158,0.28)] bg-[rgba(16,16,18,0.28)] px-3">
          <Search size={15} className="text-[var(--text-secondary)]" />
          <input
            value={query}
            onChange={(event) => setQuery(event.currentTarget.value)}
            placeholder={tab === "chats" ? "Filter chats" : "Filter projects"}
            className="mono ml-2 min-w-0 flex-1 border-0 bg-transparent text-[10px] tracking-[0.5px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
        </div>
        <div className="flex flex-col gap-1.5" data-session-list="drawer">
          {tab === "chats" && chats.map((session) => (
            <CompactSessionRow key={session.sessionId} session={session} active={session.sessionId === activeSessionId} running={session.sessionId === activeSessionId && isStreaming} onLoad={() => void handleLoad(session.sessionId)} onUpdate={handleUpdate} onDelete={() => handleDelete(session)} />
          ))}
          {tab === "projects" && projects.map(({ workspaceRoot, sessions: projectSessions }) => {
            const collapsed = collapsedProjects.has(workspaceRoot);
            return (
              <div key={workspaceRoot} className="mb-1 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(255,255,255,0.015)]">
                <div className="flex h-10 items-center px-2">
                  <button type="button" onClick={() => setCollapsedProjects((current) => { const next = new Set(current); if (next.has(workspaceRoot)) next.delete(workspaceRoot); else next.add(workspaceRoot); return next; })} className="flex min-w-0 flex-1 items-center gap-2 text-left">
                    <ChevronRight size={12} className={cn("shrink-0 transition", !collapsed && "rotate-90")} />
                    <span className="min-w-0 flex-1 truncate text-[10px] font-bold text-[var(--text-primary)]" title={workspaceRoot}>{rootLabel(workspaceRoot)}</span>
                  </button>
                  <button type="button" title="New session in project" onClick={() => void handleNewSession(workspaceRoot)} className="flex h-6 w-6 items-center justify-center rounded-[5px] text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.06)] hover:text-[var(--mode-accent)]"><Plus size={12} /></button>
                </div>
                {!collapsed && projectSessions.map((session) => (
                  <CompactSessionRow key={session.sessionId} session={session} active={session.sessionId === activeSessionId} running={session.sessionId === activeSessionId && isStreaming} nested onLoad={() => void handleLoad(session.sessionId)} onUpdate={handleUpdate} onDelete={() => handleDelete(session)} />
                ))}
              </div>
            );
          })}
          {((tab === "chats" && chats.length === 0) || (tab === "projects" && projects.length === 0)) && (
            <div className="mono rounded-[10px] border border-[var(--glass-border)] px-4 py-5 text-center text-[12px] tracking-[1px] text-[var(--text-secondary)]">
              {tab === "chats" ? "No chats found" : "No project sessions found"}
            </div>
          )}
        </div>
      </div>
    </motion.aside>
  );
}

/**
 * Blocking confirmation shown when a message carries an image but the active
 * model's vision capability is absent or unknown. Send Anyway ships the text
 * manifest only; Cancel returns to the composer with the attachment intact.
 */
function VisionWarningDialog() {
  const warning = useChatHistoryStore((state) => state.visionWarning);
  const confirmSend = useChatHistoryStore((state) => state.confirmVisionWarningSend);
  const cancel = useChatHistoryStore((state) => state.cancelVisionWarning);
  if (!warning) return null;
  return (
    <div className="fixed inset-0 z-[420] flex items-center justify-center bg-[rgba(11,11,13,0.7)]">
      <div data-vision-warning className="max-w-[460px] rounded-[14px] border border-[rgba(217,144,58,0.4)] bg-[rgba(22,22,25,0.97)] p-5">
        <div className="mono mb-2 text-[11px] font-semibold uppercase tracking-[1.5px] text-[var(--accent-gold)]">
          Model may not see this image
        </div>
        <p className="mb-4 text-[12px] leading-[1.6] text-[var(--text-secondary)]">{PAINTING_NEEDS_VISION_MESSAGE}</p>
        <div className="flex justify-end gap-2">
          <button
            type="button"
            onClick={cancel}
            className="mono rounded-[8px] border border-[var(--glass-border)] px-3 py-1.5 text-[11px] text-[var(--text-secondary)]"
          >
            Cancel
          </button>
          <button
            type="button"
            onClick={() => void confirmSend()}
            className="mono rounded-[8px] border border-[rgba(217,144,58,0.5)] bg-[rgba(217,144,58,0.12)] px-3 py-1.5 text-[11px] font-semibold text-[var(--status-amber)]"
          >
            Send Anyway
          </button>
        </div>
      </div>
    </div>
  );
}

function ToolsDrawer({ onClose, setActiveView }: { onClose: () => void; setActiveView: (view: ViewId) => void }) {
  const drawerRef = useRef<HTMLElement | null>(null);
  // Click-outside to collapse. Clicks on the left rail are ignored so the rail's
  // own Tools toggle keeps working; content clicks pass through (capture phase,
  // no stopPropagation) so a single click both closes the drawer and hits its
  // target. Escape also closes.
  useEffect(() => {
    const handlePointer = (event: globalThis.PointerEvent) => {
      const target = event.target as Element | null;
      if (!target) return;
      if (drawerRef.current?.contains(target)) return;
      if (target.closest?.("[data-left-rail]")) return;
      onClose();
    };
    const handleKey = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("pointerdown", handlePointer, true);
    document.addEventListener("keydown", handleKey);
    return () => {
      document.removeEventListener("pointerdown", handlePointer, true);
      document.removeEventListener("keydown", handleKey);
    };
  }, [onClose]);
  const tools = buildToolsDrawerItems(false).map((tool) => ({
    ...tool,
    icon:
      tool.action === "viewport"
        ? Eye
        : tool.action === "taskBoard"
          ? Grid2X2
          : tool.action === "console"
            ? Terminal
            : tool.action === "projectRoot"
              ? Folder
              : tool.action === "cavePainting"
                ? PenLine
                : History,
  }));
  // Every action closes the drawer first — selecting a tool never leaves the
  // drawer hanging over it.
  const handleToolAction = (action: ToolsDrawerAction) => {
    onClose();
    if (action === "sessions") {
      setActiveView("sessions");
      return;
    }
    if (action === "cavePainting") {
      window.dispatchEvent(new CustomEvent("cave-paintings:open"));
      return;
    }
    void togglePanelDocked(action).catch(() => undefined);
  };

  return (
    <motion.aside
      ref={drawerRef}
      initial={false}
      animate={{ x: 0, opacity: 1 }}
      transition={{ duration: 0.2, ease: "easeOut" }}
      className="absolute left-[60px] top-4 z-40 flex w-[390px] flex-col overflow-hidden rounded-[18px] border border-[var(--glass-border-hi)] bg-[rgba(28,28,32,0.82)] shadow-[0_20px_52px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[36px]"
    >
      <div className="flex items-center gap-3 border-b border-[var(--glass-border)] px-4 py-4">
        <Box size={15} className="text-[var(--mode-accent)]" />
        <span className="mono text-[12px] font-semibold uppercase tracking-[4px] text-[var(--text-secondary)]">Tools</span>
        <button title="Close tools" onClick={onClose} className="ml-auto text-[var(--text-secondary)] hover:text-[var(--mode-accent)]">
          <X size={18} />
        </button>
      </div>
      <div className="flex flex-col gap-3 px-5 py-5">
        {tools.map((tool) => {
          const Icon = tool.icon;
          return (
            <button
              key={tool.title}
              type="button"
              data-tools-drawer-action={tool.action}
              onClick={() => handleToolAction(tool.action)}
              className="flex min-w-0 items-center gap-4 rounded-[12px] px-1.5 py-2 text-left transition hover:bg-[rgba(255,255,255,0.035)]"
            >
              <span
                className="flex h-10 w-10 shrink-0 items-center justify-center rounded-[11px] border"
                style={{ borderColor: toneAlpha(tool.tone as Tone, 0.28), background: toneAlpha(tool.tone as Tone, 0.08), color: toneVar[tool.tone as Tone] }}
              >
                <Icon size={16} />
              </span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[15px] font-extrabold text-[var(--text-primary)]">{tool.title}</span>
                <span className="mono mt-0.5 block truncate text-[11px] leading-[1.25] tracking-[1px] text-[var(--text-secondary)]">{tool.meta}</span>
              </span>
              {tool.keyHint && <span className="mono ml-auto shrink-0 text-[10px] text-[var(--text-secondary)]">{tool.keyHint}</span>}
            </button>
          );
        })}
      </div>
    </motion.aside>
  );
}

// Task Board state presentation + per-card control model lives in
// components/taskBoardModel.ts (TASKBOARD-POLISH-001) so it is unit-testable.

type NormalizedTaskObservation =
  | { kind: "reasoning-group"; key: string; content: string; count: number }
  | { kind: "tool-pair"; key: string; command: Record<string, unknown>; tool: Record<string, unknown> }
  | { kind: "event"; key: string; event: Record<string, unknown> };

function asRecord(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
}

function stringValue(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function numberValue(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function commandExitCode(output: Record<string, unknown>): number | null {
  return numberValue(output.exitCode) ?? numberValue(output.status);
}

function stableObservationKey(value: unknown, index: number): string {
  const text = JSON.stringify(value) || String(value);
  let hash = 2166136261;
  for (let i = 0; i < text.length; i += 1) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return `observation-${index}-${(hash >>> 0).toString(36)}`;
}

function compactObservationText(value: unknown, max = 520): string {
  const text = typeof value === "string" ? value : JSON.stringify(value, null, 2);
  const compact = String(text ?? "").replace(/\s+/g, " ").trim();
  return compact.length > max ? `${compact.slice(0, max - 14)}...[truncated]` : compact;
}

function isRunCommandTool(record: Record<string, unknown>, command: string): boolean {
  if (record.type !== "toolExecuted" && record.type !== "tool_executed") return false;
  if (stringValue(record.toolName) !== "run_command") return false;
  const input = asRecord(record.input);
  const argumentsRecord = asRecord(record.arguments);
  return stringValue(input.command) === command || stringValue(argumentsRecord.command) === command;
}

function normalizeTaskObservations(observations: unknown[]): NormalizedTaskObservation[] {
  const normalized: NormalizedTaskObservation[] = [];
  for (let index = 0; index < observations.length; index += 1) {
    const record = asRecord(observations[index]);
    if (record.type === "reasoningStep") {
      const start = index;
      const pieces: string[] = [];
      while (index < observations.length) {
        const next = asRecord(observations[index]);
        if (next.type !== "reasoningStep") break;
        pieces.push(stringValue(next.content));
        index += 1;
      }
      index -= 1;
      normalized.push({
        kind: "reasoning-group",
        key: `reasoning-${start}-${index}`,
        content: pieces.join("").trim(),
        count: pieces.length,
      });
      continue;
    }

    if (record.type === "commandRan") {
      const command = stringValue(record.command);
      const next = asRecord(observations[index + 1]);
      const afterNext = asRecord(observations[index + 2]);
      if (
        command &&
        stringValue(record.status) === "running" &&
        next.type === "commandRan" &&
        stringValue(next.command) === command &&
        isRunCommandTool(afterNext, command)
      ) {
        normalized.push({
          kind: "tool-pair",
          key: `tool-pair-${index}`,
          command: next,
          tool: afterNext,
        });
        index += 2;
        continue;
      }
      if (command && isRunCommandTool(next, command)) {
        normalized.push({
          kind: "tool-pair",
          key: `tool-pair-${index}`,
          command: record,
          tool: next,
        });
        index += 1;
        continue;
      }
    }

    normalized.push({ kind: "event", key: stableObservationKey(record, index), event: record });
  }
  return normalized;
}

function TaskBoardDrawer({
  mode,
  rightOffset,
}: {
  mode: "docked" | "detached";
  rightOffset?: number;
}) {
  useTransitionLifecycle("TaskBoardDrawer", { mode });
  const tasks = useTaskBoardStore((state) => state.tasks);
  const bindings = useTaskBoardStore((state) => state.bindings);
  const loading = useTaskBoardStore((state) => state.loading);
  const lastError = useTaskBoardStore((state) => state.lastError);
  const createTask = useTaskBoardStore((state) => state.createTask);
  const [newTaskText, setNewTaskText] = useState("");
  const sortedTasks = [...tasks].sort((left, right) => {
    const order = taskStatusOrder(left.status) - taskStatusOrder(right.status);
    return order === 0 ? left.created.localeCompare(right.created) : order;
  });
  const sections: Array<{
    id: string;
    label: string;
    statuses: TaskStatus[];
    empty: string;
    filter?: (task: TaskBoardTask) => boolean;
    hideWhenEmpty?: boolean;
  }> = [
    { id: "active", label: "Active", statuses: ["active"], empty: "No active task." },
    {
      // Derived projection: queued tasks whose blocker outlived the stall
      // threshold. Surfaced above QUEUED so a stalled pipeline reads as
      // stalled, not patient.
      id: "stalled",
      label: "Stalled",
      statuses: ["queued"],
      filter: (task) => isStalledTask(task),
      empty: "",
      hideWhenEmpty: true,
    },
    {
      id: "queued",
      label: "Queued",
      statuses: ["queued"],
      filter: (task) => !isStalledTask(task),
      empty: "Queue empty.",
    },
    { id: "interrupted", label: "Interrupted", statuses: ["interrupted"], empty: "No interrupted tasks." },
    {
      id: "needs_planning_review",
      label: "Planning Review",
      statuses: ["needs_planning_review"],
      empty: "No plans awaiting review.",
    },
    {
      id: "pending_agent_review",
      label: "Pending Agent Review",
      statuses: ["pending_agent_review"],
      empty: "No tasks awaiting agent review.",
    },
    {
      id: "failed_pending_review",
      label: "Failure Triage",
      statuses: ["failed_pending_review"],
      empty: "Nothing in automated failure triage.",
    },
    {
      id: "awaiting_user_review",
      label: "Incomplete · Pending User Review",
      statuses: ["awaiting_user_review"],
      empty: "No incomplete tasks awaiting your decision.",
    },
    {
      id: "pending_user_review",
      label: "Completed · Pending User Review",
      statuses: ["pending_user_review"],
      empty: "No tasks awaiting your review.",
    },
    {
      id: "blocked_pending_external_read_grant",
      label: "Awaiting External-Read Grant",
      statuses: ["blocked_pending_external_read_grant"],
      empty: "No tasks awaiting external-read approval.",
    },
    {
      id: "terminal",
      label: "Completed / Failed / Cancelled",
      statuses: ["completed", "failed", "cancelled"],
      empty: "No terminal tasks.",
    },
  ];

  useEffect(() => {
    ensureTaskBoardSubscription();
    window.setTimeout(() => {
      void useSessionUiStore.getState().triggerHint("task_board_opened", "surface:task-board");
    }, 120);
  }, []);

  const handleCreate = async () => {
    const description = newTaskText.trim() || "New task board item";
    await createTask({
      description,
      status: "queued",
      source: "user-direct",
      priority: "normal",
    });
    setNewTaskText("");
  };

  return (
    <PanelChrome panelId="taskBoard" mode={mode} rightOffset={rightOffset}>
      <div className="flex h-10 items-center gap-2 border-b border-[var(--glass-border)] px-4">
        <span className="mono text-[10px] font-semibold uppercase tracking-[1.5px] text-[var(--text-secondary)]">
          Tasks
        </span>
        <span
          data-task-board-binding-count={Object.values(bindings.byAgent).filter(Boolean).length}
          className="mono ml-auto text-[9px] text-[var(--text-muted)]"
        >
          {Object.values(bindings.byAgent).filter(Boolean).length} bound
        </span>
        <button aria-label="Add task" data-help="Add task" onClick={() => void handleCreate()} className="text-[var(--text-secondary)] hover:text-[var(--mode-accent)]">
          <Plus size={13} />
        </button>
      </div>
      <form
        data-task-add-form
        onSubmit={(event) => {
          event.preventDefault();
          void handleCreate();
        }}
        className="flex items-center gap-2 border-b border-[var(--glass-border)] px-3 py-2"
      >
        <input
          data-task-add-input
          value={newTaskText}
          onChange={(event) => setNewTaskText(event.currentTarget.value)}
          placeholder="Add task"
          className="min-w-0 flex-1 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.36)] px-2.5 py-1.5 text-[11.5px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
        />
        <button
          type="submit"
          aria-label="Add task"
          data-help="Add task"
          className="flex h-8 w-8 items-center justify-center rounded-[8px] border border-[rgba(201,168,76,0.28)] text-[var(--accent-gold)] hover:bg-[rgba(201,168,76,0.08)]"
        >
          <Plus size={13} />
        </button>
      </form>
      <div data-task-board-list className="flex flex-1 flex-col gap-2 overflow-auto p-2.5">
        {loading && tasks.length === 0 ? (
          <div className="mono rounded-[8px] border border-[var(--glass-border)] px-3 py-3 text-[10px] text-[var(--text-secondary)]">
            loading tasks
          </div>
        ) : sortedTasks.length === 0 ? (
          <div className="flex min-h-[210px] flex-col justify-center gap-3 rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] px-3 py-4">
            <article
              data-placeholder="true"
              className="opacity-40 rounded-[var(--r-md)] border border-dashed border-[var(--glass-border-hi)] bg-[rgba(28,28,32,0.44)] px-3 py-3"
            >
              <div className="mono mb-2 text-[var(--font-label)] font-semibold uppercase tracking-[1px] text-[var(--status-amber)]">
                PLACEHOLDER — example task
              </div>
              <div className="text-[var(--font-ui)] font-semibold text-[var(--text-primary)]">Audit repo state and propose next action</div>
              <div className="mono mt-2 text-[var(--font-label)] text-[var(--text-muted)]">queued → running → review → done</div>
            </article>
            <div className="text-[var(--font-ui)] text-[var(--text-secondary)]">
              Task lifecycle: queued → running → review → done
            </div>
          </div>
        ) : (
          sections.map((section) => {
            const sectionTasks = sortedTasks.filter(
              (task) => section.statuses.includes(task.status) && (section.filter?.(task) ?? true),
            );
            if (section.hideWhenEmpty && sectionTasks.length === 0) return null;
            return (
              <section key={section.id} data-task-section={section.id} className="flex flex-col gap-1.5">
                <div className="mono flex items-center justify-between px-1 text-[9px] font-semibold uppercase tracking-[1.4px] text-[var(--text-muted)]">
                  <span>{section.label}</span>
                  <span>{sectionTasks.length}</span>
                </div>
                {sectionTasks.length === 0 ? (
                  <div className="rounded-[7px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.24)] px-3 py-2 text-[10.5px] font-semibold text-[var(--text-secondary)]">
                    {section.empty}
                  </div>
                ) : (
                  sectionTasks.map((task) => <TaskBoardCard key={task.taskId} task={task} />)
                )}
              </section>
            );
          })
        )}
        {lastError && <div className="text-[10px] font-semibold text-[var(--status-red)]">{lastError}</div>}
      </div>
      <div className="border-t border-[var(--glass-border)] px-4 py-3">
        <div
          aria-label="Reactive via Tauri events"
          className="mono mb-2 flex items-center justify-between text-[9.5px] font-semibold tracking-[1.2px] text-[var(--text-secondary)]"
        >
          <span>{tasks.length} tasks · live</span>
          <span data-task-board-live="true" className="text-[var(--status-green)]">live</span>
        </div>
      </div>
    </PanelChrome>
  );
}

type FailureDecisionMode = "retry" | "accept_partial" | "abandon" | "insert_prerequisite";

function taskStateStripeClass(status: TaskStatus): string {
  switch (status) {
    case "active":
      return "bg-[var(--accent-blue)]";
    case "interrupted":
      return "bg-[var(--mode-accent)]";
    case "needs_planning_review":
    case "pending_agent_review":
      return "bg-[var(--accent-gold)]";
    case "failed_pending_review":
    case "awaiting_user_review":
    case "failed":
      return "bg-[var(--status-red)]";
    case "pending_user_review":
    case "blocked_pending_external_read_grant":
      return "bg-[var(--status-amber)]";
    case "completed":
      return "bg-[var(--status-green)]";
    case "cancelled":
      return "bg-[var(--text-muted)]";
    case "queued":
    default:
      return "bg-[var(--text-secondary)]";
  }
}

function taskStateActionClass(status: TaskStatus): string {
  switch (status) {
    case "active":
      return "border-[rgba(79,157,217,0.38)] text-[var(--accent-blue)] hover:bg-[rgba(79,157,217,0.1)]";
    case "interrupted":
      return "border-[rgba(var(--mode-accent-rgb),0.36)] text-[var(--mode-accent)] hover:bg-[rgba(231,229,224,0.11)]";
    case "needs_planning_review":
    case "pending_agent_review":
      return "border-[rgba(201,168,76,0.34)] text-[var(--accent-gold)] hover:bg-[rgba(201,168,76,0.1)]";
    case "failed_pending_review":
    case "awaiting_user_review":
    case "failed":
      return "border-[rgba(217,85,85,0.36)] text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.1)]";
    case "pending_user_review":
    case "blocked_pending_external_read_grant":
      return "border-[rgba(217,144,58,0.36)] text-[var(--status-amber)] hover:bg-[rgba(217,144,58,0.1)]";
    case "completed":
      return "border-[rgba(61,186,110,0.32)] text-[var(--status-green)] hover:bg-[rgba(61,186,110,0.1)]";
    case "cancelled":
      return "border-[var(--glass-border)] text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.05)]";
    case "queued":
    default:
      return "border-[var(--glass-border)] text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)]";
  }
}

function compactTaskCardDetail(value: string | null | undefined, limit = 118): string | null {
  const text = value?.replace(/\s+/g, " ").trim();
  if (!text) return null;
  return text.length > limit ? `${text.slice(0, limit - 1).trimEnd()}...` : text;
}

function taskCardInlineDetail(task: TaskBoardTask): { label: string; value: string; tone: "normal" | "warning" | "danger" } | null {
  const review = taskReviewDetails(task);
  if (
    task.status === "failed" ||
    task.status === "failed_pending_review" ||
    task.status === "awaiting_user_review"
  ) {
    const value = compactTaskCardDetail(review.error || review.blockedReason || review.reviewerNotes || review.reviewVerdict);
    const label =
      task.status === "failed_pending_review"
        ? "Triage"
        : task.status === "awaiting_user_review"
          ? "Needs decision"
          : "Error";
    return value ? { label, value, tone: "danger" } : null;
  }
  if (task.status === "pending_agent_review") {
    const value = compactTaskCardDetail(review.agentSummary || review.reviewVerdict || "Awaiting reviewer judgment.");
    return value ? { label: "Submitted", value, tone: "warning" } : null;
  }
  if (task.status === "pending_user_review") {
    const value = compactTaskCardDetail(review.agentSummary || review.reviewerNotes || "Awaiting user verification.");
    return value ? { label: "Ready", value, tone: "warning" } : null;
  }
  if (task.status === "needs_planning_review") {
    const value = compactTaskCardDetail(review.error || review.planningRepairContext?.parseError || "Planner output needs repair.");
    return value ? { label: "Plan", value, tone: "warning" } : null;
  }
  const blocked = compactTaskCardDetail(review.blockedReason);
  return blocked ? { label: "Blocked", value: blocked, tone: "warning" } : null;
}

function taskCardNextStep(task: TaskBoardTask): string | null {
  if (task.status === "needs_planning_review") {
    if (task.agentic?.planningRepairContext) {
      return "Next: use Repair plan to regenerate a corrected executable plan, or open details to inspect the schema error.";
    }
    return "Next: open details to inspect why planning stopped, then re-run the request with a clearer instruction.";
  }
  if (task.status === "failed_pending_review") {
    return "Automated failure triage is deciding; no action needed unless you want to override.";
  }
  if (task.status === "awaiting_user_review") {
    return "Next: automated options are exhausted — choose Retry, Accept partial, Abandon, or Add prerequisite.";
  }
  if (task.status === "pending_user_review") {
    return "Next: open details, then verify or reject with notes.";
  }
  if (task.status === "blocked_pending_external_read_grant") {
    return "Next: grant or deny the requested external-read access.";
  }
  return null;
}

function repairPromptSection(prompt: string, heading: string, stopHeadings: string[]): string | null {
  const marker = `${heading}:`;
  const start = prompt.indexOf(marker);
  if (start < 0) return null;
  const bodyStart = start + marker.length;
  let end = prompt.length;
  for (const stopHeading of stopHeadings) {
    const stop = prompt.indexOf(`\n${stopHeading}:`, bodyStart);
    if (stop >= 0 && stop < end) end = stop;
  }
  const value = prompt.slice(bodyStart, end).trim();
  return value.length > 0 ? value : null;
}

// Must match the heading emitted below in submitPlanningRepair's
// agenticPlanRequest call. If either side changes, replayablePlanningRepairContext
// silently stops unwrapping and a repaired-again card would recursively wrap
// the repair prompt around itself.
const PLANNING_REPAIR_PROMPT_HEADING = "Repair and replan this malformed task-board plan.";

function replayablePlanningRepairContext(context: NonNullable<NonNullable<TaskBoardTask["agentic"]>["planningRepairContext"]>) {
  const nestedPrompt = context.originalUserRequest;
  if (!nestedPrompt.trimStart().startsWith(PLANNING_REPAIR_PROMPT_HEADING)) {
    return context;
  }
  const stopHeadings = [
    "Parse/intake error",
    "Failed field/path",
    "Actionable schema correction",
    "Raw failed planner response",
  ];
  const originalUserRequest = repairPromptSection(nestedPrompt, "Original user request", stopHeadings);
  const rawResponse = repairPromptSection(nestedPrompt, "Raw failed planner response", []);
  return {
    ...context,
    originalUserRequest: originalUserRequest ?? context.originalUserRequest,
    rawResponse: rawResponse ?? context.rawResponse,
  };
}


function TaskBoardCard({ task }: { task: TaskBoardTask }) {
  const [open, setOpen] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [recoveringResult, setRecoveringResult] = useState(false);
  const [recoveredSummary, setRecoveredSummary] = useState("");
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [rejecting, setRejecting] = useState(false);
  const [rejectReason, setRejectReason] = useState("");
  const [failureMode, setFailureMode] = useState<FailureDecisionMode | null>(null);
  const [failureReason, setFailureReason] = useState("");
  const [prerequisiteTitle, setPrerequisiteTitle] = useState("");
  const [prerequisiteCriteria, setPrerequisiteCriteria] = useState("");
  const [prerequisiteKinds, setPrerequisiteKinds] = useState<EvidenceKind[]>([]);
  const [remainderTitle, setRemainderTitle] = useState("");
  const [remainderKinds, setRemainderKinds] = useState<EvidenceKind[]>([]);
  const [repairingPlan, setRepairingPlan] = useState(false);
  const removeTask = useTaskBoardStore((state) => state.removeTask);
  const verifyTask = useTaskBoardStore((state) => state.verifyTask);
  const rejectTask = useTaskBoardStore((state) => state.rejectTask);
  const failureDecision = useTaskBoardStore((state) => state.failureDecision);
  const grantExternalRead = useTaskBoardStore((state) => state.grantExternalRead);
  const denyExternalRead = useTaskBoardStore((state) => state.denyExternalRead);
  const externalReadGrantHistory = useTaskBoardStore((state) => state.externalReadGrantHistory);
  const startTask = useTaskBoardStore((state) => state.startTask);
  const cancelTask = useTaskBoardStore((state) => state.cancelTask);
  const retryInterrupted = useTaskBoardStore((state) => state.retryInterrupted);
  const submitInterruptedResult = useTaskBoardStore((state) => state.submitInterruptedResult);
  const allTasks = useTaskBoardStore((state) => state.tasks);
  const currentAttempt = useTaskBoardStore((state) => state.currentAttempts[task.taskId]);
  const meta = taskStatusMeta[task.status];
  const controls = taskCardControls(task);
  const live = task.status === "active";
  const StateIcon = meta.icon;
  const inlineDetail = taskCardInlineDetail(task);
  const nextStep = taskCardNextStep(task);
  const taskExternalReadHistory = externalReadGrantHistory.filter((record) => record.taskId === task.taskId);
  const timing = taskTimingLabel(task, nowMs);
  const title = taskDisplayTitle(task);
  const parent = task.agentic?.parentTaskId
    ? allTasks.find((candidate) => candidate.taskId === task.agentic?.parentTaskId)
    : undefined;
  const phaseEntries = parent?.phaseRegistry ? Object.values(parent.phaseRegistry) : [];
  const phaseIndex = phaseEntries.findIndex((phase) => phase.id === task.agentic?.phaseId);
  const phase = phaseIndex >= 0 ? phaseEntries[phaseIndex] : undefined;
  const attemptNumber = currentAttempt?.attemptNumber
    ?? Math.max(1, (task.agentic?.attemptLedger?.filter((entry) => entry.actor !== "REVIEWER").length ?? 0) + 1);
  const reworkReason = attemptNumber > 1
    ? task.agentic?.retryConstraints?.reason || task.error || "Previous attempt required changes"
    : null;
  const dependencySummary = task.waitingForPrerequisite
    ? `Waiting for ${task.waitingForPrerequisite}`
    : task.agentic?.blockedReason
      ? task.agentic.blockedReason.replace(/_/g, " ")
      : phase?.dependsOn?.length
        ? `After ${phase.dependsOn.join(", ")}`
        : null;

  useEffect(() => {
    if (!(["active", "queued", "interrupted"] as TaskStatus[]).includes(task.status)) return;
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [task.status]);

  const submitReject = () => {
    void rejectTask(task.taskId, rejectReason.trim() || "Rejected from task card");
    setRejecting(false);
    setRejectReason("");
  };
  const submitFailureDecision = () => {
    if (!failureMode) return;
    const reason = failureReason.trim() || "Resolved from failure review";
    if (failureMode === "insert_prerequisite") {
      const title = prerequisiteTitle.trim();
      const criteria = prerequisiteCriteria.trim();
      if (!title || !criteria) return;
      void failureDecision(task.taskId, {
        decision: failureMode,
        reason,
        blockerType: "dependency_missing",
        prerequisite: {
          blockedTaskId: task.taskId,
          reason,
          requiredEvidence: [criteria],
          prerequisiteTitle: title,
          successCriteria: [criteria],
          // The prerequisite's worker + tools derive from these (spec D3/I3).
          evidenceKinds: prerequisiteKinds,
        },
      });
    } else if (failureMode === "accept_partial" && remainderTitle.trim()) {
      // D4: the unmet portion becomes a visible queued task, never prose.
      void failureDecision(task.taskId, {
        decision: failureMode,
        reason,
        remainder: {
          title: remainderTitle.trim(),
          successCriteria: [],
          evidenceKinds: remainderKinds,
        },
      });
    } else {
      void failureDecision(task.taskId, { decision: failureMode, reason });
    }
    setFailureMode(null);
    setFailureReason("");
    setPrerequisiteTitle("");
    setPrerequisiteCriteria("");
    setPrerequisiteKinds([]);
    setRemainderTitle("");
    setRemainderKinds([]);
  };
  const toggleKind = (
    kind: EvidenceKind,
    kinds: EvidenceKind[],
    setKinds: (next: EvidenceKind[]) => void,
  ) => {
    setKinds(kinds.includes(kind) ? kinds.filter((k) => k !== kind) : [...kinds, kind]);
  };
  const submitPlanningRepair = async () => {
    const context = task.agentic?.planningRepairContext;
    if (!context || repairingPlan) return;
    const repairContext = replayablePlanningRepairContext(context);
    setRepairingPlan(true);
    try {
      const hostMessageId = task.hostMessageId ?? task.taskId;
      // Repair always goes back through CAVEMAN with the failure reason —
      // never a silent deterministic re-intake of the failed raw response,
      // which materialized plans with no visible planner involvement.
      const response = await agenticPlanRequest({
        userRequest: [
          PLANNING_REPAIR_PROMPT_HEADING,
          "",
          "Original user request:",
          repairContext.originalUserRequest,
          "",
          "Parse/intake error:",
          context.parseError,
          "",
          context.failedFieldPath ? `Failed field/path: ${context.failedFieldPath}` : "",
          "",
          "Actionable schema correction:",
          context.actionableSchemaCorrection,
          "",
          "Raw failed planner response:",
          repairContext.rawResponse,
        ].filter(Boolean).join("\n"),
        displayUserRequest: repairContext.originalUserRequest,
        hostMessageId,
        mode: "agentic",
        sessionId: useChatHistoryStore.getState().sessionId ?? undefined,
        repairedFromTaskId: task.taskId,
      });
      await useTaskBoardStore.getState().loadSnapshot();
      if (repairReplacedStaleCard(useTaskBoardStore.getState().tasks, task.taskId, response)) {
        await removeTask(task.taskId);
      }
    } finally {
      setRepairingPlan(false);
    }
  };

  return (
    <>
    <div
      data-task-card
      data-task-id={task.taskId}
      data-task-status={task.status}
      data-task-stalled={isStalledTask(task) || undefined}
      className={cn(
        "relative overflow-hidden rounded-[8px] border py-3 pl-4 pr-3",
        meta.cardClass,
        isStalledTask(task) &&
          "border-[rgba(217,85,85,0.4)] shadow-[inset_3px_0_0_0_var(--status-red)]",
      )}
    >
      <span
        data-task-state-stripe={task.status}
        className={cn("absolute bottom-0 left-0 top-0 w-[4px]", taskStateStripeClass(task.status))}
      />
      <div className="mb-2 flex items-center gap-2">
        <span data-task-state-icon={task.status} className={cn("flex shrink-0 items-center", meta.accentClass)}>
          <StateIcon size={12} className={live ? "animate-pulse" : undefined} />
        </span>
        {task.status === "active" && (
          <span
            data-active-task-dot="true"
            className="h-2 w-2 rounded-full bg-[var(--mode-accent)] shadow-[0_0_10px_rgba(var(--mode-accent-rgb),0.75)]"
          />
        )}
        <span className="mono min-w-0 flex-1 truncate text-[9.5px] font-semibold tracking-[0.5px] text-[var(--text-muted)]">{task.taskId}</span>
        <span className={cn("mono shrink-0 rounded-[4px] border border-current bg-[color-mix(in_srgb,currentColor_10%,transparent)] px-1.5 py-0.5 text-[9px] font-semibold uppercase tracking-[0.8px]", meta.accentClass)}>
          {meta.label}
        </span>
      </div>
      <div data-task-title className="line-clamp-2 text-[13px] font-bold leading-[1.3] text-[var(--text-primary)]">{title}</div>
      {(parent || phase || task.agentic?.soulId) && (
        <div className="mono mt-1.5 flex flex-wrap gap-1 text-[8.5px] font-semibold text-[var(--text-secondary)]">
          {parent && <span className="rounded-[4px] border border-[var(--glass-border)] px-1.5 py-0.5">{taskDisplayTitle(parent)}</span>}
          {phase && <span className="rounded-[4px] border border-[var(--glass-border)] px-1.5 py-0.5">Phase {phaseIndex + 1} of {phaseEntries.length} · {phase.description}</span>}
          {(currentAttempt?.soulId || task.agentic?.soulId) && <span className="rounded-[4px] border border-[var(--glass-border)] px-1.5 py-0.5">{currentAttempt?.soulId || task.agentic?.soulId}</span>}
        </div>
      )}
      <div className="mono mt-1 text-[9px] font-semibold text-[var(--text-muted)]">
        {attemptNumber > 1 ? `Attempt ${attemptNumber}` : "First attempt"}
        {reworkReason ? ` · Rework: ${reworkReason}` : ""}
      </div>
      {dependencySummary && <div className="mt-1 line-clamp-1 text-[10px] font-semibold text-[var(--status-amber)]">{dependencySummary}</div>}
      {timing && (
        <div title={new Date(timing.exact).toLocaleString()} className="mono mt-1 text-[9.5px] font-semibold text-[var(--text-muted)]">
          {timing.text}
        </div>
      )}
      {task.agentic?.derivedFromTaskId && (
        <div
          data-task-follow-up-chip
          className="mono mt-1.5 inline-flex rounded-[4px] border border-[var(--glass-border)] px-1.5 py-0.5 text-[9px] font-semibold text-[var(--text-secondary)]"
        >
          follow-up of {task.agentic.derivedFromTaskId}
        </div>
      )}
      {task.phaseRegistry && (() => {
        // Spec §7.7 — split progress counters. "Implemented" and "verified"
        // are different facts; compressing them into one N/N reads as done
        // while verification work is still outstanding.
        const children = allTasks.filter(
          (candidate) => candidate.agentic?.parentTaskId === task.taskId,
        );
        if (children.length === 0) return null;
        const verified = children.filter((child) => child.status === "completed").length;
        const inReview = children.filter((child) => child.status === "pending_agent_review").length;
        // `awaiting_user_review` means the failure lane exhausted its options
        // with the work incomplete — it awaits the user, but is not implemented.
        const pendingUserChecks = children.filter((child) =>
          child.status === "pending_user_review" ||
          child.status === "awaiting_user_review" ||
          child.status === "needs_planning_review",
        ).length;
        const implemented = verified + inReview +
          children.filter((child) => child.status === "pending_user_review").length;
        const blocked = children.filter((child) =>
          child.status === "blocked_pending_external_read_grant" ||
          child.status === "interrupted" ||
          (child.status === "queued" &&
            Boolean(child.waitingForPrerequisite || child.agentic?.blockedReason)),
        ).length;
        const failed = children.filter(
          (child) => child.status === "failed" || child.status === "failed_pending_review",
        ).length;
        return (
          <div
            data-task-progress-split
            className="mono mt-1.5 flex flex-wrap gap-2 text-[9px] font-semibold text-[var(--text-muted)]"
          >
            <span>Implemented {implemented}/{children.length}</span>
            <span className="text-[var(--status-green)]">Verified {verified}/{children.length}</span>
            {blocked > 0 && <span className="text-[var(--status-amber)]">Blocked {blocked}</span>}
            {pendingUserChecks > 0 && (
              <span className="text-[var(--status-amber)]">Pending user checks {pendingUserChecks}</span>
            )}
            {inReview > 0 && <span className="text-[var(--accent-gold)]">In review {inReview}</span>}
            {failed > 0 && <span className="text-[var(--status-red)]">Failed {failed}</span>}
          </div>
        );
      })()}
      {task.agentic?.repairedFromTaskId && (
        <div
          data-task-repair-lineage-chip
          className="mono mt-1.5 inline-flex rounded-[4px] border border-[rgba(201,168,76,0.32)] px-1.5 py-0.5 text-[9px] font-semibold text-[var(--accent-gold)]"
        >
          repaired from {task.agentic.repairedFromTaskId}
        </div>
      )}
      {inlineDetail && (
        <div
          data-task-inline-detail
          className={cn(
            "mt-1.5 line-clamp-2 text-[11px] font-semibold leading-[1.35]",
            inlineDetail.tone === "danger"
              ? "text-[var(--status-red)]"
              : inlineDetail.tone === "warning"
                ? "text-[var(--status-amber)]"
                : "text-[var(--text-secondary)]",
          )}
        >
          <span className="mono text-[9px] uppercase tracking-[0.8px] opacity-80">{inlineDetail.label}</span>{" "}
          {inlineDetail.value}
        </div>
      )}
      {nextStep && (
        <div
          data-task-next-step
          className="mt-2 rounded-[6px] border border-[rgba(201,168,76,0.24)] bg-[rgba(201,168,76,0.07)] px-2 py-1.5 text-[10.5px] font-semibold leading-[1.35] text-[var(--text-secondary)]"
        >
          {nextStep}
        </div>
      )}
      {task.status === "blocked_pending_external_read_grant" && (
        <div
          data-task-external-read-grant-notice
          className="mono mt-2 rounded-[6px] border border-[rgba(217,144,58,0.34)] bg-[rgba(217,144,58,0.08)] px-2 py-1 text-[9.5px] font-semibold leading-[1.4] text-[var(--status-amber)]"
        >
          Waiting for external-read approval
          {task.agentic?.externalReadRequests?.length
            ? `: ${task.agentic.externalReadRequests.join(", ")}`
            : ""}
        </div>
      )}
      {taskExternalReadHistory.length > 0 && (
        <div
          data-task-external-read-grant-history
          className="mono mt-2 space-y-1 rounded-[6px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.28)] px-2 py-1.5 text-[9px] leading-[1.35] text-[var(--text-secondary)]"
        >
          {taskExternalReadHistory.map((record) => (
            <div key={`${record.taskId}-${record.root}-${record.at}`} className="flex min-w-0 items-center gap-1.5">
              <span
                className={cn(
                  "font-semibold uppercase",
                  record.decision === "granted" ? "text-[var(--status-green)]" : "text-[var(--status-red)]",
                )}
              >
                {record.decision}
              </span>
              <span className="min-w-0 flex-1 truncate">{record.root}</span>
              {record.approvedThisSession && <span className="text-[var(--status-green)]">session</span>}
            </div>
          ))}
        </div>
      )}
      <div className="mt-2 flex items-center gap-2">
        <span className="mono min-w-0 flex-1 truncate text-[9.5px] font-semibold tracking-[0.5px] text-[var(--text-secondary)]">
          {task.assignedAgent ? `${task.assignedAgent} · ` : ""}
          {task.agentic?.soulId && task.agentic.soulId !== task.assignedAgent ? `${task.agentic.soulId} · ` : ""}
          {new Date(task.created).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}
        </span>
        <button
          type="button"
          aria-label="Task activity and review details"
          data-help="Task activity and review details"
          data-task-activity-button
          onClick={() => setOpen(true)}
          className={cn("relative flex h-6 w-6 shrink-0 items-center justify-center rounded-[6px] border", taskStateActionClass(task.status))}
        >
          <History size={12} />
          {task.hasUnreadActivity && (
            <span
              data-task-activity-dot="true"
              className={cn("absolute right-0.5 top-0.5 h-1.5 w-1.5 rounded-full shadow-[0_0_8px_currentColor]", taskStateStripeClass(task.status))}
            />
          )}
        </button>
        {controls.start && (
          <button
            type="button"
            aria-label="Start task"
            data-help="Start task"
            data-task-start-button
            onClick={() => void startTask(task.taskId)}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[rgba(61,186,110,0.3)] text-[var(--status-green)] hover:bg-[rgba(61,186,110,0.08)]"
          >
            <Play size={12} />
          </button>
        )}
        {controls.cancel && (
          <button
            type="button"
            aria-label="Cancel task"
            data-help="Cancel task"
            data-task-cancel-button
            onClick={() => setCancelling(true)}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[rgba(217,85,85,0.28)] text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.08)]"
          >
            <X size={12} />
          </button>
        )}
        {controls.retryInterrupted && (
          <button
            type="button"
            aria-label="Retry interrupted task"
            data-help="Retry interrupted task"
            onClick={() => void retryInterrupted(task.taskId)}
            className="mono inline-flex h-6 items-center gap-1 rounded-[6px] border border-[rgba(79,157,217,0.34)] px-1.5 text-[9px] font-semibold uppercase text-[var(--accent-blue)]"
          >
            <RefreshCw size={11} /> Retry
          </button>
        )}
        {controls.submitInterruptedResult && (
          <button
            type="button"
            aria-label="Send recovered result for review"
            data-help="Send recovered result for review"
            onClick={() => setRecoveringResult((value) => !value)}
            className="mono inline-flex h-6 items-center gap-1 rounded-[6px] border border-[rgba(201,168,76,0.34)] px-1.5 text-[9px] font-semibold uppercase text-[var(--accent-gold)]"
          >
            <Send size={11} /> Review result
          </button>
        )}
        {controls.verify && (
          <button
            type="button"
            aria-label="Verify task"
            data-help="Verify task"
            data-task-verify-button
            onClick={() => void verifyTask(task.taskId)}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[rgba(61,186,110,0.3)] text-[var(--status-green)] hover:bg-[rgba(61,186,110,0.08)]"
          >
            <Check size={12} />
          </button>
        )}
        {controls.rejectWithNotes && (
          <button
            type="button"
            aria-label="Reject task with notes"
            data-help="Reject task with notes"
            data-task-reject-button
            onClick={() => setRejecting((prev) => !prev)}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[rgba(217,85,85,0.28)] text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.08)]"
          >
            <X size={12} />
          </button>
        )}
        {controls.retryFailure && (
          <button
            type="button"
            aria-label="Retry failed task"
            data-help="Re-run this task with the reviewer's correction packet"
            data-task-failure-retry-button
            onClick={() => setFailureMode("retry")}
            className="mono inline-flex h-6 shrink-0 items-center gap-1 rounded-[6px] border border-[rgba(var(--mode-accent-rgb),0.32)] px-1.5 text-[9px] font-semibold uppercase tracking-[0.6px] text-[var(--mode-accent)] hover:bg-[rgba(231,229,224,0.09)]"
          >
            <RefreshCw size={11} />
            <span>Retry</span>
          </button>
        )}
        {controls.acceptPartialFailure && (
          <button
            type="button"
            aria-label="Accept partial result"
            data-help="Mark the finished portion complete; anything you name as remaining becomes a new queued task"
            data-task-failure-accept-partial-button
            onClick={() => setFailureMode("accept_partial")}
            className="mono inline-flex h-6 shrink-0 items-center gap-1 rounded-[6px] border border-[rgba(61,186,110,0.3)] px-1.5 text-[9px] font-semibold uppercase tracking-[0.6px] text-[var(--status-green)] hover:bg-[rgba(61,186,110,0.08)]"
          >
            <Check size={11} />
            <span>Accept partial</span>
          </button>
        )}
        {controls.abandonFailure && (
          <button
            type="button"
            aria-label="Abandon failed task"
            data-help="Give up on this task permanently"
            data-task-failure-abandon-button
            onClick={() => setFailureMode("abandon")}
            className="mono inline-flex h-6 shrink-0 items-center gap-1 rounded-[6px] border border-[rgba(217,85,85,0.28)] px-1.5 text-[9px] font-semibold uppercase tracking-[0.6px] text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.08)]"
          >
            <X size={11} />
            <span>Abandon</span>
          </button>
        )}
        {controls.insertPrerequisite && (
          <button
            type="button"
            aria-label="Insert prerequisite task"
            data-help="Park this task behind a new prerequisite that acquires what it was missing"
            data-task-failure-insert-prerequisite-button
            onClick={() => setFailureMode("insert_prerequisite")}
            className="mono inline-flex h-6 shrink-0 items-center gap-1 rounded-[6px] border border-[rgba(201,168,76,0.32)] px-1.5 text-[9px] font-semibold uppercase tracking-[0.6px] text-[var(--accent-gold)] hover:bg-[rgba(201,168,76,0.08)]"
          >
            <Plus size={11} />
            <span>Prerequisite</span>
          </button>
        )}
        {controls.repairPlan && (
          <button
            type="button"
            aria-label="Repair and replan"
            data-help="Repair and replan"
            data-task-planning-repair-button
            disabled={repairingPlan}
            onClick={() => void submitPlanningRepair()}
            className="mono inline-flex h-6 shrink-0 items-center gap-1 rounded-[6px] border border-[rgba(var(--mode-accent-rgb),0.32)] px-2 text-[9px] font-semibold uppercase tracking-[0.7px] text-[var(--mode-accent)] hover:bg-[rgba(231,229,224,0.09)] disabled:cursor-not-allowed disabled:opacity-50"
          >
            <RefreshCw size={12} />
            <span>Repair</span>
          </button>
        )}
        {controls.grantExternalRead && (
          <button
            type="button"
            aria-label="Grant external-read access and resume"
            data-help="Grant external-read access and resume"
            data-task-grant-external-read-button
            onClick={() => void grantExternalRead(task.taskId)}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[rgba(61,186,110,0.3)] text-[var(--status-green)] hover:bg-[rgba(61,186,110,0.08)]"
          >
            <Check size={12} />
          </button>
        )}
        {controls.denyExternalRead && (
          <button
            type="button"
            aria-label="Deny external-read access"
            data-help="Deny external-read access"
            data-task-deny-external-read-button
            onClick={() => void denyExternalRead(task.taskId, "External-read access denied by user")}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[rgba(217,85,85,0.28)] text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.08)]"
          >
            <X size={12} />
          </button>
        )}
        {controls.archive && (
          <button
            type="button"
            aria-label="Archive task"
            data-help="Archive task"
            data-task-archive-button
            onClick={() => void removeTask(task.taskId)}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[rgba(201,168,76,0.28)] text-[var(--accent-gold)] hover:bg-[rgba(201,168,76,0.08)]"
          >
            <Check size={12} />
          </button>
        )}
      </div>
      {rejecting && (
        <form
          data-task-reject-form
          onSubmit={(event) => {
            event.preventDefault();
            submitReject();
          }}
          className="mt-2 flex items-center gap-1.5"
        >
          <input
            data-task-reject-reason-input
            autoFocus
            value={rejectReason}
            onChange={(event) => setRejectReason(event.currentTarget.value)}
            placeholder="Rejection notes"
            className="min-w-0 flex-1 rounded-[6px] border border-[rgba(217,85,85,0.28)] bg-[rgba(16,16,18,0.36)] px-2 py-1 text-[10.5px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
          <button
            type="submit"
            aria-label="Confirm rejection"
            data-help="Confirm rejection"
            className="mono rounded-[6px] border border-[rgba(217,85,85,0.32)] px-2 py-1 text-[9px] font-semibold uppercase tracking-[1px] text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.08)]"
          >
            Reject
          </button>
        </form>
      )}
      {failureMode && (
        <form
          data-task-failure-decision-form
          onSubmit={(event) => {
            event.preventDefault();
            submitFailureDecision();
          }}
          className="mt-2 flex flex-col gap-1.5"
        >
          <input
            data-task-failure-reason-input
            value={failureReason}
            onChange={(event) => setFailureReason(event.currentTarget.value)}
            placeholder="Failure decision notes"
            className="min-w-0 rounded-[6px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.36)] px-2 py-1 text-[10.5px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
          {failureMode === "insert_prerequisite" && (
            <>
              <input
                data-task-prerequisite-title-input
                value={prerequisiteTitle}
                onChange={(event) => setPrerequisiteTitle(event.currentTarget.value)}
                placeholder="Prerequisite task"
                className="min-w-0 rounded-[6px] border border-[rgba(201,168,76,0.28)] bg-[rgba(16,16,18,0.36)] px-2 py-1 text-[10.5px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
              />
              <input
                data-task-prerequisite-criteria-input
                value={prerequisiteCriteria}
                onChange={(event) => setPrerequisiteCriteria(event.currentTarget.value)}
                placeholder="Success criteria"
                className="min-w-0 rounded-[6px] border border-[rgba(201,168,76,0.28)] bg-[rgba(16,16,18,0.36)] px-2 py-1 text-[10.5px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
              />
              <div data-task-prerequisite-kinds className="flex flex-wrap gap-1">
                {EVIDENCE_KIND_OPTIONS.map((option) => (
                  <button
                    key={option.value}
                    type="button"
                    data-task-evidence-kind={option.value}
                    data-help={`Evidence the prerequisite must produce — its worker is derived from these: ${option.label}`}
                    onClick={() => toggleKind(option.value, prerequisiteKinds, setPrerequisiteKinds)}
                    className={cn(
                      "mono rounded-[6px] border px-1.5 py-0.5 text-[9px] font-semibold tracking-[0.4px]",
                      prerequisiteKinds.includes(option.value)
                        ? "border-[rgba(201,168,76,0.55)] bg-[rgba(201,168,76,0.14)] text-[var(--accent-gold)]"
                        : "border-[var(--glass-border)] text-[var(--text-muted)] hover:text-[var(--text-secondary)]",
                    )}
                  >
                    {option.label}
                  </button>
                ))}
              </div>
            </>
          )}
          {failureMode === "accept_partial" && (
            <>
              <input
                data-task-remainder-title-input
                value={remainderTitle}
                onChange={(event) => setRemainderTitle(event.currentTarget.value)}
                placeholder="What remains undone (kept as a new queued task; leave empty to drop it)"
                className="min-w-0 rounded-[6px] border border-[rgba(61,186,110,0.28)] bg-[rgba(16,16,18,0.36)] px-2 py-1 text-[10.5px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
              />
              {remainderTitle.trim() && (
                <div data-task-remainder-kinds className="flex flex-wrap gap-1">
                  {EVIDENCE_KIND_OPTIONS.map((option) => (
                    <button
                      key={option.value}
                      type="button"
                      data-task-evidence-kind={option.value}
                      data-help={`Evidence the remainder task must produce: ${option.label}`}
                      onClick={() => toggleKind(option.value, remainderKinds, setRemainderKinds)}
                      className={cn(
                        "mono rounded-[6px] border px-1.5 py-0.5 text-[9px] font-semibold tracking-[0.4px]",
                        remainderKinds.includes(option.value)
                          ? "border-[rgba(61,186,110,0.5)] bg-[rgba(61,186,110,0.12)] text-[var(--status-green)]"
                          : "border-[var(--glass-border)] text-[var(--text-muted)] hover:text-[var(--text-secondary)]",
                      )}
                    >
                      {option.label}
                    </button>
                  ))}
                </div>
              )}
            </>
          )}
          <div className="flex items-center justify-end gap-1.5">
            <button
              type="button"
              onClick={() => setFailureMode(null)}
              className="mono rounded-[6px] border border-[var(--glass-border)] px-2 py-1 text-[9px] font-semibold uppercase tracking-[1px] text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.04)]"
            >
              Cancel
            </button>
            <button
              type="submit"
              title="Apply failure decision"
              disabled={
                failureMode === "insert_prerequisite" &&
                (!prerequisiteTitle.trim() || !prerequisiteCriteria.trim())
              }
              className="mono rounded-[6px] border border-[rgba(var(--mode-accent-rgb),0.32)] px-2 py-1 text-[9px] font-semibold uppercase tracking-[1px] text-[var(--mode-accent)] hover:bg-[rgba(231,229,224,0.09)] disabled:cursor-not-allowed disabled:opacity-50"
            >
              Apply
            </button>
          </div>
        </form>
      )}
    </div>
      {open && <TaskActivityModal task={task} onClose={() => setOpen(false)} />}
      {cancelling && (
        <TaskCancellationModal
          task={task}
          onClose={() => setCancelling(false)}
          onConfirm={(scope) => {
            void cancelTask(task.taskId, scope, "Cancelled by user");
            setCancelling(false);
          }}
        />
      )}
      {recoveringResult && (
        <form
          onSubmit={(event) => {
            event.preventDefault();
            const summary = recoveredSummary.trim();
            if (!summary) return;
            void submitInterruptedResult(task.taskId, summary);
            setRecoveredSummary("");
            setRecoveringResult(false);
          }}
          className="mt-2 flex flex-col gap-1.5"
        >
          <textarea
            autoFocus
            value={recoveredSummary}
            onChange={(event) => setRecoveredSummary(event.currentTarget.value)}
            placeholder="Describe the result recovered from the interrupted run"
            className="min-h-[72px] resize-y rounded-[6px] border border-[rgba(201,168,76,0.28)] bg-[rgba(16,16,18,0.36)] px-2 py-1.5 text-[10.5px] font-semibold text-[var(--text-primary)] outline-none"
          />
          <div className="flex justify-end gap-1.5">
            <button type="button" onClick={() => setRecoveringResult(false)} className="rounded-[6px] border border-[var(--glass-border)] px-2 py-1 text-[9px] font-semibold text-[var(--text-secondary)]">Close</button>
            <button type="submit" className="rounded-[6px] border border-[rgba(201,168,76,0.34)] px-2 py-1 text-[9px] font-semibold text-[var(--accent-gold)]">Send for review</button>
          </div>
        </form>
      )}
    </>
  );
}

function CompactSessionRow({
  session,
  active,
  running,
  nested = false,
  onLoad,
  onUpdate,
  onDelete,
}: {
  session: SessionMetadata;
  active: boolean;
  running: boolean;
  nested?: boolean;
  onLoad: () => void;
  onUpdate: (patch: Parameters<typeof updateSessionOrganization>[0]) => Promise<void>;
  onDelete: () => Promise<void>;
}) {
  const [menuOpen, setMenuOpen] = useState(false);
  const rename = async () => {
    const title = window.prompt("Session title", session.title)?.trim();
    if (title) await onUpdate({ sessionId: session.sessionId, title });
    setMenuOpen(false);
  };
  const move = async () => {
    const workspaceRoot = window.prompt(
      "Project workspace path",
      session.workspaceRoot ?? "",
    )?.trim();
    if (workspaceRoot) {
      await onUpdate({
        sessionId: session.sessionId,
        workspaceRoot,
        setWorkspaceRoot: true,
      });
    }
    setMenuOpen(false);
  };
  return (
    <div className={cn("group relative flex h-12 items-center rounded-[7px] px-2", nested && "ml-4", active ? "bg-[rgba(var(--mode-accent-rgb),0.11)]" : "hover:bg-[rgba(255,255,255,0.035)]")}>
      <button type="button" onClick={onLoad} className="flex min-w-0 flex-1 items-center gap-2 text-left">
        <span className={cn("h-1.5 w-1.5 shrink-0 rounded-full", running ? "animate-pulse bg-[var(--status-green)]" : active ? "bg-[var(--mode-accent)]" : "bg-transparent")} />
        <span className="min-w-0 flex-1 truncate text-[11px] font-semibold text-[var(--text-primary)]">{session.title}</span>
        <span className="mono shrink-0 text-[9px] text-[var(--text-muted)]">{formatSessionTimestamp(session.updatedAt)}</span>
      </button>
      <button
        type="button"
        aria-label={`Session actions for ${session.title}`}
        onClick={(event) => {
          event.stopPropagation();
          setMenuOpen((open) => !open);
        }}
        className="ml-1 w-6 shrink-0 rounded-[5px] text-[13px] text-[var(--text-muted)] opacity-0 hover:bg-[rgba(255,255,255,0.06)] group-hover:opacity-100 focus:opacity-100"
      >
        ...
      </button>
      {menuOpen && (
        <div className="absolute right-1 top-10 z-20 w-44 rounded-[8px] border border-[var(--glass-border-hi)] bg-[rgba(24,24,28,0.99)] p-1 shadow-[0_12px_34px_rgba(0,0,0,0.46)]">
          <button type="button" onClick={() => void rename()} className="block w-full rounded-[5px] px-2 py-1.5 text-left text-[10px] font-semibold hover:bg-[rgba(255,255,255,0.06)]">Rename</button>
          <button type="button" onClick={() => void move()} className="block w-full rounded-[5px] px-2 py-1.5 text-left text-[10px] font-semibold hover:bg-[rgba(255,255,255,0.06)]">{session.workspaceRoot ? "Move to project..." : "Attach to project..."}</button>
          {session.workspaceRoot && <button type="button" onClick={() => void onUpdate({ sessionId: session.sessionId, workspaceRoot: null, setWorkspaceRoot: true }).then(() => setMenuOpen(false))} className="block w-full rounded-[5px] px-2 py-1.5 text-left text-[10px] font-semibold hover:bg-[rgba(255,255,255,0.06)]">Detach to Chats</button>}
          <button type="button" onClick={() => void onUpdate({ sessionId: session.sessionId, pinned: !session.pinned }).then(() => setMenuOpen(false))} className="block w-full rounded-[5px] px-2 py-1.5 text-left text-[10px] font-semibold hover:bg-[rgba(255,255,255,0.06)]">{session.pinned ? "Unpin" : "Pin"}</button>
          <button type="button" onClick={() => void onUpdate({ sessionId: session.sessionId, archived: true }).then(() => setMenuOpen(false))} className="block w-full rounded-[5px] px-2 py-1.5 text-left text-[10px] font-semibold hover:bg-[rgba(255,255,255,0.06)]">Archive</button>
          <button type="button" onClick={() => void onDelete().then(() => setMenuOpen(false))} className="block w-full rounded-[5px] px-2 py-1.5 text-left text-[10px] font-semibold text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.08)]">Delete</button>
        </div>
      )}
    </div>
  );
}

function compactElapsed(milliseconds: number): string {
  const seconds = Math.max(0, Math.floor(milliseconds / 1000));
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  return `${hours}h ${minutes}m`;
}

function taskTimingLabel(task: TaskBoardTask, nowMs: number): { text: string; exact: string } | null {
  const latestForStatus = [...task.stateHistory]
    .reverse()
    .find((transition) => transition.to === task.status)?.at;
  const anchor = task.status === "active"
    ? task.lockedAt ?? latestForStatus
    : latestForStatus ?? task.created;
  if (!anchor) return null;
  const parsed = Date.parse(anchor);
  if (!Number.isFinite(parsed)) return null;
  const elapsed = compactElapsed(nowMs - parsed);
  if (task.status === "active") return { text: `Active for ${elapsed}`, exact: anchor };
  if (task.status === "queued") return { text: `Queued for ${elapsed}`, exact: anchor };
  if (task.status === "interrupted") return { text: `Interrupted ${elapsed} ago`, exact: anchor };
  return { text: `${elapsed} in current state`, exact: anchor };
}

function TaskCancellationModal({
  task,
  onClose,
  onConfirm,
}: {
  task: TaskBoardTask;
  onClose: () => void;
  onConfirm: (scope: TaskCancellationScope) => void;
}) {
  const [scope, setScope] = useState<TaskCancellationScope>("this_task");
  const options: Array<{ value: TaskCancellationScope; label: string; detail: string }> = [
    { value: "this_task", label: "This task", detail: "Stop only this task." },
    {
      value: "task_and_dependents",
      label: "Task and dependents",
      detail: "Also stop tasks that rely on this work.",
    },
    {
      value: "entire_workflow",
      label: "Entire workflow",
      detail: "Stop every unfinished task in this workflow.",
    },
  ];
  return createPortal(
    <div
      role="dialog"
      aria-modal="true"
      aria-label={`Cancel ${task.description}`}
      className="fixed inset-0 z-[170] flex items-center justify-center bg-[rgba(10,10,12,0.72)] p-4"
    >
      <div className="w-[min(470px,calc(100vw-32px))] rounded-[12px] border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.98)] p-5 shadow-[0_24px_70px_rgba(0,0,0,0.54)]">
        <div className="flex items-start gap-3">
          <div>
            <h3 className="m-0 text-[15px] font-extrabold text-[var(--text-primary)]">Cancel task</h3>
            <p className="mt-1 line-clamp-2 text-[11px] font-semibold text-[var(--text-secondary)]">{task.description}</p>
          </div>
          <button type="button" aria-label="Close cancellation dialog" onClick={onClose} className="ml-auto text-[var(--text-secondary)] hover:text-[var(--text-primary)]">
            <X size={16} />
          </button>
        </div>
        <div className="mt-4 flex flex-col gap-2">
          {options.map((option) => (
            <label key={option.value} className="flex cursor-pointer gap-3 rounded-[8px] border border-[var(--glass-border)] p-3 hover:bg-[rgba(255,255,255,0.03)]">
              <input type="radio" name="cancel-scope" checked={scope === option.value} onChange={() => setScope(option.value)} />
              <span>
                <span className="block text-[11px] font-bold text-[var(--text-primary)]">{option.label}</span>
                <span className="mt-0.5 block text-[10px] font-semibold text-[var(--text-muted)]">{option.detail}</span>
              </span>
            </label>
          ))}
        </div>
        <p className="mt-4 rounded-[8px] border border-[rgba(217,144,58,0.28)] bg-[rgba(217,144,58,0.08)] p-3 text-[10px] font-semibold leading-[1.45] text-[var(--status-amber)]">
          Cancellation stops work but does not automatically revert completed file changes.
        </p>
        <div className="mt-4 flex justify-end gap-2">
          <button type="button" onClick={onClose} className="rounded-[7px] border border-[var(--glass-border)] px-3 py-1.5 text-[10px] font-bold text-[var(--text-secondary)]">Keep running</button>
          <button type="button" onClick={() => onConfirm(scope)} className="rounded-[7px] border border-[rgba(217,85,85,0.36)] bg-[rgba(217,85,85,0.1)] px-3 py-1.5 text-[10px] font-bold text-[var(--status-red)]">Cancel work</button>
        </div>
      </div>
    </div>,
    document.body,
  );
}

function ReviewDetailRow({ label, value, tone }: { label: string; value: string | null; tone?: "red" }) {
  if (!value) return null;
  return (
    <div data-review-detail-row={label}>
      <div className="mono mb-0.5 text-[9px] uppercase tracking-[1.1px] text-[var(--text-muted)]">{label}</div>
      <div className={cn("text-[10.5px] font-semibold leading-[1.4]", tone === "red" ? "text-[var(--status-red)]" : "text-[var(--text-secondary)]")}>
        {value}
      </div>
    </div>
  );
}

function TaskActivityModal({ task, onClose }: { task: TaskBoardTask; onClose: () => void }) {
  const meta = taskStatusMeta[task.status];
  const review = taskReviewDetails(task);
  const loadObservations = useTaskBoardStore((state) => state.loadObservations);
  const attempt = useTaskBoardStore((state) => state.currentAttempts[task.taskId]);
  const [observations, setObservations] = useState<unknown[]>([]);
  const normalizedObservations = normalizeTaskObservations(observations);
  const taskDescription = task.description.trim();

  useEffect(() => {
    let cancelled = false;
    void loadObservations(task.taskId).then((nextObservations) => {
      if (!cancelled) setObservations(nextObservations);
    });
    return () => {
      cancelled = true;
    };
  }, [loadObservations, task.taskId]);

  return createPortal(
    <div
      data-task-activity-modal
      role="dialog"
      aria-label={`Task activity details: ${taskDescription}`}
      className="fixed inset-0 z-[160] flex items-center justify-center bg-[rgba(10,10,12,0.66)] p-3 sm:p-5"
    >
      <div className="flex max-h-[min(86vh,880px)] w-[min(760px,calc(100vw-24px))] min-w-0 flex-col overflow-hidden rounded-[12px] border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.97)] shadow-[0_24px_70px_rgba(0,0,0,0.54)]">
        <div className="flex shrink-0 items-center gap-2 border-b border-[var(--glass-border)] bg-[rgba(22,22,25,0.98)] px-4 py-3 sm:px-5">
          <StatusDot tone={meta.tone} size={6} />
          <span className="mono text-[10px] font-semibold uppercase tracking-[1.4px] text-[var(--text-secondary)]">{meta.label}</span>
          <button aria-label="Close task activity details" data-help="Close task activity details" onClick={onClose} className="ml-auto text-[var(--text-secondary)] hover:text-[var(--mode-accent)]">
            <X size={16} />
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto overflow-x-hidden p-4 sm:p-5">
        <h3 className="m-0 line-clamp-2 text-[15px] font-extrabold leading-[1.25] text-[var(--text-primary)] sm:text-[16px]">{taskDescription}</h3>
        <div className="mono mt-3 grid grid-cols-[74px_minmax(0,1fr)] gap-x-3 gap-y-2 text-[10px] text-[var(--text-secondary)] sm:grid-cols-[120px_minmax(0,1fr)]">
          <span>task</span><span className="min-w-0 truncate text-[var(--text-primary)]">{task.taskId}</span>
          <span>source</span><span className="min-w-0 break-words">{task.source}</span>
          <span>created</span><span className="min-w-0 break-words">{new Date(task.created).toLocaleString()}</span>
          <span>state changed</span><span className="min-w-0 break-words">{task.stateHistory[task.stateHistory.length - 1]?.at ? new Date(task.stateHistory[task.stateHistory.length - 1].at).toLocaleString() : "at creation"}</span>
          <span>agent</span><span className="min-w-0 break-words">{task.assignedAgent ?? "unbound"}</span>
          <span>attempt</span><span className="min-w-0 break-words">{attempt ? `${attempt.attemptNumber} · ${attempt.status}` : "not started"}</span>
          <span>runtime</span><span className="min-w-0 break-words">{attempt?.runtimeSubstate?.replace(/_/g, " ") ?? "none"}</span>
          {review.soulId && (<><span>soul</span><span className="min-w-0 break-words">{review.soulId}</span></>)}
          {review.phaseId && (<><span>phase</span><span className="min-w-0 break-words">{review.phaseId}</span></>)}
          {review.parentTaskId && (<><span>parent</span><span className="min-w-0 truncate">{review.parentTaskId}</span></>)}
        </div>
        <div
          data-task-prompt
          className="mt-3 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.34)] p-3"
        >
          <div className="mono mb-1 text-[9px] uppercase tracking-[1.2px] text-[var(--text-muted)]">Task prompt</div>
          <div className="max-h-[132px] overflow-y-auto overscroll-contain pr-1 text-[11px] font-semibold leading-[1.45] text-[var(--text-secondary)]">
            {taskDescription}
          </div>
        </div>
        <div
          data-task-review-details
          className="mt-3 flex flex-col gap-2 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.42)] p-3"
        >
          <div className="mono text-[9px] uppercase tracking-[1.2px] text-[var(--text-muted)]">Review details</div>
          <ReviewDetailRow label="Completion criteria" value={review.completionCriteria} />
          <ReviewDetailRow label="Agent summary" value={review.agentSummary} />
          <ReviewDetailRow label="Review verdict" value={review.reviewVerdict} />
          {review.reviewFindings.length > 0 && (
            <div data-review-findings>
              <div className="mono mb-0.5 text-[9px] uppercase tracking-[1.1px] text-[var(--accent-gold)]">Findings</div>
              {review.reviewFindings.map((finding, index) => (
                <div key={index} className="text-[10.5px] font-semibold text-[var(--text-secondary)]">- {finding}</div>
              ))}
            </div>
          )}
          <ReviewDetailRow label="Reviewer notes" value={review.reviewerNotes} />
          <ReviewDetailRow label="Error" value={review.error} tone="red" />
          <ReviewDetailRow label="Blocked reason" value={review.blockedReason} tone="red" />
          {review.planningRepairContext && (
            <div data-planning-repair-context>
              <div className="mono mb-0.5 text-[9px] uppercase tracking-[1.1px] text-[var(--accent-gold)]">Planning repair</div>
              <div className="text-[10.5px] font-semibold leading-[1.45] text-[var(--text-secondary)]">
                {review.planningRepairContext.parseError}
              </div>
              {review.planningRepairContext.failedFieldPath && (
                <div className="mono mt-1 text-[10px] text-[var(--text-muted)]">
                  {review.planningRepairContext.failedFieldPath}
                </div>
              )}
              <pre className="mt-1 max-h-[180px] overflow-auto overscroll-contain whitespace-pre-wrap rounded-[6px] border border-[var(--glass-border)] bg-[rgba(10,10,12,0.32)] p-2 text-[10px] leading-[1.45] text-[var(--text-secondary)]">
                {review.planningRepairContext.actionableSchemaCorrection}
              </pre>
            </div>
          )}
          {review.expectedDeliverables.length > 0 && (
            <div data-review-deliverables>
              <div className="mono mb-0.5 text-[9px] uppercase tracking-[1.1px] text-[var(--mode-accent)]">Expected deliverables</div>
              {review.expectedDeliverables.map((deliverable) => (
                <div key={deliverable.id} className="mono break-all text-[10px] text-[var(--text-secondary)]">
                  {deliverable.id} ({deliverable.kind}){deliverable.path ? ` — ${deliverable.path}` : ""}
                </div>
              ))}
            </div>
          )}
          {review.evidenceChecks.length > 0 && (
            <div data-review-evidence-checks>
              <div className="mono mb-0.5 text-[9px] uppercase tracking-[1.1px] text-[var(--mode-accent)]">Evidence checks</div>
              {review.evidenceChecks.map((check) => (
                <div key={check.id} className="mono break-words text-[10px] text-[var(--text-secondary)]">
                  <span className={check.satisfied ? "text-[var(--status-green)]" : "text-[var(--status-amber)]"}>
                    {check.satisfied ? "✓" : "·"}
                  </span>{" "}
                  {check.id} [{check.severity}]{check.description ? ` — ${check.description}` : ""}
                </div>
              ))}
            </div>
          )}
          {review.rejectionHistory.length > 0 && (
            <div data-review-rejection-history>
              <div className="mono mb-0.5 text-[9px] uppercase tracking-[1.1px] text-[var(--status-red)]">Rejection history</div>
              {review.rejectionHistory.map((entry, index) => (
                <div key={index} className="text-[10.5px] font-semibold text-[var(--text-secondary)]">
                  {new Date(entry.rejectedAt).toLocaleString()} · {entry.rejectedBy}: {entry.reason}
                </div>
              ))}
            </div>
          )}
          {review.attemptLedger.length > 0 && (
            <div data-review-attempt-ledger>
              <div className="mono mb-0.5 text-[9px] uppercase tracking-[1.1px] text-[var(--accent-gold)]">Attempt ledger</div>
              {review.attemptLedger.map((entry, index) => (
                <div key={`${entry.at}-${index}`} className="mb-1.5 text-[10.5px] font-semibold text-[var(--text-secondary)]">
                  <div className="mono break-all text-[10px]">
                    {entry.actor} {entry.decision}
                    {entry.rejectionClass ? ` | ${entry.rejectionClass}` : ""}
                    {entry.deltaFingerprint ? ` | ${entry.deltaFingerprint}` : ""}
                  </div>
                  {entry.correctionPacket?.requiredDelta?.length ? (
                    <div className="mt-0.5 break-words text-[10px] text-[var(--text-muted)]">
                      {entry.correctionPacket.requiredDelta.join(" | ")}
                    </div>
                  ) : null}
                </div>
              ))}
            </div>
          )}
          <ReviewDetailRow label="Evidence fingerprint" value={review.lastEvidenceFingerprint} />
          {!review.completionCriteria && !review.agentSummary && !review.reviewVerdict && !review.reviewerNotes &&
            !review.error && !review.blockedReason && review.expectedDeliverables.length === 0 &&
            review.evidenceChecks.length === 0 && review.rejectionHistory.length === 0 && review.attemptLedger.length === 0 &&
            !review.planningRepairContext && (
            <div data-review-empty className="text-[10.5px] font-semibold text-[var(--text-muted)]">
              No review details recorded for this task yet.
            </div>
          )}
        </div>
        {normalizedObservations.length > 0 && (
          <div
            data-observation-list
            data-no-raw-jsonl="true"
            className="mt-4 flex max-h-[260px] flex-col gap-2 overflow-y-auto overscroll-contain rounded-[8px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.42)] p-3"
          >
            <div className="mono text-[9px] uppercase tracking-[1.2px] text-[var(--text-muted)]">Observations</div>
            {normalizedObservations.map((entry) => {
              if (entry.kind === "reasoning-group") {
                return (
                  <div key={entry.key} data-observation-kind="reasoning-group" className="rounded-[7px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.48)] p-2">
                    <div className="mono mb-1 text-[9px] font-semibold uppercase tracking-[1.1px] text-[var(--mode-accent)]">Reasoning · {entry.count} steps</div>
                    <p className="m-0 text-[11px] font-semibold leading-[1.45] text-[var(--text-secondary)]">{entry.content}</p>
                  </div>
                );
              }
              if (entry.kind === "tool-pair") {
                const command =
                  stringValue(entry.command.command) ||
                  stringValue(asRecord(entry.tool.input).command) ||
                  stringValue(asRecord(entry.tool.arguments).command);
                const output = asRecord(entry.tool.output);
                const exitCode = commandExitCode(output);
                const commandFailed = entry.tool.ok === false || (exitCode !== null && exitCode !== 0);
                const hasToolOutput = entry.tool.output !== undefined && entry.tool.output !== null;
                const toolErrored = entry.tool.ok === false && !hasToolOutput;
                const statusLabel = exitCode !== null
                  ? commandFailed
                    ? "Command Failed"
                    : "Success"
                  : toolErrored
                    ? "Tool Error"
                    : entry.tool.ok === false
                      ? "Tool Failed"
                      : "Success";
                return (
                  <div
                    key={entry.key}
                    data-observation-kind="tool-pair"
                    className={`rounded-[7px] border p-2 ${commandFailed ? "border-[rgba(217,85,85,0.28)] bg-[rgba(217,85,85,0.08)]" : "border-[rgba(79,157,217,0.28)] bg-[rgba(79,157,217,0.08)]"}`}
                  >
                    <div className={`mono mb-1 text-[9px] font-semibold uppercase tracking-[1.1px] ${commandFailed ? "text-[var(--status-red)]" : "text-[var(--accent-blue)]"}`}>
                      {commandFailed ? "Command Failed" : "Command + Tool"}
                    </div>
                    <div className="mono break-all text-[10px] text-[var(--text-secondary)]">{command}</div>
                    <div className="mono mt-1 text-[9.5px] text-[var(--text-muted)]">
                      status <span className={commandFailed ? "text-[var(--status-red)]" : "text-[var(--status-green)]"}>{statusLabel}</span>
                      {exitCode !== null ? ` · exit ${String(exitCode)}` : ""}
                    </div>
                    {output.stdout !== undefined && (
                      <div className="mt-1 break-words text-[10px] font-semibold text-[var(--text-secondary)]">{compactObservationText(output.stdout, 180)}</div>
                    )}
                    {output.stderr !== undefined && stringValue(output.stderr).trim() !== "" && (
                      <div className="mt-1 break-words text-[10px] font-semibold text-[var(--status-red)]">{compactObservationText(output.stderr, 220)}</div>
                    )}
                  </div>
                );
              }
              return (
                <div key={entry.key} data-observation-kind="event-card" className="rounded-[7px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.36)] p-2">
                  <div className="mono mb-1 text-[9px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">
                    {stringValue(entry.event.type) || "Event"}
                  </div>
                  <div className="break-words text-[10px] font-semibold leading-[1.45] text-[var(--text-secondary)]">{compactObservationText(entry.event, 220)}</div>
                </div>
              );
            })}
          </div>
        )}
        <div className="mt-4 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.42)] p-3">
          <div className="mono mb-2 text-[9px] uppercase tracking-[1.2px] text-[var(--text-muted)]">State history</div>
          {task.stateHistory.length === 0 ? (
            <div className="text-[11px] font-semibold text-[var(--text-secondary)]">No transitions recorded.</div>
          ) : (
            <div className="flex flex-col gap-1.5">
              {task.stateHistory.map((entry) => (
                <div key={`${entry.at}-${entry.to}`} className="mono text-[10px] text-[var(--text-secondary)]">
                  {entry.from} → <span className="text-[var(--text-primary)]">{entry.to}</span>
                </div>
              ))}
            </div>
          )}
        </div>
        </div>
      </div>
    </div>,
    document.body,
  );
}

function TaskDetailsPanel({
  mode,
  rightOffset,
}: {
  mode: "docked" | "detached";
  rightOffset?: number;
}) {
  return (
    <PanelChrome panelId="taskDetails" mode={mode} rightOffset={rightOffset}>
      <div className="flex-1 overflow-auto px-5 py-5">
        <div className="mb-4 flex items-center gap-2">
          <StatusDot tone="blue" pulse size={6} />
          <span className="mono text-[10px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">T-02b</span>
          <Badge tone="gold">DETAILS</Badge>
        </div>
        <h2 className="m-0 text-[18px] font-extrabold leading-[1.2] text-[var(--text-primary)]">
          Detachable panel system
        </h2>
        <p className="m-0 mt-3 text-[12.5px] font-semibold leading-[1.6] text-[var(--text-secondary)]">
          Port the panel lifecycle to Tauri windows while keeping panel intent in the renderer: dock first, pop out from
          an already docked panel, persist bounds, then return cleanly to the main surface.
        </p>
        <div className="mt-5 flex flex-col gap-2">
          {[
            "Header buttons dock first",
            "Popout creates always-on-top WebviewWindow",
            "Bounds persist under the override data root",
            "Task board uses an anchored column",
          ].map((item) => (
            <div key={item} className="flex items-center gap-2 rounded-[9px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.44)] px-3 py-2.5">
              <StatusDot tone="green" size={5} />
              <span className="text-[12px] font-semibold text-[var(--text-primary)]">{item}</span>
            </div>
          ))}
        </div>
        <div className="mono mt-5 rounded-[10px] border border-[rgba(201,168,76,0.18)] bg-[rgba(201,168,76,0.05)] p-3 text-[10.5px] leading-[1.6] text-[var(--accent-gold)]">
          Position store: config/panel-state.json under the active data root
        </div>
      </div>
    </PanelChrome>
  );
}

function ActiveCavemanSession() {
  const messages = useChatHistoryStore((state) => state.messages);
  const isStreaming = useChatHistoryStore((state) => state.isStreaming);
  const activeAssistantMessageId = useChatHistoryStore((state) => state.activeAssistantMessageId);
  const pendingAnchorUserMessageId = useChatHistoryStore((state) => state.pendingAnchorUserMessageId);
  const clearPendingAnchor = useChatHistoryStore((state) => state.clearPendingAnchor);
  const visibleMessages = messages;

  const timelineRef = useRef<HTMLDivElement | null>(null);
  const bottomRef = useRef<HTMLDivElement | null>(null);
  // Near-bottom threshold matches Electron (distance < 48px counts as "stuck").
  const stickToBottomRef = useRef(true);
  // Once the streaming response reaches the bottom edge we lock and follow it.
  const followStreamingBottomRef = useRef(false);
  // While set, the timeline is positioning a freshly-sent user message near the
  // top; normal bottom-snapping is suppressed until the anchor is released.
  const pendingScrollTargetIdRef = useRef<string | null>(null);
  const activeAssistantIdRef = useRef<string | null>(null);
  const prevStreamingRef = useRef(false);
  const [scrollSpacerHeight, setScrollSpacerHeight] = useState(0);
  // Stays true while a user message is anchored near the top, including after a
  // short response completes — the spacer must not vanish just because inference
  // finished. Released only when the response fills the viewport or the user
  // manually returns to the bottom.
  const [spacerActive, setSpacerActive] = useState(false);

  const scrollToBottom = (behavior: ScrollBehavior = "smooth") => {
    bottomRef.current?.scrollIntoView({ block: "end", behavior });
  };

  const handleScroll = () => {
    const element = timelineRef.current;
    if (!element) return;
    const distanceFromBottom = element.scrollHeight - element.scrollTop - element.clientHeight;
    stickToBottomRef.current = distanceFromBottom < 48;
    // User manually returned to the bottom — release the anchor and the spacer.
    if (stickToBottomRef.current && pendingScrollTargetIdRef.current) {
      pendingScrollTargetIdRef.current = null;
      followStreamingBottomRef.current = false;
      setSpacerActive(false);
    }
  };

  // Streaming scroll: while the sent user message is pinned near the top, the
  // response grows downward into the spacer slack below it. Once the response
  // bottom reaches the timeline's bottom edge — and only if the user is still
  // near the bottom — lock to the bottom and follow it from there.
  const streamingScrollTick = useCallback(() => {
    const el = timelineRef.current;
    if (!el) return;
    const assistantId = activeAssistantIdRef.current;
    const aEl = assistantId
      ? el.querySelector<HTMLElement>(`[data-chat-message-id="${assistantId}"]`)
      : null;
    if (!aEl) {
      if (followStreamingBottomRef.current) el.scrollTop = el.scrollHeight;
      return;
    }
    const elRect = el.getBoundingClientRect();
    const aRect = aEl.getBoundingClientRect();
    const overflowPast = aRect.bottom - elRect.bottom;
    if (followStreamingBottomRef.current) {
      // Stop following if the user scrolled away.
      if (!stickToBottomRef.current) {
        followStreamingBottomRef.current = false;
        return;
      }
      if (overflowPast > 0) el.scrollTop += overflowPast;
      return;
    }
    // Not yet following: the moment the response bottom reaches/passes the
    // visible bottom edge, lock and follow — but only if the user is still near
    // the bottom (hasn't manually scrolled up to read the pinned message).
    if (overflowPast >= 0 && stickToBottomRef.current) {
      followStreamingBottomRef.current = true;
      pendingScrollTargetIdRef.current = null;
      setSpacerActive(false);
      if (overflowPast > 0) el.scrollTop += overflowPast;
    }
  }, []);

  const scrollUserMessageToTop = useCallback((userId: string) => {
    followStreamingBottomRef.current = false;
    stickToBottomRef.current = false;
    pendingScrollTargetIdRef.current = userId;
    // Give the spacer a full viewport of slack so the user message can reach the
    // top. Without this the scroll target clamps to the bottom (looks like the
    // response is anchored to the bottom from the moment of send).
    const timelineEl = timelineRef.current;
    if (timelineEl) setScrollSpacerHeight(timelineEl.clientHeight);
    setSpacerActive(true);
    // Converge the message to the target offset over several frames rather than a
    // single 2-frame shot: the slack spacer is committed via React state, so on
    // the first frame(s) the scroll range may be too short and the message lands
    // high (inside the top fade). Re-measuring and re-scrolling each frame until
    // it settles within 1px — or a frame budget elapses — makes the anchor land
    // correctly from the moment of send instead of only after the response ends.
    let frames = 0;
    const settle = () => {
      const el = timelineRef.current;
      if (!el) return;
      // Only keep anchoring while this user message is still the pending target.
      if (pendingScrollTargetIdRef.current !== userId) return;
      const node = el.querySelector<HTMLElement>(`[data-chat-message-id="${userId}"]`);
      if (node) {
        const elRect = el.getBoundingClientRect();
        const nodeRect = node.getBoundingClientRect();
        // Land below the 32px top fade mask (matches the Electron build).
        const delta = nodeRect.top - elRect.top - 48;
        if (Math.abs(delta) > 1) el.scrollTop += delta;
        else if (frames > 1) return;
      }
      if (frames++ < 12) requestAnimationFrame(settle);
    };
    requestAnimationFrame(settle);
  }, []);

  // Keep the streaming-follow tick's view of the active assistant id current.
  useEffect(() => {
    activeAssistantIdRef.current = activeAssistantMessageId;
  }, [activeAssistantMessageId]);

  // Anchor a freshly-sent user message near the top, driven by an explicit
  // store signal set synchronously at send time (matching the Electron build).
  // Reading the target off `pendingAnchorUserMessageId` — rather than inferring
  // it from a reactive effect over `activeAssistantMessageId`/`messages` — means
  // the anchor fires deterministically on every send (including the second and
  // beyond) before the streaming-follow tick can scroll the response into view.
  useEffect(() => {
    if (!pendingAnchorUserMessageId) return;
    scrollUserMessageToTop(pendingAnchorUserMessageId);
    clearPendingAnchor();
  }, [pendingAnchorUserMessageId, scrollUserMessageToTop, clearPendingAnchor]);

  // Streaming tokens live in useStreamingMessageStore, not messages[]; subscribe
  // imperatively so the follow tick runs per token without re-rendering the
  // whole timeline.
  useEffect(() => {
    if (!isStreaming || !activeAssistantMessageId) return undefined;
    const provider = getStreamingMessageProvider(activeAssistantMessageId);
    return provider.subscribe(() => {
      streamingScrollTick();
    });
  }, [activeAssistantMessageId, isStreaming, streamingScrollTick]);

  // Tool-only updates mutate messages[] without emitting token-stream ticks. If
  // the user was already near the bottom, keep the bottom pinned through tool
  // card insertion, checkpoint insertion, repair status changes, and final
  // collapse. If they scrolled up, leave their viewport alone.
  useEffect(() => {
    if (!isStreaming) return;
    if (pendingScrollTargetIdRef.current) return;
    if (!stickToBottomRef.current) return;
    requestAnimationFrame(() => {
      const element = timelineRef.current;
      if (element && stickToBottomRef.current) element.scrollTop = element.scrollHeight;
    });
  }, [visibleMessages, isStreaming]);

  // Generic auto-scroll: only when not generating, not anchoring, and the user
  // is already near the bottom.
  useEffect(() => {
    if (isStreaming) return;
    if (pendingScrollTargetIdRef.current) return;
    if (!stickToBottomRef.current) return;
    scrollToBottom("smooth");
  }, [visibleMessages, isStreaming]);

  // When streaming finishes, only snap to the bottom if the anchor was already
  // released, the user is near the bottom, or the response grew enough to reach
  // the viewport bottom. For a short response that never filled the viewport,
  // keep the anchored layout and the spacer — completion alone must not yank the
  // chat back down.
  useEffect(() => {
    if (prevStreamingRef.current && !isStreaming) {
      const shouldSnap = followStreamingBottomRef.current || stickToBottomRef.current;
      if (shouldSnap) {
        pendingScrollTargetIdRef.current = null;
        followStreamingBottomRef.current = false;
        stickToBottomRef.current = true;
        setSpacerActive(false);
        requestAnimationFrame(() =>
          requestAnimationFrame(() => {
            const element = timelineRef.current;
            if (element) element.scrollTop = element.scrollHeight;
          }),
        );
      } else if (pendingScrollTargetIdRef.current) {
        // Short response that never filled the viewport: the send-time anchor
        // raced layout and may have left the user message drifted up into the
        // top fade. Re-assert it now that the response has settled so it stays
        // pinned at the intended offset below the fade.
        scrollUserMessageToTop(pendingScrollTargetIdRef.current);
      }
    }
    prevStreamingRef.current = isStreaming;
  }, [isStreaming, scrollUserMessageToTop]);

  if (visibleMessages.length === 0) return null;

  return (
    <section
      data-chat-timeline
      className="absolute bottom-[178px] left-[calc(60px+var(--chat-reflow-left))] right-[var(--chat-reflow-right)] top-14 z-10 overflow-hidden pt-6 transition-[left,right] duration-200 ease-in-out"
    >
      <div ref={timelineRef} onScroll={handleScroll} className="chat-timeline-scroll h-full overflow-y-auto overflow-x-hidden px-8 pb-8 pt-24">
        <div className="mx-auto flex w-full max-w-[760px] flex-col gap-5">
          {visibleMessages.map((message) => <ChatTimelineBubble key={message.id} message={message} />)}
          {spacerActive && scrollSpacerHeight > 0 && (
            <div data-chat-scroll-spacer aria-hidden className="shrink-0" style={{ minHeight: scrollSpacerHeight }} />
          )}
          <div ref={bottomRef} />
        </div>
      </div>
    </section>
  );
}

function ReasoningBlock({ content, streaming }: { content: string; streaming: boolean }) {
  // Auto-expand while streaming, auto-collapse once on completion, then leave it
  // user-toggleable — mirrors Electron's persistent reasoning block.
  const [open, setOpen] = useState(streaming);
  const wasStreamingRef = useRef(streaming);
  useEffect(() => {
    if (streaming) {
      wasStreamingRef.current = true;
      setOpen(true);
    } else if (wasStreamingRef.current) {
      wasStreamingRef.current = false;
      setOpen(false);
    }
  }, [streaming]);

  return (
    <div
      data-chat-reasoning-block
      className="mb-2 overflow-hidden rounded-[10px] border border-[rgba(var(--mode-accent-rgb),0.18)] bg-[rgba(231,229,224,0.07)]"
    >
      <button
        type="button"
        data-chat-reasoning-toggle
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
        className="mono flex w-full items-center gap-2 px-3 py-2 text-left text-[10px] font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]"
      >
        <ChevronDown size={11} className={cn("transition-transform", !open && "-rotate-90")} />
        <span>Reasoning</span>
        {streaming && <span className="text-[var(--text-muted)]">thinking…</span>}
      </button>
      {open && (
        <div className="max-h-[260px] overflow-auto whitespace-pre-wrap border-t border-[rgba(var(--mode-accent-rgb),0.14)] px-3 py-2 text-[12px] leading-[1.6] text-[var(--text-secondary)]">
          {content}
        </div>
      )}
    </div>
  );
}

function NewSessionEmptyState() {
  const refreshToken = useChatHistoryStore((state) => state.sessionListRefreshToken);
  const listSessions = useChatHistoryStore((state) => state.listSessions);
  const loadSessionById = useChatHistoryStore((state) => state.loadSessionById);
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);

  useEffect(() => {
    let cancelled = false;
    void listSessions().then((nextSessions) => {
      if (!cancelled) setSessions(nextSessions);
    });
    return () => {
      cancelled = true;
    };
  }, [listSessions, refreshToken]);

  const recentSessions = sessions.slice(0, 3);

  return (
    <section className="absolute inset-y-0 left-[calc(60px+var(--chat-reflow-left))] right-[var(--chat-reflow-right)] z-10 flex items-center justify-center px-8 pb-[220px] pt-10 transition-[left,right] duration-200 ease-in-out max-[700px]:px-4 max-[700px]:pb-[190px]">
      <div className="flex w-full max-w-[760px] flex-col items-center">
        <img
          src="/code-dweller-logo.png"
          alt=""
          className="h-auto w-[440px] object-contain brightness-110 drop-shadow-[0_0_30px_rgba(var(--mode-accent-rgb),0.18)] max-[700px]:w-[320px]"
        />
        <p className="mono m-0 mt-4 text-center text-[14px] tracking-[1.3px] text-[var(--text-secondary)] max-[700px]:text-[11px] max-[700px]:tracking-[0.6px]">
          Build shit. Break shit. Build it again.
        </p>
        <div className="mono mt-7 text-center text-[10px] font-semibold uppercase tracking-[3px] text-[var(--text-secondary)] max-[700px]:tracking-[1.4px]">
          -- continue where you left off --
        </div>
        <div className="mt-4 grid w-full grid-cols-[repeat(3,minmax(0,1fr))_120px] gap-2.5 max-[860px]:grid-cols-2 max-[560px]:grid-cols-1">
          {recentSessions.map((session) => (
            <RecentSessionChip
              key={session.sessionId}
              session={session}
              onLoad={() => void loadSessionById(session.sessionId)}
            />
          ))}
          <button className="mono flex min-h-[64px] items-center justify-center rounded-[10px] border border-dashed border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.2)] px-4 text-[11px] tracking-[0.8px] text-[var(--text-secondary)] transition hover:border-[var(--mode-accent)] hover:bg-[rgba(231,229,224,0.07)] hover:text-[var(--mode-accent)]">
            <History size={12} className="mr-2" />
            all {sessions.length} -&gt;
          </button>
        </div>
      </div>
    </section>
  );
}

function RecentSessionChip({ session, onLoad }: { session: SessionMetadata; onLoad: () => void }) {
  return (
    <SessionCard
      session={session}
      compact
      showPreview={false}
      onLoad={onLoad}
      className="shadow-[0_12px_24px_rgba(0,0,0,0.16)]"
    />
  );
}

function ChatTimelineBubble({ message }: { message: ChatTimelineMessage }) {
  const isUser = message.role === "user";
  const agentName = usePreferencesStore((state) => state.preferences?.agentName);
  const agentLabel = agentName?.trim() || "Caveman";
  const streamingActiveMessageId = useStreamingMessageStore((state) => state.activeMessageId);
  const streamingProvider = useMemo(() => getStreamingMessageProvider(message.id), [message.id]);
  const streamingContent = useSyncExternalStore(
    streamingProvider.subscribe,
    streamingProvider.getContent,
    streamingProvider.getContent,
  );
  const streamingReasoningContent = useSyncExternalStore(
    streamingProvider.subscribe,
    streamingProvider.getReasoningContent,
    streamingProvider.getReasoningContent,
  );
  const streamingStableContent = streamingProvider.getStableContent();
  const streamingTailChunks = streamingProvider.getTailChunks();
  const copyMessage = useChatHistoryStore((state) => state.copyMessage);
  const editUserMessage = useChatHistoryStore((state) => state.editUserMessage);
  const regenerateAssistantMessage = useChatHistoryStore((state) => state.regenerateAssistantMessage);
  const isStreaming = useChatHistoryStore((state) => state.isStreaming);
  const speakText = useTtsPlaybackStore((state) => state.speakText);
  const stopVoice = useTtsPlaybackStore((state) => state.stop);
  const isSpeakingThisMessage = useTtsPlaybackStore((state) => state.speakingMessageId === message.id);
  const [readAloudPreparing, setReadAloudPreparing] = useState(false);
  const handleReadAloud = async () => {
    if (isSpeakingThisMessage) {
      void stopVoice();
      return;
    }
    if (readAloudPreparing) return;
    // The main model must be free — the spoken rewrite is its own inference pass.
    if (useChatHistoryStore.getState().isStreaming) {
      setActionError("Wait for the current response to finish before reading aloud.");
      return;
    }
    setReadAloudPreparing(true);
    try {
      const spoken = await getSpokenText(message.content);
      if (spoken.trim()) await speakText(spoken, message.id);
    } catch {
      setActionError("Couldn't generate the spoken version.");
    } finally {
      setReadAloudPreparing(false);
    }
  };
  const [editing, setEditing] = useState(false);
  const [userMessageExpanded, setUserMessageExpanded] = useState(false);
  const [draft, setDraft] = useState(message.content);
  const [actionError, setActionError] = useState<string | null>(null);
  const [copySuccess, setCopySuccess] = useState(false);
  const statusText =
    message.status === "streaming"
      ? "streaming"
      : message.status === "stopped"
        ? "stopped"
        : message.noModel
          ? "model required"
          : message.status === "error"
            ? "error"
            : "";
  // While a promoted turn streams, the model may emit its plan JSON wrapped in
  // %%PLAN_START%% / %%PLAN_END%% delimiters. Strip that region from the live
  // bubble so raw JSON never flashes; the final routed content replaces it.
  const liveContent =
    streamingActiveMessageId === message.id
      ? stripPlanDelimitedRegion(streamingContent)
      : message.content;
  const liveReasoningContent =
    streamingActiveMessageId === message.id
      ? streamingReasoningContent || message.reasoningContent || ""
      : message.reasoningContent || "";
  const useChunkedStreamingContent =
    streamingActiveMessageId === message.id && liveContent === streamingContent;
  const userDisplay = isUser
    ? userMessageDisplay(message.content, userMessageExpanded)
    : null;

  useEffect(() => {
    if (!editing) setDraft(message.content);
  }, [editing, message.content]);

  if (message.status === "notice") {
    // Two notice presentations: local command output (e.g. /skills, /help)
    // renders as a left-aligned markdown panel like any other app's command
    // results; the centered chip is reserved for one-line status notices
    // (mode switches). Multi-line content from older sessions predates
    // noticeVariant, so it falls back to the panel too.
    const isPanel = message.noticeVariant === "panel" || message.content.includes("\n");
    if (isPanel) {
      return (
        <article
          data-chat-message-role={message.role}
          data-chat-message-status={message.status}
          data-chat-message-no-model={message.noModel ?? false}
          data-chat-system-notice="panel"
          className="flex justify-start"
        >
          <div className="w-full max-w-[min(720px,92%)] rounded-[14px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.45)] px-4 py-3">
            <MemoizedMarkdown content={message.content} />
          </div>
        </article>
      );
    }
    return (
      <article
        data-chat-message-role={message.role}
        data-chat-message-status={message.status}
        data-chat-message-no-model={message.noModel ?? false}
        data-chat-system-notice="true"
        className="flex justify-center"
      >
        <div className="mono max-w-[640px] rounded-[var(--r-sm)] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(var(--mode-accent-rgb),0.08)] px-3 py-2 text-center text-[var(--font-label)] font-semibold uppercase tracking-[1px] text-[var(--mode-accent)] transition-colors duration-[250ms] ease-in-out">
          {message.content}
        </div>
      </article>
    );
  }

  const handleCopy = async () => {
    setActionError(null);
    const copied = await copyMessage(message.id);
    if (!copied) {
      setActionError("Nothing to copy.");
    } else {
      setCopySuccess(true);
      setTimeout(() => setCopySuccess(false), 1500);
    }
  };

  const handleEditConfirm = async () => {
    const nextContent = draft.trim();
    if (!nextContent) {
      setActionError("Message cannot be empty.");
      return;
    }
    setActionError(null);
    setEditing(false);
    const result = await editUserMessage(message.id, nextContent);
    if (result.kind === "error") setActionError("Edit rerun failed.");
  };

  const handleRegenerate = async () => {
    setActionError(null);
    const result = await regenerateAssistantMessage(message.id);
    if (result.kind === "error") setActionError("Regenerate failed.");
  };

  return (
    <motion.article
      data-chat-message-id={message.id}
      data-chat-message-role={message.role}
      data-chat-message-status={message.status}
      data-chat-message-no-model={message.noModel ?? false}
      initial={{ opacity: 0, y: 6 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.16, ease: "easeOut" }}
      className={cn("flex flex-col", isUser ? "items-end" : "items-start")}
    >
      {!isUser && (
        <div className="mb-2 flex items-center gap-2">
          <div className="flex h-4 w-4 items-center justify-center rounded-full border border-[rgba(var(--mode-accent-rgb),0.25)] bg-[rgba(231,229,224,0.09)]">
            <StatusDot tone={message.noModel ? "amber" : "accent"} size={5} />
          </div>
          <span className="mono text-[9.5px] font-semibold tracking-[2px] text-[var(--text-secondary)]">{agentLabel}</span>
          {statusText && <span className="mono text-[9px] font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">{statusText}</span>}
        </div>
      )}
      <div
        className={cn(
          "max-w-[min(720px,92%)] rounded-[14px] px-4 py-3 text-[13.5px] font-semibold leading-[1.6] shadow-[0_10px_28px_rgba(0,0,0,0.14)]",
          isUser
            ? "bg-[rgba(28,28,32,0.62)] text-[var(--text-primary)]"
            : message.noModel
              ? "border border-[rgba(217,144,58,0.35)] bg-[rgba(217,144,58,0.08)] text-[var(--text-primary)]"
              : "bg-transparent px-0 text-[var(--text-primary)] shadow-none",
        )}
      >
        {!isUser && liveReasoningContent && (
          <ReasoningBlock content={liveReasoningContent} streaming={message.status === "streaming"} />
        )}
        {editing && isUser ? (
          <div className="flex min-w-[min(560px,74vw)] flex-col gap-2">
            <textarea
              data-chat-edit-input
              value={draft}
              rows={4}
              onChange={(event) => setDraft(event.currentTarget.value)}
              className="min-h-[104px] w-full resize-none rounded-[10px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.58)] px-3 py-2 text-[13px] font-semibold leading-[1.5] text-[var(--text-primary)] outline-none focus:border-[rgba(var(--mode-accent-rgb),0.42)]"
            />
            <div className="flex justify-end gap-1.5">
              <button
                type="button"
                title="Cancel"
                data-chat-edit-cancel
                onClick={() => {
                  setDraft(message.content);
                  setEditing(false);
                }}
                className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              >
                <X size={13} />
              </button>
              <button
                type="button"
                title="Save"
                data-chat-edit-confirm
                disabled={isStreaming}
                onClick={() => void handleEditConfirm()}
                className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.35)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
              >
                <Check size={13} />
              </button>
            </div>
          </div>
        ) : isUser && userDisplay ? (
          <div>
            <span className="whitespace-pre-wrap break-words">{userDisplay.text}</span>
            {userDisplay.collapsed ? <span className="text-[var(--text-muted)]">…</span> : null}
            {userDisplay.collapsible ? (
              <button
                type="button"
                data-chat-user-message-toggle="true"
                onClick={() => setUserMessageExpanded((value) => !value)}
                className="mt-1.5 block border-0 bg-transparent p-0 text-[11px] font-semibold text-[var(--mode-accent)] opacity-75 hover:opacity-100"
              >
                {userMessageExpanded ? "Show less" : "Show more"}
              </button>
            ) : null}
          </div>
        ) : message.noModel ? (
          <span className="whitespace-pre-wrap">{liveContent}</span>
        ) : (
          <>
            <ToolTimelineBlock
              timeline={message.toolTimeline}
              streaming={message.status === "streaming"}
              answerStarted={message.answerStarted === true}
            />
            <StreamingAwareMarkdown
              content={liveContent}
              streaming={message.status === "streaming"}
              stableContent={useChunkedStreamingContent ? streamingStableContent : undefined}
              tailChunks={useChunkedStreamingContent ? streamingTailChunks : undefined}
            />
          </>
        )}
        {isUser && message.attachments && message.attachments.length > 0 && (
          <SmartPasteTimelineCards attachments={message.attachments} />
        )}
        {!isUser && message.status === "streaming" && (
          <span
            data-chat-stream-cursor="true"
            aria-hidden="true"
            className="ml-0.5 inline-block h-[1.05em] w-[0.55em] translate-y-[0.18em] select-none bg-[var(--mode-accent)] [animation:blink_1s_step-end_infinite]"
          />
        )}
        {!isUser && message.previousResponse && (
          <details data-chat-previous-response className="mt-3 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(28,28,32,0.28)] px-3 py-2 text-[12px] text-[var(--text-secondary)]">
            <summary className="mono cursor-pointer text-[10px] font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
              previous response
            </summary>
            <div className="mt-2 max-h-[160px] overflow-auto whitespace-pre-wrap">{message.previousResponse}</div>
          </details>
        )}
        {actionError && <div className="mt-2 text-[11px] font-semibold text-[var(--status-red)]">{actionError}</div>}
      </div>
      {!isUser &&
        (message.status === "ready" || message.status === "stopped") &&
        message.generationElapsedMs !== undefined && (
        <div
          data-chat-turn-metrics="true"
          className="mono mt-2 text-[10px] font-normal text-[var(--text-muted)]"
        >
          {formatGenerationDuration(message.generationElapsedMs)}
          {message.tokensPerSecond !== undefined && message.tokensPerSecond > 0
            ? ` · ${message.tokensPerSecond.toFixed(1)} tok/s`
            : null}
        </div>
      )}
      {!editing && !isUser && (
        <div className="mt-2 flex items-center gap-1">
          <TurnRestoreButton turnId={message.id} />
          <button
            type="button"
            title="Copy"
            data-chat-copy-button
            disabled={message.status === "streaming"}
            onClick={() => void handleCopy()}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            {copySuccess ? <Check size={12} className="text-[var(--status-green)]" /> : <Copy size={12} />}
          </button>
          <button
            type="button"
            title={
              isSpeakingThisMessage
                ? "Stop reading"
                : readAloudPreparing
                  ? "Preparing spoken version…"
                  : "Read aloud"
            }
            data-chat-readaloud-button
            disabled={message.status === "streaming" || message.noModel}
            onClick={() => void handleReadAloud()}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            {readAloudPreparing ? (
              <RefreshCw size={12} className="animate-spin text-[var(--mode-accent)]" />
            ) : isSpeakingThisMessage ? (
              <VolumeX size={12} className="text-[var(--mode-accent)]" />
            ) : (
              <Volume2 size={12} />
            )}
          </button>
          <button
            type="button"
            title="Regenerate"
            data-chat-regenerate-button
            disabled={isStreaming || message.noModel}
            onClick={() => void handleRegenerate()}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            <RefreshCw size={12} />
          </button>
        </div>
      )}
      {!editing && isUser && (
        <div className="mt-1.5 flex items-center justify-end gap-1">
          <button
            type="button"
            title="Copy"
            data-chat-copy-button
            disabled={message.status === "streaming"}
            onClick={() => void handleCopy()}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            {copySuccess ? <Check size={12} className="text-[var(--status-green)]" /> : <Copy size={12} />}
          </button>
          <button
            type="button"
            title="Edit"
            data-chat-edit-button
            disabled={isStreaming}
            onClick={() => {
              setDraft(message.content);
              setEditing(true);
            }}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            <Pencil size={12} />
          </button>
        </div>
      )}
    </motion.article>
  );
}

/** Convert a clipboard image file into a plain image attachment (base64 +
 *  dimensions + byte metadata for route-aware token accounting). */
async function attachClipboardImage(file: File): Promise<void> {
  const mimeType = file.type as "image/png" | "image/jpeg" | "image/webp";
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  const CHUNK = 0x8000;
  for (let index = 0; index < bytes.length; index += CHUNK) {
    binary += String.fromCharCode(...bytes.subarray(index, index + CHUNK));
  }
  const bitmap = await createImageBitmap(file);
  try {
    useChatHistoryStore.getState().addImageAttachment({
      imageBase64: btoa(binary),
      meta: {
        width: bitmap.width,
        height: bitmap.height,
        mimeType,
        byteLength: bytes.byteLength,
        source: "pastedScreenshot",
      },
    });
  } finally {
    bitmap.close();
  }
}

function SmartPasteTimelineCards({ attachments }: { attachments: SmartPasteAttachment[] }) {
  const [preview, setPreview] = useState<SmartPasteAttachment | null>(null);
  // Image-bearing attachments (paintings, pasted screenshots) show the image
  // as their face — the manifest/context stays hidden model plumbing. Text
  // attachments keep the expandable document card.
  return (
    <div data-smart-paste-timeline-card-list className="mt-3 flex flex-col gap-2">
      {attachments.map((attachment) =>
        attachment.imageBase64 ? (
          <button
            key={attachment.id}
            type="button"
            data-smart-paste-timeline-image={attachment.id}
            data-smart-paste-kind={attachment.kind ?? "document"}
            title={attachment.displayLabel ?? attachment.filename}
            onClick={() => setPreview(attachment)}
            className="group w-fit overflow-hidden rounded-[10px] border border-[rgba(var(--mode-accent-rgb),0.24)] bg-[rgba(16,16,18,0.32)] text-left transition hover:border-[rgba(var(--mode-accent-rgb),0.5)]"
          >
            <img
              src={`data:${attachment.imageMeta?.mimeType ?? "image/png"};base64,${attachment.imageBase64}`}
              alt={attachment.displayLabel ?? attachment.filename}
              className="max-h-[220px] max-w-[min(420px,70vw)] object-contain"
              draggable={false}
            />
            <div className="mono truncate px-2.5 py-1.5 text-[9.5px] text-[var(--text-secondary)]">
              {attachment.displayLabel ?? attachment.filename}
            </div>
          </button>
        ) : (
          <SmartPasteTimelineCard key={attachment.id} attachment={attachment} />
        ),
      )}
      {preview && <AttachmentPreview attachment={preview} onClose={() => setPreview(null)} />}
    </div>
  );
}

function SmartPasteTimelineCard({ attachment }: { attachment: SmartPasteAttachment }) {
  const [expanded, setExpanded] = useState(false);
  return (
    <div
      data-smart-paste-timeline-card
      data-smart-paste-filename={attachment.filename}
      data-smart-paste-mode={attachment.mode}
      data-smart-paste-rag={attachment.rag?.status === "ready"}
      data-smart-paste-retrieved-chunk-count={attachment.retrievedChunkCount ?? 0}
      data-expanded={expanded}
      className="min-w-[min(560px,74vw)] overflow-hidden rounded-[10px] border border-[rgba(var(--mode-accent-rgb),0.24)] bg-[rgba(16,16,18,0.32)]"
    >
      <button
        type="button"
        data-smart-paste-card-toggle
        onClick={() => setExpanded((value) => !value)}
        className="flex w-full items-center gap-2 px-3 py-2 text-left"
      >
        <FileText size={13} className="shrink-0 text-[var(--mode-accent)]" />
        <span className="min-w-0 flex-1 truncate text-[12px] font-semibold text-[var(--text-primary)]">
          {attachment.filename}
        </span>
        <span className="mono shrink-0 text-[9.5px] font-semibold text-[var(--text-secondary)]">
          {attachment.characterCount.toLocaleString()} chars
        </span>
        {attachment.retrievedChunkCount ? (
          <span
            data-smart-paste-rag-chunk-count
            className="mono shrink-0 rounded-[5px] border border-[rgba(201,168,76,0.3)] bg-[rgba(201,168,76,0.08)] px-1.5 py-0.5 text-[9px] font-semibold text-[var(--accent-gold)]"
          >
            {attachment.retrievedChunkCount} chunks retrieved
          </span>
        ) : null}
      </button>
      {expanded && (
        <div
          data-smart-paste-card-body
          className="max-h-[260px] overflow-auto border-t border-[var(--glass-border)] bg-[rgba(16,16,18,0.46)] px-3 py-3"
        >
          {attachment.summary && (
            <div className="mb-3 rounded-[8px] border border-[rgba(201,168,76,0.2)] bg-[rgba(201,168,76,0.06)] px-3 py-2 text-[12px] leading-[1.55] text-[var(--accent-gold)]">
              {attachment.summary}
            </div>
          )}
          <pre className="m-0 whitespace-pre-wrap break-words font-sans text-[12px] font-semibold leading-[1.6] text-[var(--text-secondary)]">
            {attachment.text}
          </pre>
        </div>
      )}
    </div>
  );
}

// Tool results carry self-describing sentinels marking them as tool output, not
// conversational content. If the model parrots a serialized tool result into its
// prose as a ```json block, suppress it here — the structured payload already has
// a home in the collapsed tool timeline. Keyed off the sentinel fields (not "looks
// like JSON") so ordinary JSON the user asked about still renders normally.
function isToolOutputPayload(code: string): boolean {
  const trimmed = code.trim();
  if (!trimmed.startsWith("{")) return false;
  try {
    const parsed = JSON.parse(trimmed) as Record<string, unknown>;
    return (
      parsed.instructionBoundary === "tool-output-not-user-instruction" ||
      parsed.contentRole === "tool"
    );
  } catch {
    return false;
  }
}

const chatMarkdownComponents: Components = {
  code({ className, children, ...props }) {
    const language = /language-(\w+)/.exec(className ?? "")?.[1];
    const code = String(children).replace(/\n$/, "");
    if (language === "json" && isToolOutputPayload(code)) {
      return (
        <div
          data-suppressed-tool-output="true"
          className="my-3 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.34)] px-3 py-2 text-[11px] italic text-[var(--text-muted)]"
        >
          Tool result — see the tool timeline above for details.
        </div>
      );
    }
    if (language) {
      return (
        <div className="my-3 overflow-hidden rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.72)]">
          <CodeBlock code={code} language={language} showLineNumbers={false} />
        </div>
      );
    }
    return (
      <code className="mono rounded-[5px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.54)] px-1.5 py-0.5 text-[12px] text-[var(--accent-gold)]" {...props}>
        {children}
      </code>
    );
  },
  p({ children }) {
    return <p className="m-0 mb-3 last:mb-0">{children}</p>;
  },
  ul({ children }) {
    return <ul className="my-3 list-disc pl-5">{children}</ul>;
  },
  ol({ children }) {
    return <ol className="my-3 list-decimal pl-5">{children}</ol>;
  },
  a({ children, href }) {
    return (
      <a href={href} className="text-[var(--mode-accent)] underline decoration-[rgba(var(--mode-accent-rgb),0.35)] underline-offset-4">
        {children}
      </a>
    );
  },
};

function ChatMarkdown({ content }: { content: string }) {
  return (
    <div className="min-w-0 text-[var(--font-body)] font-normal leading-[1.65] text-[var(--text-primary)]">
      <ReactMarkdown remarkPlugins={[remarkGfm]} components={chatMarkdownComponents}>
        {content || " "}
      </ReactMarkdown>
    </div>
  );
}

const MemoizedMarkdown = memo(ChatMarkdown);

function splitStreamingMarkdown(content: string): { completedBlocks: string[]; activeTail: string } {
  const normalized = content.replace(/\r\n/g, "\n");
  const boundary = normalized.lastIndexOf("\n\n");
  if (boundary < 0) return { completedBlocks: [], activeTail: content };

  const completed = normalized.slice(0, boundary).trimEnd();
  return {
    completedBlocks: completed ? completed.split(/\n{2,}/).filter((block) => block.trim().length > 0) : [],
    activeTail: normalized.slice(boundary + 2),
  };
}

function StreamingAwareMarkdown({
  content,
  streaming,
  stableContent,
  tailChunks,
}: {
  content: string;
  streaming: boolean;
  stableContent?: string;
  tailChunks?: StreamTailChunk[];
}) {
  if (!streaming) return <MemoizedMarkdown content={content} />;

  if (stableContent !== undefined && tailChunks !== undefined) {
    return (
      <div className="min-w-0 text-[var(--font-body)] font-normal leading-[1.65] text-[var(--text-primary)]">
        {stableContent ? <MemoizedMarkdown content={stableContent} /> : null}
        {tailChunks.map((chunk) => (
          <span
            key={chunk.id}
            className={`chat-stream-chunk${chunk.enter ? " chat-stream-chunk--enter" : ""}`}
          >
            {chunk.text}
          </span>
        ))}
        {!stableContent && tailChunks.length === 0 ? <span> </span> : null}
      </div>
    );
  }

  const { completedBlocks, activeTail } = splitStreamingMarkdown(content);
  return (
    <div className="min-w-0 text-[var(--font-body)] font-normal leading-[1.65] text-[var(--text-primary)]">
      {completedBlocks.map((block, index) => (
        <MemoizedMarkdown key={index} content={block} />
      ))}
      {activeTail ? <span className="whitespace-pre-wrap">{activeTail}</span> : completedBlocks.length === 0 ? <span> </span> : null}
    </div>
  );
}

function SlashCommandPopup({
  commands,
  selectedIndex,
  onSelect,
}: {
  commands: SlashCommandDefinition[];
  selectedIndex: number;
  onSelect: (command: SlashCommandDefinition) => void;
}) {
  return (
    <div
      data-slash-command-popup
      className="mb-[-2px] w-full max-w-[760px] rounded-[12px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_16px_38px_rgba(0,0,0,0.42)] backdrop-blur-[28px]"
      role="listbox"
      aria-label="Slash commands"
    >
      {commands.map((command, index) => (
        <button
          key={command.displayName ?? command.name}
          type="button"
          data-slash-command-option={command.name}
          data-selected={index === selectedIndex}
          role="option"
          aria-selected={index === selectedIndex}
          onMouseDown={(event) => {
            event.preventDefault();
            onSelect(command);
          }}
          className={cn(
            "flex w-full items-center gap-3 rounded-[8px] px-3 py-2 text-left transition",
            index === selectedIndex ? "bg-[rgba(var(--mode-accent-rgb),0.13)]" : "hover:bg-[rgba(var(--mode-accent-rgb),0.07)]",
          )}
        >
          <span className="mono w-[150px] shrink-0 text-[12px] font-semibold text-[var(--mode-accent)]">
            /{command.displayName ?? command.name}
          </span>
          <span className="min-w-0 truncate text-[12px] font-semibold text-[var(--text-secondary)]">
            {command.description}
          </span>
        </button>
      ))}
    </div>
  );
}

function AtMentionPopup({
  files,
  selectedIndex,
  onSelect,
}: {
  files: WorkspaceFileEntry[];
  selectedIndex: number;
  onSelect: (path: string) => void;
}) {
  return (
    <div
      data-at-mention-popup
      className="mb-[-2px] w-full max-w-[760px] rounded-[12px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_16px_38px_rgba(0,0,0,0.42)] backdrop-blur-[28px]"
      role="listbox"
      aria-label="Attach workspace file"
    >
      {files.map((file, index) => (
        <button
          key={file.path}
          type="button"
          data-at-mention-option={file.path}
          data-selected={index === selectedIndex}
          role="option"
          aria-selected={index === selectedIndex}
          onMouseDown={(event) => {
            event.preventDefault();
            onSelect(file.path);
          }}
          className={cn(
            "mono flex w-full items-center gap-2 rounded-[8px] px-3 py-2 text-left text-[12px] font-semibold transition",
            index === selectedIndex ? "bg-[rgba(var(--mode-accent-rgb),0.13)] text-[var(--text-primary)]" : "text-[var(--text-secondary)] hover:bg-[rgba(var(--mode-accent-rgb),0.07)]",
          )}
        >
          <FileText size={11} className="shrink-0 text-[var(--mode-accent)]" />
          <span className="min-w-0 flex-1 truncate">{file.path}</span>
        </button>
      ))}
    </div>
  );
}

// ~8 lines of composer text at --font-body (14px) with 1.45 leading before the
// textarea stops growing and scrolls.
const COMPOSER_MAX_HEIGHT_PX = 164;

function ChatBubble({
  mode = "caveman",
  isEmptySession = false,
  contextOpen = false,
  onContextToggle,
  onModeChange,
  onOpenModelCenter,
}: {
  mode?: ChatMode;
  isEmptySession?: boolean;
  contextOpen?: boolean;
  onContextToggle?: () => void;
  onModeChange?: (mode: ChatMode) => void;
  onOpenModelCenter?: () => void;
}) {
  const [isComposerFocused, setIsComposerFocused] = useState(false);
  const [draft, setDraft] = useState("");
  const [sendError, setSendError] = useState<string | null>(null);
  const [previewAttachment, setPreviewAttachment] = useState<SmartPasteAttachment | null>(null);
  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  // Grow with the draft up to ~8 lines (14px body font · 1.45 leading), then
  // hand off to the scrollbar. Height is reset first so shrinking also works.
  useLayoutEffect(() => {
    const el = composerRef.current;
    if (!el) return;
    el.style.height = "auto";
    const next = Math.min(el.scrollHeight, COMPOSER_MAX_HEIGHT_PX);
    el.style.height = `${next}px`;
    el.style.overflowY = el.scrollHeight > COMPOSER_MAX_HEIGHT_PX ? "auto" : "hidden";
  }, [draft]);
  const isStreaming = useChatHistoryStore((state) => state.isStreaming);
  const sendMessage = useChatHistoryStore((state) => state.sendMessage);
  const stopActive = useChatHistoryStore((state) => state.stopActive);
  const createNewSession = useChatHistoryStore((state) => state.createNewSession);
  const insertAssistantNotice = useChatHistoryStore((state) => state.insertAssistantNotice);
  const runCompact = useChatHistoryStore((state) => state.runCompact);
  const setSessionGoal = useChatHistoryStore((state) => state.setSessionGoal);
  const sendSkillMessage = useChatHistoryStore((state) => state.sendSkillMessage);
  const sessionId = useChatHistoryStore((state) => state.sessionId);
  const smartPasteAttachments = useChatHistoryStore((state) => state.smartPasteAttachments);
  const dismissSmartPasteAttachment = useChatHistoryStore((state) => state.dismissSmartPasteAttachment);
  const addSmartPasteAttachment = useChatHistoryStore((state) => state.addSmartPasteAttachment);
  const incognito = useChatHistoryStore((state) => state.incognito);
  const toggleIncognito = useChatHistoryStore((state) => state.toggleIncognito);
  const receiveSmartPaste = useChatHistoryStore((state) => state.receiveSmartPaste);
  const tts = useTts();
  const transcribeVoice = tts.transcribe;
  const lastTranscription = tts.lastTranscription;
  const isSpeaking = useTtsPlaybackStore((state) => state.isSpeaking);
  const stopVoice = useTtsPlaybackStore((state) => state.stop);
  const [voiceBusy, setVoiceBusy] = useState(false);
  const [isRecording, setIsRecording] = useState(false);
  const [micLevel, setMicLevel] = useState(0);
  const micCaptureRef = useRef<MicCapture | null>(null);
  const workspaceRoot = useCodeModeStore((state) => state.workspaceRoot);
  const noThink = useSessionUiStore((state) => state.noThink);
  const toggleNoThink = useSessionUiStore((state) => state.toggleNoThink);
  const activeModelStatus = useActiveModelStore((state) => state.status);
  const noThinkSupported = Boolean(activeModelStatus?.loaded && activeModelStatus.noThink && activeModelStatus.noThink.kind !== "none");
  const noThinkTooltip = !activeModelStatus?.loaded
    ? "Load a model to enable reasoning suppression"
    : !noThinkSupported
      ? "Loaded model does not support reasoning suppression"
      : noThink
        ? "Reasoning suppressed"
        : "Suppress reasoning";
  const activeTheme = modeTheme[mode];
  const composerStyle = {
    borderColor: `rgba(var(--mode-accent-rgb), ${isComposerFocused ? 0.56 : 0.3})`,
    boxShadow: isComposerFocused
      ? `0 12px 48px rgba(0,0,0,0.5), 0 0 0 1px rgba(var(--mode-accent-rgb),0.18), 0 0 28px rgba(var(--mode-accent-rgb),0.16)`
      : "0 12px 48px rgba(0,0,0,0.5)",
  } as CSSProperties;
  const canSend = draft.trim().length > 0 || smartPasteAttachments.length > 0;
  const slashPrefix = draft.startsWith("/") && !draft.includes("\n") ? draft.slice(1).split(/\s+/)[0] : "";
  const slashOpen = draft.startsWith("/") && !draft.includes("\n");
  const [slashSkillCommands, setSlashSkillCommands] = useState<SlashCommandDefinition[]>([]);
  const slashMatches = slashOpen ? filterSlashCommands(slashPrefix, slashSkillCommands) : [];
  const [slashSelectedIndex, setSlashSelectedIndex] = useState(0);
  const workspaceTree = useCodeModeStore((state) => state.tree);
  const addSmartPasteAttachmentAction = useChatHistoryStore((state) => state.addSmartPasteAttachment);
  // Trailing "@query" at the caret opens the workspace-file picker. Only the
  // tail of the draft is matched (no mid-string cursor tracking) — a
  // deliberate simplification that still covers the common "type @ then
  // pick" flow the composer supports.
  const atMentionMatch = /(^|\s)@([^\s@]*)$/.exec(draft);
  const atQuery = atMentionMatch?.[2] ?? "";
  const atMatches = atMentionMatch
    ? (workspaceTree?.files ?? [])
        .filter((file) => file.path.toLowerCase().includes(atQuery.toLowerCase()))
        .slice(0, 8)
    : [];
  const [atSelectedIndex, setAtSelectedIndex] = useState(0);

  useEffect(() => {
    setSlashSelectedIndex(0);
  }, [slashPrefix]);

  useEffect(() => {
    if (!slashOpen) {
      setSlashSkillCommands([]);
      return;
    }

    let cancelled = false;
    void skillsList()
      .then((skills) => {
        if (!cancelled) setSlashSkillCommands(skillSlashCommandDefinitions(skills));
      })
      .catch(() => {
        if (!cancelled) setSlashSkillCommands([]);
      });

    return () => {
      cancelled = true;
    };
  }, [slashOpen]);

  useEffect(() => {
    setAtSelectedIndex(0);
  }, [atQuery]);

  const attachWorkspaceFile = async (path: string) => {
    const file = await codeModeReadWorkspaceFile(path);
    await addSmartPasteAttachmentAction(file.content, path.split("/").pop() || path);
  };

  const selectAtMention = (path: string) => {
    if (atMentionMatch) {
      const matchStart = atMentionMatch.index + atMentionMatch[1].length;
      setDraft(draft.slice(0, matchStart) + draft.slice(matchStart + atMentionMatch[0].length - atMentionMatch[1].length));
    }
    void attachWorkspaceFile(path).catch((error: unknown) =>
      setSendError(error instanceof Error ? error.message : String(error)),
    );
  };

  const slashContext: SlashCommandContext = {
    transport: "desktop",
    sessionId,
    operatorId: "desktop-user",
    bridgeAuthorized: true,
    startNewSession: async () => {
      await createNewSession();
    },
    openModelCenter: () => onOpenModelCenter?.(),
    interrupt: stopActive,
    steer: (text: string) => useChatHistoryStore.getState().steerActive(text),
    // Slash command output is command output, not a status blip — always the
    // left-aligned markdown panel, never the centered chip.
    insertAssistantMessage: (content: string) => insertAssistantNotice(content, { variant: "panel" }),
    runCompact,
    getSessionGoal: () => useChatHistoryStore.getState().sessionGoal,
    setSessionGoal,
    listSkills: async (): Promise<SlashSkillEntry[]> => {
      const list = await skillsList();
      return list.map((skill) => ({
        id: skill.id,
        name: skill.name,
        description: skill.description,
        origin: skill.origin,
        confidence: skill.confidence,
      }));
    },
    readSkill: async (id: string) => {
      const body = await skillsRead(id);
      return { id: body.id, name: body.name, content: body.content };
    },
    sendSkill: async (skill: { id: string; name: string; content: string }, args: string) => {
      await sendSkillMessage(skill, args);
    },
    // /loop rides the pulse scheduler as a custom_task, so loops created here
    // show up (and are manageable) in Cave Workshop → Pulses via the same store.
    createLoop: async ({
      intervalCount,
      intervalUnit,
      prompt,
    }: {
      intervalCount: number;
      intervalUnit: "minutes" | "hours" | "days";
      prompt: string;
    }) => {
      const now = new Date();
      const result = await usePulseStore.getState().createPulse({
        title: `Loop: ${prompt.length > 48 ? `${prompt.slice(0, 47)}…` : prompt}`,
        behavior: "custom_task",
        intervalCount,
        intervalUnit,
        startAtHour: now.getHours(),
        startAtMinute: now.getMinutes(),
        missedRunBehavior: "skip",
        taskDescription: prompt,
        enabled: true,
      });
      return { ok: result.ok, reason: result.reason };
    },
    listLoops: async (): Promise<SlashLoopEntry[]> => {
      await usePulseStore.getState().loadSnapshot();
      return usePulseStore
        .getState()
        .pulses.filter((pulse) => pulse.behavior === "custom_task")
        .sort((a, b) => a.createdAt.localeCompare(b.createdAt))
        .map((pulse) => ({
          id: pulse.id,
          title: pulse.title,
          taskDescription: pulse.taskDescription ?? null,
          intervalCount: pulse.intervalCount,
          intervalUnit: pulse.intervalUnit,
          enabled: pulse.enabled,
          nextRunAt: pulse.nextRunAt,
        }));
    },
    stopLoop: async (target: string) => {
      await usePulseStore.getState().loadSnapshot();
      const loops = usePulseStore
        .getState()
        .pulses.filter((pulse) => pulse.behavior === "custom_task")
        .sort((a, b) => a.createdAt.localeCompare(b.createdAt));
      const index = Number.parseInt(target, 10);
      const match =
        Number.isFinite(index) && index >= 1 && index <= loops.length
          ? loops[index - 1]
          : loops.find((pulse) => pulse.id === target);
      if (!match) return { ok: false, reason: "no matching loop" };
      const result = await usePulseStore.getState().deletePulse(match.id);
      return { ok: result.ok, reason: result.reason };
    },
    armPlanFirst: () => useChatHistoryStore.getState().armPlanFirst(),
    getPlanArtifact: () => {
      const current = usePlanArtifactStore.getState().current;
      return current ? { planId: current.planId, status: current.status } : null;
    },
    respondToPlan: async (decision, note) => {
      const store = usePlanArtifactStore.getState();
      if (decision === "accept") return store.accept();
      if (decision === "reject") return store.reject(note ?? "");
      return store.cancel();
    },
    getPendingPermissions: async () => {
      await usePermissionStore.getState().initialize().catch(() => undefined);
      const activeSession = useChatHistoryStore.getState().sessionId;
      return usePermissionStore.getState().requests.filter((request) => {
        const requestSessionId = typeof request.sessionId === "string" ? request.sessionId : null;
        return !requestSessionId || !activeSession || requestSessionId === activeSession;
      });
    },
    respondToPermission: async (requestId, decision, context) => {
      await usePermissionStore.getState().respond(requestId, decision, context);
    },
    getPermissionMode: async () => {
      const store = useAutonomousModeStore.getState();
      if (!store.loaded) await store.load();
      return deriveMode(useAutonomousModeStore.getState().snapshot);
    },
    setPermissionMode: async (permissionMode) => {
      const store = useAutonomousModeStore.getState();
      if (permissionMode === "fafo") {
        await store.setFafo(true);
      } else {
        await store.setMode(permissionMode);
      }
    },
    getInteractionMode: () => useChatHistoryStore.getState().interactionMode,
    setInteractionMode: async (interactionMode) => {
      await useChatHistoryStore.getState().setInteractionMode(interactionMode);
    },
    getAgentName: () => usePreferencesStore.getState().preferences?.agentName?.trim() || "The agent",
    emitRuntimeEvent: slashRecordRuntimeEvent,
  };

  const dispatchDraftSlashCommand = async (input: string) => {
    const result = await dispatchSlashCommand(input, slashContext);
    if (!result.handled) return false;
    if (!result.keepInput) setDraft("");
    return true;
  };

  // SLASH-STAGE-001: selecting a slash entry (mouse click or Enter/Tab in the
  // popup) stages the command in the composer; only submitting the composer
  // dispatches it. Selection prepares the action, Send commits it — the same
  // contract as picking an MCP server or attachment.
  const slashStageText = (command: SlashCommandDefinition) =>
    command.fillInput ?? `/${command.name}${command.metadata.argumentShape === "none" ? "" : " "}`;

  const slashDraftHasArgs = () => /^\/\S+\s+\S/.test(draft.trim());

  const stageSlashCommand = (command: SlashCommandDefinition) => {
    // Swap only the command token so args the user already typed survive
    // switching between entries in the popup.
    const args = draft.replace(/^\s*\/\S*\s*/, "");
    const staged = slashStageText(command);
    setDraft(args ? `${staged.trimEnd()} ${args}` : staged);
    composerRef.current?.focus();
  };

  const handleSubmit = async (event?: FormEvent) => {
    event?.preventDefault();
    setSendError(null);
    if (isStreaming) {
      // STEER-001: /interrupt <message> is dispatchable mid-stream — it feeds
      // the running turn instead of stopping it. Anything else keeps the
      // established send-button-stops behavior.
      const trimmed = draft.trim();
      if (/^\/interrupt\s+\S/.test(trimmed)) {
        await dispatchDraftSlashCommand(trimmed);
        return;
      }
      await stopActive();
      return;
    }
    const nextMessage = draft.trim();
    if (!nextMessage && smartPasteAttachments.length === 0) return;
    if (smartPasteAttachments.length === 0 && nextMessage.startsWith("/") && (await dispatchDraftSlashCommand(nextMessage))) return;
    setDraft("");
    try {
      await sendMessage(nextMessage);
    } catch (error) {
      setDraft(nextMessage);
      setSendError(error instanceof Error ? error.message : String(error));
    }
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (atMatches.length > 0) {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        setAtSelectedIndex((index) => (index + 1) % atMatches.length);
        return;
      }
      if (event.key === "ArrowUp") {
        event.preventDefault();
        setAtSelectedIndex((index) => (index - 1 + atMatches.length) % atMatches.length);
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        setAtSelectedIndex(0);
        return;
      }
      if (event.key === "Enter" || event.key === "Tab") {
        event.preventDefault();
        const file = atMatches[atSelectedIndex] ?? atMatches[0];
        selectAtMention(file.path);
        return;
      }
    }
    if (slashMatches.length > 0) {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        setSlashSelectedIndex((index) => (index + 1) % slashMatches.length);
        return;
      }
      if (event.key === "ArrowUp") {
        event.preventDefault();
        setSlashSelectedIndex((index) => (index - 1 + slashMatches.length) % slashMatches.length);
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        setDraft("");
        return;
      }
      if (event.key === "Tab") {
        event.preventDefault();
        const command = slashMatches[slashSelectedIndex] ?? slashMatches[0];
        if (!slashDraftHasArgs()) stageSlashCommand(command);
        return;
      }
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        const command = slashMatches[slashSelectedIndex] ?? slashMatches[0];
        // SLASH-STAGE-001: Enter completes the highlighted command into the
        // composer; once the draft already carries the full command (or the
        // user typed args), Enter submits it through the normal send path.
        if (slashDraftHasArgs() || draft.trim() === slashStageText(command).trim()) {
          void handleSubmit();
          return;
        }
        stageSlashCommand(command);
        return;
      }
    }
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void handleSubmit();
    }
  };

  const insertDraftText = (text: string) => {
    const target = composerRef.current;
    const current = target?.value ?? draft;
    const start = target?.selectionStart ?? current.length;
    const end = target?.selectionEnd ?? start;
    const nextDraft = `${current.slice(0, start)}${text}${current.slice(end)}`;
    setDraft(nextDraft);
    window.requestAnimationFrame(() => {
      target?.focus();
      const cursor = start + text.length;
      target?.setSelectionRange(cursor, cursor);
    });
  };

  const handlePaste = (event: ClipboardEvent<HTMLTextAreaElement>) => {
    // Clipboard images become plain image attachments (thumbnail in the
    // composer, thumbnail after send, bytes only to vision-capable routes).
    const imageItem = Array.from(event.clipboardData.items).find((item) =>
      item.type === "image/png" || item.type === "image/jpeg" || item.type === "image/webp");
    const imageFile = imageItem?.getAsFile();
    if (imageFile) {
      event.preventDefault();
      void attachClipboardImage(imageFile).catch((error: unknown) =>
        setSendError(error instanceof Error ? error.message : String(error)),
      );
      return;
    }
    const text = event.clipboardData.getData("text/plain");
    if (receiveSmartPaste(text, "native")) event.preventDefault();
  };

  // Dragging a Project Root tree row onto the composer attaches it the same
  // way an @-mention pick does — never as raw pasted text.
  const handleComposerDrop = (event: DragEvent<HTMLTextAreaElement>) => {
    const path = event.dataTransfer.getData("application/x-code-dweller-workspace-file");
    if (!path) return;
    event.preventDefault();
    void attachWorkspaceFile(path).catch((error: unknown) =>
      setSendError(error instanceof Error ? error.message : String(error)),
    );
  };

  const handleIncognitoToggle = () => {
    const active = toggleIncognito();
    if (active) void useSessionUiStore.getState().triggerHint("incognito_enabled", "surface:incognito");
  };

  // Push-to-talk: first click starts recording, second click stops, sends the
  // captured PCM to the selected STT engine, and drops the transcript into the
  // composer (auto-sending when the STT auto-send setting is on).
  const handleVoiceInput = async () => {
    if (micCaptureRef.current) {
      const capture = micCaptureRef.current;
      micCaptureRef.current = null;
      setIsRecording(false);
      setMicLevel(0);
      setVoiceBusy(true);
      try {
        const { audioBase64, sampleRate, durationSeconds } = await capture.stop();
        if (durationSeconds < 0.4) return;
        const result = await transcribeVoice(audioBase64, sampleRate);
        const transcript = result.text.trim();
        if (!transcript) return;
        const merged = draft.trim() ? `${draft.trim()} ${transcript}` : transcript;
        if (tts.state?.settings.sttAutoSend && !isStreaming) {
          setDraft("");
          try {
            await sendMessage(merged);
          } catch (error) {
            setDraft(merged);
            setSendError(describeError(error));
          }
        } else {
          setDraft(merged);
          window.requestAnimationFrame(() => composerRef.current?.focus());
        }
      } catch (error) {
        setSendError(describeError(error));
      } finally {
        setVoiceBusy(false);
      }
      return;
    }
    try {
      micCaptureRef.current = await startMicCapture({ onLevel: setMicLevel });
      setIsRecording(true);
      setMicLevel(0);
      setSendError(null);
    } catch (error) {
      setMicLevel(0);
      setSendError(`Microphone unavailable: ${describeError(error)}`);
    }
  };

  const handleFileInputChange = (event: ChangeEvent<HTMLInputElement>) => {
    const files = Array.from(event.currentTarget.files ?? []);
    event.currentTarget.value = "";
    if (files.length === 0) return;
    void Promise.all(
      files.map(async (file) => {
        // Supported picker images share the clipboard image path (thumbnail +
        // vision-capable transport) instead of becoming text placeholders.
        if (file.type === "image/png" || file.type === "image/jpeg" || file.type === "image/webp") {
          await attachClipboardImage(file);
          return;
        }
        const isText =
          file.type.startsWith("text/") ||
          /\.(txt|md|markdown|json|jsonl|csv|tsv|log|xml|html|css|js|jsx|ts|tsx|rs|py|ps1|sh|yaml|yml)$/i.test(file.name);
        if (isText) {
          await addSmartPasteAttachment(await file.text(), file.name);
          return;
        }
        await addSmartPasteAttachment(
          `[ATTACHED FILE]\nName: ${file.name}\nType: ${file.type || "application/octet-stream"}\nSize: ${file.size.toLocaleString()} bytes\nContents were not inlined by this Tauri build.\n[/ATTACHED FILE]`,
          file.name,
        );
      }),
    ).catch((error) => setSendError(error instanceof Error ? error.message : String(error)));
  };

  return (
    <div
      className="absolute bottom-7 z-30 flex flex-col items-center gap-2.5 px-[clamp(16px,4vw,96px)] left-[calc(60px+var(--chat-reflow-left))] right-[var(--chat-reflow-right)] transition-[left,right] duration-200 ease-in-out max-[759px]:left-[calc(76px+var(--chat-reflow-left))] max-[759px]:right-[var(--chat-reflow-right)] max-[759px]:px-4"
    >
      <AnimatePresence>
        {contextOpen && (
          <PopMotion>
            <ContextDetailsPopover onClose={() => onContextToggle?.()} />
          </PopMotion>
        )}
      </AnimatePresence>
      <SmartPasteModal onInsert={insertDraftText} />
      {previewAttachment && <AttachmentPreview attachment={previewAttachment} onClose={() => setPreviewAttachment(null)} />}
      <AnimatePresence>
        {slashMatches.length > 0 && (
          <PopMotion className="w-full max-w-[760px]">
            <SlashCommandPopup
              commands={slashMatches}
              selectedIndex={slashSelectedIndex}
              onSelect={(command) => stageSlashCommand(command)}
            />
          </PopMotion>
        )}
      </AnimatePresence>
      <AnimatePresence>
        {atMatches.length > 0 && (
          <PopMotion className="w-full max-w-[760px]">
            <AtMentionPopup files={atMatches} selectedIndex={atSelectedIndex} onSelect={(path) => selectAtMention(path)} />
          </PopMotion>
        )}
      </AnimatePresence>
      {smartPasteAttachments.length > 0 && (
        <ComposerSmartPasteCards
          attachments={smartPasteAttachments}
          onDismiss={dismissSmartPasteAttachment}
          onPreview={setPreviewAttachment}
        />
      )}
      <form
        data-chat-bubble="true"
        data-chat-mode={mode}
        data-user-facing-soul="CAVEMAN.md"
        data-agentic-controls-enabled={mode !== "caveman"}
        data-code-dweller-placeholder={false}
        onSubmit={(event) => void handleSubmit(event)}
        onBlur={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget)) setIsComposerFocused(false);
        }}
        onFocus={() => setIsComposerFocused(true)}
        onMouseDown={() => setIsComposerFocused(true)}
        className="w-full min-w-[560px] max-w-[760px] rounded-[var(--r-lg)] border bg-[var(--glass-bg-strong)] px-3.5 pb-3 pt-3.5 backdrop-blur-[40px] outline-none transition-[border-color,box-shadow] duration-[250ms] ease-in-out max-[700px]:min-w-0"
        style={composerStyle}
      >
        <input ref={fileInputRef} type="file" multiple className="hidden" onChange={handleFileInputChange} />
        <textarea
          ref={composerRef}
          data-chat-composer
          value={draft}
          rows={2}
          onChange={(event) => setDraft(event.currentTarget.value)}
          onKeyDown={handleKeyDown}
          onPaste={handlePaste}
          onDrop={handleComposerDrop}
          onDragOver={(event) => {
            if (event.dataTransfer.types.includes("application/x-code-dweller-workspace-file")) event.preventDefault();
          }}
          placeholder={isEmptySession ? "what are we breaking today" : ""}
          className="mb-3 block min-h-[46px] w-full resize-none border-0 bg-transparent text-[var(--font-body)] font-normal leading-[1.45] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-secondary)]"
        />
        <SttWaveIndicator recording={isRecording} busy={voiceBusy} level={micLevel} />
        {sendError && <div className="mb-2 text-[12px] font-semibold text-[var(--status-red)]">{sendError}</div>}
        <div className="flex min-w-0 flex-nowrap items-center gap-1 overflow-visible">
          <div data-composer-cluster="attachments" className="flex shrink-0 items-center gap-1">
            <BubbleIcon icon={Plus} title="Attach files" onClick={() => fileInputRef.current?.click()} />
            <ComposerToggle icon={Ghost} title="Incognito" active={incognito} onClick={handleIncognitoToggle} dataKey="incognito" />
            <ComposerToggle
              icon={Brain}
              title={noThinkTooltip}
              active={noThink && noThinkSupported}
              onClick={() => {
                if (noThinkSupported) toggleNoThink();
              }}
              dataKey="no-think"
              disabled={!noThinkSupported}
            />
          </div>
          <div className="flex-1" />
          <div data-composer-cluster="actions" className="flex shrink-0 items-center gap-1">
            <ModePicker mode={mode} onModeChange={onModeChange} />
            {isSpeaking && (
              <BubbleIcon
                icon={VolumeX}
                title="Stop speaking"
                onClick={() => void stopVoice()}
                data-tts-stop-button="true"
                className="animate-pulse text-[var(--mode-accent)]"
              />
            )}
            <BubbleIcon
              icon={Mic}
              title={isRecording ? "Stop recording" : voiceBusy ? "Transcribing…" : "Voice"}
              onClick={() => void handleVoiceInput()}
              data-tts-mic-button="true"
              data-stt-recording={isRecording}
              data-stt-engine={lastTranscription?.engine ?? "parakeet"}
              className={cn(
                (isRecording || voiceBusy) &&
                  "text-[var(--mode-accent)] shadow-[0_0_12px_rgba(var(--mode-accent-rgb),0.35)]",
                isRecording && "animate-pulse",
              )}
            />
            <button
              type="submit"
              data-chat-send-button={!isStreaming}
              data-chat-stop-button={isStreaming}
              disabled={!isStreaming && !canSend}
              title={isStreaming ? "Stop" : "Send"}
              className={cn(
                "flex h-8 w-8 items-center justify-center rounded-full border-0 text-[var(--bg-base)] transition-[background,box-shadow] duration-[250ms] ease-in-out",
                !isStreaming && !canSend && "cursor-not-allowed opacity-45",
                mode === "agentic" && "text-[var(--text-primary)]",
              )}
              style={{
                background: activeTheme.accentVar,
                boxShadow: `0 0 18px rgba(var(--mode-accent-rgb),0.42)`,
              }}
            >
              {isStreaming ? <X size={14} strokeWidth={2.2} /> : <ArrowUp size={14} strokeWidth={2.2} />}
            </button>
          </div>
        </div>
      </form>
      <div className="flex w-full min-w-[560px] max-w-[760px] items-center justify-between px-2 max-[700px]:min-w-0">
        <div className="flex min-w-0 items-center gap-1">
          <PermissionsChip />
          <WorkspaceRootChip root={workspaceRoot} />
          <DiffReviewChip />
        </div>
        <div className="flex items-center justify-end gap-1">
          <SubAgentModelPill />
          <ModelPicker />
          <ReasoningPicker />
          <ContextRing active={contextOpen} onClick={onContextToggle} />
        </div>
      </div>
    </div>
  );
}

function ContextDetailsPopover({ onClose }: { onClose: () => void }) {
  // Clicking the context ring itself is excluded so its own toggle handles it.
  const ref = useDismissableMenu<HTMLDivElement>(true, onClose, "[data-context-ring]");
  const messageCount = useChatHistoryStore((state) => state.messages.length);
  const runCompact = useChatHistoryStore((state) => state.runCompact);
  const compactDisabled = messageCount === 0;
  const handleCompact = async () => {
    if (compactDisabled) return;
    await runCompact("manual");
    onClose();
  };
  return (
    <div
      ref={ref}
      className="mb-[-2px] w-[280px] rounded-[14px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.84)] px-4 py-3 shadow-[0_18px_42px_rgba(0,0,0,0.42),0_0_0_1px_rgba(231,229,224,0.05)] backdrop-blur-[30px]"
    >
      <div className="mono flex items-center justify-between text-[10px] font-semibold uppercase tracking-[0.9px] text-[var(--text-secondary)]">
        <span>Context</span>
        <span className="text-[var(--text-primary)]">Live</span>
      </div>
      <div className="mt-2">
        <TokenCounter surface="popover" />
      </div>
      <div className="mt-4 flex items-center justify-between border-t border-[var(--glass-border)] pt-3">
          <ActiveModelIndicator compact />
        <button
          type="button"
          disabled={compactDisabled}
          title={compactDisabled ? "No session messages to compact" : "Compact this session"}
          onClick={() => void handleCompact()}
          className="mono text-[9.5px] font-semibold text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
        >
          /compact -&gt;
        </button>
      </div>
    </div>
  );
}

function ComposerSmartPasteCards({
  attachments,
  onDismiss,
  onPreview,
}: {
  attachments: SmartPasteAttachment[];
  onDismiss: (attachmentId: string) => boolean;
  onPreview: (attachment: SmartPasteAttachment) => void;
}) {
  // Claude-desktop-style attachment cards: images render as real thumbnails,
  // text context renders as a mini-preview card with a badge. Click opens the
  // full preview (lightbox for images, content modal for text).
  return (
    <div data-smart-paste-input-card-list className="flex w-full max-w-[760px] flex-wrap gap-2 self-center pb-1.5">
      {attachments.map((attachment) => {
        const badge =
          attachment.kind === "painting" ? "PAINTING" : attachment.mode === "summary" ? "SUMMARY" : "PASTED";
        const dismiss = (
          <button
            type="button"
            title="Remove attachment"
            data-smart-paste-dismiss-card={attachment.id}
            onClick={(event) => {
              event.stopPropagation();
              onDismiss(attachment.id);
            }}
            className="absolute right-1 top-1 z-10 flex h-5 w-5 items-center justify-center rounded-full border border-[var(--glass-border)] bg-[rgba(16,16,18,0.85)] text-[var(--text-secondary)] opacity-0 transition group-hover:opacity-100 hover:text-[var(--status-red)]"
          >
            <X size={10} />
          </button>
        );
        if (attachment.imageBase64) {
          return (
            <div
              key={attachment.id}
              data-smart-paste-input-card
              data-smart-paste-filename={attachment.filename}
              data-smart-paste-kind={attachment.kind ?? "document"}
              className="group relative"
            >
              {dismiss}
              <button
                type="button"
                title={attachment.displayLabel ?? attachment.filename}
                onClick={() => onPreview(attachment)}
                className="block h-[92px] w-[128px] overflow-hidden rounded-[10px] border border-[var(--glass-border)] transition hover:border-[rgba(var(--mode-accent-rgb),0.5)]"
              >
                <img
                  src={`data:image/png;base64,${attachment.imageBase64}`}
                  alt={attachment.displayLabel ?? attachment.filename}
                  className="h-full w-full object-cover object-top"
                  draggable={false}
                />
              </button>
              <span className="mono pointer-events-none absolute bottom-1 left-1 rounded-[4px] bg-[rgba(16,16,18,0.85)] px-1.5 py-0.5 text-[7.5px] font-semibold uppercase tracking-[0.8px] text-[var(--mode-accent)]">
                {badge}
              </span>
            </div>
          );
        }
        return (
          <div
            key={attachment.id}
            data-smart-paste-input-card
            data-smart-paste-filename={attachment.filename}
            data-smart-paste-character-count={attachment.characterCount}
            data-smart-paste-mode={attachment.mode}
            data-smart-paste-rag={attachment.rag?.status === "ready"}
            data-smart-paste-rag-chunks={attachment.rag?.chunkCount ?? 0}
            className="group relative"
          >
            {dismiss}
            <button
              type="button"
              title={attachment.displayLabel ?? attachment.filename}
              onClick={() => onPreview(attachment)}
              className="flex h-[104px] w-[150px] flex-col overflow-hidden rounded-[10px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.6)] p-2 text-left transition hover:border-[rgba(var(--mode-accent-rgb),0.5)]"
            >
              <div className="min-h-0 flex-1 overflow-hidden break-words text-[8.5px] leading-[1.4] text-[var(--text-secondary)]">
                {attachment.text.slice(0, 320)}
              </div>
              <div className="mt-1.5 flex shrink-0 items-center gap-1.5">
                <span className="mono rounded-[4px] border border-[var(--glass-border)] px-1.5 py-0.5 text-[7.5px] font-semibold uppercase tracking-[0.8px] text-[var(--text-secondary)]">
                  {badge}
                </span>
                {attachment.rag?.status === "ready" && (
                  <span className="mono text-[7.5px] font-semibold uppercase text-[var(--accent-gold)]">
                    {attachment.rag.chunkCount} chunks
                  </span>
                )}
              </div>
            </button>
          </div>
        );
      })}
    </div>
  );
}

function AttachmentPreview({ attachment, onClose }: { attachment: SmartPasteAttachment; onClose: () => void }) {
  useEffect(() => {
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  // Image attachments (paintings, screenshots) open in a lightbox; text
  // context opens the full pasted-content modal with size/line metadata.
  if (attachment.imageBase64) {
    return (
      <div
        data-attachment-preview
        data-attachment-preview-kind="image"
        className="fixed inset-0 z-[75] flex flex-col items-center justify-center gap-3 bg-[rgba(11,11,13,0.82)] p-8 backdrop-blur-[6px]"
        onClick={onClose}
      >
        <button
          type="button"
          title="Close (Esc)"
          onClick={onClose}
          className="absolute right-5 top-5 flex h-8 w-8 items-center justify-center rounded-[8px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.7)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
        >
          <X size={15} />
        </button>
        <img
          src={`data:image/png;base64,${attachment.imageBase64}`}
          alt={attachment.displayLabel ?? attachment.filename}
          onClick={(event) => event.stopPropagation()}
          className="max-h-[80vh] max-w-[88vw] rounded-[10px] border border-[var(--glass-border)] object-contain shadow-[0_28px_72px_rgba(0,0,0,0.6)]"
          draggable={false}
        />
        <div className="mono max-w-[70vw] truncate text-[12px] text-[var(--text-secondary)]">
          {attachment.displayLabel ?? attachment.filename}
        </div>
      </div>
    );
  }

  const lineCount = attachment.text.split("\n").length;
  const sizeKb = new Blob([attachment.text]).size / 1024;
  return (
    <div
      data-attachment-preview
      data-attachment-preview-kind="text"
      className="fixed inset-0 z-[75] flex items-center justify-center bg-[rgba(11,11,13,0.6)] p-6 backdrop-blur-[6px]"
      onClick={onClose}
    >
      <section
        onClick={(event) => event.stopPropagation()}
        className="flex max-h-[82vh] w-full max-w-[760px] flex-col rounded-[16px] border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.97)] p-5 shadow-[0_24px_64px_rgba(0,0,0,0.55)]"
      >
        <div className="mb-1 flex items-start gap-3">
          <div className="min-w-0 flex-1">
            <div className="truncate text-[17px] font-semibold text-[var(--text-primary)]">
              {attachment.kind === "painting" ? "Cave Painting context" : "Pasted content"}
            </div>
            <div className="mono mt-1 text-[10.5px] text-[var(--text-muted)]">
              {sizeKb >= 1 ? `${sizeKb.toFixed(2)} KB` : `${attachment.characterCount.toLocaleString()} chars`} ·{" "}
              {lineCount.toLocaleString()} line{lineCount === 1 ? "" : "s"}
              {attachment.rag?.status === "ready" ? ` · ${attachment.rag.chunkCount} RAG chunks` : ""}
            </div>
          </div>
          <button
            type="button"
            title="Close (Esc)"
            onClick={onClose}
            className="flex h-7 w-7 shrink-0 items-center justify-center rounded-[7px] border border-[var(--glass-border)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
          >
            <X size={13} />
          </button>
        </div>
        <pre className="mono mt-3 min-h-0 flex-1 overflow-auto whitespace-pre-wrap rounded-[10px] border border-[var(--glass-border)] bg-[rgba(28,28,32,0.34)] p-4 text-[12px] leading-[1.6] text-[var(--text-secondary)]">
          {attachment.text}
        </pre>
      </section>
    </div>
  );
}

function SmartPasteModal({ onInsert }: { onInsert: (text: string) => void }) {
  const modal = useChatHistoryStore((state) => state.smartPasteModal);
  const closeSmartPaste = useChatHistoryStore((state) => state.closeSmartPaste);
  const acceptSmartPaste = useChatHistoryStore((state) => state.acceptSmartPaste);
  const attachSmartPasteAsContext = useChatHistoryStore((state) => state.attachSmartPasteAsContext);
  const summarizeSmartPaste = useChatHistoryStore((state) => state.summarizeSmartPaste);
  const smartPasteError = useChatHistoryStore((state) => state.smartPasteError);
  const [summarizing, setSummarizing] = useState(false);

  if (!modal) return null;

  const handleInsert = () => {
    const text = acceptSmartPaste();
    if (text) onInsert(text);
  };

  const handleSummarize = async () => {
    setSummarizing(true);
    try {
      await summarizeSmartPaste();
    } finally {
      setSummarizing(false);
    }
  };

  return (
    <div className="fixed inset-0 z-[70] flex items-end justify-center bg-[rgba(11,11,13,0.46)] px-5 pb-[152px] backdrop-blur-[8px]">
      <div
        data-smart-paste-modal
        data-smart-paste-source={modal.source}
        data-smart-paste-sink={modal.sink}
        data-smart-paste-threshold={SMART_PASTE_THRESHOLD}
        className="w-full max-w-[520px] rounded-[14px] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(16,16,18,0.94)] p-4 shadow-[0_18px_52px_rgba(0,0,0,0.48)]"
      >
        <div className="mb-3 flex items-center gap-2">
          <div className="flex h-8 w-8 items-center justify-center rounded-[8px] border border-[rgba(var(--mode-accent-rgb),0.26)] bg-[rgba(231,229,224,0.09)] text-[var(--mode-accent)]">
            <ClipboardPaste size={15} />
          </div>
          <div className="min-w-0 flex-1">
            <div className="text-[13px] font-semibold text-[var(--text-primary)]">Smart Paste</div>
            <div className="mono mt-0.5 text-[10px] font-semibold uppercase tracking-[1px] text-[var(--text-secondary)]">
              {modal.characterCount.toLocaleString()} chars · {modal.source}
            </div>
          </div>
          <button
            type="button"
            title="Close smart paste"
            data-smart-paste-action="close"
            onClick={closeSmartPaste}
            className="flex h-7 w-7 shrink-0 items-center justify-center rounded-[7px] border border-[var(--glass-border)] text-[var(--text-secondary)] hover:text-[var(--mode-accent)]"
          >
            <X size={13} />
          </button>
        </div>
        <div className="max-h-[120px] overflow-hidden rounded-[8px] border border-[var(--glass-border)] bg-[rgba(28,28,32,0.36)] px-3 py-2 text-[12px] font-semibold leading-[1.55] text-[var(--text-secondary)]">
          {modal.text.slice(0, 360)}
          {modal.text.length > 360 ? "..." : ""}
        </div>
        {smartPasteError && (
          <div
            data-smart-paste-error
            data-smart-paste-no-model-error={smartPasteError === SMART_PASTE_NO_MODEL_SUMMARY_ERROR}
            className="mt-3 rounded-[8px] border border-[rgba(217,144,58,0.28)] bg-[rgba(217,144,58,0.08)] px-3 py-2 text-[11.5px] font-semibold text-[var(--status-amber)]"
          >
            {smartPasteError}
          </div>
        )}
        <div className="mt-3 flex flex-wrap justify-end gap-2">
          <button
            type="button"
            data-smart-paste-action="paste-as-is"
            onClick={handleInsert}
            className="h-8 rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.12)] px-3 text-[11px] font-semibold text-[var(--mode-accent)]"
          >
            Paste as-is
          </button>
          <button
            type="button"
            data-smart-paste-action="attach-context"
            onClick={() => void attachSmartPasteAsContext()}
            className="h-8 rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.12)] px-3 text-[11px] font-semibold text-[var(--mode-accent)]"
          >
            Attach as context
          </button>
          <button
            type="button"
            data-smart-paste-action="summarize-first"
            disabled={summarizing}
            onClick={() => void handleSummarize()}
            className="h-8 rounded-[7px] border border-[rgba(201,168,76,0.34)] bg-[rgba(201,168,76,0.12)] px-3 text-[11px] font-semibold text-[var(--accent-gold)] disabled:cursor-wait disabled:opacity-60"
          >
            {summarizing ? "Summarizing" : "Summarize first"}
          </button>
        </div>
      </div>
    </div>
  );
}

function BubbleIcon({
  icon: Icon,
  title,
  className,
  ...buttonProps
}: { icon: LucideIcon; title: string } & ButtonHTMLAttributes<HTMLButtonElement>) {
  return (
    <button
      type="button"
      title={title}
      {...buttonProps}
      className={cn(
        "flex h-[28px] w-[24px] shrink-0 items-center justify-center rounded-full bg-transparent text-[var(--text-muted)]",
        className,
      )}
    >
      <Icon size={14} />
    </button>
  );
}

function ComposerToggle({
  icon: Icon,
  title,
  active,
  onClick,
  dataKey,
  placeholder = false,
  disabled = false,
}: {
  icon: LucideIcon;
  title: string;
  active: boolean;
  onClick: () => void;
  dataKey: "no-think" | "incognito";
  placeholder?: boolean;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      title={title}
      aria-pressed={active}
      data-composer-toggle={dataKey}
      data-active={active}
      data-placeholder={placeholder ? "true" : undefined}
      disabled={disabled}
      onClick={onClick}
      className={cn(
        "flex h-[28px] w-[28px] shrink-0 items-center justify-center rounded-full border transition",
        disabled && "cursor-not-allowed opacity-40",
        active
          ? "border-[rgba(var(--mode-accent-rgb),0.32)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)] shadow-[0_0_12px_rgba(var(--mode-accent-rgb),0.18)]"
          : "border-transparent bg-transparent text-[var(--text-muted)] hover:border-[var(--glass-border)] hover:text-[var(--text-primary)]",
      )}
    >
      <Icon size={14} />
    </button>
  );
}

function WorkspaceRootChip({ root }: { root: string | null }) {
  const pickWorkspaceRoot = useCodeModeStore((state) => state.pickWorkspaceRoot);
  const label = root ? rootLabel(root) : "select root";
  const handleClick = async () => {
    // Picking a folder makes it the active project root: the Project Root
    // panel and workspace tree follow this selection.
    const picked = await pickWorkspaceRoot().catch(() => null);
    if (picked) await openPanelDocked("projectRoot").catch(() => undefined);
  };
  return (
    <button
      type="button"
      data-workspace-root-chip="true"
      data-workspace-root={root ?? ""}
      title={root ?? "Select project root folder"}
      onClick={() => void handleClick()}
      className="mono flex shrink-0 items-center gap-1 rounded-[9px] border border-transparent bg-transparent px-1.5 py-1 text-[10.5px] text-[var(--accent-gold)] transition hover:bg-[rgba(201,168,76,0.09)] hover:shadow-[0_0_14px_rgba(201,168,76,0.12)]"
    >
      <Folder size={11} style={{ color: toneVar.gold }} />
      <span className="truncate" style={{ maxWidth: 112 }}>{label}</span>
    </button>
  );
}

// "Restore workspace to before this turn" — composes the Phase 1 per-file undo
// over every applied (ledger) diff correlated to this assistant turn. Only
// ledger-mode edits carry a turn id (accept_diff threads none), so the button
// appears only when this turn actually has undoable applied diffs.
function TurnRestoreButton({ turnId }: { turnId: string }) {
  const matchingCount = useCodeModeStore(
    (state) => state.appliedDiffs.filter((diff) => diff.turnId === turnId).length,
  );
  const restoreTurn = useCodeModeStore((state) => state.restoreTurn);
  const [busy, setBusy] = useState(false);
  if (matchingCount === 0) return null;
  const handleClick = async () => {
    setBusy(true);
    try {
      await restoreTurn(turnId);
    } finally {
      setBusy(false);
    }
  };
  return (
    <button
      type="button"
      data-turn-restore-button="true"
      data-turn-id={turnId}
      disabled={busy}
      title={`Restore workspace to before this turn (${matchingCount} ${matchingCount === 1 ? "edit" : "edits"})`}
      onClick={() => void handleClick()}
      className="mono flex h-6 items-center gap-1 rounded-[6px] px-1.5 text-[10px] text-[var(--text-secondary)] transition hover:text-[var(--status-amber)] disabled:cursor-not-allowed disabled:opacity-45"
    >
      <RotateCcw size={12} />
      <span>Restore ({matchingCount})</span>
    </button>
  );
}

function DiffReviewChip() {
  const pendingCount = useCodeModeStore((state) => state.pendingDiffs.length);
  const isStreaming = useChatHistoryStore((state) => state.isStreaming);
  // Applied counts churn per intermediate rewrite while a run is live; the
  // review chip only reports them once the turn settles into its summary.
  const appliedCount = useCodeModeStore((state) =>
    isStreaming ? 0 : state.appliedDiffs.length,
  );
  const requestLiveDiffFocus = useCodeModeStore((state) => state.requestLiveDiffFocus);
  if (pendingCount === 0 && appliedCount === 0) return null;
  const handleClick = async () => {
    // Surface the review surface: open the viewport and pull it onto Live
    // Diff (the panel honors the focus nonce even if it was already open).
    await openPanelDocked("viewport").catch(() => undefined);
    requestLiveDiffFocus();
  };
  return (
    <button
      type="button"
      data-diff-review-chip="true"
      data-pending-count={pendingCount}
      data-applied-count={appliedCount}
      title="Review pending and applied changes in Live Diff"
      onClick={() => void handleClick()}
      className="mono flex shrink-0 items-center gap-1 rounded-[9px] border border-transparent bg-transparent px-1.5 py-1 text-[10.5px] text-[var(--mode-accent)] transition hover:bg-[rgba(var(--mode-accent-rgb),0.09)] hover:shadow-[0_0_14px_rgba(231,229,224,0.12)]"
    >
      <Diff size={11} className="text-[var(--mode-accent)]" />
      {pendingCount > 0 && <span className="text-[var(--accent-gold)]">{pendingCount} pending</span>}
      {pendingCount > 0 && appliedCount > 0 && <span className="text-[var(--text-muted)]">·</span>}
      {appliedCount > 0 && <span className="text-[var(--status-green)]">{appliedCount} applied</span>}
    </button>
  );
}

function PermissionsChip() {
  const snapshot = useAutonomousModeStore((store) => store.snapshot);
  const load = useAutonomousModeStore((store) => store.load);
  const setMode = useAutonomousModeStore((store) => store.setMode);
  const setFafo = useAutonomousModeStore((store) => store.setFafo);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName)?.trim() || "The agent";
  const [isOpen, setIsOpen] = useState(false);
  const [confirmFafo, setConfirmFafo] = useState(false);
  const mode = deriveMode(snapshot);
  const menuRef = useDismissableMenu<HTMLDivElement>(isOpen, () => setIsOpen(false));

  useEffect(() => {
    void load();
  }, [load]);

  const options = [
    { mode: "ask", label: "Ask Permission", description: "prompt before each action", tone: "green" },
    { mode: "autonomous", label: "Autonomous", description: "pre-approved actions run", tone: "amber" },
    { mode: "fafo", label: "FAFO", description: "no prompts for ordinary actions", tone: "red" },
  ] as const;

  const choose = (next: PermissionMode) => {
    setIsOpen(false);
    if (next === "fafo") {
      // FAFO always requires the same explicit confirmation as Settings.
      if (mode !== "fafo") setConfirmFafo(true);
      return;
    }
    void setMode(next);
  };

  return (
    <div className="relative" ref={menuRef}>
      <button
        type="button"
        data-permissions-chip="true"
        data-permission-mode={mode}
        aria-expanded={isOpen}
        aria-haspopup="menu"
        title="Permission mode"
        onClick={() => setIsOpen((value) => !value)}
        className="mono flex shrink-0 items-center gap-1.5 rounded-[10px] border border-transparent bg-transparent px-2 py-1.5 text-[13px] text-[var(--text-primary)] transition hover:bg-[rgba(255,255,255,0.06)] hover:shadow-[0_0_14px_rgba(255,255,255,0.08)]"
      >
        <Shield size={14} className="text-[var(--text-secondary)]" />
        <span className="flex gap-1">
          <StatusDot tone="green" size={6} dim={mode !== "ask"} />
          <StatusDot tone="amber" size={6} dim={mode !== "autonomous"} />
          <StatusDot tone="red" size={6} dim={mode !== "fafo"} />
        </span>
      </button>
      {isOpen && (
        <div
          role="menu"
          className="absolute bottom-[calc(100%+8px)] left-0 z-50 w-[232px] overflow-hidden rounded-[14px] border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48)] backdrop-blur-[28px]"
        >
          {options.map((option) => {
            const selected = option.mode === mode;
            return (
              <button
                type="button"
                key={option.mode}
                role="menuitemradio"
                aria-checked={selected}
                data-permission-option={option.mode}
                onClick={() => choose(option.mode)}
                className={cn(
                  "flex w-full items-center gap-3 rounded-[10px] px-3 py-2.5 text-left transition hover:bg-[rgba(255,255,255,0.04)]",
                  selected && "bg-[rgba(255,255,255,0.045)]",
                )}
              >
                <span
                  className="flex h-7 w-7 shrink-0 items-center justify-center rounded-[9px] border"
                  style={{
                    borderColor: toneAlpha(option.tone as Tone, selected ? 0.42 : 0.24),
                    background: toneAlpha(option.tone as Tone, selected ? 0.12 : 0.06),
                  }}
                >
                  <StatusDot tone={option.tone as Tone} size={7} />
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block text-[12px] font-extrabold text-[var(--text-primary)]">{option.label}</span>
                  <span className="mono mt-0.5 block truncate text-[9.5px] tracking-[0.6px] text-[var(--text-secondary)]">
                    {option.description}
                  </span>
                </span>
                {selected && <StatusDot tone={option.tone as Tone} size={6} />}
              </button>
            );
          })}
        </div>
      )}
      {confirmFafo && (
        <FafoConfirmModal
          agentName={agentName}
          onConfirm={() => {
            setConfirmFafo(false);
            void setFafo(true);
          }}
          onCancel={() => setConfirmFafo(false)}
        />
      )}
    </div>
  );
}

/// Close a floating menu/popover when the user clicks outside it or presses
/// Escape. The returned ref must wrap a container that includes BOTH the trigger
/// and the menu so toggling the trigger is treated as "inside". `ignoreSelector`
/// lets an external trigger (rendered outside the ref) be excluded from the
/// outside-click test. Deliberately NOT used for permission allow/deny prompts
/// or the FAFO confirmation, which must only close via an explicit choice.
function useDismissableMenu<T extends HTMLElement>(
  isOpen: boolean,
  onClose: () => void,
  ignoreSelector?: string,
) {
  const ref = useRef<T | null>(null);
  useEffect(() => {
    if (!isOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as HTMLElement | null;
      if (!target) return;
      if (ignoreSelector && target.closest(ignoreSelector)) return;
      const node = ref.current;
      if (node && !node.contains(target)) onClose();
    };
    const onKey = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKey);
    };
  }, [isOpen, onClose, ignoreSelector]);
  return ref;
}

function ModePicker({ mode = "code", onModeChange }: { mode?: ChatMode; onModeChange?: (mode: ChatMode) => void }) {
  const [isOpen, setIsOpen] = useState(false);
  const menuRef = useDismissableMenu<HTMLDivElement>(isOpen, () => setIsOpen(false));
  const options = (["caveman", "agentic", "code"] as const).map((optionMode) => ({
    mode: optionMode,
    icon: modeIcons[optionMode],
    ...modeTheme[optionMode],
  }));
  const activeTheme = modeTheme[mode];
  const Icon = modeIcons[mode];
  const selectMode = (nextMode: ChatMode) => {
    onModeChange?.(nextMode);
    setIsOpen(false);
  };

  return (
    <div className="relative" ref={menuRef}>
      <button
        data-mode-picker="true"
        data-current-mode={mode}
        type="button"
        aria-expanded={isOpen}
        aria-haspopup="menu"
        onClick={() => setIsOpen((value) => !value)}
        className="flex w-max max-w-none items-center gap-1.5 rounded-[var(--r-md)] border px-2 py-1.5 text-left transition"
        style={{
          borderColor: toneAlpha(activeTheme.tone, 0.34),
          background: toneAlpha(activeTheme.tone, 0.1),
          color: toneVar[activeTheme.tone],
        }}
      >
        <Icon size={13} />
        <span className="whitespace-nowrap text-[var(--font-ui)] font-semibold">{activeTheme.label}</span>
        <ChevronDown size={10} className={cn("transition-transform", isOpen && "rotate-180")} />
      </button>
      <AnimatePresence>
        {isOpen && (
          <PopMotion className="absolute bottom-[calc(100%+8px)] right-0 z-50">
            <Menu role="menu" className="w-[258px] overflow-hidden p-1.5">
              {options.map((option) => {
                const OptionIcon = option.icon;
                const selected = option.mode === mode;
                return (
                  <button
                    type="button"
                    key={option.mode}
                    data-mode-option={option.mode}
                    role="menuitemradio"
                    aria-checked={selected}
                    onClick={() => selectMode(option.mode)}
                    className={cn(
                      "flex w-full items-center gap-3 rounded-[var(--r-sm)] px-3 py-2.5 text-left transition hover:bg-[rgba(255,255,255,0.04)]",
                      selected && "bg-[rgba(255,255,255,0.045)]",
                    )}
                  >
                    <span
                      className="flex h-8 w-8 shrink-0 items-center justify-center rounded-[var(--r-sm)] border"
                      style={{
                        borderColor: toneAlpha(option.tone, selected ? 0.42 : 0.24),
                        background: toneAlpha(option.tone, selected ? 0.12 : 0.06),
                        color: toneVar[option.tone],
                      }}
                    >
                      <OptionIcon size={14} />
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="block text-[var(--font-ui)] font-semibold text-[var(--text-primary)]">{option.label}</span>
                      <span className="mt-0.5 block text-[var(--font-label)] leading-[1.35] text-[var(--text-secondary)]">
                        {option.description}
                      </span>
                    </span>
                    {selected && <StatusDot tone={option.tone} size={6} />}
                  </button>
                );
              })}
            </Menu>
          </PopMotion>
        )}
      </AnimatePresence>
    </div>
  );
}

// Shared composer reasoning control for one agent role. The options come from
// the per-model catalog (lib/reasoningEfforts.ts): each model exposes exactly
// the efforts its provider documents, and models with no reasoning control
// render nothing. The selection persists into the role's own preference
// (cavemanReasoningEffort / subagentReasoningEffort), which the backend stamps
// onto requests for that role and clamps per model at send time.
function ReasoningEffortControl({
  role,
  route,
  providerId,
  modelId,
}: {
  role: "caveman" | "subagent";
  route: string;
  providerId: string;
  modelId: string;
}) {
  const [isOpen, setIsOpen] = useState(false);
  const menuRef = useDismissableMenu<HTMLDivElement>(isOpen, () => setIsOpen(false));
  const preferences = usePreferencesStore((store) => store.preferences);
  const updatePreferences = usePreferencesStore((store) => store.updatePreferences);

  const efforts = reasoningEffortsForRoute(route, providerId, modelId);
  if (efforts.length === 0) return null;

  const stored = role === "subagent" ? preferences?.subagentReasoningEffort : preferences?.cavemanReasoningEffort;
  const effort = displayReasoningEffort(efforts, stored, modelId);
  const setEffort = (value: ReasoningEffort) => {
    setIsOpen(false);
    void updatePreferences(
      role === "subagent" ? { subagentReasoningEffort: value } : { cavemanReasoningEffort: value },
    ).catch(() => undefined);
  };
  const activeLabel = REASONING_EFFORT_LABELS[effort];

  return (
    <div className="relative" ref={menuRef}>
      <button
        type="button"
        data-composer-reasoning-picker={role}
        data-composer-reasoning-effort={effort}
        aria-expanded={isOpen}
        aria-haspopup="menu"
        onClick={() => setIsOpen((open) => !open)}
        title={`Reasoning effort — ${activeLabel}`}
        className="flex h-7 items-center gap-1.5 rounded-[8px] border border-transparent bg-transparent px-2 transition hover:bg-[rgba(var(--mode-accent-rgb),0.09)] hover:shadow-[0_0_14px_rgba(var(--mode-accent-rgb),0.14)]"
      >
        <Brain size={12} className="shrink-0 text-[var(--text-secondary)]" />
        <span className="mono text-[10.5px] font-semibold text-[var(--text-secondary)]">{activeLabel}</span>
      </button>
      <AnimatePresence>
        {isOpen && (
          <PopMotion className="absolute bottom-[calc(100%+8px)] right-0 z-50">
            <div
              role="menu"
              className="w-[150px] rounded-[12px] border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[28px]"
            >
              <div className="mono px-2 py-1 text-[9px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                Reasoning
              </div>
              {efforts.map((value) => {
                const selected = value === effort;
                return (
                  <button
                    key={value}
                    type="button"
                    role="menuitemradio"
                    aria-checked={selected}
                    data-reasoning-option={value}
                    onClick={() => setEffort(value)}
                    className={cn(
                      "flex w-full items-center justify-between rounded-[8px] px-2.5 py-1.5 text-left text-[11px] font-semibold transition hover:bg-[rgba(255,255,255,0.04)]",
                      selected ? "text-[var(--mode-accent)]" : "text-[var(--text-secondary)]",
                    )}
                  >
                    {REASONING_EFFORT_LABELS[value]}
                    {selected && <StatusDot tone="green" size={5} />}
                  </button>
                );
              })}
            </div>
          </PopMotion>
        )}
      </AnimatePresence>
    </div>
  );
}

// Main-agent reasoning control next to the model picker.
function ReasoningPicker() {
  const status = useActiveModelStore((state) => state.status);
  if (!status?.loaded || !status.modelId) return null;
  return (
    <ReasoningEffortControl
      role="caveman"
      route={status.route ?? "local"}
      providerId={status.providerId ?? ""}
      modelId={status.modelId}
    />
  );
}

// Sub-agent model pill: appears left of the model picker whenever sub-agents
// run on their own model (mirrors the top-right role-aware indicator), with
// its own reasoning control when that route accepts reasoning effort.
function SubAgentModelPill() {
  const status = useActiveModelStore((state) => state.status);
  const subagentModelId = status?.subagentModelId ?? null;
  if (!subagentModelId) return null;
  const subagentRoute = status?.subagentRoute ?? "local";
  const subagentProviderId = status?.subagentProviderId ?? "";
  return (
    <>
      <div
        data-composer-subagent-model-id={subagentModelId}
        data-composer-subagent-model-route={subagentRoute}
        title={subagentModelId}
        className="flex h-7 max-w-[180px] items-center gap-1.5 rounded-[8px] border border-transparent bg-transparent px-2"
      >
        <GitFork size={12} className="shrink-0" style={{ color: "var(--status-green)" }} />
        <span className="mono shrink-0 text-[9.5px] font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">
          sub-agent
        </span>
        <span className="mono min-w-0 truncate text-[10.5px] font-semibold" style={{ color: "var(--status-green)" }}>
          {shortModelId(subagentModelId)}
        </span>
      </div>
      <ReasoningEffortControl
        role="subagent"
        route={subagentRoute}
        providerId={subagentProviderId}
        modelId={subagentModelId}
      />
    </>
  );
}

// Composer model picker: the active chat model (local sidecar or an activated
// frontier/subscription route) plus a popover to switch between local GGUF
// models and connected ChatGPT Subscription models. Selecting a subscription
// model sets the inference route so chat stops reporting "no model loaded".
function ModelPicker() {
  const [isOpen, setIsOpen] = useState(false);
  const menuRef = useDismissableMenu<HTMLDivElement>(isOpen, () => setIsOpen(false));
  useActiveModelPoller();

  const status = useActiveModelStore((state) => state.status);
  const refreshActive = useActiveModelStore((state) => state.refresh);

  const models = useModelControlStore((state) => state.state?.models) ?? [];
  const refreshModels = useModelControlStore((state) => state.refresh);
  const selectModel = useModelControlStore((state) => state.selectModel);
  const loadSelectedModel = useModelControlStore((state) => state.loadSelectedModel);
  const updateProfile = useModelControlStore((state) => state.updateProfile);

  const subStatus = useSubscriptionStore((state) => state.status);
  const subModels = useSubscriptionStore((state) => state.models);
  const xaiSubModels = useSubscriptionStore((state) => state.modelsByProvider.xai ?? EMPTY_SUBSCRIPTION_MODELS);
  const xaiSubStatus = useSubscriptionStore((state) => state.statusesByProvider.xai ?? null);
  const refreshSub = useSubscriptionStore((state) => state.refresh);
  const refreshSubModels = useSubscriptionStore((state) => state.refreshModels);

  const frontierProviders = useFrontierStore((state) => state.providers);
  const refreshFrontier = useFrontierStore((state) => state.refresh);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName?.trim() || "Caveman");

  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // When set, the picker shows the main/sub/both role choice for this local
  // model before loading it (parity with the Model Control Center).
  const [roleChoiceFor, setRoleChoiceFor] = useState<string | null>(null);
  // Frontier role choice: { fmId, kind, providerId?, modelId, contextWindow }
  const [frontierRoleFor, setFrontierRoleFor] = useState<{
    fmId: string; kind: "api-key" | "subscription"; providerId: string; modelId: string; contextWindow: number; name: string;
  } | null>(null);

  const favoritesStore = useFavoritesStore();
  const { favorites, toggle: toggleFavorite } = favoritesStore;

  const localModels = models.filter((model) => !model.isMmproj).sort((a, b) => {
    const af = favorites.has(a.id) ? 0 : 1;
    const bf = favorites.has(b.id) ? 0 : 1;
    return af - bf;
  });
  const sortedSubModels = [...subModels].sort((a, b) => {
    const af = favorites.has(`sub:${a.id}`) ? 0 : 1;
    const bf = favorites.has(`sub:${b.id}`) ? 0 : 1;
    return af - bf;
  });
  const subscriptionConnected = Boolean(subStatus?.connected);
  const xaiSubscriptionConnected = Boolean(xaiSubStatus?.connected);

  // API-key frontier models (connected providers, excluding chatgpt which uses subscription).
  const apiFrontierModels = frontierProviders.flatMap((p) =>
    p.connected && p.id !== "chatgpt"
      ? p.models.map((m) => ({
          fmId: `frontier:${p.id}:${m.id}`,
          id: m.id,
          name: m.name,
          providerId: p.id,
          providerLabel: p.label,
          contextWindow: m.contextWindow,
        }))
      : []
  );
  // The composer pill reports the main-agent (caveman) model only: a model
  // loaded exclusively for sub-agents leaves it in the idle state.
  const activeId = status?.modelId ?? "";
  const loaded = Boolean(status?.loaded) && activeId.length > 0;
  const activeRoute = status?.route ?? "local";
  const label = loaded ? shortModelId(activeId) : "No model";
  const tone = loaded ? "var(--status-green)" : "var(--text-muted)";
  // Prefix the pill with the agent's name when the model is caveman-exclusive
  // (same rule as the top-right role-aware indicator).
  const mainExclusive =
    loaded && (status?.modelRole === "caveman" || Boolean(status?.subagentModelId));

  const toggle = () => {
    const next = !isOpen;
    setIsOpen(next);
    setRoleChoiceFor(null);
    setFrontierRoleFor(null);
    if (next) {
      setError(null);
      if (models.length === 0) void refreshModels(false).catch(() => undefined);
      void refreshSub();
      void refreshSubModels();
      void refreshSub({ providerId: "xai" });
      void refreshSubModels({ providerId: "xai" });
      void refreshActive();
      void refreshFrontier();
    }
  };

  const loadLocalWithRole = async (id: string, role: "caveman" | "subagent" | "both") => {
    setBusy(id);
    setError(null);
    setRoleChoiceFor(null);
    try {
      await selectModel(id);
      // Persist the chosen role into the profile before launching, same as the MCC.
      updateProfile({ role });
      await loadSelectedModel();
      await refreshActive();
      setIsOpen(false);
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : "Failed to load model.");
    } finally {
      setBusy(null);
    }
  };

  const selectSubscription = (providerId: string, id: string, label: string, contextWindow: number) => {
    setFrontierRoleFor({ fmId: `sub:${providerId}:${id}`, kind: "subscription", providerId, modelId: id, contextWindow, name: label });
    setRoleChoiceFor(null);
  };

  const activateFrontierWithRole = async (role: "caveman" | "subagent" | "both") => {
    if (!frontierRoleFor) return;
    const frf = frontierRoleFor;
    setFrontierRoleFor(null);
    setBusy(frf.fmId);
    setError(null);
    try {
      if (frf.kind === "subscription") {
        await inferenceActivateSubscriptionModel(frf.modelId, role, frf.providerId);
      } else {
        await inferenceActivateFrontierModel(frf.providerId, frf.modelId, frf.contextWindow, role);
      }
      await refreshActive();
      setIsOpen(false);
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : "Failed to activate model.");
    } finally {
      setBusy(null);
    }
  };

  return (
    <div className="relative" ref={menuRef}>
      <button
        type="button"
        data-model-picker="true"
        data-active-model-id={activeId}
        data-active-model-route={activeRoute}
        aria-expanded={isOpen}
        aria-haspopup="menu"
        onClick={toggle}
        title={loaded ? activeId : "No model loaded — pick one"}
        className="flex h-7 max-w-[180px] items-center gap-1.5 rounded-[8px] border border-transparent bg-transparent px-2 transition hover:bg-[rgba(var(--mode-accent-rgb),0.09)] hover:shadow-[0_0_14px_rgba(var(--mode-accent-rgb),0.14)]"
      >
        <Cpu size={12} className="shrink-0" style={{ color: tone }} />
        {mainExclusive && (
          <span className="mono shrink-0 text-[9.5px] font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">
            {agentName}
          </span>
        )}
        <span className="mono min-w-0 truncate text-[10.5px] font-semibold" style={{ color: tone }}>
          {label}
        </span>
      </button>
      <AnimatePresence>
        {isOpen && (
          <PopMotion className="absolute bottom-[calc(100%+8px)] left-0 z-50">
            <div
              role="menu"
              className="max-h-[360px] w-[280px] overflow-auto rounded-[14px] border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[28px]"
            >
          {error && <div className="px-3 py-2 text-[10.5px] font-semibold text-[var(--status-red)]">{error}</div>}

          {roleChoiceFor && (
            <div className="p-1.5">
              <button
                type="button"
                onClick={() => setRoleChoiceFor(null)}
                className="mono mb-1 flex items-center gap-1 px-2 py-1 text-[9px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
              >
                ‹ Load for…
              </button>
              <div className="mono truncate px-2 pb-2 text-[10.5px] text-[var(--text-secondary)]">
                {localModels.find((m) => m.id === roleChoiceFor)?.name ?? roleChoiceFor}
              </div>
              {[
                { value: "both" as const, label: "Both", desc: "Main chat + sub-agents share this model." },
                { value: "caveman" as const, label: agentName, desc: "Main chat model only." },
                { value: "subagent" as const, label: "Sub-agent", desc: "Reserved for spawned sub-agent work." },
              ].map((opt) => (
                <button
                  key={opt.value}
                  type="button"
                  disabled={Boolean(busy)}
                  onClick={() => void loadLocalWithRole(roleChoiceFor, opt.value)}
                  className="mb-1 w-full rounded-[10px] px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50"
                >
                  <div className="flex items-center gap-2">
                    <span className="text-[11px] font-semibold text-[var(--text-primary)]">{opt.label}</span>
                    {busy === roleChoiceFor && <span className="mono text-[9px] text-[var(--text-muted)]">loading…</span>}
                  </div>
                  <div className="mono mt-0.5 text-[9.5px] text-[var(--text-muted)]">{opt.desc}</div>
                </button>
              ))}
            </div>
          )}

          {frontierRoleFor && (
            <div className="p-1.5">
              <button
                type="button"
                onClick={() => setFrontierRoleFor(null)}
                className="mono mb-1 flex items-center gap-1 px-2 py-1 text-[9px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
              >
                ‹ Activate for…
              </button>
              <div className="mono truncate px-2 pb-2 text-[10.5px] text-[var(--text-secondary)]">
                {frontierRoleFor.name}
              </div>
              {[
                { value: "both" as const, label: "Both", desc: "Main chat + sub-agents share this model." },
                { value: "caveman" as const, label: agentName, desc: "Main chat model only." },
                { value: "subagent" as const, label: "Sub-agent", desc: "Reserved for spawned sub-agent work." },
              ].map((opt) => (
                <button
                  key={opt.value}
                  type="button"
                  disabled={Boolean(busy)}
                  onClick={() => void activateFrontierWithRole(opt.value)}
                  className="mb-1 w-full rounded-[10px] px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50"
                >
                  <div className="flex items-center gap-2">
                    <span className="text-[11px] font-semibold text-[var(--text-primary)]">{opt.label}</span>
                    {busy === frontierRoleFor.fmId && <span className="mono text-[9px] text-[var(--text-muted)]">activating…</span>}
                  </div>
                  <div className="mono mt-0.5 text-[9.5px] text-[var(--text-muted)]">{opt.desc}</div>
                </button>
              ))}
            </div>
          )}

          {!roleChoiceFor && !frontierRoleFor && (<>
          <div className="mono px-3 pb-1 pt-2 text-[9px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
            Local Models
          </div>
          {localModels.length === 0 ? (
            <div className="px-3 pb-2 text-[10.5px] text-[var(--text-muted)]">No local GGUF models found.</div>
          ) : (
            localModels.map((model) => {
              const selected = activeRoute === "local" && loaded && activeId.replace(/\\/g, "/") === model.id.replace(/\\/g, "/");
              const isBusy = busy === model.id;
              const isFav = favorites.has(model.id);
              return (
                <div key={model.id} className="group relative flex items-center">
                  <button
                    type="button"
                    data-model-picker-local={model.id}
                    role="menuitemradio"
                    aria-checked={selected}
                    disabled={Boolean(busy)}
                    onClick={() => setRoleChoiceFor(model.id)}
                    className={cn(
                      "flex min-w-0 flex-1 items-center gap-2 rounded-[10px] px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                      selected && "bg-[rgba(255,255,255,0.045)]",
                    )}
                  >
                    <Cpu size={13} className="shrink-0" style={{ color: toneVar.gold }} />
                    <span className="mono min-w-0 flex-1 truncate text-[11px] font-semibold text-[var(--text-primary)]">{model.name}</span>
                    {isBusy ? (
                      <span className="mono text-[9px] text-[var(--text-muted)]">loading…</span>
                    ) : (
                      selected && <StatusDot tone="green" size={6} />
                    )}
                  </button>
                  <button
                    type="button"
                    onClick={(e) => { e.stopPropagation(); toggleFavorite(model.id); }}
                    className={cn(
                      "absolute right-2 flex h-5 w-5 shrink-0 items-center justify-center rounded-[5px] transition",
                      isFav ? "opacity-100" : "opacity-0 group-hover:opacity-60 hover:!opacity-100",
                    )}
                    title={isFav ? "Remove from favorites" : "Add to favorites"}
                  >
                    <Star size={11} fill={isFav ? "var(--accent-gold)" : "none"} stroke={isFav ? "var(--accent-gold)" : "var(--text-muted)"} />
                  </button>
                </div>
              );
            })
          )}

          {subscriptionConnected && (
            <>
              <div className="mono px-3 pb-1 pt-3 text-[9px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                ChatGPT Subscription
              </div>
              {subModels.length === 0 ? (
                <div className="px-3 pb-2 text-[10.5px] text-[var(--text-muted)]">No subscription models available.</div>
              ) : (
                sortedSubModels.map((model) => {
                  const selected = activeRoute === "subscription" && status?.providerId === "chatgpt" && loaded && activeId === model.id;
                  const isBusy = busy === `sub:chatgpt:${model.id}`;
                  const isFav = favorites.has(`sub:${model.id}`);
                  return (
                    <div key={model.id} className="group relative flex items-center">
                      <button
                        type="button"
                        data-model-picker-subscription={model.id}
                        role="menuitemradio"
                        aria-checked={selected}
                        disabled={Boolean(busy)}
                        onClick={() => selectSubscription("chatgpt", model.id, model.label, model.context_window ?? 128000)}
                        className={cn(
                          "flex min-w-0 flex-1 items-center gap-2 rounded-[10px] px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                          selected && "bg-[rgba(255,255,255,0.045)]",
                        )}
                      >
                        <MessageCircle size={13} className="shrink-0" style={{ color: toneVar.accent }} />
                        <span className="mono min-w-0 flex-1 truncate text-[11px] font-semibold text-[var(--text-primary)]">{model.label}</span>
                        {isBusy ? (
                          <span className="mono text-[9px] text-[var(--text-muted)]">activating…</span>
                        ) : (
                          selected && <StatusDot tone="accent" size={6} />
                        )}
                      </button>
                      <button
                        type="button"
                        onClick={(e) => { e.stopPropagation(); toggleFavorite(`sub:${model.id}`); }}
                        className={cn(
                          "absolute right-2 flex h-5 w-5 shrink-0 items-center justify-center rounded-[5px] transition",
                          isFav ? "opacity-100" : "opacity-0 group-hover:opacity-60 hover:!opacity-100",
                        )}
                        title={isFav ? "Remove from favorites" : "Add to favorites"}
                      >
                        <Star size={11} fill={isFav ? "var(--accent-gold)" : "none"} stroke={isFav ? "var(--accent-gold)" : "var(--text-muted)"} />
                      </button>
                    </div>
                  );
                })
              )}
            </>
          )}
          {xaiSubscriptionConnected && xaiSubModels.length > 0 && (
            <>
              <div className="mono px-3 pb-1 pt-3 text-[9px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                Grok Subscription
              </div>
              {xaiSubModels.map((model) => {
                const selected = activeRoute === "subscription" && status?.providerId === "xai" && loaded && activeId === model.id;
                const isBusy = busy === `sub:xai:${model.id}`;
                return (
                  <button
                    key={`xai:${model.id}`}
                    type="button"
                    data-model-picker-subscription={model.id}
                    role="menuitemradio"
                    aria-checked={selected}
                    disabled={Boolean(busy)}
                    onClick={() => selectSubscription("xai", model.id, model.label, model.context_window ?? 128000)}
                    className={cn(
                      "mb-0.5 w-full rounded-[10px] px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                      selected && "bg-[rgba(255,255,255,0.045)]",
                    )}
                  >
                    <div className="flex items-center gap-2">
                      <MessageCircle size={13} className="shrink-0" style={{ color: toneVar.gold }} />
                      <span className="mono min-w-0 flex-1 truncate text-[11px] font-semibold text-[var(--text-primary)]">{model.label}</span>
                      {isBusy ? <span className="mono text-[9px] text-[var(--text-muted)]">activating...</span> : selected && <StatusDot tone="gold" size={6} />}
                    </div>
                  </button>
                );
              })}
            </>
          )}
          {apiFrontierModels.length > 0 && (
            <>
              <div className="mono px-3 pb-1 pt-3 text-[9px] font-semibold uppercase tracking-[1.2px] text-[var(--mode-accent)] opacity-80">
                Frontier API
              </div>
              {apiFrontierModels.map((model) => {
                const selected = activeRoute === "frontier" && loaded && activeId === model.id;
                const isBusy = busy === model.fmId;
                return (
                  <button
                    key={model.fmId}
                    type="button"
                    data-model-picker-frontier={model.fmId}
                    role="menuitemradio"
                    aria-checked={selected}
                    disabled={Boolean(busy)}
                    onClick={() => setFrontierRoleFor({ fmId: model.fmId, kind: "api-key", providerId: model.providerId, modelId: model.id, contextWindow: model.contextWindow, name: model.name })}
                    className={cn(
                      "mb-0.5 w-full rounded-[10px] px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                      selected && "bg-[rgba(255,255,255,0.045)]",
                    )}
                  >
                    <div className="flex items-center gap-2">
                      <Sparkles size={13} className="shrink-0" style={{ color: toneVar.accent }} />
                      <span className="mono min-w-0 flex-1 truncate text-[11px] font-semibold text-[var(--text-primary)]">{model.name}</span>
                      {isBusy ? (
                        <span className="mono text-[9px] text-[var(--text-muted)]">activating…</span>
                      ) : (
                        selected && <StatusDot tone="accent" size={6} />
                      )}
                    </div>
                    <div className="mono text-[9.5px] text-[var(--text-muted)]">{model.providerLabel}</div>
                  </button>
                );
              })}
            </>
          )}
          </>)}
            </div>
          </PopMotion>
        )}
      </AnimatePresence>
    </div>
  );
}

function ContextRing({ active = false, onClick }: { active?: boolean; onClick?: () => void }) {
  const [tokenData, setTokenData] = useState<TokenCountPayload | null>(null);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;

    void inferenceGetStatus()
      .then((status) => {
        if (cancelled || status.contextMax <= 0) return;
        setTokenData({
          current: status.cumulativeInferredTokens ?? 0,
          max: status.contextMax,
          context_size: status.contextUsed,
          frontier_cost_usd: status.frontierCostUsd ?? 0,
        });
      })
      .catch(() => undefined);

    void listenTokenCount((payload) => {
      if (!cancelled) setTokenData(payload);
    })
      .then((nextUnlisten) => {
        if (cancelled) nextUnlisten();
        else unlisten = nextUnlisten;
      })
      .catch(() => undefined);

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  const metrics = contextRingMetrics(Number(tokenData?.context_size ?? 0), Number(tokenData?.max ?? 0));

  return (
    <button
      type="button"
      title="Current context usage, cost, and session tokens"
      aria-expanded={active}
      data-compact-behavior-target="true"
      data-context-ring="true"
      onClick={onClick}
      className={cn(
        "relative flex h-[30px] w-[30px] items-center justify-center rounded-full transition hover:bg-[rgba(61,186,110,0.09)] hover:shadow-[0_0_14px_rgba(61,186,110,0.14)]",
        active && "bg-[rgba(61,186,110,0.07)] shadow-[0_0_14px_rgba(61,186,110,0.16)]",
      )}
    >
      <svg width="24" height="24" viewBox="0 0 24 24" aria-hidden>
        <circle cx="12" cy="12" r="10.75" fill="none" stroke="rgba(255,255,255,0.08)" strokeWidth="2.5" />
        <circle
          cx="12"
          cy="12"
          r="10.75"
          fill="none"
          stroke="var(--status-green)"
          strokeWidth="2.5"
          strokeDasharray={metrics.strokeDasharray}
          strokeDashoffset={metrics.strokeDashoffset}
          strokeLinecap="round"
          transform="rotate(-90 12 12)"
        />
        <text x="50%" y="50%" textAnchor="middle" dominantBaseline="central" fill="var(--status-green)" fontSize="8" fontFamily="JetBrains Mono" fontWeight="600">
          {metrics.label}
        </text>
      </svg>
    </button>
  );
}

function dashboardGreeting(date = new Date()) {
  const hour = date.getHours();
  if (hour < 5) return "Up late";
  if (hour < 12) return "Good morning";
  if (hour < 18) return "Good afternoon";
  return "Good evening";
}

function Dashboard() {
  const preferences = usePreferencesStore((store) => store.preferences);
  const tasks = useTaskBoardStore((store) => store.tasks);
  const isStreaming = useChatHistoryStore((store) => store.isStreaming);
  const refreshToken = useChatHistoryStore((store) => store.sessionListRefreshToken);
  const listSessions = useChatHistoryStore((store) => store.listSessions);
  const loadSessionById = useChatHistoryStore((store) => store.loadSessionById);
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);
  const userName = preferences?.userName?.trim() ?? "";
  const agentName = preferences?.agentName?.trim() || "Caveman";
  const queuedTaskCount = tasks.filter((task) => task.status === "queued").length;
  const taskClause =
    queuedTaskCount > 0 ? ` · ${queuedTaskCount} task${queuedTaskCount === 1 ? "" : "s"} queued` : "";
  const greeting = dashboardGreeting();
  const recentSession = sessions[0] ?? null;
  const topTasks = tasks.slice(0, 3);

  useEffect(() => {
    let cancelled = false;
    void listSessions().then((nextSessions) => {
      if (!cancelled) setSessions(nextSessions);
    });
    return () => {
      cancelled = true;
    };
  }, [listSessions, refreshToken]);

  return (
    <div
      className="contents"
      style={
        {
          "--text-muted": "var(--text-secondary)",
          "--dashboard-muted": "var(--text-secondary)",
        } as CSSProperties
      }
    >
      <TopStrip
        title={userName ? `${greeting}, ${userName}` : greeting}
        subtitle={`· ${agentName} is ${isStreaming ? "working" : "idle"}${taskClause}`}
      />
      <div className="absolute bottom-0 left-[60px] right-0 top-12 grid grid-cols-[1fr_360px] gap-6 overflow-hidden p-6">
        <div className="flex min-w-0 flex-col gap-4 overflow-auto pr-1">
          <section className="rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-4" data-dashboard-resume>
            <PanelHeader label="resume" right={<ActiveModelIndicator compact />} />
            {recentSession ? (
              <SessionCard session={recentSession} onLoad={() => void loadSessionById(recentSession.sessionId)} />
            ) : (
              <div className="mono rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[rgba(28,28,32,0.28)] px-3 py-5 text-center text-[var(--font-ui)] text-[var(--text-muted)]">
                No saved sessions
              </div>
            )}
            <div className="mt-3 flex items-center justify-between rounded-[var(--r-sm)] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.28)] px-3 py-2">
              <span className="text-[var(--font-ui)] font-semibold text-[var(--text-primary)]">Model status</span>
              <ActiveModelIndicator compact />
            </div>
          </section>
          <section className="rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-4" data-dashboard-task-preview>
            <PanelHeader label="top tasks" right={<span className="mono text-[var(--font-label)] text-[var(--text-muted)]">{tasks.length} total</span>} />
            <div className="flex flex-col gap-2">
              {topTasks.length > 0 ? (
                topTasks.map((task) => {
                  const meta = taskStatusMeta[task.status];
                  return (
                    <div key={task.taskId} className="rounded-[var(--r-sm)] border border-[var(--glass-border)] bg-[rgba(28,28,32,0.34)] px-3 py-2">
                      <div className="flex items-center gap-2">
                        <span className="h-1.5 w-1.5 rounded-full" style={{ background: toneVar[meta.tone] }} />
                        <span className="min-w-0 flex-1 truncate text-[var(--font-ui)] font-semibold text-[var(--text-primary)]">{task.description}</span>
                        <span className="mono text-[var(--font-label)] uppercase tracking-[0.6px]" style={{ color: toneVar[meta.tone] }}>{meta.label}</span>
                      </div>
                    </div>
                  );
                })
              ) : (
                <div className="rounded-[var(--r-sm)] border border-dashed border-[var(--glass-border)] px-3 py-4 text-[var(--font-ui)] text-[var(--text-muted)]">
                  No active task rows yet
                </div>
              )}
            </div>
            <div data-placeholder="true" className="mono mt-3 rounded-[var(--r-sm)] border border-dashed border-[var(--glass-border-hi)] px-3 py-3 text-center text-[var(--font-label)] uppercase tracking-[0.8px] text-[var(--status-amber)]">
              Active tasks render here · PLACEHOLDER
            </div>
          </section>
        </div>
        <div className="ml-[-4px] flex min-w-0 flex-col gap-5 overflow-hidden border-l border-[var(--glass-border)] pl-6">
          <SubAgentLanePanel />
          <LivePulsePanel />
          <RecentSessions />
        </div>
      </div>
    </div>
  );
}

function SmallButton({
  children,
  tone,
  filled,
  onClick,
}: {
  children: ReactNode;
  tone: Tone;
  filled?: boolean;
  onClick?: () => void;
}) {
  return (
    <Button onClick={onClick} tone={tone} variant={filled ? "primary" : "ghost"}>
      {children}
    </Button>
  );
}

function RecentSessions() {
  const refreshToken = useChatHistoryStore((state) => state.sessionListRefreshToken);
  const listSessions = useChatHistoryStore((state) => state.listSessions);
  const loadSessionById = useChatHistoryStore((state) => state.loadSessionById);
  const setOpenDrawer = useSessionUiStore((state) => state.setOpenDrawer);
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);

  useEffect(() => {
    let cancelled = false;
    void listSessions().then((nextSessions) => {
      if (!cancelled) setSessions(nextSessions.slice(0, 3));
    });
    return () => {
      cancelled = true;
    };
  }, [listSessions, refreshToken]);

  return (
    <PanelBlock label="recent sessions" right="View all ->" onRightClick={() => setOpenDrawer("chat")}>
      {sessions.map((session) => (
        <SessionCard
          key={session.sessionId}
          session={session}
          compact
          showPreview={false}
          onLoad={() => void loadSessionById(session.sessionId)}
        />
      ))}
      {sessions.length === 0 && (
        <div className="mono rounded-lg border border-[var(--glass-border)] bg-[rgba(28,28,32,0.24)] px-3 py-4 text-center text-[10.5px] tracking-[0.6px] text-[var(--text-muted)]">
          No saved sessions
        </div>
      )}
    </PanelBlock>
  );
}

function PanelBlock({
  label,
  children,
  pulse,
  right,
  onRightClick,
}: {
  label: string;
  children: ReactNode;
  pulse?: boolean;
  right?: string;
  onRightClick?: () => void;
}) {
  const headerRight = (
    <>
      {pulse && <StatusDot tone="blue" pulse size={5} />}
      {right &&
        (onRightClick ? (
          <button
            type="button"
            onClick={onRightClick}
            className="mono text-[10px] text-[var(--text-muted)] transition hover:text-[var(--mode-accent)]"
          >
            {right}
          </button>
        ) : (
          <span className="mono text-[10px] text-[var(--text-muted)]">{right}</span>
        ))}
    </>
  );
  return (
    <section>
      <PanelHeader label={label} right={headerRight} />
      <div className="flex flex-col gap-2">{children}</div>
    </section>
  );
}

function ModelCenter() {
  return (
    <ModelControlCenter />
  );
}

function SessionsView({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
  const activeSessionId = useChatHistoryStore((state) => state.sessionId);
  const refreshToken = useChatHistoryStore((state) => state.sessionListRefreshToken);
  const createNewSession = useChatHistoryStore((state) => state.createNewSession);
  const loadSessionById = useChatHistoryStore((state) => state.loadSessionById);
  const deleteSessionById = useChatHistoryStore((state) => state.deleteSessionById);
  const deleteAllSessions = useChatHistoryStore((state) => state.deleteAllSessions);
  const listSessions = useChatHistoryStore((state) => state.listSessions);
  const trashedSessions = useSessionTrash().trashedSessions;
  const refreshTrash = useSessionTrash().refresh;
  const restoreTrash = useSessionTrash().restore;
  const permanentlyDeleteTrash = useSessionTrash().permanentlyDelete;
  const emptyTrash = useSessionTrash().emptyTrash;
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);
  const [query, setQuery] = useState("");
  const [trashOpen, setTrashOpen] = useState(false);

  const reloadSessions = async () => {
    setSessions(await listSessions());
  };

  useEffect(() => {
    let cancelled = false;
    void listSessions().then((nextSessions) => {
      if (!cancelled) setSessions(nextSessions);
    });
    return () => {
      cancelled = true;
    };
  }, [listSessions, refreshToken]);

  useEffect(() => {
    void refreshTrash().catch(() => undefined);
  }, [refreshTrash, refreshToken]);

  const filtered = filterSessions(sessions, query);
  const totalTokens = sessions.reduce((sum, session) => sum + session.tokenCount, 0);

  const handleDelete = async (session: SessionMetadata, event: MouseEvent<HTMLButtonElement>) => {
    event.stopPropagation();
    if (!window.confirm(`Delete session "${session.title}"?`)) return;
    await deleteSessionById(session.sessionId);
    await reloadSessions();
    await refreshTrash();
  };

  const handleDeleteAll = async () => {
    if (!sessions.length) return;
    if (!window.confirm(`Delete all ${sessions.length} sessions?`)) return;
    await deleteAllSessions();
    await reloadSessions();
    await refreshTrash();
  };

  const handleNewSession = async () => {
    await createNewSession();
    await reloadSessions();
    setActiveView("chat");
  };

  const handleLoadSession = async (sessionId: string) => {
    await loadSessionById(sessionId);
    setActiveView("chat");
  };

  const handleRestoreTrash = async (trashId: string) => {
    await restoreTrash(trashId);
    await reloadSessions();
  };

  const handlePermanentDeleteTrash = async (session: TrashSessionMetadata) => {
    if (!window.confirm(`Permanently delete "${session.title}"? This cannot be undone.`)) return;
    await permanentlyDeleteTrash(session.trashId);
  };

  const handleEmptyTrash = async () => {
    if (!trashedSessions.length) return;
    if (!window.confirm(`Permanently delete all ${trashedSessions.length} trashed sessions?`)) return;
    await emptyTrash();
  };

  return (
    <>
      <TopStrip
        title="Sessions"
        subtitle={`· ${sessions.length} sessions · ${formatSessionTokenCount(totalTokens)} tokens total`}
        right={
          <>
            <button
              onClick={handleDeleteAll}
              data-session-delete-all
              data-requires-confirmation="true"
              className="rounded-[7px] border border-[rgba(255,91,91,0.34)] px-3 py-1.5 text-[11px] font-semibold tracking-[0.2px] text-[var(--status-red)]"
            >
              Delete All
            </button>
            <SmallButton tone="accent" filled onClick={handleNewSession}>
              + New Session
            </SmallButton>
          </>
        }
      />
      <div className="absolute bottom-0 left-[60px] right-0 top-12 overflow-auto px-6 py-5" data-session-library>
        <div className="mb-[22px] flex items-center gap-3.5">
          <div className="flex h-[38px] w-80 items-center gap-2 rounded-[9px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.6)] px-3">
            <Search size={12} className="text-[var(--text-muted)]" />
            <input
              value={query}
              onChange={(event) => setQuery(event.currentTarget.value)}
              placeholder="Search sessions..."
              className="min-w-0 flex-1 border-0 bg-transparent text-[12px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </div>
          <div className="flex gap-1.5">
            <SessionFilterPill active>All</SessionFilterPill>
          </div>
          <div className="flex-1" />
          <div className="flex items-center gap-1.5">
            <span className="mono text-[10.5px] tracking-[0.4px] text-[var(--text-muted)]">SORT</span>
            <button className="flex items-center gap-1.5 rounded-[7px] border border-[var(--border)] bg-[rgba(22,22,25,0.6)] px-2.5 py-1.5 text-[11.5px] text-[var(--text-secondary)]">
              Recent <ChevronDown size={9} />
            </button>
          </div>
        </div>

        <section>
          <div className="mb-2.5 flex items-center gap-2">
            <SectionLabel>all sessions · {filtered.length}</SectionLabel>
            <div className="h-px flex-1 bg-[var(--glass-border)]" />
          </div>
          <div className="grid grid-cols-3 gap-2.5" data-session-list="library">
            {filtered.map((session) => (
              <SessionCard
                key={session.sessionId}
                session={session}
                active={session.sessionId === activeSessionId}
                onLoad={() => void handleLoadSession(session.sessionId)}
                onDelete={(event) => void handleDelete(session, event)}
              />
            ))}
          </div>
          {filtered.length === 0 && (
            <div className="mono rounded-[10px] border border-[var(--glass-border)] px-4 py-8 text-center text-[12px] tracking-[1px] text-[var(--text-secondary)]">
              No sessions found
            </div>
          )}
        </section>
        <SessionTrashSection
          open={trashOpen}
          trashedSessions={trashedSessions}
          onToggle={() => setTrashOpen((current) => !current)}
          onRestore={(trashId) => void handleRestoreTrash(trashId)}
          onPermanentDelete={(session) => void handlePermanentDeleteTrash(session)}
          onEmpty={() => void handleEmptyTrash()}
        />
      </div>
    </>
  );
}

function SessionFilterPill({ children, active }: { children: ReactNode; active?: boolean }) {
  return (
    <button
      className="mono rounded-[7px] border px-3 py-1.5 text-[10.5px] font-semibold tracking-[0.4px]"
      style={{
        borderColor: active ? toneVar.accent : toneAlpha("accent", 0.34),
        background: active ? "rgba(var(--mode-accent-rgb),0.13)" : "rgba(22,22,25,0.4)",
        color: active ? toneVar.accent : toneVar.accent,
      }}
    >
      {children}
    </button>
  );
}

function SessionTrashSection({
  open,
  trashedSessions,
  onToggle,
  onRestore,
  onPermanentDelete,
  onEmpty,
}: {
  open: boolean;
  trashedSessions: TrashSessionMetadata[];
  onToggle: () => void;
  onRestore: (trashId: string) => void;
  onPermanentDelete: (session: TrashSessionMetadata) => void;
  onEmpty: () => void;
}) {
  const totalBytes = trashedSessions.reduce((sum, session) => sum + session.sizeBytes, 0);

  return (
    <section
      className="mt-7"
      data-session-trash-section="true"
      data-collapsed={!open}
      data-trash-count={trashedSessions.length}
      data-trash-total-bytes={totalBytes}
    >
      <div className="mb-2.5 flex items-center gap-2">
        <button
          type="button"
          data-session-trash-toggle
          aria-expanded={open}
          onClick={onToggle}
          className="flex items-center gap-2 rounded-[7px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.35)] px-2.5 py-1.5 text-left"
        >
          <ChevronDown
            size={11}
            className={cn("text-[var(--text-muted)] transition-transform", !open && "-rotate-90")}
          />
          <SectionLabel>trash · {trashedSessions.length}</SectionLabel>
        </button>
        <div className="h-px flex-1 bg-[var(--glass-border)]" />
        <button
          type="button"
          data-empty-trash
          data-requires-confirmation="true"
          disabled={trashedSessions.length === 0}
          onClick={onEmpty}
          className="inline-flex h-8 items-center gap-1.5 rounded-[7px] border border-[rgba(255,91,91,0.32)] bg-[rgba(255,91,91,0.06)] px-2.5 text-[11px] font-semibold text-[var(--status-red)] disabled:cursor-not-allowed disabled:opacity-45"
        >
          <Trash2 size={12} /> Empty
        </button>
      </div>
      {open && (
        <div className="grid grid-cols-3 gap-2.5" data-session-trash-list="library">
          {trashedSessions.map((session) => (
            <SessionTrashCard
              key={session.trashId}
              session={session}
              onRestore={() => onRestore(session.trashId)}
              onPermanentDelete={() => onPermanentDelete(session)}
            />
          ))}
          {trashedSessions.length === 0 && (
            <div className="mono col-span-3 rounded-[10px] border border-[var(--glass-border)] px-4 py-7 text-center text-[12px] tracking-[1px] text-[var(--text-secondary)]">
              Trash is empty
            </div>
          )}
        </div>
      )}
    </section>
  );
}

function SessionTrashCard({
  session,
  onRestore,
  onPermanentDelete,
}: {
  session: TrashSessionMetadata;
  onRestore: () => void;
  onPermanentDelete: () => void;
}) {
  return (
    <article
      data-trash-session-card
      data-trash-id={session.trashId}
      data-session-id={session.sessionId}
      data-session-title={session.title}
      data-deleted-at={session.deletedAt}
      data-size-bytes={session.sizeBytes}
      data-approximate-size={session.approximateSize}
      className="flex min-h-[118px] flex-col gap-[7px] rounded-[11px] border border-[rgba(255,91,91,0.2)] bg-[rgba(54,20,24,0.22)] px-3.5 py-3"
    >
      <div className="flex items-center gap-2">
        <span className="mono text-[9px] font-semibold uppercase tracking-[0.7px] text-[var(--status-red)]">
          Trashed
        </span>
        <span className="mono rounded-[3px] border border-[rgba(255,91,91,0.22)] px-1.5 py-px text-[8.5px] tracking-[0.3px] text-[var(--text-muted)]">
          {session.approximateSize}
        </span>
        <span className="flex-1" />
        <span title={session.deletedAt} className="mono text-[9.5px] text-[var(--text-muted)]">
          {formatSessionTimestamp(session.deletedAt)}
        </span>
      </div>
      <div className="line-clamp-2 text-[13px] font-medium leading-[1.4] text-[var(--text-primary)]">{session.title}</div>
      <div className="mono line-clamp-2 text-[10px] leading-[1.45] tracking-[0.3px] text-[var(--text-muted)]">{session.preview}</div>
      <div className="mt-auto flex items-center gap-1.5">
        <button
          type="button"
          data-trash-restore
          onClick={onRestore}
          className="inline-flex h-7 items-center gap-1.5 rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.09)] px-2 text-[10.5px] font-semibold text-[var(--mode-accent)]"
        >
          <ArchiveRestore size={12} /> Restore
        </button>
        <span className="flex-1" />
        <button
          type="button"
          title="Permanently delete"
          data-trash-permanent-delete
          data-requires-confirmation="true"
          onClick={onPermanentDelete}
          className="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--status-red)] transition hover:bg-[rgba(255,91,91,0.12)]"
        >
          <Trash2 size={13} />
        </button>
      </div>
    </article>
  );
}

function workshopRelativeTime(value: string | null): string {
  if (!value) return "—";
  const target = new Date(value).getTime();
  if (Number.isNaN(target)) return value;
  const deltaMs = target - Date.now();
  if (deltaMs <= 0) return "due";
  const minutes = Math.round(deltaMs / 60_000);
  if (minutes < 60) return `in ${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 48) return `in ${hours}h ${minutes % 60}m`;
  return `in ${Math.floor(hours / 24)}d`;
}

function workshopPulseSchedule(pulse: PulseRecord): string {
  const start = `${String(pulse.startAtHour).padStart(2, "0")}:${String(pulse.startAtMinute).padStart(2, "0")}`;
  return `every ${pulse.intervalCount} ${pulse.intervalUnit} · ${start}`;
}

const skillOriginTone: Record<SkillSummary["origin"], Tone> = {
  user: "accent",
  generated: "blue",
  sandbox: "gold",
};

function WorkshopView() {
  const load = useWorkshopStore((state) => state.load);
  const lastError = useWorkshopStore((state) => state.lastError);
  const editorOpen = useWorkshopStore((state) => Boolean(state.editor));
  const [openDropdown, setOpenDropdown] = useState<string | null>(null);

  useEffect(() => {
    void load();
    ensurePulseSubscription();
  }, [load]);

  return (
    <>
      <TopStrip title="Cave Workshop" subtitle="identity · schedules · capabilities" />
      <div
        onMouseDown={(event) => {
          const target = event.target as HTMLElement;
          if (!target.closest("[data-dropdown]")) setOpenDropdown(null);
        }}
        className="absolute bottom-6 top-[60px] flex flex-col gap-[18px] overflow-auto pr-1 transition-[right] duration-300 ease-out"
        style={{ left: 92, right: editorOpen ? "calc(50% + 18px)" : 24 }}
      >
        {lastError && (
          <div className="rounded-[10px] border border-[rgba(255,91,91,0.35)] bg-[rgba(255,91,91,0.07)] px-3 py-2 text-[12px] text-[var(--status-red)]">
            {lastError}
          </div>
        )}
        <SoulsSection openDropdown={openDropdown} setOpenDropdown={setOpenDropdown} stacked={editorOpen} />
        <SectionDivider />
        <PulsesSection />
        <SectionDivider />
        <SkillsSection />
      </div>
      <SoulEditorPanel />
    </>
  );
}

function SectionDivider() {
  return <div className="my-0.5 h-px bg-[linear-gradient(90deg,transparent,var(--glass-border)_12%,var(--glass-border)_88%,transparent)]" />;
}

function WorkshopSectionHeader({
  icon: Icon,
  tone,
  title,
  count,
  subtitle,
  newLabel,
  onNew,
}: {
  icon: LucideIcon;
  tone: Tone;
  title: string;
  count: string;
  subtitle: string;
  newLabel?: string;
  onNew?: () => void;
}) {
  const color = toneVar[tone];

  return (
    <div className="mb-3 flex items-end gap-3.5">
      <div className="flex h-8 w-8 items-center justify-center rounded-[9px] border" style={{ borderColor: toneAlpha(tone, 0.25), background: toneAlpha(tone, 0.08), boxShadow: `0 0 14px ${color}22` }}>
        <Icon size={14} style={{ color }} />
      </div>
      <div className="flex-1">
        <div className="flex items-baseline gap-2.5">
          <span className="text-[16px] font-semibold tracking-[0.2px] text-[var(--text-primary)]">{title}</span>
          <span className="mono text-[11px] tracking-[0.4px]" style={{ color }}>
            {count}
          </span>
        </div>
        <div className="mono mt-0.5 text-[10.5px] tracking-[0.25px] text-[var(--text-muted)]">{subtitle}</div>
      </div>
      {newLabel && (
        <button onClick={onNew} className="flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-[11.5px] font-semibold tracking-[0.2px]" style={{ borderColor: toneAlpha(tone, 0.3), background: toneAlpha(tone, 0.06), color }}>
          <Plus size={11} strokeWidth={2.2} />
          {newLabel}
        </button>
      )}
    </div>
  );
}

function SoulsSection({
  openDropdown,
  setOpenDropdown,
  stacked,
}: {
  openDropdown: string | null;
  setOpenDropdown: (value: string | null) => void;
  stacked: boolean;
}) {
  const souls = useWorkshopStore((state) => state.souls);
  const loaded = useWorkshopStore((state) => state.loaded);
  const createSoul = useWorkshopStore((state) => state.createSoul);
  const [creating, setCreating] = useState(false);
  const [newName, setNewName] = useState("");
  const [newDescription, setNewDescription] = useState("");
  const [createBusy, setCreateBusy] = useState(false);

  async function submitCreate() {
    if (!newName.trim() || createBusy) return;
    setCreateBusy(true);
    try {
      const created = await createSoul(newName, newDescription.trim() || undefined);
      if (created) {
        setCreating(false);
        setNewName("");
        setNewDescription("");
      }
    } finally {
      setCreateBusy(false);
    }
  }

  return (
    <section>
      <WorkshopSectionHeader
        icon={FileText}
        tone="gold"
        title="Souls"
        count={`${souls.length} agents`}
        subtitle="identity · voice · scope"
        newLabel="New soul"
        onNew={() => setCreating((value) => !value)}
      />
      <div className="mb-2 flex justify-end">
        <ShowMeAroundButton
          source="t23b-soul-config"
          data-show-me-around-t23b
          className="border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(var(--mode-accent-rgb),0.07)] text-[var(--mode-accent)]"
        />
      </div>
      {creating && (
        <div className="mb-2.5 flex flex-col gap-2 rounded-[14px] border border-[rgba(201,168,76,0.3)] bg-[rgba(22,22,25,0.45)] px-4 py-3">
          <input
            value={newName}
            onChange={(event) => setNewName(event.target.value)}
            placeholder="soul name (becomes NAME.md in cavemen/)"
            className="rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-[12px] text-[var(--text-primary)] outline-none"
          />
          <input
            value={newDescription}
            onChange={(event) => setNewDescription(event.target.value)}
            placeholder="one-line description (optional)"
            className="rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-[12px] text-[var(--text-primary)] outline-none"
          />
          <div className="flex justify-end gap-2">
            <button onClick={() => setCreating(false)} className="rounded-lg border border-[var(--border)] bg-transparent px-3 py-1.5 text-[11.5px] text-[var(--text-secondary)]">Cancel</button>
            <button
              onClick={() => void submitCreate()}
              disabled={!newName.trim() || createBusy}
              className="rounded-lg border-0 bg-[var(--accent-gold)] px-3 py-1.5 text-[11.5px] font-semibold text-[var(--bg-base)] disabled:opacity-40"
            >
              Create soul
            </button>
          </div>
        </div>
      )}
      <div className="flex flex-col gap-2.5">
        {souls.map((soul) => (
          <SoulCard
            key={soul.id}
            soul={soul}
            openDropdown={openDropdown}
            setOpenDropdown={setOpenDropdown}
            stacked={stacked}
          />
        ))}
        {loaded && souls.length === 0 && (
          <div className="rounded-[14px] border border-dashed border-[var(--glass-border)] px-4 py-4 text-[12px] text-[var(--text-muted)]">
            No souls on disk yet — bootstrap seeds the defaults on next launch.
          </div>
        )}
      </div>
    </section>
  );
}

function SoulCard({
  soul,
  openDropdown,
  setOpenDropdown,
  stacked,
}: {
  soul: SoulView;
  openDropdown: string | null;
  setOpenDropdown: (value: string | null) => void;
  stacked: boolean;
}) {
  const editingThis = useWorkshopStore((state) => state.editor?.soulId === soul.id);
  const openEditor = useWorkshopStore((state) => state.openEditor);
  const setSoulTools = useWorkshopStore((state) => state.setSoulTools);
  const setSoulEnabled = useWorkshopStore((state) => state.setSoulEnabled);
  const dropdownOpen = openDropdown === `${soul.id}:tools`;
  const canToggle = !soul.canonical && !soul.structural;
  const description = soul.description.trim() || `${soul.promptFile} — no description in manifest yet.`;

  return (
    <div
      className="rounded-[14px] border px-4 py-3.5 backdrop-blur-[20px] transition"
      style={{
        background: soul.canonical ? "linear-gradient(180deg, rgba(201,168,76,0.055), rgba(22,22,25,0.45))" : "rgba(22,22,25,0.45)",
        borderColor: editingThis ? "rgba(201,168,76,0.44)" : soul.canonical ? "rgba(201,168,76,0.22)" : "var(--glass-border)",
        boxShadow: editingThis ? "0 0 0 1px rgba(201,168,76,0.13), 0 0 28px rgba(201,168,76,0.12)" : soul.canonical ? "0 0 22px rgba(201,168,76,0.06)" : "none",
        // The card's backdrop-blur creates a stacking context, so an open
        // dropdown would paint under the next sibling card. Lift the whole
        // card while its dropdown is open.
        position: "relative",
        zIndex: dropdownOpen ? 40 : undefined,
      }}
    >
      <div className="mb-2 flex items-center gap-2.5">
        <FileText size={13} style={{ color: soul.canonical ? toneVar.gold : soul.enabled ? "var(--text-secondary)" : "var(--text-muted)" }} />
        <span className="mono text-[13px] font-semibold text-[var(--text-primary)]">{soul.promptFile}</span>
        {soul.canonical && <Badge tone="gold">CANON</Badge>}
        {!soul.canonical && soul.structural && <Badge tone="blue">SYSTEM</Badge>}
        {!soul.promptExists && <Badge tone="gold">NO PROMPT FILE</Badge>}
        {soul.memoryAccess && (
          <span className="flex items-center gap-1">
            <Layers size={10} className="text-[var(--accent-blue)]" />
            <span className="mono text-[9.5px] font-semibold tracking-[0.4px] text-[var(--accent-blue)]">MEMORY</span>
          </span>
        )}
        <span className="flex-1" />
        <button
          onClick={() => {
            if (canToggle) void setSoulEnabled(soul.id, !soul.enabled);
          }}
          disabled={!canToggle}
          title={canToggle ? (soul.enabled ? "Disable for delegation" : "Enable for delegation") : "Always active"}
          className={cn("flex items-center gap-1.5 rounded-[7px] border-0 bg-transparent px-1", canToggle && "cursor-pointer")}
        >
          <StatusDot tone={soul.enabled ? "green" : "muted"} size={5} pulse={soul.enabled} />
          <span className="mono text-[9.5px] font-semibold tracking-[0.4px]" style={{ color: soul.enabled ? toneVar.green : toneVar.muted }}>
            {soul.enabled ? "ACTIVE" : "DISABLED"}
          </span>
        </button>
        <button onClick={() => void openEditor(soul.id)} className="ml-2.5 flex items-center gap-1 rounded-[7px] border-0 bg-[var(--accent-gold)] px-2.5 py-1.5 text-[11px] font-semibold text-[var(--bg-base)] shadow-[0_0_10px_rgba(201,168,76,0.25)]">
          <PenLine size={10} strokeWidth={2.2} />
          Edit
        </button>
      </div>
      <div className="mb-3 pl-[23px] text-[12px] leading-[1.55] text-[var(--text-secondary)]">{description}</div>
      <div className={cn("grid gap-2.5 pl-[23px] transition-[grid-template-columns] duration-300", stacked ? "grid-cols-1" : "grid-cols-2")}>
        {soul.canonical ? (
          <div className="mono flex items-center gap-2 rounded-[9px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-2 text-[11px] text-[var(--text-muted)]">
            <Cpu size={11} className="shrink-0 text-[var(--mode-accent)]" />
            main agent · full toolset · edits gated by the permission layer
          </div>
        ) : (
          <WorkshopDropdown
            ddKey={`${soul.id}:tools`}
            openDropdown={openDropdown}
            setOpenDropdown={setOpenDropdown}
            icon={Sparkles}
            tone="gold"
            label="Tools"
            value={`${soul.tools.length} of ${soul.permittedTools.length} enabled`}
            options={soul.permittedTools}
            selected={soul.tools}
            onToggleOption={(tool) => {
              const next = soul.tools.includes(tool)
                ? soul.tools.filter((entry) => entry !== tool)
                : [...soul.tools, tool];
              void setSoulTools(soul.id, next);
            }}
          />
        )}
      </div>
    </div>
  );
}

function WorkshopDropdown({
  ddKey,
  openDropdown,
  setOpenDropdown,
  icon: Icon,
  tone,
  label,
  value,
  options,
  selected = [],
  onToggleOption,
}: {
  ddKey: string;
  openDropdown: string | null;
  setOpenDropdown: (value: string | null) => void;
  icon: LucideIcon;
  tone: Tone;
  label: string;
  value: string;
  options: string[];
  selected?: string[];
  onToggleOption: (option: string) => void;
}) {
  const open = openDropdown === ddKey;
  const color = toneVar[tone];

  return (
    <div data-dropdown className="relative">
      <button
        onClick={(event) => {
          event.stopPropagation();
          setOpenDropdown(open ? null : ddKey);
        }}
        className="flex w-full items-center gap-2 rounded-[9px] border px-2.5 py-2 text-left transition"
        style={{
          borderColor: open ? toneAlpha(tone, 0.38) : "var(--border)",
          background: open ? toneAlpha(tone, 0.07) : "rgba(22,22,25,0.55)",
          color: "var(--text-primary)",
          boxShadow: open ? `0 0 0 1px ${color}28, 0 0 14px ${color}22` : "none",
        }}
      >
        <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-md border" style={{ borderColor: toneAlpha(tone, 0.2), background: toneAlpha(tone, 0.11), color }}>
          <Icon size={11} />
        </span>
        <span className="min-w-0 flex-1">
          <span className="mono mb-[3px] block text-[8.5px] uppercase leading-none tracking-[0.5px] text-[var(--text-muted)]">{label}</span>
          <span className="mono block truncate text-[11px] font-medium leading-none text-[var(--text-primary)]">{value}</span>
        </span>
        <ChevronDown size={11} style={{ color, transform: open ? "rotate(180deg)" : undefined }} />
      </button>
      {open && (
        <div className="absolute left-0 right-0 top-[calc(100%+6px)] z-30 max-h-[260px] overflow-auto rounded-[10px] border bg-[rgba(21,21,24,0.96)] p-1.5 shadow-[0_18px_40px_rgba(0,0,0,0.55)] backdrop-blur-[24px]" style={{ borderColor: toneAlpha(tone, 0.25) }}>
          {options.length === 0 && (
            <div className="mono px-2.5 py-2 text-[11px] text-[var(--text-muted)]">no options available</div>
          )}
          {options.map((option) => {
            const isSelected = selected.includes(option);
            return (
              <button
                key={option}
                onClick={(event) => {
                  event.stopPropagation();
                  onToggleOption(option);
                }}
                className="flex w-full cursor-pointer items-center gap-2 rounded-md border-0 px-2.5 py-2 text-left"
                style={{ background: isSelected ? toneAlpha(tone, 0.1) : "transparent" }}
              >
                <span className="flex h-3 w-3 items-center justify-center rounded-[3px] border" style={{ borderColor: isSelected ? color : "var(--border)", background: isSelected ? color : "transparent" }}>
                  {isSelected && <span className="h-[5px] w-[5px] rounded-[1px] bg-[var(--bg-base)]" />}
                </span>
                <span className={cn("mono flex-1 text-[11px]", isSelected ? "font-semibold text-[var(--text-primary)]" : "text-[var(--text-secondary)]")}>{option}</span>
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

function Badge({ children, tone }: { children: ReactNode; tone: Tone }) {
  return (
    <span className="mono rounded-[3px] px-[7px] py-0.5 text-[9px] font-bold tracking-[0.5px]" style={{ background: toneAlpha(tone, 0.14), color: toneVar[tone] }}>
      {children}
    </span>
  );
}

interface PulseFormState {
  title: string;
  behavior: PulseBehaviorDescriptor["id"];
  intervalCount: number;
  intervalUnit: PulseRecord["intervalUnit"];
  startAtHour: number;
  startAtMinute: number;
  missedRunBehavior: PulseRecord["missedRunBehavior"];
  taskDescription: string;
}

function pulseFormFrom(pulse: PulseRecord): PulseFormState {
  return {
    title: pulse.title,
    behavior: pulse.behavior,
    intervalCount: pulse.intervalCount,
    intervalUnit: pulse.intervalUnit,
    startAtHour: pulse.startAtHour,
    startAtMinute: pulse.startAtMinute,
    missedRunBehavior: pulse.missedRunBehavior,
    taskDescription: pulse.taskDescription ?? "",
  };
}

function PulseForm({
  form,
  setForm,
  behaviors,
  busy,
  submitLabel,
  onSubmit,
  onCancel,
}: {
  form: PulseFormState;
  setForm: (next: PulseFormState) => void;
  behaviors: PulseBehaviorDescriptor[];
  busy: boolean;
  submitLabel: string;
  onSubmit: () => void;
  onCancel: () => void;
}) {
  const fieldClass = "rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-[12px] text-[var(--text-primary)] outline-none";
  const labelClass = "mono text-[9px] uppercase tracking-[0.5px] text-[var(--text-muted)]";
  const needsDescription = form.behavior === "custom_task";

  return (
    <div className="flex flex-col gap-2 rounded-[14px] border border-[rgba(79,157,217,0.3)] bg-[rgba(22,22,25,0.45)] px-4 py-3">
      <div className="grid grid-cols-2 gap-2">
        <label className="flex flex-col gap-1">
          <span className={labelClass}>title</span>
          <input value={form.title} onChange={(event) => setForm({ ...form, title: event.target.value })} className={fieldClass} />
        </label>
        <label className="flex flex-col gap-1">
          <span className={labelClass}>behavior</span>
          <Dropdown
            value={form.behavior}
            onChange={(value) => setForm({ ...form, behavior: value as PulseFormState["behavior"] })}
            triggerClassName={fieldClass}
            options={behaviors.filter((behavior) => behavior.available).map((behavior) => ({ value: behavior.id, label: behavior.title }))}
          />
        </label>
      </div>
      <div className="grid grid-cols-4 gap-2">
        <label className="flex flex-col gap-1">
          <span className={labelClass}>every</span>
          <input
            type="number"
            min={1}
            value={form.intervalCount}
            onChange={(event) => setForm({ ...form, intervalCount: Math.max(1, Number(event.target.value) || 1) })}
            className={fieldClass}
          />
        </label>
        <label className="flex flex-col gap-1">
          <span className={labelClass}>unit</span>
          <Dropdown
            value={form.intervalUnit}
            onChange={(value) => setForm({ ...form, intervalUnit: value as PulseFormState["intervalUnit"] })}
            triggerClassName={fieldClass}
            options={[
              { value: "minutes", label: "minutes" },
              { value: "hours", label: "hours" },
              { value: "days", label: "days" },
            ]}
          />
        </label>
        <label className="flex flex-col gap-1">
          <span className={labelClass}>start hh:mm</span>
          <div className="flex items-center gap-1">
            <input type="number" min={0} max={23} value={form.startAtHour} onChange={(event) => setForm({ ...form, startAtHour: Math.min(23, Math.max(0, Number(event.target.value) || 0)) })} className={cn(fieldClass, "w-full")} />
            <input type="number" min={0} max={59} value={form.startAtMinute} onChange={(event) => setForm({ ...form, startAtMinute: Math.min(59, Math.max(0, Number(event.target.value) || 0)) })} className={cn(fieldClass, "w-full")} />
          </div>
        </label>
        <label className="flex flex-col gap-1">
          <span className={labelClass}>if missed</span>
          <Dropdown
            value={form.missedRunBehavior}
            onChange={(value) => setForm({ ...form, missedRunBehavior: value as PulseFormState["missedRunBehavior"] })}
            triggerClassName={fieldClass}
            options={[
              { value: "run_on_startup", label: "run on startup" },
              { value: "skip", label: "skip" },
            ]}
          />
        </label>
      </div>
      {needsDescription && (
        <label className="flex flex-col gap-1">
          <span className={labelClass}>task description (what the agent should do each tick)</span>
          <textarea
            value={form.taskDescription}
            onChange={(event) => setForm({ ...form, taskDescription: event.target.value })}
            rows={2}
            className={cn(fieldClass, "resize-none")}
          />
        </label>
      )}
      <div className="flex justify-end gap-2">
        <button onClick={onCancel} className="rounded-lg border border-[var(--border)] bg-transparent px-3 py-1.5 text-[11.5px] text-[var(--text-secondary)]">Cancel</button>
        <button
          onClick={onSubmit}
          disabled={busy || !form.title.trim() || (needsDescription && !form.taskDescription.trim())}
          className="rounded-lg border-0 bg-[var(--accent-blue)] px-3 py-1.5 text-[11.5px] font-semibold text-[var(--bg-base)] disabled:opacity-40"
        >
          {submitLabel}
        </button>
      </div>
    </div>
  );
}

const NEW_PULSE_FORM: PulseFormState = {
  title: "",
  behavior: "custom_task",
  intervalCount: 1,
  intervalUnit: "hours",
  startAtHour: 9,
  startAtMinute: 0,
  missedRunBehavior: "skip",
  taskDescription: "",
};

function PulsesSection() {
  const pulses = usePulseStore((state) => state.pulses);
  const runs = usePulseStore((state) => state.runs);
  const behaviors = usePulseStore((state) => state.behaviors);
  const lastError = usePulseStore((state) => state.lastError);
  const createPulse = usePulseStore((state) => state.createPulse);
  const [creating, setCreating] = useState(false);
  const [createForm, setCreateForm] = useState<PulseFormState>(NEW_PULSE_FORM);
  const [busy, setBusy] = useState(false);
  const running = pulses.filter((pulse) => pulse.enabled).length;

  async function submitCreate() {
    setBusy(true);
    try {
      const input: PulseCreateInput = {
        title: createForm.title.trim(),
        behavior: createForm.behavior,
        intervalCount: createForm.intervalCount,
        intervalUnit: createForm.intervalUnit,
        startAtHour: createForm.startAtHour,
        startAtMinute: createForm.startAtMinute,
        missedRunBehavior: createForm.missedRunBehavior,
        taskDescription: createForm.taskDescription.trim() || undefined,
        deferWhenBusy: true,
        enabled: true,
      };
      const result = await createPulse(input);
      if (result.ok) {
        setCreating(false);
        setCreateForm(NEW_PULSE_FORM);
      }
    } finally {
      setBusy(false);
    }
  }

  return (
    <section>
      <WorkshopSectionHeader
        icon={Clock}
        tone="blue"
        title="Pulses"
        count={`${running} of ${pulses.length} running`}
        subtitle="recurring tasks that tick in the background while you're away"
        newLabel="New pulse"
        onNew={() => setCreating((value) => !value)}
      />
      {lastError && <div className="mb-2 text-[11.5px] text-[var(--status-red)]">{lastError}</div>}
      {creating && (
        <div className="mb-2.5">
          <PulseForm
            form={createForm}
            setForm={setCreateForm}
            behaviors={behaviors}
            busy={busy}
            submitLabel="Create pulse"
            onSubmit={() => void submitCreate()}
            onCancel={() => setCreating(false)}
          />
        </div>
      )}
      <div className="flex flex-col gap-2.5">
        {pulses.map((pulse) => (
          <WorkshopPulseCard key={pulse.id} pulse={pulse} behaviors={behaviors} lastRun={runs.find((run) => run.pulseId === pulse.id) ?? null} />
        ))}
        {pulses.length === 0 && !creating && (
          <div className="rounded-[14px] border border-dashed border-[var(--glass-border)] px-4 py-4 text-[12px] text-[var(--text-muted)]">
            No pulses yet. Create one here or with /loop in chat.
          </div>
        )}
      </div>
    </section>
  );
}

function WorkshopPulseCard({
  pulse,
  behaviors,
  lastRun,
}: {
  pulse: PulseRecord;
  behaviors: PulseBehaviorDescriptor[];
  lastRun: { status: string; summary: string | null; error: string | null } | null;
}) {
  const setEnabled = usePulseStore((state) => state.setEnabled);
  const runNow = usePulseStore((state) => state.runNow);
  const deletePulse = usePulseStore((state) => state.deletePulse);
  const updatePulse = usePulseStore((state) => state.updatePulse);
  const [editing, setEditing] = useState(false);
  const [form, setForm] = useState<PulseFormState>(() => pulseFormFrom(pulse));
  const [busy, setBusy] = useState(false);
  const behavior = behaviors.find((entry) => entry.id === pulse.behavior);
  const description = pulse.taskDescription?.trim() || behavior?.description || "";

  async function submitEdit() {
    setBusy(true);
    try {
      const patch: PulseUpdateInput = {
        title: form.title.trim(),
        behavior: form.behavior,
        intervalCount: form.intervalCount,
        intervalUnit: form.intervalUnit,
        startAtHour: form.startAtHour,
        startAtMinute: form.startAtMinute,
        missedRunBehavior: form.missedRunBehavior,
        taskDescription: form.taskDescription.trim() || undefined,
      };
      const result = await updatePulse(pulse.id, patch);
      if (result.ok) setEditing(false);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="rounded-[14px] border bg-[rgba(22,22,25,0.45)] px-4 py-3 transition" style={{ borderColor: editing ? "rgba(79,157,217,0.44)" : "var(--glass-border)", boxShadow: editing ? "0 0 0 1px rgba(79,157,217,0.13), 0 0 28px rgba(79,157,217,0.12)" : "none" }}>
      <div className="mb-1.5 flex items-center gap-2.5">
        <Clock size={13} style={{ color: pulse.enabled ? toneVar.blue : toneVar.muted }} />
        <span className="text-[13px] font-semibold" style={{ color: pulse.enabled ? "var(--text-primary)" : "var(--text-muted)" }}>{pulse.title}</span>
        <span className="mono rounded-[3px] bg-[rgba(79,157,217,0.11)] px-[7px] py-[1.5px] text-[9.5px] font-semibold tracking-[0.4px] text-[var(--accent-blue)]">{workshopPulseSchedule(pulse)}</span>
        {pulse.pausedReason && <Badge tone="gold">{pulse.pausedReason}</Badge>}
        <span className="flex-1" />
        {pulse.enabled && <StatusDot tone="blue" pulse size={5} />}
        <span className="mono text-[10px] tracking-[0.3px]" style={{ color: pulse.enabled ? toneVar.blue : toneVar.muted }}>
          {pulse.enabled ? `next ${workshopRelativeTime(pulse.nextRunAt)}` : "paused"}
        </span>
        <button
          title={pulse.enabled ? "Pause" : "Resume"}
          onClick={() => void setEnabled(pulse.id, !pulse.enabled)}
          className="ml-1.5 flex h-[26px] w-[26px] items-center justify-center rounded-[7px] border border-[var(--border)] bg-transparent text-[var(--text-secondary)]"
        >
          {pulse.enabled ? <Pause size={11} /> : <Play size={11} />}
        </button>
        <button
          title="Run now"
          onClick={() => void runNow(pulse.id)}
          disabled={!pulse.enabled}
          className="flex h-[26px] w-[26px] items-center justify-center rounded-[7px] border border-[var(--border)] bg-transparent text-[var(--text-secondary)] disabled:opacity-40"
        >
          <RefreshCw size={11} />
        </button>
        <button
          title="Delete"
          onClick={() => void deletePulse(pulse.id)}
          className="flex h-[26px] w-[26px] items-center justify-center rounded-[7px] border border-[var(--border)] bg-transparent text-[var(--status-red)]"
        >
          <Trash2 size={11} />
        </button>
        <OutlineAction tone="blue" onClick={() => { setForm(pulseFormFrom(pulse)); setEditing((value) => !value); }}>Edit</OutlineAction>
      </div>
      {description && <div className="pl-[23px] text-[12px] leading-[1.5] text-[var(--text-secondary)]">{description}</div>}
      {lastRun && (
        <div className="mono mt-1 pl-[23px] text-[10px] tracking-[0.3px] text-[var(--text-muted)]">
          last run: {lastRun.status}
          {lastRun.summary ? ` · ${lastRun.summary}` : ""}
          {lastRun.error ? ` · ${lastRun.error}` : ""}
        </div>
      )}
      {editing && (
        <div className="mt-2.5 pl-[23px]">
          <PulseForm
            form={form}
            setForm={setForm}
            behaviors={behaviors}
            busy={busy}
            submitLabel="Save pulse"
            onSubmit={() => void submitEdit()}
            onCancel={() => setEditing(false)}
          />
        </div>
      )}
    </div>
  );
}

function SkillsSection() {
  const skills = useWorkshopStore((state) => state.skills);
  const loaded = useWorkshopStore((state) => state.loaded);
  const createSkill = useWorkshopStore((state) => state.createSkill);
  const [creating, setCreating] = useState(false);
  const [newName, setNewName] = useState("");
  const [newDescription, setNewDescription] = useState("");
  const [createBusy, setCreateBusy] = useState(false);

  async function submitCreate() {
    if (!newName.trim() || createBusy) return;
    setCreateBusy(true);
    try {
      const created = await createSkill(newName, newDescription.trim() || undefined);
      if (created) {
        setCreating(false);
        setNewName("");
        setNewDescription("");
      }
    } finally {
      setCreateBusy(false);
    }
  }

  return (
    <section>
      <WorkshopSectionHeader
        icon={Sparkles}
        tone="accent"
        title="Skills"
        count={`${skills.length} on disk`}
        subtitle="markdown behaviors in skills/ · run with /<name> in chat"
        newLabel="New skill"
        onNew={() => setCreating((value) => !value)}
      />
      {creating && (
        <div className="mb-2.5 flex flex-col gap-2 rounded-[14px] border border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(22,22,25,0.45)] px-4 py-3">
          <input
            value={newName}
            onChange={(event) => setNewName(event.target.value)}
            placeholder="skill name (becomes name.md in skills/)"
            className="rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-[12px] text-[var(--text-primary)] outline-none"
          />
          <input
            value={newDescription}
            onChange={(event) => setNewDescription(event.target.value)}
            placeholder="trigger conditions — when should this skill be used? (optional)"
            className="rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-[12px] text-[var(--text-primary)] outline-none"
          />
          <div className="flex justify-end gap-2">
            <button onClick={() => setCreating(false)} className="rounded-lg border border-[var(--border)] bg-transparent px-3 py-1.5 text-[11.5px] text-[var(--text-secondary)]">Cancel</button>
            <button
              onClick={() => void submitCreate()}
              disabled={!newName.trim() || createBusy}
              className="rounded-lg border-0 bg-[var(--mode-accent)] px-3 py-1.5 text-[11.5px] font-semibold text-[var(--bg-base)] disabled:opacity-40"
            >
              Create skill
            </button>
          </div>
        </div>
      )}
      <div className="flex flex-col gap-2.5">
        {skills.map((skill) => (
          <SkillCard key={`${skill.origin}:${skill.id}`} skill={skill} />
        ))}
        {loaded && skills.length === 0 && (
          <div className="rounded-[14px] border border-dashed border-[var(--glass-border)] px-4 py-4 text-[12px] leading-[1.6] text-[var(--text-muted)]">
            No skills on disk yet. Skills are markdown files in the data root&apos;s <span className="mono">skills/</span> directory — write one from the
            template there, or ask the agent to author one (they land in <span className="mono">skills/sandbox/</span> until promoted).
          </div>
        )}
      </div>
    </section>
  );
}

function SkillCard({ skill }: { skill: SkillSummary }) {
  const tone = skillOriginTone[skill.origin];
  const invocable = skill.origin !== "sandbox";

  return (
    <div className="rounded-[14px] border bg-[rgba(22,22,25,0.45)] px-4 py-3 transition" style={{ borderColor: "var(--glass-border)" }}>
      <div className="mb-1.5 flex items-center gap-2.5">
        <Sparkles size={13} style={{ color: invocable ? toneVar.accent : toneVar.muted }} />
        <span className="mono text-[13px] font-semibold text-[var(--text-primary)]">{skill.name}</span>
        <Badge tone={tone}>{skill.origin.toUpperCase()}</Badge>
        {skill.confidence !== null && (
          <span className="mono text-[9.5px] tracking-[0.4px] text-[var(--text-muted)]">conf {skill.confidence.toFixed(2)}</span>
        )}
        <span className="flex-1" />
        <span className="mono text-[10px] tracking-[0.3px] text-[var(--text-muted)]">
          {invocable ? `/${skill.id}` : "sandboxed · not invocable until promoted"}
        </span>
      </div>
      {skill.description && <div className="pl-[23px] text-[12px] leading-[1.5] text-[var(--text-secondary)]">{skill.description}</div>}
      {skill.shadowsDuplicate && (
        <div className="mono mt-1 pl-[23px] text-[10px] text-[var(--status-amber)]">
          shadows a same-name skill in a lower-priority directory
        </div>
      )}
    </div>
  );
}

function OutlineAction({ tone, children, onClick }: { tone: Tone; children: ReactNode; onClick: () => void }) {
  return (
    <button onClick={onClick} className="ml-2.5 flex items-center gap-1 rounded-[7px] border bg-transparent px-2.5 py-1.5 text-[11px] font-semibold" style={{ borderColor: toneAlpha(tone, 0.31), color: toneVar[tone] }}>
      <PenLine size={10} strokeWidth={2.2} />
      {children}
    </button>
  );
}

function SoulEditorPanel() {
  const editor = useWorkshopStore((state) => state.editor);
  const souls = useWorkshopStore((state) => state.souls);
  const closeEditor = useWorkshopStore((state) => state.closeEditor);
  const setEditorDraft = useWorkshopStore((state) => state.setEditorDraft);
  const saveEditor = useWorkshopStore((state) => state.saveEditor);
  const open = Boolean(editor);
  const soul = editor ? souls.find((entry) => entry.id === editor.soulId) ?? null : null;
  const dirty = Boolean(editor && editor.draft !== editor.original);
  const canonical = Boolean(soul?.canonical);

  return (
    <div
      className="absolute bottom-6 right-6 top-[60px] z-30 flex flex-col overflow-hidden rounded-[18px] border bg-[rgba(20,20,23,0.86)] shadow-[0_24px_60px_rgba(0,0,0,0.55)] backdrop-blur-[40px] transition-transform duration-300 ease-out"
      style={{
        width: "calc(50% - 42px)",
        transform: open ? "translateX(0)" : "translateX(calc(100% + 24px))",
        borderColor: open ? toneAlpha("gold", 0.25) : "var(--glass-border-hi)",
      }}
    >
      {editor && (
        <>
          <div className="flex items-center gap-2.5 border-b border-[var(--glass-border)] px-[18px] py-3.5">
            <FileText size={13} style={{ color: toneVar.gold }} />
            <span className="text-[14px] font-semibold text-[var(--text-primary)]">{soul?.promptFile ?? editor.soulId}</span>
            <Badge tone="gold">{canonical ? "CANONICAL" : "SOUL"}</Badge>
            <span className="flex-1" />
            <span className="mono flex items-center gap-1 truncate text-[10px] text-[var(--text-muted)]" title={editor.path}>
              <Shield size={10} className={canonical ? "text-[var(--status-amber)]" : undefined} />
              {editor.path || "resolving path"}
            </span>
            <button onClick={closeEditor} className="ml-1.5 flex h-[26px] w-[26px] items-center justify-center rounded-[7px] border border-[var(--border)] bg-transparent text-[var(--text-secondary)]">
              <X size={14} />
            </button>
          </div>
          {editor.error && (
            <div className="border-b border-[var(--glass-border)] px-[18px] py-2 text-[11.5px] text-[var(--status-amber)]">{editor.error}</div>
          )}
          {soul && !soul.canonical && <SoulManifestEditor key={soul.id} soul={soul} />}
          {editor.loading ? (
            <div className="mono flex-1 px-[22px] py-4 text-[11.5px] text-[var(--text-muted)]">loading prompt from disk…</div>
          ) : (
            <textarea
              value={editor.draft}
              onChange={(event) => setEditorDraft(event.target.value)}
              spellCheck={false}
              className="mono flex-1 resize-none border-0 bg-transparent px-[22px] py-4 text-[11.5px] leading-[1.7] tracking-[0.15px] text-[var(--text-primary)] outline-none"
            />
          )}
          <div className="flex items-center gap-2.5 border-t border-[var(--glass-border)] px-[18px] py-3">
            <span className="mono text-[10px] tracking-[0.3px] text-[var(--text-muted)]">
              {dirty ? "unsaved changes" : canonical ? "saved prompts apply to every new conversation" : "saved prompts apply to every new delegation"}
            </span>
            <span className="flex-1" />
            <button
              onClick={() => {
                if (editor) setEditorDraft(editor.original);
                closeEditor();
              }}
              className="rounded-lg border border-[var(--border)] bg-transparent px-3.5 py-1.5 text-[11.5px] font-medium text-[var(--text-secondary)]"
            >
              Cancel
            </button>
            <button
              onClick={() => void saveEditor()}
              disabled={!dirty || editor.saving || editor.loading}
              className="rounded-lg border-0 px-3.5 py-1.5 text-[11.5px] font-semibold text-[var(--bg-base)] disabled:opacity-40"
              style={{ background: toneVar.gold, boxShadow: `0 0 14px ${toneVar.gold}44` }}
            >
              {editor.saving ? "Saving…" : "Save soul"}
            </button>
          </div>
        </>
      )}
    </div>
  );
}

function SoulManifestEditor({ soul }: { soul: SoulView }) {
  const saveSoulMeta = useWorkshopStore((state) => state.saveSoulMeta);
  const [description, setDescription] = useState(soul.description);
  const [tagsText, setTagsText] = useState(soul.tags.join(", "));
  const [busy, setBusy] = useState(false);
  const parsedTags = tagsText.split(",").map((tag) => tag.trim()).filter(Boolean);
  const dirty = description.trim() !== soul.description.trim() || parsedTags.join(",") !== soul.tags.join(",");

  async function save() {
    if (!dirty || busy) return;
    setBusy(true);
    try {
      await saveSoulMeta(soul.id, { description: description.trim(), tags: parsedTags });
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="flex flex-col gap-2 border-b border-[var(--glass-border)] bg-[rgba(22,22,25,0.3)] px-[18px] py-3">
      <div className="mono flex items-center gap-2 text-[9px] uppercase tracking-[0.5px] text-[var(--text-muted)]">
        <Layers size={10} className="text-[var(--accent-gold)]" />
        Manifest — description &amp; tags
      </div>
      <textarea
        value={description}
        onChange={(event) => setDescription(event.target.value)}
        rows={2}
        placeholder="one-line description shown on the soul card and delegation menu"
        className="resize-none rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-[11.5px] leading-[1.5] text-[var(--text-primary)] outline-none"
      />
      <input
        value={tagsText}
        onChange={(event) => setTagsText(event.target.value)}
        placeholder="comma, separated, tags"
        className="mono rounded-[8px] border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-[11px] text-[var(--text-primary)] outline-none"
      />
      <div className="flex items-center gap-2">
        <span className="mono text-[9.5px] tracking-[0.3px] text-[var(--text-muted)]">{dirty ? "unsaved manifest changes" : "manifest saved"}</span>
        <span className="flex-1" />
        <button
          onClick={() => void save()}
          disabled={!dirty || busy}
          className="rounded-lg border px-3 py-1 text-[11px] font-semibold disabled:opacity-40"
          style={{ borderColor: toneAlpha("gold", 0.32), background: toneAlpha("gold", 0.08), color: toneVar.gold }}
        >
          {busy ? "Saving…" : "Save details"}
        </button>
      </div>
    </div>
  );
}

function SettingsView() {
  return (
    <>
      <TopStrip title="Settings" subtitle="· lives in the gear, not the rail" />
      <div className="absolute bottom-0 left-[60px] right-0 top-12 grid grid-cols-[220px_1fr] overflow-hidden">
        <SettingsNav />
        <SettingsBody />
      </div>
    </>
  );
}

function SettingsNav() {
  const items = [
    { id: "personal", label: "Personalization", icon: PenLine, active: true, danger: false },
    { id: "memory", label: "What you know", icon: Layers, active: false, danger: false },
    { id: "perms", label: "Permissions", icon: Shield, active: false, danger: false },
    { id: "danger", label: "Danger Zone", icon: X, active: false, danger: true },
  ] as const;

  return (
    <div className="flex flex-col gap-0.5 border-r border-[var(--glass-border)] px-3 py-5">
      {items.map((item) => {
        const Icon = item.icon;
        return (
          <button
            key={item.id}
            className="flex items-center gap-2.5 rounded-lg border px-3 py-2 text-left text-[12px]"
            style={{
              background: item.active ? "rgba(var(--mode-accent-rgb),0.07)" : "transparent",
              borderColor: item.active ? "rgba(var(--mode-accent-rgb),0.25)" : "transparent",
              color: item.active ? toneVar.accent : item.danger ? toneVar.red : "var(--text-secondary)",
              fontWeight: item.active ? 600 : 500,
            }}
          >
            <Icon size={12} />
            <span>{item.label}</span>
          </button>
        );
      })}
    </div>
  );
}

function ZoomSettingsRow() {
  const zoom = useZoomStore((s) => s.zoom);
  const { step, reset } = useZoomStore.getState();
  const pct = Math.round(zoom * 100);
  return (
    <SettingsRow label="Zoom" desc="Ctrl + / Ctrl − to adjust, Ctrl 0 to reset.">
      <div className="flex items-center gap-1.5">
        <button
          type="button"
          onClick={() => step(-1)}
          className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border-hi)] bg-[rgba(255,255,255,0.03)] text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.07)] hover:text-[var(--text-primary)] transition"
          title="Zoom out (Ctrl -)"
        >
          <Minus size={12} />
        </button>
        <button
          type="button"
          onClick={reset}
          className="mono flex h-7 min-w-[46px] items-center justify-center rounded-[7px] border border-[var(--glass-border-hi)] bg-[rgba(255,255,255,0.03)] text-[10.5px] font-semibold text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.07)] hover:text-[var(--text-primary)] transition"
          title="Reset zoom (Ctrl 0)"
        >
          {pct}%
        </button>
        <button
          type="button"
          onClick={() => step(1)}
          className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border-hi)] bg-[rgba(255,255,255,0.03)] text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.07)] hover:text-[var(--text-primary)] transition"
          title="Zoom in (Ctrl +)"
        >
          <Plus size={12} />
        </button>
      </div>
    </SettingsRow>
  );
}

function SettingsBody() {
  const preferences = usePreferencesStore((store) => store.preferences);
  const updatePreferences = usePreferencesStore((store) => store.updatePreferences);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName)?.trim() || "the agent";
  const agentViewportOpenByDefault = preferences?.agentViewportOpenByDefault ?? true;
  const autoCompactAt75 = preferences?.autoCompactAt75 ?? false;
  const accentColor = preferences?.accentColor ?? "orange";
  const density = preferences?.density ?? "balanced";
  const densityOptions: Array<"Compact" | "Balanced"> = ["Compact", "Balanced"];
  return (
    <div className="overflow-auto p-6">
      <SettingsCard title="Personalization" sub="Identity, theme, density. Live-edits - they ripple immediately.">
        <SettingsRow label="Agent name" desc="Updates sidebar label, dashboard greeting, chat header.">
          <PreferenceNameInput field="agentName" label="Agent name" placeholder="Name your agent" />
        </SettingsRow>
        <SettingsRow label="Your name" desc="How the agent addresses you.">
          <PreferenceNameInput field="userName" label="Your name" placeholder="Your name" />
        </SettingsRow>
        <SettingsRow label="Accent" desc="Active accent ripples across all views.">
          <SwatchGroup
            active={accentColor}
            onChange={(next) => void updatePreferences({ accentColor: next })}
          />
        </SettingsRow>
        <SettingsRow label="Information density">
          <Segmented
            options={densityOptions}
            active={density === "compact" ? "Compact" : "Balanced"}
            onChange={(option) =>
              void updatePreferences({ density: option === "Compact" ? "compact" : "balanced" })
            }
          />
        </SettingsRow>
        <ZoomSettingsRow />
        <SettingsRow label="Agent Viewport open by default">
          <Toggle
            on={agentViewportOpenByDefault}
            onClick={() => void updatePreferences({ agentViewportOpenByDefault: !agentViewportOpenByDefault })}
            dataKey="agentViewportOpenByDefault"
            label="Agent Viewport open by default"
          />
        </SettingsRow>
        <SettingsRow label="Auto-compact at 75% context">
          <Toggle
            on={autoCompactAt75}
            onClick={() => void updatePreferences({ autoCompactAt75: !autoCompactAt75 })}
            dataKey="autoCompactAt75"
            label="Auto-compact at 75% context"
          />
        </SettingsRow>
        <SettingsRow label="Hints" desc="Contextual hints appear only on first encounter.">
          <HintsSettingsToggle />
        </SettingsRow>
      </SettingsCard>
      <TtsSettingsCard />
      <MessagingSettingsCard />
      <SessionTrashSettingsCard />
      <DataPortabilitySettingsCard />
      <SettingsCard title="Permissions" sub={`Standing permissions ${agentName} has been granted.`}>
        <PermsList />
        <AutonomousPreApprovalPanel />
        <ProtectedBoundaryPolicyPanel />
      </SettingsCard>
      <SettingsCard title="Danger Zone" danger sub="Confirmations required. Effects are real.">
        <AutonomousModeRows />
        <SettingsRow label="Clear all sessions" desc="Wipes session history. The knowledge graph is unaffected.">
          <DangerButton filled>Wipe</DangerButton>
        </SettingsRow>
      </SettingsCard>
    </div>
  );
}

// Friendly names for the kokoro-multi-lang-v1_0 speaker ids (voice strings
// are "kokoro-<n>", n = 0..52), per the sherpa-onnx speaker table
// (af_alloy .. zm_yunyang). The id is kept in the label so a slightly-off
// name still disambiguates against the underlying speaker.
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

function TtsSettingsCard() {
  const tts = useTts();
  const autoReadAloud = useTtsPlaybackStore((store) => store.autoReadAloud);
  const setAutoReadAloud = useTtsPlaybackStore((store) => store.setAutoReadAloud);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName)?.trim() || "the agent";
  const {
    state,
    ttsProviders,
    lastVoiceCheck,
    refresh,
    setSystemVoice,
    setSttAutoSend,
    setVoice,
    selectEngine,
    importVoiceReference,
    preview,
    statusMessage,
    error,
  } = tts;

  useEffect(() => {
    void refresh().catch(() => undefined);
  }, [refresh]);

  const settings = state?.settings;
  const selectedTtsEngine = settings?.selectedTtsEngine ?? "kokoro";
  const kokoroVoices = ttsProviders.find((provider) => provider.id === "kokoro")?.voices ?? [];
  const selectedVoice = settings?.selectedVoice ?? "kokoro-0";
  const voiceReferenceName = fileBaseName(settings?.refAudioPath);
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

  return (
    <SettingsCard title="Voice" sub={state?.hardwareRecommendation ?? "Voice output and speech input."}>
      <span
        className="hidden"
        data-tts-settings-section="true"
        data-chat-tts-enabled={settings?.chatTtsEnabled ?? false}
        data-system-voice-enabled={settings?.systemVoiceEnabled ?? false}
        data-selected-stt-engine={settings?.selectedSttEngine ?? "parakeet"}
        data-selected-tts-engine={selectedTtsEngine}
        data-voice-profile-saved={settings?.voiceProfileSaved ?? false}
        data-ref-audio-path={settings?.refAudioPath ?? ""}
        data-ref-text={settings?.refText ?? ""}
        data-ffmpeg-available={state?.ffmpegAvailable ?? false}
      />
      {(error || statusMessage || state?.lastSynthError || state?.synthStatus) && (
        <div
          data-tts-settings-status
          data-tone={error || state?.lastSynthError ? "error" : "info"}
          className={cn(
            "mb-3 rounded-[7px] border px-3 py-2 text-[11px]",
            error || state?.lastSynthError
              ? "border-[rgba(255,99,99,0.32)] bg-[rgba(255,99,99,0.08)] text-[var(--status-red)]"
              : "border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(var(--mode-accent-rgb),0.08)] text-[var(--mode-accent)]",
          )}
        >
          {error || state?.lastSynthError || state?.synthStatus || statusMessage}
        </div>
      )}
      <SettingsRow label="Auto read aloud" desc={`${agentName} automatically reads each finished response aloud as a spoken-prose version (a separate quick model pass). Off by default — use the Read Aloud button on any message for on-demand playback.`}>
        <Toggle
          on={autoReadAloud}
          dataKey="tts-chat"
          label="Auto read aloud"
          onClick={() => setAutoReadAloud(!autoReadAloud)}
        />
      </SettingsRow>
      <SettingsRow label="System voice" desc={`Notifications and completion events use ${agentName}'s voice.`}>
        <Toggle
          on={settings?.systemVoiceEnabled ?? false}
          dataKey="tts-system"
          label="System voice"
          onClick={() => void setSystemVoice(!(settings?.systemVoiceEnabled ?? false))}
        />
      </SettingsRow>
      <SettingsRow label="Send speech straight to agent" desc="On: mic transcripts are sent immediately. Off: the transcript drops into the composer so you can review and edit before sending.">
        <Toggle
          on={settings?.sttAutoSend ?? false}
          dataKey="tts-stt-auto-send"
          label="Send speech straight to agent"
          onClick={() => void setSttAutoSend(!(settings?.sttAutoSend ?? false))}
        />
      </SettingsRow>
      <SettingsRow label="TTS engine" desc="STT and install management live in the Model Control Center Integrations tab.">
        <div className="flex gap-1" data-tts-engine-selector>
          {(["kokoro", "omnivoice", "gpt-realtime-2"] as const).map((engine) => (
            <button
              key={engine}
              type="button"
              data-tts-engine-option={engine}
              data-active={selectedTtsEngine === engine}
              onClick={() => void selectEngine(engine, "tts")}
              className={cn(
                "rounded-[7px] border px-2.5 py-1.5 text-[11px] font-semibold",
                selectedTtsEngine === engine
                  ? "border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)]"
                  : "border-[var(--border)] bg-[rgba(16,16,18,0.35)] text-[var(--text-secondary)]",
              )}
            >
              {engine}
            </button>
          ))}
        </div>
      </SettingsRow>
      {selectedTtsEngine === "kokoro" && (
        <SettingsRow label="Kokoro voice" desc="Choose which Kokoro speaker is used for chat and system speech. Preview plays the selected voice.">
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
            <button
              type="button"
              data-tts-kokoro-voice-preview
              onClick={() => void preview(`Hi, this is ${agentName} speaking with the ${kokoroVoiceLabel(selectedVoice)} voice.`)}
              className="rounded-[7px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] px-2.5 py-1.5 text-[11px] font-semibold text-[var(--accent-gold)]"
            >
              Preview
            </button>
          </div>
        </SettingsRow>
      )}
      {selectedTtsEngine === "omnivoice" && (
      <SettingsRow
        label="OmniVoice clone"
        desc={
          lastVoiceCheck?.message ??
          (voiceReferenceName
            ? `${voiceReferenceName}${settings?.refText ? " · transcript ready" : " · transcript missing"}`
            : "Choose a reference audio file. Code Dweller will normalize it and derive the transcript with Parakeet.")
        }
      >
        <div className="flex items-center gap-2">
          <span className="rounded-[7px] border border-[var(--border)] bg-[rgba(16,16,18,0.35)] px-2.5 py-1.5 text-[11px] font-semibold text-[var(--text-secondary)]">
            clone
          </span>
          <button
            type="button"
            data-tts-clone-reference-picker
            onClick={() => void chooseVoiceReference()}
            className="rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.09)] px-2.5 py-1.5 text-[11px] font-semibold text-[var(--mode-accent)]"
          >
            <span className="inline-flex items-center gap-1">
              <Upload size={12} /> Reference
            </span>
          </button>
          <button
            type="button"
            data-tts-system-speak
            onClick={() => void preview(`Hi, this is ${agentName} speaking with the ${selectedTtsEngine} voice engine.`)}
            className="rounded-[7px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] px-2.5 py-1.5 text-[11px] font-semibold text-[var(--accent-gold)]"
          >
            Preview
          </button>
          <span className="mono text-[10px] text-[var(--text-muted)]">
            {settings?.voiceProfileSaved ? "clone saved" : "no reference"}
          </span>
        </div>
      </SettingsRow>
      )}
    </SettingsCard>
  );
}

function SessionTrashSettingsCard() {
  const { settings, trashedSessions, lastResult, setAutoPurge, runAutoPurge } = useSessionTrash();
  const days = settings.autoPurgeDays;

  return (
    <SettingsCard title="Session Trash" sub="Deleted sessions stay recoverable until permanent delete or auto-purge.">
      <span
        className="hidden"
        data-session-trash-settings-section="true"
        data-auto-purge-enabled={settings.autoPurgeEnabled}
        data-auto-purge-days={settings.autoPurgeDays}
        data-trash-count={trashedSessions.length}
      />
      <SettingsRow label="Auto-purge" desc="Off by default. When enabled, old trashed sessions are permanently deleted after the selected age.">
        <Toggle
          on={settings.autoPurgeEnabled}
          dataKey="session-trash-auto-purge"
          label="Session trash auto-purge"
          onClick={() => void setAutoPurge(!settings.autoPurgeEnabled, days)}
        />
      </SettingsRow>
      <SettingsRow label="Purge age">
        <div className="flex gap-1" data-session-trash-auto-purge-options>
          {([7, 30, 90] as const).map((option) => (
            <button
              key={option}
              type="button"
              data-session-trash-auto-purge-days={option}
              data-active={days === option}
              onClick={() => void setAutoPurge(settings.autoPurgeEnabled, option)}
              className={cn(
                "rounded-[7px] border px-2.5 py-1.5 text-[11px] font-semibold",
                days === option
                  ? "border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)]"
                  : "border-[var(--border)] bg-[rgba(16,16,18,0.35)] text-[var(--text-secondary)]",
              )}
            >
              {option}d
            </button>
          ))}
        </div>
      </SettingsRow>
      <SettingsRow label="Run purge now" desc={lastResult ?? `${trashedSessions.length} trashed sessions waiting.`}>
        <button
          type="button"
          data-session-trash-run-auto-purge
          onClick={() => void runAutoPurge()}
          className="inline-flex h-8 items-center gap-1.5 rounded-[7px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] px-2.5 text-[11px] font-semibold text-[var(--accent-gold)]"
        >
          <RefreshCw size={11} /> Run
        </button>
      </SettingsRow>
    </SettingsCard>
  );
}

function DataPortabilitySettingsCard() {
  const options = useDataPortability().options;
  const selectedChoices = useDataPortability().selectedChoices;
  const loading = useDataPortability().loading;
  const error = useDataPortability().error;
  const lastExport = useDataPortability().lastExport;
  const lastImport = useDataPortability().lastImport;
  const refreshDefaults = useDataPortability().refreshDefaults;
  const setChoice = useDataPortability().setChoice;
  const exportData = useDataPortability().exportData;
  const fullOverwriteImport = useDataPortability().fullOverwriteImport;
  const selectiveImport = useDataPortability().selectiveImport;

  useEffect(() => {
    void refreshDefaults().catch(() => undefined);
  }, [refreshDefaults]);

  const visibleOptions = options.length > 0 ? options : [];
  const safeDefaults = visibleOptions.every((option) => {
    if (option.category === "caveman" || option.category === "ttsVoiceReference" || option.category === "settings") {
      return option.defaultChoice === "skip";
    }
    return option.defaultChoice === "add";
  });
  const confirmationText =
    "This will replace all your current data with the imported archive. This cannot be undone.";

  const runFullOverwrite = async () => {
    if (!window.confirm(confirmationText)) return;
    await fullOverwriteImport();
  };

  return (
    <SettingsCard title="Data Portability" sub="Export a complete archive, or import with safe category choices.">
      <section
        data-data-portability-section="true"
        data-dialog-plugin="true"
        data-typed-commands="true"
        data-archive-io="rust"
        data-safe-defaults={safeDefaults}
        data-category-count={visibleOptions.length}
      >
        <SettingsRow label="Export Data" desc={lastExport ? `${lastExport.entryCount} archive entries` : "Creates one zip archive with manifest and data categories."}>
          <button
            type="button"
            data-export-data
            data-uses-tauri-dialog="true"
            data-typed-command="data_portability_export"
            disabled={loading}
            onClick={() => void exportData()}
            className="inline-flex h-8 items-center gap-1.5 rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.09)] px-2.5 text-[11px] font-semibold text-[var(--mode-accent)] disabled:opacity-50"
          >
            <Download size={11} /> Export
          </button>
        </SettingsRow>
        <SettingsRow label="Full Overwrite Import" desc="Snapshot first; overwrite aborts if snapshot fails.">
          <button
            type="button"
            data-import-full-overwrite
            data-requires-confirmation="true"
            data-confirmation-text={confirmationText}
            data-uses-tauri-dialog="true"
            disabled={loading}
            onClick={() => void runFullOverwrite()}
            className="inline-flex h-8 items-center gap-1.5 rounded-[7px] border border-[rgba(255,91,91,0.34)] bg-[rgba(255,91,91,0.08)] px-2.5 text-[11px] font-semibold text-[var(--status-red)] disabled:opacity-50"
          >
            <Upload size={11} /> Import
          </button>
        </SettingsRow>
        <div className="mt-4 grid gap-2.5" data-selective-import-categories>
          {visibleOptions.map((option) => {
            const current = selectedChoices[option.category] ?? option.defaultChoice;
            return (
              <div
                key={option.category}
                data-import-category={option.category}
                data-default-choice={option.defaultChoice}
                data-current-choice={current}
                data-choices={option.choices.join(",")}
                className="rounded-[10px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.26)] px-3 py-2.5"
              >
                <div className="mb-2 flex items-center gap-2">
                  <span className="text-[12px] font-semibold text-[var(--text-primary)]">{option.label}</span>
                  <span className="mono rounded-[5px] border border-[var(--border)] px-1.5 py-0.5 text-[9px] uppercase text-[var(--text-muted)]">
                    default {option.defaultChoice}
                  </span>
                  <span className="flex-1" />
                </div>
                <div className="flex flex-wrap gap-1">
                  {option.choices.map((choice) => (
                    <button
                      key={choice}
                      type="button"
                      data-import-choice={choice}
                      data-active={current === choice}
                      onClick={() => setChoice(option.category, choice)}
                      className={cn(
                        "rounded-[7px] border px-2.5 py-1.5 text-[10.5px] font-semibold capitalize",
                        current === choice
                          ? "border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)]"
                          : "border-[var(--border)] bg-[rgba(16,16,18,0.35)] text-[var(--text-secondary)]",
                      )}
                    >
                      {choice}
                    </button>
                  ))}
                </div>
              </div>
            );
          })}
        </div>
        <SettingsRow label="Selective Import" desc="Uses the selected category choices above.">
          <button
            type="button"
            data-import-selective
            data-uses-tauri-dialog="true"
            disabled={loading || visibleOptions.length === 0}
            onClick={() => void selectiveImport()}
            className="inline-flex h-8 items-center gap-1.5 rounded-[7px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] px-2.5 text-[11px] font-semibold text-[var(--accent-gold)] disabled:opacity-50"
          >
            <Upload size={11} /> Selective
          </button>
        </SettingsRow>
        <div
          data-import-report
          data-imported-count={lastImport?.importedCount ?? 0}
          data-skipped-count={lastImport?.skippedCount ?? 0}
          data-conflict-count={lastImport?.conflictCount ?? 0}
          data-post-report-accurate={lastImport?.postImportReportAccurate ?? false}
          className="mono mt-3 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.32)] px-3 py-2 text-[10.5px] leading-5 text-[var(--text-secondary)]"
        >
          {lastImport
            ? `imported ${lastImport.importedCount} · skipped ${lastImport.skippedCount} · conflicts ${lastImport.conflictCount}`
            : error ?? "No import report yet"}
        </div>
      </section>
    </SettingsCard>
  );
}

const messagingBridgeOrder: MessagingBridgeId[] = ["whatsapp", "telegram", "discord"];

const messagingTokenHint: Partial<Record<MessagingBridgeId, string>> = {
  telegram: "Message @BotFather → /newbot → copy the token. It is validated against Telegram before it is stored in the secure keyring.",
  discord: "Developer Portal → Bot → Reset Token → enable Message Content Intent. It is validated against Discord before it is stored in the secure keyring.",
};

const messagingAllowlistHint: Partial<Record<MessagingBridgeId, string>> = {
  whatsapp: "user:<number> or group:<name>",
  telegram: "numeric user ID (ask @userinfobot)",
  discord: "user or channel ID",
};

function MessagingSettingsCard() {
  const state = useMessagingStore((store) => store.state);
  const bridges = useMessagingStore((store) => store.bridges);
  const refresh = useMessagingStore((store) => store.refresh);
  const connect = useMessagingStore((store) => store.connect);
  const disconnect = useMessagingStore((store) => store.disconnect);
  const addAllowlistAccount = useMessagingStore((store) => store.addAllowlistAccount);
  const removeAllowlistAccount = useMessagingStore((store) => store.removeAllowlistAccount);
  const setDmPolicy = useMessagingStore((store) => store.setDmPolicy);
  const respondPairing = useMessagingStore((store) => store.respondPairing);
  const sendProactive = useMessagingStore((store) => store.sendProactive);
  const statusMessage = useMessagingStore((store) => store.statusMessage);
  const error = useMessagingStore((store) => store.error);
  const [tokens, setTokens] = useState<Record<MessagingBridgeId, string>>({
    whatsapp: "",
    telegram: "",
    discord: "",
  });
  const [allowlistDrafts, setAllowlistDrafts] = useState<Record<MessagingBridgeId, string>>({
    whatsapp: "",
    telegram: "",
    discord: "",
  });
  const [busyBridge, setBusyBridge] = useState<MessagingBridgeId | null>(null);
  const [proactiveText, setProactiveText] = useState("Task complete.");
  const [proactiveBusy, setProactiveBusy] = useState(false);

  useEffect(() => {
    const id = setTimeout(() => void refresh().catch(() => undefined), 0);
    return () => clearTimeout(id);
  }, [refresh]);

  const bridgeCards = messagingBridgeOrder
    .map((bridge) => bridges.find((candidate) => candidate.id === bridge))
    .filter(Boolean);
  const anyConnected = bridgeCards.some((bridge) => bridge?.connected);

  const runBridgeAction = async (bridge: MessagingBridgeId, action: () => Promise<unknown>) => {
    setBusyBridge(bridge);
    try {
      await action();
    } catch {
      // store already captured the error message
    } finally {
      setBusyBridge(null);
    }
  };

  const handlePrimaryAction = (bridge: NonNullable<(typeof bridgeCards)[number]>) => {
    if (bridge.connected) {
      void runBridgeAction(bridge.id, () => disconnect(bridge.id));
      return;
    }
    const token = tokens[bridge.id].trim();
    void runBridgeAction(bridge.id, async () => {
      await connect(bridge.id, bridge.requiresToken ? token : undefined);
      setTokens((current) => ({ ...current, [bridge.id]: "" }));
    });
  };

  const handleAllowlistAdd = (bridge: MessagingBridgeId) => {
    const account = allowlistDrafts[bridge].trim();
    if (!account) return;
    void runBridgeAction(bridge, async () => {
      await addAllowlistAccount(bridge, account);
      setAllowlistDrafts((current) => ({ ...current, [bridge]: "" }));
    });
  };

  const handleProactive = async () => {
    const text = proactiveText.trim();
    if (!text) return;
    setProactiveBusy(true);
    try {
      await sendProactive(text);
    } catch {
      // store already captured the error message
    } finally {
      setProactiveBusy(false);
    }
  };

  return (
    <SettingsCard title="Messaging Bridges" sub="Phone and chat bridges run through the Rust-managed Node sidecar. Tokens are validated, then stored in the OS keyring — never on disk.">
      <span
        className="hidden"
        data-messaging-settings-section="true"
        data-bridge-count={bridgeCards.length}
        data-sidecar-localhost={state?.sidecar.boundToLocalhost ?? false}
        data-rust-orchestrator={state?.sidecar.rustOrchestrator ?? false}
        data-whatsapp-auth-path={state?.whatsappAuthPath ?? ""}
        data-config-path={state?.configPath ?? ""}
      />
      <div className="grid gap-3">
        {bridgeCards.map((bridge) => {
          if (!bridge) return null;
          const token = tokens[bridge.id];
          const busy = busyBridge === bridge.id;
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
            <div
              key={bridge.id}
              data-messaging-card={bridge.id}
              data-connected={bridge.connected}
              data-status={bridge.status}
              data-dm-policy={bridge.dmPolicy}
              data-pending-pairings={bridge.pendingPairings.length}
              data-token-keyring={bridge.tokenKeyringTarget ?? ""}
              data-token-returned={bridge.tokenReturnedToRenderer}
              data-managed-sidecar={bridge.managedSidecar}
              data-sidecar-localhost={bridge.sidecarBoundToLocalhost}
              data-secondary-state={bridge.secondaryStateSignal}
              className="rounded-[10px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.32)] p-3"
            >
              <div className="flex items-start gap-3">
                <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-[8px] border" style={{ borderColor: toneAlpha(tone, 0.34), background: toneAlpha(tone, 0.09), color: toneVar[tone] }}>
                  {bridge.id === "whatsapp" ? <QrCode size={14} /> : <MessageCircle size={14} />}
                </div>
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="text-[12.5px] font-semibold text-[var(--text-primary)]">{bridge.label}</span>
                    <span className="mono rounded-[6px] border px-2 py-0.5 text-[9px] font-semibold uppercase" style={{ borderColor: toneAlpha(tone, 0.3), color: toneVar[tone], background: toneAlpha(tone, 0.07) }}>
                      {bridge.secondaryStateSignal}
                    </span>
                    {bridge.connected && <span className="mono text-[10px] text-[var(--text-muted)]">{bridge.account}</span>}
                  </div>
                  {pairing && bridge.id === "whatsapp" && bridge.whatsappQr && (
                    <div className="mt-3 flex items-start gap-3" data-whatsapp-qr-display="true">
                      <WhatsappQrCanvas payload={bridge.whatsappQr} />
                      <p className="m-0 max-w-[260px] text-[11px] leading-5 text-[var(--text-secondary)]">
                        On your phone: WhatsApp → Settings → Linked Devices → Link a Device → scan this code. It rotates every ~20 seconds.
                      </p>
                    </div>
                  )}
                  {loggedOut && bridge.id === "whatsapp" && (
                    <div className="mt-2 text-[10.5px] leading-4 text-[var(--status-amber)]">
                      WhatsApp invalidated this session. Re-pair to link again.
                    </div>
                  )}
                  {bridge.id === "whatsapp" && bridge.dedicatedNumberRecommended && !bridge.connected && (
                    <div className="mt-2 text-[10.5px] leading-4 text-[var(--text-muted)]" data-whatsapp-disclaimer="true">
                      Unofficial WhatsApp Web library — small ban risk. Dedicated number recommended; never use it for bulk or outbound-first messaging.
                    </div>
                  )}
                  {bridge.requiresToken && !bridge.connected && (
                    <>
                      <div className="mt-3 max-w-[520px]">
                        <div className="relative">
                          <KeyRound size={12} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--text-muted)]" />
                          <input
                            data-messaging-token-input={bridge.id}
                            value={token}
                            type="password"
                            autoComplete="off"
                            spellCheck={false}
                            placeholder={`${bridge.label} bot token`}
                            onChange={(event) => {
                              const value = event.currentTarget.value;
                              setTokens((current) => ({ ...current, [bridge.id]: value }));
                            }}
                            onKeyDown={(event) => {
                              if (event.key === "Enter" && token.trim().length > 0 && !busy) handlePrimaryAction(bridge);
                            }}
                            className="h-8 w-full rounded-[7px] border border-[var(--border)] bg-[rgba(28,28,32,0.72)] pl-8 pr-3 text-[11px] font-semibold text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
                          />
                        </div>
                      </div>
                      {messagingTokenHint[bridge.id] && (
                        <div className="mt-1.5 max-w-[520px] text-[10.5px] leading-4 text-[var(--text-muted)]">{messagingTokenHint[bridge.id]}</div>
                      )}
                    </>
                  )}
                  <div className="mt-2 flex flex-wrap items-center gap-1">
                    {bridge.allowlist.map((account) => (
                      <span key={account} className="mono inline-flex items-center gap-1 rounded-[6px] border border-[var(--border)] px-2 py-1 text-[9.5px] text-[var(--text-secondary)]">
                        {account}
                        <button
                          type="button"
                          data-messaging-allowlist-remove={`${bridge.id}:${account}`}
                          title={`Remove ${account}`}
                          onClick={() => void runBridgeAction(bridge.id, () => removeAllowlistAccount(bridge.id, account))}
                          className="text-[var(--text-muted)] hover:text-[var(--status-red)]"
                        >
                          <X size={9} />
                        </button>
                      </span>
                    ))}
                    <button
                      type="button"
                      data-messaging-policy-toggle={bridge.id}
                      onClick={() => void runBridgeAction(bridge.id, () => setDmPolicy(bridge.id, bridge.dmPolicy === "pairing" ? "allowlist" : "pairing"))}
                      title="allowlist: only listed senders are processed. pairing: unknown senders receive a code you can approve here."
                      className="rounded-[6px] border border-[var(--border)] px-2 py-1 text-[9.5px] text-[var(--mode-accent)]"
                    >
                      policy: {bridge.dmPolicy}
                    </button>
                  </div>
                  <div className="mt-2 flex max-w-[520px] items-center gap-2">
                    <input
                      data-messaging-allowlist-input={bridge.id}
                      value={allowlistDrafts[bridge.id]}
                      placeholder={messagingAllowlistHint[bridge.id] ?? "account id"}
                      onChange={(event) => {
                        const value = event.currentTarget.value;
                        setAllowlistDrafts((current) => ({ ...current, [bridge.id]: value }));
                      }}
                      onKeyDown={(event) => {
                        if (event.key === "Enter") handleAllowlistAdd(bridge.id);
                      }}
                      className="h-7 w-[220px] rounded-[7px] border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2.5 text-[10.5px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
                    />
                    <button
                      type="button"
                      data-messaging-expand-allowlist={bridge.id}
                      disabled={allowlistDrafts[bridge.id].trim().length === 0 || busy}
                      onClick={() => handleAllowlistAdd(bridge.id)}
                      className="inline-flex h-7 items-center gap-1 rounded-[7px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] px-2 text-[10.5px] font-semibold text-[var(--accent-gold)] disabled:opacity-50"
                    >
                      <Plus size={10} /> Allow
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
                          <button
                            type="button"
                            data-messaging-pairing-approve={pending.code}
                            onClick={() => void runBridgeAction(bridge.id, () => respondPairing(bridge.id, pending.code, true))}
                            className="rounded-[6px] border px-2 py-0.5 text-[10px] font-semibold"
                            style={{ borderColor: toneAlpha("green", 0.34), color: toneVar.green, background: toneAlpha("green", 0.08) }}
                          >
                            Approve
                          </button>
                          <button
                            type="button"
                            data-messaging-pairing-deny={pending.code}
                            onClick={() => void runBridgeAction(bridge.id, () => respondPairing(bridge.id, pending.code, false))}
                            className="rounded-[6px] border px-2 py-0.5 text-[10px] font-semibold"
                            style={{ borderColor: toneAlpha("red", 0.34), color: toneVar.red, background: toneAlpha("red", 0.08) }}
                          >
                            Deny
                          </button>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
                <button
                  type="button"
                  data-messaging-primary-action={bridge.id}
                  onClick={() => handlePrimaryAction(bridge)}
                  disabled={busy || pairing || (!bridge.connected && bridge.requiresToken && token.trim().length === 0)}
                  className="inline-flex shrink-0 items-center gap-1.5 rounded-[7px] border px-2.5 py-1.5 text-[11px] font-semibold disabled:opacity-50"
                  style={{ borderColor: toneAlpha(bridge.connected ? "red" : tone, 0.34), color: toneVar[bridge.connected ? "red" : tone], background: toneAlpha(bridge.connected ? "red" : tone, 0.08) }}
                >
                  {bridge.connected ? <X size={11} /> : <Check size={11} />}
                  {actionLabel}
                </button>
              </div>
            </div>
          );
        })}
      </div>
      <SettingsRow label="Proactive test" desc="Sends a test notification to every connected bridge.">
        <div className="flex items-center gap-2">
          <input
            data-messaging-proactive-input
            value={proactiveText}
            onChange={(event) => setProactiveText(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && anyConnected && !proactiveBusy) void handleProactive();
            }}
            className="h-8 w-[220px] rounded-[7px] border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2.5 text-[11px] text-[var(--text-primary)] outline-none"
          />
          <button
            type="button"
            data-messaging-proactive-test
            disabled={!anyConnected || proactiveBusy || proactiveText.trim().length === 0}
            title={anyConnected ? undefined : "Connect a bridge first"}
            onClick={() => void handleProactive()}
            className="inline-flex h-8 items-center gap-1.5 rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.09)] px-2.5 text-[11px] font-semibold text-[var(--mode-accent)] disabled:opacity-50"
          >
            <Send size={11} /> {proactiveBusy ? "Sending..." : "Send"}
          </button>
        </div>
      </SettingsRow>
      {(statusMessage || error) && (
        <div className="mt-2 text-[11px] font-semibold" style={{ color: error ? toneVar.red : toneVar.green }}>
          {error ?? statusMessage}
        </div>
      )}
    </SettingsCard>
  );
}

function SettingsCard({ title, sub, danger = false, children }: { title: ReactNode; sub?: string; danger?: boolean; children: ReactNode }) {
  return (
    <Card danger={danger} className="mb-4 px-[18px] py-4">
      <div className="mb-3.5">
        <div className="text-[14px] font-semibold" style={{ color: danger ? toneVar.red : "var(--text-primary)" }}>
          {title}
        </div>
        {sub && <div className="mt-1 text-[11.5px] text-[var(--text-muted)]">{sub}</div>}
      </div>
      <div className="flex flex-col">{children}</div>
    </Card>
  );
}

function AutonomousModeRows() {
  const snapshot = useAutonomousModeStore((store) => store.snapshot);
  const load = useAutonomousModeStore((store) => store.load);
  const setEnabled = useAutonomousModeStore((store) => store.setEnabled);
  const setFafo = useAutonomousModeStore((store) => store.setFafo);
  const [confirmFafo, setConfirmFafo] = useState(false);
  const preferences = usePreferencesStore((store) => store.preferences);
  const agentName = preferences?.agentName?.trim() || "The agent";

  useEffect(() => {
    const id = setTimeout(() => void load(), 0);
    return () => clearTimeout(id);
  }, [load]);

  const enabled = snapshot?.enabled ?? false;
  const fafo = snapshot?.fafo ?? false;

  const onFafoToggle = () => {
    if (fafo) {
      // Turning FAFO off needs no confirmation.
      void setFafo(false);
    } else {
      setConfirmFafo(true);
    }
  };

  return (
    <>
      <SettingsRow
        label="Autonomous Mode"
        desc={`Removes per-action confirmations. ${agentName} acts on its own judgement inside the cave.`}
      >
        <span data-autonomous-mode-target className="inline-flex">
          <Toggle
            on={enabled}
            dataKey="autonomous-mode"
            label="Autonomous Mode"
            onClick={() => void setEnabled(!enabled)}
          />
        </span>
      </SettingsRow>
      {enabled && (
        <SettingsRow
          label="FAFO Mode"
          desc="Skips permission prompts for ordinary actions. Protected-boundary policy applies in Autonomous and FAFO modes."
        >
          <Toggle on={fafo} dataKey="fafo-mode" label="FAFO Mode" onClick={onFafoToggle} />
        </SettingsRow>
      )}
      {confirmFafo && (
        <FafoConfirmModal
          agentName={agentName}
          onConfirm={() => {
            setConfirmFafo(false);
            void setFafo(true);
          }}
          onCancel={() => setConfirmFafo(false)}
        />
      )}
    </>
  );
}

function FafoConfirmModal({
  agentName,
  onConfirm,
  onCancel,
}: {
  agentName: string;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  // Intentionally no backdrop-click or Escape dismissal: a FAFO opt-in must be
  // an explicit choice (Dance with the Devil / Cancel), never an accidental
  // click-away. Rendered through a portal to document.body so it is centred on
  // the viewport and blurs the whole screen, regardless of any ancestor with a
  // backdrop-filter (e.g. the composer) that would otherwise trap `fixed`.
  return createPortal(
    <div
      className="fixed inset-0 z-[120] flex items-center justify-center bg-[rgba(12,12,14,0.66)] p-4 backdrop-blur-[10px]"
      role="presentation"
    >
      <section
        data-fafo-confirm="true"
        role="dialog"
        aria-labelledby="fafo-confirm-title"
        className="w-full max-w-[520px] rounded-[12px] border border-[rgba(217,85,85,0.42)] bg-[rgba(20,20,23,0.97)] p-5 shadow-[0_22px_60px_rgba(0,0,0,0.55)] backdrop-blur-[30px]"
      >
        <div className="mb-3 mono text-[10px] font-semibold uppercase tracking-[1.4px] text-[var(--status-red)]">
          FAFO Mode
        </div>
        <h2
          id="fafo-confirm-title"
          className="m-0 mb-2 text-[16px] font-semibold text-[var(--text-primary)]"
        >
          Let {agentName} run without prompts?
        </h2>
        <p className="mb-5 text-[12.5px] leading-[1.55] text-[var(--text-secondary)]">
          {fafoWarningText(agentName)}
        </p>
        <div className="flex justify-end gap-2">
          <button
            type="button"
            data-fafo-cancel
            onClick={onCancel}
            className="rounded-[8px] border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-4 py-2 text-[12px] font-semibold text-[var(--text-secondary)]"
          >
            Cancel
          </button>
          <button
            type="button"
            data-fafo-confirm
            onClick={onConfirm}
            className="rounded-[8px] border border-[rgba(217,85,85,0.5)] bg-[rgba(217,85,85,0.12)] px-4 py-2 text-[12px] font-semibold text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.2)]"
          >
            Dance with the Devil
          </button>
        </div>
      </section>
    </div>,
    document.body,
  );
}

function SettingsRow({ label, desc, children }: { label: ReactNode; desc?: string; children: ReactNode }) {
  return (
    <div className="flex items-center gap-4 border-t border-[var(--glass-border)] py-3">
      <div className="min-w-0 flex-1">
        <div className="text-[12.5px] font-medium text-[var(--text-primary)]">{label}</div>
        {desc && <div className="mt-[3px] text-[11px] leading-[1.4] text-[var(--text-muted)]">{desc}</div>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

/// A name field bound to the persisted preferences store. Edits save on blur or
/// Enter via `updatePreferences`, so the value survives screen changes instead
/// of reverting to a hardcoded placeholder.
function PreferenceNameInput({
  field,
  label,
  placeholder,
}: {
  field: "agentName" | "userName";
  label: string;
  placeholder: string;
}) {
  const preferences = usePreferencesStore((store) => store.preferences);
  const loadPreferences = usePreferencesStore((store) => store.loadPreferences);
  const updatePreferences = usePreferencesStore((store) => store.updatePreferences);
  const storeValue = preferences?.[field] ?? "";
  const [value, setValue] = useState(storeValue);

  useEffect(() => {
    if (!preferences) void loadPreferences().catch(() => undefined);
  }, [preferences, loadPreferences]);

  // Adopt the persisted value once it loads / changes elsewhere.
  useEffect(() => {
    setValue(storeValue);
  }, [storeValue]);

  const persist = () => {
    const next = value.trim();
    if (next === storeValue.trim()) return;
    const patch = field === "agentName" ? { agentName: next } : { userName: next };
    void updatePreferences(patch).catch(() => undefined);
  };

  return (
    <input
      aria-label={label}
      data-help={`Edit ${label}.`}
      data-preference-field={field}
      value={value}
      placeholder={placeholder}
      onChange={(event) => setValue(event.currentTarget.value)}
      onBlur={persist}
      onKeyDown={(event) => {
        if (event.key === "Enter") event.currentTarget.blur();
      }}
      className="w-[200px] rounded-[7px] border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2.5 py-1.5 text-[12px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
    />
  );
}

function Segmented({
  options,
  active,
  onChange,
}: {
  options: string[];
  active: string;
  onChange?: (option: string) => void;
}) {
  return (
    <div className="flex gap-0.5 rounded-[7px] border border-[var(--border)] bg-[rgba(16,16,18,0.5)] p-[3px]">
      {options.map((option) => (
        <button
          key={option}
          type="button"
          onClick={() => onChange?.(option)}
          className="rounded-[5px] border-0 px-3 py-1 text-[11px]"
          style={{
            background: option === active ? "var(--bg-surface)" : "transparent",
            color: option === active ? "var(--text-primary)" : "var(--text-muted)",
            fontWeight: option === active ? 600 : 500,
            boxShadow: option === active ? "inset 0 0 0 1px var(--glass-border-hi)" : "none",
          }}
        >
          {option}
        </button>
      ))}
    </div>
  );
}

const ACCENT_SWATCHES: Array<{ value: AppAccentColor; label: string; tone: Tone }> = [
  { value: "orange", label: "Orange", tone: "orange" },
  { value: "blue", label: "Blue", tone: "blue" },
  { value: "purple", label: "Purple", tone: "purple" },
  { value: "green", label: "Green", tone: "green" },
  { value: "gold", label: "Gold", tone: "gold" },
];

function SwatchGroup({
  active,
  onChange,
}: {
  active: AppAccentColor;
  onChange?: (accent: AppAccentColor) => void;
}) {
  return (
    <div className="flex gap-1.5" data-accent-contrast-validation="true">
      {ACCENT_SWATCHES.map((accent) => (
        <Swatch
          key={accent.value}
          color={toneVar[accent.tone]}
          active={active === accent.value}
          label={accent.label}
          onClick={() => onChange?.(accent.value)}
        />
      ))}
    </div>
  );
}

function Swatch({
  color,
  active = false,
  label,
  onClick,
}: {
  color: string;
  active?: boolean;
  label: string;
  onClick?: () => void;
}) {
  return (
    <button
      type="button"
      title={label}
      aria-label={`${label} accent`}
      aria-pressed={active}
      data-help={`${label} accent, contrast checked for WCAG AA.`}
      data-accent-swatch={label.toLowerCase()}
      onClick={onClick}
      className="h-[30px] w-[30px] rounded-lg bg-transparent p-0"
      style={{ border: `2px solid ${active ? color : "transparent"}`, boxShadow: active ? `0 0 12px ${color}50` : "none" }}
    >
      <div className="h-full w-full rounded-md" style={{ background: color, boxShadow: `inset 0 0 0 1px ${color}80` }} />
    </button>
  );
}

function Toggle({
  on,
  onClick,
  dataKey,
  label,
}: {
  on: boolean;
  onClick?: () => void;
  dataKey?: string;
  label?: string;
}) {
  const helpLabel = label ?? dataKey ?? "setting";
  return (
    <button
      type="button"
      aria-label={helpLabel}
      aria-pressed={on}
      data-settings-toggle={dataKey}
      data-help={`Toggle ${helpLabel}.`}
      data-active={on}
      title={helpLabel}
      onClick={onClick}
      className="relative h-5 w-9 rounded-[10px] border-0 p-0"
      style={{ background: on ? toneVar.accent : "rgba(255,255,255,0.1)", boxShadow: on ? "0 0 10px rgba(var(--mode-accent-rgb),0.25)" : "none" }}
    >
      <div className="absolute top-0.5 h-4 w-4 rounded-lg bg-white transition-[left]" style={{ left: on ? 18 : 2 }} />
    </button>
  );
}

function HintsSettingsToggle() {
  const enabled = useSessionUiStore((state) => state.hintsGlobalEnabled);
  const setGlobalEnabled = useSessionUiStore((state) => state.setHintsGlobalEnabled);
  return (
    <div className="flex items-center gap-2">
      <Toggle
        on={enabled}
        dataKey="hints-global"
        label="Hints"
        onClick={() => void setGlobalEnabled(!enabled).catch(() => undefined)}
      />
      <ShowMeAroundButton source="settings" data-show-me-around-settings />
    </div>
  );
}

function ShowMeAroundButton({
  source,
  children = "Show Me Around",
  ...buttonProps
}: {
  source: string;
  children?: ReactNode;
} & ButtonHTMLAttributes<HTMLButtonElement>) {
  const showMeAround = useSessionUiStore((state) => state.showMeAround);
  return (
    <button
      type="button"
      {...buttonProps}
      onClick={(event) => {
        buttonProps.onClick?.(event);
        void showMeAround(source).catch(() => undefined);
      }}
      className={cn(
        "rounded-[7px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.07)] px-2.5 py-1.5 text-[11px] font-semibold text-[var(--accent-gold)]",
        buttonProps.className,
      )}
    >
      {children}
    </button>
  );
}

function PermsList() {
  const standing = usePermissionStore((state) => state.standing);
  const security = usePermissionStore((state) => state.security);
  const initialize = usePermissionStore((state) => state.initialize);
  const revokeStanding = usePermissionStore((state) => state.revokeStanding);
  const perms = Object.entries(standing).sort(([left], [right]) => left.localeCompare(right));

  useEffect(() => {
    const id = setTimeout(() => void initialize().catch(() => undefined), 0);
    return () => clearTimeout(id);
  }, [initialize]);

  return (
    <div className="flex flex-col gap-1.5">
      {security?.degraded && (
        <div data-permission-degraded="true" className="rounded-[9px] border border-[rgba(217,144,58,0.3)] bg-[rgba(217,144,58,0.08)] px-3 py-2 text-[11px] font-semibold text-[var(--status-amber)]">
          Standing permissions are unavailable while the permission broker is degraded.
        </div>
      )}
      {perms.length === 0 && (
        <div data-standing-permission-empty="true" className="rounded-[9px] border border-[var(--border)] bg-[rgba(28,28,32,0.4)] px-3 py-2.5 text-[11px] font-semibold text-[var(--text-muted)]">
          No standing permissions granted.
        </div>
      )}
      {perms.map(([actionType, perm]) => (
        <div key={actionType} data-standing-permission-row={actionType} className="flex items-center gap-3 rounded-[9px] border border-[var(--border)] bg-[rgba(28,28,32,0.4)] px-3 py-2.5">
          <span
            className="mono rounded px-[7px] py-0.5 text-[9px] font-semibold uppercase tracking-[0.5px]"
            style={{
              background: "rgba(201,168,76,0.13)",
              color: toneVar.gold,
            }}
          >
            standing
          </span>
          <span className="mono w-[76px] text-[11px] font-semibold text-[var(--text-primary)]">{perm.scope}</span>
          <span className="mono min-w-0 flex-1 truncate text-[11px] text-[var(--text-secondary)]" title={actionType}>{actionType}</span>
          <span className="mono text-[10px] text-[var(--text-muted)]">granted {new Date(perm.grantedAt).toLocaleString()}</span>
          <button
            className="rounded-md border border-[rgba(217,85,85,0.25)] bg-transparent px-2.5 py-1 text-[10.5px] font-semibold text-[var(--status-red)]"
            onClick={() => void revokeStanding(actionType)}
          >
            Revoke
          </button>
        </div>
      ))}
    </div>
  );
}

function DangerButton({
  children,
  filled = false,
  ...buttonProps
}: { children: ReactNode; filled?: boolean } & ButtonHTMLAttributes<HTMLButtonElement>) {
  return (
    <button
      {...buttonProps}
      className={cn("rounded-lg border px-3.5 py-1.5 text-[11.5px] font-semibold", buttonProps.className)}
      style={{
        background: filled ? "rgba(217,85,85,0.08)" : "transparent",
        borderColor: "rgba(217,85,85,0.33)",
        color: toneVar.red,
        ...buttonProps.style,
      }}
    >
      {children}
    </button>
  );
}

export default App;
