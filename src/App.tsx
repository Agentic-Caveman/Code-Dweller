import { AnimatePresence, motion } from "framer-motion";
import {
  Activity,
  useCallback,
  useEffect,
  useLayoutEffect,
  memo,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ButtonHTMLAttributes,
  type ChangeEvent,
  type CSSProperties,
  type DragEvent,
  type FormEvent,
  type KeyboardEvent,
  type MouseEvent,
  type PointerEvent as ReactPointerEvent,
  type MutableRefObject,
  type RefObject,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import { useShallow } from "zustand/react/shallow";
import { emit, listen as listenTauriEvent } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { openPath } from "@tauri-apps/plugin-opener";
import { ChatTimelineBubble, type ChatTimelineBubblePart } from "./components/chat/ChatTimelineBubble";
import { ForegroundDialog } from "./components/ui/ForegroundDialog";
import { SmartPasteTextPreview } from "./components/chat/SmartPasteTextPreview";
import { smartPasteVisiblePreview } from "./lib/smartPastePresentation";
import { openUrlInSessionBrowser } from "./lib/openSessionBrowserUrl";
import { openReasoningCenterStage } from "./stores/centerStageStore";
import { ChatMessageMarkdown } from "./components/chat/ChatMessageMarkdown";
import { SessionGoalStrip } from "./components/chat/SessionGoalStrip";
import { SessionBridgeTags } from "./components/messaging/SessionBridgeTags";
import { messagingBindSession } from "./ipc/messaging";
import { useMessagingStore } from "./stores/messagingStore";
import { bridgeSenderName } from "./lib/bridgeSenderNames";
import { composerTimelineClearance } from "./lib/composerTimelineClearance";
import { isLegacyGoalNotice } from "./lib/sessionGoalTimer";
import { executionModelSwitchHistory, listenExecutionEvents, type ModelSwitchProvenance } from "./ipc/executionStream";
import { modelSwitchPresentation } from "./lib/modelSwitchPresentation";
import { modelSwitchInsertionIndex } from "./lib/modelSwitchTimeline";
import { hostEvidencePresentation } from "./lib/hostEvidencePresentation";
import { failedPulseRunsForSession, pulseFailureSummary } from "./lib/pulseFailureTimeline";
import { MessageTimestamp } from "./components/chat/MessageTimestamp";
import { ChatComposerEditor, type ChatComposerEditorHandle } from "./components/chat/composer/ChatComposerEditor";
import { isComposerBackgroundTarget } from "./components/chat/composer/composerFocusPolicy";
import { activeAgentMention, type MentionAgent } from "./lib/agentMentions";
import {
  ArrowDown,
  ArrowUp,
  ArchiveRestore,
  ArrowLeftRight,
  Brain,
  Boxes,
  Check,
  ClipboardPaste,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  CircleHelp,
  Clock,
  Code2,
  Copy,
  Cpu,
  Diff,
  Download,
  ExternalLink,
  FileText,
  Folder,
  Globe,
  FolderPlus,
  GitBranch,
  Ghost,
  Grid2X2,
  History,
  Layers,
  LayoutList,
  ListTree,
  Lock,
  Mic,
  Minus,
  Pause,
  PanelLeftClose,
  PanelLeftOpen,
  PenLine,
  Play,
  MoreHorizontal,
  MoreVertical,
  Plus,
  Pencil,
  RefreshCw,
  Search,
  Settings,
  Shield,
  Sparkles,
  Star,
  MessageCircle,
  Trash2,
  Upload,
  Volume2,
  VolumeX,
  X,
  Zap,
  type LucideIcon,
} from "lucide-react";
import { clampPanelWidth, sessionUiSnapshotForSession, useSessionUiStore } from "./stores/sessionUiStore";
import { WritableFolderExplorer } from "./components/WritableFolderExplorer";
import { useSessionRuntimeStore } from "./stores/sessionRuntimeStore";
import {
  attachSessionContext,
  useSessionContextEntry,
} from "./stores/sessionContextStore";
import { useWorkshopStore, type WorkshopTab } from "./stores/workshopStore";
import { ensurePulseSubscription, usePulseStore } from "./stores/pulseStore";
import { browserStatusFor, useBrowserActivityStore, type BrowserActivityStatus } from "./stores/browserActivityStore";
import type { SoulView } from "./ipc/souls";
import type { SkillSummary } from "./ipc/skills";
import { skillsDelete } from "./ipc/skills";
import { extensionsPluginSkillSetIncluded, type ExtensionEntry } from "./ipc/extensions";
import { buildExtensionModelContent, type ExtensionContextPayload } from "./stores/chatHistoryStore";
import { insertStagedExtensionToken, replaceStagedExtensionRange, useExtensionsStore, type StagedExtensionReference } from "./stores/extensionsStore";
import type { Pulse as PulseRecord, PulseBehaviorDescriptor, PulseCreateInput, PulseUpdateInput, PulseModelRoutingEntry, PulseMode } from "./ipc/pulse";
import { sessionLoopCreate, sessionLoopList, sessionLoopStop } from "./ipc/sessionLoops";
import {
  registerComposerDraftSurface,
  newSessionDraftKeyForStore,
  useComposerDraftStore,
} from "./stores/composerDraftStore";
import { useFastModelsStore } from "./stores/fastModelsStore";
import { useFavoritesStore } from "./stores/favoritesStore";
import { useZoomStore } from "./stores/zoomStore";
import { createOwnedSurfaceFocusRegistry } from "./lib/ownedSurfaceFocus";
import { WorkFinishedElsewhereToast } from "./components/WorkFinishedElsewhereToast";
import { backgroundTaskForRoute, routeForAttention, type AttentionRoute } from "./lib/attentionRouting";
import { shouldNotifyAttention } from "./lib/attentionNotificationPolicy";
import { isAgentRunEvidenceArtifact } from "./components/chat/AgentRunEvidenceCard";
import {
  listSessionAttention,
  listSessionAttentionMany,
  markSessionAttentionRead,
  type AttentionRecord,
} from "./ipc/sessionAttention";
import { ensureAskUserSubscription, useAskUserStore } from "./stores/askUserStore";
import { useSessionAttentionStore } from "./stores/sessionAttentionStore";
import {
  focusMainWindow,
  listenForCompletionNotificationActions,
  notifyCompletion,
} from "./lib/completionNotifications";

import {
  addProject,
  discardMainWorktree,
  integrateMainChanges,
  loadSession,
  listProjects,
  getSessionTrashSettings,
  removeProject,
  reorderProjects,
  pickProjectRootFolder,
  sessionWorkspaceStatus,
  setSessionWorkspacePolicy,
  updateSessionOrganization,
  type MainFinalizationOutcome,
  type ProjectRecord,
  type SessionMetadata,
  type SessionWorkspaceStatus,
  type TrashSessionMetadata,
  listenSessionInboxChanged,
  sessionExecutionStop,
  sessionExecutionResume,
} from "./ipc/sessions";
import { useTts } from "./hooks/useTts";
import { useTtsPlaybackStore, initTtsPlaybackFinishedListener } from "./stores/ttsPlaybackStore";
import { getSpokenText } from "./lib/speechRewrite";
import { withoutReasoning } from "./lib/toolTimeline";
import { startMicCapture, type MicCapture } from "./lib/micCapture";
import { initBridgeChatRouter } from "./lib/bridgeChatRouter";
import { describeError } from "./lib/describeError";
import { SttWaveIndicator } from "./components/chat/SttWaveIndicator";
import { ModelChangeGateModal } from "./components/chat/ModelChangeGateModal";
import { useSessionTrash } from "./hooks/useSessionTrash";
import { useDataPortability } from "./hooks/useDataPortability";

import { cx as cxShared } from "./lib/cn";
import { ErrorNotification } from "./components/ErrorNotification";
import { QuotaResetRetryRuntime } from "./components/QuotaResetRetryRuntime";
import { useQuotaResetRetryStore } from "./stores/quotaResetRetryStore";
import { useComposerSuggestionStore } from "./stores/composerSuggestionStore";
import { PlanResumeSelector, resumablePlanCandidates } from "./components/PlanResumeSelector";
import { listBackgroundCommandJobs } from "./ipc/backgroundCommandJobs";

import { FirstRunFlow } from "./components/FirstRunFlow";
import { AppTitleBar } from "./components/AppTitleBar";
import "./components/NavigationSidebar.css";
import { AppUpdateRuntime, AppUpdateSettingsCard } from "./components/AppUpdateRuntime";
import { HintEngine } from "./components/HintEngine";
import { AutonomousPreApprovalPanel } from "./components/AutonomousPreApprovalPanel";
import { ProtectedBoundaryPolicyPanel } from "./components/ProtectedBoundaryPolicyPanel";
import { AccessibilityRuntime } from "./components/AccessibilityRuntime";
import { BrowserPanePanel } from "./components/BrowserPanePanel";
import { suppressNativeSurfaces } from "./lib/nativeOverlaySuppression";
import { CenterStageCard } from "./components/CenterStageCard";
import { PaintOverlay } from "./components/paintings/PaintOverlay";
import { SharedImageViewer } from "./components/chat/SharedImageViewer";
import { ChatAttachmentGallery } from "./components/chat/ChatAttachmentGallery";
import { SentTextAttachmentChips } from "./components/chat/SentTextAttachmentChips";
import { CaveWallView } from "./components/paintings/CaveWallView";
import { BuiltInConsolePanel } from "./components/BuiltInConsolePanel";
import { PermissionPrompt, PermissionPromptCard } from "./components/PermissionPrompt";
import { AskUserPrompt } from "./components/AskUserPrompt";
import { AdditionalWritableLocationsDialog } from "./components/AdditionalWritableLocationsDialog";
import { TRACKED_FOLDER_ADD_TITLE, TrackedFoldersSection, useTrackedFolders } from "./components/TrackedFoldersSection";
import { addAdditionalWritableLocation, listAdditionalWritableLocations, removeAdditionalWritableLocation, WRITABLE_LOCATIONS_CHANGED, type AdditionalWritableLocation } from "./ipc/workspaceLocations";
import { WorkspaceIsolationControls } from "./components/WorkspaceIsolationControls";
import { ContainmentSetting, CONTAINMENT_SETTING_COPY } from "./components/ContainmentSetting";
import { IntegratedShellSetting } from "./components/IntegratedShellSetting";
import {
  containmentGetState,
  containmentSetEnabled,
  integratedShellSet,
  type IntegratedShell,
  type ContainmentState,
} from "./ipc/containment";
import {
  requestCaptureClear,
  requestCaptureGetState,
  requestCaptureUpdateSettings,
  type RequestCaptureRetention,
  type RequestCaptureState,
} from "./ipc/requestCapture";
import { FlintGrantCard } from "./components/FlintGrantCard";
import { PulsePanel as LivePulsePanel, PulseModelRoutingPicker, PulseInteractionModePicker, pulseModelRoutingFrom } from "./components/PulsePanel";
import { SoulModelPreferencePicker } from "./components/SoulModelPreferencePicker";
import { SecurityTamperBanner } from "./components/SecurityTamperBanner";
import { SecretVaultRecoveryBanner } from "./components/SecretVaultRecoveryBanner";
import { WorkspaceAuthorityRecoveryBanner } from "./components/WorkspaceAuthorityRecoveryBanner";
import { TransactionRecoveryBanner } from "./components/TransactionRecoveryBanner";
import { SessionSecurityBanner } from "./components/SessionSecurityBanner";
import { PlaintextSecretConfirmHost } from "./components/PlaintextSecretConfirm";
import { AgentRunSurface } from "./components/agents/AgentRunSurface";
import { WorkspaceCard } from "./components/WorkspaceCard";
import { DiffViewSelect } from "./components/DiffViewSelect";
import { diffViewStats, isSessionDiffView } from "./lib/diffView";
import { latestTurnReview } from "./lib/diffReview";
import {
  BACKGROUND_TASK_OPEN_EVENT,
  BackgroundTasksSection,
  queueBackgroundTaskOpen,
  subscribePendingBackgroundTaskOpens,
  takePendingBackgroundTaskOpen,
  type BackgroundTaskOpenDetail,
} from "./components/BackgroundTasksSection";
import { WorkspaceGitModal, useWorkspaceGitEntry } from "./components/WorkspaceGitModal";
import { ContributionIssueModal } from "./components/ContributionIssueModal";
import { AgentRunOperationalPanel } from "./components/agents/AgentRunOperationalPanel";
import { agentRunRosterFor, agentRunsFor, useAgentRunStore } from "./stores/agentRunStore";
import {
  acceptAgentRun,
  canStopRun,
  canTakeoverRun,
  completeTakeoverAgentRun,
  discardAgentRun,
  discardStoppedAgentRun,
  discardTakeoverAgentRun,
  isActivelyRunningRun,
  listAgentRuns,
  loadAgentRunContext,
  loadSessionWorkspaceContext,
  messageAgentRun,
  runStatusLabel,
  stopAgentRun,
  takeoverDependencyBlockers,
  settleTakeoverFailedChild,
  takeoverAgentRun,
  type AgentRunContext,
  type AgentRunSession,
  type RunStatus,
  type TakeoverDependencyBlocker,
} from "./ipc/agentRuns";
import { failedSharedTakeoverChildren, takeoverActionErrorGroupId } from "./lib/takeoverRecovery";
import { LogsWorkspace } from "./components/LogsWorkspace";
import { ActiveModelIndicator, shortModelId } from "./components/ActiveModelIndicator";
import { ProviderLogo } from "./components/model/ProviderLogo";
import newSessionCaveLogo from "./assets/new-session-cave-feathered.png";
import emptyChatWordmark from "../assets/readme/code-dweller-wordmark.png";
import { useModelPresentation, activeModelLogo } from "./models/modelPresentation";
import { ModelControlCenter, MODEL_CONTROL_TAB_EVENT, type ModelControlIntegrationSectionId } from "./components/ModelControlCenter";
import { ComposerModelPicker, type ComposerModelRole } from "./components/chat/ComposerModelPicker";
import { canonicalModelKey, type CanonicalModel } from "./models/modelCatalog";
import { SUBSCRIPTION_CATALOG_PROVIDERS, subscriptionCatalogSources, subscriptionConfirmedSources } from "./models/subscriptionCatalogSources";
import { useModelCatalogStore } from "./models/modelCatalogStore";
import { modeForWidth, type ComposerControlLayoutMode } from "./components/chat/composer/composerControlLayout";
import { contextRingMetrics } from "./components/chat/contextMetrics";

// Parse the backend-delivered workflow milestone artifact into the generic
// chat artifact descriptor. Malformed payloads render nothing rather than a
// broken row.
import { TokenCounter } from "./components/chat/TokenCounter";
import { resolveContextProjection } from "./components/chat/contextOccupancy";
import { Button } from "./components/ui/Button";
import { Card } from "./components/ui/Card";
import { MarkdownView } from "./components/ui/MarkdownView";
import { ArtifactsTab } from "./components/ArtifactsTab";
import { Dropdown } from "./components/ui/Dropdown";
import { Menu } from "./components/ui/Menu";
import { PanelHeader } from "./components/ui/PanelHeader";
import { PopMotion } from "./components/ui/PopMotion";
import { SessionCard } from "./components/ui/SessionCard";
import { toneAlpha, toneVar, type Tone } from "./components/ui/tones";
import type { AppAccentColor, AppDensity, AutoCompactThreshold } from "./ipc/boot";
import {
  DEFAULT_THEME_PRESET,
  THEME_PRESETS,
  THEME_TOKEN_NAMES,
  isThemePresetId,
  loadThemePreset,
} from "./lib/themePresets";
import {
  displayLocalReasoningChoice,
  displayReasoningEffort,
  localReasoningLabel,
  reasoningAutoDescription,
  reasoningEffortLabel,
  reasoningPickerOptions,
  reasoningSelectionForControl,
  reasoningToggleDescription,
  resolveReasoningCapabilityView,
  type LocalReasoningCapability,
  type ReasoningEffort,
} from "./lib/reasoningEfforts";
import {
  buildWorkstationMenuItems,
  type WorkstationMenuAction,
} from "./components/workstationMenuModel";
import { buildWorkspaceTreeNodes, filterWorkspaceTreeNodes, isFolderExpanded, toggleFolderExpansion, workspaceDirectoryEntriesToNodes, type WorkspaceTreeFileNode, type WorkspaceTreeNode } from "./lib/workspaceTreeModel";
import { branchEntries, canOfferCreateBranch, checkoutTargetFor, filterBranches, type BranchListEntry } from "./lib/gitBranchModel";
import { modeTheme } from "./lib/modeTheme";
import { followChatBottomAfterLayout } from "./lib/chatScrollFollow";
import { modeExperiencePolicy } from "./lib/interactionModePolicy";
import {
  classifyRun,
  projectInputs,
  projectSources,
  projectWorkspacePanel,
  evidenceDisposition,
  toWorkspaceRunInput,
  workspaceMenuActions,
  workspaceToggleAttention,
  type LoadState,
  type WorkspaceAttention,
  type WorkspaceMenuAction,
  type WorkspaceMenuActionId,
  type WorkspacePanelSection,
  type WorkspaceRowAction,
  type WorkspaceTruthInput,
} from "./lib/workspacePanelProjection";
import { deliverableFromPath, isDocumentDeliverable, pathIdentity } from "./lib/deliverableArtifacts";
import { trackedFoldersAdd } from "./ipc/trackedFolders";
import { hasTauriRuntime } from "./ipc/tts";
import { useWorkspaceDisclosureStore, workspaceDisclosureFor } from "./stores/workspaceDisclosureStore";
import { formatGenerationDuration, formatTokenCount } from "./lib/chatGenerationMetrics";
import { createAttachedWorkerGenerationMetrics } from "./lib/attachedWorkerGenerationMetrics";
import { formatTurnPerformanceFooter, turnPerformanceFooter } from "./lib/turnPerformanceModel";
import { metricsForSession, useLiveGenerationMetricsStore } from "./stores/liveGenerationMetricsStore";
import { userMessageDisplay } from "./lib/chatMessageDisplay";
import {
  closePanel,
  detachPanel,
  dockDetachedPanelIntoCurrentWorkstation,
  listenForPanelDockRequests,
  loadAllPanelBounds,
  openPanelDocked,
  isWorkspaceHostedPanel,
  workspaceHostedKind,
  persistPanelSessionState,
  persistWorkspaceDisclosure,
  loadWorkspaceDisclosure,
  requestDockFromDetached,
  restoreDetachedPanels,
} from "./panels/panelController";
import { PANEL_CONFIG, PANEL_IDS, isPanelId, type PanelId } from "./panels/types";
import {
  buildSlashPalette,
  composerSlashSubmission,
  dispatchComposerSlashSubmission,
  displayExtensionName,
  extractActiveInvocationToken,
  extractActiveSlashToken,
  findEmbeddedSlashCommands,
  qualifiedExtensionName,
  resolveSlashCommand,
  skillSlashCommandDefinitions,
  type SlashCommandContext,
  type ComposerSlashProgress,
  type SlashCommandDefinition,
  type SlashLoopEntry,
  type SlashPaletteItem,
  type SlashSkillEntry,
} from "./lib/slashCommands";
import { slashRecordRuntimeEvent } from "./ipc/slash";

import { globalRunPermissionPrompts, permissionRequestsForSession, usePermissionStore, type PermissionRequestEvent } from "./stores/permissionStore";
import { usePermissionSurfaceRegistry } from "./stores/permissionSurfaceRegistry";
import { usePreferencesStore } from "./stores/preferencesStore";
import { planProjectionForSession, usePlanArtifactStore } from "./stores/planArtifactStore";
import { CodeModeStoreProvider, useCodeModeStoreForSurface, useOwnedCodeModeStore } from "./stores/codeModeContext";
import { useWorkspaceCodeHydration } from "./hooks/useWorkspaceCodeHydration";
import { sameWorkspacePath } from "./lib/workspacePathIdentity";
import { ensureWorkspaceSelectionOwner, codeModeStoreForSessionId, findCodeModeStore } from "./stores/codeModeStore";
import type { WorkspaceGitBranches } from "./ipc/codeMode";
import { openSessionStore, shouldRenderChatMessage } from "./stores/chatHistoryStore";
import { positionChatTimelineNotices, visibleChatCommandNotice } from "./lib/chatTimelineOrdering";
import { shouldDismissSessionsDrawerPointer } from "./lib/sessionDrawerDismiss";
import {
  focusedSessionId,
  allLiveChatHistoryStores,
  subscribeToLiveChatHistoryStores,
  useFocusedSessionId,
  useFocusedSessionStore,
  useSurfaceChatStore,
  useSurfaceFocusStore,
  storeRenderedBySurface,
} from "./stores/surfaceFocusStore";
import {
  createSessionInFocusedSurface,
  assertCanCreateOrdinarySessionFromSurface,
  cachedSessionCatalog,
  deleteAllSessionsFromCatalog,
  deleteSessionFromCatalog,
  invalidateSessionCatalog,
  listSessionCatalog,
  openSessionInFocusedSurface,
  useSessionListRefreshToken,
} from "./stores/sessionCatalog";
import { workspaceRootForNewSession } from "./lib/sessionWorkspaceRoot";
import { rootLabel, workspacePrimaryLabel } from "./lib/workspaceIdentity";
import { recentProjects, type RecentProject } from "./lib/recentProjects";
import { detectProjectLanguages, type LanguageKey } from "./lib/projectLsp";
import { attentionSessionLabel } from "./lib/attentionSessionLabel";
import { closeWorkstationView, createSessionInCleanWorkstation, createSessionInWorkstation, focusWorkstationView, initializeWorkstation, openSessionInCleanWorkstation, openSessionInWorkstation } from "./stores/workstationSessions";
import {
  codeModeReadWorkspaceFile,
  codeModeWorkspaceDirectory,
  codeModeWorkspaceFileSearch,
  codeModeWorkspaceTree,
  type WorkspaceDirectoryEntry,
  type WorkspaceFileEntry,
  type WorkspaceFileSearchResult,
  type WorkspaceTree,
} from "./ipc/codeMode";
import { measureSetActiveView, useTransitionLifecycle } from "./diagnostics/transitionInstrumentation";

import {
  finalAssistantContent,
  getStreamingMessageProvider,
  notifyStreamingMessage,
  useStreamingMessageStore,
} from "./stores/streamingMessageStore";
import { useInferenceStreamStore } from "./stores/inferenceStreamStore";
import {
  listenForAssistantRenderSegmentRoll,
} from "./lib/assistantRenderSegments";
import {
  rollAttachedAssistantMessages,
  settleAssistantMessageList,
} from "./lib/assistantTurnLifecycle";
import { createWorkerRunRequestFollower } from "./lib/workerRunRequestFollower";
import {
  convergeWorkerTranscript,
  mergeWorkerTranscriptIncrementally,
  registerWorkerDurableIndexes,
} from "./lib/workerTranscriptReconciliation";




import {
  createChatHistoryStore,
  rememberInteractionMode,
  createChatMessageId,
  buildQueuedAttachmentModelContent,
  persistImageAttachmentsForSession,
  rollbackImageAttachmentsForSession,
  serializeSmartPasteAttachment,
  allChatHistoryStores,
  PAINTING_NEEDS_VISION_MESSAGE,
  SMART_PASTE_NO_MODEL_SUMMARY_ERROR,
  SMART_PASTE_THRESHOLD,
  findChatHistoryStore,
  isModeSwitchNotice,
  restoreSessionMessage,
  type ChatHistoryStoreHook,
  type InteractionMode,
  type ChatTimelineMessage,
  type SmartPasteAttachment,
  ensureUiModelActionSessionId,
  uiModelActionSessionId,
} from "./stores/chatHistoryStore";
import { workstationPanelLabel, workstationSurfaceDisplayName } from "./stores/workstationSurfaceLabels";
import { LiveDiffPanel } from "./components/LiveDiffPanel";
import { CodePanel } from "./components/CodePanel";
import {
  loadCatalogMainDisplayNames,
  resolveWorkstationSurfaceRunOwners,
} from "./stores/workstationOwnershipHydration";
import { prepareAttachmentsForSend } from "./lib/ragUtils";
import {
  ChatHistoryStoreProvider,
  useChatHistoryStoreForSurface,
} from "./stores/chatHistoryContext";
import {
  FocusedSurfacePanelProviders,
  SessionPanelProviders,
} from "./stores/surfacePanelProviders";
import {
  WORKSTATION_LAYOUT_ID,
  closeSessionWorkspaceSurface,
  openSessionWorkspaceSurface,
  sessionPanelSurfaceId,
  sessionSurfaceRoutingId,
  sessionWorkspaceHasSurface,
  defaultWorkspaceLayout,
  useWorkspaceLayoutStore,
  workspaceLayoutGeometry,
  workspaceSurfaces,
  type WorkspaceDropZone,
  type WorkspaceSurfaceKind,
} from "./stores/workspaceLayoutStore";
import { openAgentRunSource } from "./lib/openAgentRunSource";

import { isStreamResetToken, listenInferenceTimings, listenFrontierUsageRecorded, type TurnPerformance } from "./ipc/inference";
import { useAutonomousModeStore, deriveMode, autonomousSnapshotForSession } from "./stores/autonomousModeStore";
import { PermissionsChip, FafoConfirmModal } from "./components/chat/PermissionsChip";
import { StatusDot } from "./components/ui/StatusDot";
import { useDismissableMenu } from "./lib/useDismissableMenu";
import { WorkerAuthorityProvider } from "./stores/workerAuthorityContext";
import { useModelControlStore } from "./stores/modelControlStore";
import { useActiveModelStore, useActiveModelPoller, useActiveModelStatus } from "./stores/activeModelStore";
import { ensureSubscriptionStatusSubscription, useSubscriptionStore } from "./stores/subscriptionStore";
import { useFrontierStore } from "./stores/frontierStore";
import { inferenceActivateFrontierModel, inferenceActivateSubscriptionModel, inferenceGetSessionReasoningEffort } from "./ipc/inference";
import "./App.css";

/**
 * Opens the Live Diff surface for a session.
 *
 * Every "take me to the changes" affordance — the composer's review chip, the
 * project tree's scope action — routes through here. They used to open the
 * viewport and then nudge it onto a Live Diff tab, which meant the reader lost
 * whatever the viewport was showing; Live Diff is its own surface now, so it
 * opens beside the rest instead of replacing it.
 */
function openLiveDiffSurface(sessionId: string): void {
  openSessionWorkspaceSurface(sessionId, {
    id: "diff",
    kind: "diff",
    title: workstationPanelLabel("diff"),
  });
}

/**
 * Opens the Code surface for a session.
 *
 * Selecting a file used to open the agent viewport and switch it to a Code
 * tab, bringing the run binding, the task list and four unrelated tabs with
 * it. Reading a file is its own surface now, so the file opens in that.
 */
function openCodeSurface(sessionId: string): void {
  openSessionWorkspaceSurface(sessionId, {
    id: "files",
    kind: "files",
    title: workstationPanelLabel("files"),
  });
}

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

interface ChatSurfaceAdapter {
  kind: "subagent";
  label: string;
  sendMessage: (content: string, options?: { attachments?: SmartPasteAttachment[]; modelContent?: string; modelContentPrepared?: boolean }) => Promise<unknown>;
  stopActive: () => Promise<boolean>;
  steerActive: (content: string) => Promise<boolean>;
  sendSkillMessage?: (
    skill: { id: string; name: string; content: string },
    args: string,
    visible?: string,
  ) => Promise<void>;
}

const cn = cxShared;
const EMPTY_SUBSCRIPTION_MODELS: [] = [];
const EMPTY_EXTENSION_ENTRIES: ExtensionEntry[] = [];
const EMPTY_STAGED_EXTENSION_REFERENCES: StagedExtensionReference[] = [];

const modeIcons: Record<ChatMode, LucideIcon> = {
  caveman: MessageCircle,
  agentic: Grid2X2,
  code: Code2,
};

// Single persistent rail used everywhere. Tools is gone: it had been reduced
// to one entry, Sessions, which the rail already offers a tab of its own.
const navItems = [
  { id: "dashboard", icon: Grid2X2, label: "Dashboard" },
  { id: "chat", icon: MessageCircle, label: "Chat" },
  { id: "sessions", icon: History, label: "Sessions" },
  { id: "logs", icon: ListTree, label: "Runtime Logs" },
  { id: "models", icon: Boxes, label: "Model Control Center" },
  { id: "workshop", icon: Layers, label: "Cave Workshop" },
  { id: "paintings", icon: PenLine, label: "Cave Paintings" },
];

const navGroups = [
  { heading: null, items: navItems.slice(0, 1) },
  { heading: "Conversations", items: navItems.slice(1, 3) },
  { heading: "Operations", items: navItems.slice(3, 4) },
  { heading: "Build & Create", items: navItems.slice(4) },
];

const NAV_COLLAPSED_KEY = "code-dweller:navigation-collapsed";
const NAV_EXPANDED_WIDTH = "244px";
const NAV_COLLAPSED_WIDTH = "60px";

function initiallyCollapsedNavigation(): boolean {
  try {
    return localStorage.getItem(NAV_COLLAPSED_KEY) === "true";
  } catch {
    return false;
  }
}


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

  // The palette is applied as inline custom properties rather than a stylesheet
  // block per theme: the values come from a Shiki theme loaded on demand, so
  // there is nothing to author ahead of time. Clearing the properties first is
  // what makes "Code Dweller" work — with nothing set, :root's own tokens show
  // through, so the app's palette is the absence of an override rather than a
  // copy of it that could drift.
  const colorTheme = preferences?.colorTheme ?? DEFAULT_THEME_PRESET;
  useEffect(() => {
    let cancelled = false;
    const root = document.documentElement;
    const clear = () => THEME_TOKEN_NAMES.forEach((name) => root.style.removeProperty(name));
    root.setAttribute("data-color-theme", colorTheme);
    if (!isThemePresetId(colorTheme) || colorTheme === DEFAULT_THEME_PRESET) {
      clear();
      return;
    }
    void loadThemePreset(colorTheme)
      .then((tokens) => {
        if (cancelled || !tokens) return;
        clear();
        for (const [name, value] of Object.entries(tokens)) root.style.setProperty(name, value);
      })
      .catch((error) => {
        console.error("[theme] failed to load palette:", colorTheme, error);
      });
    return () => {
      cancelled = true;
    };
  }, [colorTheme]);

  return null;
}

const ownedSurfaceFocus = createOwnedSurfaceFocusRegistry();

/// B2: prompts raised by delegated runs, actionable from anywhere. The
/// permission's owner is still the run session - approvals resolve against
/// it - but a worker should not have to be the on-screen tab for its prompt
/// to be answerable. The active session's own prompts keep rendering in
/// context, so one pending permission is exactly one visible prompt.
function GlobalRunPermissionPrompts() {
  const requestsBySession = usePermissionStore((state) => state.requestsBySession);
  const respondToPermission = usePermissionStore((state) => state.respond);
  useEffect(() => {
    // Keep the existing agent permission listener. Never start operator LSP
    // downloads or display a project-setup approval banner on app startup.
    void usePermissionStore.getState().initialize(null).catch((error) =>
      console.error("Could not initialize the app permission listener", error));
  }, []);
  // App-level prompt layer: it renders prompts only for sessions with no
  // mounted in-context surface. A worker pane can be open without focused, and
  // its own PermissionPrompt still renders there; excluding only the focused
  // session would show the same request twice.
  const sessionId = useFocusedSessionId();
  const mountedBySession = usePermissionSurfaceRegistry(
    (state) => state.mountedBySession,
  );
  const sessionsWithMountedPrompt = useMemo(
    () => new Set(Object.keys(mountedBySession)),
    [mountedBySession],
  );
  const prompts = useMemo(
    () => [...globalRunPermissionPrompts(
      { requestsBySession },
      sessionId,
      sessionsWithMountedPrompt,
    )],
    [requestsBySession, sessionId, sessionsWithMountedPrompt],
  );
  if (prompts.length === 0) return null;
  return createPortal(
    <div
      data-global-run-permissions="true"
      className="pointer-events-auto fixed bottom-4 left-1/2 z-[95] flex w-[min(560px,92vw)] -translate-x-1/2 flex-col gap-2"
    >
      {prompts.map((request: PermissionRequestEvent) => (
        <div
          key={request.requestId}
          data-run-permission-session={request.sessionId}
          className="rounded-overlay border border-[rgba(var(--mode-accent-rgb),0.35)] bg-[rgba(12,12,14,0.92)] px-4 py-3 shadow-[0_10px_28px_rgba(0,0,0,0.24)]"
        >
          <div className="mb-1 flex items-center gap-2">
            <span className="mono text-label font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]">
              {request.runDisplayName ?? "Delegated run"}
            </span>
            <span className="text-meta text-[var(--text-muted)]">delegated run — waiting for your approval</span>
          </div>
          <PermissionPromptCard
            activeRequest={request}
            respondToPermission={respondToPermission}
            queuePosition={1}
            queueTotal={1}
          />
        </div>
      ))}
    </div>,
    document.body,
  );
}

/**
 * One app-wide durable-inbox driver.
 *
 * A worker completion may target a Main chat that is not currently mounted,
 * and a Main->worker correction may target a run pane that is visible but not
 * focused. Delivery therefore cannot depend on one particular ChatTimeline
 * component being alive. Resolve the owning per-session store, reconcile any
 * transcript append, then let that store's ordinary visible chat lifecycle
 * execute the queued turn.
 */
function SessionInboxRuntime() {
  useEffect(() => {
    const pending = listenSessionInboxChanged(({ sessionId, transcriptChanged, wakeMain }) => {
      if (!sessionId) return;
      if (transcriptChanged) {
        // Main -> Subagent messages were already persisted by the backend.
        // Reconcile a pane/store that is actually mounted; never create a
        // phantom ordinary-chat store for a delegated-run session.
        const store = findChatHistoryStore(sessionId);
        if (!store) return;
        void store.getState().reconcileSession(sessionId).then(() => store.getState().refreshUnreadInput()).catch((error) =>
          console.error("[session-inbox] failed to reconcile delivered run message:", error));
        return;
      }

      const existing = findChatHistoryStore(sessionId);
      const resolveStore = wakeMain
        ? openSessionStore(sessionId)
        : existing
          ? Promise.resolve(existing)
          : null;
      if (!resolveStore) return;
      void resolveStore
        .then(async (store) => {
          await store.getState().refreshUnreadInput();
          await store.getState().scheduleSuccessorTurnIfOwing(sessionId);
        })
        .catch((error) => console.error("[session-inbox] failed to redrive session:", error));
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);
  return null;
}

function SessionAttentionRuntime({
  onOpenSession,
  onOpenRunSurface,
  onOpenBackgroundTask,
}: {
  onOpenSession?: (sessionId: string) => Promise<boolean> | boolean;
  onOpenRunSurface?: (parentSessionId: string, runId: string) => Promise<boolean> | boolean;
  onOpenBackgroundTask?: (route: Extract<AttentionRoute, { kind: "backgroundTask" }>) => Promise<boolean> | boolean;
}) {
  // B2: run-owned attention routes to the run's split-screen surface through
  // `workspace-open-subagent` - NEVER through loadSessionById, which renders
  // a run session as an empty phantom chat. Non-run records keep the chat
  // route; legacy records without the trusted parent/run pair fall back too.
  const openAttention = async (route: AttentionRoute): Promise<boolean> => {
    try {
      if (route.kind === "backgroundTask") return Boolean(await onOpenBackgroundTask?.(route));
      if (route.kind === "runSurface") return Boolean(await onOpenRunSurface?.(route.parentSessionId, route.runId));
      return Boolean(await onOpenSession?.(route.sessionId));
    } catch {
      return false;
    }
  };
  const sessionId = useFocusedSessionId();
  const displayedSessionId = useSessionAttentionStore((state) => state.displayedSessionId);
  const recordsBySession = useSessionAttentionStore((state) => state.recordsBySession);
  const appFocused = useSessionAttentionStore((state) => state.appFocused);
  const setDisplayedSessionId = useSessionAttentionStore((state) => state.setDisplayedSessionId);
  const setDisplayedRuntimeSessionId = useSessionRuntimeStore((state) => state.setDisplayedSessionId);
  const setAppFocused = useSessionAttentionStore((state) => state.setAppFocused);
  const markRead = useSessionAttentionStore((state) => state.markRead);
  const pendingQuestions = useAskUserStore((state) => state.questions);
  useEffect(() => { void ensureAskUserSubscription().catch(() => undefined); }, []);
  const [dismissed, setDismissed] = useState<Set<string>>(() => new Set());

  useEffect(() => {
    setDisplayedSessionId(sessionId);
    setDisplayedRuntimeSessionId(sessionId);
    if (!sessionId) return undefined;
    const dispose = ownedSurfaceFocus.register("main-chat", sessionId, "chat");
    setAppFocused(document.hasFocus());
    ownedSurfaceFocus.setFocused("main-chat", document.hasFocus());
    void listSessionAttention(sessionId).then((records) => {
      if (focusedSessionId() !== sessionId) return;
      useSessionAttentionStore.getState().seedSession(sessionId, records);
    }).catch(() => undefined);
    return dispose;
  }, [sessionId, setDisplayedSessionId, setDisplayedRuntimeSessionId]);

  useEffect(() => {
    const onFocus = () => {
      setAppFocused(true);
      if (sessionId) ownedSurfaceFocus.setFocused("main-chat", true);
    };
    const onBlur = () => {
      setAppFocused(false);
      ownedSurfaceFocus.setFocused("main-chat", false);
    };
    window.addEventListener("focus", onFocus);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("blur", onBlur);
    };
  }, [sessionId, setAppFocused]);

  useEffect(() => {
    let active = true;
    let dispose: (() => void) | undefined;
    void listenForCompletionNotificationActions((ownerSessionId, attentionId) => {
      if (!active) return;
      void (async () => {
        await focusMainWindow().catch(() => undefined);
        // ask_user has an authoritative pending-question registry rather than
        // a persisted attention record. Its OS notification must still open
        // the owning session; looking it up as session attention is a no-op.
        if (attentionId.startsWith("ask-user:")) {
          await onOpenSession?.(ownerSessionId);
          return;
        }
        let record = useSessionAttentionStore
          .getState()
          .recordsBySession[ownerSessionId]?.find((item) => item.attentionId === attentionId);
        if (!record) {
          const records = await listSessionAttention(ownerSessionId).catch(() => null);
          if (!records) return;
          useSessionAttentionStore.getState().seedSession(ownerSessionId, records);
          record = records.find((item) => item.attentionId === attentionId);
        }
        if (!record || !(await openAttention(routeForAttention(record)))) return;
        const persisted = await markSessionAttentionRead(ownerSessionId, attentionId).catch(() => false);
        if (persisted) useSessionAttentionStore.getState().markRead(ownerSessionId, attentionId);
      })().catch(() => undefined);
    }).then((nextDispose) => {
      if (!active) nextDispose();
      else dispose = nextDispose;
    });
    return () => {
      active = false;
      dispose?.();
    };
  }, [onOpenBackgroundTask, onOpenRunSurface, onOpenSession]);

  const records = Object.values(recordsBySession)
    .flat()
    .filter((record) => !dismissed.has(record.attentionId)
      && shouldNotifyAttention(record, false));
  const ownerIsOpen = (ownerSessionId: string) =>
    ownedSurfaceFocus.snapshot().some((surface) => surface.sessionId === ownerSessionId);
  const offscreenQuestion = pendingQuestions.find((question) => question.sessionId
    && !ownerIsOpen(question.sessionId)
    && !dismissed.has(`ask-user:${question.questionId}`));
  const askUserAttention = useMemo<AttentionRecord | null>(() => offscreenQuestion?.sessionId ? {
    attentionId: `ask-user:${offscreenQuestion.questionId}`,
    owner: { sessionId: offscreenQuestion.sessionId },
    kind: "permissionRequired",
    title: "The agent needs your answer",
    bodyPreview: offscreenQuestion.question,
    createdAt: new Date(0).toISOString(),
  } : null, [offscreenQuestion]);

  useEffect(() => {
    if (appFocused) return;
    for (const record of records) {
      // A session already open in the workspace is not "another session"
      // merely because the window lost keyboard focus.
      if (ownerIsOpen(record.owner.sessionId)) continue;
      void notifyCompletion({
        attentionId: record.attentionId,
        sessionId: record.owner.sessionId,
        title: record.title,
        bodyPreview: record.bodyPreview,
      });
    }
    if (askUserAttention) {
      void notifyCompletion({
        attentionId: askUserAttention.attentionId,
        sessionId: askUserAttention.owner.sessionId,
        title: askUserAttention.title,
        bodyPreview: askUserAttention.bodyPreview,
      });
    }
  }, [appFocused, records, askUserAttention?.attentionId]);
  const toast = records.find((record) => {
    if (record.owner.sessionId === displayedSessionId || ownerIsOpen(record.owner.sessionId)) return false;
    return appFocused;
  }) ?? (appFocused ? askUserAttention : null);
  // P9.1: the toast headlines a logical session label; raw session ids stay
  // internal/diagnostic and are never the normal headline.
  const [toastSessionLabel, setToastSessionLabel] = useState<string | null>(null);
  useEffect(() => {
    if (!toast) {
      setToastSessionLabel(null);
      return;
    }
    let cancelled = false;
    setToastSessionLabel(null);
    void attentionSessionLabel(toast.owner, { getCatalog: listSessionCatalog }).then((label) => {
      if (!cancelled) setToastSessionLabel(label);
    });
    return () => {
      cancelled = true;
    };
  }, [toast]);

  if (!toast) return null;
  return createPortal(
    <div className="pointer-events-none fixed right-4 top-4 z-[100]">
      <WorkFinishedElsewhereToast
        record={toast}
        sessionLabel={toastSessionLabel ?? undefined}
        onDismiss={(attentionId) => setDismissed((current) => new Set(current).add(attentionId))}
        onOpen={(record) => {
          if (record.attentionId.startsWith("ask-user:")) {
            void onOpenSession?.(record.owner.sessionId);
            return;
          }
          setDismissed((current) => {
            const next = new Set(current);
            next.delete(record.attentionId);
            return next;
          });
          void (async () => {
            const route = routeForAttention(record);
            if (!(await openAttention(route))) return;
            const persisted = await markSessionAttentionRead(record.owner.sessionId, record.attentionId).catch(() => false);
            if (persisted) markRead(record.owner.sessionId, record.attentionId);
          })().catch(() => undefined);
        }}
      />
    </div>,
    document.body,
  );
}

function App() {
  const [activeView, setActiveView] = useStoredView();
  const [navigationCollapsed, setNavigationCollapsed] = useState(initiallyCollapsedNavigation);
  useEffect(() => {
    try {
      localStorage.setItem(NAV_COLLAPSED_KEY, String(navigationCollapsed));
    } catch {
      // Navigation remains functional when storage is unavailable.
    }
  }, [navigationCollapsed]);
  const toggleNavigation = useCallback(() => setNavigationCollapsed((collapsed) => !collapsed), []);
  const [recoveryLogEventIds, setRecoveryLogEventIds] = useState<string[]>([]);
  const [workstationReady, setWorkstationReady] = useState(false);
  useEffect(() => {
    if (!workstationReady || getDetachedPanelRoute()) return;
    let disposed = false;
    let stop: (() => void) | null = null;
    void import("./lib/detachedGenerationReattachment")
      .then(({ reattachDetachedGenerationsAfterReload }) =>
        reattachDetachedGenerationsAfterReload(() => disposed))
      .then((release) => {
        if (disposed) release();
        else stop = release;
      })
      .catch((error) => console.error("[inference] renderer recovery startup failed", error));
    return () => {
      disposed = true;
      stop?.();
    };
  }, [workstationReady]);
  // Routing, not ownership: which session each surface shows. The store for a
  // session comes from the session registry, so a surface can be re-pointed
  // without any session losing its state.
  // The first surface starts blank and adopts a session when one is created or
  // opened; the routing store is where that lands, so the shell reads it rather
  // than keeping a second copy that could disagree.
  useEffect(() => {
    if (getDetachedPanelRoute()) return;
    void initializeWorkstation().then(() => setWorkstationReady(true)).catch(console.error);
  }, []);
  useEffect(() => {
    if (!getDetachedPanelRoute()) ensurePulseSubscription();
  }, []);
  // The model catalog is fetched at boot rather than the first time the model
  // picker is opened. Favourites are restored from localStorage immediately,
  // so a catalog that only starts loading on open guarantees that the first
  // paint of the picker has favourites and nothing to resolve them against.
  // Each source marks itself answered when it answers, so nothing here has to
  // declare the catalog settled on everyone's behalf -- and a source that
  // never answers leaves its own favourites pending forever, which is the
  // truth, instead of condemning the whole catalog once.
  useEffect(() => {
    const subscription = useSubscriptionStore.getState();
    // Register before refreshing: token/catalog requests can publish a newer
    // connection status than the initial status snapshot.
    void ensureSubscriptionStatusSubscription().then(() => Promise.allSettled([
      useModelControlStore.getState().refresh(false),
      useFrontierStore.getState().refresh(),
      ...SUBSCRIPTION_CATALOG_PROVIDERS.flatMap((provider) => [
        subscription.refresh({ providerId: provider.id }),
        subscription.refreshModels({ providerId: provider.id }),
      ]),
    ]));
  }, []);
  // The shell routes surfaces; it does not hold any session's store.
  const activeSessionId = useFocusedSessionId();
  const focusedModeStore = useFocusedSessionStore();
  const focusedInteractionMode = focusedModeStore((state) => state.interactionMode);
  const focusedMainOrdinal = focusedModeStore((state) => state.mainAgentOrdinal);
  useEffect(() => {
    if (activeSessionId && focusedMainOrdinal != null && !getDetachedPanelRoute()) {
      rememberInteractionMode(focusedInteractionMode);
    }
  }, [activeSessionId, focusedInteractionMode, focusedMainOrdinal]);
  const openAttentionSession = useCallback(async (sessionId: string) => {
    setActiveView("chat");
    return openSessionInFocusedSurface(sessionId);
  }, [setActiveView]);
  // B2: run-owned attention opens the run's split-screen surface. The
  // workspace split mounts inside the chat view, so switch first, give its
  // listener a beat to register when it was not on screen, then emit.
  const openRunSurface = useCallback(async (parentSessionId: string, runId: string) => {
    setActiveView("chat");
    await new Promise((resolve) => window.setTimeout(resolve, 60));
    try {
      await emit("workspace-open-subagent", { parentSessionId, runId });
      return true;
    } catch {
      return false;
    }
  }, [setActiveView]);
  const openBackgroundTask = useCallback(async (
    route: Extract<AttentionRoute, { kind: "backgroundTask" }>,
  ): Promise<boolean> => {
    const snapshot = await listBackgroundCommandJobs(route.sessionId).catch(() => null);
    const job = snapshot ? backgroundTaskForRoute(route, snapshot.jobs) : null;
    if (!job) return false;
    const surfaceSessionId = route.parentSessionId ?? route.sessionId;
    setActiveView("chat");
    const opened = await openSessionInFocusedSurface(surfaceSessionId);
    if (!opened) return false;
    return queueBackgroundTaskOpen(
      { sessionId: job.sessionId, handle: job.handle },
      surfaceSessionId,
    );
  }, [setActiveView]);
  const panelRoute = getDetachedPanelRoute();
  const panelSessionId = getDetachedPanelSessionId();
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
  useConsoleShortcut(panelRoute);
  useZoomShortcuts();
  useNewSessionShortcut(panelRoute);
  // Docked panels live inside the chat layout, so leaving chat closes them
  // rather than letting them overlay another view.
  //
  // Detached panels are their own windows and are never touched. Closing them
  // here also persisted their mode as "closed", and `restoreDetachedPanels`
  // only reopens what is persisted as "detached" — so visiting Settings
  // permanently un-detached the displayed session's windows while another
  // session's identical windows survived, because the loop only ever reached
  // one session. Detached means detached.
  useEffect(() => {
    if (panelRoute) return;
    if (activeView === "chat") return;
    if (!activeSessionId) return;
    const panels = useSessionUiStore.getState().panels;
    for (const panelId of PANEL_IDS) {
      if (panels[panelId]?.mode !== "docked") continue;
      void closePanel(panelId, activeSessionId).catch(() => undefined);
    }
  }, [activeSessionId, activeView, panelRoute]);
  useEffect(() => {
    if (!activeSessionId) return;
    if (activeView !== "chat") return;
    void restoreDetachedPanels(activeSessionId).catch(() => undefined);
  }, [activeSessionId, activeView]);
  // Publish the chat reflow insets at the app root so global overlays (e.g. the
  // permission prompt) share the exact horizontal coordinate system as the
  // composer — keeping the modal centered on the composer through panel reflow.
  const reflowStyle = useChatReflowStyle();

  if (panelRoute) {
    return (
      <>
        <AppearanceSync />
        <DetachedPanelShell panelId={panelRoute} sessionId={panelSessionId} />
      </>
    );
  }

  return (
    <>
    <AppTitleBar />
    <main
      data-chat-reflow-host
      className="relative h-[calc(100%-36px)] w-full overflow-hidden bg-[var(--bg-base)] text-[var(--text-primary)]"
      style={{ ...reflowStyle, "--app-nav-width": navigationCollapsed ? NAV_COLLAPSED_WIDTH : NAV_EXPANDED_WIDTH } as CSSProperties}
    >
      <AppearanceSync />
      <SessionInboxRuntime />
      <SessionAttentionRuntime
        onOpenSession={openAttentionSession}
        onOpenRunSurface={openRunSurface}
        onOpenBackgroundTask={openBackgroundTask}
      />
      <GlobalRunPermissionPrompts />
      <AccessibilityRuntime />
      <ErrorNotification />
      {!panelRoute && <QuotaResetRetryRuntime />}
      <SecurityTamperBanner />
      <SecretVaultRecoveryBanner />
      <WorkspaceAuthorityRecoveryBanner />
      <TransactionRecoveryBanner onOpenLogs={(eventIds) => {
        setRecoveryLogEventIds(eventIds);
        setActiveView("logs");
      }} />
      <SessionSecurityBanner />
      <PlaintextSecretConfirmHost />
      <FlintGrantCard />

      <HintEngine />
      <CenterStageCard />
      <PaintOverlay />
      <VisionWarningDialog />
      <ModelChangeGateModal />
      <FirstRunFlow />
      <AppUpdateRuntime onOpenRuntime={() => {
        setActiveView("models");
        window.requestAnimationFrame(() => window.dispatchEvent(new CustomEvent(MODEL_CONTROL_TAB_EVENT, {
          detail: { tab: "Integrations", integrationSection: "local-runtime" },
        })));
      }} />
      <Activity mode={activeView === "chat" ? "visible" : "hidden"}>
        {workstationReady ? <SessionWorkspaceLayout setActiveView={setActiveView} navigationCollapsed={navigationCollapsed} onToggleNavigation={toggleNavigation} /> : <div role="status">Opening workstation…</div>}
      </Activity>
      <Activity mode={activeView === "chat" ? "hidden" : "visible"}>
        <Frame activeView={activeView} setActiveView={setActiveView} navigationCollapsed={navigationCollapsed} onToggleNavigation={toggleNavigation}>
          <ViewContent view={activeView} setActiveView={setActiveView} recoveryLogEventIds={recoveryLogEventIds} onClearRecoveryLogEvents={() => setRecoveryLogEventIds([])} />
        </Frame>
      </Activity>
      {/* Tool panels (viewports, agent roster, project root, terminal) overlay
          every view, so they open no matter which section is being viewed.
          They read chat and Code Mode through the surface hooks, so they are
          re-attached to the runtimes the focused surface is rendering — the
          overlay is outside every surface, and inheriting nothing is what made
          the drawer throw. */}
      <FocusedSurfacePanelProviders>
        <PanelOverlay setActiveView={setActiveView} />
      </FocusedSurfacePanelProviders>
    </main>
    </>
  );
}

function PanelOverlay({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
  const setActiveViewRef = useRef(setActiveView);
  useEffect(() => {
    setActiveViewRef.current = setActiveView;
  }, [setActiveView]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let active = true;
    void listenForPanelDockRequests((panelId, parentSessionId, filePath) => {
      // A detached panel keeps its parent Main session even while it is outside
      // the workstation. Parentage decides what the panel renders; it does not
      // decide where in the shared workstation layout the panel returns.
      return (async () => {
        setActiveViewRef.current("chat");
        if (!findChatHistoryStore(parentSessionId)) await openSessionStore(parentSessionId);
        if (panelId === "files" && filePath) {
          // The detached WebView had its own JS state. Restore the file into
          // this workstation's session-owned Code Mode store before docking.
          // If the read fails, leave the detached window intact.
          await codeModeStoreForSessionId(parentSessionId).getState().selectFile(filePath);
        }
        await dockDetachedPanelIntoCurrentWorkstation(panelId, parentSessionId);
      })();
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

  // Nothing floats over the chat any more: the project tree is a workspace
  // tile like every other panel. What is left here is the bridge that converts
  // layouts saved while panels were still asides.
  return <PanelDockLayer />;
}

function getDetachedPanelRoute(): PanelId | null {
  const params = new URLSearchParams(window.location.search);
  const sessionId = params.get("sessionId")?.trim();
  if (!sessionId) return null;
  const panel = params.get("panel");
  return isPanelId(panel) ? panel : null;
}

function getDetachedPanelSessionId(): string | null {
  const sessionId = new URLSearchParams(window.location.search).get("sessionId");
  return sessionId?.trim() || null;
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
      const ui = useSessionUiStore.getState();
      const sessionId = ui.activeSessionId;
      if (!sessionId) return;
      const mode = ui.panels.console.mode;
      void (mode === "closed" ? openPanelDocked("console", sessionId) : closePanel("console", sessionId));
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
      const root = workspaceRootForNewSession(undefined);
      void createSessionInFocusedSurface(root);
      useSessionUiStore.getState().setOpenDrawer(null);
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [panelRoute]);
}

// Every workspace panel owns an independent open/closed state.
async function togglePanelDocked(panelId: PanelId, ownerSessionId?: string | null): Promise<void> {
  // A caller that owns a session names it: a workspace's own chrome must toggle
  // its own panel, not the focused surface's. The tools drawer and Ctrl+` name
  // nothing and mean "whatever is on screen", which is the focused session.
  const sessionId = ownerSessionId ?? (await sessionForPanel());
  if (!sessionId) return;
  // A grid-hosted panel is open when the workspace holds its surface — closing
  // it is closing that tab, not clearing a panel mode. Only a panel that has
  // left the window still has a mode worth reading.
  const hostedKind = workspaceHostedKind(panelId);
  if (hostedKind) {
    if (workspaceHostsSurface(sessionId, hostedKind)) {
      closeSessionWorkspaceSurface(sessionId, hostedKind);
    } else {
      await openPanelDocked(panelId, sessionId);
    }
    return;
  }
  const mode = sessionUiSnapshotForSession(useSessionUiStore.getState(), sessionId).panels[panelId].mode;
  await (mode === "closed" ? openPanelDocked(panelId, sessionId) : closePanel(panelId, sessionId));
}

/**
 * The panel a workspace tile came from, for tiles that can leave the window.
 *
 * `main` and `subagent` are conversations, not panels: they have no detached
 * window to open, which is why this returns null for them.
 */
function detachablePanelForSurface(kind: WorkspaceSurfaceKind): PanelId | null {
  switch (kind) {
    case "diff":
      return "diff";
    case "files":
      return "files";
    case "artifacts":
      return "artifacts";
    case "browser":
      return "browser";
    case "console":
      return "console";
    case "agents":
      return "agents";
    case "projectRoot":
      return "projectRoot";
    default:
      return null;
  }
}

/** Whether this session's workspace currently holds a surface with this id. */
function workspaceHostsSurface(sessionId: string | null, surfaceId: string): boolean {
  return sessionWorkspaceHasSurface(sessionId, surfaceId);
}

/**
 * The session a panel belongs to, minting one if the screen has none yet.
 *
 * Panels are session-owned presentation state, so a tool opened before the
 * first message had nothing to attach to: every entry point — the tools
 * drawer, Ctrl+`, the browser toggle — silently did nothing on the new-session
 * screen. The click now mints the session that first message would have
 * created. The in-flight promise is shared because minting is async and a
 * control that looks dead invites a second press; without it two clicks would
 * leave two sessions behind.
 */
let pendingPanelSession: Promise<string | null> | null = null;

function sessionForPanel(): Promise<string | null> {
  const active = useSessionUiStore.getState().activeSessionId;
  if (active) return Promise.resolve(active);
  pendingPanelSession ??= createSessionInFocusedSurface()
    .catch(() => false)
    .then(() => useSessionUiStore.getState().activeSessionId)
    .finally(() => {
      pendingPanelSession = null;
    });
  return pendingPanelSession;
}

function Frame({
  activeView,
  setActiveView,
  navigationCollapsed,
  onToggleNavigation,
  children,
}: {
  activeView: ViewId;
  setActiveView: (view: ViewId) => void;
  navigationCollapsed: boolean;
  onToggleNavigation: () => void;
  children: ReactNode;
}) {
  useTransitionLifecycle("Frame", { activeView });
  return (
    <div className="relative h-full w-full overflow-hidden bg-[var(--bg-base)]">
      <Ambient />
      <LeftRail activeView={activeView} setActiveView={setActiveView} collapsed={navigationCollapsed} onToggle={onToggleNavigation} />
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
  collapsed,
  onToggle,
}: {
  activeView: ViewId;
  setActiveView: (view: ViewId) => void;
  collapsed: boolean;
  onToggle: () => void;
}) {
  const activeDrawer = useSessionUiStore((state) => state.openDrawer);
  const setOpenDrawer = useSessionUiStore((state) => state.setOpenDrawer);
  const toggleOpenDrawer = useSessionUiStore((state) => state.toggleOpenDrawer);
  const helpMode = useSessionUiStore((state) => state.helpMode);
  const toggleHelpMode = useSessionUiStore((state) => state.toggleHelpMode);
  const unreadSessionCount = useSessionAttentionStore((state) => state.unreadSessionCount());

  return (
    <>
      <aside
        data-left-rail
        data-nav-collapsed={collapsed}
        aria-label="Main navigation"
        className="cd-navigation-sidebar absolute bottom-0 left-0 top-0 z-[120] flex flex-col border-r border-[var(--glass-border)]"
      >
        <nav aria-label="Code Dweller sections" className="cd-navigation-scroll rail-scroll">
          {navGroups.map((group) => (
            <div className="cd-navigation-group" key={group.heading ?? "dashboard"}>
              {group.heading && (
                <div className="cd-navigation-section-heading" aria-hidden={collapsed}>
                  <span>{group.heading}</span>
                  <span className="cd-navigation-heading-rule" />
                </div>
              )}
              {group.items.map((item) => {
                const Icon = item.icon;
                const chatActsAsDrawer = item.id === "chat" && activeView === "chat";
                const isActive = item.id === "chat" ? activeView === "chat" || activeDrawer === "chat" : item.id === activeView;
                return (
                  <button
                    key={item.id}
                    type="button"
                    title={collapsed ? item.label : undefined}
                    aria-label={item.label}
                    aria-current={isActive ? "page" : undefined}
                    data-navigation-item={item.id}
                    data-chat-drawer-toggle={chatActsAsDrawer ? "true" : undefined}
                    data-active={isActive}
                    onClick={() => {
                      if (chatActsAsDrawer) {
                        toggleOpenDrawer("chat");
                      } else {
                        setOpenDrawer(null);
                        setActiveView(item.id as ViewId);
                      }
                    }}
                    className="cd-navigation-link"
                  >
                    <Icon size={21} strokeWidth={1.85} className="cd-navigation-link-icon" />
                    {!collapsed && <span className="cd-navigation-link-label">{item.label}</span>}
                    {item.id === "chat" && unreadSessionCount > 0 && (
                      <span className="cd-navigation-unread" aria-label={unreadSessionCount + " sessions with unread work"}>
                        {unreadSessionCount > 9 ? "9+" : unreadSessionCount}
                      </span>
                    )}
                  </button>
                );
              })}
            </div>
          ))}
        </nav>
        <div className="cd-navigation-bottom">
          <button
            type="button"
            title={collapsed ? "Help" : undefined}
            aria-label="Help Mode"
            aria-pressed={helpMode}
            data-help-mode-toggle
            data-active={helpMode}
            onClick={toggleHelpMode}
            className="cd-navigation-link"
          >
            <CircleHelp size={21} strokeWidth={1.85} className="cd-navigation-link-icon" />
            {!collapsed && <span className="cd-navigation-link-label">Help</span>}
          </button>
          <button
            type="button"
            title={collapsed ? "Settings" : undefined}
            aria-label="Settings"
            aria-current={activeView === "settings" ? "page" : undefined}
            data-navigation-item="settings"
            data-active={activeView === "settings"}
            onClick={() => { setOpenDrawer(null); setActiveView("settings"); }}
            className="cd-navigation-link"
          >
            <Settings size={21} strokeWidth={1.85} className="cd-navigation-link-icon" />
            {!collapsed && <span className="cd-navigation-link-label">Settings</span>}
          </button>
          <button
            type="button"
            aria-label={collapsed ? "Expand Navigation" : "Collapse Navigation"}
            title={collapsed ? "Expand Navigation" : undefined}
            aria-expanded={!collapsed}
            data-navigation-collapse
            onClick={onToggle}
            className="cd-navigation-collapse"
          >
            {collapsed ? <PanelLeftOpen size={19} strokeWidth={1.8} /> : <PanelLeftClose size={19} strokeWidth={1.8} />}
            {!collapsed && <span>Collapse Navigation</span>}
          </button>
        </div>
      </aside>
      {activeDrawer === "chat" && (
        <ChatSessionsDrawer
          onClose={() => setOpenDrawer(null)}
          onOpenWorkstation={() => { setOpenDrawer(null); setActiveView("chat"); }}
          onOpenLibrary={() => {
            setOpenDrawer(null);
            setActiveView("sessions");
          }}
        />
      )}
    </>
  );
}
function TopStrip({
  title,
  subtitle,
  titleMeta,
  right,
  showActiveModel = true,
  leftInset = "var(--app-nav-width, 244px)",
}: {
  title: string;
  subtitle?: string;
  titleMeta?: ReactNode;
  right?: ReactNode;
  showActiveModel?: boolean;
  leftInset?: string;
}) {
  return (
    // The rail carried its own translucent slab, which read as a separate
    // surface on a light theme. It sits on the page, so it takes the page's
    // colour.
    <header
      style={{ left: leftInset }}
      className="absolute right-0 top-0 z-10 flex h-12 items-center justify-between bg-[var(--bg-base)] px-6"
    >
      {/* `min-w-0` so the title can shrink instead of pushing the row wider
          than the header, and the truncate below keeps a long session name on
          one line. Without both, a title like "Spawn a sub agent to build a
          playable Asteroids game" wrapped to a second line and ran underneath
          the absolutely-positioned session controls, which paint at z-30
          over this header. */}
      <div className="flex min-w-0 items-center gap-3">
        <span
          data-session-title={title}
          title={title}
          className="truncate text-title font-semibold text-[var(--text-primary)]"
        >
          {title}
        </span>
        {titleMeta}
        {subtitle && <span className="mono text-meta text-[var(--dashboard-muted,var(--text-muted))]">{subtitle}</span>}
      </div>
      <div className="flex items-center gap-2.5">
        {showActiveModel && <ActiveModelIndicator sessionId={useFocusedSessionId()} />}
        {right}
      </div>
    </header>
  );
}

function ViewContent({
  view,
  setActiveView,
  recoveryLogEventIds,
  onClearRecoveryLogEvents,
}: {
  view: ViewId;
  setActiveView: (view: ViewId) => void;
  recoveryLogEventIds: string[];
  onClearRecoveryLogEvents: () => void;
}) {
  useTransitionLifecycle("ViewContent", { view });
  return (
    <>
      <Activity mode={view === "models" ? "visible" : "hidden"}>
        <ModelCenter setActiveView={setActiveView} />
      </Activity>
      {view === "dashboard" && <Dashboard />}
      {view === "logs" && (
        <>
          <TopStrip title="Runtime Logs" subtitle="What happened, what changed, and what needs attention." />
          <LogsWorkspace focusedEventIds={recoveryLogEventIds} onClearFocusedEvents={onClearRecoveryLogEvents} onOpenSession={async (sessionId) => {
            const opened = await openSessionInFocusedSurface(sessionId);
            if (!opened) throw new Error("This session could not be opened.");
            setActiveView("chat");
          }} />
        </>
      )}
      {view === "sessions" && <SessionsView setActiveView={setActiveView} />}
      {view === "workshop" && <WorkshopView setActiveView={setActiveView} />}
      {view === "paintings" && <CaveWallView onOpenChat={(surfaceId) => {
        const layout = useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
        const target = layout && workspaceSurfaces(layout).find((surface) =>
          surface.kind === "main" && sessionSurfaceRoutingId(surface.id) === surfaceId);
        if (target) focusWorkstationView(target);
        setActiveView("chat");
      }} />}
      {view === "settings" && <SettingsView />}
    </>
  );
}

function IncognitoBadge() {
  return (
    <div
      data-chat-incognito-badge
      className="mono flex h-7 items-center gap-1.5 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.09)] px-2 text-meta font-semibold uppercase tracking-[1px] text-[var(--mode-accent)]"
    >
      <Ghost size={12} />
      private
    </div>
  );
}

function SectionLabel({ children, tone = "muted" }: { children: ReactNode; tone?: Tone }) {
  return (
    <span
      className="mono text-meta font-semibold uppercase tracking-[1.4px]"
      style={{ color: tone === "muted" ? "var(--dashboard-muted, var(--text-muted))" : toneVar[tone] }}
    >
      {children}
    </span>
  );
}

/**
 * One Workspace section. A title and a quiet summary; the body discloses only
 * when there is a body. No uppercase rule-separated accordion rows: every
 * concept used to have the same visual rank as every other, which is what
 * made an idle panel look busy.
 */


/**
 * A bare icon in the chat surface's top-right chrome row.
 * It lights up while the thing it opens is on screen.
 */
function SurfaceChromeToggle({
  kind,
  icon: Icon,
  label,
  open,
  onToggle,
  attention,
  browserStatus,
}: {
  kind: string;
  icon: LucideIcon;
  label: string;
  open: boolean;
  onToggle: () => void;
  /** Only actionable work lights a closed toggle; content alone does not. */
  attention?: WorkspaceAttention;
  browserStatus?: BrowserActivityStatus;
}) {
  const action = `${open ? "Close" : "Open"} ${label}`;
  return (
    <button
      type="button"
      data-surface-toggle={kind}
      data-surface-toggle-open={open}
      data-surface-toggle-attention={attention ?? "normal"}
      data-browser-activity-status={browserStatus}
      aria-expanded={open}
      aria-label={action}
      title={browserStatus ? `${action} · ${browserStatus}` : action}
      onClick={onToggle}
      className={cn(
        "relative flex h-[30px] w-[30px] items-center justify-center rounded-panel transition",
        browserStatus === "error"
          ? "text-[var(--status-red)] hover:bg-[rgba(231,229,224,0.09)]"
          : browserStatus === "active"
            ? "text-[var(--status-green)] hover:bg-[rgba(231,229,224,0.09)]"
            : browserStatus === "used"
              ? "text-[var(--status-amber)] hover:bg-[rgba(231,229,224,0.09)]"
        : open
          ? "bg-[rgba(231,229,224,0.09)] text-[var(--mode-accent)] hover:bg-[rgba(231,229,224,0.16)]"
          : "text-[var(--text-muted)] hover:bg-[rgba(231,229,224,0.09)] hover:text-[var(--text-secondary)]",
      )}
    >
      <Icon size={14} />
      {browserStatus === "active" && (
        <span aria-hidden className="absolute right-[3px] top-[3px] h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--status-green)]" />
      )}
      {!open && attention && attention !== "normal" && (
        <span
          aria-hidden
          className={cn(
            "absolute right-[5px] top-[5px] h-1.5 w-1.5 rounded-full",
            attention === "error" ? "bg-[var(--status-red)]" : "bg-[var(--mode-accent)]",
          )}
        />
      )}
    </button>
  );
}

/**
 * Read the same session-owned run, plan and pending-review truth that the
 * Workspace pane displays. A finished plan or historical run should not
 * falsely signal that the closed pane needs attention.
 *
 * The toggle mounts inside ChatSurface's providers, not MainSessionPanel's
 * parent, so its Code Mode subscription resolves to this surface's store.
 */
function WorkspaceSurfaceToggle({
  sessionId,
  open,
  onToggle,
  label,
}: {
  sessionId: string | null;
  open: boolean;
  onToggle: () => void;
  label: string;
}) {
  const sessions = useAgentRunStore((state) => agentRunsFor(state, sessionId));
  const runs = useMemo(() => sessions.map(toWorkspaceRunInput), [sessions]);
  const tasks = usePlanArtifactStore((state) => planProjectionForSession(state, sessionId).tasks);
  const surfaceCodeMode = useCodeModeStoreForSurface();
  const pendingFiles = surfaceCodeMode((state) => new Set(state.pendingDiffs.map((diff) => diff.path)).size);
  return (
    <SurfaceChromeToggle
      kind="workspace"
      icon={LayoutList}
      label={label}
      open={open}
      attention={workspaceToggleAttention({ runs, tasks, pendingFiles })}
      onToggle={onToggle}
    />
  );
}

/**
 * Opens and closes one session's browser tile.
 *
 * The browser is a surface in this session's workspace, so the lit state is
 * read from that layout rather than kept locally — a browser opened from
 * anywhere else (the Workspace header menu, a restored layout) shows
 * as on here too, and closing its tab turns the light off. It is read for the
 * owning session, so another session's browser does not light up this control.
 */
function BrowserToggle({ sessionId }: { sessionId: string | null }) {
  const open = useWorkspaceLayoutStore((state) => {
    const layout = state.layoutsBySession[WORKSTATION_LAYOUT_ID];
    return Boolean(sessionId && layout && workspaceSurfaces(layout).some((surface) => surface.id === sessionPanelSurfaceId(sessionId, "browser")));
  });
  const activity = useBrowserActivityStore((state) => sessionId ? state.bySession[sessionId] : undefined);
  return (
    <SurfaceChromeToggle
      kind="browser"
      icon={Globe}
      label="Browser"
      open={open}
      browserStatus={browserStatusFor(activity)}
      onToggle={() => void togglePanelDocked("browser", sessionId)}
    />
  );
}

/**
 * Ways to add context from the Sources header. Connectors and plugins join
 * this list; they do not become more permanent Workspace sections.
 */
const WORKSPACE_SOURCE_ACTIONS: Array<{ id: "attach-files" | "attach-folder-read" | "attach-folder-write"; label: string }> = [
  { id: "attach-files", label: "Attach files" },
  { id: "attach-folder-read", label: "Add read only folder/context" },
  { id: "attach-folder-write", label: "Add read/write folder/context" },
];




/** The Workspace header's "…": every surface, in the mode's order, plus the
 *  layout management that used to be a permanent Workstation section. */
function WorkspacePaneMenu({
  actions,
  onAction,
}: {
  actions: WorkspaceMenuAction[];
  onAction: (action: WorkspaceMenuActionId) => void;
}) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const menuRef = useDismissableMenu<HTMLDivElement>(
    open,
    () => setOpen(false),
    "[data-workspace-menu-toggle]",
  );
  const [menuPosition, setMenuPosition] = useState({ left: -9999, top: -9999 });

  useLayoutEffect(() => {
    if (!open) return undefined;
    const update = () => {
      const trigger = triggerRef.current;
      const menu = menuRef.current;
      if (!trigger || !menu) return;
      const triggerRect = trigger.getBoundingClientRect();
      const width = menu.offsetWidth || 196;
      const height = menu.offsetHeight || 160;
      const margin = 8;
      const gap = 6;
      const left = Math.min(
        Math.max(margin, triggerRect.right - width),
        Math.max(margin, window.innerWidth - width - margin),
      );
      const below = triggerRect.bottom + gap;
      const top = below + height <= window.innerHeight - margin
        ? below
        : Math.max(margin, triggerRect.top - height - gap);
      setMenuPosition({ left, top });
    };

    update();
    const frame = window.requestAnimationFrame(update);
    window.addEventListener("resize", update);
    window.addEventListener("scroll", update, true);
    return () => {
      window.cancelAnimationFrame(frame);
      window.removeEventListener("resize", update);
      window.removeEventListener("scroll", update, true);
    };
  }, [menuRef, open]);

  return (
    <div data-workspace-menu className="relative shrink-0">
      <button
        ref={triggerRef}
        type="button"
        data-workspace-menu-toggle
        title="Workspace actions"
        aria-label="Workspace actions"
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
        className="flex h-6 w-6 items-center justify-center rounded-control text-[var(--text-muted)] transition hover:bg-[rgba(231,229,224,0.09)] hover:text-[var(--text-secondary)]"
      >
        <MoreHorizontal size={13} />
      </button>
      {open && createPortal(
        <div
          ref={menuRef}
          role="menu"
          data-workspace-menu-popup
          style={{ left: menuPosition.left, top: menuPosition.top }}
          className="fixed z-[80] min-w-[196px] overflow-hidden rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(28,28,32,0.98)] py-1 shadow-[0_18px_44px_rgba(0,0,0,0.5)] backdrop-blur-[24px]"
        >
          {actions.map((action) => (
            <button
              key={action.id}
              type="button"
              role="menuitem"
              data-workspace-menu-action={action.id}
              onClick={() => {
                setOpen(false);
                onAction(action.id);
              }}
              className={cn(
                "flex w-full items-center px-3 py-1.5 text-left text-meta text-[var(--text-secondary)] transition hover:bg-[rgba(255,255,255,0.06)] hover:text-[var(--text-primary)]",
                action.id === "resetLayout" && "mt-1 border-t border-[var(--glass-border)] pt-2",
              )}
            >
              {action.label}
            </button>
          ))}
          <div className="px-3 pb-1 pt-0.5 text-micro text-[var(--text-muted)]">
            Drag a tab to a center or edge to arrange.
          </div>
        </div>,
        document.body,
      )}
    </div>
  );
}

function ParentWorkspacePane({
  parentSessionId,
  onOpenSubagent,
  onOpenSurface,
}: {
  parentSessionId: string | null;
  onOpenSubagent: (runId: string) => void;
  onOpenSurface: (kind: Exclude<WorkspaceSurfaceKind, "main" | "subagent">) => void;
}) {
  const surfaceCodeMode = useCodeModeStoreForSurface();
  const chatStore = useChatHistoryStoreForSurface();
  const mode = chatStore((state) => state.interactionMode);
  const policy = modeExperiencePolicy(mode);
  const workspaceRoot = chatStore((state) => state.workspaceRoot);
  const paneSessionId = chatStore((state) => state.sessionId);
  const paneSessionRef = useRef(paneSessionId);
  paneSessionRef.current = paneSessionId;
  // P9.1: takeover custody lives on the parent chat; when this pane's chat
  // operates inside a run's private checkout, the run name is the identity.
  const activeTakeoverRunId = chatStore((state) => state.activeTakeoverRunId);
  const loadRuns = useAgentRunStore((state) => state.load);
  const runs = useAgentRunStore((state) => agentRunsFor(state, paneSessionId));
  const takeoverRunLabel = activeTakeoverRunId
    ? runs.find((session) => session.sessionId === activeTakeoverRunId)?.run.displayName ?? null
    : null;
  // A failed read is "unavailable"; a failed refresh over a good read keeps it
  // but marks it stale. Neither is ever shown as zero.
  const [workspaceStatus, setWorkspaceStatus] = useState<{ state: LoadState; value: SessionWorkspaceStatus | null }>({ state: "loading", value: null });
  const statusValue = workspaceStatus.value;
  const projectRoot = statusValue ? statusValue.projectRoot : workspaceRoot;
  const effectiveWorkspaceRoot = statusValue?.assignment?.effectiveRoot ?? workspaceRoot;
  // The overview is another consumer of the existing session-owned hydration/watch.
  useWorkspaceCodeHydration(Boolean(projectRoot));
  // Three different things, never conflated: proposals awaiting a decision,
  // edits this session already applied, and what git actually sees in the
  // working tree. Counted as distinct files, not edit events.
  const pendingFiles = surfaceCodeMode((state) => new Set(state.pendingDiffs.map((diff) => diff.path)).size);
  const appliedFiles = surfaceCodeMode((state) => new Set(state.appliedDiffs.map((diff) => diff.path)).size);
  const addedLines = surfaceCodeMode((state) =>
    [...state.pendingDiffs, ...state.appliedDiffs].reduce((sum, diff) => sum + (diff.added || 0), 0),
  );
  const removedLines = surfaceCodeMode((state) =>
    [...state.pendingDiffs, ...state.appliedDiffs].reduce((sum, diff) => sum + (diff.removed || 0), 0),
  );
  const workingTreeChanges = surfaceCodeMode((state) =>
    state.gitStatus ? state.gitStatus.stagedCount + state.gitStatus.unstagedCount + state.gitStatus.untrackedCount : null,
  );
  const diffView = surfaceCodeMode((state) => state.diffView);
  const setDiffView = surfaceCodeMode((state) => state.setDiffView);
  const selectedGitDiff = surfaceCodeMode((state) => state.gitDiff);
  const selectedGitDiffError = surfaceCodeMode((state) => state.gitDiffError);
  const appliedDiffEntries = surfaceCodeMode((state) => state.appliedDiffs);
  const reviewedChanges = surfaceCodeMode((state) => state.reviewTarget);
  const diffMessages = chatStore((state) => state.messages);
  const lastTurnReview = useMemo(() => latestTurnReview(diffMessages), [diffMessages]);
  const gitStatusError = surfaceCodeMode((state) => state.gitStatusError);
  const gitStatus = surfaceCodeMode((state) => state.gitStatus);
  const workspaceTreeBranch = surfaceCodeMode((state) => state.tree?.branch);
  const branch = gitStatus?.currentBranch || null;
  const [branchPickerOpen, setBranchPickerOpen] = useState(false);
  const gitEntry = useWorkspaceGitEntry({ sessionId: paneSessionId, mode, ensureSession: chatStore.getState().ensureSession });
  const gitBranches = surfaceCodeMode((state) => state.gitBranches);
  const gitBranchLoading = surfaceCodeMode((state) => state.gitBranchLoading);
  const gitBranchError = surfaceCodeMode((state) => state.gitBranchError);
  const refreshGitBranches = surfaceCodeMode((state) => state.refreshGitBranches);
  const checkoutBranch = surfaceCodeMode((state) => state.checkoutBranch);
  const createAndCheckoutBranch = surfaceCodeMode((state) => state.createAndCheckoutBranch);
  const refreshWorkspaceGitStatus = surfaceCodeMode((state) => state.refreshGitStatus);
  // The effective working tree is part of change truth in every mode — a
  // direct Main's project changes, an isolated Main's unapplied work — so it
  // is read whenever a project exists, not only where Git is promoted.
  useEffect(() => {
    if (projectRoot) void refreshWorkspaceGitStatus();
  }, [refreshWorkspaceGitStatus, effectiveWorkspaceRoot, projectRoot]);
  useEffect(() => {
    if (!branchPickerOpen) return;
    void refreshWorkspaceGitStatus();
    void refreshGitBranches();
  }, [branchPickerOpen, refreshWorkspaceGitStatus, refreshGitBranches]);
  useEffect(() => {
    setBranchPickerOpen(false);
  }, [policy.promoteGit, paneSessionId]);
  const resetWorkspaceLayout = useWorkspaceLayoutStore((state) => state.resetLayout);
  const disclosure = useWorkspaceDisclosureStore((state) => workspaceDisclosureFor(state, parentSessionId));
  const rosterLoaded = useAgentRunStore((state) => Boolean(paneSessionId && state.rostersBySession[paneSessionId]));
  const rosterError = useAgentRunStore((state) => agentRunRosterFor(state, paneSessionId).lastError);
  // Outputs are files this session's tools created — never a path the answer
  // only mentioned — plus the plan and its summary. During code work a new
  // source file is implementation, not an output. A string, not a list: an
  // absent projection is a fresh object on every read, which a selector must
  // never return.
  const outputSignature = usePlanArtifactStore((state) => {
    if (!parentSessionId) return "";
    const projection = planProjectionForSession(state, parentSessionId);
    const created = new Set(projection.createdPaths.map(pathIdentity));
    return [
      projection.current ? "plan" : "",
      projection.summary ? "summary" : "",
      ...projection.deliverables
        .filter((artifact) => created.has(pathIdentity(artifact.path)))
        .filter((artifact) => !policy.promoteCode || isDocumentDeliverable(artifact))
        .map((artifact) => `file:${artifact.path}`),
    ].filter(Boolean).join("\n");
  });
  // Structured plan tasks, when a real task list exists.
  const planTasks = usePlanArtifactStore((state) => planProjectionForSession(state, parentSessionId).tasks);
  const currentTaskId = usePlanArtifactStore((state) => planProjectionForSession(state, parentSessionId).current?.currentTaskId ?? null);
  const [contexts, setContexts] = useState<{ state: LoadState; value: Record<string, AgentRunContext> }>({ state: "loading", value: {} });
  const anchorRef = useRef<HTMLDivElement>(null);
  // The pane is opt-in — the layout mounts it only while the top-right toggle
  // is on. `compact` no longer gates visibility, it only narrows the pane.
  const [compact, setCompact] = useState(false);
  const [sourceBusy, setSourceBusy] = useState<string | null>(null);
  const runContextSignature = useMemo(
    () => runs.map((session) => `${session.sessionId}:${JSON.stringify(session.run)}`).join("|"),
    [runs],
  );
  const citationSignature = chatStore((state) =>
    state.messages
      .filter((message) => message.role === "assistant" && message.status !== "streaming" && message.content.trim())
      .map((message) => `${message.id}:${message.content}`)
      .join("\u001f"),
  );

  useEffect(() => {
    void loadRuns(parentSessionId ?? "");
  }, [loadRuns, parentSessionId]);

  useEffect(() => {
    if (!paneSessionId) {
      // No session yet: nothing to read, which is not the same as unreadable.
      setWorkspaceStatus({ state: "ready", value: null });
      return;
    }
    let cancelled = false;
    void sessionWorkspaceStatus(paneSessionId).then((next) => {
      if (!cancelled) setWorkspaceStatus({ state: "ready", value: next });
    }).catch(() => {
      if (!cancelled) {
        setWorkspaceStatus((previous) => previous.value?.sessionId === paneSessionId
          ? { state: "stale", value: previous.value }
          : { state: "unavailable", value: null });
      }
    });
    return () => {
      cancelled = true;
    };
  }, [paneSessionId, activeTakeoverRunId, runContextSignature]);

  useEffect(() => {
    if (!parentSessionId) {
      setContexts({ state: "ready", value: {} });
      return;
    }
    let cancelled = false;
    void Promise.all(
      [
        loadSessionWorkspaceContext(parentSessionId).then((context) => [parentSessionId, context] as const),
        ...runs.map(async (session) => [
          session.sessionId,
          await loadAgentRunContext(session.sessionId, parentSessionId),
        ] as const),
      ],
    ).then((entries) => {
      if (!cancelled) setContexts({ state: "ready", value: Object.fromEntries(entries) });
    }).catch(() => {
      // Keep what was read before, marked stale; with nothing read, say so.
      if (!cancelled) {
        setContexts((previous) => Object.keys(previous.value).length > 0
          ? { state: "stale", value: previous.value }
          : { state: "unavailable", value: {} });
      }
    });
    return () => {
      cancelled = true;
    };
  }, [parentSessionId, runContextSignature, citationSignature]);

  useLayoutEffect(() => {
    const host = anchorRef.current?.closest<HTMLElement>("[data-chat-surface]");
    if (!host) return undefined;
    const update = () => setCompact(host.getBoundingClientRect().width < 680);
    update();
    const observer = new ResizeObserver(update);
    observer.observe(host);
    return () => observer.disconnect();
  }, []);

  const contextValues = Object.values(contexts.value);
  const citations = Array.from(new Map(
    contextValues.flatMap((context) => context.sources).map((source) => [source.sourceId, source]),
  ).values()).filter((source) => source.viewKind === "citation");
  const citationById = new Map(citations.map((source) => [source.sourceId, source]));
  const inputs = Array.from(new Map(
    contextValues.flatMap((context) => context.inputs).map((input) => [input.inputId, input]),
  ).values());
  const outputs = useMemo(
    () => outputSignature.split("\n").filter(Boolean).map((key) => {
      if (key === "plan") return { key, label: "Plan" };
      if (key === "summary") return { key, label: "Work summary" };
      const path = key.slice("file:".length);
      return { key, label: deliverableFromPath(path)?.filename ?? path };
    }),
    [outputSignature],
  );
  // The authoritative workspace facts (§4.4): placement from the assignment,
  // finalization from the backend's Main-workspace projection.
  const assignment = statusValue?.assignment ?? null;
  const mainWorkspace = statusValue?.mainWorkspace ?? null;
  const workspaceTruth: WorkspaceTruthInput | null = statusValue
    ? {
        placement: assignment?.custodyRunSessionId
          ? "takeover"
          : assignment?.placement === "main_isolated"
            ? "isolated"
            : assignment?.placement === "main_direct"
              ? "direct"
              : "unassigned",
        takeoverRunName: takeoverRunLabel,
        finalization: mainWorkspace
          ? {
              state: mainWorkspace.finalizationState,
              canIntegrate: mainWorkspace.canIntegrate,
              conflictPaths: mainWorkspace.conflictPaths,
              blockers: mainWorkspace.blockers.map((blocker) => blocker.detail),
            }
          : null,
      }
    : null;
  const model = projectWorkspacePanel({
    mode,
    project: { label: projectRoot ? workspacePrimaryLabel(projectRoot, null).label : null, branch },
    workspace: { state: workspaceStatus.state, value: workspaceTruth },
    runs: {
      state: !paneSessionId
        ? "ready"
        : rosterError
          ? runs.length > 0 ? "stale" : "unavailable"
          : rosterLoaded ? "ready" : "loading",
      value: runs.map(toWorkspaceRunInput),
    },
    edits: { pendingFiles, appliedFiles, added: addedLines, removed: removedLines },
    git: workspaceTreeBranch === ""
      ? null
      : !projectRoot
        ? { state: "ready", value: { changedFiles: 0 } }
        : gitStatusError
          ? { state: "unavailable", value: null }
          : workingTreeChanges === null
            ? { state: "loading", value: null }
            : { state: "ready", value: { changedFiles: workingTreeChanges } },
    inputs: projectInputs(inputs),
    sources: { state: contexts.state, value: projectSources(citations) },
    outputs,
    plan: planTasks.length > 0 ? { tasks: planTasks, currentTaskId } : null,
    progressExpanded: disclosure.progressExpanded ?? false,
    expandedSections: disclosure.expandedSections,
    liveDiff: isSessionDiffView(diffView)
      ? { state: "ready", value: diffViewStats(diffView, appliedDiffEntries, [], diffView === "review" ? reviewedChanges : lastTurnReview) }
      : selectedGitDiffError || gitStatusError
        ? { state: "unavailable", value: null }
        : diffView === "uncommitted" && gitStatus
          && gitStatus.addedLines !== undefined && gitStatus.removedLines !== undefined
          ? { state: "ready", value: { added: gitStatus.addedLines, removed: gitStatus.removedLines } }
        : selectedGitDiff && (selectedGitDiff.view ?? "uncommitted") === diffView
          ? { state: "ready", value: diffViewStats(diffView, [], selectedGitDiff.fileIndex ?? []) }
          : { state: "loading", value: null },
  }, policy);
  // Disclosure choices belong to this session and survive reload; the mode
  // never writes them.
  const disclosureKey = parentSessionId ?? "";
  const remember = (change: (store: ReturnType<typeof useWorkspaceDisclosureStore.getState>) => void) => {
    change(useWorkspaceDisclosureStore.getState());
    if (parentSessionId) void persistWorkspaceDisclosure(parentSessionId).catch(() => undefined);
  };
  const sectionOpen = (section: WorkspacePanelSection) => section.id === "sources" && sourceActionsOpen
    ? true
    : disclosure.sections[section.id] ?? section.defaultOpen;
  // Expanded Progress keeps the current task in view as it advances, without
  // moving anything else.
  useEffect(() => {
    if (!disclosure.progressExpanded || !currentTaskId) return;
    anchorRef.current
      ?.closest<HTMLElement>("[data-chat-surface]")
      ?.querySelector<HTMLElement>(`[data-workspace-task-current="true"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [currentTaskId, disclosure.progressExpanded]);

  const openOutput = (key: string) => {
    if (!parentSessionId) return;
    const store = usePlanArtifactStore.getState();
    if (planProjectionForSession(store, parentSessionId).closedArtifactKeys.includes(key)) {
      store.reopenArtifact(parentSessionId, key);
    } else {
      store.setActiveArtifact(parentSessionId, key);
    }
    onOpenSurface("artifacts");
  };
  const openSource = (sourceId: string) => {
    const source = citationById.get(sourceId);
    if (!source || !parentSessionId) return;
    setSourceBusy(sourceId);
    void openAgentRunSource(source, parentSessionId, workspaceRoot, (ownerSessionId) => {
      if (ownerSessionId === parentSessionId) onOpenSurface("files");
      else openCodeSurface(ownerSessionId);
    })
      .finally(() => setSourceBusy(null));
  };
  // Adding a source goes through this chat's own composer, so it lands in the
  // same place a paperclip click would.
  const [sourceActionsOpen, setSourceActionsOpen] = useState(false);
  const runSourceAction = (actionId: string) => {
    setSourceActionsOpen(false);
    const surface = anchorRef.current?.closest<HTMLElement>("[data-chat-surface]");
    const selector = actionId === "attach-folder-read"
      ? "[data-composer-folder-read]"
      : actionId === "attach-folder-write"
        ? "[data-composer-folder-write]"
        : "input[data-composer-file-input]";
    surface?.querySelector<HTMLElement>(selector)?.click();
  };

  const onRowAction = (action: WorkspaceRowAction) => {
    if (action.kind === "open_run") onOpenSubagent(action.runId);
    else if (action.kind === "open_diff") {
      // The sidebar opens the entire selected view, not an old path filter.
      // Always re-read Git: an external commit may not have emitted the
      // session's workspace event while Live Diff was already mounted.
      surfaceCodeMode.getState().setDiffScope(null);
      void refreshWorkspaceGitStatus();
      onOpenSurface("diff");
    }
    else if (action.kind === "open_source") openSource(action.sourceId);
    else if (action.kind === "expand_sources") remember((store) => {
      store.setSectionOpen(disclosureKey, "sources", true);
      store.setSectionExpanded(disclosureKey, "sources", true);
    });
    else if (action.kind === "open_output") openOutput(action.key);
    else if (action.kind === "open_branch") setBranchPickerOpen((open) => !open);
    else if (action.kind === "open_git") {
      void gitEntry.open();
    }
  };
  const workspaceLabel = workspaceTruth?.placement === "takeover"
    ? workspacePrimaryLabel(effectiveWorkspaceRoot, takeoverRunLabel).label
    : workspaceTruth?.placement === "isolated" ? "Isolated Main workspace" : null;
  const rowButton = "flex h-10 w-full items-center gap-2 rounded-lg px-2 text-left text-[14px] text-[var(--text-secondary)] hover:bg-white/5";
  const refreshGitWorkspace = async () => {
    await surfaceCodeMode.getState().refresh();
    if (!paneSessionId) return;
    try {
      const value = await sessionWorkspaceStatus(paneSessionId);
      if (paneSessionRef.current === paneSessionId) setWorkspaceStatus({ state: "ready", value });
    } catch (error) {
      if (paneSessionRef.current === paneSessionId) setWorkspaceStatus((previous) => ({
        state: previous.value?.sessionId === paneSessionId ? "stale" : "unavailable",
        value: previous.value?.sessionId === paneSessionId ? previous.value : null,
      }));
      throw error;
    }
  };
  const branchAction = async (action: () => Promise<void>) => {
    try {
      await action(); await refreshGitWorkspace();
      if (paneSessionRef.current === paneSessionId) setBranchPickerOpen(false);
    } catch (error) {
      await refreshGitWorkspace().catch(() => undefined);
      surfaceCodeMode.setState({ gitBranchError: describeError(error) });
      throw error;
    }
  };
  return (
    <div ref={anchorRef} className="contents">
      <WorkspaceCard
        model={model}
        mode={mode}
        compact={compact}
        projectLabel={projectRoot ? workspacePrimaryLabel(projectRoot, null).label : null}
        workspaceLabel={workspaceLabel}
        currentTaskId={currentTaskId}
        menu={<WorkspacePaneMenu
          actions={workspaceMenuActions(policy, Boolean(projectRoot))}
          onAction={(action) => {
            if (action === "resetLayout") resetWorkspaceLayout(WORKSTATION_LAYOUT_ID);
            else onOpenSurface(action);
          }}
        />}
        sectionOpen={sectionOpen}
        onToggleSection={(id, open) => {
          if (id === "sources" && !open) setSourceActionsOpen(false);
          remember((store) => store.setSectionOpen(disclosureKey, id, open));
        }}
        onExpandSection={(id, expanded) => remember((store) => {
          if (id === "progress") store.setProgressExpanded(disclosureKey, expanded);
          else store.setSectionExpanded(disclosureKey, id, expanded);
        })}
        historyOpen={disclosure.historyOpen ?? false}
        onToggleHistory={(open) => remember((store) => store.setHistoryOpen(disclosureKey, open))}
        onEscalate={() => void chatStore.getState().setInteractionMode("agentic").catch(() => undefined)}
        onRowAction={onRowAction}
        isSourceBusy={(id) => sourceBusy === id}
        sourceActionsOpen={sourceActionsOpen}
        onAddSource={() => {
          if (!sourceActionsOpen) remember((store) => store.setSectionOpen(disclosureKey, "sources", true));
          setSourceActionsOpen((open) => !open);
        }}
        sourceActions={WORKSPACE_SOURCE_ACTIONS.map((action) => (
          <button key={action.id} type="button" data-workspace-source-action={action.id}
            onClick={() => runSourceAction(action.id)} className={rowButton}>
            <Plus size={16} /><span>{action.label}</span>
          </button>
        ))}
        branchPicker={branchPickerOpen && policy.promoteGit ? <BranchPicker
          branches={gitBranches} loading={gitBranchLoading} error={gitBranchError}
          onClose={() => setBranchPickerOpen(false)}
          onCheckout={(name) => branchAction(() => checkoutBranch(name))}
          onCreate={(name) => branchAction(() => createAndCheckoutBranch(name))}
        /> : undefined}
        gitDiffSelector={policy.promoteGit ? (
          <div className="flex items-center gap-1">
            <div className="min-w-0 flex-1">
              <DiffViewSelect value={diffView} onChange={(view) => {
                setDiffView(view);
                setBranchPickerOpen(false);
              }} />
            </div>
            {diffView === "branch" && (
              <button type="button" aria-label="Switch branch" title="Switch branch"
                onClick={() => setBranchPickerOpen((open) => !open)}
                className="mr-2 rounded-control p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]">
                <GitBranch size={15} />
              </button>
            )}
          </div>
        ) : undefined}
      />
      {gitEntry.error && <div role="alert" className="absolute right-4 top-12 z-30 rounded-lg bg-[var(--glass-bg-strong)] p-3 text-[14px] text-[var(--status-red)]">{gitEntry.error}</div>}
      {gitEntry.owner && <WorkspaceGitModal
        key={gitEntry.owner}
        sessionId={gitEntry.owner}
        onClose={gitEntry.close}
        onChanged={refreshGitWorkspace}
      />}
    </div>
  );
}

async function sendSubagentSurfaceMessage(
  store: ChatHistoryStoreHook,
  session: AgentRunSession,
  content: string,
  options: { attachments?: SmartPasteAttachment[]; modelContent?: string; modelContentPrepared?: boolean } = {},
): Promise<boolean> {
  const trimmed = content.trim();
  const state = store.getState();
  const composerAttachments = state.smartPasteAttachments;
  const pendingAttachments = [...composerAttachments, ...(options.attachments ?? [])];
  const visibleContent = trimmed || (pendingAttachments.length > 0 ? "Attached context." : "");
  if (!visibleContent) throw new Error("Cannot send an empty chat message.");
  const prepared = await prepareAttachmentsForSend(pendingAttachments, trimmed);
  const persisted = await persistImageAttachmentsForSession(session.sessionId, prepared);
  const messageId = createChatMessageId("user");
  const modelContent = options.modelContent?.trim()
    ? options.modelContentPrepared
      ? options.modelContent
      : persisted.length > 0
        ? buildQueuedAttachmentModelContent(options.modelContent, persisted)
        : options.modelContent
    : persisted.length > 0
      ? buildQueuedAttachmentModelContent(visibleContent, persisted)
      : undefined;
  const userMessage: ChatTimelineMessage = {
    id: messageId,
    role: "user",
    content: visibleContent,
    attachments: persisted.length > 0 ? persisted : undefined,
    modelContent,
    status: "ready",
    createdAt: Date.now(),
  };
  const currentMessages = store.getState().messages;
  // A direct Human message to a live Subagent is the NEXT conversation turn.
  // The active assistant shell is already the durable chronology fence for A,
  // so B belongs after it, never before the response it is waiting behind.
  const nextMessages = [...currentMessages, userMessage];
  store.setState({
    messages: nextMessages,
    smartPasteAttachments: [],
    smartPasteError: null,
    pendingAnchorUserMessageId: messageId,
  });
  try {
    const live = await messageAgentRun(
      session.sessionId,
      session.run.parentSessionId,
      visibleContent,
      session.run.status === "ready_for_review",
      {
        messageId,
        // Inline image bytes are a renderer cache only. The asset reference is
        // the durable representation stored in the run session.
        attachments: persisted.length > 0
          ? persisted.map(serializeSmartPasteAttachment)
          : undefined,
        modelContent,
      },
    );
    await useAgentRunStore.getState().load(session.run.parentSessionId);
    return live;
  } catch (error) {
    store.setState((current) => ({
      messages: current.messages.filter((message) => message.id !== messageId),
      smartPasteAttachments: composerAttachments,
    }));
    await rollbackImageAttachmentsForSession(session.sessionId, prepared, persisted).catch(() => undefined);
    throw error;
  }
}

function SubagentChatSurface({
  session,
  setActiveView,
}: {
  session: AgentRunSession;
  setActiveView: (view: ViewId) => void;
}) {
  const run = session.run;
  const runId = session.sessionId;
  // A run session's own store, resolved from its id like every other session.
  const store = useSurfaceChatStore(`run:${runId}`, runId);
  const parentSessionId = run.parentSessionId;
  // P9.3 recovery-action failures surface as a bounded local message; the
  // roster reload carries the durable state either way.
  const [operationalActionError, setOperationalActionError] = useState<string | null>(null);
  // The mount-time run is only a fallback signal until the roster answers;
  // readable inside the effect without making the prop a dependency.
  const runRef = useRef(run);
  runRef.current = run;

  useEffect(() => {
    let cancelled = false;
    let unregisterRenderRoll: (() => void) | null = null;
    let attachedRequestId: string | null = null;
    let attachedMetrics: ReturnType<typeof createAttachedWorkerGenerationMetrics> | null = null;
    let stopTimingsListener: (() => void) | null = null;
    let stopUsageListener: (() => void) | null = null;
    let metricsStopped = false;
    const stopMetrics = () => {
      metricsStopped = true;
      stopTimingsListener?.();
      stopUsageListener?.();
      stopTimingsListener = null;
      stopUsageListener = null;
      attachedMetrics?.dispose();
      attachedMetrics = null;
    };
    // Issue 5: one release point for everything the CURRENTLY attached request
    // owns. A request transition (A1 -> A2) must detach the obsolete listeners
    // — render-roll, timings, usage, metrics, the attached stream — before the
    // new request's are registered, without re-running this effect and without
    // touching the conversation component or its store.
    const releaseAttachment = () => {
      unregisterRenderRoll?.();
      unregisterRenderRoll = null;
      if (attachedRequestId) {
        useInferenceStreamStore.getState().detachAttachedStream(runId, attachedRequestId);
        attachedRequestId = null;
      }
      stopMetrics();
    };

    // Issue 7: ordinary completion converges incrementally. The settled message
    // is already self-sufficient in place; a full `loadSessionById` here would
    // hard-replace the transcript from a file the backend may not have finished
    // writing, discarding reasoning rows, tool-timeline presentation state and
    // the locally settled answer. `convergeWorkerTranscript` merges by stable
    // message id instead.
    const convergeDurableTranscript = () => convergeWorkerTranscript(store, runId);

    const attachToRequest = async (
      requestId: string,
      messageId: string,
      isCurrent: () => boolean,
    ) => {
      // The store must belong to this run session before anything is appended
      // to it: a first open binds here, a request transition finds it bound.
      if (store.getState().sessionId !== runId) {
        await store.getState().loadSessionById(runId);
      }
      // A superseded attach must bail after every await: resuming after a newer
      // decision would register obsolete listeners or claim the attachment slot
      // for a request the roster already left behind.
      if (cancelled || !isCurrent()) return;
      const durableSession = await loadSession(runId).catch(() => null);
      if (cancelled || !isCurrent()) return;
      if (durableSession) {
        // Missed updates converge at attach time: whatever the backend
        // committed while no renderer was attached is folded in by stable id —
        // except the message this attachment is about to stream into, which
        // the live stream owns.
        const attachDurable = durableSession.messages
          .map(restoreSessionMessage)
          .filter((message) => !isModeSwitchNotice(message));
        const merged = mergeWorkerTranscriptIncrementally({
          held: store.getState().messages,
          durable: attachDurable,
          liveMessageIds: new Set<string>([messageId]),
        });
        if (merged !== store.getState().messages) store.setState({ messages: merged });
        // Seed the durable-index registry from this full read, so the FIRST
        // post-attach delta is a true delta against a complete manifest
        // instead of a one-time full sync, and every later weave has anchors.
        registerWorkerDurableIndexes(runId, attachDurable);
      }
      // Everything from here to `attachedRequestId = requestId` is synchronous,
      // so one more check covers the shell, the stream record, the metrics
      // bridge and the roll listener as a unit.
      if (cancelled || !isCurrent()) return;
      let liveMessageId = messageId;
      const current = store.getState();
      const durableHost = durableSession?.messages.find((message) => message.id === messageId);
      const heldHost = current.messages.find((message) => message.id === messageId);
      let segmentContent = durableHost?.content ?? heldHost?.content ?? "";
      let segmentReasoning = durableHost?.reasoningContent ?? heldHost?.reasoningContent ?? "";
      const shell: ChatTimelineMessage = {
        id: messageId,
        role: "assistant",
        content: "",
        reasoningContent: "",
        status: "streaming",
        requestId,
        answerStarted: false,
        createdAt: Date.now(),
      };
      store.setState({
        messages: current.messages.some((message) => message.id === messageId)
          ? current.messages.map((message) => message.id === messageId ? { ...message, status: "streaming", requestId } : message)
          : [...current.messages, shell],
        activeAssistantMessageId: messageId,
      });
      const streaming = useStreamingMessageStore.getState();
      if (!streaming.hasStream(messageId)) {
        streaming.startStream(messageId);
        if (segmentContent || segmentReasoning) {
          notifyStreamingMessage(messageId, segmentContent, segmentReasoning);
        }
      } else {
        streaming.activateStream(messageId);
        const attachedSnapshot = streaming.getStreamSnapshot(messageId);
        segmentContent = attachedSnapshot?.content ?? segmentContent;
        segmentReasoning = attachedSnapshot?.reasoningContent ?? segmentReasoning;
      }

      // Workers start in the backend and bypass chatHistoryStore's ordinary
      // live-metrics lifecycle. Attach to the EXISTING run and use its own
      // session/message identity, including when this pane opens mid-stream.
      const hostStartedAt = durableHost?.createdAt ?? heldHost?.createdAt;
      const startedAt = typeof hostStartedAt === "number" && Number.isFinite(hostStartedAt) && hostStartedAt > 0
        ? Math.min(Date.now(), hostStartedAt)
        : Date.now();
      attachedMetrics = createAttachedWorkerGenerationMetrics(
        runId, messageId, startedAt, segmentContent, segmentReasoning,
      );
      metricsStopped = false;
      void listenInferenceTimings((payload) => {
        if (payload.requestId === requestId) attachedMetrics?.timings(payload);
      }).then((unlisten) => {
        if (cancelled || metricsStopped || !isCurrent()) unlisten();
        else stopTimingsListener = unlisten;
      }).catch(() => undefined);
      void listenFrontierUsageRecorded((usage) => {
        if (usage.requestId !== requestId) return;
        const count = usage.output?.totalOutputTokens;
        if (count?.status === "reported" && typeof count.value === "number") {
          attachedMetrics?.providerUsage(count.value, usage.usageRecordId);
        }
      }).then((unlisten) => {
        if (cancelled || metricsStopped || !isCurrent()) unlisten();
        else stopUsageListener = unlisten;
      }).catch(() => undefined);

      const settleLiveSegment = (status: "ready" | "stopped" | "error", turnPerformance?: TurnPerformance | null) => {
        const snapshot = streaming.getStreamSnapshot(liveMessageId);
        const finalContent = finalAssistantContent(
          streaming.presentationContent(liveMessageId),
          (snapshot?.flushedContentLength ?? 0) > 0,
          segmentContent,
        );
        const finalReasoning = snapshot?.reasoningContent || segmentReasoning;
        const finalMetrics = attachedMetrics?.finish();
        // The transcript message becomes self-sufficient BEFORE the live stream
        // is retired. This is the same invariant Main relies on: switching the
        // renderer from live stream -> message.content can never expose an empty
        // assistant shell while the durable backend commit catches up.
        store.setState((state) => ({
          messages: settleAssistantMessageList(
            state.messages, liveMessageId,
            { requestId, content: finalContent, reasoningContent: finalReasoning, status },
          ).map((message) => message.id === liveMessageId
            ? {
                ...message,
                ...finalMetrics,
                ...(turnPerformance ? { turnPerformance } : {}),
              }
            : message),
          isStreaming: false,
          activeRequestId: state.activeRequestId === requestId ? null : state.activeRequestId,
          activeAssistantMessageId:
            state.activeAssistantMessageId === liveMessageId ? null : state.activeAssistantMessageId,
        }));
        streaming.stopStream(liveMessageId);
        stopMetrics();
      };

      unregisterRenderRoll = listenForAssistantRenderSegmentRoll(requestId, (roll) => {
        if (roll.sessionId && roll.sessionId !== runId) return;
        const priorSnapshot = streaming.getStreamSnapshot(roll.hostMessageId);
        const priorContent = finalAssistantContent(
          streaming.presentationContent(roll.hostMessageId),
          (priorSnapshot?.flushedContentLength ?? 0) > 0,
          segmentContent,
        );
        const priorReasoning = priorSnapshot?.reasoningContent || segmentReasoning;

        store.setState((state) => ({
          messages: rollAttachedAssistantMessages(
            state.messages,
            roll,
            priorContent,
            priorReasoning,
          ),
          activeAssistantMessageId: roll.segmentId,
          isStreaming: true,
        }));
        streaming.stopStream(roll.hostMessageId);
        attachedMetrics?.roll(roll.hostMessageId, roll.segmentId);
        liveMessageId = roll.segmentId;
        segmentContent = "";
        segmentReasoning = "";
        if (!streaming.hasStream(liveMessageId)) streaming.startStream(liveMessageId);
        else streaming.activateStream(liveMessageId);
        useInferenceStreamStore.getState().rerouteStreamHost(requestId, liveMessageId);
        useSessionRuntimeStore.getState().applyEvent({
          sessionId: runId,
          requestId,
          status: "streaming",
          streamingMessageId: liveMessageId,
        });

        // The peer message is persisted before it is injected, but the mounted
        // worker surface can learn about the rollover event before its own
        // transcript has reconciled that message. Reconcile, then re-run the
        // idempotent placement so chronology converges to A1 -> Agent -> A2
        // without duplicating or clearing the live continuation.
        void store.getState().reconcileSession(runId).then(() => {
          store.setState((state) => ({
            messages: rollAttachedAssistantMessages(
              state.messages,
              roll,
              priorContent,
              priorReasoning,
            ),
          }));
        });
      });

      attachedRequestId = requestId;
      await useInferenceStreamStore.getState().attachStream(runId, requestId, {
        hostMessageId: messageId,
        onToken: (payload) => {
          // streamReset is control state: the attached run was already
          // rewound to the committed boundary inside attachStream; sync the
          // visible surface (and fire the reasoning rollback) instead of
          // notifying with stale accumulated content.
          if (isStreamResetToken(payload)) {
            attachedMetrics?.token(payload);
            streaming.resetToCommittedBoundary(liveMessageId);
            const snapshot = streaming.getStreamSnapshot(liveMessageId);
            segmentContent = snapshot?.content ?? "";
            segmentReasoning = snapshot?.reasoningContent ?? "";
            attachedMetrics?.resetToCommittedContent(segmentContent, segmentReasoning);
            return;
          }
          attachedMetrics?.token(payload);
          const kind = payload.kind ?? "content";
          if (kind === "reasoning") segmentReasoning += payload.token;
          else if (kind === "content") segmentContent += payload.token;
          notifyStreamingMessage(
            liveMessageId,
            segmentContent,
            segmentReasoning,
            kind === "reasoning" ? "reasoning" : kind === "content" ? "content" : undefined,
          );
        },
        onMidStreamTransportFailure: () => {
          attachedMetrics?.token({ requestId, token: "", kind: "streamReset" });
          const snapshot = streaming.getStreamSnapshot(liveMessageId);
          attachedMetrics?.resetToCommittedContent(snapshot?.content ?? "", snapshot?.reasoningContent ?? "");
        },
        onDone: (payload) => {
          settleLiveSegment(payload.finishReason === "abort" ? "stopped" : "ready", payload.turnPerformance);
          // Ordinary completion converges incrementally: the settled message
          // stays in place, and whatever the backend has committed (or commits
          // next, via agentRunsChanged) merges in by stable id.
          void convergeDurableTranscript();
        },
        onError: () => {
          settleLiveSegment("error");
          void convergeDurableTranscript();
        },
      });
    };

    const follower = createWorkerRunRequestFollower({
      readActiveRequest: () => {
        const roster = useAgentRunStore.getState().rostersBySession[parentSessionId];
        const latest = roster?.runs.find((candidate) => candidate.sessionId === runId)?.run;
        if (latest) {
          return {
            requestId: latest.activeRequestId?.trim() ?? "",
            messageId: latest.activeAssistantMessageId?.trim() ?? "",
          };
        }
        // A loaded roster that has no row for this run has ANSWERED — its
        // answer is "nothing live". Only a roster that was never read falls
        // back to the mount-time prop, the one signal available then; a stale
        // prop must never resurrect a request the roster has dropped.
        if (roster) return { requestId: "", messageId: "" };
        return {
          requestId: runRef.current.activeRequestId?.trim() ?? "",
          messageId: runRef.current.activeAssistantMessageId?.trim() ?? "",
        };
      },
      refreshRoster: async () => {
        // The pane may open after the backend already rolled A1 -> A2 while no
        // renderer was mounted. Read the authoritative roster once before
        // choosing what request/message to attach to.
        await useAgentRunStore.getState().load(parentSessionId).catch(() => undefined);
      },
      detach: releaseAttachment,
      attach: (request, context) =>
        attachToRequest(request.requestId, request.messageId, context.isCurrent),
      standDown: async (read) => {
        const attached = useInferenceStreamStore.getState().runsBySession[runId];
        if (attached) useInferenceStreamStore.getState().retireAttachedStream(runId, attached.requestId);
        if (read.messageId) useStreamingMessageStore.getState().stopStream(read.messageId);
        // Bind-once for a first open that found nothing live; then converge
        // incrementally — never a full loadSessionById over a transcript this
        // surface may already hold presentation state for.
        if (store.getState().sessionId !== runId) {
          await store.getState().loadSessionById(runId);
          return;
        }
        await convergeDurableTranscript();
      },
      onError: (error) => {
        stopMetrics();
        console.error("[workspace] failed to attach Subagent ChatSurface", error);
      },
    });

    // Event-driven: the roster store is reloaded on every `agentRunsChanged`,
    // so a request transition reaches this surface whether or not the parent
    // re-rendered, and the prop — which can be one event behind — is never
    // trusted for the switch.
    const unsubscribeRoster = useAgentRunStore.subscribe(() => {
      if (cancelled) return;
      void follower.follow();
    });
    void follower.follow();

    return () => {
      cancelled = true;
      follower.dispose();
      unsubscribeRoster();
      releaseAttachment();
    };
  // A rollover changes the assistant message ID *within the same request*.
  // Keep the attached tracker alive across that change; its roll() rebinds
  // the footer without resetting the clock or the accumulated decode data. A
  // request TRANSITION is followed event-driven through the roster store
  // subscription above, so the prop's activeRequestId is deliberately not a
  // dependency: re-running this effect for it would tear the attachment down
  // on stale data instead of following the roster.
  }, [parentSessionId, runId, store]);

  const adapter = useMemo<ChatSurfaceAdapter>(() => ({
    kind: "subagent",
    label: run.displayName,
    sendMessage: (content, options) => sendSubagentSurfaceMessage(store, session, content, options),
    steerActive: (content) => sendSubagentSurfaceMessage(store, session, content),
    sendSkillMessage: async (skill, args, visible) => {
      const attachment: SmartPasteAttachment = {
        id: createChatMessageId("skill-attachment"),
        filename: `skill:${skill.id}`,
        text: skill.content,
        characterCount: skill.content.length,
        mode: "context",
        createdAt: Date.now(),
        kind: "document",
        displayLabel: `▶ skill: ${skill.name}`,
      };
      const trimmedArgs = args.trim();
      await sendSubagentSurfaceMessage(
        store,
        session,
        visible?.trim() || trimmedArgs || `Apply the "${skill.name}" skill.`,
        { attachments: [attachment] },
      );
    },
    stopActive: async () => {
      await stopAgentRun(runId, parentSessionId);
      const attached = useInferenceStreamStore.getState().runsBySession[runId];
      if (attached) useInferenceStreamStore.getState().retireAttachedStream(runId, attached.requestId);
      await useAgentRunStore.getState().load(parentSessionId);
      await store.getState().loadSessionById(runId);
      return true;
    },
  }), [parentSessionId, run.displayName, runId, session, store]);

  // P9.3: the run's operational truth panel rides above the chat timeline, so
  // workspace/capability/result/environment/validation truth and real recovery
  // actions are visible without opening any log.
  return (
    <div className="flex h-full min-h-0 flex-col">
      {run.detail && (
        <div className="shrink-0 px-3 pt-2">
          <AgentRunOperationalPanel
            session={session}
            onError={setOperationalActionError}
          />
          {operationalActionError && (
            <div className="mt-1 rounded-control border border-[rgba(201,76,76,0.5)] bg-[rgba(120,32,32,0.2)] px-2.5 py-1.5 text-label text-[var(--status-red)]">
              {operationalActionError}
            </div>
          )}
        </div>
      )}
      <div className="min-h-0 flex-1">
        <WorkerAuthorityProvider
          value={{
            // The worker surface must represent the authority actually controlling
            // execution: the parent session's effective posture, which run_turn
            // derives on every turn. Displaying the run's own (never-configured)
            // autonomous state used to show "Ask Permission" over an
            // Autonomous-executing worker.
            parentSessionId: run.parentSessionId,
            runLabel: run.displayName,
          }}
        >
          <ChatSurface
            surfaceId={`run:${runId}`}
            sessionId={runId}
            setActiveView={setActiveView}
            sessionAdapter={adapter}
          />
        </WorkerAuthorityProvider>
      </div>
    </div>
  );
}

/**
 * The shared workstation tree. Every main-agent session is just another
 * ordinary surface in this tree, with its own session-owned panels and runs.
 * There is no separate multi-session mode or two-session ceiling.
 */
function SessionWorkspaceLayout({
  setActiveView,
  navigationCollapsed,
  onToggleNavigation,
}: {
  setActiveView: (view: ViewId) => void;
  navigationCollapsed: boolean;
  onToggleNavigation: () => void;
}) {
  const sessionBySurface = useSurfaceFocusStore((state) => state.sessionBySurface);
  const pulses = usePulseStore((state) => state.pulses);
  const pulseDisplayNames = useMemo(() => new Map(pulses.map((pulse) => [pulse.sessionId, `Pulse ${pulse.ordinal}`])), [pulses]);
  const pulseOwnerIds = useMemo(() => new Set(pulseDisplayNames.keys()), [pulseDisplayNames]);
  const rosters = useAgentRunStore((state) => state.rostersBySession);
  const runs = useMemo(() => Object.values(rosters).flatMap((roster) => roster.runs), [rosters]);
  const byId = useMemo(() => new Map(runs.map((session) => [session.sessionId, session])), [runs]);
  const runIdentities = useMemo(() => new Map(runs.map((session) => [session.sessionId, {
    parentSessionId: session.run.parentSessionId,
    displayName: session.run.displayName,
  }])), [runs]);
  const sessionListRefreshToken = useSessionListRefreshToken();
  const [catalogMainDisplayNames, setCatalogMainDisplayNames] = useState<Record<string, string>>({});
  useEffect(() => {
    let cancelled = false;
    void loadCatalogMainDisplayNames().then((names) => {
      if (cancelled) return;
      setCatalogMainDisplayNames(Object.fromEntries(names));
    }).catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [sessionListRefreshToken]);
  const mainDisplayNames = useMemo(() => {
    const names = new Map<string, string>(Object.entries(catalogMainDisplayNames));
    for (const store of allChatHistoryStores()) {
      const state = store.getState();
      if (state.sessionId && state.mainAgentDisplayName) names.set(state.sessionId, state.mainAgentDisplayName);
    }
    return names;
  }, [catalogMainDisplayNames, sessionListRefreshToken]);
  const ownerDisplayNames = useMemo(() => {
    const names = new Map(mainDisplayNames);
    for (const [id, name] of pulseDisplayNames) names.set(id, name);
    return names;
  }, [mainDisplayNames, pulseDisplayNames]);
  const [runActionError, setRunActionError] = useState<{ runId: string; message: string } | null>(null);
  // P9.1: durable cleanup truth returned by complete-takeover — non-null means
  // the private workspace is retained despite finalization.
  const [takeoverCleanupWarning, setTakeoverCleanupWarning] = useState<{
    runId: string;
    message: string;
  } | null>(null);
  const storedLayout = useWorkspaceLayoutStore((state) => state.layoutsBySession[WORKSTATION_LAYOUT_ID]);
  const moveSurface = useWorkspaceLayoutStore((state) => state.moveSurface);
  const resizeSplit = useWorkspaceLayoutStore((state) => state.resizeSplit);
  const fallbackLayout = useMemo(() => defaultWorkspaceLayout(), []);
  const layout = storedLayout ?? fallbackLayout;
  const geometry = useMemo(() => workspaceLayoutGeometry(layout), [layout]);
  // Split ratios and active tabs change geometry, not surface ownership. Keep
  // this list stable so dragging a divider cannot restart catalog hydration.
  const surfaces = useWorkspaceLayoutStore(useShallow((state) =>
    workspaceSurfaces(state.layoutsBySession[WORKSTATION_LAYOUT_ID] ?? fallbackLayout),
  ));
  const byIdRef = useRef(byId);
  byIdRef.current = byId;
  const surfacesRef = useRef(surfaces);
  surfacesRef.current = surfaces;
  // The docked command monitor has per-owner selection, not workspace-card
  // state. Closing the monitor doesn't clear background jobs or their logs.
  const [backgroundTaskTargets, setBackgroundTaskTargets] = useState<Record<string, BackgroundTaskOpenDetail>>({});
  const showBackgroundTask = useCallback((ownerSessionId: string, target: BackgroundTaskOpenDetail) => {
    setBackgroundTaskTargets((current) => ({ ...current, [ownerSessionId]: target }));
    openSessionWorkspaceSurface(ownerSessionId, {
      id: "backgroundTasks", kind: "backgroundTasks", title: workstationPanelLabel("backgroundTasks"),
    });
  }, []);
  // Legacy attention routes may enqueue before the chat workstation mounts.
  // Consume the handoff at the workstation level; never force open the
  // Workspace card or embed command output in its narrow sidebar.
  useEffect(() => {
    const consume = () => {
      for (const sessionId of Object.values(sessionBySurface)) {
        if (!sessionId) continue;
        const target = takePendingBackgroundTaskOpen(sessionId);
        if (target) showBackgroundTask(sessionId, target);
      }
    };
    consume();
    return subscribePendingBackgroundTaskOpens(consume);
  }, [sessionBySurface, showBackgroundTask]);
  useEffect(() => {
    void resolveWorkstationSurfaceRunOwners(
      surfaces,
      sessionBySurface,
      mainDisplayNames,
      runIdentities,
      pulseOwnerIds,
    );
  }, [mainDisplayNames, runIdentities, sessionBySurface, surfaces, pulseOwnerIds]);
  const containerRef = useRef<HTMLDivElement>(null);
  const [draggingSurfaceId, setDraggingSurfaceId] = useState<string | null>(null);
  const [dropTarget, setDropTarget] = useState<{ groupId: string; zone: WorkspaceDropZone } | null>(null);

  useEffect(() => {
    let disposed = false;
    const openBackgroundTask = (event: Event) => {
      const detail = (event as CustomEvent<Partial<BackgroundTaskOpenDetail>>).detail;
      if (!detail || typeof detail.sessionId !== "string" || typeof detail.handle !== "string") return;
      const sessionId = detail.sessionId;
      const handle = detail.handle;
      void (async () => {
        const snapshot = await listBackgroundCommandJobs(sessionId).catch(() => null);
        const job = snapshot?.jobs.find((candidate) =>
          candidate.sessionId === sessionId && candidate.handle === handle);
        if (!job) return;
        const run = byIdRef.current.get(sessionId);
        const mountedRun = surfacesRef.current.find((surface) =>
          surface.kind === "subagent" && surface.resourceId === sessionId);
        const surfaceSessionId = run?.run.parentSessionId?.trim()
          || mountedRun?.ownerSessionId?.trim()
          || sessionId;
        const opened = await openSessionInFocusedSurface(surfaceSessionId);
        if (disposed || !opened) return;
        showBackgroundTask(surfaceSessionId, { sessionId: job.sessionId, handle: job.handle });
      })();
    };
    window.addEventListener(BACKGROUND_TASK_OPEN_EVENT, openBackgroundTask);
    return () => {
      disposed = true;
      window.removeEventListener(BACKGROUND_TASK_OPEN_EVENT, openBackgroundTask);
    };
  }, [showBackgroundTask]);

  const openCompatibleSurface = useCallback((parentSessionId: string | null, kind: Exclude<WorkspaceSurfaceKind, "main" | "subagent">) => {
    if (!parentSessionId) return;
    openSessionWorkspaceSurface(parentSessionId, { id: kind, kind, title: workstationPanelLabel(kind) });
  }, []);

  const openSubagent = useCallback(async (parentSessionId: string | null, runId: string) => {
    if (!parentSessionId) return;
    const session = byId.get(runId);
    if (!session || session.run.parentSessionId !== parentSessionId) return;
    // A run session gets its own persistent store, hydrated once.
    //
    // Hydration failing must not be the same as the user not clicking. Both
    // callers discard this promise, so a throw in the load left the click with
    // no surface and no message — the whole visible symptom of a crash inside
    // `loadSessionById` was a chip that did nothing.
    try {
      await openSessionStore(runId);
    } catch (error) {
      console.error("[workspace] failed to open Subagent session", runId, error);
      return;
    }
    openSessionWorkspaceSurface(parentSessionId, {
      id: `subagent:${runId}`,
      kind: "subagent",
      title: session.run.displayName,
      resourceId: runId,
    });
  }, [byId]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void listenTauriEvent<{ parentSessionId?: string; runId?: string }>(
      "workspace-open-subagent",
      (event) => {
        if (!event.payload.parentSessionId || !event.payload.runId) return;
        void openSubagent(event.payload.parentSessionId, event.payload.runId);
      },
    ).then((next) => {
      if (disposed) next();
      else unlisten = next;
    }).catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [openSubagent]);

  const beginResize = (splitId: string, axis: "row" | "column", rect: { x: number; y: number; width: number; height: number }, event: ReactPointerEvent) => {
    event.preventDefault();
    const move = (pointer: globalThis.PointerEvent) => {
      const bounds = containerRef.current?.getBoundingClientRect();
      if (!bounds || bounds.width <= 0 || bounds.height <= 0) return;
      const position = axis === "row"
        ? (pointer.clientX - bounds.left) / bounds.width
        : (pointer.clientY - bounds.top) / bounds.height;
      const start = axis === "row" ? rect.x : rect.y;
      const size = axis === "row" ? rect.width : rect.height;
      resizeSplit(WORKSTATION_LAYOUT_ID, splitId, (position - start) / size);
    };
    const stop = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", stop);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", stop, { once: true });
  };

  const dropZone = (event: DragEvent<HTMLElement>): WorkspaceDropZone => {
    const bounds = event.currentTarget.getBoundingClientRect();
    const x = (event.clientX - bounds.left) / Math.max(1, bounds.width);
    const y = (event.clientY - bounds.top) / Math.max(1, bounds.height);
    if (x < 0.24) return "left";
    if (x > 0.76) return "right";
    if (y < 0.24) return "top";
    if (y > 0.76) return "bottom";
    return "center";
  };

  const showGroupChrome = surfaces.length > 1;
  const displayNameForSurface = useCallback((surface: (typeof surfaces)[number]) => {
    const mainSessionId = surface.kind === "main"
      ? sessionBySurface[sessionSurfaceRoutingId(surface.id)] ?? surface.resourceId ?? null
      : null;
    return workstationSurfaceDisplayName(surface, mainSessionId, ownerDisplayNames, runIdentities);
  }, [ownerDisplayNames, runIdentities, sessionBySurface]);

  return (
    <div
      data-session-workspace
      data-layout-groups={geometry.groups.length}
      className="relative h-full w-full overflow-hidden bg-[var(--bg-base)]"
    >
      <LeftRail activeView="chat" setActiveView={setActiveView} collapsed={navigationCollapsed} onToggle={onToggleNavigation} />
      <div
        ref={containerRef}
        data-workstation-surface-region
        className="absolute bottom-0 left-[var(--app-nav-width)] right-0 top-0 overflow-hidden"
      >
      {surfaces.map((surface) => {
        const surfaceId = sessionSurfaceRoutingId(surface.id);
        const parentSessionId = surface.kind === "main"
          ? sessionBySurface[surfaceId] ?? surface.resourceId ?? null
          : surface.ownerSessionId ?? null;
        const placement = geometry.groups.find(({ group }) => group.tabs.some((tab) => tab.id === surface.id));
        if (!placement) return null;
        const active = placement.group.activeId === surface.id;
        const run = surface.kind === "subagent" && surface.resourceId ? byId.get(surface.resourceId) ?? null : null;
        return (
          <motion.section
            key={surface.id}
            data-workspace-surface={surface.id}
            data-workspace-surface-kind={surface.kind}
            data-workspace-surface-active={active}
            initial={surface.kind === "main" ? false : { x: 28, opacity: 0 }}
            animate={{ x: 0, opacity: active ? 1 : 0 }}
            transition={{ duration: 0.18, ease: "easeOut" }}
            aria-hidden={!active}
            className={cn(
              "absolute min-h-0 min-w-0 overflow-hidden border border-[var(--glass-border)] bg-[var(--bg-base)]",
              !active && "invisible pointer-events-none",
            )}
            style={{
              left: `${placement.rect.x * 100}%`,
              top: `${placement.rect.y * 100}%`,
              width: `${placement.rect.width * 100}%`,
              height: `${placement.rect.height * 100}%`,
              paddingTop: showGroupChrome ? 36 : 0,
            }}
          >
            <Activity mode={active ? "visible" : "hidden"}>
            <div className="relative h-full min-h-0 overflow-hidden">
              {surface.kind === "main" && (
                <MainSessionPanel
                  surfaceId={surfaceId}
                  parentSessionId={parentSessionId}
                  setActiveView={setActiveView}
                  onOpenSubagent={(runId) => void openSubagent(parentSessionId, runId)}
                  onOpenSurface={(kind) => openCompatibleSurface(parentSessionId, kind)}
                />
              )}
              {surface.kind === "subagent" && run && surface.resourceId && (
                <SubagentChatSurface
                  session={run}
                  setActiveView={setActiveView}
                />
              )}
              {/* Grid-hosted panels are siblings of the main pane, not children
                  of it, so they are outside its providers exactly as the docked
                  ones are. They belong to this workspace's own surface rather
                  than to whichever surface has focus — clicking into a subagent
                  pane must not repoint the parent's diff view. */}
              {surface.kind === "diff" && (
                <SessionPanelProviders sessionId={parentSessionId}>
                  <div className="flex h-full min-h-0 overflow-hidden">
                    <LiveDiffPanel />
                  </div>
                </SessionPanelProviders>
              )}
              {surface.kind === "files" && (
                <SessionPanelProviders sessionId={parentSessionId}>
                  <div className="flex h-full min-h-0 overflow-hidden">
                    <CodePanel />
                  </div>
                </SessionPanelProviders>
              )}
              {surface.kind === "artifacts" && (
                <SessionPanelProviders sessionId={parentSessionId}>
                  <div className="flex h-full min-h-0 w-full overflow-hidden"><ArtifactsTab /></div>
                </SessionPanelProviders>
              )}
              {surface.kind === "browser" && (
                <SessionPanelProviders sessionId={parentSessionId}>
                  <div className="flex h-full min-h-0 flex-col overflow-hidden">
                    <BrowserPanePanel
                      isActive={active}
                    />
                  </div>
                </SessionPanelProviders>
              )}
              {surface.kind === "console" && (
                <SessionPanelProviders sessionId={parentSessionId}>
                  <div className="flex h-full min-h-0 flex-col overflow-hidden">
                    <BuiltInConsolePanel mode="docked" PanelChrome={({ children }) => <>{children}</>} />
                  </div>
                </SessionPanelProviders>
              )}
              {surface.kind === "agents" && (
                <SessionPanelProviders sessionId={parentSessionId}>
                  <div className="flex h-full min-h-0 overflow-hidden">
                    <AgentRunSurface parentSessionId={parentSessionId} />
                  </div>
                </SessionPanelProviders>
              )}
              {surface.kind === "projectRoot" && (
                <SessionPanelProviders sessionId={parentSessionId}>
                  <div className="flex h-full min-h-0 overflow-hidden">
                    <CodeFilesDrawer />
                  </div>
                </SessionPanelProviders>
              )}
              {surface.kind === "backgroundTasks" && (
                <div className="flex h-full min-h-0 min-w-0 overflow-hidden" data-background-tasks-surface={parentSessionId ?? ""}>
                  <BackgroundTasksSection
                    sessionId={backgroundTaskTargets[parentSessionId ?? ""]?.sessionId ?? parentSessionId}
                    workspace={null}
                    open={active}
                    target={backgroundTaskTargets[parentSessionId ?? ""] ?? null}
                  />
                </div>
              )}
            </div>
            </Activity>
          </motion.section>
        );
      })}

      {showGroupChrome && geometry.groups.map(({ group, rect }) => {
        const activeSurface = group.tabs.find((tab) => tab.id === group.activeId) ?? group.tabs[0];
        const activeRun = activeSurface?.kind === "subagent" && activeSurface.resourceId
          ? byId.get(activeSurface.resourceId) ?? null
          : null;
        return (
          <div
            key={group.id}
            data-workspace-tab-group={group.id}
            className="absolute z-50 flex h-9 min-w-0 items-center border border-[var(--glass-border)] bg-[rgba(24,24,28,0.94)] px-1 backdrop-blur-[24px]"
            style={{ left: `${rect.x * 100}%`, top: `${rect.y * 100}%`, width: `${rect.width * 100}%` }}
          >
            <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto">
              {group.tabs.map((surface) => {
                const run = surface.kind === "subagent" && surface.resourceId ? byId.get(surface.resourceId) ?? null : null;
                const displayName = displayNameForSurface(surface);
                return (
                  <div
                    key={surface.id}
                    draggable
                    data-workspace-tab={surface.id}
                    data-active={surface.id === group.activeId}
                    onDragStart={(event) => {
                      event.dataTransfer.effectAllowed = "move";
                      event.dataTransfer.setData("application/x-codedweller-workspace-surface", surface.id);
                      // Deferred a frame ON PURPOSE. Setting this synchronously
                      // re-renders during `dragstart`, which mounts the drop
                      // overlays and disturbs the node the drag began on --
                      // and Chromium cancels a drag whose source is replaced
                      // mid-flight. Measured over CDP with a real mouse
                      // gesture: `dragstart` fired, `dragend` followed with no
                      // `dragover` between, and the drop overlays never
                      // mounted. So the whole docking layer -- split zones,
                      // moveSurface, the overlays themselves -- was reachable
                      // only by a gesture that killed itself on contact.
                      requestAnimationFrame(() => setDraggingSurfaceId(surface.id));
                    }}
                    onDragEnd={() => {
                      setDraggingSurfaceId(null);
                      setDropTarget(null);
                    }}
                    className={cn(
                      "flex h-8 shrink-0 items-center rounded-control border border-[var(--glass-border)] text-label text-[var(--text-muted)]",
                      surface.id === group.activeId && "bg-[rgba(255,255,255,0.05)] text-[var(--text-primary)]",
                    )}
                  >
                    <button type="button" onClick={() => focusWorkstationView(surface)} className="flex h-full items-center gap-2 px-3">
                      <span>{displayName}</span>
                      {run && <span className="text-micro">{runStatusLabel(run.run)}</span>}
                    </button>
                    {(
                        <button
                          type="button"
                          aria-label={`Close ${displayName} view`}
                        onClick={() => closeWorkstationView(surface)}
                        className="mr-1 rounded p-0.5 hover:bg-[rgba(255,255,255,0.08)]"
                      >
                        <X size={11} />
                      </button>
                    )}
                  </div>
                );
              })}
            </div>
            {activeRun && <WorkstationRunActions activeRun={activeRun} onError={(message) => setRunActionError(message ? { runId: activeRun.sessionId, message } : null)} onCleanupWarning={setTakeoverCleanupWarning} />}
            {activeRun && activeRun.run.integrationState === "conflict" && activeRun.run.conflictPaths && activeRun.run.conflictPaths.length > 0 && (
              <div className="pointer-events-none absolute right-2 top-10 z-[70] max-w-md rounded-control border border-[var(--glass-border)] bg-[rgba(20,20,24,0.92)] px-3 py-2 text-label text-[var(--text-primary)] shadow-lg">
                Integration conflict — nothing was integrated. Conflicting files: {activeRun.run.conflictPaths.join(", ")}
              </div>
            )}
            {activeRun && activeRun.run.cleanup && activeRun.run.cleanup.status !== "not_requested" && activeRun.run.cleanup.status !== "removed" && (
              <div className="pointer-events-none absolute right-2 top-10 z-[70] mt-9 max-w-md rounded-control border border-[var(--glass-border)] bg-[rgba(20,20,24,0.92)] px-3 py-2 text-label text-[var(--text-primary)] shadow-lg">
                {activeRun.run.cleanup.status === "failed"
                  ? activeRun.run.cleanup.failure?.retryable
                    ? "Workspace cleanup failed — the private workspace is retained. Retry cleanup from the run panel."
                    : "Workspace cleanup failed — the private workspace is retained and requires manual recovery."
                  : "Workspace cleanup in progress — the private workspace has not been removed yet."}
              </div>
            )}
            {activeRun && activeRun.run.fallout?.disposition === "unresolved" && (
              <div className="pointer-events-none absolute right-2 top-10 z-[70] mt-[72px] max-w-md rounded-control border border-[var(--glass-border)] bg-[rgba(20,20,24,0.92)] px-3 py-2 text-label text-[var(--text-primary)] shadow-lg">
                Unresolved command fallout (Worker Result r{activeRun.run.fallout.resultRevision}) — historical command effects remain unreviewed; private workspace cleanup is tracked separately.
              </div>
            )}
            {activeRun && activeRun.run.workerTruthUnavailable && (
              <div className="pointer-events-none absolute right-2 top-10 z-[70] mt-[108px] max-w-md rounded-control border border-[var(--glass-border)] bg-[rgba(20,20,24,0.92)] px-3 py-2 text-label text-[var(--text-primary)] shadow-lg">
                Worker state unavailable — Code Dweller could not read this run&apos;s durable workspace metadata.
              </div>
            )}
            {activeRun && takeoverCleanupWarning?.runId === activeRun.sessionId && (
              <div className="pointer-events-none absolute right-2 top-10 z-[70] max-w-md rounded-control border border-[rgba(201,168,76,0.45)] bg-[rgba(20,20,24,0.92)] px-3 py-2 text-label text-[var(--text-primary)] shadow-lg">
                {takeoverCleanupWarning.message}
              </div>
            )}
            {activeRun && runActionError?.runId === activeRun.sessionId && takeoverActionErrorGroupId(geometry.groups, runActionError.runId) === group.id && (
              <div data-takeover-action-error-run={activeRun.sessionId} className="pointer-events-none absolute right-2 top-10 z-[70] max-w-md rounded-control border border-[var(--glass-border)] bg-[rgba(20,20,24,0.96)] px-3 py-2 text-label text-[var(--text-primary)] shadow-lg">
                {runActionError.message}
              </div>
            )}
            {/* Every tile that came from a panel can leave the window again,
                so the detach affordance follows the tab rather than being
                special-cased to the two kinds that used to have it. */}
            {activeSurface && detachablePanelForSurface(activeSurface.kind) && (
              <button
                type="button"
                title={`Detach ${displayNameForSurface(activeSurface)}`}
                onClick={() => {
                  const panelId = detachablePanelForSurface(activeSurface.kind);
                  if (activeSurface.ownerSessionId && panelId) void detachPanel(panelId, activeSurface.ownerSessionId);
                }}
                className="rounded p-1 text-[var(--text-muted)] hover:text-[var(--text-primary)]"
              >
                <ExternalLink size={12} />
              </button>
            )}
          </div>
        );
      })}

      {geometry.splits.map(({ split, rect }) => (
        <button
          key={split.id}
          type="button"
          aria-label={split.axis === "row" ? "Resize vertical workspace divider" : "Resize horizontal workspace divider"}
          data-workspace-divider={split.id}
          data-workspace-divider-axis={split.axis}
          onPointerDown={(event) => beginResize(split.id, split.axis, rect, event)}
          className={cn(
            "absolute z-[60] bg-transparent transition hover:bg-[rgba(var(--mode-accent-rgb),0.32)]",
            split.axis === "row" ? "w-1.5 cursor-col-resize" : "h-1.5 cursor-row-resize",
          )}
          style={split.axis === "row" ? {
            left: `calc(${(rect.x + rect.width * split.ratio) * 100}% - 3px)`,
            top: `${rect.y * 100}%`,
            height: `${rect.height * 100}%`,
          } : {
            left: `${rect.x * 100}%`,
            top: `calc(${(rect.y + rect.height * split.ratio) * 100}% - 3px)`,
            width: `${rect.width * 100}%`,
          }}
        />
      ))}

      {draggingSurfaceId && geometry.groups.map(({ group, rect }) => (
        <div
          key={`drop-${group.id}`}
          data-workspace-drop-group={group.id}
          data-workspace-drop-zone={dropTarget?.groupId === group.id ? dropTarget.zone : undefined}
          onDragOver={(event) => {
            event.preventDefault();
            event.dataTransfer.dropEffect = "move";
            setDropTarget({ groupId: group.id, zone: dropZone(event) });
          }}
          onDrop={(event) => {
            event.preventDefault();
            const surfaceId = event.dataTransfer.getData("application/x-codedweller-workspace-surface") || draggingSurfaceId;
            const zone = dropZone(event);
            const movedSurface = surfaces.find((surface) => surface.id === surfaceId);
            moveSurface(WORKSTATION_LAYOUT_ID, surfaceId, group.id, zone);
            if (movedSurface) focusWorkstationView(movedSurface);
            setDraggingSurfaceId(null);
            setDropTarget(null);
          }}
          className="absolute z-[80] border border-dashed border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(var(--mode-accent-rgb),0.04)]"
          style={{
            left: `${rect.x * 100}%`,
            top: `${rect.y * 100}%`,
            width: `${rect.width * 100}%`,
            height: `${rect.height * 100}%`,
          }}
        >
          {dropTarget?.groupId === group.id && (
            <div
              // `pointer-events-none` is load-bearing, not cosmetic. This
              // highlight mounts on the FIRST dragover, directly under the
              // cursor. Without this it becomes the hit-test target, and a
              // freshly mounted node under a live drag breaks the sequence:
              // measured as dragstart -> dragenter -> dragover -> dragenter ->
              // dragend, with no second dragover and no drop at all. A drop
              // only occurs if `dragover` called `preventDefault()`, so losing
              // dragover means the browser rejects the drop and the tab springs
              // back. The whole docking layer was unreachable because its own
              // feedback swallowed the events that would have completed it.
              className={cn(
                "pointer-events-none absolute rounded border border-[var(--mode-accent)] bg-[rgba(var(--mode-accent-rgb),0.14)]",
                dropTarget.zone === "center" && "inset-[18%]",
                dropTarget.zone === "left" && "inset-y-2 left-2 w-[38%]",
                dropTarget.zone === "right" && "inset-y-2 right-2 w-[38%]",
                dropTarget.zone === "top" && "inset-x-2 top-2 h-[38%]",
                dropTarget.zone === "bottom" && "inset-x-2 bottom-2 h-[38%]",
              )}
            />
          )}
        </div>
      ))}
      </div>
    </div>
  );
}

function WorkstationRunActions({ activeRun, onError, onCleanupWarning }: { activeRun: AgentRunSession; onError: (error: string | null) => void; onCleanupWarning: (warning: { runId: string; message: string } | null) => void }) {
  const parentStore = findChatHistoryStore(activeRun.run.parentSessionId)!;
  const activeTakeoverRunId = parentStore((state) => state.activeTakeoverRunId);
  const refreshRuns = () => useAgentRunStore.getState().load(activeRun.run.parentSessionId);
  const setTakeoverCustody = (runId: string | null) => parentStore.setState({ activeTakeoverRunId: runId });
  const setRunActionError = onError;
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;
  const parentRuns = useAgentRunStore((state) => agentRunsFor(state, activeRun.run.parentSessionId));
  const [takeoverBlockers, setTakeoverBlockers] = useState<TakeoverDependencyBlocker[]>([]);
  const [settlingChildId, setSettlingChildId] = useState<string | null>(null);
  const isCurrentTakeover = activeRun.run.status === "taken_over" && activeRun.sessionId === activeTakeoverRunId;
  const refreshTakeoverBlockers = useCallback(async () => {
    if (!isCurrentTakeover) return;
    try {
      setTakeoverBlockers(await takeoverDependencyBlockers(activeRun.sessionId, activeRun.run.parentSessionId));
    } catch (error) {
      onErrorRef.current(`Could not inspect takeover dependencies: ${describeError(error)}`);
    }
  }, [activeRun.sessionId, activeRun.run.parentSessionId, isCurrentTakeover]);
  useEffect(() => {
    if (!isCurrentTakeover) {
      setTakeoverBlockers([]);
      return;
    }
    void refreshTakeoverBlockers();
  }, [isCurrentTakeover, refreshTakeoverBlockers]);
  const failedSharedChildren = failedSharedTakeoverChildren(parentRuns, takeoverBlockers, activeRun.sessionId);
  const settleFailedChild = async (child: AgentRunSession) => {
    if (settlingChildId || !isCurrentTakeover) return;
    setSettlingChildId(child.sessionId);
    setRunActionError(null);
    try {
      await settleTakeoverFailedChild(child.sessionId, activeRun.run.parentSessionId, activeRun.sessionId);
      await refreshRuns();
      await refreshTakeoverBlockers();
    } catch (error) {
      setRunActionError(`Failed child ${child.run.displayName} could not be settled: ${describeError(error)}`);
    } finally {
      setSettlingChildId(null);
    }
  };
  const sourceDisposition = activeRun.run.detail?.result.sourceDisposition ?? null;
  const reviewActionCopy = sourceDisposition === "pending_private_integration"
    ? { accept: "Integrate & accept", discard: "Discard private result" }
    : sourceDisposition === "already_in_effective_workspace" || sourceDisposition === "no_source_changes"
      ? { accept: "Acknowledge", discard: "Dismiss review" }
      : null;
  return (
              <div className="flex shrink-0 items-center gap-1 px-1">
                {activeRun.run.status === "ready_for_review" && reviewActionCopy && (
                  <>
                    <button
                      type="button"
                      data-worker-result-review-action="accept"
                      data-worker-result-source-disposition={sourceDisposition}
                      onClick={() => {
                        setRunActionError(null);
                        void acceptAgentRun(activeRun.sessionId, activeRun.run.parentSessionId)
                          .then(refreshRuns)
                          .catch(() => setRunActionError(
                            sourceDisposition === "pending_private_integration"
                              ? "Private result could not be integrated and accepted. Review its integration and retained-output state."
                              : "Worker Result could not be acknowledged. Review its retained-output state.",
                          ));
                      }}
                      className="rounded-control px-2 py-1 text-label text-[var(--status-green)] hover:bg-[rgba(255,255,255,0.05)]"
                    >
                      {reviewActionCopy.accept}
                    </button>
                    <button
                      type="button"
                      data-worker-result-review-action="discard"
                      data-worker-result-source-disposition={sourceDisposition}
                      onClick={() => {
                        setRunActionError(null);
                        void discardAgentRun(activeRun.sessionId, activeRun.run.parentSessionId)
                          .then(refreshRuns)
                          .catch(() => setRunActionError(
                            sourceDisposition === "pending_private_integration"
                              ? "Private result could not be discarded safely."
                              : "Worker Result review could not be dismissed.",
                          ));
                      }}
                      className="rounded-control px-2 py-1 text-label text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.05)]"
                    >
                      {reviewActionCopy.discard}
                    </button>
                  </>
                )}
                {activeRun.run.status === "ready_for_review" && !reviewActionCopy && (
                  <span className="px-2 py-1 text-label text-[var(--status-red)]">
                    Result source disposition unavailable
                  </span>
                )}
                {isCurrentTakeover && (
                  <>
                    {failedSharedChildren.map((child) => (
                      <button
                        key={child.sessionId}
                        type="button"
                        data-takeover-settle-failed-child={child.sessionId}
                        disabled={settlingChildId !== null}
                        title={`Settle ${child.run.status} shared reviewer ${child.run.displayName}: discard its pending review, preserve edits already in this takeover workspace. Does not discard the taken-over workspace.`}
                        onClick={() => void settleFailedChild(child)}
                        className="rounded-control px-2 py-1 text-label text-[var(--status-amber)] hover:bg-[rgba(255,255,255,0.05)] disabled:opacity-50"
                      >
                        {settlingChildId === child.sessionId ? "Settling…" : `Settle failed ${child.run.displayName}`}
                      </button>
                    ))}
                    <button type="button" title="Refresh takeover dependencies" onClick={() => void refreshTakeoverBlockers()} className="rounded-control px-2 py-1 text-label text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.05)]">Refresh blockers</button>
                    <button type="button" onClick={() => {
                      setRunActionError(null);
                      onCleanupWarning(null);
                      void completeTakeoverAgentRun(activeRun.sessionId, activeRun.run.parentSessionId)
                        .then((result) => {
                          // P9.1: non-null cleanupWarning means the integrated
                          // result is complete but the private workspace was
                          // NOT cleanly removed — surface it, never as success.
                          onCleanupWarning(result.cleanupWarning
                            ? {
                                runId: activeRun.sessionId,
                                message: "Takeover completed, but private workspace cleanup did not finish. The workspace was retained.",
                              }
                            : null);
                          return refreshRuns();
                        })
                        .then(() => setTakeoverCustody(null))
                        .catch((error) => {
                          setRunActionError(`Takeover could not be completed: ${describeError(error)}`);
                          void refreshTakeoverBlockers();
                        });
                    }} className="rounded-control px-2 py-1 text-label text-[var(--status-green)] hover:bg-[rgba(255,255,255,0.05)]">Complete takeover</button>
                    <button type="button" onClick={() => {
                      setRunActionError(null);
                      onCleanupWarning(null);
                      void discardTakeoverAgentRun(activeRun.sessionId, activeRun.run.parentSessionId)
                        .then(refreshRuns).then(() => setTakeoverCustody(null))
                        .catch(() => setRunActionError("Taken-over work could not be discarded safely."));
                    }} className="rounded-control px-2 py-1 text-label text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.05)]">Discard</button>
                  </>
                )}
                {canStopRun(activeRun.run.status) && (
                  <button type="button" onClick={() => void stopAgentRun(activeRun.sessionId, activeRun.run.parentSessionId).then(refreshRuns)} className="rounded-control px-2 py-1 text-label text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.05)]">Stop</button>
                )}
                {canTakeoverRun(activeRun.run.status) && (
                  <button type="button" onClick={() => {
                    setRunActionError(null);
                    void takeoverAgentRun(activeRun.sessionId, activeRun.run.parentSessionId)
                      .then(refreshRuns).then(() => setTakeoverCustody(activeRun.sessionId))
                      .catch(() => setRunActionError("Run custody could not be transferred."));
                  }} className="rounded-control px-2 py-1 text-label text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)]">Take over</button>
                )}
              </div>
            );
}

function MainSessionPanel({ surfaceId, parentSessionId, setActiveView, onOpenSubagent, onOpenSurface }: {
  surfaceId: string;
  parentSessionId: string | null;
  setActiveView: (view: ViewId) => void;
  onOpenSubagent: (runId: string) => void;
  onOpenSurface: (kind: Exclude<WorkspaceSurfaceKind, "main" | "subagent">) => void;
}) {
  // One Workspace in every mode. Caveman projects the simplified interface;
  // Agentic Caveman and Code Dweller project the Coding interface. Precedence
  // (plan §4.5): the user's own persisted choice for this session, then automatic
  // arrival. Arrival is something new happening in the foreground session —
  // a delegated run or an output in Agentic/Code (Caveman's panel is on
  // demand), a plan's task list in every mode — never a mode switch, and
  // never a background session.
  const mode = useSurfaceChatStore(surfaceId, parentSessionId)((state) => state.interactionMode);
  const policy = modeExperiencePolicy(mode);
  const paneChoice = useWorkspaceDisclosureStore((state) => workspaceDisclosureFor(state, parentSessionId).pane);
  // Every visible Main surface restores its own session's choices, not only
  // the focused one.
  useEffect(() => {
    if (parentSessionId) void loadWorkspaceDisclosure(parentSessionId).catch(() => undefined);
  }, [parentSessionId]);
  const foreground = useFocusedSessionId() === parentSessionId;
  const runCount = useAgentRunStore((state) =>
    agentRunsFor(state, parentSessionId)
      .map(toWorkspaceRunInput)
      .filter((run) => classifyRun(run).lifecycle !== "historical")
      .length
  );
  const outputCount = usePlanArtifactStore((state) => {
    if (!parentSessionId) return 0;
    const projection = planProjectionForSession(state, parentSessionId);
    return (projection.current ? 1 : 0) + (projection.summary ? 1 : 0) + projection.deliverables.length;
  });
  const taskCount = usePlanArtifactStore((state) => planProjectionForSession(state, parentSessionId).tasks.length);
  const [arrived, setArrived] = useState(false);
  const arrivalRef = useRef({ sessionId: parentSessionId, runs: runCount, outputs: outputCount, tasks: taskCount });
  useEffect(() => {
    const previous = arrivalRef.current;
    arrivalRef.current = { sessionId: parentSessionId, runs: runCount, outputs: outputCount, tasks: taskCount };
    if (previous.sessionId !== parentSessionId) {
      // A different session in this surface: its history is not an arrival.
      setArrived(false);
      return;
    }
    if (!foreground) return;
    const tasksArrived = previous.tasks === 0 && taskCount > 0;
    const workArrived = policy.promoteSubagents && (runCount > previous.runs || outputCount > previous.outputs);
    if (tasksArrived || workArrived) setArrived(true);
    // The policy is read at arrival time on purpose: a mode switch is not an
    // arrival and must not re-run this.
  }, [parentSessionId, runCount, outputCount, taskCount, foreground]);
  const workspaceOpen = paneChoice ?? arrived;
  const [workstationMenuOpen, setWorkstationMenuOpen] = useState(false);
  const setWorkspaceChoice = useCallback((open: boolean) => {
    if (!parentSessionId) {
      setArrived(open);
      return;
    }
    useWorkspaceDisclosureStore.getState().setPaneOpen(parentSessionId, open);
    void persistWorkspaceDisclosure(parentSessionId).catch(() => undefined);
  }, [parentSessionId]);
  return (
    <ChatSurface
      surfaceId={surfaceId}
      sessionId={parentSessionId}
      setActiveView={setActiveView}
      chromeToggles={<>
        <BrowserToggle sessionId={parentSessionId} />
        <WorkspaceSurfaceToggle
          sessionId={parentSessionId}
          label={policy.workspaceTitle}
          open={workspaceOpen}
          onToggle={() => setWorkspaceChoice(!workspaceOpen)}
        />
        <WorkstationMenuControl open={workstationMenuOpen} onOpenChange={setWorkstationMenuOpen} />
      </>}
      workspace={workspaceOpen && !workstationMenuOpen && <ParentWorkspacePane
          parentSessionId={parentSessionId}
          onOpenSubagent={onOpenSubagent}
          onOpenSurface={onOpenSurface}
        />}
    />
  );
}

/**
 * The workstation overflow menu.
 *
 * Replaces a bare "+" that could only do one thing. Adding a session panel is
 * still here, alongside the destinations that used to be a second entrance in
 * the Tools drawer. Cave Painting dispatches the same event the Ctrl+Alt+P
 * shortcut does rather than reaching into the overlay a second way.
 */
function WorkstationMenuControl({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const items = buildWorkstationMenuItems(true);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: Event) => {
      const target = event.target;
      if (target instanceof Element && !target.closest("[data-workstation-menu]")) onOpenChange(false);
    };
    const onKeyDown = (event: Event) => {
      if ((event as globalThis.KeyboardEvent).key === "Escape") onOpenChange(false);
    };
    window.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [onOpenChange, open]);

  const run = (action: WorkstationMenuAction) => {
    onOpenChange(false);
    if (action === "newSessionPanel") {
      setBusy(true);
      setError(null);
      void createSessionInWorkstation()
        .catch((reason) => setError(describeError(reason)))
        .finally(() => setBusy(false));
      return;
    }
    if (action === "cavePainting") {
      window.dispatchEvent(new CustomEvent("cave-paintings:open"));
      return;
    }
    void togglePanelDocked(action).catch(() => undefined);
  };

  return (
    <div data-workstation-menu className="relative">
      <button
        type="button"
        data-workstation-menu-toggle
        title="More"
        aria-label="More"
        aria-expanded={open}
        disabled={busy}
        onClick={() => onOpenChange(!open)}
        className="flex h-[30px] w-[30px] items-center justify-center rounded-panel text-[var(--text-muted)] transition hover:bg-[rgba(231,229,224,0.09)] hover:text-[var(--text-secondary)] disabled:opacity-50"
      >
        <MoreVertical size={14} />
      </button>
      {open && (
        <div
          role="menu"
          className="absolute right-0 top-9 z-50 min-w-[196px] overflow-hidden rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(28,28,32,0.94)] py-1 shadow-[0_18px_44px_rgba(0,0,0,0.5)] backdrop-blur-[24px]"
        >
          {items.map((item) => (
            <button
              key={item.action}
              type="button"
              role="menuitem"
              data-workstation-menu-action={item.action}
              onClick={() => run(item.action)}
              className="flex w-full items-center gap-3 px-3 py-1.5 text-left text-meta text-[var(--text-secondary)] transition hover:bg-[rgba(255,255,255,0.06)] hover:text-[var(--text-primary)]"
            >
              <span className="min-w-0 flex-1 truncate">{item.title}</span>
              {item.keyHint && (
                <span className="mono shrink-0 text-micro text-[var(--text-muted)]">{item.keyHint}</span>
              )}
            </button>
          ))}
        </div>
      )}
      {error && <span role="alert" className="absolute right-0 top-9 rounded-panel bg-[var(--bg-base)] p-2 text-meta text-[var(--status-red)]">{error}</span>}
    </div>
  );
}

function ChatSurface({
  surfaceId,
  sessionId,
  setActiveView,
  sessionAdapter,
  workspace,
  chromeToggles,
}: {
  /** Opaque routing identity. A third surface is another id, nothing more. */
  surfaceId: string;
  /** The session this surface displays. Its store is resolved from this id. */
  sessionId: string | null;
  setActiveView: (view: ViewId) => void;
  sessionAdapter?: ChatSurfaceAdapter;
  workspace?: ReactNode;
  /** Session and panel controls in the top-right row. */
  chromeToggles?: ReactNode;
}) {
  useTransitionLifecycle("ChatSurface");
  // A surface renders the store belonging to the session it is routed to. It
  // does not hold a store of its own, so switching what it shows changes which
  // store it renders rather than replacing one store's contents.
  const chatStore = useSurfaceChatStore(surfaceId, sessionId);
  registerComposerDraftSurface(chatStore, surfaceId);
  const surfaceSessionId = chatStore((state) => state.sessionId);
  const codeModeStore = useOwnedCodeModeStore(surfaceId, sessionId, surfaceSessionId);
  const setSurfaceSession = useSurfaceFocusStore((state) => state.setSurfaceSession);
  const focusSurface = useSurfaceFocusStore((state) => state.focusSurface);
  const registerPermissionSurface = usePermissionSurfaceRegistry(
    (state) => state.register,
  );
  // Routing is presentation: it records which session this surface shows so
  // app-level chrome can describe it. Nothing session-owned reads it.
  useEffect(() => {
    setSurfaceSession(surfaceId, surfaceSessionId);
  }, [setSurfaceSession, surfaceId, surfaceSessionId]);
  useEffect(
    () => registerPermissionSurface(surfaceSessionId),
    [registerPermissionSurface, surfaceSessionId],
  );
  const [showContextDetails, setShowContextDetails] = useState(false);
  const sessionTitle = chatStore((state) => state.sessionTitle);
  useEffect(() => {
    useWorkspaceLayoutStore.getState().bindSessionSurface(surfaceId, surfaceSessionId, sessionTitle || "New session");
  }, [surfaceId, surfaceSessionId, sessionTitle]);
  const incognito = chatStore((state) => state.incognito);
  const interactionMode = chatStore((state) => state.interactionMode);
  const setInteractionMode = chatStore((state) => state.setInteractionMode);
  const messages = chatStore((state) => state.messages);
  const theme = modeTheme[interactionMode];
  const reflowStyle = useChatReflowStyle();
  const contentLeft = "var(--chat-reflow-left)";
  const modeStyle = {
    "--mode-accent": theme.accentVar,
    "--mode-accent-rgb": theme.accentRgb,
    ...reflowStyle,
  } as CSSProperties;
  const handleModeChange = (mode: ChatMode) => {
    void setInteractionMode(mode).catch(() => undefined);
  };

  return (
    <ChatHistoryStoreProvider store={chatStore}>
    <CodeModeStoreProvider store={codeModeStore}>
    <div
      onPointerDownCapture={() => focusSurface(surfaceId)}
      data-chat-surface="true"
      data-chat-reflow-host
      data-interaction-mode={interactionMode}
      style={modeStyle}
      className="relative h-full w-full overflow-hidden bg-[var(--bg-base)]"
    >
      <Ambient />
      <div
        aria-hidden
        style={{ left: contentLeft }}
        className="pointer-events-none absolute right-0 top-0 z-20 h-[2px] bg-[linear-gradient(90deg,transparent,rgba(var(--mode-accent-rgb),0.55),transparent)] transition-[background] duration-[250ms] ease-in-out"
      />
      {chromeToggles && (
        <div className="absolute right-3 top-2 z-30 flex items-center gap-1 has-[details[open]]:z-50">
          <SessionBridgeTags sessionId={surfaceSessionId} interactive />
          {chromeToggles}
        </div>
      )}
      {workspace}
      {messages.length === 0 ? (
        <NewSessionEmptyState contentLeft={contentLeft} />
      ) : (
        <>
          {/* No mode chip: the composer already carries the mode, and no
              "active" either — every open session reported it, including ones
              untouched since yesterday, so it distinguished nothing. Private
              still shows, because that one is a real state. */}
          <TopStrip
            title={sessionTitle || "New session"}
            subtitle={incognito ? "· private" : undefined}
            right={incognito ? <IncognitoBadge /> : undefined}
            showActiveModel={false}
            leftInset={contentLeft}
          />
          <ActiveCavemanSession contentLeft={contentLeft} agentLabel={sessionAdapter?.label} />
        </>
      )}
      <ChatBubble
        contentLeft={contentLeft}
        mode={interactionMode}
        isEmptySession={messages.length === 0}
        contextOpen={showContextDetails}
        onContextToggle={() => setShowContextDetails((value) => !value)}
        onModeChange={handleModeChange}
        onOpenModelCenter={() => setActiveView("models")}
        sessionAdapter={sessionAdapter}
      />
      <PermissionPrompt />
      <AskUserPrompt />
    </div>
    </CodeModeStoreProvider>
    </ChatHistoryStoreProvider>
  );
}

/**
 * What is left of the floating dock: the bridge off it.
 *
 * Every panel is a workspace surface now, so this draws nothing. Sessions
 * saved while panels were still asides still carry `mode: "docked"`, and
 * re-opening through `openPanelDocked` is the conversion — it routes the panel
 * into the split tree and clears the stale mode, once, on the load that finds
 * it. Without this they would come back as panels with nowhere to be drawn.
 */
function PanelDockLayer() {
  useTransitionLifecycle("PanelDockLayer");
  const panels = useSessionUiStore((state) => state.panels);
  const activeSessionId = useSessionUiStore((state) => state.activeSessionId);
  useEffect(() => {
    if (!activeSessionId) return;
    for (const panelId of PANEL_IDS) {
      if (panels[panelId].mode === "docked" && isWorkspaceHostedPanel(panelId)) {
        void openPanelDocked(panelId, activeSessionId);
      }
    }
  }, [activeSessionId, panels]);
  return null;
}

/**
 * How far the chat gives way to the docked panels.
 *
 * The chat yields until it would be squeezed below a readable column, and past
 * that point the panel simply overlaps it. Widening the browser to most of the
 * window should not leave the conversation as a sliver.
 */
const MIN_CHAT_COLUMN_PX = 520;

function chatReflowInset(rawInset: number): number {
  const available = typeof window === "undefined" ? Number.POSITIVE_INFINITY : window.innerWidth;
  return Math.max(0, Math.min(rawInset, available - MIN_CHAT_COLUMN_PX));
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
  const rightInset =
    rightDocked.length > 0
      ? chatReflowInset(rightDocked.reduce((sum, panelId) => sum + panelDockWidth(panelId), 24))
      : 0;
  const leftInset = panels.projectRoot.mode === "docked" ? 288 : 0;
  return {
    "--chat-reflow-left": `${leftInset}px`,
    "--chat-reflow-right": `${rightInset}px`,
  } as CSSProperties;
}

function DetachedPanelShell({ panelId, sessionId }: { panelId: PanelId; sessionId: string | null }) {
  // A detached panel is its own window showing exactly one session, named in
  // its URL. It owns a real store for that session like any other surface,
  // rather than borrowing a module-scope one and calling it "current".
  const chatStore = useMemo(() => createChatHistoryStore(), []);
  // A detached panel window is its own logical surface: one window, one
  // session, its own providers. It renders no global overlay, so the
  // registration is only ever read back by itself.
  const codeModeStore = useOwnedCodeModeStore(`detached:${panelId}`, sessionId);
  const loadSessionById = chatStore((state) => state.loadSessionById);
  const mainAgentDisplayName = chatStore((state) => state.mainAgentDisplayName);
  const detachedPanelTitle = mainAgentDisplayName?.trim()
    ? `${mainAgentDisplayName.trim()} · ${workstationPanelLabel(panelId)}`
    : workstationPanelLabel(panelId);

  useEffect(() => {
    if (!sessionId) return;
    const detachedFile = panelId === "files" ? new URLSearchParams(window.location.search).get("filePath") : null;
    useSessionUiStore.getState().setActiveSessionId(sessionId);
    void (async () => {
      await loadAllPanelBounds(sessionId).catch(() => undefined);
      useSessionUiStore.getState().setPanelModeForSession(sessionId, panelId, "detached");
      await persistPanelSessionState(sessionId).catch(() => undefined);
      await loadSessionById(sessionId).catch(() => undefined);
      if (detachedFile) {
        await codeModeStore.getState().selectFile(detachedFile).catch((error) => {
          console.error("[panel] couldn't restore detached file", error);
        });
      }
    })();
  }, [codeModeStore, loadSessionById, panelId, sessionId]);

  useEffect(() => {
    void getCurrentWindow().setTitle(`${detachedPanelTitle} - Code Dweller`).catch(() => undefined);
  }, [detachedPanelTitle]);

  return (
    <ChatHistoryStoreProvider store={chatStore}>
    <CodeModeStoreProvider store={codeModeStore}>
    <main
      data-detached-panel-shell={panelId}
      data-session-id={sessionId ?? ""}
      className="relative h-full w-full overflow-hidden bg-[var(--bg-base)] text-[var(--text-primary)]"
    >
      <AccessibilityRuntime />
      <Ambient />
      {panelId === "files" && (
        <PanelChrome panelId="files" mode="detached" ownerSessionId={sessionId} chromeTitle={detachedPanelTitle}>
          <CodePanel />
        </PanelChrome>
      )}
      {panelId === "projectRoot" && (
        <PanelChrome panelId="projectRoot" mode="detached" ownerSessionId={sessionId} chromeTitle={detachedPanelTitle}>
          <CodeFilesDrawer />
        </PanelChrome>
      )}
      {panelId === "diff" && (
        <PanelChrome panelId="diff" mode="detached" ownerSessionId={sessionId} chromeTitle={detachedPanelTitle}>
          <LiveDiffPanel />
        </PanelChrome>
      )}
      {panelId === "artifacts" && (
        <PanelChrome panelId="artifacts" mode="detached" ownerSessionId={sessionId} chromeTitle={detachedPanelTitle}>
          <ArtifactsTab />
        </PanelChrome>
      )}
      {panelId === "browser" && sessionId && (
        <PanelChrome panelId="browser" mode="detached" headerless>
          <BrowserPanePanel ownerSessionIdOverride={sessionId} onDock={() => requestDockFromDetached("browser", sessionId)} />
        </PanelChrome>
      )}
      {panelId === "agents" && (
        <PanelChrome panelId="agents" mode="detached" ownerSessionId={sessionId} chromeTitle={detachedPanelTitle}>
          <AgentRunSurface />
        </PanelChrome>
      )}
      {panelId === "console" && <BuiltInConsolePanel mode="detached" PanelChrome={PanelChrome} />}
    </main>
    </CodeModeStoreProvider>
    </ChatHistoryStoreProvider>
  );
}

function PanelChrome({
  panelId,
  mode,
  rightOffset = 0,
  headerless = false,
  ownerSessionId,
  chromeTitle,
  children,
}: {
  panelId: PanelId;
  mode: "docked" | "detached";
  rightOffset?: number;
  /** The panel supplies its own title row; see the browser's tab strip. */
  headerless?: boolean;
  /** Detached panels know their owner from the URL before shared UI state hydrates. */
  ownerSessionId?: string | null;
  /** Detached workspace surfaces keep the same owner · panel identity as their tab. */
  chromeTitle?: string;
  children: ReactNode;
}) {
  const surfaceCodeMode = useCodeModeStoreForSurface();
  const config = PANEL_CONFIG[panelId];
  const Icon = config.icon;
  const panelRef = useRef<HTMLElement | null>(null);
  const codeActiveFilePath = surfaceCodeMode((state) => state.activeFilePath);
  const activePanelSessionId = useSessionUiStore((state) => state.activeSessionId);
  const panelSessionId = ownerSessionId ?? activePanelSessionId;
  const displayedChromeTitle = chromeTitle ?? config.chromeTitle;
  const panelWidth = useSessionUiStore((state) => state.panelDockWidth(panelId));
  const setPanelWidth = useSessionUiStore((state) => state.setPanelWidth);
  const setPanelWidthForSession = useSessionUiStore((state) => state.setPanelWidthForSession);
  const showCodePath = panelId === "files" && Boolean(codeActiveFilePath);
  const panelStyle = mode === "docked" ? { right: 24 + rightOffset, width: panelWidth } : undefined;
  const dockedInset =
    panelId === "agents" || panelId === "files" || panelId === "diff" || panelId === "console"
      // `top-4` put these under the workspace tab strip. The strip is `h-9` at
      // z-50 and these asides are z-20, so the strip painted straight over the
      // panel's own header -- the console title rendered as a clipped "CONSOLE"
      // with its top third missing. `top-12` is the same value the browser
      // panel already uses to clear the top rail.
      ? "absolute bottom-4 top-12 rounded-overlay"
      // Flush with the bottom of the top rail (h-12), no gap above it.
      : panelId === "browser"
        ? "absolute bottom-6 top-12 rounded-overlay"
        : "absolute bottom-6 top-[60px] rounded-overlay";
  const startPanelResize = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (mode !== "docked") return;
    event.preventDefault();
    event.stopPropagation();

    const startX = event.clientX;
    const startWidth = panelWidth;
    // Without capture the drag dies the moment the pointer crosses onto the
    // browser's own surface, which is exactly where it is heading.
    event.currentTarget.setPointerCapture?.(event.pointerId);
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
    // The drag writes width directly, so the reflow variable has to be written
    // directly too — otherwise the chat only catches up once the drag ends,
    // which reads as the panel overlapping instead of pushing.
    const reflowHosts = Array.from(
      document.querySelectorAll<HTMLElement>("[data-chat-reflow-host]"),
    );
    const baseInset = reflowHosts[0]
      ? Number.parseFloat(
          getComputedStyle(reflowHosts[0]).getPropertyValue("--chat-reflow-right"),
        ) || 0
      : 0;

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
      const inset = chatReflowInset(baseInset + delta);
      for (const host of reflowHosts) {
        host.style.setProperty("--chat-reflow-right", `${inset}px`);
      }
    };
    const onPointerUp = () => {
      document.removeEventListener("pointermove", onPointerMove);
      document.removeEventListener("pointerup", onPointerUp);
      // Hand the variable back to React, which recomputes it from the store.
      for (const host of reflowHosts) host.style.removeProperty("--chat-reflow-right");
      document.body.style.userSelect = previousUserSelect;
      document.body.style.cursor = previousCursor;
      if (panelSessionId) {
        setPanelWidthForSession(panelSessionId, panelId, latestWidth);
        void persistPanelSessionState(panelSessionId);
      } else {
        setPanelWidth(panelId, latestWidth);
      }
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
      // Artifacts is the one panel that arrives on its own — a file the agent
      // wrote, or a plan waiting on a decision — so it slides in from the right
      // edge rather than appearing. The rest are opened deliberately and would
      // only be slowed down by an entrance.
      initial={mode === "docked" && panelId === "artifacts" ? { x: 28, opacity: 0 } : false}
      animate={mode === "docked" ? { x: 0, opacity: 1 } : undefined}
      exit={mode === "docked" ? { x: 24, opacity: 0 } : undefined}
      transition={{ duration: 0.18, ease: "easeOut" }}
      style={panelStyle}
      className={cn(
        "relative z-20 flex flex-col overflow-hidden border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.58)] shadow-[0_16px_48px_rgba(0,0,0,0.5),0_0_0_1px_rgba(231,229,224,0.05)] backdrop-blur-[32px]",
        mode === "docked" ? dockedInset : "absolute inset-0 rounded-none border-l-0",
      )}
    >
      {mode === "docked" &&
        (panelId === "files" ||
          panelId === "diff" ||
          panelId === "agents" ||
          panelId === "browser" ||
          panelId === "artifacts") && (
        <div
          aria-hidden
          data-panel-resize-edge="left"
          onPointerDown={startPanelResize}
          // Wide enough to hit without aiming. A 2px edge next to a native
          // browser surface is a target you miss more often than you hit.
          className="absolute bottom-0 left-[-7px] top-0 z-30 w-3.5 cursor-ew-resize touch-none bg-transparent"
        />
      )}
      {!headerless && (
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-3.5">
        <Icon size={13} style={{ color: toneVar[config.tone] }} />
        <span className="mono min-w-0 shrink-0 truncate text-meta font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">
          {displayedChromeTitle}
        </span>
        {showCodePath ? (
          <span className="mono min-w-0 flex-1 truncate text-meta font-semibold tracking-[0.3px] text-[var(--text-muted)]">
            &middot; {codeActiveFilePath}
          </span>
        ) : (
          <span className="min-w-0 flex-1" />
        )}
        {mode === "docked" ? (
          <button
            data-panel-popout={panelId}
            title={`Pop out ${displayedChromeTitle}`}
            onClick={() => panelSessionId && void detachPanel(panelId, panelSessionId)}
            className="flex h-[22px] w-[22px] items-center justify-center rounded-control border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
          >
            <ExternalLink size={11} />
          </button>
        ) : (
          <button
            data-panel-dock={panelId}
            title={`Dock ${displayedChromeTitle}`}
            onClick={() => panelSessionId && void requestDockFromDetached(
              panelId, panelSessionId, panelId === "files" ? codeActiveFilePath : null,
            )}
            className="mono rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.09)] px-2 py-1 text-meta font-semibold uppercase text-[var(--mode-accent)]"
          >
            Dock
          </button>
        )}
        {mode === "docked" && (
          <button
            data-panel-close={panelId}
            title={`Close ${displayedChromeTitle}`}
            onClick={() => panelSessionId && void closePanel(panelId, panelSessionId)}
            className="flex h-[22px] w-[22px] items-center justify-center rounded-control border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--status-red)]"
          >
            <X size={11} />
          </button>
        )}
      </div>
      )}
      {children}
    </motion.aside>
  );
}

function CodeFilesDrawer() {
  const surfaceCodeMode = useCodeModeStoreForSurface();
  const surfaceChatStore = useChatHistoryStoreForSurface();
  useTransitionLifecycle("CodeFilesDrawer");
  useWorkspaceCodeHydration(true);
  const helpMode = useSessionUiStore((state) => state.helpMode);
  const interactionMode = surfaceChatStore((state) => state.interactionMode);
  const justChatting = surfaceChatStore((state) => state.workspaceSelection === "just_chatting");
  const surfaceSessionId = surfaceChatStore((state) => state.sessionId);
  const panelSessionId = surfaceChatStore(uiModelActionSessionId);
  // P9.1: takeover custody reroutes this surface's root into a run's private
  // checkout; the run's backend display name is the primary identity there.
  const takeoverRunId = surfaceChatStore((state) => state.activeTakeoverRunId);
  const loadRuns = useAgentRunStore((state) => state.load);
  const runs = useAgentRunStore((state) => agentRunsFor(state, panelSessionId));
  useEffect(() => {
    if (panelSessionId) void loadRuns(panelSessionId);
  }, [loadRuns, panelSessionId]);
  const takeoverRunLabel = takeoverRunId
    ? runs.find((session) => session.sessionId === takeoverRunId)?.run.displayName ?? null
    : null;
  const workspaceRoot = surfaceCodeMode((state) => state.workspaceRoot);
  const tree = surfaceCodeMode((state) => state.tree);
  // Just Chatting is deliberately rootless in the project/session stores.
  // Fetch its read-only tree independently rather than turning the_cave into
  // a registered project or exposing the application's source directory.
  const [caveTree, setCaveTree] = useState<WorkspaceTree | null>(null);
  const [caveTreeError, setCaveTreeError] = useState<string | null>(null);
  useEffect(() => {
    setCaveTree(null);
    setCaveTreeError(null);
    if (!justChatting || !surfaceSessionId) return;
    let cancelled = false;
    void codeModeWorkspaceTree(surfaceSessionId).then((result) => {
      if (!cancelled) setCaveTree(result);
    }).catch((error) => {
      if (!cancelled) setCaveTreeError(describeError(error));
    });
    return () => { cancelled = true; };
  }, [justChatting, surfaceSessionId]);
  const visibleTree = justChatting ? caveTree : tree;
  const browseRoot = justChatting ? caveTree?.root ?? null : workspaceRoot;
  const [workspaceStatus, setWorkspaceStatus] = useState<SessionWorkspaceStatus | null>(null);
  useEffect(() => {
    if (!surfaceSessionId) {
      setWorkspaceStatus(null);
      return;
    }
    let cancelled = false;
    void sessionWorkspaceStatus(surfaceSessionId).then((next) => {
      if (!cancelled) setWorkspaceStatus(next);
    }).catch(() => {
      if (!cancelled) setWorkspaceStatus(null);
    });
    return () => {
      cancelled = true;
    };
  }, [surfaceSessionId, takeoverRunId, tree?.root]);
  const projectedAssignment = workspaceStatus?.assignment ?? null;
  const effectiveRoot = justChatting ? browseRoot : projectedAssignment?.effectiveRoot ?? tree?.root ?? workspaceRoot;
  const effectiveKind = projectedAssignment?.custodyRunSessionId
    ? "W"
    : projectedAssignment?.placement === "main_isolated"
      ? "M"
      : projectedAssignment?.placement === "private_child"
        ? "W"
        : projectedAssignment?.placement === "shared_parent"
          ? "shared"
          : effectiveRoot
            ? "R"
            : "none";
  // User-owned R may expose its physical path. Managed M/W roots stay logical:
  // backend assignment identity chooses the label, not the shape of an internal
  // checkout path.
  const codeModeWorkspaceLabel = justChatting
    ? "the_cave"
    : effectiveKind === "W"
    ? (takeoverRunLabel ?? "Private workspace")
    : effectiveKind === "M"
      ? "Isolated Main workspace"
      : effectiveKind === "shared"
        ? "Main workspace"
        : effectiveRoot
          ? workspacePrimaryLabel(effectiveRoot, null).label
          : "No workspace";
  const trackedFoldersVisible = Boolean(
    workspaceRoot && surfaceSessionId && workspaceStatus?.ownerKind === "main_session",
  );
  const trackedFolders = useTrackedFolders(trackedFoldersVisible ? surfaceSessionId : null);
  const [addingWritableFolder, setAddingWritableFolder] = useState(false);
  const activeFilePath = surfaceCodeMode((state) => state.activeFilePath);
  const selectFile = surfaceCodeMode((state) => state.selectFile);
  const setDiffScope = surfaceCodeMode((state) => state.setDiffScope);
  const pickWorkspaceRoot = surfaceCodeMode((state) => state.pickWorkspaceRoot);
  const editPolicy = surfaceCodeMode((state) => state.editPolicy);
  const setEditPolicy = surfaceCodeMode((state) => state.setEditPolicy);
  const gitStatus = surfaceCodeMode((state) => state.gitStatus);
  const gitBranches = surfaceCodeMode((state) => state.gitBranches);
  const gitBranchError = surfaceCodeMode((state) => state.gitBranchError);
  const gitBranchLoading = surfaceCodeMode((state) => state.gitBranchLoading);
  const refreshGitStatus = surfaceCodeMode((state) => state.refreshGitStatus);
  const refreshGitBranches = surfaceCodeMode((state) => state.refreshGitBranches);
  const checkoutBranch = surfaceCodeMode((state) => state.checkoutBranch);
  const createAndCheckoutBranch = surfaceCodeMode((state) => state.createAndCheckoutBranch);
  const lastError = surfaceCodeMode((state) => state.lastError);
  const branchLabel = gitStatus?.currentBranch || gitBranches?.current || tree?.branch || "no-root";
  const showGitFooter = Boolean(workspaceRoot && tree?.branch);
  // Folders start collapsed: the set holds only folders the user opened, so a
  // tree refresh can never re-expand anything the user didn't open themselves.
  const [expandedFolders, setExpandedFolders] = useState<ReadonlySet<string>>(new Set());
  const [branchPickerOpen, setBranchPickerOpen] = useState(false);
  const [treeSearch, setTreeSearch] = useState("");
  const [directoryEntriesByPath, setDirectoryEntriesByPath] = useState<Record<string, WorkspaceDirectoryEntry[]>>({});
  const [loadingDirectories, setLoadingDirectories] = useState<ReadonlySet<string>>(new Set());
  const [treeBrowserError, setTreeBrowserError] = useState<string | null>(null);
  const [writableLocationsState, setWritableLocationsState] = useState<{ sessionId: string; locations: AdditionalWritableLocation[] } | null>(null);
  const writableLocations = writableLocationsState?.sessionId === surfaceSessionId && trackedFoldersVisible ? writableLocationsState.locations : [];
  useEffect(() => {
    if (!surfaceSessionId || !trackedFoldersVisible) return;
    let cancelled = false;
    let revision = 0;
    const refresh = async () => {
      const request = ++revision;
      try {
        const locations = await listAdditionalWritableLocations(surfaceSessionId);
        if (!cancelled && request === revision) setWritableLocationsState({ sessionId: surfaceSessionId, locations });
      } catch (error) {
        if (!cancelled && request === revision) setTreeBrowserError(describeError(error));
      }
    };
    const changed = (event: Event) => {
      if ((event as CustomEvent<string>).detail === surfaceSessionId) void refresh();
    };
    window.addEventListener(WRITABLE_LOCATIONS_CHANGED, changed);
    void refresh();
    return () => {
      cancelled = true;
      window.removeEventListener(WRITABLE_LOCATIONS_CHANGED, changed);
    };
  }, [surfaceSessionId, trackedFoldersVisible]);
  const [treeSearchResult, setTreeSearchResult] = useState<WorkspaceFileSearchResult | null>(null);
  const [treeSearchLoading, setTreeSearchLoading] = useState(false);
  const loadedDirectoryPathsRef = useRef<Set<string>>(new Set());
  const nodes = useMemo(
    () => workspaceDirectoryEntriesToNodes(
      directoryEntriesByPath[""] ?? [],
      visibleTree?.files,
      visibleTree?.directoryStats,
    ),
    [directoryEntriesByPath, visibleTree?.directoryStats, visibleTree?.files],
  );
  const childrenByFolder = useMemo(() => {
    const children: Record<string, WorkspaceTreeNode[]> = {};
    for (const [path, entries] of Object.entries(directoryEntriesByPath)) {
      if (!path) continue;
      children[path] = workspaceDirectoryEntriesToNodes(entries, visibleTree?.files, visibleTree?.directoryStats);
    }
    return children;
  }, [directoryEntriesByPath, visibleTree?.directoryStats, visibleTree?.files]);
  const searchNodes = useMemo(
    () => buildWorkspaceTreeNodes(treeSearchResult?.files ?? [], treeSearchResult?.directoryStats ?? []),
    [treeSearchResult],
  );
  const { nodes: searchedNodes, matchedFolders } = useMemo(
    () => filterWorkspaceTreeNodes(searchNodes, treeSearch),
    [searchNodes, treeSearch],
  );
  const visibleNodes = treeSearch.trim() ? searchedNodes : nodes;
  const effectiveExpandedFolders = treeSearch.trim()
    ? new Set([...expandedFolders, ...matchedFolders])
    : expandedFolders;

  const loadDirectoryPath = useCallback(async (path: string) => {
    if (!browseRoot) return;
    const expectedRoot = browseRoot;
    const isCurrentRoot = () => justChatting
      ? surfaceChatStore.getState().sessionId === surfaceSessionId &&
        surfaceChatStore.getState().workspaceSelection === "just_chatting"
      : surfaceCodeMode.getState().workspaceRoot === expectedRoot;
    setLoadingDirectories((current) => {
      const next = new Set(current);
      next.add(path);
      return next;
    });
    try {
      const listing = await codeModeWorkspaceDirectory(path, surfaceSessionId);
      if (!isCurrentRoot()) return;
      loadedDirectoryPathsRef.current.add(path);
      setDirectoryEntriesByPath((current) => ({ ...current, [path]: listing.entries }));
      setTreeBrowserError(null);
    } catch (error) {
      if (isCurrentRoot()) {
        setTreeBrowserError(describeError(error));
      }
    } finally {
      if (isCurrentRoot()) {
        setLoadingDirectories((current) => {
          const next = new Set(current);
          next.delete(path);
          return next;
        });
      }
    }
  }, [browseRoot, justChatting, surfaceChatStore, surfaceCodeMode, surfaceSessionId]);

  useEffect(() => {
    // A different root is a different tree; the previous root's expansion
    // paths are not user intent for this one.
    setExpandedFolders(new Set());
    loadedDirectoryPathsRef.current = new Set();
    setDirectoryEntriesByPath({});
    setLoadingDirectories(new Set());
    setTreeBrowserError(null);
    setTreeSearch("");
    setTreeSearchResult(null);
    if (browseRoot) void loadDirectoryPath("");
  }, [browseRoot, loadDirectoryPath]);

  useEffect(() => {
    if (!browseRoot || !visibleTree) return;
    for (const path of loadedDirectoryPathsRef.current) {
      void loadDirectoryPath(path);
    }
  }, [browseRoot, loadDirectoryPath, visibleTree]);

  useEffect(() => {
    const query = treeSearch.trim();
    if (!browseRoot || !query) {
      setTreeSearchResult(null);
      setTreeSearchLoading(false);
      return;
    }
    let cancelled = false;
    setTreeSearchLoading(true);
    const timer = window.setTimeout(() => {
      void codeModeWorkspaceFileSearch(query, surfaceSessionId)
        .then((result) => {
          if (!cancelled) {
            setTreeSearchResult(result);
            setTreeBrowserError(null);
          }
        })
        .catch((error) => {
          if (!cancelled) {
            setTreeSearchResult(null);
            setTreeBrowserError(describeError(error));
          }
        })
        .finally(() => {
          if (!cancelled) setTreeSearchLoading(false);
        });
    }, 120);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [browseRoot, surfaceSessionId, visibleTree, treeSearch]);

  useEffect(() => {
    if (!branchPickerOpen) return;
    void refreshGitStatus();
    void refreshGitBranches();
  }, [branchPickerOpen, refreshGitBranches, refreshGitStatus]);

  const handleFolderClick = (path: string) => {
    const opening = !expandedFolders.has(path);
    setExpandedFolders((current) => toggleFolderExpansion(current, path));
    if (opening && !treeSearch.trim() && !loadedDirectoryPathsRef.current.has(path)) {
      void loadDirectoryPath(path);
    }
    // Selecting a folder scopes the diff area to the combined diffs of every
    // changed file beneath it; selecting a file narrows to that file alone.
    setDiffScope({ path, kind: "folder" });
  };

  const selectProjectRoot = async () => {
    const picked = await pickWorkspaceRoot();
    if (!picked) return;
    const { store } = await ensureWorkspaceSelectionOwner(surfaceChatStore, surfaceCodeMode);
    await store.getState().setWorkspaceRoot(picked);
  };

  const addWritableFolder = async () => {
    if (!workspaceRoot || !surfaceSessionId || addingWritableFolder) return;
    const targetRoot = workspaceRoot;
    const targetSessionId = surfaceSessionId;
    setAddingWritableFolder(true);
    try {
      const path = await pickProjectRootFolder("Add read/write folder to this workspace");
      if (!path || surfaceCodeMode.getState().workspaceRoot !== targetRoot || surfaceChatStore.getState().sessionId !== targetSessionId) return;
      await addAdditionalWritableLocation(targetSessionId, path);
      setTreeBrowserError(null);
    } catch (error) {
      setTreeBrowserError(describeError(error));
    } finally {
      setAddingWritableFolder(false);
    }
  };

  const handleFileClick = (path: string) => {
    setDiffScope({ path, kind: "file" });
    void selectFile(path);
    if (panelSessionId) openCodeSurface(panelSessionId);
  };

  const removeWritableFolder = async (path: string) => {
    if (!workspaceRoot || !surfaceSessionId || addingWritableFolder) return;
    const targetRoot = workspaceRoot;
    const targetSessionId = surfaceSessionId;
    setAddingWritableFolder(true);
    try {
      await removeAdditionalWritableLocation(targetSessionId, path);
      if (surfaceCodeMode.getState().workspaceRoot === targetRoot) setTreeBrowserError(null);
    } catch (error) {
      if (surfaceCodeMode.getState().workspaceRoot === targetRoot) setTreeBrowserError(describeError(error));
    } finally {
      setAddingWritableFolder(false);
    }
  };

  return (
    <motion.aside
      initial={false}
      animate={{ x: 0, opacity: 1 }}
      transition={{ duration: 0.22, ease: "easeOut" }}
      data-code-files-drawer="true"
      data-panel-id="projectRoot"
      data-context-session-id={surfaceSessionId ?? undefined}
      data-workspace-root={browseRoot ?? ""}
      data-effective-workspace-kind={effectiveKind}
      data-branch={justChatting ? "" : tree?.branch ?? ""}
      data-aggregate-added={justChatting ? 0 : tree?.aggregateAdded ?? 0}
      data-aggregate-removed={justChatting ? 0 : tree?.aggregateRemoved ?? 0}
      // The tree fills the tile it was opened into; the grid's own border and
      // tab are its chrome, so it carries no geometry of its own any more.
      className="flex h-full min-h-0 w-full flex-col overflow-hidden bg-[rgba(28,28,32,0.66)] backdrop-blur-[34px]"
    >
      {browseRoot && modeExperiencePolicy(interactionMode).workspaceInterface === "coding" && (
        /* Do not attach a native title to this wrapper: browsers show an
           ancestor's title while hovering its child Read/Write buttons. */
        <div
          data-project-root-path={browseRoot}
          className="mono flex items-center gap-2 border-b border-[var(--glass-border)] px-4 py-2 text-meta text-[var(--accent-gold)]"
        >
          <Folder size={11} style={{ color: toneVar.gold }} />
          <span className="min-w-0 flex-1 truncate font-semibold">{codeModeWorkspaceLabel}</span>
          {trackedFoldersVisible && (
            <div className="flex shrink-0 items-center gap-1">
              <button
                type="button"
                data-tracked-folder-add="true"
                data-help={TRACKED_FOLDER_ADD_TITLE}
                aria-label={TRACKED_FOLDER_ADD_TITLE}
                title={helpMode ? undefined : TRACKED_FOLDER_ADD_TITLE}
                disabled={trackedFolders.busy}
                onClick={() => void trackedFolders.add()}
                className="inline-flex h-6 shrink-0 items-center gap-1 rounded-control border border-[var(--glass-border-hi)] px-2 text-label font-semibold text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:opacity-50"
              >
                <FolderPlus size={13} aria-hidden />
                Read
              </button>
              <button
                type="button"
                data-writable-folder-add="true"
                data-help="Add read/write folder to this workspace"
                aria-label="Add read/write folder to this workspace"
                title={helpMode ? undefined : "Add read/write folder to this workspace"}
                disabled={addingWritableFolder}
                onClick={() => void addWritableFolder()}
                className="inline-flex h-6 shrink-0 items-center gap-1 rounded-control border border-[var(--glass-border-hi)] px-2 text-label font-semibold text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:opacity-50"
              >
                <FolderPlus size={13} aria-hidden />
                Write
              </button>
            </div>
          )}
        </div>
      )}
      {trackedFoldersVisible && (
        <TrackedFoldersSection
          folders={trackedFolders.folders}
          busy={trackedFolders.busy}
          error={trackedFolders.error}
          onRemove={(folderId) => void trackedFolders.remove(folderId)}
        />
      )}
      {trackedFoldersVisible && writableLocations.length > 0 && (
        <section data-writable-folders-section="true" aria-label="Write folders" className="border-b border-[var(--glass-border)] px-4 py-2.5">
          <div className="mono mb-2 text-micro font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">Write folders</div>
          <ul className="grid max-h-[45vh] gap-1.5 overflow-y-auto">
            {writableLocations.map((location) => (
              <WritableFolderExplorer key={location.path} sessionId={surfaceSessionId!}
                path={location.path} busy={addingWritableFolder}
                onRemove={() => void removeWritableFolder(location.path)} />
            ))}
          </ul>
        </section>
      )}
      {workspaceRoot && (
        <div
          data-edit-policy-control="true"
          data-edit-policy={editPolicy}
          className="mono flex flex-col gap-1.5 border-b border-[var(--glass-border)] px-4 py-2"
        >
          <span className="text-micro font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
            Edit mode
          </span>
          <div className="flex items-center gap-1">
            {(["ledger", "staging"] as const).map((policy) => (
              <button
                key={policy}
                type="button"
                data-edit-policy-option={policy}
                data-active={editPolicy === policy}
                title={
                  policy === "ledger"
                    ? "Auto-apply: edits are written to disk immediately, with undo tracking (they appear under Applied)."
                    : "Stage: edits are held for your review before writing (they appear under Pending for accept/reject)."
                }
                onClick={() => void setEditPolicy(policy).catch(() => undefined)}
                className={`h-6 flex-1 rounded-panel border px-2 text-label font-semibold uppercase tracking-[0.5px] transition ${
                  editPolicy === policy
                    ? "border-[rgba(var(--mode-accent-rgb),0.38)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)]"
                    : "border-[var(--glass-border)] bg-[rgba(16,16,18,0.28)] text-[var(--text-secondary)] hover:border-[var(--glass-border-hi)]"
                }`}
              >
                {policy === "ledger" ? "Auto-apply" : "Stage"}
              </button>
            ))}
          </div>
        </div>
      )}
      {browseRoot && (
        <div className="border-b border-[var(--glass-border)] px-3 py-2">
          <div className="relative">
            <Search size={11} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--text-muted)]" />
            <input
              data-project-root-search="true"
              value={treeSearch}
              onChange={(event) => setTreeSearch(event.currentTarget.value)}
              placeholder="Search files"
              className="mono h-7 w-full rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.4)] pl-7 pr-2 text-meta text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </div>
        </div>
      )}
      <div className="flex-1 overflow-auto px-3 py-3">
        {lastError && (
          <div className="mb-2 rounded-panel border border-[rgba(217,85,85,0.28)] bg-[rgba(217,85,85,0.08)] px-2 py-1.5 text-meta font-semibold text-[var(--status-red)]">
            {lastError}
          </div>
        )}
        {treeBrowserError && (
          <div className="mb-2 rounded-panel border border-[rgba(217,85,85,0.28)] bg-[rgba(217,85,85,0.08)] px-2 py-1.5 text-meta font-semibold text-[var(--status-red)]">
            {treeBrowserError}
          </div>
        )}
        {caveTreeError && justChatting && (
          <div role="alert" className="mb-2 rounded-panel border border-[rgba(217,85,85,0.28)] px-2 py-1.5 text-meta text-[var(--status-red)]">
            {caveTreeError}
          </div>
        )}
        {!browseRoot && justChatting && !caveTreeError ? (
          <div className="mono rounded-panel border border-[var(--glass-border)] px-2.5 py-2 text-meta text-[var(--text-muted)]">
            Loading the_cave files…
          </div>
        ) : !browseRoot && justChatting ? null : !browseRoot ? (
          <div data-project-root-empty-state="true" className="flex flex-col gap-2.5 rounded-surface border border-[var(--glass-border)] bg-[rgba(16,16,18,0.35)] px-3 py-3">
            <span className="text-ui font-semibold leading-[1.5] text-[var(--text-secondary)]">
              Select a project folder to begin.
            </span>
            <button
              type="button"
              data-project-root-select="true"
              onClick={() => void selectProjectRoot().catch(() => undefined)}
              className="mono self-start rounded-panel border border-[rgba(201,168,76,0.32)] bg-[rgba(201,168,76,0.08)] px-2.5 py-1.5 text-meta font-semibold uppercase tracking-[0.5px] text-[var(--accent-gold)] transition hover:border-[rgba(201,168,76,0.52)]"
            >
              Select project
            </button>
          </div>
        ) : loadingDirectories.has("") && nodes.length === 0 ? (
          <div className="mono rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.35)] px-2.5 py-2 text-meta text-[var(--text-muted)]">
            Loading project files…
          </div>
        ) : treeSearch.trim() && treeSearchLoading ? (
          <div className="mono rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.35)] px-2.5 py-2 text-meta text-[var(--text-muted)]">
            Searching project files…
          </div>
        ) : !treeSearch.trim() && nodes.length === 0 ? (
          <div className="mono rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.35)] px-2.5 py-2 text-meta text-[var(--text-muted)]">
            This folder has no files to show.
          </div>
        ) : visibleNodes.length === 0 ? (
          <div className="mono rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.35)] px-2.5 py-2 text-meta text-[var(--text-muted)]">
            No files match "{treeSearch}".
          </div>
        ) : (
          <WorkspaceTreeRows
            nodes={visibleNodes}
            depth={0}
            expandedFolders={effectiveExpandedFolders}
            activeFilePath={activeFilePath}
            childrenByFolder={childrenByFolder}
            loadingFolders={loadingDirectories}
            useLazyChildren={!treeSearch.trim()}
            onFolderClick={handleFolderClick}
            onFileClick={handleFileClick}
          />
        )}
      </div>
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
      {showGitFooter && <div className="mono flex items-center gap-2 border-t border-[var(--glass-border)] px-4 py-3 text-meta text-[var(--text-secondary)]">
        <GitBranch size={11} />
        <button
          type="button"
          data-project-root-branch-trigger="true"
          data-branch-picker-open={branchPickerOpen}
          disabled={!workspaceRoot}
          onClick={() => setBranchPickerOpen((open) => !open)}
          className="min-w-0 flex-1 truncate rounded-control text-left font-semibold text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-default disabled:hover:text-[var(--text-secondary)]"
          title={branchLabel}
        >
          {branchLabel}
        </button>
        <span className="text-[var(--status-green)]">+{tree?.aggregateAdded ?? 0}</span>
        <span className="text-[var(--status-red)]">-{tree?.aggregateRemoved ?? 0}</span>
      </div>}
    </motion.aside>
  );
}

function WorkspaceTreeRows({
  nodes,
  depth,
  expandedFolders,
  activeFilePath,
  childrenByFolder,
  loadingFolders,
  useLazyChildren,
  onFolderClick,
  onFileClick,
}: {
  nodes: WorkspaceTreeNode[];
  depth: number;
  expandedFolders: ReadonlySet<string>;
  activeFilePath: string | null;
  childrenByFolder: Readonly<Record<string, WorkspaceTreeNode[]>>;
  loadingFolders: ReadonlySet<string>;
  useLazyChildren: boolean;
  onFolderClick: (path: string) => void;
  onFileClick: (path: string) => void;
}) {
  return (
    <>
      {nodes.map((node) => {
        if (node.kind === "folder") {
          const expanded = isFolderExpanded(expandedFolders, node.path);
          const children = useLazyChildren ? (childrenByFolder[node.path] ?? []) : node.children;
          return (
          <div key={node.path}>
            <button
              type="button"
              data-code-mode-folder={node.path}
              data-folder-collapsed={!expanded}
              onClick={() => onFolderClick(node.path)}
              className="mono flex h-7 w-full items-center gap-1.5 rounded-control px-2 text-left text-ui font-semibold text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              style={{ paddingLeft: 8 + depth * 14 }}
            >
              <ChevronDown
                size={9}
                className={cn("shrink-0 text-[var(--text-muted)] transition-transform", !expanded && "-rotate-90")}
              />
              <Folder size={11} className="shrink-0 text-[var(--mode-accent)]" />
              <span className="min-w-0 flex-1 truncate">{node.name}</span>
              {(node.added > 0 || node.removed > 0) && !expanded && (
                <span className="shrink-0 text-meta">
                  <span className="text-[var(--status-green)]">+{node.added}</span>{" "}
                  <span className="text-[var(--status-red)]">-{node.removed}</span>
                </span>
              )}
            </button>
            {expanded && loadingFolders.has(node.path) && useLazyChildren ? (
              <div
                className="mono h-6 text-meta text-[var(--text-muted)]"
                style={{ paddingLeft: 22 + depth * 14 }}
              >
                Loading…
              </div>
            ) : expanded ? (
              <WorkspaceTreeRows
                nodes={children}
                depth={depth + 1}
                expandedFolders={expandedFolders}
                activeFilePath={activeFilePath}
                childrenByFolder={childrenByFolder}
                loadingFolders={loadingFolders}
                useLazyChildren={useLazyChildren}
                onFolderClick={onFolderClick}
                onFileClick={onFileClick}
              />
            ) : null}
          </div>
          );
        }
        return (
          <FileRow
            key={node.path}
            node={node}
            depth={depth}
            active={activeFilePath === node.path}
            onSelect={() => onFileClick(node.path)}
          />
        );
      })}
    </>
  );
}

function FileRow({
  node,
  depth,
  active = false,
  onSelect,
}: {
  node: WorkspaceTreeFileNode;
  depth: number;
  active?: boolean;
  onSelect?: () => void;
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
        "mono flex h-7 w-full items-center gap-2 rounded-control px-2 text-left text-ui font-semibold",
        active ? "bg-[rgba(231,229,224,0.09)] text-[var(--text-primary)]" : "text-[var(--text-secondary)]",
      )}
      style={{ paddingLeft: 8 + (depth + 1) * 14 }}
      onClick={onSelect}
    >
      <FileText size={10} style={{ color: toneVar[tone] }} />
      <span className="min-w-0 flex-1 truncate">{node.name}</span>
      {node.untracked && !delta && <span className="text-label uppercase tracking-[0.4px]" style={{ color: toneVar.accent }}>U</span>}
      {delta && <span style={{ color: toneVar[tone] }}>{delta}</span>}
    </button>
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
  branches: WorkspaceGitBranches | null;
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
            className="mono h-8 w-full rounded-panel border border-[var(--glass-border)] bg-[rgba(28,28,32,0.56)] pl-8 pr-2 text-meta text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
        </div>
        <button
          type="button"
          title="Close branch picker"
          onClick={onClose}
          className="flex h-8 w-8 shrink-0 items-center justify-center rounded-panel border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--status-red)]"
        >
          <X size={12} />
        </button>
      </div>
      {error && (
        <div data-branch-error="true" className="mb-2 rounded-panel border border-[rgba(217,85,85,0.28)] bg-[rgba(217,85,85,0.08)] px-2 py-1.5 text-meta font-semibold text-[var(--status-red)]">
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
              "grid h-8 grid-cols-[14px_minmax(0,1fr)_auto] items-center gap-2 rounded-panel border px-2 text-left text-meta transition",
              entry.isCurrent
                ? "border-[rgba(var(--mode-accent-rgb),0.36)] bg-[rgba(231,229,224,0.11)] text-[var(--mode-accent)]"
                : "border-[var(--glass-border)] bg-[rgba(28,28,32,0.36)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]",
              loading && "opacity-60",
            )}
          >
            {entry.isCurrent ? <Check size={11} /> : <GitBranch size={11} />}
            <span className="min-w-0 truncate">{entry.name}</span>
            <span className="text-label uppercase tracking-[0.6px] text-[var(--text-muted)]">
              {entry.isCurrent ? "current" : entry.isRemote ? "remote" : ""}
            </span>
          </button>
        ))}
        {filtered.length === 0 && !offerCreate && (
          <div className="rounded-panel border border-[var(--glass-border)] bg-[rgba(28,28,32,0.32)] px-2 py-2 text-meta text-[var(--text-muted)]">
            No matching branches.
          </div>
        )}
        {offerCreate && (
          <button
            type="button"
            data-branch-create={createName}
            disabled={loading}
            onClick={() => void runCreate()}
            className="grid h-8 grid-cols-[14px_minmax(0,1fr)] items-center gap-2 rounded-panel border border-[rgba(201,168,76,0.34)] bg-[rgba(201,168,76,0.08)] px-2 text-left text-meta font-semibold text-[var(--accent-gold)] transition hover:border-[rgba(201,168,76,0.52)] disabled:opacity-60"
          >
            <Plus size={11} />
            <span className="min-w-0 truncate">Create {createName}</span>
          </button>
        )}
      </div>
    </div>
  );
}

// rootLabel moved to src/lib/workspaceIdentity.ts (P9.1): the same readable
// leaf label serves both the user's own projects and, demoted correctly, taken
// over worker checkouts.

// A workspace root as a human should read it. Canonicalised roots carry Windows'
/// `\\?\` extended-length prefix, which is correct for identity and meaningless to
/// the person hovering a tooltip.
function displayPath(path: string) {
  return path.replace(/^\\\\\?\\UNC\\/, "\\\\").replace(/^\\\\\?\\/, "");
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

function sessionWithinRecencyDays(session: SessionMetadata, days: number): boolean {
  const updated = Date.parse(session.updatedAt);
  if (!Number.isFinite(updated)) return true;
  return Date.now() - updated < days * 24 * 60 * 60 * 1000;
}

type SessionTab = "recent" | "projects";

const SESSION_TAB_ORDER_KEY = "cd_ui_session_tab_order";
const SESSION_TAB_LABELS: Record<SessionTab, string> = { recent: "Recent", projects: "Projects" };

/// Which tab sits on the left, and therefore which one the drawer opens on.
/// Whether you think in recency or in projects is a working style, not a default
/// worth arguing about, so it is a preference and it persists.
function loadSessionTabOrder(): SessionTab[] {
  try {
    return localStorage.getItem(SESSION_TAB_ORDER_KEY) === "projects"
      ? ["projects", "recent"]
      : ["recent", "projects"];
  } catch {
    return ["recent", "projects"];
  }
}

function ChatSessionsDrawer({ onClose, onOpenLibrary, onOpenWorkstation }: { onClose: () => void; onOpenLibrary?: () => void; onOpenWorkstation: () => void }) {
  useEffect(() => suppressNativeSurfaces(), []);
  const drawerRef = useRef<HTMLElement>(null);
  useEffect(() => {
    const dismissOnOutsidePointer = (event: PointerEvent) => {
      const target = event.target;
      if (target instanceof Element && shouldDismissSessionsDrawerPointer(target, drawerRef.current)) {
        onClose();
      }
    };
    // Capture outside interactions without placing a backdrop over the app:
    // the same pointer press can still operate the underlying control.
    document.addEventListener("pointerdown", dismissOnOutsidePointer, true);
    return () => document.removeEventListener("pointerdown", dismissOnOutsidePointer, true);
  }, [onClose]);
  const activeSessionId = useFocusedSessionId();
  const runtimeBySession = useSessionRuntimeStore((state) => state.bySession);
  const refreshToken = useSessionListRefreshToken();
  const createNewSession = createSessionInFocusedSurface;
  const deleteSessionById = deleteSessionFromCatalog;
  const listSessions = listSessionCatalog;
  const [sessions, setSessions] = useState<SessionMetadata[]>(() => cachedSessionCatalog() ?? []);
  const [registeredProjects, setRegisteredProjects] = useState<ProjectRecord[]>([]);
  const [recentDays, setRecentDays] = useState(30);
  const [query, setQuery] = useState("");
  const [tabOrder, setTabOrder] = useState<SessionTab[]>(loadSessionTabOrder);
  const [tab, setTab] = useState<SessionTab>(() => loadSessionTabOrder()[0]);
  const [collapsedProjects, setCollapsedProjects] = useState<Set<string>>(() => new Set());
  const [openProjectMenu, setOpenProjectMenu] = useState<string | null>(null);
  const [addingProject, setAddingProject] = useState(false);
  const [projectError, setProjectError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void listSessions().then((nextSessions) => {
      if (!cancelled) setSessions(nextSessions);
    }).catch((error) => {
      if (!cancelled) setProjectError(describeError(error));
    });
    return () => {
      cancelled = true;
    };
  }, [listSessions, refreshToken]);

  useEffect(() => {
    let cancelled = false;
    // Project discovery and the trash retention preference must not hold the
    // Recent session list hostage to unrelated backend requests.
    void listProjects().then((projects) => {
      if (!cancelled) setRegisteredProjects(projects);
    }).catch((error) => {
      if (!cancelled) setProjectError(describeError(error));
    });
    void getSessionTrashSettings().then((settings) => {
      if (!cancelled) setRecentDays(settings.autoPurgeDays);
    }).catch(() => undefined);
    return () => { cancelled = true; };
  }, []);

  // Keyed on the session ids rather than the array, because `sessions` is
  // rebuilt on every refresh and the identity change alone used to re-seed. One
  // batched command instead of one invoke per session: at 216 sessions the
  // fan-out put hundreds of concurrent round-trips on the IPC channel each time.
  const attentionSeedKey = useMemo(
    () => sessions.map((session) => session.sessionId).join("\u0000"),
    [sessions],
  );

  useEffect(() => {
    const sessionIds = attentionSeedKey ? attentionSeedKey.split("\u0000") : [];
    if (sessionIds.length === 0) return undefined;
    let cancelled = false;
    void listSessionAttentionMany(sessionIds)
      .then((listed) => {
        if (cancelled) return;
        for (const [sessionId, records] of Object.entries(listed)) {
          useSessionAttentionStore.getState().seedSession(sessionId, records);
        }
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [attentionSeedKey]);

  const filtered = filterSessions(sessions, query)
    .sort((left, right) => Number(right.pinned) - Number(left.pinned));
  // Every session, project-bound or not. This list used to exclude anything with a
  // workspaceRoot, which split the drawer into two views that disagreed: a session
  // started inside a project was invisible here no matter how recently it ran, so
  // "most recent" was only true for one half of the sessions. Projects group the
  // same sessions; they do not own them.
  const recent = filtered
    .filter((session) => !session.archived && sessionWithinRecencyDays(session, recentDays))
    .sort(
    (left, right) =>
      Number(right.pinned) - Number(left.pinned)
      || Date.parse(right.updatedAt) - Date.parse(left.updatedAt),
  );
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
    await createNewSession(workspaceRootForNewSession(workspaceRoot));
    setSessions(await listSessions());
    onClose();
  };

  const handleNewChat = async () => {
    await createSessionInCleanWorkstation(workspaceRootForNewSession(undefined));
    setSessions(await listSessions());
    onClose();
  };

  const handleLoad = async (sessionId: string) => {
    // The selection itself dismisses the drawer, not the later hydration and
    // unread-receipt IPC round trips.
    onClose();
    try {
      await openSessionInCleanWorkstation(sessionId);
    } catch (error) {
      console.error("[sessions] Failed to open session:", error);
      return;
    }
    const unread = useSessionAttentionStore.getState().unreadForSession(sessionId);
    for (const record of unread) {
      useSessionAttentionStore.getState().markRead(sessionId, record.attentionId);
      void markSessionAttentionRead(sessionId, record.attentionId).catch(() => false);
    }
  };

  const handleOpenWorkstation = async (sessionId: string) => {
    try {
      await openSessionInWorkstation(sessionId);
      onOpenWorkstation();
    } catch (error) {
      setProjectError(describeError(error));
    }
  };

  const handleUpdate = async (patch: Parameters<typeof updateSessionOrganization>[0]) => {
    const updated = await updateSessionOrganization(patch);
    if (patch.title !== undefined) {
      // Manual renames are authoritative immediately, even if an asynchronous
      // title-model request was already running for this session.
      const owner = findChatHistoryStore(patch.sessionId);
      owner?.setState((state) => ({
        sessionTitle: updated.title,
        titleLocked: true,
        titleEventSequence: state.titleEventSequence + 1,
      }));
    }
    if (patch.sessionId === activeSessionId && patch.setWorkspaceRoot) {
      await findChatHistoryStore(patch.sessionId)?.getState().setWorkspaceRootForSession(
        updated.workspaceRoot ?? null,
        { persist: false },
      );
      // The drawer is rail chrome, not surface content: the left rail also
      // draws on Models and Settings, where there is no surface to inherit
      // from. It names the session it means, exactly as the chat line above
      // does, rather than reading whichever surface happens to be provided.
      await findCodeModeStore(patch.sessionId)?.getState().loadWorkspace(updated.workspaceRoot ?? null);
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

  /// Two outcomes, and the confirm names which one is about to happen. "Remove"
  /// keeps every session — they detach and stay in Recent — so it needs no scary
  /// wording. "Delete" names the exact number of sessions it will trash, because a
  /// count is the one thing the user cannot recover by re-adding the folder.
  const handleRemoveProject = async (
    workspaceRoot: string,
    sessionCount: number,
    deleteSessions: boolean,
  ) => {
    const label = rootLabel(workspaceRoot);
    const question = deleteSessions
      ? sessionCount > 0
        ? `Delete project "${label}" and move its ${sessionCount} session${sessionCount === 1 ? "" : "s"} to the trash?\n\nTrashed sessions can still be restored.`
        : `Delete project "${label}"? It has no sessions.`
      : `Remove project "${label}" from the list?\n\nIts ${sessionCount} session${sessionCount === 1 ? "" : "s"} will stay in Recent, no longer grouped under a project.`;
    if (!window.confirm(question)) return;
    setProjectError(null);
    try {
      await removeProject(workspaceRoot, deleteSessions);
      setSessions(await listSessions());
      setRegisteredProjects(await listProjects());
    } catch (error) {
      setProjectError(describeError(error));
    }
  };

  /// Up/down rather than drag: keyboard reachable, no pointer precision needed,
  /// and it cannot half-complete the way an interrupted drag can.
  const handleMoveProject = async (workspaceRoot: string, direction: -1 | 1) => {
    const order = projects.map((project) => project.workspaceRoot);
    const from = order.indexOf(workspaceRoot);
    const to = from + direction;
    if (from < 0 || to < 0 || to >= order.length) return;
    [order[from], order[to]] = [order[to], order[from]];
    setRegisteredProjects(order.map((root) => ({ workspaceRoot: root, createdAt: "" })));
    try {
      setRegisteredProjects(await reorderProjects(order));
    } catch (error) {
      setProjectError(describeError(error));
      setRegisteredProjects(await listProjects());
    }
  };

  const handleDelete = async (session: SessionMetadata) => {
    if (!window.confirm(`Delete session "${session.title}"?`)) return;
    await deleteSessionById(session.sessionId);
    setSessions(await listSessions());
  };

  return (
    <motion.aside
      ref={drawerRef}
      initial={false}
      animate={{ x: 0, opacity: 1 }}
      transition={{ duration: 0.2, ease: "easeOut" }}
      data-session-sidebar="chat"
      className="absolute bottom-4 left-[var(--app-nav-width)] top-0 z-[110] flex w-[clamp(340px,32vw,380px)] flex-col overflow-hidden rounded-[var(--r-lg)] border border-[var(--glass-border-hi)] bg-[var(--glass-bg-strong)] shadow-[0_20px_52px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[36px]"
    >
      <div className="flex items-center gap-3 px-4 pb-3 pt-4">
        <MessageCircle size={15} className="text-[var(--mode-accent)]" />
        <span className="text-meta font-semibold uppercase tracking-[1.5px] text-[var(--text-secondary)]">Sessions</span>
        {onOpenLibrary && (
          <button type="button" data-open-chat-library onClick={onOpenLibrary} className="mono ml-auto text-label uppercase tracking-[1px] text-[var(--text-muted)] hover:text-[var(--mode-accent)]">
            Library
          </button>
        )}
        <button title="Close sessions" onClick={onClose} className={cn("text-[var(--text-secondary)] hover:text-[var(--mode-accent)]", !onOpenLibrary && "ml-auto")}>
          <X size={18} />
        </button>
      </div>
      <div className="flex items-center border-y border-[var(--glass-border)] px-3">
        {tabOrder.map((value) => (
          <button key={value} type="button" onClick={() => setTab(value)} data-session-tab={value} className={cn("h-9 flex-1 border-b text-meta font-semibold uppercase tracking-[1.2px]", tab === value ? "border-[var(--mode-accent)] text-[var(--mode-accent)]" : "border-transparent text-[var(--text-muted)]")}>
            {SESSION_TAB_LABELS[value]}
          </button>
        ))}
        <button
          type="button"
          data-session-tab-swap
          title={`Open on ${SESSION_TAB_LABELS[tabOrder[1]]}`}
          aria-label={`Swap tab order — open on ${SESSION_TAB_LABELS[tabOrder[1]]}`}
          onClick={() => {
            const next: SessionTab[] = [tabOrder[1], tabOrder[0]];
            setTabOrder(next);
            try { localStorage.setItem(SESSION_TAB_ORDER_KEY, next[0]); } catch { /* preference is optional */ }
          }}
          className="ml-1 flex h-9 w-7 shrink-0 items-center justify-center border-b border-transparent text-[var(--text-muted)] hover:text-[var(--mode-accent)]"
        >
          <ArrowLeftRight size={12} />
        </button>
      </div>
      <div className="flex-1 overflow-auto px-3 py-3">
        {tab === "recent" && (
          <button onClick={() => void handleNewChat()} data-session-new className="mb-3 flex h-10 w-full items-center gap-2 rounded-panel border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.04)] px-3 text-left text-ui font-semibold text-[var(--text-primary)]">
            <Plus size={13} className="text-[var(--accent-gold)]" /> New chat
          </button>
        )}
        {tab === "projects" && (
          <button
            type="button"
            onClick={() => void handleAddProject()}
            disabled={addingProject}
            data-project-add
            className="mb-3 flex h-10 w-full items-center gap-2 rounded-panel border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.04)] px-3 text-left text-ui font-semibold text-[var(--text-primary)] disabled:opacity-50"
          >
            <FolderPlus size={13} className="text-[var(--accent-gold)]" />
            {addingProject ? "Selecting project folder..." : "Add project"}
          </button>
        )}
        {projectError && (
          <div className="mb-3 rounded-panel border border-[rgba(217,85,85,0.28)] bg-[rgba(217,85,85,0.08)] px-3 py-2 text-meta font-semibold text-[var(--status-red)]">
            {projectError}
          </div>
        )}
        <div className="mb-2 flex h-9 items-center rounded-panel border border-[rgba(168,166,158,0.28)] bg-[rgba(16,16,18,0.28)] px-3">
          <Search size={15} className="text-[var(--text-secondary)]" />
          <input
            value={query}
            onChange={(event) => setQuery(event.currentTarget.value)}
            placeholder={tab === "recent" ? "Filter sessions" : "Filter projects"}
            className="mono ml-2 min-w-0 flex-1 border-0 bg-transparent text-meta tracking-[0.5px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
          />
        </div>
        <div className="flex flex-col gap-1.5" data-session-list="drawer">
          {tab === "recent" && recent.map((session) => (
            <CompactSessionRow key={session.sessionId} session={session} active={session.sessionId === activeSessionId} running={Boolean(runtimeBySession[session.sessionId]?.foregroundRequestId)} projectLabel={session.run ? null : session.workspaceRoot ? rootLabel(session.workspaceRoot) : null} onLoad={() => void handleLoad(session.sessionId)} onOpenWorkstation={() => void handleOpenWorkstation(session.sessionId)} onUpdate={handleUpdate} onDelete={() => handleDelete(session)} />
          ))}
          {tab === "projects" && projects.map(({ workspaceRoot, sessions: projectSessions }, index) => {
            const collapsed = collapsedProjects.has(workspaceRoot);
            return (
              <div key={workspaceRoot} className="group/project relative mb-1 rounded-panel border border-[var(--glass-border)] bg-[rgba(255,255,255,0.015)]">
                <div className="flex h-10 items-center px-2">
                  <button type="button" onClick={() => setCollapsedProjects((current) => { const next = new Set(current); if (next.has(workspaceRoot)) next.delete(workspaceRoot); else next.add(workspaceRoot); return next; })} className="flex min-w-0 flex-1 items-center gap-2 text-left">
                    <ChevronRight size={12} className={cn("shrink-0 transition", !collapsed && "rotate-90")} />
                    <span className="min-w-0 flex-1 truncate text-meta font-bold text-[var(--text-primary)]" title={displayPath(workspaceRoot)}>{rootLabel(workspaceRoot)}</span>
                  </button>
                  <button type="button" title="Move project up" disabled={index === 0} onClick={() => void handleMoveProject(workspaceRoot, -1)} data-project-move="up" className="flex h-6 w-5 items-center justify-center rounded-control text-[var(--text-muted)] opacity-0 hover:bg-[rgba(255,255,255,0.06)] hover:text-[var(--mode-accent)] disabled:pointer-events-none disabled:opacity-0 group-hover/project:opacity-100"><ChevronUp size={11} /></button>
                  <button type="button" title="Move project down" disabled={index === projects.length - 1} onClick={() => void handleMoveProject(workspaceRoot, 1)} data-project-move="down" className="flex h-6 w-5 items-center justify-center rounded-control text-[var(--text-muted)] opacity-0 hover:bg-[rgba(255,255,255,0.06)] hover:text-[var(--mode-accent)] disabled:pointer-events-none disabled:opacity-0 group-hover/project:opacity-100"><ChevronDown size={11} /></button>
                  <button type="button" title="New session in project" onClick={() => void handleNewSession(workspaceRoot)} className="flex h-6 w-6 items-center justify-center rounded-control text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.06)] hover:text-[var(--mode-accent)]"><Plus size={12} /></button>
                  <button
                    type="button"
                    data-project-menu
                    aria-label={`Project actions for ${rootLabel(workspaceRoot)}`}
                    onClick={(event) => { event.stopPropagation(); setOpenProjectMenu((current) => (current === workspaceRoot ? null : workspaceRoot)); }}
                    className="flex h-6 w-6 items-center justify-center rounded-control text-subhead text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.06)] hover:text-[var(--mode-accent)]"
                  >
                    ...
                  </button>
                </div>
                {openProjectMenu === workspaceRoot && (
                  <div className="absolute right-2 z-30 w-60 rounded-panel border border-[var(--glass-border-hi)] bg-[rgba(24,24,28,0.99)] p-1 shadow-[0_12px_34px_rgba(0,0,0,0.46)]">
                    <button type="button" onClick={() => { setOpenProjectMenu(null); void handleRemoveProject(workspaceRoot, projectSessions.length, false); }} className="block w-full rounded-control px-2 py-1.5 text-left text-meta font-semibold hover:bg-[rgba(255,255,255,0.06)]">
                      Remove from list
                      <span className="mono block text-micro font-normal text-[var(--text-muted)]">sessions stay in Recent</span>
                    </button>
                    <button type="button" onClick={() => { setOpenProjectMenu(null); void handleRemoveProject(workspaceRoot, projectSessions.length, true); }} className="block w-full rounded-control px-2 py-1.5 text-left text-meta font-semibold text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.08)]">
                      Delete project and sessions
                      <span className="mono block text-micro font-normal text-[var(--text-muted)]">{projectSessions.length} to trash · restorable</span>
                    </button>
                  </div>
                )}
                {!collapsed && projectSessions.map((session) => (
                  <CompactSessionRow key={session.sessionId} session={session} active={session.sessionId === activeSessionId} running={Boolean(runtimeBySession[session.sessionId]?.foregroundRequestId)} nested onLoad={() => void handleLoad(session.sessionId)} onOpenWorkstation={() => void handleOpenWorkstation(session.sessionId)} onUpdate={handleUpdate} onDelete={() => handleDelete(session)} />
                ))}
              </div>
            );
          })}
          {((tab === "recent" && recent.length === 0) || (tab === "projects" && projects.length === 0)) && (
            <div className="mono rounded-surface border border-[var(--glass-border)] px-4 py-5 text-center text-body tracking-[1px] text-[var(--text-secondary)]">
              {tab === "recent" ? "No sessions found" : "No project sessions found"}
            </div>
          )}
        </div>
      </div>
    </motion.aside>
  );
}

/** The store of whichever session is waiting on a vision confirmation. */
function useSessionRaisingVisionWarning(): ChatHistoryStoreHook | null {
  return useSyncExternalStore(
    (onChange) => {
      let unsubscribes = allLiveChatHistoryStores().map((store) => store.subscribe(onChange));
      const unsubscribeRegistry = subscribeToLiveChatHistoryStores(() => {
        unsubscribes.forEach((unsubscribe) => unsubscribe());
        unsubscribes = allLiveChatHistoryStores().map((store) => store.subscribe(onChange));
        onChange();
      });
      return () => {
        unsubscribeRegistry();
        unsubscribes.forEach((unsubscribe) => unsubscribe());
      };
    },
    () => allLiveChatHistoryStores().find((store) => store.getState().visionWarning) ?? null,
  );
}

/**
 * Blocking confirmation shown when a message carries an image but the active
 * model's vision capability is absent or unknown. Send Anyway ships the text
 * manifest only; Cancel returns to the composer with the attachment intact.
 */
function VisionWarningDialog() {
  // An app-level modal over one session's pending send. Whichever session
  // raised the warning owns it, so the dialog finds that session rather than
  // assuming the one on screen raised it — the same shape the model-change
  // gate uses for the same reason.
  const owner = useSessionRaisingVisionWarning();
  const warning = owner?.getState().visionWarning ?? null;
  if (!owner || !warning) return null;
  const confirmSend = owner.getState().confirmVisionWarningSend;
  const cancel = owner.getState().cancelVisionWarning;
  return (
    <div className="fixed inset-0 z-[420] flex items-center justify-center bg-[rgba(11,11,13,0.7)]">
      <div data-vision-warning className="max-w-[460px] rounded-overlay border border-[rgba(217,144,58,0.4)] bg-[rgba(22,22,25,0.97)] p-5">
        <div className="mono mb-2 text-ui font-semibold uppercase tracking-[1.5px] text-[var(--accent-gold)]">
          Model may not see this image
        </div>
        <p className="mb-4 text-body leading-[1.6] text-[var(--text-secondary)]">{PAINTING_NEEDS_VISION_MESSAGE}</p>
        <div className="flex justify-end gap-2">
          <button
            type="button"
            onClick={cancel}
            className="mono rounded-panel border border-[var(--glass-border)] px-3 py-1.5 text-ui text-[var(--text-secondary)]"
          >
            Cancel
          </button>
          <button
            type="button"
            onClick={() => void confirmSend()}
            className="mono rounded-panel border border-[rgba(217,144,58,0.5)] bg-[rgba(217,144,58,0.12)] px-3 py-1.5 text-ui font-semibold text-[var(--status-amber)]"
          >
            Send Anyway
          </button>
        </div>
      </div>
    </div>
  );
}

// Agent Runs state presentation lives in AgentRunSurface and its child-session
// pane so the roster and transcript share one persisted-session path.










function CompactSessionRow({
  session,
  active,
  running,
  nested = false,
  projectLabel,
  onLoad,
  onOpenWorkstation,
  onUpdate,
  onDelete,
}: {
  session: SessionMetadata;
  active: boolean;
  running: boolean;
  nested?: boolean;
  /// Shown only in the Recent list, where project and non-project sessions sit
  /// side by side. Inside a project group it would repeat the header above it.
  projectLabel?: string | null;
  onLoad: () => void;
  onOpenWorkstation: () => void;
  onUpdate: (patch: Parameters<typeof updateSessionOrganization>[0]) => Promise<void>;
  onDelete: () => Promise<void>;
}) {
  const [menuOpen, setMenuOpen] = useState(false);
  const [showAdditionalLocations, setShowAdditionalLocations] = useState(false);
  const unreadCount = useSessionAttentionStore((state) => state.unreadForSession(session.sessionId).length);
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
    <div className={cn("group relative flex h-12 items-center rounded-panel px-2", nested && "ml-4", active ? "bg-[rgba(var(--mode-accent-rgb),0.11)]" : "hover:bg-[rgba(255,255,255,0.035)]")}>
      <button type="button" onClick={onLoad} className="flex min-w-0 flex-1 items-center gap-2 text-left">
        <span className={cn("h-1.5 w-1.5 shrink-0 rounded-full", running ? "animate-pulse bg-[var(--status-green)]" : active ? "bg-[var(--mode-accent)]" : "bg-transparent")} />
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="truncate text-ui font-semibold text-[var(--text-primary)]">{session.title}</span>
          {projectLabel && (
            <span className="mono truncate text-micro uppercase tracking-[0.6px] text-[var(--text-muted)]" title={session.workspaceRoot ? displayPath(session.workspaceRoot) : undefined}>{projectLabel}</span>
          )}
        </span>
        {unreadCount > 0 && (
          <span
            className="mono min-w-4 rounded-full bg-[var(--mode-accent)] px-1 text-center text-micro font-bold text-[var(--bg-base)]"
            aria-label={`${unreadCount} unread session updates`}
          >
            {unreadCount > 9 ? "9+" : unreadCount}
          </span>
        )}
        <SessionBridgeTags sessionId={session.sessionId} />
        <span className="mono shrink-0 text-label text-[var(--text-muted)]">{formatSessionTimestamp(session.updatedAt)}</span>
      </button>
      <button
        type="button"
        aria-label={`Session actions for ${session.title}`}
        onClick={(event) => {
          event.stopPropagation();
          setMenuOpen((open) => !open);
        }}
        className="ml-1 w-6 shrink-0 rounded-control text-subhead text-[var(--text-muted)] opacity-0 hover:bg-[rgba(255,255,255,0.06)] group-hover:opacity-100 focus:opacity-100"
      >
        ...
      </button>
      {menuOpen && (
        <div className="absolute right-1 top-10 z-20 w-44 rounded-panel border border-[var(--glass-border-hi)] bg-[rgba(24,24,28,0.99)] p-1 shadow-[0_12px_34px_rgba(0,0,0,0.46)]">
          <button type="button" onClick={() => { setMenuOpen(false); onOpenWorkstation(); }} data-session-open-workstation className="block w-full rounded-control px-2 py-1.5 text-left text-meta font-semibold hover:bg-[rgba(255,255,255,0.06)]">Open in Workstation</button>
          <button type="button" onClick={() => void rename()} className="block w-full rounded-control px-2 py-1.5 text-left text-meta font-semibold hover:bg-[rgba(255,255,255,0.06)]">Rename</button>
          {session.workspaceRoot && <button type="button" onClick={() => { setMenuOpen(false); setShowAdditionalLocations(true); }} className="block w-full rounded-control px-2 py-1.5 text-left text-meta font-semibold hover:bg-[rgba(255,255,255,0.06)]">Additional writable locations…</button>}
          <button type="button" onClick={() => void move()} className="block w-full rounded-control px-2 py-1.5 text-left text-meta font-semibold hover:bg-[rgba(255,255,255,0.06)]">{session.workspaceRoot ? "Move to project..." : "Attach to project..."}</button>
          {session.workspaceRoot && <button type="button" onClick={() => void onUpdate({ sessionId: session.sessionId, workspaceRoot: null, setWorkspaceRoot: true }).then(() => setMenuOpen(false))} className="block w-full rounded-control px-2 py-1.5 text-left text-meta font-semibold hover:bg-[rgba(255,255,255,0.06)]">Detach to Chats</button>}
          <button type="button" onClick={() => void onUpdate({ sessionId: session.sessionId, pinned: !session.pinned }).then(() => setMenuOpen(false))} className="block w-full rounded-control px-2 py-1.5 text-left text-meta font-semibold hover:bg-[rgba(255,255,255,0.06)]">{session.pinned ? "Unpin" : "Pin"}</button>
          <button type="button" onClick={() => void onUpdate({ sessionId: session.sessionId, archived: true }).then(() => setMenuOpen(false))} className="block w-full rounded-control px-2 py-1.5 text-left text-meta font-semibold hover:bg-[rgba(255,255,255,0.06)]">Archive</button>
          <button type="button" onClick={() => void onDelete().then(() => setMenuOpen(false))} className="block w-full rounded-control px-2 py-1.5 text-left text-meta font-semibold text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.08)]">Delete</button>
        </div>
      )}
      {showAdditionalLocations && session.workspaceRoot && (
        <AdditionalWritableLocationsDialog
          sessionId={session.sessionId}
          onClose={() => setShowAdditionalLocations(false)}
        />
      )}
    </div>
  );
}


function ActiveCavemanSession({
  contentLeft = "calc(var(--app-nav-width, 244px) + var(--chat-reflow-left))",
  agentLabel,
}: {
  contentLeft?: string;
  agentLabel?: string;
}) {
  const chatStore = useChatHistoryStoreForSurface();
  const messages = chatStore((state) => state.messages);
  const chatSessionId = chatStore((state) => state.sessionId);
  const pulseRecords = usePulseStore((state) => state.pulses);
  const pulseRuns = usePulseStore((state) => state.runs);
  const runtimeSessionId = chatSessionId;
  const isStreaming = useSessionRuntimeStore((state) => {
    const runtime = runtimeSessionId ? state.bySession[runtimeSessionId] : undefined;
    return Boolean(runtime?.foregroundRequestId && runtime.status !== "idle");
  });
  const activeAssistantMessageId = chatStore((state) => state.activeAssistantMessageId);
  const pendingAnchorUserMessageId = chatStore((state) => state.pendingAnchorUserMessageId);
  const clearPendingAnchor = chatStore((state) => state.clearPendingAnchor);
  // Local slash-command notices may be appended after messages that the host
  // reconciled later. Place them by their creation time for display only;
  // the underlying stored/model-facing conversation order stays unchanged.
  const visibleMessages = useMemo(
    () => positionChatTimelineNotices(messages.filter((message) => !isLegacyGoalNotice(message))),
    [messages],
  );
  const pulseFailures = useMemo(
    () => failedPulseRunsForSession(pulseRecords, pulseRuns, chatSessionId),
    [pulseRecords, pulseRuns, chatSessionId],
  );
  const [modelSwitches, setModelSwitches] = useState<ModelSwitchProvenance[]>([]);
  const catalogModels = useModelCatalogStore((state) => state.catalog.models);
  useEffect(() => {
    let disposed = false;
    let stop: (() => void) | undefined;
    setModelSwitches([]);
    if (!chatSessionId) return;
    const merge = (records: ModelSwitchProvenance[]) => setModelSwitches((current) => {
      const keyed = new Map<string, ModelSwitchProvenance>();
      for (const item of [...current, ...records]) {
        const key = [item.executionId ?? item.requestId, item.role, item.fromModelId, item.toModelId, item.timestamp].join(":");
        keyed.set(key, item);
      }
      return [...keyed.values()].sort((a, b) => Date.parse(a.timestamp ?? "") - Date.parse(b.timestamp ?? ""));
    });
    void executionModelSwitchHistory(chatSessionId)
      .then((items) => { if (!disposed) merge(items); })
      .catch(() => undefined);
    void listenExecutionEvents((event) => {
      if (!disposed && event.type === "modelSwitched" && event.sessionId === chatSessionId) {
        merge([event as unknown as ModelSwitchProvenance]);
      }
    }).then((unlisten) => { if (disposed) unlisten(); else stop = unlisten; })
      .catch(() => undefined);
    return () => { disposed = true; stop?.(); };
  }, [chatSessionId]);
  // The model-switch rows are read-only provenance from the durable execution
  // log, not chat messages. Never include them in saves or model-facing input.
  const timelineEntries = useMemo(() => {
    const result: Array<{ kind: "message"; message: ChatTimelineMessage } | { kind: "modelSwitch"; record: ModelSwitchProvenance } | { kind: "pulseFailure"; run: (typeof pulseFailures)[number] }> =
      visibleMessages.map((message) => ({ kind: "message", message }));
    // Failed scheduled turns are not fabricated assistant messages. The
    // authoritative Pulse run record remains visible after reopening the
    // dedicated session, including failures before the first model token.
    for (const run of pulseFailures) {
      const at = Date.parse(run.finishedAt ?? run.scheduledAt);
      let position = result.length;
      if (Number.isFinite(at)) {
        position = 0;
        for (let index = 0; index < result.length; index++) {
          const entry = result[index];
          const time = entry.kind === "message" ? entry.message.createdAt
            : Date.parse(entry.kind === "modelSwitch" ? entry.record.timestamp ?? "" : entry.run.finishedAt ?? entry.run.scheduledAt);
          if (typeof time === "number" && time <= at) position = index + 1;
        }
      }
      result.splice(position, 0, { kind: "pulseFailure", run });
    }
    for (const record of modelSwitches) {
      result.splice(modelSwitchInsertionIndex(result, record), 0, { kind: "modelSwitch", record });
    }
    return result;
  }, [visibleMessages, modelSwitches, pulseFailures]);

  const timelineRef = useRef<HTMLDivElement | null>(null);
  const timelineContentRef = useRef<HTMLDivElement | null>(null);
  const bottomRef = useRef<HTMLDivElement | null>(null);
  // Near-bottom threshold matches Electron (distance < 48px counts as "stuck").
  const stickToBottomRef = useRef(true);
  // Once the streaming response reaches the bottom edge we lock and follow it.
  const followStreamingBottomRef = useRef(false);
  // `scroll` fires for both user movement and our own anchoring/follow writes.
  // Only explicit input is allowed to release bottom-follow state.
  const userScrollIntentRef = useRef(false);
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
  const [showJumpToBottom, setShowJumpToBottom] = useState(false);

  // When the goal slides out of the composer, the timeline viewport shrinks.
  // Keep the latest inference in view only if the reader was already at its
  // bottom; do not disrupt manual scrolling or a pending user-turn anchor.
  useEffect(() => {
    const element = timelineRef.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (stickToBottomRef.current && !pendingScrollTargetIdRef.current) {
        element.scrollTop = element.scrollHeight;
      }
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [visibleMessages.length > 0]);

  const scrollToBottom = (behavior: ScrollBehavior = "smooth") => {
    bottomRef.current?.scrollIntoView({ block: "end", behavior });
  };

  const markUserScroll = () => {
    userScrollIntentRef.current = true;
  };

  const handleScroll = () => {
    const element = timelineRef.current;
    if (!element) return;
    if (!userScrollIntentRef.current) return;
    userScrollIntentRef.current = false;
    const distanceFromBottom = element.scrollHeight - element.scrollTop - element.clientHeight;
    stickToBottomRef.current = distanceFromBottom < 48;
    setShowJumpToBottom(!stickToBottomRef.current);
    if (!stickToBottomRef.current) {
      // Explicit user movement away from the tail owns the viewport until they
      // deliberately return. Streaming may continue, but it must not pull them
      // back down while they are reading earlier content.
      followStreamingBottomRef.current = false;
      return;
    }
    // Returning to the tail re-attaches live follow immediately. This is
    // intentionally driven by user input rather than by a later token, so a
    // quiet tool phase still leaves the viewport in the correct sticky state.
    if (isStreaming) {
      followStreamingBottomRef.current = true;
      requestAnimationFrame(() => {
        const current = timelineRef.current;
        if (current && stickToBottomRef.current) current.scrollTop = current.scrollHeight;
      });
    }
    // User manually returned to the bottom — release the anchor and the spacer.
    if (stickToBottomRef.current && pendingScrollTargetIdRef.current) {
      pendingScrollTargetIdRef.current = null;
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
    setShowJumpToBottom(false);
    // A fresh send starts in follow-ready state. The message is still anchored
    // near the top while the response is short; once the response reaches the
    // viewport bottom, streamingScrollTick can transition into sticky follow.
    // Only an explicit user scroll upward may revoke that state.
    stickToBottomRef.current = true;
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

  const jumpToLatestInference = () => {
    userScrollIntentRef.current = false;
    stickToBottomRef.current = true;
    followStreamingBottomRef.current = isStreaming;
    pendingScrollTargetIdRef.current = null;
    setSpacerActive(false);
    setShowJumpToBottom(false);
    // A smooth scroll calculates one destination before the browser has
    // measured offscreen message heights. Snap to the actual tail after React
    // removes the anchoring spacer; the size observer below follows any later
    // content-visibility remeasurement.
    requestAnimationFrame(() => {
      const element = timelineRef.current;
      if (element) element.scrollTop = element.scrollHeight;
      requestAnimationFrame(() => {
        const settled = timelineRef.current;
        if (settled && stickToBottomRef.current) settled.scrollTop = settled.scrollHeight;
      });
    });
  };

  useEffect(() => {
    const timeline = timelineRef.current;
    const content = timelineContentRef.current;
    if (!timeline || !content || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      followChatBottomAfterLayout(timeline, {
        stickToBottom: stickToBottomRef.current,
        pendingMessageAnchor: pendingScrollTargetIdRef.current !== null,
        userScrollPending: userScrollIntentRef.current,
      });
    });
    observer.observe(content);
    observer.observe(timeline);
    return () => observer.disconnect();
  }, [chatSessionId, visibleMessages.length > 0]);

  // Keep the streaming-follow tick's view of the active assistant id current.
  useEffect(() => {
    activeAssistantIdRef.current = activeAssistantMessageId;
  }, [activeAssistantMessageId]);

  useEffect(() => {
    setShowJumpToBottom(false);
  }, [chatSessionId]);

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
    if (prevStreamingRef.current && !isStreaming) {
      // A turn this renderer started just ended. Backend-started turns are
      // covered by the inbox-changed event instead — see the effect below.
      void chatStore.getState().refreshUnreadInput();
    }
    prevStreamingRef.current = isStreaming;
  }, [isStreaming, scrollUserMessageToTop]);

  if (timelineEntries.length === 0) return null;

  return (
    <section
      data-chat-timeline
      style={{ left: contentLeft, bottom: "var(--chat-composer-timeline-bottom, 164px)" }}
      className="absolute right-[var(--chat-reflow-right)] top-12 z-10 overflow-hidden"
    >
      <div
        ref={timelineRef}
        data-chat-timeline-scroll
        onScroll={handleScroll}
        onWheel={markUserScroll}
        onTouchMove={markUserScroll}
        onPointerDown={markUserScroll}
        className="chat-timeline-scroll h-full overflow-y-auto overflow-x-hidden px-8 pb-4 pt-8"
      >
        {/* 988px is 30% wider than the former 760px cap; the column still
            shrinks with its workspace pane when other surfaces are open. */}
        <div ref={timelineContentRef} data-chat-content-column className="mx-auto flex w-full max-w-[988px] flex-col gap-5">
          {timelineEntries.map((entry) => entry.kind === "message"
            ? <MemoizedInteractiveChatTimelineBubble key={entry.message.id} message={entry.message} agentLabel={agentLabel} />
            : entry.kind === "pulseFailure"
            ? <div key={`pulse-failure:${entry.run.id}`} data-pulse-run-failure={entry.run.id}
                className="rounded-panel border border-[rgba(217,85,85,0.3)] bg-[rgba(217,85,85,0.035)] px-3 py-2 text-meta text-[var(--text-secondary)]">
                <div className="flex items-center gap-2 font-semibold text-[var(--status-red)]"><X size={14} /> Pulse run failed</div>
                <div className="mt-1">{pulseFailureSummary(entry.run)}</div>
                {entry.run.initialModelId && <div className="mt-1">First choice: {entry.run.initialModelId}</div>}
                <div className="mt-1 text-micro text-[var(--text-muted)]">{entry.run.finishedAt ? new Date(entry.run.finishedAt).toLocaleString() : ""} · See Cave Workshop for run details</div>
              </div>
            : <div key={`model-switch:${entry.record.executionId ?? entry.record.requestId}:${entry.record.role ?? "main"}:${entry.record.timestamp ?? ""}`}
                data-model-switch-provenance="true" className="rounded-panel border border-[var(--border)] bg-[rgba(255,255,255,0.025)] px-3 py-2 text-meta text-[var(--text-secondary)]">
                <div className="flex items-center gap-2 font-semibold text-[var(--text-primary)]"><ArrowLeftRight size={14} /> {modelSwitchPresentation(entry.record, catalogModels).heading}</div>
                <div className="mt-1 break-words">{modelSwitchPresentation(entry.record, catalogModels).detail}</div>
                {entry.record.timestamp && <div className="mt-1 text-micro text-[var(--text-muted)]">{new Date(entry.record.timestamp).toLocaleString()}</div>}
              </div>
          )}
          {spacerActive && scrollSpacerHeight > 0 && (
            <div data-chat-scroll-spacer aria-hidden className="shrink-0" style={{ minHeight: scrollSpacerHeight }} />
          )}
          <div ref={bottomRef} />
        </div>
      </div>
      {showJumpToBottom && (
        <button
          type="button"
          aria-label="Jump to latest inference"
          title="Jump to latest inference"
          data-chat-jump-to-bottom
          onClick={jumpToLatestInference}
          className="absolute bottom-10 left-1/2 z-30 flex h-10 w-10 -translate-x-1/2 items-center justify-center rounded-full border border-[var(--border)] bg-[var(--bg-base)] text-[var(--text-primary)] shadow-lg transition hover:bg-[rgba(231,229,224,0.12)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)]"
        >
          <ArrowDown size={16} />
        </button>
      )}
    </section>
  );
}

function NewSessionEmptyState({ contentLeft = "calc(var(--app-nav-width, 244px) + var(--chat-reflow-left))" }: { contentLeft?: string }) {
  const chatStore = useChatHistoryStoreForSurface();
  const refreshToken = chatStore((state) => state.sessionListRefreshToken);
  const listSessions = chatStore((state) => state.listSessions);
  const loadSessionById = openSessionInFocusedSurface;
  const setOpenDrawer = useSessionUiStore((state) => state.setOpenDrawer);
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
    <section
      style={{ left: contentLeft }}
      className="new-session-empty-state absolute inset-y-0 right-[var(--chat-reflow-right)] z-10 flex items-center justify-center px-8 pb-[220px] pt-10 max-[700px]:px-4 max-[700px]:pb-[190px]"
    >
      <div className="flex w-full max-w-[988px] flex-col items-center">
        <div className="new-session-artwork w-[440px] max-w-full max-[700px]:w-[320px]">
          <img
            src={newSessionCaveLogo}
            alt=""
            className="new-session-artwork-cave h-auto w-full object-contain"
          />
          <img
            src={emptyChatWordmark}
            alt=""
            className="new-session-artwork-wordmark mt-1 h-auto w-full object-contain"
          />
        </div>
        <p className="mono m-0 mt-4 text-center text-title tracking-[1.3px] text-[var(--text-secondary)] max-[700px]:text-ui max-[700px]:tracking-[0.6px]">
          Build shit. Break shit. Build it again.
        </p>
        <div className="mono mt-7 text-center text-meta font-semibold uppercase tracking-[3px] text-[var(--text-secondary)] max-[700px]:tracking-[1.4px]">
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
          <button
            type="button"
            onClick={() => setOpenDrawer("chat")}
            className="mono flex min-h-[64px] items-center justify-center rounded-surface border border-dashed border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.2)] px-4 text-ui tracking-[0.8px] text-[var(--text-secondary)] transition hover:border-[var(--mode-accent)] hover:bg-[rgba(231,229,224,0.07)] hover:text-[var(--mode-accent)]"
          >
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

/**
 * The turn's clock and generation speed, live while it runs.
 *
 * A settled turn shows the backend-measured per-turn performance footer
 * (rounds | Model · Tools | TTFT | tok/s — wall-clock buckets, never summed
 * per-operation). A running one reads the clock off its own tick — not off
 * chunk arrivals — so it keeps counting through tool execution and permission
 * prompts, where nothing streams for long stretches and a chunk-driven clock
 * would sit frozen and look dead.
 */
function ChatTurnMetrics({ message }: { message: ChatTimelineMessage }) {
  const chatStore = useChatHistoryStoreForSurface();
  const chatSessionId = chatStore((state) => state.sessionId);
  const runtimeSessionId = chatSessionId;
  const live = useLiveGenerationMetricsStore((state) =>
    metricsForSession(state, runtimeSessionId, message.id),
  );
  const streaming = message.status === "streaming" && live !== null;
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!streaming) return;
    const timer = setInterval(() => setNow(Date.now()), 1_000);
    return () => clearInterval(timer);
  }, [streaming]);

  const settled = message.status === "ready" || message.status === "stopped" || message.status === "error";
  const elapsedMs = streaming
    ? Math.max(0, now - live.startedAt)
    : settled
      ? message.generationElapsedMs
      : undefined;
  const rate = streaming ? live.tokensPerSecond : message.tokensPerSecond;
  const tokens = streaming ? live.outputTokens : message.outputTokens;

  const footer = settled
    ? turnPerformanceFooter(message.turnPerformance, {
        tokensPerSecond: message.tokensPerSecond,
        outputTokens: message.outputTokens,
      })
    : null;
  const footerLine = footer ? formatTurnPerformanceFooter(footer) : null;
  // The backend-measured footer stands on its own. It used to be unreachable
  // whenever `generationElapsedMs` was missing, because the legacy elapsed
  // figure guarded the whole component — so a turn with a complete, measured
  // TurnPerformance rendered nothing at all if one unrelated legacy field had
  // not survived. The legacy line still needs its own figure; the new one does
  // not depend on it.
  if (footerLine === null && elapsedMs === undefined) return null;

  return (
    <div
      data-chat-turn-metrics={streaming ? "running" : "final"}
      className="mono mt-2 text-meta font-normal text-[var(--text-muted)] tabular-nums"
    >
      {footerLine ??
        (elapsedMs === undefined ? null : (
          <>
            {formatGenerationDuration(elapsedMs)}
            {tokens !== undefined && tokens > 0 ? ` · ${formatTokenCount(tokens)}` : null}
            {rate !== undefined && rate > 0 ? ` · ${rate.toFixed(1)} tok/s` : null}
          </>
        ))}
    </div>
  );
}


function BridgeSenderAttribution({ bridgeName, senderId }: { bridgeName: string; senderId?: string }) {
  const userName = usePreferencesStore((state) => state.preferences?.userName?.trim() || "User");
  const savedName = useMessagingStore((state) => bridgeSenderName(bridgeName, senderId, state.bridges));
  return <>{savedName || userName} via {bridgeName}</>;
}

export function InteractiveChatTimelineBubble({
  message,
  agentLabel: agentLabelOverride,
}: {
  message: ChatTimelineMessage;
  agentLabel?: string;
}) {
  const isUser = message.role === "user";
  const chatStore = useChatHistoryStoreForSurface();
  const sendGeneratedAction = chatStore((state) => state.sendMessage);
  // Unread state comes from the backend inbox, rebuilt wholesale — an entry
  // here means the message genuinely has not been read by a model yet.
  const queuedItemId = chatStore((state) => state.unreadInputByMessageId[message.id]);
  const pendingQueuedItemId = chatStore((state) => state.pendingInputByMessageId[message.id]);
  const interruptibleQueuedItemId = chatStore((state) => state.interruptibleInputByMessageId[message.id]);
  const queuedAgentGuidance = chatStore((state) => state.queuedAgentInputByMessageId[message.id]);
  const interruptQueuedInput = chatStore((state) => state.interruptQueuedInput);
  const editPendingInput = chatStore((state) => state.editPendingInput);
  const removePendingInput = chatStore((state) => state.removePendingInput);
  const agentName = usePreferencesStore((state) => state.preferences?.agentName);
  const bridgeName = message.bridgeSource?.replace(/ \(voice note transcript\)$/, "").split(" · ", 1)[0];
  const agentLabel = agentLabelOverride?.trim() || agentName?.trim() || "Caveman";
  const streamingProvider = useMemo(() => getStreamingMessageProvider(message.id), [message.id]);
  const streamingContent = useSyncExternalStore(
    streamingProvider.subscribe,
    streamingProvider.getContent,
    streamingProvider.getContent,
  );
  const copyMessage = chatStore((state) => state.copyMessage);

  const resumePlan = chatStore((state) => state.resumePlan);
  const planProjections = usePlanArtifactStore((state) => state.projections);
  const planSessionId = chatStore((state) => state.sessionId);
  const selectPlan = usePlanArtifactStore((state) => state.selectPlan);
  const editUserMessage = chatStore((state) => state.editUserMessage);
  const regenerateAssistantMessage = chatStore((state) => state.regenerateAssistantMessage);
  const chatSessionId = chatStore((state) => state.sessionId);
  const resetRetryEnabled = useQuotaResetRetryStore((state) =>
    Boolean(state.enabled[message.quotaRetry?.providerId ?? ""]));
  const resetRetryPending = useQuotaResetRetryStore((state) =>
    state.pending[chatSessionId ?? ""]?.assistantMessageId === message.id);
  const setResetRetryEnabled = useQuotaResetRetryStore((state) => state.setEnabled);
  const scheduleResetRetry = useQuotaResetRetryStore((state) => state.schedule);
  // The turn renders in its session's mode; the same durable turn reads
  // differently after a switch, and nothing about it is recomputed.
  const interactionMode = chatStore((state) => state.interactionMode);
  const runName = useCallback(
    (runId: string) =>
      agentRunsFor(useAgentRunStore.getState(), chatSessionId).find((session) => session.sessionId === runId)?.run.displayName ?? null,
    [chatSessionId],
  );
  // Where each delegated run's changes stand, kept live: a result moving from
  // "ready to review" to "applied" re-renders its evidence card.
  const runDispositionSignature = useAgentRunStore((state) =>
    agentRunsFor(state, chatSessionId)
      .map((session) => `${session.sessionId}=${evidenceDisposition(toWorkspaceRunInput(session)) ?? ""}`)
      .join("|"),
  );
  const runDisposition = useMemo(() => {
    const byRun = new Map(runDispositionSignature.split("|").filter(Boolean).map((entry) => {
      const [runId, disposition] = entry.split("=");
      return [runId, (disposition || null) as ReturnType<typeof evidenceDisposition>];
    }));
    return (runId: string) => byRun.get(runId) ?? null;
  }, [runDispositionSignature]);
  const runtimeSessionId = chatSessionId;
  const isStreaming = useSessionRuntimeStore((state) => {
    const runtime = runtimeSessionId ? state.bySession[runtimeSessionId] : undefined;
    return Boolean(runtime?.foregroundRequestId && runtime.status !== "idle");
  });
  const streamingActiveMessageId = useSessionRuntimeStore((state) =>
    runtimeSessionId ? state.bySession[runtimeSessionId]?.streamingMessageId ?? null : null,
  );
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
    const runtimeState = useSessionRuntimeStore.getState();
    const activeRuntime = runtimeSessionId ? runtimeState.bySession[runtimeSessionId] : undefined;
    if (activeRuntime?.foregroundRequestId && activeRuntime.status !== "idle") {
      setActionError("Wait for the current response to finish before reading aloud.");
      return;
    }
    setReadAloudPreparing(true);
    try {
      const spoken = await getSpokenText(message.content, runtimeSessionId);
      if (spoken.trim()) await speakText(spoken, message.id);
    } catch {
      setActionError("Couldn't generate the spoken version.");
    } finally {
      setReadAloudPreparing(false);
    }
  };
  const [editing, setEditing] = useState(false);
  const [removeQueuedConfirm, setRemoveQueuedConfirm] = useState(false);
  const [queuedActionBusy, setQueuedActionBusy] = useState(false);
  const [recoveringPlan, setRecoveringPlan] = useState(false);
  const [userMessageExpanded, setUserMessageExpanded] = useState(false);
  const [draft, setDraft] = useState(message.content);
  const [actionError, setActionError] = useState<string | null>(null);
  const [copySuccess, setCopySuccess] = useState(false);
  const statusText =
    message.status === "stopped"
      ? "stopped"
      : message.noModel
        ? "model required"
        : message.status === "error"
          ? "error"
          : "";
  const liveContent =
    streamingActiveMessageId === message.id
      ? streamingContent
      : message.content;
  // No block above the turn. Reasoning is written into the timeline where it
  // happens, as it happens — including for a turn that calls nothing, whose
  // timeline then holds its thinking and nothing else.
  // E1: a run's evidence artifact (exact per-file diffs) renders as its own
  // card. The message's plain content - the bounded projection - is what the
  // model sees; the exact diffs here are the human consumer.
  const evidenceArtifact = isAgentRunEvidenceArtifact(message.workflowArtifact)
    ? message.workflowArtifact
    : undefined;
  // Reasoning suppression hides this session's reasoning rows and nothing
  // else: narration between rounds and the tool calls stay in place.
  const reasoningOwnerSessionId = chatStore((state) => uiModelActionSessionId(state));
  const hideReasoning = useSessionUiStore(
    (state) => sessionUiSnapshotForSession(state, reasoningOwnerSessionId).noThink,
  );
  const shownTimeline = useMemo(
    () => (message.toolTimeline && hideReasoning ? withoutReasoning(message.toolTimeline) : message.toolTimeline),
    [message.toolTimeline, hideReasoning],
  );
  const presentationParts: ChatTimelineBubblePart[] = !isUser && !message.noModel
    ? [
        ...(evidenceArtifact ? [{ kind: "evidence" as const, id: `${message.id}:evidence`, artifact: evidenceArtifact }] : []),
        ...(shownTimeline ? [{ kind: "tools" as const, id: `${message.id}:tools`, timeline: shownTimeline, answerStarted: message.answerStarted }] : []),
        ...(liveContent ? [{ kind: "markdown" as const, id: `${message.id}:content`, content: liveContent }] : []),
        ...(message.toolTimeline ? [{ kind: "diffs" as const, id: `${message.id}:diffs`, timeline: message.toolTimeline }] : []),
      ]
    : [];
  const userDisplay = isUser
    ? userMessageDisplay(message.content, userMessageExpanded)
    : null;
  // Recovery is driven by the durable intake record, never by whether the
  // bubble still looks like plan JSON. Content shape cannot distinguish an
  // interrupted intake from a completed one, and it cannot know why the app
  // restarted.
  const recoveryCandidates = resumablePlanCandidates(planProjections, planSessionId);
  const selectedRecoveryCandidate = recoveryCandidates.find(
    (candidate) => candidate.plan.planId === message.planRecovery?.planId,
  ) ?? (recoveryCandidates.length === 1 ? recoveryCandidates[0] : null);
  const handleResumePlan = async () => {
    const recovery = message.planRecovery;
    if (!recovery?.resumable || recoveringPlan) return;
    const candidates = resumablePlanCandidates(planProjections, planSessionId);
    const selected = candidates.find((candidate) => candidate.plan.planId === recovery.planId)
      ?? (candidates.length === 1 ? candidates[0] : null);
    if (candidates.length > 1 && !selected) {
      setActionError("Select which interrupted plan to continue from the planner or Artifacts tab.");
      return;
    }
    const targetPlanId = selected?.plan.planId ?? recovery.planId;
    setActionError(null);
    setRecoveringPlan(true);
    try {
      const resumed = await resumePlan(targetPlanId);
      if (!resumed) {
        setActionError(chatStore.getState().lastError || "Plan resume failed.");
      }
    } finally {
      setRecoveringPlan(false);
    }
  };

  useEffect(() => {
    if (!editing) setDraft(message.content);
  }, [editing, message.content]);

  // C0 Case B: host-recovered evidence is NOT worker-authored output. It gets
  // a dedicated, visually distinct presentation so provenance survives the
  // UI — it must never render as an ordinary worker/user bubble.
  if (!shouldRenderChatMessage(message)) return null;

  if (message.recordKind === "hostRecoveredEvidence") {
    const notice = hostEvidencePresentation(message.content);
    return (
      <motion.article
        data-chat-message-id={message.id}
        data-chat-message-role="host"
        data-chat-record-kind="hostRecoveredEvidence"
        initial={{ opacity: 0, y: 6 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.16, ease: "easeOut" }}
        className="flex flex-col items-start"
      >
        <div className="w-full max-w-[min(936px,92%)] rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.45)] px-3 py-2">
          <div className="mb-1 text-meta font-semibold text-[var(--text-secondary)]">{notice.title}</div>
          <ChatMessageMarkdown content={notice.body} streaming={false} />
        </div>
      </motion.article>
    );
  }

  if (message.status === "notice") {
    // Two notice presentations: local command output (e.g. /skills, /help)
    // renders as a left-aligned markdown panel like any other app's command
    // results; the centered chip is reserved for one-line status notices
    // (mode switches). Multi-line content from older sessions predates
    // noticeVariant, so it falls back to the panel too.
    const noticeContent = visibleChatCommandNotice(message.content);
    const isPanel = message.noticeVariant === "panel" || noticeContent.includes("\n");
    if (isPanel) {
      return (
        <article
          data-chat-message-role={message.role}
          data-chat-message-status={message.status}
          data-chat-message-no-model={message.noModel ?? false}
          data-chat-system-notice="panel"
          className="flex justify-start"
        >
          <div className="w-full max-w-[min(936px,92%)] rounded-overlay border border-[var(--glass-border)] bg-[rgba(16,16,18,0.45)] px-4 py-3">
            <ChatMessageMarkdown content={noticeContent} streaming={false} />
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
        <div className="mono max-w-[640px] rounded-[var(--r-sm)] border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(var(--mode-accent-rgb),0.08)] px-3 py-2 text-center text-meta font-semibold uppercase tracking-[1px] text-[var(--mode-accent)] transition-colors duration-[250ms] ease-in-out">
          {noticeContent}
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

  const handleQueuedEdit = async () => {
    if (queuedActionBusy) return;
    setActionError(null);
    setQueuedActionBusy(true);
    try {
      await editPendingInput(message.id);
      // The original bubble has been removed from the durable queue and its
      // content is back in this session's composer. Focus that specific editor.
      window.dispatchEvent(new CustomEvent("code-dweller-focus-restored-draft", {
        detail: { sessionId: chatSessionId },
      }));
    } catch (error) {
      setActionError(describeError(error));
    } finally {
      setQueuedActionBusy(false);
    }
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
      className={cn("chat-timeline-message flex flex-col", isUser ? "items-end" : "items-start")}
    >
      {(!isUser || bridgeName) && (
        <div className="mb-2 flex max-w-[min(936px,92%)] items-center gap-2">
          <span data-chat-bridge-source={isUser || undefined} className="mono min-w-0 break-words text-label font-semibold tracking-[2px] text-[var(--text-secondary)]">
            {isUser && bridgeName ? <BridgeSenderAttribution bridgeName={bridgeName} senderId={message.bridgeSenderId} /> : agentLabel}
          </span>
          {!isUser && statusText && <span className="mono text-label font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">{statusText}</span>}
          {!isUser && message.recordKind === "partialModelOutput" && (
            <span
              data-chat-record-kind="partialModelOutput"
              title={message.recordNote ?? undefined}
              className="mono text-label font-semibold uppercase tracking-[1px] text-[rgba(217,144,58,0.9)]"
            >
              partial — interrupted
            </span>
          )}
        </div>
      )}
      {isUser && message.attachments && (
        <ChatAttachmentGallery attachments={message.attachments} />
      )}
      {isUser && message.attachments?.some((attachment) => !attachment.imageBase64) && (
        <SmartPasteTimelineCards attachments={message.attachments} />
      )}
      <div
        className={cn(
          "max-w-[min(936px,92%)] rounded-overlay px-4 py-3 text-subhead font-semibold leading-[1.6] shadow-[0_10px_28px_rgba(0,0,0,0.14)]",
          isUser
            ? "bg-[rgba(28,28,32,0.62)] text-[var(--text-primary)]"
            : message.noModel
              ? "border border-[rgba(217,144,58,0.35)] bg-[rgba(217,144,58,0.08)] text-[var(--text-primary)]"
              : "w-full bg-transparent px-0 text-[var(--text-primary)] shadow-none",
        )}
      >
        {!isUser && !message.noModel && (
          <ChatTimelineBubble
            parts={presentationParts}
            streaming={message.status === "streaming"}
            onExpandReasoning={openReasoningCenterStage}
            interactionMode={interactionMode}
            runName={runName}
            runDisposition={runDisposition}
            openUIState={message.openuiState}
            onOpenUIStateChange={(blockIndex, state) =>
              chatStore.getState().setGeneratedUIState(message.id, blockIndex, state)}
            openUISessionId={chatSessionId}
            openUIMessageId={message.id}
            onOpenUIAction={(event) => {
              if (event.type === "continue_conversation") {
                const display = event.humanFriendlyMessage?.trim();
                if (!display) return;
                const modelParts = [display];
                if (event.formState && Object.keys(event.formState).length > 0) {
                  modelParts.push(`Form values: ${JSON.stringify(event.formState)}`);
                }
                if (event.params?.context != null) {
                  modelParts.push(`Context: ${JSON.stringify(event.params.context)}`);
                }
                void sendGeneratedAction(display, { modelContent: modelParts.join("\n") })
                  .catch((error) => console.error("[OpenUI] follow-up failed:", error));
              } else if (event.type === "open_url" && typeof event.params?.url === "string") {
                if (!chatSessionId) {
                  console.error("[OpenUI] Cannot open URL without an active session Browser.");
                  return;
                }
                void openUrlInSessionBrowser(event.params.url, chatSessionId)
                  .catch((error) => console.error("[OpenUI] internal Browser navigation failed:", error));
              }
            }}
          />
        )}
        {editing && isUser ? (
          <div className="flex min-w-[min(560px,74vw)] flex-col gap-2">
            <textarea
              data-chat-edit-input
              value={draft}
              rows={4}
              onChange={(event) => setDraft(event.currentTarget.value)}
              className="min-h-[104px] w-full resize-none rounded-surface border border-[var(--glass-border)] bg-[rgba(16,16,18,0.58)] px-3 py-2 text-subhead font-semibold leading-[1.5] text-[var(--text-primary)] outline-none focus:border-[rgba(var(--mode-accent-rgb),0.42)]"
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
                className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              >
                <X size={13} />
              </button>
              <button
                type="button"
                title="Save"
                data-chat-edit-confirm
                disabled={isStreaming}
                onClick={() => void handleEditConfirm()}
                className="flex h-7 w-7 items-center justify-center rounded-panel border border-[rgba(var(--mode-accent-rgb),0.35)] bg-[rgba(231,229,224,0.12)] text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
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
                className="mt-1.5 block border-0 bg-transparent p-0 text-ui font-semibold text-[var(--mode-accent)] opacity-75 hover:opacity-100"
              >
                {userMessageExpanded ? "Show less" : "Show more"}
              </button>
            ) : null}
          </div>
        ) : message.noModel ? (
          <span className="whitespace-pre-wrap break-words">{liveContent}</span>
        ) : null}
        {/* Present only while the message is genuinely unread. It is a
            temporary affordance on a live state, not a delivery receipt: once
            a turn has read the message it disappears and the bubble is an
            ordinary one again. The send time lives with the actions under the
            bubble, not as a line inside it. */}
        {isUser && queuedItemId ? (
          <div className="mt-1 flex items-center gap-2">
            <span data-chat-message-queued="true" className="text-meta text-[var(--text-muted)]">
              queued
            </span>
            {interruptibleQueuedItemId && <button
              type="button"
              data-chat-interrupt-queued={interruptibleQueuedItemId}
              title="Interrupt the active turn, or resume a paused worker with this message"
              disabled={queuedActionBusy}
              onClick={async () => {
                setQueuedActionBusy(true);
                setActionError(null);
                try {
                  if (!await interruptQueuedInput(interruptibleQueuedItemId)) {
                    setActionError(chatStore.getState().lastError ?? "The queued message could not be interrupted.");
                  }
                } catch (error) {
                  setActionError(describeError(error));
                } finally {
                  setQueuedActionBusy(false);
                }
              }}
              className="border-0 bg-transparent p-0 text-meta font-semibold text-[var(--mode-accent)] opacity-80 transition-opacity duration-150 hover:opacity-100 focus-visible:opacity-100"
            >
              Interrupt
            </button>}
            {pendingQueuedItemId && (
              removeQueuedConfirm ? (
                <>
                  <button type="button" data-chat-remove-queued-confirm={pendingQueuedItemId}
                    disabled={queuedActionBusy}
                    onClick={async () => {
                      setQueuedActionBusy(true);
                      setActionError(null);
                      try {
                        await removePendingInput(message.id);
                      } catch (error) {
                        setActionError(describeError(error));
                        setRemoveQueuedConfirm(false);
                      } finally {
                        setQueuedActionBusy(false);
                      }
                    }}
                    className="border-0 bg-transparent p-0 text-meta font-semibold text-[var(--status-red)] hover:underline disabled:opacity-45"
                  >Remove message?</button>
                  <button type="button" title="Cancel removal" data-chat-remove-queued-cancel
                    onClick={() => setRemoveQueuedConfirm(false)}
                    className="border-0 bg-transparent p-0 text-meta text-[var(--text-muted)] hover:underline"
                  >Cancel</button>
                </>
              ) : (
                <button type="button" data-chat-remove-queued={pendingQueuedItemId}
                  onClick={() => setRemoveQueuedConfirm(true)}
                  className="border-0 bg-transparent p-0 text-meta font-semibold text-[var(--text-muted)] hover:text-[var(--status-red)]"
                >Remove</button>
              )
            )}
          </div>
        ) : null}
        {!isUser && message.noModel && message.status === "streaming" && (
          <span
            data-chat-stream-cursor="true"
            aria-hidden="true"
            className="ml-0.5 inline-block h-[1.05em] w-[0.55em] translate-y-[0.18em] select-none bg-[var(--mode-accent)] [animation:blink_1s_step-end_infinite]"
          />
        )}
        {!isUser && message.status === "error" && message.quotaRetry && chatSessionId && (
          <label className="mt-3 flex items-center gap-2 text-ui text-[var(--text-secondary)]" data-quota-reset-retry={message.id}>
            <input
              type="checkbox"
              checked={resetRetryEnabled}
              onChange={(event) => {
                const enabled = event.currentTarget.checked;
                setResetRetryEnabled(message.quotaRetry!.providerId, enabled);
                if (enabled) scheduleResetRetry({
                  ...message.quotaRetry!, sessionId: chatSessionId, assistantMessageId: message.id,
                });
              }}
            />
            Try again after usage limit reset
            {resetRetryPending && <span className="text-[var(--text-muted)]">(scheduled)</span>}
          </label>
        )}
        {!isUser && message.previousResponse && (
          <details data-chat-previous-response className="mt-3 rounded-panel border border-[var(--glass-border)] bg-[rgba(28,28,32,0.28)] px-3 py-2 text-body text-[var(--text-secondary)]">
            <summary className="mono cursor-pointer text-meta font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
              previous response
            </summary>
            <div className="mt-2 max-h-[160px] overflow-auto whitespace-pre-wrap break-words">{message.previousResponse}</div>
          </details>
        )}
        {!isUser && message.planRecovery && (
          <div
            data-chat-plan-recovery={message.planRecovery.resumable ? "resumable" : "failed"}
            className="mt-3 rounded-surface border border-[rgba(217,83,79,0.35)] bg-[rgba(217,83,79,0.08)] px-3 py-2.5"
          >
            <div className="mono text-meta font-semibold uppercase tracking-[1px] text-[var(--status-red)]">
              {message.planRecovery.resumable ? "Plan interrupted" : "Plan recovery unavailable"}
            </div>
            <p className="m-0 mt-1.5 text-body font-semibold leading-[1.5] text-[var(--text-secondary)]">
              {message.planRecovery.resumable
                ? "The checklist is saved. Continue starts a new run from the durable checkpoint; finished tasks will not be repeated."
                : message.planRecovery.failureMessage || "The resume checkpoint could not be saved."}
            </p>
            {message.planRecovery.resumable && recoveryCandidates.length > 0 ? (
              <PlanResumeSelector
                candidates={recoveryCandidates}
                selected={selectedRecoveryCandidate}
                onSelect={(candidate) => selectPlan(planSessionId, candidate.plan.planId, candidate.plan.revision)}
                onResume={() => void handleResumePlan()}
                resuming={recoveringPlan}
                compact
                resumeError={actionError}
              />
            ) : null}
            {message.planRecovery.resumable && recoveryCandidates.length === 0 ? (
              <button
                type="button"
                data-chat-plan-recovery-resume
                disabled={isStreaming || recoveringPlan}
                onClick={() => void handleResumePlan()}
                className="mono mt-2 flex items-center gap-1.5 rounded-panel border border-[rgba(217,144,58,0.4)] bg-[rgba(217,144,58,0.12)] px-2.5 py-1 text-meta font-semibold uppercase tracking-[1px] text-[#d9903a] transition hover:bg-[rgba(217,144,58,0.2)] disabled:cursor-not-allowed disabled:opacity-45"
              >
                {recoveringPlan ? <RefreshCw size={11} className="animate-spin" /> : null}
                {recoveringPlan ? "Continuing…" : "Continue"}
              </button>
            ) : null}
          </div>
        )}
        {actionError && <div className="mt-2 text-ui font-semibold text-[var(--status-red)]">{actionError}</div>}
      </div>
      {!isUser && <ChatTurnMetrics message={message} />}
      {!editing && !isUser && (
        <div className="mt-2 flex items-center gap-1">
          <button
            type="button"
            title="Copy"
            data-chat-copy-button
            disabled={message.status === "streaming"}
            onClick={() => void handleCopy()}
            className="flex h-6 w-6 items-center justify-center rounded-control text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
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
            className="flex h-6 w-6 items-center justify-center rounded-control text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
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
            className="flex h-6 w-6 items-center justify-center rounded-control text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            <RefreshCw size={12} />
          </button>
        </div>
      )}
      {!editing && isUser && (
        <div className="mt-1.5 flex items-center justify-end gap-1">
          {/* The send time belongs with the message actions, under the bubble —
              the row the copy and edit affordances own — rather than as a line
              inside the bubble itself. */}
          <MessageTimestamp
            createdAtMs={message.createdAt}
            className="mr-1.5 text-meta text-[var(--text-muted)]"
          />
          <button
            type="button"
            title="Copy"
            data-chat-copy-button
            disabled={message.status === "streaming"}
            onClick={() => void handleCopy()}
            className="flex h-6 w-6 items-center justify-center rounded-control text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            {copySuccess ? <Check size={12} className="text-[var(--status-green)]" /> : <Copy size={12} />}
          </button>
          <button
            type="button"
            title={pendingQueuedItemId ? (queuedAgentGuidance ? "Edit as your own message in the composer" : "Edit queued message in composer") : "Edit"}
            data-chat-edit-button
            disabled={queuedActionBusy || (!!queuedItemId && !pendingQueuedItemId) || (isStreaming && !pendingQueuedItemId)}
            onClick={() => {
              if (pendingQueuedItemId) {
                void handleQueuedEdit();
                return;
              }
              setDraft(message.content);
              setEditing(true);
            }}
            className="flex h-6 w-6 items-center justify-center rounded-control text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            <Pencil size={12} />
          </button>
        </div>
      )}
    </motion.article>
  );
}

// Tool-timeline updates replace only the assistant message that owns the event.
// Memoizing the bubble lets every unchanged transcript message keep its DOM and
// store subscriptions instead of rerendering for every lifecycle event.
const MemoizedInteractiveChatTimelineBubble = memo(InteractiveChatTimelineBubble);

/** Convert a clipboard image file into a plain image attachment (base64 +
 *  dimensions + byte metadata for route-aware token accounting). */
async function attachClipboardImage(file: File, chatStore: ChatHistoryStoreHook): Promise<void> {
  const mimeType = file.type as "image/png" | "image/jpeg" | "image/webp";
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  const CHUNK = 0x8000;
  for (let index = 0; index < bytes.length; index += CHUNK) {
    binary += String.fromCharCode(...bytes.subarray(index, index + CHUNK));
  }
  const bitmap = await createImageBitmap(file);
  try {
    chatStore.getState().addImageAttachment({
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
  const [previewAttachment, setPreviewAttachment] = useState<SmartPasteAttachment | null>(null);
  return (
    <>
      <SentTextAttachmentChips attachments={attachments} onPreview={setPreviewAttachment} />
      {previewAttachment && <AttachmentPreview attachment={previewAttachment} onClose={() => setPreviewAttachment(null)} />}
    </>
  );
}



function SlashCommandPopup({ items, prefix, selectedIndex, onSelect }: {
  items: SlashPaletteItem[];
  prefix: "/" | "$";
  selectedIndex: number;
  onSelect: (item: SlashPaletteItem) => void;
}) {
  return (
    <div data-slash-command-popup className="mb-[-2px] max-h-[320px] w-full max-w-[988px] overflow-y-auto rounded-surface border border-[var(--glass-border)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_16px_38px_rgba(0,0,0,0.42)] backdrop-blur-[28px]" role="listbox" aria-label={prefix === "/" ? "Commands and skills" : "Skills"}>
      {(["Commands", "Skills"] as const).map((group) => {
        const grouped = items.filter((item) => item.group === group);
        if (!grouped.length) return null;
        return <div key={group} role="group" aria-label={group}>
          <div className="px-3 pb-1 pt-2 text-meta font-bold uppercase tracking-[0.12em] text-[var(--text-muted)]">{group}</div>
          {grouped.map((item) => {
            const index = items.indexOf(item);
            const unavailable = item.availability !== "ready";
            return <button key={item.key} type="button" data-extension-option={item.id} data-selected={index === selectedIndex} role="option" aria-selected={index === selectedIndex} aria-disabled={unavailable} disabled={unavailable} title={item.extension?.diagnostics.join("; ") || undefined} onMouseDown={(event) => { event.preventDefault(); onSelect(item); }} className={cn("flex w-full items-center gap-3 rounded-panel px-3 py-2 text-left transition disabled:cursor-not-allowed disabled:opacity-50", index === selectedIndex ? "bg-[rgba(var(--mode-accent-rgb),0.13)]" : "hover:bg-[rgba(var(--mode-accent-rgb),0.07)]")}>
              <span className="mono w-[170px] shrink-0 truncate text-body font-semibold text-[var(--mode-accent)]">{prefix}{item.name}{item.collision ? " · collision" : ""}</span>
              <span className="min-w-0 flex-1 truncate text-body font-semibold text-[var(--text-secondary)]">{item.description || item.argumentHint || "No description"}</span>
              <span className="shrink-0 text-meta text-[var(--text-muted)]">{item.source}{item.argumentHint ? ` · ${item.argumentHint}` : ""}{unavailable ? ` · ${item.availability}` : ""}</span>
            </button>;
          })}
        </div>;
      })}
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
      className="mb-[-2px] w-full max-w-[988px] rounded-surface border border-[var(--glass-border)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_16px_38px_rgba(0,0,0,0.42)] backdrop-blur-[28px]"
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
            "mono flex w-full items-center gap-2 rounded-panel px-3 py-2 text-left text-body font-semibold transition",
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

const MemoizedChatComposerControlRow = memo(function ChatComposerControlRow({
  fileInputRef,
  voiceInputRef,
  onAddFolder,
  onOpenModelCenter,
  mode,
  onModeChange,
  compact,
  incognito,
  toggleIncognito,
  noThink,
  noThinkTooltip,
  onNoThinkToggle,
  isSpeaking,
  stopVoice,
  isRecording,
  voiceBusy,
  lastTranscriptionEngine,
  isStreaming,
  canSend,
}: {
  fileInputRef: RefObject<HTMLInputElement | null>;
  voiceInputRef: MutableRefObject<() => void>;
  onAddFolder: (access: "read" | "write") => void;
  onOpenModelCenter?: () => void;
  mode: ChatMode;
  onModeChange?: (mode: ChatMode) => void;
  compact: boolean;
  incognito: boolean;
  toggleIncognito: () => boolean;
  noThink: boolean;
  noThinkTooltip: string;
  onNoThinkToggle: () => void;
  isSpeaking: boolean;
  stopVoice: () => Promise<void>;
  isRecording: boolean;
  voiceBusy: boolean;
  lastTranscriptionEngine?: string;
  isStreaming: boolean;
  canSend: boolean;
}) {
  const activeTheme = modeTheme[mode];
  const [addOpen, setAddOpen] = useState(false);
  const addMenuRef = useDismissableMenu<HTMLDivElement>(addOpen, () => setAddOpen(false));
  const openAttachment = (accept: string) => {
    setAddOpen(false);
    const input = fileInputRef.current;
    if (!input) return;
    input.accept = accept;
    input.click();
  };
  const navigateIntegrations = (integrationSection: ModelControlIntegrationSectionId) => {
    setAddOpen(false);
    onOpenModelCenter?.();
    window.requestAnimationFrame(() => window.dispatchEvent(new CustomEvent(MODEL_CONTROL_TAB_EVENT, {
      detail: { tab: "Integrations", integrationSection },
    })));
  };

  return (
    <div className="flex min-w-0 flex-nowrap items-center gap-1 overflow-visible">
      <div data-composer-cluster="attachments" className="flex shrink-0 items-center gap-1">
        <div ref={addMenuRef} className="relative">
          <button type="button" data-composer-add-toggle aria-label="Add context" aria-haspopup="menu" aria-expanded={addOpen}
            title="Add context" onClick={() => setAddOpen((open) => !open)}
            className="flex h-7 w-7 items-center justify-center rounded-full text-[var(--text-muted)] transition hover:bg-[rgba(231,229,224,0.1)] hover:text-[var(--text-primary)]">
            <Plus size={15} />
          </button>
          {addOpen && (
            <div role="menu" aria-label="Add context" data-composer-add-menu
              className="absolute bottom-[calc(100%+8px)] left-0 z-[70] w-[228px] rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(20,20,24,0.98)] p-1.5 shadow-[0_18px_44px_rgba(0,0,0,0.5)]">
              {([
                ["file", "Attach file", () => openAttachment("")],
                ["image", "Attach image", () => openAttachment("image/png,image/jpeg,image/webp")],
                ["folder-read", "Add read only folder/context", () => { setAddOpen(false); onAddFolder("read"); }],
                ["folder-write", "Add read/write folder/context", () => { setAddOpen(false); onAddFolder("write"); }],
                ["skills", "Browse skills", () => navigateIntegrations("extensions")],
                ["plugins", "Browse plugins", () => navigateIntegrations("extensions")],
                ["mcp", "Manage MCP servers", () => navigateIntegrations("mcp-servers")],
              ] as const).map(([id, label, action]) => (
                <button type="button" role="menuitem" key={id} data-composer-add-action={id}
                  onClick={action} disabled={!onOpenModelCenter && (id === "skills" || id === "plugins" || id === "mcp")}
                  className="w-full rounded-[var(--r-sm)] px-3 py-2 text-left text-meta text-[var(--text-secondary)] transition hover:bg-[rgba(255,255,255,0.06)] hover:text-[var(--text-primary)] disabled:opacity-40">
                  {label}
                </button>
              ))}
            </div>
          )}
        </div>
        <ComposerToggle
          icon={Ghost}
          title="Incognito"
          active={incognito}
          onClick={() => {
            const active = toggleIncognito();
            if (active) void useSessionUiStore.getState().triggerHint("incognito_enabled", "surface:incognito");
          }}
          dataKey="incognito"
        />
        <ComposerToggle
          icon={Brain}
          title={noThinkTooltip}
          active={noThink}
          onClick={onNoThinkToggle}
          dataKey="no-think"
        />
      </div>
      <div className="flex-1" />
      <div data-composer-cluster="actions" className="flex shrink-0 items-center gap-1">
        <ModePicker mode={mode} onModeChange={onModeChange} compact={compact} />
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
          onClick={() => voiceInputRef.current()}
          data-tts-mic-button="true"
          data-stt-recording={isRecording}
          data-stt-engine={lastTranscriptionEngine ?? "parakeet"}
          className={cn(
            (isRecording || voiceBusy) &&
              "text-[var(--mode-accent)] shadow-[0_0_12px_rgba(var(--mode-accent-rgb),0.35)]",
            isRecording && "animate-pulse",
          )}
        />
        {/* While a turn runs, the button's job depends on whether there is
            anything to send. With text, it queues that text and the turn keeps
            going; empty, it is still the stop control it has always been. The
            label has to say which, or the same icon would mean "add to this"
            and "abandon this" on consecutive keystrokes. */}
        <button
          type="submit"
          data-chat-send-button={!isStreaming || canSend}
          data-chat-stop-button={isStreaming && !canSend}
          disabled={!isStreaming && !canSend}
          title={isStreaming ? (canSend ? "Send — queues while the agent is working" : "Stop") : "Send"}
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
          {isStreaming && !canSend ? (
            <X size={14} strokeWidth={2.2} />
          ) : (
            <ArrowUp size={14} strokeWidth={2.2} />
          )}
        </button>
      </div>
    </div>
  );
});

const MemoizedChatComposerFooter = memo(function ChatComposerFooter({
  workspaceRoot,
  compact,
  contextOpen,
  onContextToggle,
  mainWorkspaceControls,
  mode,
}: {
  workspaceRoot: string | null;
  compact: boolean;
  contextOpen: boolean;
  onContextToggle?: () => void;
  mainWorkspaceControls: boolean;
  mode: ChatMode;
}) {
  // Chrome tiers by mode; authority does not. Permissions, Project and
  // Isolation render identically in every mode. Caveman reads changes as an
  // outcome in the Context panel instead of a pending/applied chip, and the
  // Sub-agent model row stays in the Model Center there.
  const policy = modeExperiencePolicy(mode);
  return (
    <div className="flex w-full min-w-0 items-start justify-between px-2">
      <div className="flex min-w-0 items-start gap-1">
        <PermissionsChip compact={compact} />
        <WorkspaceSetupControls
          root={workspaceRoot}
          compact={compact}
          mainWorkspaceControls={mainWorkspaceControls}
        />
        {policy.diffDetail !== "summary" && <DiffReviewChip detail={policy.diffDetail} />}
      </div>
      {/* Model, reasoning, context ring — and the optional sub-agent row.
          Keep this group aligned with the left workspace row so a lone model
          stays on the first line instead of centering between left-side rows.
          The sub-agent row is session state, not mode chrome: it shows in
          every mode whenever a sub-agent model is chosen, and the pill hides
          itself when none is. */}
      <div className="grid grid-cols-[auto_auto_auto] items-center justify-end gap-x-1 gap-y-0.5">
        <ModelPicker compact={compact} />
        <ReasoningPicker compact={compact} />
        <ContextRing active={contextOpen} onClick={onContextToggle} compact={compact} />
        <SubAgentModelPill compact={compact} />
      </div>
    </div>
  );
});


function ChatBubble({
  contentLeft = "calc(var(--app-nav-width, 244px) + var(--chat-reflow-left))",
  mode = "caveman",
  isEmptySession = false,
  contextOpen = false,
  onContextToggle,
  onModeChange,
  onOpenModelCenter,
  sessionAdapter,
}: {
  contentLeft?: string;
  mode?: ChatMode;
  isEmptySession?: boolean;
  contextOpen?: boolean;
  onContextToggle?: () => void;
  onModeChange?: (mode: ChatMode) => void;
  onOpenModelCenter?: () => void;
  sessionAdapter?: ChatSurfaceAdapter;
}) {
  const surfaceCodeMode = useCodeModeStoreForSurface();
  const chatStore = useChatHistoryStoreForSurface();
  const [isComposerFocused, setIsComposerFocused] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const [previewAttachment, setPreviewAttachment] = useState<SmartPasteAttachment | null>(null);
  // Composer message-history recall (shell-style ArrowUp/ArrowDown). null means
  // "not browsing history"; the stash holds the in-progress draft so ArrowDown
  // past the newest entry restores exactly what the user was typing.
  const [historyIndex, setHistoryIndex] = useState<number | null>(null);
  const historyStashRef = useRef<string>("");
  const composerRef = useRef<ChatComposerEditorHandle | null>(null);
  // Each pane still owns its Smart Paste state; the blocking dialog itself
  // enters the browser top layer over the entire multi-pane workspace.
  const handleSubmitRef = useRef<() => void>(() => undefined);
  const extensionSubmissionInFlightRef = useRef(false);
  const slashSubmissionInFlightRef = useRef(false);
  const slashSubmissionProgressRef = useRef<(ComposerSlashProgress & { draftKey: string; key: string }) | null>(null);
  const composerControlRowRef = useRef<HTMLDivElement | null>(null);
  const [composerControlLayout, setComposerControlLayout] = useState<ComposerControlLayoutMode>("full");
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const [issuePublishingSession, setIssuePublishingSession] = useState<string | null>(null);
  const chatSessionId = chatStore((state) => state.sessionId);
  useEffect(() => {
    const onDraftRestored = (event: Event) => {
      const detail = (event as CustomEvent<{ sessionId: string | null }>).detail;
      if (!chatSessionId || detail?.sessionId !== chatSessionId) return;
      window.requestAnimationFrame(() => composerRef.current?.focus());
    };
    window.addEventListener("code-dweller-focus-restored-draft", onDraftRestored);
    return () => window.removeEventListener("code-dweller-focus-restored-draft", onDraftRestored);
  }, [chatSessionId]);
  const runtimeSessionId = chatSessionId;
  const isStreaming = useSessionRuntimeStore((state) => {
    const runtime = runtimeSessionId ? state.bySession[runtimeSessionId] : undefined;
    return Boolean(runtime?.foregroundRequestId && runtime.status !== "idle");
  });
  const providerWaiting = useSessionRuntimeStore((state) =>
    Boolean(runtimeSessionId && state.bySession[runtimeSessionId]?.status === "waiting_provider")
  );
  const providerRecovery = useSessionRuntimeStore((state) =>
    runtimeSessionId ? state.bySession[runtimeSessionId]?.providerRecovery : undefined
  );
  const storeSendMessage = chatStore((state) => state.sendMessage);
  const storeStopActive = chatStore((state) => state.stopActive);
  const sendMessage = sessionAdapter?.sendMessage ?? storeSendMessage;
  const stopActive = sessionAdapter?.stopActive ?? storeStopActive;
  const createNewSession = createSessionInFocusedSurface;
  const insertAssistantNotice = chatStore((state) => state.insertAssistantNotice);
  const runCompact = chatStore((state) => state.runCompact);
  const setSessionGoal = chatStore((state) => state.setSessionGoal);
  const editSessionGoal = chatStore((state) => state.editSessionGoal);
  const setSessionGoalPaused = chatStore((state) => state.setSessionGoalPaused);
  const activeSessionGoal = chatStore((state) => state.sessionGoal);
  const sessionGoalTimer = chatStore((state) => state.sessionGoalTimer);
  const composerMessages = chatStore((state) => state.messages);
  // Sent user prompts, oldest → newest, for ArrowUp/ArrowDown recall. Notices
  // and empty turns never enter the history.
  const promptHistory = useMemo(
    () =>
      composerMessages
        .filter(
          (message) =>
            message.role === "user" &&
            typeof message.content === "string" &&
            message.content.trim().length > 0,
        )
        .map((message) => message.content),
    [composerMessages],
  );
  const sessionId = chatStore((state) => state.sessionId);
  const promptSuggestionsEnabled = usePreferencesStore((state) => state.preferences?.promptSuggestionsEnabled ?? true);
  const storedSuggestedPrompt = useComposerSuggestionStore((state) =>
    sessionId ? state.bySession[sessionId]?.text ?? null : null);
  const suggestedPrompt = promptSuggestionsEnabled ? storedSuggestedPrompt : null;
  const workspaceSelection = chatStore((state) => state.workspaceSelection);
  const agentName = usePreferencesStore((state) => state.preferences?.agentName?.trim() || "Main agent");
  const catalogRefresh = useSessionListRefreshToken();
  const [mentionAgents, setMentionAgents] = useState<MentionAgent[]>([]);

  useEffect(() => {
    const node = composerControlRowRef.current;
    if (!node || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => {
      setComposerControlLayout(modeForWidth(entry.contentRect.width));
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, []);
  const smartPasteAttachments = chatStore((state) => state.smartPasteAttachments);
  // Reserve the entire persistent composer stack, including the growing editor,
  // footer, goal strip and attachments. Transient popups remain overlays.
  // Measuring the live control wrapper also handles wrapping and animation.
  useLayoutEffect(() => {
    const controls = composerControlRowRef.current;
    const surface = controls?.closest<HTMLElement>("[data-chat-surface]");
    if (!controls || !surface) return;
    const updateClearance = () => {
      const attachments = controls.parentElement?.querySelector<HTMLElement>("[data-smart-paste-input-card-list]");
      const clearance = composerTimelineClearance(
        surface.getBoundingClientRect().bottom,
        controls.getBoundingClientRect().top,
        attachments?.getBoundingClientRect().top ?? null,
      );
      surface.style.setProperty("--chat-composer-timeline-bottom", `${clearance}px`);
    };
    updateClearance();
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(updateClearance) : null;
    observer?.observe(controls);
    observer?.observe(surface);
    const attachments = controls.parentElement?.querySelector<HTMLElement>("[data-smart-paste-input-card-list]");
    if (attachments) observer?.observe(attachments);
    window.addEventListener("resize", updateClearance);
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", updateClearance);
      surface.style.removeProperty("--chat-composer-timeline-bottom");
    };
  }, [activeSessionGoal, smartPasteAttachments.length]);
  const dismissSmartPasteAttachment = chatStore((state) => state.dismissSmartPasteAttachment);
  const addSmartPasteAttachment = chatStore((state) => state.addSmartPasteAttachment);
  const incognito = chatStore((state) => state.incognito);
  const toggleIncognito = chatStore((state) => state.toggleIncognito);
  const receiveSmartPaste = chatStore((state) => state.receiveSmartPaste);
  // COMPOSER-DRAFT-001: unsent composer text is per-session and persisted, so it
  // survives leaving the chat view (which unmounts this component), switching
  // sessions, and app restart. Declared after `sessionId` because the draft is
  // keyed by it.
  const draftKey = sessionId ?? newSessionDraftKeyForStore(chatStore);
  const draftEntry = useComposerDraftStore((state) => state.drafts[draftKey]);
  const draft = draftEntry?.text ?? "";
  const setDraftText = useComposerDraftStore((state) => state.setDraftText);
  const setStagedCommandNames = useComposerDraftStore((state) => state.setStagedCommandNames);
  const clearDraft = useComposerDraftStore((state) => state.clearDraft);
  const extensionSnapshot = useExtensionsStore((state) => state.snapshot);
  const extensionEntries = extensionSnapshot?.entries ?? EMPTY_EXTENSION_ENTRIES;
  const stagedInvocations = useExtensionsStore((state) => state.stagedByDraft[draftKey] ?? EMPTY_STAGED_EXTENSION_REFERENCES);
  const setStagedInvocations = useExtensionsStore((state) => state.setStaged);
  const clearStagedInvocations = useExtensionsStore((state) => state.clearStaged);
  const slashSkillCommands = useMemo(
    () => skillSlashCommandDefinitions(extensionEntries
      .filter((entry) => entry.kind === "skill")
      .map((entry) => ({
        id: entry.id,
        name: qualifiedExtensionName(entry),
        description: entry.description,
        origin: entry.origin === "plugin" ? "plugin" : entry.origin === "generated" ? "generated" : "user",
        validationError: !entry.valid || !entry.enabled ? (entry.diagnostics.join("; ") || "Skill is unavailable") : null,
      }))),
    [extensionEntries],
  );
  useEffect(() => {
    void useExtensionsStore.getState().start().catch(() => undefined);
  }, []);
  const setDraft = useCallback((text: string) => setDraftText(draftKey, text), [setDraftText, draftKey]);
  // The message-selection menu queues text in the correct session's draft.
  // This never submits the draft or changes another open chat's composer.
  useEffect(() => {
    const onAddToComposer = (event: Event) => {
      const detail = (event as CustomEvent<{ sessionId: string; text: string }>).detail;
      if (!detail || detail.sessionId !== sessionId || !detail.text?.trim()) return;
      const current = useComposerDraftStore.getState().drafts[draftKey]?.text ?? "";
      const next = current ? `${current}${current.endsWith("\n") ? "\n" : "\n\n"}${detail.text}` : detail.text;
      setDraft(next);
      setComposerCaret(next.length);
      composerRef.current?.setPlainText(next, { caret: next.length });
      composerRef.current?.focus();
    };
    window.addEventListener("code-dweller:add-to-composer", onAddToComposer);
    return () => window.removeEventListener("code-dweller:add-to-composer", onAddToComposer);
  }, [sessionId, draftKey, setDraft]);
  // Re-resolve saved chip names against the current catalog, in selection order.
  const stagedCommands = useMemo(
    () => (draftEntry?.commandNames ?? []).map((name) => resolveSlashCommand(name, slashSkillCommands))
      .filter((command): command is SlashCommandDefinition => command !== null),
    [draftEntry?.commandNames, slashSkillCommands],
  );
  const hasStagedCommands = stagedCommands.length > 0;
  const setStagedCommands = useCallback(
    (commands: SlashCommandDefinition[]) => setStagedCommandNames(draftKey, commands.map((command) => command.name)),
    [setStagedCommandNames, draftKey],
  );
  const validStagedInvocations = useMemo(
    () => stagedInvocations.filter((reference) =>
      draft.slice(reference.start, reference.end) === reference.tokenText),
    [draft, stagedInvocations],
  );
  // A failed send restores the composer, but the send itself may have created
  // the session (ensureSession), so the draft key captured at render time can be
  // stale by then. Restoring reads the live session so the text lands in the
  // session the user is actually looking at instead of the pre-send bucket.
  const restoreComposer = useCallback(
    (text: string, commands: SlashCommandDefinition[], invocations = validStagedInvocations) => {
      const liveKey = chatStore.getState().sessionId ?? newSessionDraftKeyForStore(chatStore);
      setDraftText(liveKey, text);
      setStagedCommandNames(liveKey, commands.map((command) => command.name));
      setStagedInvocations(liveKey, invocations);
      return liveKey;
    },
    [setDraftText, setStagedCommandNames, setStagedInvocations, validStagedInvocations, chatStore],
  );
  // Grow with the draft up to ~8 lines (14px body font · 1.45 leading), then
  const tts = useTts();
  const transcribeVoice = tts.transcribe;
  const lastTranscription = tts.lastTranscription;
  const isSpeaking = useTtsPlaybackStore((state) => state.isSpeaking);
  const stopVoice = useTtsPlaybackStore((state) => state.stop);
  const [voiceBusy, setVoiceBusy] = useState(false);
  const [isRecording, setIsRecording] = useState(false);
  const composerSuggestion = !isStreaming && draft.length === 0 && !hasStagedCommands &&
    validStagedInvocations.length === 0 && smartPasteAttachments.length === 0 &&
    !isRecording ? suggestedPrompt : null;
  const [micLevel, setMicLevel] = useState(0);
  const micCaptureRef = useRef<MicCapture | null>(null);
  const voiceInputRef = useRef<() => void>(() => undefined);
  const workspaceRoot = surfaceCodeMode((state) => state.workspaceRoot);
  const sessionWorkspaceRoot = chatStore((state) => state.workspaceRoot);
  const loadWorkspace = surfaceCodeMode((state) => state.loadWorkspace);
  const ownerSessionId = chatStore((state) => uiModelActionSessionId(state));
  const noThink = useSessionUiStore((state) => sessionUiSnapshotForSession(state, ownerSessionId).noThink);
  const toggleNoThinkForSession = useSessionUiStore((state) => state.toggleNoThinkForSession);
  const toggleNoThink = useCallback(
    () => toggleNoThinkForSession(ownerSessionId),
    [toggleNoThinkForSession, ownerSessionId],
  );
  // Reasoning suppression is presentation only: it hides this session's
  // reasoning blocks from the chat and leaves narration and tool calls in
  // place. It never changes what the model does — the reasoning level is the
  // reasoning picker's job — so it needs no model and works on every route.
  const noThinkTooltip = noThink
    ? "Reasoning hidden in chat — click to show it"
    : "Hide reasoning in chat";
  const handleNoThinkToggle = toggleNoThink;
  const composerStyle = {
    borderColor: `rgba(var(--mode-accent-rgb), ${isComposerFocused ? 0.56 : 0.3})`,
    boxShadow: isComposerFocused
      ? `0 12px 48px rgba(0,0,0,0.5), 0 0 0 1px rgba(var(--mode-accent-rgb),0.18), 0 0 28px rgba(var(--mode-accent-rgb),0.16)`
      : "0 12px 48px rgba(0,0,0,0.5)",
  } as CSSProperties;
  const hasSendableContent = draft.trim().length > 0 || smartPasteAttachments.length > 0 || hasStagedCommands;
  const workspaceReady = Boolean(sessionAdapter) || incognito || workspaceSelection !== "unselected";
  const canSend = hasSendableContent && workspaceReady;
  const [composerCaret, setComposerCaret] = useState(0);
  const [composerSelectionCollapsed, setComposerSelectionCollapsed] = useState(true);
  const activeSlashToken = useMemo(
    () => extractActiveSlashToken(draft, composerCaret),
    [composerCaret, draft],
  );
  const slashPrefix = activeSlashToken?.query ?? "";
  const activeSkillToken = useMemo(
    () => extractActiveInvocationToken(draft, composerCaret, "$"),
    [composerCaret, draft],
  );
  const [pickerDismissed, setPickerDismissed] = useState(false);
  const slashOpen = activeSlashToken?.followsWhitespace === true && !pickerDismissed;
  const slashMatches = slashOpen ? buildSlashPalette(slashPrefix, extensionEntries) : [];
  const skillOpen = activeSkillToken?.followsWhitespace === true && !pickerDismissed;
  const skillMatches = skillOpen
    ? buildSlashPalette(activeSkillToken.query, extensionEntries).filter((item) => item.group === "Skills")
    : [];
  const [slashSelectedIndex, setSlashSelectedIndex] = useState(0);
  const [skillSelectedIndex, setSkillSelectedIndex] = useState(0);
  const workspaceTree = surfaceCodeMode((state) => state.tree);
  const addSmartPasteAttachmentAction = chatStore((state) => state.addSmartPasteAttachment);
  // Trailing "@query" at the caret opens the workspace-file picker. Only the
  // tail of the draft is matched (no mid-string cursor tracking) — a
  // deliberate simplification that still covers the common "type @ then
  // pick" flow the composer supports.
  const atMentionMatch = /(^|\s)@([^\s@]*)$/.exec(draft);
  const atQuery = atMentionMatch?.[2] ?? "";
  const agentMention = !sessionAdapter && composerSelectionCollapsed
    ? activeAgentMention(draft, composerCaret, mentionAgents, agentName) : null;
  const atMatches = atMentionMatch && !agentMention
    ? (workspaceTree?.files ?? [])
        .filter((file) => file.path.toLowerCase().includes(atQuery.toLowerCase()))
        .slice(0, 8)
    : [];
  const [atSelectedIndex, setAtSelectedIndex] = useState(0);
  const agentQueryOpen = /(^|\s)@[^\r\n@]*$/.test(draft.slice(0, composerCaret));
  useEffect(() => {
    if (sessionAdapter) return;
    let cancelled = false;
    void listSessionCatalog().then((sessions) => {
      if (!cancelled) setMentionAgents(sessions
        .filter((session) => !session.run && session.sessionId !== sessionId
          && (session.mainAgentOrdinal ?? 0) > 0 && session.mainAgentDisplayName)
        .map((session) => ({ sessionId: session.sessionId, displayName: session.mainAgentDisplayName! })));
    }).catch(() => { if (!cancelled) setMentionAgents([]); });
    return () => { cancelled = true; };
  }, [sessionId, sessionAdapter, catalogRefresh, isComposerFocused, agentQueryOpen]);

  useEffect(() => {
    if (!sessionId) return;
    // Composer file mentions need a session snapshot even when the code
    // surfaces are closed, but they do not need a recursive filesystem watch.
    const current = surfaceCodeMode.getState();
    if (sameWorkspacePath(current.workspaceRoot, sessionWorkspaceRoot) && (!sessionWorkspaceRoot || current.tree)) return;
    void loadWorkspace(sessionWorkspaceRoot).catch(() => undefined);
  }, [loadWorkspace, sessionId, sessionWorkspaceRoot, surfaceCodeMode]);

  useEffect(() => {
    setSlashSelectedIndex(0);
  }, [slashPrefix]);
  useEffect(() => {
    setSkillSelectedIndex(0);
  }, [activeSkillToken?.query]);

  useEffect(() => {
    setAtSelectedIndex(0);
  }, [atQuery]);

  const attachWorkspaceFile = async (path: string) => {
    const file = await codeModeReadWorkspaceFile(path, sessionId);
    await addSmartPasteAttachmentAction(file.content, path.split("/").pop() || path);
  };

  const selectAtMention = (path: string) => {
    if (atMentionMatch) {
      const matchStart = atMentionMatch.index + atMentionMatch[1].length;
      const result = replaceStagedExtensionRange(
        draft,
        validStagedInvocations,
        matchStart,
        atMentionMatch.index + atMentionMatch[0].length,
        "",
      );
      setStagedInvocations(draftKey, result.invocations);
      setDraft(result.text);
    }
    void attachWorkspaceFile(path).catch((error: unknown) =>
      setSendError(describeError(error)),
    );
  };

  const selectAgentMention = () => {
    if (!agentMention?.target) return;
    const token = `@${agentMention.target.displayName}`;
    const result = replaceStagedExtensionRange(
      draft,
      validStagedInvocations,
      agentMention.start,
      agentMention.end,
      `${token} `,
    );
    setStagedInvocations(draftKey, result.invocations);
    setDraft(result.text);
    setComposerCaret(result.caret);
    composerRef.current?.setPlainText(result.text, { caret: result.caret });
    composerRef.current?.focus();
  };

  const slashContext: SlashCommandContext = {
    transport: "desktop",
    sessionId,
    operatorId: "desktop-user",
    bridgeAuthorized: true,
    startNewSession: async () => {
      assertCanCreateOrdinarySessionFromSurface(sessionAdapter?.kind ?? null);
      await createNewSession(workspaceRootForNewSession(undefined));
    },
    openModelCenter: () => onOpenModelCenter?.(),
    connectBridgeSession: async (bridge) => {
      if (chatStore.getState().incognito) throw new Error("Save this conversation before connecting a messaging bridge.");
      const owner = await chatStore.getState().ensureSession();
      await messagingBindSession(bridge, owner);
      await useMessagingStore.getState().refresh({ force: true });
    },
    openIssueComposer: async () => {
      const owner = await chatStore.getState().ensureSession();
      setIssuePublishingSession(owner);
    },
    interrupt: (replacementText?: string) =>
      replacementText
        ? (sessionAdapter?.steerActive(replacementText) ?? chatStore.getState().interruptActive(replacementText))
        : stopActive(),
    stopSession: async (target) => {
      if (!sessionId) throw new Error("Select a session to stop.");
      return sessionExecutionStop(sessionId, target);
    },
    resumeSession: async (target) => {
      if (!sessionId) throw new Error("Select a session to resume.");
      return sessionExecutionResume(sessionId, target);
    },
    listResumeTargets: async () => {
      if (!sessionId) return [];
      return (await listAgentRuns(sessionId)).map(({ sessionId: id, run }) => ({ id, name: run.displayName }));
    },
    steer: (text: string) => sessionAdapter?.steerActive(text) ?? chatStore.getState().steerActive(text),
    // Slash command output is command output, not a status blip — always the
    // left-aligned markdown panel, never the centered chip.
    insertAssistantMessage: (content: string) => insertAssistantNotice(content, { variant: "panel" }),
    runCompact,
    getSessionGoal: () => chatStore.getState().sessionGoal,
    setSessionGoal,
    listSkills: async (): Promise<SlashSkillEntry[]> => {
      const snapshot = useExtensionsStore.getState().snapshot ?? await useExtensionsStore.getState().refresh();
      return snapshot.entries.filter((entry) => entry.kind === "skill").map((entry) => ({
        id: entry.id,
        name: qualifiedExtensionName(entry),
        description: entry.description,
        origin: entry.origin === "plugin" ? "plugin" : entry.origin === "generated" ? "generated" : "user",
        validationError: !entry.valid || !entry.enabled ? (entry.diagnostics.join("; ") || "Skill is unavailable") : null,
        digest: entry.digest,
        registryRevision: entry.registryRevision,
      }));
    },
    sendSkill: async (skill, args, visible) => {
      if (sessionAdapter?.sendSkillMessage) await sessionAdapter.sendSkillMessage(skill, args, visible);
      else await chatStore.getState().sendSkillMessage(skill, args, visible);
    },
    invokeSkill: async (skill, args, visible) => {
      const store = useExtensionsStore.getState();
      const snapshot = store.snapshot ?? await store.refresh();
      const entry = snapshot.entries.find((candidate) => candidate.id === skill.id && candidate.kind === "skill");
      if (!entry) throw new Error(`Skill ${skill.id} is no longer in the extension registry.`);
      const invocationId = crypto.randomUUID();
      const reference: StagedExtensionReference = {
        id: entry.id,
        kind: "skill",
        namespace: entry.namespace,
        name: qualifiedExtensionName(entry),
        tokenText: `$${qualifiedExtensionName(entry)}`,
        digest: entry.digest,
        registryRevision: entry.registryRevision,
        invocationId,
        start: 0,
        end: 0,
      };
      const ownerSessionId = chatStore.getState().sessionId ?? await chatStore.getState().ensureSession();
      const invoked = await useExtensionsStore.getState().invokeSkill(reference, args, ownerSessionId);
      const prompt = args.trim() || `Apply the "${reference.name}" skill.`;
      const contexts = [{
        id: invoked.id,
        kind: "skill" as const,
        name: reference.name,
        digest: invoked.digest,
        content: invoked.content,
        invocationId,
      }];
      const modelContent = buildExtensionModelContent(prompt, contexts);
      const visibleContent = visible?.trim() || prompt;
      if (sessionAdapter) {
        await sendMessage(visibleContent, { modelContent });
      } else {
        await chatStore.getState().sendMessage(visibleContent, { modelContent });
      }
      useExtensionsStore.getState().forgetInvocation(invocationId);
    },
    createLoop: async ({
      intervalCount,
      intervalUnit,
      prompt,
    }: {
      intervalCount: number;
      intervalUnit: "minutes" | "hours" | "days";
      prompt: string;
    }) => {
      if (!sessionId) return { ok: false, reason: "No owning session." };
      const result = await sessionLoopCreate({
        sessionId,
        prompt,
        intervalCount,
        intervalUnit,
      });
      return { ok: result.ok, reason: result.reason };
    },
    listLoops: async (): Promise<SlashLoopEntry[]> => {
      if (!sessionId) return [];
      return (await sessionLoopList(sessionId)).map((loop) => ({
          id: loop.id,
          title: loop.prompt,
          taskDescription: loop.prompt,
          intervalCount: loop.intervalCount,
          intervalUnit: loop.intervalUnit,
          enabled: loop.enabled,
          nextRunAt: loop.nextRunAt,
        }));
    },
    stopLoop: async (target: string) => {
      if (!sessionId) return { ok: false, reason: "No owning session." };
      const loops = await sessionLoopList(sessionId);
      const index = Number.parseInt(target, 10);
      const match =
        Number.isFinite(index) && index >= 1 && index <= loops.length
          ? loops[index - 1]
          : loops.find((pulse) => pulse.id === target);
      if (!match) return { ok: false, reason: "no matching loop" };
      const result = await sessionLoopStop(sessionId, match.id);
      return { ok: result.ok, reason: result.reason };
    },
    armPlanFirst: () => chatStore.getState().armPlanFirst(),
    getPlanArtifact: () => {
      // This adapter belongs to one surface, so it reports that session's plan.
      const current = planProjectionForSession(
        usePlanArtifactStore.getState(),
        chatStore.getState().sessionId,
      ).current;
      return current ? { planId: current.planId, status: current.status } : null;
    },
    respondToPlan: async (decision, note) => {
      const store = usePlanArtifactStore.getState();
      // The adapter belongs to one surface, so a plan decision resolves that
      // surface's plan rather than whichever plan was last displayed.
      const planOwner = chatStore.getState().sessionId;
      if (decision === "accept") return store.accept(planOwner);
      if (decision === "reject") return store.reject(planOwner, note ?? "");
      return store.cancel(planOwner);
    },
    getPendingPermissions: async () => {
      const activeSession = chatStore.getState().sessionId;
      await usePermissionStore.getState().initialize(activeSession).catch(() => undefined);
      return permissionRequestsForSession(usePermissionStore.getState(), activeSession);
    },
    respondToPermission: async (requestId, decision, context) => {
      await usePermissionStore.getState().respond(requestId, decision, context);
    },
    getPermissionMode: async () => {
      const store = useAutonomousModeStore.getState();
      const owner = uiModelActionSessionId(chatStore.getState());
      if (!store.loadedSessions[owner ?? " unscoped"]) await store.load(owner);
      return deriveMode(
        autonomousSnapshotForSession(useAutonomousModeStore.getState(), owner),
      );
    },
    setPermissionMode: async (permissionMode) => {
      const store = useAutonomousModeStore.getState();
      const owner = uiModelActionSessionId(chatStore.getState());
      if (permissionMode === "fafo") {
        await store.setFafo(true, owner);
      } else {
        await store.setMode(permissionMode, owner);
      }
    },
    getInteractionMode: () => chatStore.getState().interactionMode,
    setInteractionMode: async (interactionMode) => {
      await chatStore.getState().setInteractionMode(interactionMode);
    },
    getAgentName: () => usePreferencesStore.getState().preferences?.agentName?.trim() || "The agent",
    emitRuntimeEvent: slashRecordRuntimeEvent,
  };

  const dispatchDraftSlashCommand = async (submission: ReturnType<typeof composerSlashSubmission>) => {
    if (slashSubmissionInFlightRef.current) return;
    slashSubmissionInFlightRef.current = true;
    const restoreDraft = draft;
    const restoreCommands = stagedCommands;
    const restoreInvocations = validStagedInvocations;
    const key = JSON.stringify([submission.visibleMessage, submission.commands.map(({ input }) => input)]);
    const previous = slashSubmissionProgressRef.current;
    const progress = previous?.draftKey === draftKey && previous.key === key
      ? previous : { draftKey, key, next: 0, forwarded: [] as string[] };
    const restore = () => {
      const liveKey = restoreComposer(restoreDraft, restoreCommands, restoreInvocations);
      // An exact retry can deliver the message without rerunning completed commands.
      slashSubmissionProgressRef.current = progress.next > 0 ? { ...progress, draftKey: liveKey } : null;
    };
    clearDraft(draftKey);
    clearStagedInvocations(draftKey);
    setHistoryIndex(null);
    try {
      const completed = await dispatchComposerSlashSubmission(
        submission,
        slashContext,
        progress,
        async (content, modelContent) => {
          const options = modelContent === undefined ? undefined : { modelContent };
          if (isStreaming) {
            const queued = await chatStore.getState().queueInput(content, options);
            if (!queued) throw new Error("The message could not be queued.");
          } else {
            await sendMessage(content, options);
          }
        },
        smartPasteAttachments.length > 0,
      );
      if (!completed) {
        restore();
        return;
      }
      slashSubmissionProgressRef.current = null;
    } catch (error) {
      restore();
      setSendError(describeError(error));
    } finally {
      slashSubmissionInFlightRef.current = false;
    }
  };

  // SLASH-STAGE-001 / SLASH-CHIP-001: selecting a slash entry (mouse click or
  // Enter/Tab in the popup) stages the command as an atomic chip; only
  // submitting the composer dispatches it. Selection prepares the action,
  // Send commits it — the same contract as picking an MCP server or attachment.
  // Split the draft into plain runs and command tokens so the mirror can box
  // the commands. Only tokens that resolve to a real command are boxed — an
  // unknown `/word` is prose and stays prose.
  const slashStageText = (command: SlashCommandDefinition) =>
    command.fillInput ?? `/${command.name}${command.metadata.argumentShape === "none" ? "" : " "}`;

  const slashChipToken = (command: SlashCommandDefinition) => slashStageText(command).trim();

  const slashDraftHasArgs = () => /^\/\S+\s+\S/.test(draft.trim());

  const stageSlashCommand = (command: SlashCommandDefinition) => {
    const caret = composerRef.current?.getCaretOffset() ?? composerCaret;
    const activeToken = extractActiveSlashToken(draft, caret);
    if (activeToken && activeToken.tokenStart > 0) {
      const replacement = replaceStagedExtensionRange(
        draft,
        validStagedInvocations,
        activeToken.tokenStart,
        activeToken.tokenEnd,
        slashStageText(command),
      );
      setStagedInvocations(draftKey, replacement.invocations);
      setDraft(replacement.text);
      setComposerCaret(replacement.caret);
      composerRef.current?.setPlainText(replacement.text, { caret: replacement.caret });
      composerRef.current?.focus();
      setPickerDismissed(false);
      return;
    }
    // The command becomes the chip; args the user already typed survive as the
    // free-text draft.
    const firstSlash = /^\s*\/\S*\s*/.exec(draft)?.[0] ?? "";
    const replacement = replaceStagedExtensionRange(draft, validStagedInvocations, 0, firstSlash.length, "");
    const args = replacement.text;
    setStagedCommands([...stagedCommands, command]);
    setStagedInvocations(draftKey, replacement.invocations);
    setDraft(args);
    setComposerCaret(args.length);
    composerRef.current?.setPlainText(args, { caret: args.length });
    composerRef.current?.focus();
    setPickerDismissed(false);
  };

  const stageExtensionEntry = (entry: ExtensionEntry, activeToken: ReturnType<typeof extractActiveInvocationToken>) => {
    const caret = composerRef.current?.getCaretOffset() ?? composerCaret;
    const name = qualifiedExtensionName(entry);
    const visibleName = displayExtensionName(entry, extensionEntries);
    const selected: Omit<StagedExtensionReference, "start" | "end"> = {
      id: entry.id,
      kind: entry.kind,
      namespace: entry.namespace,
      name,
      tokenText: entry.kind === "skill" ? `$${visibleName}` : `/${name}`,
      digest: entry.digest,
      registryRevision: entry.registryRevision,
      invocationId: crypto.randomUUID(),
    };
    const result = insertStagedExtensionToken(
      draft,
      validStagedInvocations,
      activeToken?.tokenStart ?? caret,
      activeToken?.tokenEnd ?? caret,
      selected,
    );
    setStagedInvocations(draftKey, result.invocations);
    setDraft(result.text);
    setComposerCaret(result.caret);
    composerRef.current?.setPlainText(result.text, { caret: result.caret });
    composerRef.current?.focus();
    setPickerDismissed(false);
  };

  const selectSlashPaletteItem = (item: (typeof slashMatches)[number]) => {
    if (item.availability !== "ready") return;
    if (item.builtin) stageSlashCommand(item.builtin);
    else if (item.extension) stageExtensionEntry(item.extension, activeSlashToken);
  };

  const selectSkillPaletteItem = (item: (typeof skillMatches)[number]) => {
    if (item.availability === "ready" && item.extension) {
      stageExtensionEntry(item.extension, activeSkillToken);
    }
  };

  const prepareExtensionSubmission = async (): Promise<{
    modelContent: string;
    invocationIds: string[];
  }> => {
    const references = validStagedInvocations;
    let content = draft;
    for (const reference of [...references].sort((left, right) => right.start - left.start)) {
      content = `${content.slice(0, reference.start)}${content.slice(reference.end)}`;
    }
    content = content.trim();
    const contexts: ExtensionContextPayload[] = [];
    const commandReferences = references.filter((reference) => reference.kind === "command");
    const selectedSkills = references.filter((reference) => reference.kind === "skill");
    const dependencies = new Map<string, StagedExtensionReference>();

    for (const reference of commandReferences) {
      const expansion = await useExtensionsStore.getState().expandCommand(reference, content);
      contexts.push({
        id: reference.id,
        kind: "command",
        name: reference.name,
        digest: reference.digest,
        content: expansion.expanded,
        invocationId: reference.invocationId,
      });
      const snapshot = useExtensionsStore.getState().snapshot ?? await useExtensionsStore.getState().refresh();
      for (const id of expansion.skills) {
        if (selectedSkills.some((skill) => skill.id === id) || dependencies.has(id)) continue;
        const entry = snapshot.entries.find((candidate) => candidate.id === id && candidate.kind === "skill");
        if (!entry) throw new Error(`Command ${reference.name} requires unavailable skill ${id}.`);
        const name = qualifiedExtensionName(entry);
        dependencies.set(id, {
          id: entry.id,
          kind: "skill",
          namespace: entry.namespace,
          name,
          tokenText: `$${name}`,
          digest: entry.digest,
          registryRevision: entry.registryRevision,
          invocationId: `${reference.invocationId ?? "command"}:dependency:${entry.id}`,
          start: 0,
          end: 0,
        });
      }
    }

    const skillReferences = [...selectedSkills, ...dependencies.values()];
    const invocationIds = skillReferences.flatMap((reference) => reference.invocationId ? [reference.invocationId] : []);
    if (skillReferences.length > 0) {
      const sessionId = chatStore.getState().sessionId ?? await chatStore.getState().ensureSession();
      for (const reference of skillReferences) {
        const result = await useExtensionsStore.getState().invokeSkill(reference, content, sessionId);
        contexts.push({
          id: result.id,
          kind: "skill",
          name: reference.name,
          digest: result.digest,
          content: result.content,
          invocationId: reference.invocationId,
        });
      }
    }
    return { modelContent: buildExtensionModelContent(content, contexts), invocationIds };
  };


  const handleSubmit = async (event?: FormEvent) => {
    event?.preventDefault();
    if (slashSubmissionInFlightRef.current) return;
    setSendError(null);
    const submission = composerSlashSubmission(draft, stagedCommands.map((definition) => ({
      definition,
      token: slashChipToken(definition),
    })), slashSkillCommands);
    const outgoing = submission.visibleMessage;
    const hasSlashCommands = submission.commands.length > 0;
    if (stagedInvocations.length !== validStagedInvocations.length) {
      setSendError("A staged extension token no longer matches this draft. Remove it and select the extension again.");
      return;
    }
    // The store refuses a new Main message until Project or Just Chatting is
    // selected. Reject it *before* the composer clears its draft: restoring in
    // the catch path races Lexical's controlled-value reconciliation and can
    // leave the editor empty even though the send never happened. Host slash
    // commands can still run before a workspace is chosen.
    if (
      !sessionAdapter &&
      !chatStore.getState().incognito &&
      chatStore.getState().workspaceSelection === "unselected" &&
      (validStagedInvocations.length > 0 || !hasSlashCommands || Boolean(submission.message) || smartPasteAttachments.length > 0)
    ) {
      setSendError("Choose a project or Just Chatting before starting this session.");
      return;
    }
    if (validStagedInvocations.length > 0) {
      if (hasSlashCommands) {
        setSendError("Send built-in slash commands separately from selected extensions.");
        return;
      }
      if (extensionSubmissionInFlightRef.current) return;
      extensionSubmissionInFlightRef.current = true;
      const restoreDraft = draft;
      const restoreCommands = stagedCommands;
      const restoreInvocations = validStagedInvocations;
      try {
        const prepared = await prepareExtensionSubmission();
        if (isStreaming) {
          const queued = await chatStore.getState().queueInput(outgoing, { modelContent: prepared.modelContent });
          if (!queued) throw new Error("The extension message could not be queued.");
        } else {
          await sendMessage(outgoing, { modelContent: prepared.modelContent });
        }
        clearDraft(draftKey);
        clearStagedInvocations(draftKey);
        setHistoryIndex(null);
        composerRef.current?.setPlainText("", { caret: 0 });
        for (const invocationId of prepared.invocationIds) {
          useExtensionsStore.getState().forgetInvocation(invocationId);
        }
      } catch (error) {
        restoreComposer(restoreDraft, restoreCommands, restoreInvocations);
        setSendError(describeError(error));
      } finally {
        extensionSubmissionInFlightRef.current = false;
      }
      return;
    }
    const runsWhileBusy = hasStagedCommands || submission.commands.some(({ definition }) => definition.metadata.argumentShape === "none") ||
      /^\/(?:stop|resume|goal)(?:\s|$)/i.test(outgoing) || /^\/(?:interrupt|steer)\s+\S/.test(outgoing);
    if (hasSlashCommands && (!isStreaming || runsWhileBusy)) {
      await dispatchDraftSlashCommand(submission);
      return;
    }
    slashSubmissionProgressRef.current = null;
    if (isStreaming) {
      // Submitting while busy PARKS the message; it does not stop the turn.
      //
      // This used to call `stopActive()`, so adding a note to running work
      // destroyed that work — the single most surprising thing the composer
      // did. Sending and stopping are different intents and now have different
      // gestures: send parks the Human message durably. If the live turn reaches
      // a PostToolBatch boundary it may absorb that exact message and continue;
      // otherwise it stays unread and becomes the next conversation turn.
      // Stopping is still one click on an empty composer. An explicit interrupt
      // lives on the parked message itself for immediate preemption.
      if (!outgoing && smartPasteAttachments.length === 0) {
        await stopActive();
        return;
      }
      const queued = await chatStore.getState().queueInput(outgoing);
      if (queued) {
        clearDraft(draftKey);
        clearStagedInvocations(draftKey);
        setHistoryIndex(null);
        composerRef.current?.setPlainText("", { caret: 0 });
      }
      return;
    }
    if (!outgoing && smartPasteAttachments.length === 0) return;
    const restoreDraft = draft;
    const restoreCommands = stagedCommands;
    const restoreInvocations = validStagedInvocations;
    clearDraft(draftKey);
    clearStagedInvocations(draftKey);
    setHistoryIndex(null);
    try {
      await sendMessage(outgoing);
    } catch (error) {
      restoreComposer(restoreDraft, restoreCommands, restoreInvocations);
      setSendError(describeError(error));
    }
  };

  handleSubmitRef.current = () => { void handleSubmit(); };

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    // Any key other than the history arrows means the user is editing again —
    // stop tracking a history position so the next ArrowUp starts from newest.
    if (historyIndex !== null && event.key !== "ArrowUp" && event.key !== "ArrowDown") {
      setHistoryIndex(null);
    }
    // SLASH-CHIP-001: the chip deletes as a unit — Backspace at the very start
    // of the draft removes the whole staged command, never a letter of it.
    if (
      hasStagedCommands &&
      event.key === "Backspace" &&
      composerCaret === 0 &&
      composerSelectionCollapsed
    ) {
      event.preventDefault();
      setStagedCommands(stagedCommands.slice(0, -1));
      return;
    }
    if (agentMention?.target && event.key === "Tab" && !event.shiftKey) {
      event.preventDefault();
      selectAgentMention();
      return;
    }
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
    if (skillMatches.length > 0) {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        setSkillSelectedIndex((index) => (index + 1) % skillMatches.length);
        return;
      }
      if (event.key === "ArrowUp") {
        event.preventDefault();
        setSkillSelectedIndex((index) => (index - 1 + skillMatches.length) % skillMatches.length);
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        setPickerDismissed(true);
        return;
      }
      if (event.key === "Tab" || (event.key === "Enter" && !event.shiftKey)) {
        event.preventDefault();
        const item = skillMatches[skillSelectedIndex] ?? skillMatches[0];
        selectSkillPaletteItem(item);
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
        setPickerDismissed(true);
        return;
      }
      if (event.key === "Tab") {
        event.preventDefault();
        selectSlashPaletteItem(slashMatches[slashSelectedIndex] ?? slashMatches[0]);
        return;
      }
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        const item = slashMatches[slashSelectedIndex] ?? slashMatches[0];
        // SLASH-STAGE-001: Enter completes the highlighted command into the
        // composer; once the draft already carries the full command (or the
        // user typed args), Enter submits it through the normal send path.
        if (!hasStagedCommands && item.builtin && (slashDraftHasArgs() || draft.trim() === slashStageText(item.builtin).trim())) {
          void handleSubmit();
          return;
        }
        selectSlashPaletteItem(item);
        return;
      }
    }
    // Tab or Right Arrow temporarily copies the ghost suggestion into the
    // editable draft; it does NOT dismiss the stored suggestion. If the user
    // deletes the accepted draft, the same muted suggestion must reappear.
    // Sending a user turn or explicitly dismissing the suggestion retires it.
    // Slash/skill/mention pickers take precedence; modified arrows and browser
    // navigation shortcuts retain their normal behavior.
    if (composerSuggestion &&
        (event.key === "Tab" || event.key === "ArrowRight") &&
        !event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey) {
      event.preventDefault();
      setDraft(composerSuggestion);
      setComposerCaret(composerSuggestion.length);
      composerRef.current?.setPlainText(composerSuggestion, { caret: composerSuggestion.length });
      composerRef.current?.focus();
      return;
    }
    if (composerSuggestion && event.key === "Escape") {
      event.preventDefault();
      if (sessionId) useComposerSuggestionStore.getState().dismiss(sessionId);
      return;
    }
    // Composer history recall: with no popup open and no staged chip, ArrowUp
    // at the very start of the draft walks back through previously sent prompts;
    // ArrowDown walks forward, and past the newest entry restores the draft that
    // was in progress when history browsing began.
    if (!hasStagedCommands && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      const atStart = composerCaret === 0 && composerSelectionCollapsed;
      const atEnd = composerCaret === draft.length && composerSelectionCollapsed;
      const applyRecall = (text: string) => {
        clearStagedInvocations(draftKey);
        setDraft(text);
        setComposerCaret(text.length);
        composerRef.current?.setPlainText(text, { caret: text.length });
        composerRef.current?.focus();
      };
      if (event.key === "ArrowUp" && promptHistory.length > 0 && (historyIndex !== null || atStart)) {
        event.preventDefault();
        if (historyIndex === null) historyStashRef.current = draft;
        const nextIndex = historyIndex === null ? promptHistory.length - 1 : Math.max(0, historyIndex - 1);
        setHistoryIndex(nextIndex);
        applyRecall(promptHistory[nextIndex]);
        return;
      }
      if (event.key === "ArrowDown" && historyIndex !== null && atEnd) {
        event.preventDefault();
        const nextIndex = historyIndex + 1;
        if (nextIndex >= promptHistory.length) {
          setHistoryIndex(null);
          applyRecall(historyStashRef.current);
        } else {
          setHistoryIndex(nextIndex);
          applyRecall(promptHistory[nextIndex]);
        }
        return;
      }
    }
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void handleSubmit();
    }
  };

  const insertDraftText = (text: string) => {
    const caret = composerRef.current?.getCaretOffset() ?? composerCaret;
    const result = replaceStagedExtensionRange(draft, validStagedInvocations, caret, caret, text);
    setStagedInvocations(draftKey, result.invocations);
    setDraft(result.text);
    setComposerCaret(result.caret);
    composerRef.current?.setPlainText(result.text, { caret: result.caret });
    composerRef.current?.focus();
  };

  const handlePaste = (event: globalThis.ClipboardEvent) => {
    const clipboardData = event.clipboardData;
    if (!clipboardData) return false;
    const imageItem = Array.from(clipboardData.items).find((item) =>
      item.type === "image/png" || item.type === "image/jpeg" || item.type === "image/webp");
    const imageFile = imageItem?.getAsFile();
    if (imageFile) {
      event.preventDefault();
      void attachClipboardImage(imageFile, chatStore).catch((error: unknown) =>
        setSendError(describeError(error)),
      );
      return true;
    }
    const text = clipboardData.getData("text/plain");
    if (text && receiveSmartPaste(text, "native")) {
      event.preventDefault();
      return true;
    }
    return false;
  };

  const handleComposerDrop = (event: DragEvent<HTMLDivElement>) => {
    const path = event.dataTransfer.getData("application/x-code-dweller-workspace-file");
    if (!path) return;
    event.preventDefault();
    void attachWorkspaceFile(path).catch((error: unknown) =>
      setSendError(describeError(error)),
    );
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
          if (validStagedInvocations.length > 0 || hasStagedCommands || findEmbeddedSlashCommands(draft, slashSkillCommands).length > 0) {
            const separator = draft.length > 0 && !/\s$/.test(draft) ? " " : "";
            const updated = replaceStagedExtensionRange(
              draft,
              validStagedInvocations,
              draft.length,
              draft.length,
              `${separator}${transcript}`,
            );
            setStagedInvocations(draftKey, updated.invocations);
            setDraft(updated.text);
            setComposerCaret(updated.caret);
            composerRef.current?.setPlainText(updated.text, { caret: updated.caret });
            window.requestAnimationFrame(() => handleSubmitRef.current());
            return;
          }
          setDraft("");
          try {
            await sendMessage(merged);
          } catch (error) {
            restoreComposer(merged, []);
            setSendError(describeError(error));
          }
        } else {
          if (validStagedInvocations.length > 0 || hasStagedCommands || findEmbeddedSlashCommands(draft, slashSkillCommands).length > 0) {
            const separator = draft.length > 0 && !/\s$/.test(draft) ? " " : "";
            const updated = replaceStagedExtensionRange(
              draft,
              validStagedInvocations,
              draft.length,
              draft.length,
              `${separator}${transcript}`,
            );
            setStagedInvocations(draftKey, updated.invocations);
            setDraft(updated.text);
            setComposerCaret(updated.caret);
            composerRef.current?.setPlainText(updated.text, { caret: updated.caret });
          } else {
            setDraft(merged);
          }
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

  // Keep the memoized control row pointed at the latest draft-aware voice
  // handler without changing the row's props on every typed character.
  voiceInputRef.current = () => {
    void handleVoiceInput();
  };

  const addingWorkspaceFolderRef = useRef(false);
  const addWorkspaceFolderFromComposer = async (access: "read" | "write") => {
    if (addingWorkspaceFolderRef.current) return;
    if (!hasTauriRuntime()) {
      setSendError("Adding a workspace folder needs the desktop app.");
      return;
    }
    const initial = chatStore.getState();
    if (initial.workspaceSelection !== "project" || !initial.workspaceRoot) {
      setSendError("Select a project before adding read-only or read/write workspace folders.");
      return;
    }
    addingWorkspaceFolderRef.current = true;
    try {
      const path = await pickProjectRootFolder(access === "read"
        ? TRACKED_FOLDER_ADD_TITLE
        : "Add read/write folder to this workspace");
      if (!path) return;
      const live = chatStore.getState();
      if (live.sessionId !== initial.sessionId || live.workspaceSelection !== "project" || live.workspaceRoot !== initial.workspaceRoot) {
        throw new Error("The active project changed while selecting the folder. Retry from the intended session.");
      }
      const { sessionId: ownerSessionId } = await ensureWorkspaceSelectionOwner(chatStore, surfaceCodeMode);
      const status = await sessionWorkspaceStatus(ownerSessionId);
      // A newly chosen project is pre-bind: status.projectRoot remains null
      // until its first execution assignment. Both folder APIs explicitly
      // authorize Main's persisted selected root before that first turn.
      if (status.ownerKind !== "main_session" || (status.projectRoot && !sameWorkspacePath(status.projectRoot, initial.workspaceRoot))) {
        throw new Error("Additional folders require a Main session with a selected project.");
      }
      if (chatStore.getState().sessionId !== ownerSessionId || chatStore.getState().workspaceRoot !== initial.workspaceRoot) {
        throw new Error("The active session changed before the folder could be added.");
      }
      if (access === "read") await trackedFoldersAdd(ownerSessionId, path);
      else await addAdditionalWritableLocation(ownerSessionId, path);
      // Show the same folder row and removal controls as Project Folder's Read/Write buttons.
      await openPanelDocked("projectRoot", ownerSessionId);
      setSendError(null);
    } catch (error) {
      setSendError(describeError(error));
    } finally {
      addingWorkspaceFolderRef.current = false;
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
          await attachClipboardImage(file, chatStore);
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
    ).catch((error) => setSendError(describeError(error)));
  };

  const handleComposerChange = useCallback((
    text: string,
    selection: { caret: number; collapsed: boolean },
    invocations: StagedExtensionReference[],
  ) => {
    // Typing temporarily hides the ghost text. Do not destroy the suggestion:
    // clearing a draft should reveal it again until accepted or dismissed.
    setDraft(text);
    setStagedInvocations(draftKey, invocations);
    setComposerCaret(selection.caret);
    setComposerSelectionCollapsed(selection.collapsed);
    setPickerDismissed(false);
  }, [setDraft, setStagedInvocations, draftKey]);
  const handleKeyDownRef = useRef<(event: KeyboardEvent<HTMLDivElement>) => void>(() => undefined);
  const handlePasteRef = useRef<(event: globalThis.ClipboardEvent) => boolean>(() => false);
  const handleDropRef = useRef<(event: DragEvent<HTMLDivElement>) => void>(() => undefined);
  handleKeyDownRef.current = handleKeyDown;
  handlePasteRef.current = handlePaste;
  handleDropRef.current = handleComposerDrop;
  const stableHandleKeyDown = useCallback((event: KeyboardEvent<HTMLDivElement>) => handleKeyDownRef.current(event), []);
  const stableHandlePaste = useCallback((event: globalThis.ClipboardEvent) => handlePasteRef.current(event), []);
  const stableHandleDrop = useCallback((event: DragEvent<HTMLDivElement>) => handleDropRef.current(event), []);
  const stableHandleDragOver = useCallback((event: DragEvent<HTMLDivElement>) => {
    if (event.dataTransfer.types.includes("application/x-code-dweller-workspace-file")) event.preventDefault();
  }, []);

  return (
    <div
      style={{ left: contentLeft }}
      className="absolute bottom-3.5 right-[var(--chat-reflow-right)] z-30 flex flex-col items-center gap-2.5 px-[clamp(16px,4vw,96px)] max-[759px]:px-4"
    >
      <AnimatePresence>
        {contextOpen && (
          <PopMotion>
            <ContextDetailsPopover onClose={() => onContextToggle?.()} />
          </PopMotion>
        )}
      </AnimatePresence>
      <SmartPasteModal onInsert={insertDraftText} onSummarized={setPreviewAttachment} />
      {issuePublishingSession && <ContributionIssueModal
        sessionId={issuePublishingSession}
        onClose={() => setIssuePublishingSession(null)}
      />}
      {previewAttachment && <AttachmentPreview attachment={previewAttachment} onClose={() => setPreviewAttachment(null)} />}
      <AnimatePresence>
        {slashMatches.length > 0 && (
          <PopMotion className="w-full max-w-[988px]">
            <SlashCommandPopup
              items={slashMatches}
              prefix="/"
              selectedIndex={slashSelectedIndex}
              onSelect={selectSlashPaletteItem}
            />
          </PopMotion>
        )}
      </AnimatePresence>
      <AnimatePresence>
        {skillMatches.length > 0 && (
          <PopMotion className="w-full max-w-[988px]">
            <SlashCommandPopup
              items={skillMatches}
              prefix="$"
              selectedIndex={skillSelectedIndex}
              onSelect={selectSkillPaletteItem}
            />
          </PopMotion>
        )}
      </AnimatePresence>
      <AnimatePresence>
        {agentMention && (
          <PopMotion className="w-full max-w-[988px]">
            <button
              type="button"
              data-agent-mention-hint
              disabled={!agentMention.target}
              onMouseDown={(event) => event.preventDefault()}
              onClick={selectAgentMention}
              className="flex w-full items-center gap-3 rounded-surface border border-[var(--glass-border)] bg-[rgba(var(--mode-accent-rgb),0.13)] px-3 py-2 text-left"
            >
              <span className="mono shrink-0 text-body font-semibold text-[var(--mode-accent)]">{agentMention.label}</span>
              <span className="min-w-0 flex-1 truncate text-body text-[var(--text-secondary)]">
                {agentMention.target ? "Coordinate with this Main agent session" : "Mention another Main agent session · enter an existing session number"}
              </span>
              {agentMention.target && (
                <span className="shrink-0 text-meta text-[var(--text-muted)]">
                  <kbd className="rounded border border-[var(--glass-border)] px-1 py-0.5">Tab</kbd> to select
                </span>
              )}
            </button>
          </PopMotion>
        )}
      </AnimatePresence>
      <AnimatePresence>
        {atMatches.length > 0 && (
          <PopMotion className="w-full max-w-[988px]">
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
      <div ref={composerControlRowRef} data-composer-control-row={composerControlLayout} className="w-full min-w-0 max-w-[988px]">
      <AnimatePresence initial={false}>
        {activeSessionGoal && (
          <motion.div
            key={sessionId ?? "unsaved"}
            className="mx-auto w-[86%] overflow-hidden max-[600px]:w-[94%]"
            initial={{ height: 0, opacity: 0, y: 12 }}
            animate={{ height: "auto", opacity: 1, y: 0 }}
            exit={{ height: 0, opacity: 0, y: 12 }}
            transition={{ duration: 0.2, ease: "easeOut" }}
          >
            <SessionGoalStrip
              goal={activeSessionGoal}
              timer={sessionGoalTimer}
              onEdit={editSessionGoal}
              onPause={setSessionGoalPaused}
              onRemove={() => setSessionGoal(null)}
            />
          </motion.div>
        )}
      </AnimatePresence>
      <form
        data-chat-bubble="true"
        data-chat-mode={mode}
        data-user-facing-soul={sessionAdapter?.label ?? "CAVEMAN.md"}
        data-agentic-controls-enabled={mode !== "caveman"}
        data-code-dweller-placeholder={false}
        onSubmit={(event) => void handleSubmit(event)}
        onBlur={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget)) setIsComposerFocused(false);
        }}
        onFocus={() => setIsComposerFocused(true)}
        onMouseDown={(event) => {
          if (!(event.target instanceof Element) || !isComposerBackgroundTarget(event.target)) return;
          // A click on unused composer space must focus this editor instead
          // of leaving the previous pane's Lexical contenteditable active.
          event.preventDefault();
          composerRef.current?.focus();
        }}
        className="w-full min-w-0 rounded-[var(--r-lg)] border bg-[var(--glass-bg-strong)] px-3.5 pb-3 pt-3.5 backdrop-blur-[40px] outline-none transition-[border-color,box-shadow] duration-[250ms] ease-in-out"
        style={composerStyle}
      >
        <input ref={fileInputRef} data-composer-file-input type="file" multiple className="hidden" onChange={handleFileInputChange} />
        {/* The Workspace's Sources "+" uses the same session-owned read/write
            registration as Project Folder, never Smart Paste text. */}
        <button type="button" hidden data-composer-folder-read onClick={() => void addWorkspaceFolderFromComposer("read")} />
        <button type="button" hidden data-composer-folder-write onClick={() => void addWorkspaceFolderFromComposer("write")} />
        {hasStagedCommands && (
          <div className="mb-2 flex flex-wrap items-center gap-2" aria-label="Commands to run on send">
            {stagedCommands.map((command, index) => (
              <span
                key={`${command.name}:${index}`}
                data-slash-command-chip={command.name}
                title={command.description}
                className="mono inline-flex items-center gap-1.5 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.42)] bg-[rgba(var(--mode-accent-rgb),0.1)] px-2 py-1 text-ui font-bold text-[var(--mode-accent)]"
              >
                {slashChipToken(command)}
                <button
                  type="button"
                  aria-label={`Remove ${slashChipToken(command)}`}
                  onClick={() => {
                    setStagedCommands(stagedCommands.filter((_, position) => position !== index));
                    composerRef.current?.focus();
                  }}
                  className="flex items-center text-[var(--mode-accent)] opacity-70 hover:opacity-100"
                >
                  <X size={11} strokeWidth={2.4} />
                </button>
              </span>
            ))}
            {stagedCommands.length === 1 && (
              <span className="truncate text-meta font-semibold text-[var(--text-muted)]">{stagedCommands[0].description}</span>
            )}
          </div>
        )}
        <ChatComposerEditor
          key={draftKey}
          ref={composerRef}
          value={draft}
          placeholder={isEmptySession ? "what are we breaking today" : ""}
          suggestion={composerSuggestion}
          slashCommands={slashSkillCommands}
          extensionEntries={extensionEntries}
          stagedInvocations={validStagedInvocations}
          mentionAgents={mentionAgents}
          onChange={handleComposerChange}
          onKeyDown={stableHandleKeyDown}
          onPaste={stableHandlePaste}
          onDrop={stableHandleDrop}
          onDragOver={stableHandleDragOver}
        />

        <SttWaveIndicator recording={isRecording} busy={voiceBusy} level={micLevel} />
        {(providerWaiting || providerRecovery?.result === "resuming" || providerRecovery?.result === "recovered" || providerRecovery?.result === "exhausted") && (
          <div role="status" className="text-meta text-[var(--text-secondary)]">
            {providerRecovery?.result === "recovered" ? "Model connection recovered. Completed work is preserved."
              : providerRecovery?.result === "exhausted" ? "Model connection recovery exhausted. Completed work is preserved."
              : providerRecovery?.result === "resuming" ? "Resuming model connection. Completed work is preserved."
              : `Provider unavailable — automatically retrying${providerRecovery?.result === "retrying" && providerRecovery.attempt && providerRecovery.limit ? ` (${providerRecovery.attempt}/${providerRecovery.limit})` : ""}. Completed work is preserved.`}
          </div>
        )}
        {sendError && <div className="mb-2 text-body font-semibold text-[var(--status-red)]">{sendError}</div>}
        <MemoizedChatComposerControlRow
          fileInputRef={fileInputRef}
          voiceInputRef={voiceInputRef}
          onAddFolder={(access) => void addWorkspaceFolderFromComposer(access)}
          onOpenModelCenter={onOpenModelCenter}
          mode={mode}
          onModeChange={onModeChange}
          compact={composerControlLayout !== "full"}
          incognito={incognito}
          toggleIncognito={toggleIncognito}
          noThink={noThink}
          noThinkTooltip={noThinkTooltip}
          onNoThinkToggle={handleNoThinkToggle}
          isSpeaking={isSpeaking}
          stopVoice={stopVoice}
          isRecording={isRecording}
          voiceBusy={voiceBusy}
          lastTranscriptionEngine={lastTranscription?.engine}
          isStreaming={isStreaming}
          canSend={canSend}
        />
      </form>
      <MemoizedChatComposerFooter
        workspaceRoot={workspaceRoot}
        compact={composerControlLayout !== "full"}
        contextOpen={contextOpen}
        onContextToggle={onContextToggle}
        mainWorkspaceControls={!sessionAdapter}
        mode={mode}
      />
      </div>
    </div>
  );
}

function ContextDetailsPopover({ onClose }: { onClose: () => void }) {
  // Clicking the context ring itself is excluded so its own toggle handles it.
  const ref = useDismissableMenu<HTMLDivElement>(true, onClose, "[data-context-ring]");
  const chatStore = useChatHistoryStoreForSurface();
  const messageCount = chatStore((state) => state.messages.length);
  const runCompact = chatStore((state) => state.runCompact);
  const compactDisabled = messageCount === 0;
  const handleCompact = async () => {
    if (compactDisabled) return;
    await runCompact("manual");
    onClose();
  };
  return (
    <div
      ref={ref}
      className="mb-[-2px] w-[560px] rounded-overlay border border-[var(--glass-border)] bg-[rgba(16,16,18,0.84)] px-4 py-3 shadow-[0_18px_42px_rgba(0,0,0,0.42),0_0_0_1px_rgba(231,229,224,0.05)] backdrop-blur-[30px]"
    >
      <div className="mono flex items-center justify-between text-meta font-semibold uppercase tracking-[0.9px] text-[var(--text-secondary)]">
        <span>Context</span>
        <span className="text-[var(--text-primary)]">Live</span>
      </div>
      <div className="mt-2">
        <TokenCounter surface="popover" />
      </div>
      <div className="mt-4 flex items-center justify-between border-t border-[var(--glass-border)] pt-3">
        <button
          type="button"
          disabled={compactDisabled}
          title={compactDisabled ? "No session messages to compact" : "Compact this session"}
          onClick={() => void handleCompact()}
          className="mono text-label font-semibold text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-45"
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
    <div data-smart-paste-input-card-list className="flex w-full max-w-[988px] flex-wrap gap-2 self-center pb-1.5">
      {attachments.map((attachment) => {
        const badge =
          attachment.kind === "painting"
            ? "PAINTING"
            : attachment.kind === "browser-element"
              ? "ELEMENT"
              : attachment.mode === "summary"
                ? "SUMMARY"
                : "PASTED";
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
                className="block h-[92px] w-[128px] overflow-hidden rounded-surface border border-[var(--glass-border)] transition hover:border-[rgba(var(--mode-accent-rgb),0.5)]"
              >
                <img
                  src={`data:image/png;base64,${attachment.imageBase64}`}
                  alt={attachment.displayLabel ?? attachment.filename}
                  className="h-full w-full object-cover object-top"
                  draggable={false}
                />
              </button>
              {(attachment.kind === "painting" || attachment.kind === "browser-element") && (
                <span className="mono pointer-events-none absolute bottom-1 left-1 rounded-control bg-[rgba(16,16,18,0.85)] px-1.5 py-0.5 text-micro font-semibold uppercase tracking-[0.8px] text-[var(--mode-accent)]">
                  {badge}
                </span>
              )}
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
              className="flex h-[104px] w-[150px] flex-col overflow-hidden rounded-surface border border-[var(--glass-border)] bg-[rgba(22,22,25,0.6)] p-2 text-left transition hover:border-[rgba(var(--mode-accent-rgb),0.5)]"
            >
              <div className="min-h-0 flex-1 overflow-hidden break-words text-micro leading-[1.4] text-[var(--text-secondary)]">
                {smartPasteVisiblePreview(attachment).slice(0, 320)}
              </div>
              <div className="mt-1.5 flex shrink-0 items-center gap-1.5">
                <span className="mono rounded-control border border-[var(--glass-border)] px-1.5 py-0.5 text-micro font-semibold uppercase tracking-[0.8px] text-[var(--text-secondary)]">
                  {badge}
                </span>
                {!attachment.imageBase64 && attachment.imageAsset && attachment.imageAssetStatus === "unavailable" && (
                  <span
                    data-image-unavailable-label
                    className="mono text-micro font-semibold text-[var(--status-red)]"
                  >
                    Image unavailable
                  </span>
                )}
                {attachment.rag?.status === "ready" && (
                  <span className="mono text-micro font-semibold uppercase text-[var(--accent-gold)]">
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
  // Image attachments (paintings, screenshots) open in a lightbox; text
  // context enters the native modal top layer. No neighboring composer or
  // docked panel can cover the content, even with its own stacking context.
  if (attachment.imageBase64) {
    return <SharedImageViewer title={attachment.displayLabel ?? attachment.filename}
      images={[{ src: `data:image/png;base64,${attachment.imageBase64}`,
        alt: attachment.displayLabel ?? attachment.filename }]}
      onClose={onClose} />;
  }
  const lineCount = attachment.text.split("\n").length;
  const sizeKb = new Blob([attachment.text]).size / 1024;
  const hasSummary = attachment.mode === "summary" && Boolean(attachment.summary?.trim());
  const summaryWordCount = hasSummary ? attachment.summary!.trim().split(/\s+/).length : 0;
  return (
    <ForegroundDialog
      ariaLabel={attachment.mode === "summary" && attachment.summary?.trim() ? "Pasted text summary" : "Pasted content"}
      onClose={onClose}
      className="h-[min(82dvh,800px)] w-[min(760px,calc(100vw-32px))] p-5"
    >
      <section
        data-attachment-preview
        data-attachment-preview-kind="text"
        className="flex h-full min-h-0 flex-col"
      >
        <div className="mb-1 flex items-start gap-3">
          <div className="min-w-0 flex-1">
            <div className="truncate text-display font-semibold text-[var(--text-primary)]">
              {attachment.mode === "summary" && attachment.summary?.trim()
                ? "Pasted text summary"
                : attachment.kind === "painting" ? "Cave Painting context" : "Pasted content"}
            </div>
            <div className="mono mt-1 text-meta text-[var(--text-muted)]">
              {hasSummary ? `Summary: ${summaryWordCount.toLocaleString()} words · Original: ` : ""}
              {sizeKb >= 1 ? `${sizeKb.toFixed(2)} KB` : `${attachment.characterCount.toLocaleString()} chars`} ·{" "}
              {lineCount.toLocaleString()} source line{lineCount === 1 ? "" : "s"}
              {attachment.rag?.status === "ready" ? ` · ${attachment.rag.chunkCount} RAG chunks` : ""}
            </div>
          </div>
          <button
            type="button"
            title="Close (Esc)"
            onClick={onClose}
            className="flex h-7 w-7 shrink-0 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
          >
            <X size={13} />
          </button>
        </div>
        <SmartPasteTextPreview attachment={attachment} />
      </section>
    </ForegroundDialog>
  );
}

function SmartPasteModal({ onInsert, onSummarized }: {
  onInsert: (text: string) => void;
  onSummarized: (attachment: SmartPasteAttachment) => void;
}) {
  const chatStore = useChatHistoryStoreForSurface();
  const modal = chatStore((state) => state.smartPasteModal);
  const closeSmartPaste = chatStore((state) => state.closeSmartPaste);
  const acceptSmartPaste = chatStore((state) => state.acceptSmartPaste);
  const attachSmartPasteAsContext = chatStore((state) => state.attachSmartPasteAsContext);
  const summarizeSmartPaste = chatStore((state) => state.summarizeSmartPaste);
  const smartPasteError = chatStore((state) => state.smartPasteError);
  const [summarizing, setSummarizing] = useState(false);
  const pasteButtonRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (modal) pasteButtonRef.current?.focus();
  }, [modal?.openedAt]);

  if (!modal) return null;

  const handleInsert = () => {
    const text = acceptSmartPaste();
    if (text) onInsert(text);
  };

  const handleSummarize = async () => {
    setSummarizing(true);
    try {
      const attachment = await summarizeSmartPaste();
      if (attachment) onSummarized(attachment);
    } catch (error) {
      chatStore.setState({ smartPasteError: `Summarization failed: ${describeError(error)}` });
    } finally {
      setSummarizing(false);
    }
  };

  return (
    <ForegroundDialog
      ariaLabel="Smart Paste"
      onClose={closeSmartPaste}
      dismissOnBackdrop={false}
      className="w-[min(520px,calc(100vw-32px))] p-4"
    >
      <div
        data-smart-paste-modal
        data-smart-paste-source={modal.source}
        data-smart-paste-sink={modal.sink}
        data-smart-paste-threshold={SMART_PASTE_THRESHOLD}
        className="max-h-[calc(100dvh-64px)] w-full overflow-y-auto"
      >
        <div className="mb-3 flex items-center gap-2">
          <div className="flex h-8 w-8 items-center justify-center rounded-panel border border-[rgba(var(--mode-accent-rgb),0.26)] bg-[rgba(231,229,224,0.09)] text-[var(--mode-accent)]">
            <ClipboardPaste size={15} />
          </div>
          <div className="min-w-0 flex-1">
            <div className="text-subhead font-semibold text-[var(--text-primary)]">Smart Paste</div>
            <div className="mono mt-0.5 text-meta font-semibold uppercase tracking-[1px] text-[var(--text-secondary)]">
              {modal.characterCount.toLocaleString()} chars · Pasted text
            </div>
          </div>
          <button
            type="button"
            title="Close smart paste"
            data-smart-paste-action="close"
            onClick={closeSmartPaste}
            className="flex h-7 w-7 shrink-0 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)] hover:text-[var(--mode-accent)]"
          >
            <X size={13} />
          </button>
        </div>
        <div className="max-h-[120px] overflow-hidden rounded-panel border border-[var(--glass-border)] bg-[rgba(28,28,32,0.36)] px-3 py-2 text-body font-semibold leading-[1.55] text-[var(--text-secondary)]">
          {modal.text.slice(0, 360)}
          {modal.text.length > 360 ? "..." : ""}
        </div>
        {smartPasteError && (
          <div
            data-smart-paste-error
            data-smart-paste-no-model-error={smartPasteError === SMART_PASTE_NO_MODEL_SUMMARY_ERROR}
            className="mt-3 rounded-panel border border-[rgba(217,144,58,0.28)] bg-[rgba(217,144,58,0.08)] px-3 py-2 text-ui font-semibold text-[var(--status-amber)]"
          >
            {smartPasteError}
          </div>
        )}
        <div className="mt-3 flex flex-wrap justify-end gap-2">
          <button
            ref={pasteButtonRef}
            type="button"
            data-smart-paste-action="paste-as-is"
            onClick={handleInsert}
            className="h-8 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.12)] px-3 text-ui font-semibold text-[var(--mode-accent)]"
          >
            Paste as-is
          </button>
          <button
            type="button"
            data-smart-paste-action="attach-context"
            onClick={() => void attachSmartPasteAsContext()}
            className="h-8 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.12)] px-3 text-ui font-semibold text-[var(--mode-accent)]"
          >
            Attach as context
          </button>
          <button
            type="button"
            data-smart-paste-action="summarize-first"
            disabled={summarizing}
            onClick={() => void handleSummarize()}
            className="h-8 rounded-panel border border-[rgba(201,168,76,0.34)] bg-[rgba(201,168,76,0.12)] px-3 text-ui font-semibold text-[var(--accent-gold)] disabled:cursor-wait disabled:opacity-60"
          >
            {summarizing ? "Summarizing" : "Summarize first"}
          </button>
        </div>
      </div>
    </ForegroundDialog>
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

function selectedWorkspaceModeDescription(
  isolateMainAgent: boolean,
  isolateMutatingSubagents: boolean,
): string {
  if (!isolateMainAgent && !isolateMutatingSubagents) {
    return "Main works directly in your project. File-changing subagents share it by default, so shared changes appear immediately; a delegation can still request a private workspace.";
  }
  if (!isolateMainAgent && isolateMutatingSubagents) {
    return "Main works directly in your project. File-changing subagents work separately, and their changes stay separate until you or Main accepts them.";
  }
  if (isolateMainAgent && !isolateMutatingSubagents) {
    return "Main works in a private workspace instead of changing your project directly. Subagents share Main's workspace by default; a delegation can still request its own private workspace. Your project changes only when you apply Main's work back to it.";
  }
  return "Main works in a private workspace. File-changing subagents get their own private workspaces; accepted subagent changes go into Main's workspace. Your project changes only when you apply Main's work back to it.";
}

function workspaceModeChipLabel(
  isolateMainAgent: boolean,
  isolateMutatingSubagents: boolean,
): string {
  if (!isolateMainAgent && !isolateMutatingSubagents) return "Direct · Shared";
  if (!isolateMainAgent && isolateMutatingSubagents) return "Direct · Isolated";
  if (isolateMainAgent && !isolateMutatingSubagents) return "Private · Shared";
  return "Private · Isolated";
}

function workspaceSetupErrorMessage(error: unknown): string {
  const message = describeError(error);
  if (message.includes("workspace_already_bound") || message.includes("policy_already_bound")) {
    return "This project is locked because work has already started. Start a new session to choose a different project or isolation mode.";
  }
  if (message.includes("stale_policy_revision")) {
    return "Workspace settings changed while this menu was open. Close it, reopen it, and try again.";
  }
  return message;
}

function workspaceAssignmentLabel(status: SessionWorkspaceStatus | null, fallbackRoot: string | null): string {
  const assignment = status?.assignment;
  if (!assignment) {
    return fallbackRoot ? workspacePrimaryLabel(fallbackRoot, null).label : "select project";
  }
  if (assignment.custodyRunSessionId) return "Subagent · takeover";
  switch (assignment.placement) {
    case "main_isolated":
      return "Main · private";
    case "main_direct":
      return workspacePrimaryLabel(assignment.effectiveRoot, null).label;
    case "private_child":
      return "Subagent · private";
    case "shared_parent":
      return "Main · shared";
    default:
      return "workspace";
  }
}

function WorkspaceSetupControls({
  root,
  compact = false,
  mainWorkspaceControls,
}: {
  root: string | null;
  compact?: boolean;
  mainWorkspaceControls: boolean;
}) {
  const surfaceCodeMode = useCodeModeStoreForSurface();
  const chipChatStore = useChatHistoryStoreForSurface();
  const surfaceSessionId = chipChatStore((state) => state.sessionId);
  const workspaceSelection = chipChatStore((state) => state.workspaceSelection);
  const activeTakeoverRunId = chipChatStore((state) => state.activeTakeoverRunId);
  const ensureSession = chipChatStore((state) => state.ensureSession);
  const pickWorkspaceRoot = surfaceCodeMode((state) => state.pickWorkspaceRoot);
  const [status, setStatus] = useState<SessionWorkspaceStatus | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [modeOpen, setModeOpen] = useState(false);
  const [projectPickerOpen, setProjectPickerOpen] = useState(false);
  const [recentProjectChoices, setRecentProjectChoices] = useState<RecentProject[]>([]);
  const [projectPickerLoading, setProjectPickerLoading] = useState(false);
  const [projectLanguages, setProjectLanguages] = useState<{ root: string; languages: LanguageKey[]; sources: Record<string, string>; details: Record<string, string | null>; complete: boolean } | null>(null);
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [rootError, setRootError] = useState<string | null>(null);
  const [finalizationOutcome, setFinalizationOutcome] = useState<MainFinalizationOutcome | null>(null);
  const blockerRuns = useAgentRunStore((state) => agentRunsFor(state, surfaceSessionId));
  // The project picker and the workspace-isolation popover are anchored menus
  // that share this controls container with their trigger chips. Dismiss on an
  // outside pointerdown or on Escape so neither can be left trapped open. The
  // two are mutually exclusive — each trigger already closes the other — so a
  // single combined dismissable menu covers both.
  const controlsRef = useDismissableMenu<HTMLDivElement>(projectPickerOpen || modeOpen, () => {
    setProjectPickerOpen(false);
    setModeOpen(false);
  });

  const refreshStatus = useCallback(async (sessionId: string) => {
    const next = await sessionWorkspaceStatus(sessionId);
    setStatus(next);
    setStatusError(null);
    return next;
  }, []);

  useEffect(() => {
    setRootError(null);
    if (!surfaceSessionId) {
      setStatus(null);
      setStatusError(null);
      return;
    }
    let cancelled = false;
    void sessionWorkspaceStatus(surfaceSessionId).then((next) => {
      if (!cancelled) {
        setStatus(next);
        setStatusError(null);
      }
    }).catch((error) => {
      if (!cancelled) {
        setStatus(null);
        setStatusError(describeError(error));
      }
    });
    return () => {
      cancelled = true;
    };
  }, [surfaceSessionId, root]);

  useEffect(() => {
    if (!surfaceSessionId || !status?.projectRoot) {
      setProjectLanguages(null);
      return;
    }
    let cancelled = false;
    setProjectLanguages(null);
    void detectProjectLanguages(surfaceSessionId).then((result) => {
      if (!cancelled) {
        setProjectLanguages({
          root: status.projectRoot!,
          languages: result.candidates.map((candidate) => candidate.language),
          sources: Object.fromEntries(result.tooling.map((tool) => [tool.language, tool.source])),
          details: Object.fromEntries(result.tooling.map((tool) => [tool.language, tool.detail])),
          complete: result.complete,
        });
      }
    }).catch(() => {
      if (!cancelled) setProjectLanguages(null);
    });
    return () => { cancelled = true; };
  }, [surfaceSessionId, status?.projectRoot]);

  useEffect(() => {
    if (!projectPickerOpen) return;
    let cancelled = false;
    setProjectPickerLoading(true);
    void Promise.all([listProjects(), listSessionCatalog()])
      .then(([projects, sessions]) => {
        if (!cancelled) setRecentProjectChoices(recentProjects(projects, sessions, 6));
      })
      .catch((error) => {
        if (!cancelled) setRootError(describeError(error));
      })
      .finally(() => {
        if (!cancelled) setProjectPickerLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [projectPickerOpen]);

  // Main-finalization blockers are authoritative backend state, but their
  // explicit Stop/Discard controls also need the owning run's live status.
  // Hydrate this roster here so a cold reload does not depend on some other
  // agent-run panel having been opened first.
  useEffect(() => {
    if (
      !surfaceSessionId ||
      !mainWorkspaceControls ||
      status?.ownerKind !== "main_session"
    ) {
      return;
    }
    void useAgentRunStore.getState().load(surfaceSessionId);
  }, [mainWorkspaceControls, status?.ownerKind, surfaceSessionId]);

  const policy = status?.policy ?? null;
  // A blank Main surface has not minted its durable session yet. Render the
  // backend's documented new-session compatibility defaults (OFF/ON) only as
  // pre-session presentation; the first mutation calls ensureSession(), reads
  // that newly-created backend policy, and then performs the CAS update.
  const visiblePolicy = policy ?? (!surfaceSessionId && mainWorkspaceControls
    ? {
        isolateMainAgent: false,
        isolateMutatingSubagents: false,
        revision: 0,
        bound: false,
        boundWorkspaceId: null,
        provenance: "new_session_compatibility" as const,
      }
    : null);
  const bound = Boolean(policy?.bound);
  const authoritativeMain = mainWorkspaceControls && (!surfaceSessionId || status?.ownerKind === "main_session");
  const statusKnown = !surfaceSessionId || status !== null;
  const canPickRoot = authoritativeMain && statusKnown && !bound;
  const canRestoreJustChatting = authoritativeMain && bound && status?.canRestoreJustChatting === true;
  const projectRoot = status ? status.projectRoot : root;
  const detectedLanguageTitle = projectRoot && projectLanguages && sameWorkspacePath(projectRoot, projectLanguages.root)
    ? ` Detected languages: ${projectLanguages.languages.map((language) => `${language} (${({ system: "system server", managed: "ready", setup_when_needed: "automatic setup when needed", unavailable: "unavailable" } as Record<string, string>)[projectLanguages.sources[language]] ?? "unknown"}${projectLanguages.sources[language] === "unavailable" && projectLanguages.details[language] ? `: ${projectLanguages.details[language]}` : ""})`).join(", ") || "none"}${projectLanguages.complete ? "." : " (partial scan)."}`
    : "";
  const label = workspaceSelection === "just_chatting"
    ? "Just Chatting"
    : projectRoot
      ? workspacePrimaryLabel(projectRoot, null).label
      : workspaceAssignmentLabel(status, root);

  const openProjectRootForSelectedMode = async (ownerSessionId: string) => {
    // This is a presentation preference, not workspace authority. Plain
    // Caveman leaves the user in chat; the two working modes reveal the tree.
    if (modeExperiencePolicy(chipChatStore.getState().interactionMode).workspaceInterface === "coding") {
      await openPanelDocked("projectRoot", ownerSessionId);
    }
  };

  const handleRootClick = () => {
    if (!canPickRoot && !canRestoreJustChatting) {
      setRootError(
        bound
          ? "This project is locked because work has already started. Start a new session to choose a different project."
          : "Project selection is temporarily unavailable while workspace state is loading.",
      );
      return;
    }
    setRootError(null);
    setActionError(null);
    setModeOpen(false);
    setProjectPickerOpen((value) => !value);
  };

  const handleOpenProjectFolder = async () => {
    if (!canPickRoot) return;
    setRootError(null);
    setActionError(null);
    try {
      setProjectPickerOpen(false);
      const picked = await pickWorkspaceRoot();
      if (picked) {
        const { sessionId: ownerSessionId, store } = await ensureWorkspaceSelectionOwner(chipChatStore, surfaceCodeMode);
        await store.getState().setWorkspaceRoot(picked);
        await refreshStatus(ownerSessionId);
        await openProjectRootForSelectedMode(ownerSessionId);
      }
    } catch (error) {
      setRootError(workspaceSetupErrorMessage(error));
    }
  };

  const handleRecentProject = async (workspaceRoot: string) => {
    if (!canPickRoot) return;
    setRootError(null);
    setActionError(null);
    setProjectPickerOpen(false);
    try {
      const { sessionId: ownerSessionId, store } = await ensureWorkspaceSelectionOwner(chipChatStore, surfaceCodeMode);
      await store.getState().setWorkspaceRoot(workspaceRoot);
      await refreshStatus(ownerSessionId);
      await openProjectRootForSelectedMode(ownerSessionId);
    } catch (error) {
      setRootError(workspaceSetupErrorMessage(error));
    }
  };

  const handleJustChatting = async () => {
    if (!canPickRoot && !canRestoreJustChatting) return;
    setRootError(null);
    setActionError(null);
    setProjectPickerOpen(false);
    try {
      const { sessionId: ownerSessionId, store } = await ensureWorkspaceSelectionOwner(chipChatStore, surfaceCodeMode);
      await store.getState().selectJustChatting();
      invalidateSessionCatalog();
      chipChatStore.setState((state) => ({ sessionListRefreshToken: state.sessionListRefreshToken + 1 }));
      await refreshStatus(ownerSessionId);
      if (!canRestoreJustChatting) await openProjectRootForSelectedMode(ownerSessionId);
    } catch (error) {
      setRootError(workspaceSetupErrorMessage(error));
    }
  };

  const updatePolicyFlag = async (
    field: "isolateMainAgent" | "isolateMutatingSubagents",
    value: boolean,
  ) => {
    setBusy(true);
    setActionError(null);
    try {
      const sessionId = surfaceSessionId ?? await ensureSession();
      const current = status?.sessionId === sessionId ? status : await sessionWorkspaceStatus(sessionId);
      const currentPolicy = current.policy;
      if (current.ownerKind !== "main_session" || !currentPolicy) {
        throw new Error("Workspace policy is unavailable for this Main session.");
      }
      const next = await setSessionWorkspacePolicy({
        sessionId,
        expectedRevision: currentPolicy.revision,
        isolateMainAgent: field === "isolateMainAgent" ? value : currentPolicy.isolateMainAgent,
        isolateMutatingSubagents:
          field === "isolateMutatingSubagents" ? value : currentPolicy.isolateMutatingSubagents,
      });
      setStatus(next);
    } catch (error) {
      setActionError(workspaceSetupErrorMessage(error));
      const liveSessionId = chipChatStore.getState().sessionId;
      if (liveSessionId) {
        try {
          await refreshStatus(liveSessionId);
        } catch {
          // Keep the real mutation error visible. A refresh failure does not
          // manufacture a successful renderer state.
        }
      }
    } finally {
      setBusy(false);
    }
  };

  const runMainFinalization = async (action: "integrate" | "discard") => {
    const sessionId = chipChatStore.getState().sessionId;
    if (!sessionId) return;
    setBusy(true);
    setActionError(null);
    setFinalizationOutcome(null);
    try {
      const outcome = action === "integrate"
        ? await integrateMainChanges(sessionId)
        : await discardMainWorktree(sessionId);
      setFinalizationOutcome(outcome);
      await refreshStatus(sessionId).catch(() => undefined);
    } catch (error) {
      setActionError(describeError(error));
      await refreshStatus(sessionId).catch(() => undefined);
    } finally {
      setBusy(false);
    }
  };

  const runBlockerAction = async (
    action: "stop" | "discard_result" | "discard_stopped" | "discard_takeover",
    runId: string,
  ) => {
    const parentSessionId = chipChatStore.getState().sessionId;
    if (!parentSessionId) return;
    setBusy(true);
    setActionError(null);
    try {
      if (action === "stop") {
        await stopAgentRun(runId, parentSessionId);
      } else if (action === "discard_result") {
        await discardAgentRun(runId, parentSessionId);
      } else if (action === "discard_stopped") {
        await discardStoppedAgentRun(runId, parentSessionId);
      } else {
        await discardTakeoverAgentRun(runId, parentSessionId);
        chipChatStore.setState({ activeTakeoverRunId: null });
      }
      await useAgentRunStore.getState().load(parentSessionId);
      await refreshStatus(parentSessionId);
    } catch (error) {
      setActionError(describeError(error));
      await refreshStatus(parentSessionId).catch(() => undefined);
    } finally {
      setBusy(false);
    }
  };

  const projectTitle = projectRoot ? displayPath(projectRoot) : "No project selected";
  const assignment = status?.assignment ?? null;
  const mainWorkspace = status?.mainWorkspace ?? null;
  const modeDescription = visiblePolicy
    ? selectedWorkspaceModeDescription(
        visiblePolicy.isolateMainAgent,
        visiblePolicy.isolateMutatingSubagents,
      )
    : "Workspace policy is loading.";
  const lockedMessage = bound
    ? "These settings are locked after work starts. Start a new session to change the project or isolation settings."
    : null;
  const effectiveKind = assignment?.custodyRunSessionId
    ? "W"
    : assignment?.placement === "main_isolated"
      ? "M"
      : assignment?.placement === "private_child"
        ? "W"
        : assignment?.placement === "shared_parent"
          ? "shared"
          : assignment
            ? "R"
            : "";
  const safeEffectiveTitle = effectiveKind === "R"
    ? projectTitle
    : effectiveKind === "M"
      ? "Main's private workspace"
      : effectiveKind === "W"
        ? "a private subagent workspace"
        : effectiveKind === "shared"
          ? "Main's shared workspace"
          : "unassigned";

  return (
    <div
      ref={controlsRef}
      className={cn(
        "relative flex shrink-0 gap-0.5",
        mainWorkspaceControls ? "flex-col items-start" : "items-center",
      )}
      data-workspace-setup-controls={mainWorkspaceControls ? "main" : "subagent"}
    >
      <button
        type="button"
        data-workspace-root-chip="true"
        data-workspace-root={projectRoot ?? ""}
        data-workspace-effective-kind={effectiveKind}
        data-workspace-placement={assignment?.placement ?? ""}
        aria-expanded={projectPickerOpen}
        title={
          canRestoreJustChatting
            ? "Restore Just Chatting without changing the bound workspace."
            : canPickRoot
            ? `Project: ${projectTitle}. Select a project.${detectedLanguageTitle}`
            : bound
              ? `Project: ${projectTitle}. Locked after work starts.${detectedLanguageTitle}`
              : assignment
                ? `Project: ${projectTitle}. Working in: ${safeEffectiveTitle}.`
                : projectTitle
        }
        onClick={handleRootClick}
        className={cn(
          "mono flex shrink-0 items-center gap-1 rounded-panel border border-transparent bg-transparent py-1 text-meta text-[var(--accent-gold)] transition hover:bg-[rgba(201,168,76,0.09)] hover:shadow-[0_0_14px_rgba(201,168,76,0.12)]",
          compact ? "h-7 w-7 justify-center px-1 [&>span]:hidden" : "px-1.5",
          !canPickRoot && !canRestoreJustChatting && "cursor-default",
        )}
      >
        <Folder size={11} style={{ color: toneVar.gold }} />
        <span className="truncate" style={{ maxWidth: 160 }}>{label}</span>
      </button>
      {projectPickerOpen && canRestoreJustChatting && (
        <div className="absolute bottom-9 left-0 z-[95] w-[320px] rounded-overlay border border-[var(--glass-border)] bg-[rgba(16,16,18,0.97)] p-2 shadow-[0_18px_42px_rgba(0,0,0,0.5)]">
          <p className="px-2 py-1.5 text-meta text-[var(--text-muted)]">This session is already working in the cave. Restore Just Chatting without changing its workspace or permissions.</p>
          <button
            type="button"
            data-project-picker-restore-just-chatting="true"
            onClick={() => void handleJustChatting()}
            className="flex w-full items-center gap-2 rounded-control px-2 py-2 text-left text-body font-semibold text-[var(--text-primary)] hover:bg-[rgba(255,255,255,0.06)]"
          >
            <MessageCircle size={14} className="text-[var(--text-muted)]" />
            Restore Just Chatting
          </button>
        </div>
      )}
      {projectPickerOpen && canPickRoot && (
        <div
          data-project-picker="true"
          className="absolute bottom-9 left-0 z-[95] w-[360px] overflow-hidden rounded-overlay border border-[var(--glass-border)] bg-[rgba(16,16,18,0.97)] p-2 shadow-[0_18px_42px_rgba(0,0,0,0.5)] backdrop-blur-[30px]"
        >
          <div className="flex items-center justify-between px-2 pb-1.5 pt-1 text-micro font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
            <span>Recent projects</span>
          </div>
          <div className="flex max-h-[250px] flex-col gap-0.5 overflow-y-auto">
            {recentProjectChoices.map((project) => {
              const selected = Boolean(projectRoot) && sameWorkspacePath(projectRoot, project.workspaceRoot);
              return (
                <button
                  key={project.workspaceRoot}
                  type="button"
                  data-project-picker-recent={project.workspaceRoot}
                  onClick={() => void handleRecentProject(project.workspaceRoot)}
                  className="flex min-w-0 flex-1 items-center gap-2 rounded-control px-2 py-2 text-left transition hover:bg-[rgba(255,255,255,0.06)]"
                >
                  <Folder size={14} className="shrink-0 text-[var(--text-muted)]" />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-body font-semibold text-[var(--text-primary)]">
                      {rootLabel(project.workspaceRoot)}
                    </span>
                    <span className="mono block truncate text-micro text-[var(--text-muted)]">
                      {displayPath(project.workspaceRoot)}
                    </span>
                  </span>
                  {selected && <Check size={14} className="shrink-0 text-[var(--mode-accent)]" />}
                </button>
              );
            })}
            {projectPickerLoading && recentProjectChoices.length === 0 && (
              <div className="px-2 py-2 text-meta text-[var(--text-muted)]">Loading recent projects…</div>
            )}
            {!projectPickerLoading && recentProjectChoices.length === 0 && (
              <div className="px-2 py-2 text-meta text-[var(--text-muted)]">No recent projects yet.</div>
            )}
          </div>
          <div className="mt-1 border-t border-[var(--glass-border)] pt-1">
            <button
              type="button"
              data-project-picker-open-folder="true"
              onClick={() => void handleOpenProjectFolder()}
              className="flex w-full items-center gap-2 rounded-control px-2 py-2 text-left text-body font-semibold text-[var(--text-primary)] transition hover:bg-[rgba(255,255,255,0.06)]"
            >
              <FolderPlus size={14} className="text-[var(--text-muted)]" />
              Open folder…
            </button>
            <button
              type="button"
              data-project-picker-just-chatting="true"
              onClick={() => void handleJustChatting()}
              className="flex w-full items-center gap-2 rounded-control px-2 py-2 text-left text-body font-semibold text-[var(--text-primary)] transition hover:bg-[rgba(255,255,255,0.06)]"
            >
              <MessageCircle size={14} className="text-[var(--text-muted)]" />
              Just Chatting
            </button>
          </div>
        </div>
      )}
      {rootError && (
        <div role="alert" className="max-w-[320px] text-micro text-[var(--status-red)]">
          {rootError}
        </div>
      )}
      {mainWorkspaceControls && (
        <button
          type="button"
          data-workspace-mode-chip="true"
          data-workspace-policy-bound={bound ? "true" : "false"}
          aria-expanded={modeOpen}
          title="Workspace isolation"
          onClick={() => {
            setProjectPickerOpen(false);
            setModeOpen((value) => !value);
          }}
          className={cn(
            "flex h-7 shrink-0 items-center gap-1 rounded-panel border border-transparent px-1.5 text-meta transition hover:bg-[rgba(231,229,224,0.08)]",
            bound ? "text-[var(--text-muted)]" : "text-[var(--mode-accent)]",
          )}
        >
          <Shield size={11} />
          {!compact && (
            <span>
              {visiblePolicy
                ? workspaceModeChipLabel(
                    visiblePolicy.isolateMainAgent,
                    visiblePolicy.isolateMutatingSubagents,
                  )
                : "Workspace"}
            </span>
          )}
        </button>
      )}
      {modeOpen && (
        <div
          data-workspace-mode-popover="true"
          className="absolute bottom-9 left-0 z-[90] w-[390px] rounded-overlay border border-[var(--glass-border)] bg-[rgba(16,16,18,0.96)] p-3 shadow-[0_18px_42px_rgba(0,0,0,0.48)] backdrop-blur-[30px]"
        >
          <div className="flex items-start justify-between gap-3">
            <div>
              <div className="text-ui font-semibold text-[var(--text-primary)]">How agents edit your project</div>
              <div className="mt-0.5 text-meta text-[var(--text-muted)]">{modeDescription}</div>
            </div>
            <button type="button" aria-label="Close workspace settings" onClick={() => setModeOpen(false)} className="text-[var(--text-muted)] hover:text-[var(--text-primary)]">
              <X size={13} />
            </button>
          </div>

          {authoritativeMain && visiblePolicy && (
            <div data-workspace-policy-revision={visiblePolicy.revision}>
              <WorkspaceIsolationControls
                policy={visiblePolicy}
                busy={busy}
                bound={bound}
                onChange={(field, value) => void updatePolicyFlag(field, value)}
              />
            </div>
          )}

          {!surfaceSessionId && authoritativeMain && (
            <div className="mt-3 text-meta text-[var(--text-muted)]">
              Changing either setting creates this session and saves your choice.
            </div>
          )}
          {lockedMessage && <div className="mt-3 rounded-control border border-[var(--glass-border)] px-2 py-1.5 text-meta text-[var(--text-secondary)]">{lockedMessage}</div>}

          <div className="mt-3 border-t border-[var(--glass-border)] pt-2 text-meta text-[var(--text-secondary)]">
            <div><span className="text-[var(--text-muted)]">Project: </span>{projectTitle}</div>
            {assignment && (
              <>
                <div data-workspace-base-kind={assignment.placement === "main_isolated" ? "M" : "R"}>
                  <span className="text-[var(--text-muted)]">Main workspace: </span>
                  {assignment.placement === "main_isolated"
                    ? "Private workspace"
                    : assignment.placement === "main_direct"
                      ? "Your project"
                      : assignment.placement === "private_child"
                        ? "Private subagent workspace"
                        : assignment.placement === "shared_parent"
                          ? "Main's shared workspace"
                          : "Assigned workspace"}
                </div>
                <div data-workspace-effective-kind-detail={effectiveKind}>
                  <span className="text-[var(--text-muted)]">Working in now: </span>
                  {assignment.custodyRunSessionId
                    ? "Taken-over subagent workspace"
                    : assignment.placement === "main_isolated"
                      ? "Main's private workspace"
                      : assignment.placement === "main_direct"
                        ? "Your project"
                        : assignment.placement === "private_child"
                          ? "Private subagent workspace"
                          : assignment.placement === "shared_parent"
                            ? "Main's shared workspace"
                            : "Assigned workspace"}
                </div>
              </>
            )}
            {status?.resolution === "blocked" && (
              <div className="mt-1 text-[var(--status-red)]">Workspace assignment blocked: {status.reason ?? "unknown backend refusal"}</div>
            )}
            {statusError && <div className="mt-1 text-[var(--status-red)]">{statusError}</div>}
          </div>

          {mainWorkspace && (
            <div className="mt-3 border-t border-[var(--glass-border)] pt-2" data-main-finalization-state={mainWorkspace.finalizationState}>
              <div className="text-label font-semibold text-[var(--text-primary)]">Main's private workspace</div>
              <div className="text-meta text-[var(--text-muted)]">
                {mainWorkspace.finalizationState === "completed"
                  ? mainWorkspace.finalizationAction === "discard"
                    ? "Main's private changes were discarded."
                    : "Main's changes were applied to your project."
                  : mainWorkspace.finalizationState === "conflict"
                    ? "Some Main changes conflict with your project. Resolve the listed files, then try again."
                    : mainWorkspace.finalizationState === "in_progress"
                      ? mainWorkspace.finalizationAction === "discard"
                        ? "Discarding Main's private changes is in progress. Retrying will resume it."
                        : "Applying Main's changes is in progress. Retrying will resume it."
                      : "When you're ready, apply Main's changes to your project or discard them. Code Dweller will stop you if unfinished subagent work still depends on this workspace."}
              </div>
              {mainWorkspace.conflictPaths.length > 0 && (
                <div className="mt-1 text-meta text-[var(--status-red)]">
                  Conflicts: {mainWorkspace.conflictPaths.join(", ")}
                </div>
              )}
              {mainWorkspace.blockers.length > 0 && (
                <div className="mt-2 rounded-control border border-[rgba(201,76,76,0.5)] px-2 py-1.5 text-meta text-[var(--status-red)]">
                  {mainWorkspace.blockers.map((blocker) => {
                    const ownerRun = blocker.ownerSessionId
                      ? blockerRuns.find((run) => run.sessionId === blocker.ownerSessionId)
                      : null;
                    const canStop = ownerRun ? canStopRun(ownerRun.run.status) : false;
                    const canDiscardResult = ownerRun?.run.status === "ready_for_review";
                    const canDiscardStopped =
                      ownerRun?.run.status === "stopped" || ownerRun?.run.status === "failed";
                    const canDiscardTakeover =
                      blocker.kind === "takeover_custody" && Boolean(activeTakeoverRunId);
                    return (
                      <div
                        key={`${blocker.kind}:${blocker.ownerSessionId ?? ""}:${blocker.resultRevision ?? ""}`}
                        className="flex items-start justify-between gap-2 py-0.5"
                      >
                        <span>{blocker.detail}</span>
                        {(canStop || canDiscardResult || canDiscardStopped || canDiscardTakeover) && (
                          <span className="flex shrink-0 gap-1">
                            {canStop && ownerRun && (
                              <button
                                type="button"
                                data-main-blocker-action="stop"
                                disabled={busy}
                                onClick={() => void runBlockerAction("stop", ownerRun.sessionId)}
                                className="rounded-control px-1.5 py-0.5 text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.06)]"
                              >
                                Stop subagent
                              </button>
                            )}
                            {canDiscardResult && ownerRun && (
                              <button
                                type="button"
                                data-main-blocker-action="discard-result"
                                disabled={busy}
                                onClick={() => void runBlockerAction("discard_result", ownerRun.sessionId)}
                                className="rounded-control px-1.5 py-0.5 text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.06)]"
                              >
                                Discard result
                              </button>
                            )}
                            {canDiscardStopped && ownerRun && (
                              <button
                                type="button"
                                data-main-blocker-action="discard-stopped"
                                disabled={busy}
                                onClick={() => void runBlockerAction("discard_stopped", ownerRun.sessionId)}
                                className="rounded-control px-1.5 py-0.5 text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.06)]"
                              >
                                Discard stopped work
                              </button>
                            )}
                            {canDiscardTakeover && activeTakeoverRunId && (
                              <button
                                type="button"
                                data-main-blocker-action="discard-takeover"
                                disabled={busy}
                                onClick={() => void runBlockerAction("discard_takeover", activeTakeoverRunId)}
                                className="rounded-control px-1.5 py-0.5 text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.06)]"
                              >
                                Discard takeover
                              </button>
                            )}
                          </span>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
              {(mainWorkspace.canIntegrate || mainWorkspace.canDiscard) && (
                <div className="mt-2 flex gap-2">
                  {mainWorkspace.canIntegrate && (
                    <button type="button" data-main-finalization-action="integrate" disabled={busy} onClick={() => void runMainFinalization("integrate")} className="rounded-control px-2 py-1 text-label text-[var(--status-green)] hover:bg-[rgba(255,255,255,0.05)]">
                      Apply Main changes to project
                    </button>
                  )}
                  {mainWorkspace.canDiscard && (
                    <button type="button" data-main-finalization-action="discard" disabled={busy} onClick={() => void runMainFinalization("discard")} className="rounded-control px-2 py-1 text-label text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.05)]">
                      Discard Main changes
                    </button>
                  )}
                </div>
              )}
            </div>
          )}

          {finalizationOutcome?.status === "blocked" && finalizationOutcome.blockers.length > 0 && (
            <div className="mt-2 rounded-control border border-[rgba(201,76,76,0.5)] px-2 py-1.5 text-meta text-[var(--status-red)]">
              {finalizationOutcome.blockers.map((blocker) => <div key={`${blocker.kind}:${blocker.ownerSessionId ?? ""}:${blocker.resultRevision ?? ""}`}>{blocker.detail}</div>)}
            </div>
          )}
          {finalizationOutcome?.status === "conflict" && finalizationOutcome.conflictPaths.length > 0 && (
            <div className="mt-2 text-meta text-[var(--status-red)]">Conflicts: {finalizationOutcome.conflictPaths.join(", ")}</div>
          )}
          {actionError && <div role="alert" className="mt-2 text-meta text-[var(--status-red)]">{actionError}</div>}
        </div>
      )}
    </div>
  );
}

/**
 * The composer's change chip. `full` is the technical pending/applied form;
 * `compact` says the same thing as an outcome — "7 files changed" — because
 * the automation view supervises results, not the edit ledger. Both open
 * Live Diff, where the full detail always is.
 */
function DiffReviewChip({ detail = "full" }: { detail?: "compact" | "full" }) {
  const surfaceCodeMode = useCodeModeStoreForSurface();
  const pendingCount = surfaceCodeMode((state) => state.pendingDiffs.length);
  const chatStore = useChatHistoryStoreForSurface();
  const chatSessionId = chatStore(uiModelActionSessionId);
  const runtimeSessionId = chatSessionId;
  const isStreaming = useSessionRuntimeStore((state) => {
    const runtime = runtimeSessionId ? state.bySession[runtimeSessionId] : undefined;
    return Boolean(runtime?.foregroundRequestId && runtime.status !== "idle");
  });
  // Applied counts churn per intermediate rewrite while a run is live; the
  // review chip only reports them once the turn settles into its summary.
  const appliedCount = surfaceCodeMode((state) =>
    isStreaming ? 0 : state.appliedDiffs.length,
  );
  const changedFiles = surfaceCodeMode((state) =>
    new Set([...state.pendingDiffs, ...(isStreaming ? [] : state.appliedDiffs)].map((diff) => diff.path)).size,
  );
  if (pendingCount === 0 && appliedCount === 0) return null;
  const handleClick = () => {
    // Live Diff is its own workspace surface: open it directly rather than
    // opening the viewport and steering it onto a tab that no longer exists.
    if (!chatSessionId) return;
    openLiveDiffSurface(chatSessionId);
  };
  if (detail === "compact") {
    return (
      <button
        type="button"
        data-diff-review-chip="compact"
        data-changed-files={changedFiles}
        title="Review changes in Live Diff"
        onClick={handleClick}
        className="flex shrink-0 items-center gap-1 rounded-panel border border-transparent bg-transparent px-1.5 py-1 text-meta text-[var(--mode-accent)] transition hover:bg-[rgba(var(--mode-accent-rgb),0.09)]"
      >
        <Diff size={11} className="text-[var(--mode-accent)]" />
        <span>{changedFiles} {changedFiles === 1 ? "file" : "files"} changed</span>
      </button>
    );
  }
  return (
    <button
      type="button"
      data-diff-review-chip="true"
      data-pending-count={pendingCount}
      data-applied-count={appliedCount}
      title="Review pending and applied changes in Live Diff"
      onClick={handleClick}
      className="mono flex shrink-0 items-center gap-1 rounded-panel border border-transparent bg-transparent px-1.5 py-1 text-meta text-[var(--mode-accent)] transition hover:bg-[rgba(var(--mode-accent-rgb),0.09)] hover:shadow-[0_0_14px_rgba(231,229,224,0.12)]"
    >
      <Diff size={11} className="text-[var(--mode-accent)]" />
      {pendingCount > 0 && <span className="text-[var(--accent-gold)]">{pendingCount} pending</span>}
      {pendingCount > 0 && appliedCount > 0 && <span className="text-[var(--text-muted)]">·</span>}
      {appliedCount > 0 && <span className="text-[var(--status-green)]">{appliedCount} applied</span>}
    </button>
  );
}

function ModePicker({ mode = "code", onModeChange, compact = false }: { mode?: ChatMode; onModeChange?: (mode: ChatMode) => void; compact?: boolean }) {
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
        className={cn("flex w-max max-w-none items-center gap-1.5 rounded-[var(--r-md)] border px-2 py-1.5 text-left transition", compact && "h-8 w-8 justify-center px-1")}
        style={{
          borderColor: toneAlpha(activeTheme.tone, 0.34),
          background: toneAlpha(activeTheme.tone, 0.1),
          color: toneVar[activeTheme.tone],
        }}
      >
        <Icon size={13} />
        {!compact && <span className="whitespace-nowrap text-body font-semibold">{activeTheme.label}</span>}
        {!compact && <ChevronDown size={10} className={cn("transition-transform", isOpen && "rotate-180")} />}
      </button>
      <AnimatePresence>
        {isOpen && (
          <PopMotion className="absolute bottom-[calc(100%+8px)] right-0 z-50">
            {/* The shared Menu is a glass surface (--glass-bg-strong, 0.72),
                which puts the chat behind it straight through the mode
                descriptions. The other composer pickers all sit on a near-opaque
                panel; an inline background wins over the class either way. */}
            <Menu
              role="menu"
              className="w-[258px] overflow-hidden p-1.5"
              style={{ background: "rgba(16,16,18,0.96)" }}
            >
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
                      <span className="block text-body font-semibold text-[var(--text-primary)]">{option.label}</span>
                      <span className="mt-0.5 block text-meta leading-[1.35] text-[var(--text-secondary)]">
                        {option.description}
                      </span>
                    </span>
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

// Shared composer reasoning control for one agent role. Frontier/subscription
// options come from the per-model catalog (lib/reasoningEfforts.ts); local
// models use the capability their loaded chat template exposes, so each model
// offers exactly what it can honor — native effort values, On/Off for
// boolean-thinking templates, or nothing at all. The selection persists on
// this session's role binding; preferences are only the default until that
// session chooses its own value.
function ReasoningEffortControl({
  role,
  route,
  providerId,
  modelId,
  localCapability = null,
  compact = false,
}: {
  role: "caveman" | "subagent";
  route: string;
  providerId: string;
  modelId: string;
  /** Loaded local template's reasoning control; ignored for non-local routes. */
  localCapability?: LocalReasoningCapability | null;
  compact?: boolean;
}) {
  const [isOpen, setIsOpen] = useState(false);
  const menuRef = useDismissableMenu<HTMLDivElement>(isOpen, () => setIsOpen(false));
  const chatStore = useChatHistoryStoreForSurface();
  const ownerSessionId = chatStore((state) => uiModelActionSessionId(state));
  const storedForSession = chatStore((state) =>
    role === "subagent" ? state.subagentReasoningEffort : state.cavemanReasoningEffort,
  );
  const setReasoningEffort = chatStore((state) => state.setReasoningEffort);
  const [reasoningError, setReasoningError] = useState<string | null>(null);
  const [syncedIdentity, setSyncedIdentity] = useState<string | null>(null);
  const [syncAttempt, setSyncAttempt] = useState(0);

  // A persisted subscription catalog predating capability discovery can
  // legitimately list a model but carry no usable reasoning controls. Fetch
  // the current provider catalog on first use; opening the model picker must
  // not be a prerequisite for the sub-agent's reasoning choices to appear.
  const refreshSubscriptionCapability = useSubscriptionStore((state) => state.refreshModels);
  const subscriptionCatalogHydrated = useSubscriptionStore(
    (state) => state.modelsHydratedByProvider[providerId] === true,
  );
  useEffect(() => {
    if (route !== "subscription" || !providerId || !modelId || subscriptionCatalogHydrated) return;
    void refreshSubscriptionCapability({ providerId }).catch(() => undefined);
  }, [route, providerId, modelId, subscriptionCatalogHydrated, refreshSubscriptionCapability]);
  const refreshFrontierCapabilities = useFrontierStore((state) => state.refresh);
  const frontierCatalogHydrated = useFrontierStore((state) => state.hydrated);
  useEffect(() => {
    if (route !== "frontier" || !providerId || !modelId || frontierCatalogHydrated) return;
    void refreshFrontierCapabilities().catch(() => undefined);
  }, [route, providerId, modelId, frontierCatalogHydrated, refreshFrontierCapabilities]);

  const isLocalRoute = route === "local";
  // Keep the original compact composer picker. Only its option source
  // changes: model-specific values come from the validated capability
  // metadata, not a generic fallback or a model-name guess.
  const catalog = useModelCatalogStore((state) => state.catalog);
  const catalogModel = isLocalRoute
    ? null
    : catalog.modelsByKey[
        canonicalModelKey(
          route === "subscription" ? "subscription" : "frontier",
          providerId,
          modelId,
        )
      ] ?? null;
  const capability = resolveReasoningCapabilityView(route, catalogModel, localCapability, providerId);
  // The existing composer picker offers discrete choices only. A native
  // numeric budget is managed in the Model Control Center, not rendered as
  // new controls in the composer footer.
  const options = capability.control.kind === "level" ? reasoningPickerOptions(capability.options) : [];
  const hasThinkingToggle = options.includes("off") || options.includes("on");
  const firstEffort = options.find((option) => option !== "off" && option !== "on");
  const modelKey = canonicalModelKey(
    route === "local" ? "local" : route === "subscription" ? "subscription" : "frontier",
    route === "local" ? "local" : providerId,
    modelId,
  );
  const routeIdentity = `${ownerSessionId ?? ""}\u0000${role}\u0000${route}\u0000${providerId}\u0000${modelId}`;
  // The Rust model activation has already restored this model's remembered
  // selection (or Auto). Reflect that exact effective value; NEVER take the
  // previous model's session value and write it back under the new model key.
  // A late response from a previous model/session is ignored on cleanup.
  useEffect(() => {
    let live = true;
    setSyncedIdentity(null);
    setReasoningError(null);
    void inferenceGetSessionReasoningEffort(ownerSessionId, role, modelKey).then((value) => {
      if (!live || uiModelActionSessionId(chatStore.getState()) !== ownerSessionId) return;
      chatStore.setState(role === "subagent"
        ? { subagentReasoningEffort: value }
        : { cavemanReasoningEffort: value });
      setSyncedIdentity(routeIdentity);
    }).catch((error) => {
      if (live) setReasoningError(`Could not restore this model's reasoning: ${describeError(error)}`);
    });
    return () => { live = false; };
  }, [ownerSessionId, role, routeIdentity, modelKey, chatStore, syncAttempt]);
  if (options.length === 0) return null;

  const synced = syncedIdentity === routeIdentity;
  const stored = synced ? (storedForSession ?? "") : "";

  // Resolve the stored value against the ACTIVE model's capability before any
  // display: a selection made under a different model can never leak here —
  // the same resolution runs again on the wire.
  const effort: string = isLocalRoute && localCapability
    ? displayLocalReasoningChoice(localCapability, stored)
    : displayReasoningEffort(
        options,
        stored as ReasoningEffort | undefined,
        modelId,
        catalogModel?.defaultReasoningEffort,
      );
  const unavailableSelection = reasoningSelectionForControl(capability.control, effort).kind === "retained-unavailable";
  // Unknown values fall back to the capitalized raw string (mirroring
  // localReasoningLabel), so a custom model's configured levels are offered
  // exactly as configured.
  const labelOf = (value: string): string =>
    isLocalRoute ? localReasoningLabel(value) : reasoningEffortLabel(value, providerId);
  const setEffort = (value: string) => {
    setIsOpen(false);
    setReasoningError(null);
    void setReasoningEffort(role, value, modelKey).catch((error) => setReasoningError(describeError(error)));
  };
  const activeLabel = !synced ? (reasoningError ? "Unavailable" : "Loading") : effort ? `${labelOf(effort)}${unavailableSelection ? " (unavailable)" : ""}` : "Auto";

  return (
    <div className="relative" ref={menuRef}>
      <button
        type="button"
        data-composer-reasoning-picker={role}
        data-composer-reasoning-effort={effort}
        aria-expanded={isOpen}
        aria-haspopup="menu"
        disabled={!synced && !reasoningError}
        onClick={() => setIsOpen((open) => !open)}
        title={reasoningError ?? `Reasoning effort — ${activeLabel}`}
        className={cn("flex h-7 items-center gap-1.5 rounded-panel border border-transparent bg-transparent px-2 transition hover:bg-[rgba(var(--mode-accent-rgb),0.09)] hover:shadow-[0_0_14px_rgba(var(--mode-accent-rgb),0.14)]", compact && "w-7 justify-center px-1")}
      >
        <Brain size={12} className="shrink-0 text-[var(--text-secondary)]" />
        {!compact && <span className="mono text-meta font-semibold text-[var(--text-secondary)]">{activeLabel}</span>}
      </button>
      <AnimatePresence>
        {isOpen && (
          <PopMotion className="absolute bottom-[calc(100%+8px)] right-0 z-50">
            <div
              role="menu"
              className="w-[245px] rounded-surface border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[28px]"
            >
              <div className="mono px-2 py-1 text-label font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                Reasoning
              </div>
              <button type="button" role="menuitemradio" aria-checked={effort === ""}
                data-reasoning-option="auto" onClick={() => setEffort("")}
                disabled={!synced}
                title={reasoningAutoDescription(route)}
                className="flex w-full items-center justify-between rounded-panel px-2.5 py-1.5 text-left text-ui font-semibold text-[var(--text-secondary)] transition hover:bg-[rgba(255,255,255,0.04)]">
                <span className="flex flex-col gap-0.5"><span>Auto</span><span className="text-meta font-normal text-[var(--text-muted)]">{reasoningAutoDescription(route)}</span></span>
                {effort === "" && <StatusDot tone="green" size={5} />}
              </button>
              {unavailableSelection && (
                <div role="status" className="px-2 py-1 text-meta text-[var(--status-amber)]">Saved {labelOf(effort)} is unavailable. Choose Auto or a supported level.</div>
              )}
              {reasoningError && <div role="alert" className="px-2 py-1 text-meta text-[var(--status-red)]">
                {reasoningError}
                <button type="button" onClick={() => setSyncAttempt((attempt) => attempt + 1)} className="mt-1 block text-[var(--mode-accent)] underline">Retry reasoning sync</button>
              </div>}
              {options.map((value) => {
                const selected = value === effort;
                const description = reasoningToggleDescription(value, route);
                return (
                  <div key={value}>
                    {hasThinkingToggle && value === options[0] && <div className="border-t border-[var(--glass-border)] px-2 pt-2 pb-1 mono text-micro uppercase tracking-wider text-[var(--text-muted)]">Thinking mode</div>}
                    {value === firstEffort && <div className="border-t border-[var(--glass-border)] px-2 pt-2 pb-1 mono text-micro uppercase tracking-wider text-[var(--text-muted)]">Reasoning effort</div>}
                    <button
                      type="button"
                      disabled={!synced}
                      role="menuitemradio"
                      aria-checked={selected}
                      data-reasoning-option={value}
                      onClick={() => setEffort(value)}
                      title={description ?? undefined}
                      className={cn(
                        "flex w-full items-center justify-between rounded-panel px-2.5 py-1.5 text-left text-ui font-semibold transition hover:bg-[rgba(255,255,255,0.04)]",
                        selected ? "text-[var(--mode-accent)]" : "text-[var(--text-secondary)]",
                      )}
                    >
                      <span className="flex flex-col gap-0.5"><span>{labelOf(value)}</span>{description && <span className="text-meta font-normal text-[var(--text-muted)]">{description}</span>}</span>
                      {selected && <StatusDot tone="green" size={5} />}
                    </button>
                  </div>
                );
              })}
            </div>
          </PopMotion>
        )}
      </AnimatePresence>
    </div>
  );
}

// Fast-mode indicator: shown beside the reasoning control only while fast mode
// is actually running — the bound model is marked and its route has a tier.
// The switch itself is the ⚡ on that model's picker row. Clicking this unmarks
// the model, the one action that makes sense from a lit indicator.
function FastModeIndicator({ model }: { model: CanonicalModel }) {
  const toggleFastModel = useFastModelsStore((state) => state.toggleModel);
  const label = "Fast mode on — faster output at a higher per-token price. Click to turn off.";
  return (
    <button
      type="button"
      data-composer-fast-mode="on"
      aria-label={label}
      title={label}
      onClick={() => void toggleFastModel(model)}
      className="flex h-7 w-5 items-center justify-center text-[var(--accent-gold)]"
    >
      <Zap size={12} className="shrink-0" fill="currentColor" />
    </button>
  );
}

// Main-agent reasoning control next to the model picker, with the fast-mode
// indicator beside it while fast mode is running.
function ReasoningPicker({ compact = false }: { compact?: boolean }) {
  const chatStore = useChatHistoryStoreForSurface();
  const ownerSessionId = chatStore((state) => uiModelActionSessionId(state));
  const status = useActiveModelStatus(ownerSessionId);
  const route = status?.route ?? "local";
  const fastModel = useRunningFastModel(route, status?.providerId, status?.modelId);
  if (!status?.loaded || !status.modelId) return null;
  // A delegated run INHERITS its reasoning at creation and OWNS it afterwards.
  // The control used to render read-only on every worker surface, on the
  // grounds that the parent's sub-agent configuration was the authority. It is
  // the authority for the initial value only — the spawn seeds the run's own
  // `cavemanReasoningEffort`/`subagentReasoningEffort` and the run is an
  // ordinary session from there. Locking it left the user unable to change a
  // value that is already stored on, and read from, this session alone.
  //
  // Permission posture is genuinely inherited and stays read-only; that is a
  // different contract and lives on its own control.
  const reasoning = (
    <ReasoningEffortControl
      role="caveman"
      route={route}
      providerId={status.providerId ?? ""}
      modelId={status.modelId}
      localCapability={status.localReasoning ?? null}
      compact={compact}
    />
  );
  return <WithFastModeIndicator model={fastModel}>{reasoning}</WithFastModeIndicator>;
}

/** The catalog model a role's route is bound to, when that model is marked
 *  fast and its route has a tier — i.e. when fast mode is actually running
 *  for that role. Main agent and sub-agent each ask about their own model. */
function useRunningFastModel(
  route: string,
  providerId: string | null | undefined,
  modelId: string | null | undefined,
): CanonicalModel | undefined {
  const catalog = useModelCatalogStore((state) => state.catalog);
  const fastModels = useFastModelsStore((state) => state.fastModels);
  if (route === "local" || !modelId) return undefined;
  const model = catalog.modelsByKey[
    canonicalModelKey(route === "subscription" ? "subscription" : "frontier", providerId ?? "", modelId)
  ];
  return model?.supportsFast === true && fastModels.has(model.key) ? model : undefined;
}

/** A role's reasoning control, with the lit ⚡ beside it while that role's
 *  model runs fast. One grid cell either way, so the row keeps its columns. */
function WithFastModeIndicator({ model, children }: { model: CanonicalModel | undefined; children: ReactNode }) {
  if (!model) return <>{children}</>;
  return (
    <div className="flex items-center">
      {children}
      <FastModeIndicator model={model} />
    </div>
  );
}

// Sub-agent model pill: appears left of the model picker whenever sub-agents
// run on their own model (mirrors the top-right role-aware indicator), with
// its own reasoning control when that route accepts reasoning effort.
function SubAgentModelPill({ compact = false }: { compact?: boolean }) {
  const chatStore = useChatHistoryStoreForSurface();
  const ownerSessionId = chatStore((state) => uiModelActionSessionId(state));
  const status = useActiveModelStatus(ownerSessionId);
  const subagentModelId = status?.subagentModelId ?? null;
  // One canonical presentation for label and logo — a local route is not a
  // brand, so the sub-agent shows the same mark as everywhere else.
  const presentation = useModelPresentation(subagentModelId);
  const subagentRoute = status?.subagentRoute ?? "local";
  const subagentProviderId = status?.subagentProviderId ?? "";
  const subagentFastModel = useRunningFastModel(subagentRoute, subagentProviderId, subagentModelId);
  if (!subagentModelId) return null;
  const subagentLogo = activeModelLogo(presentation, subagentRoute, subagentProviderId || null, "Local");
  return (
    <>
      {/* The sub-agent runs beneath the main agent, so its pill sits under the
          picker rather than beside it, indented by the width of a logo. */}
      <div
        data-composer-subagent-model-id={subagentModelId}
        data-composer-subagent-model-route={subagentRoute}
        title={subagentModelId}
        className={cn("flex h-7 max-w-[260px] items-center justify-end gap-1.5 justify-self-end rounded-panel border border-transparent bg-transparent px-2", compact && "w-7 justify-center px-1")}
      >
        <ProviderLogo
          logoKey={subagentLogo.logoKey}
          providerLabel={subagentLogo.providerLabel}
          size="sm"
        />
        {!compact && <span className="mono shrink-0 text-label font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">sub-agent</span>}
        {!compact && (
          <span className="mono min-w-0 truncate text-meta font-semibold text-[var(--text-secondary)]">
            {presentation?.label}
          </span>
        )}
      </div>
      <WithFastModeIndicator model={subagentFastModel}>
        <ReasoningEffortControl
          role="subagent"
          route={subagentRoute}
          providerId={subagentProviderId}
          modelId={subagentModelId}
          localCapability={status?.subagentLocalReasoning ?? null}
          compact={compact}
        />
      </WithFastModeIndicator>
      {/* Keeps the context ring's column empty on this row. */}
      <span aria-hidden />
    </>
  );
}

// Composer model picker: one canonical catalog drives the composer and MCC.
// The catalog is global, while the selected model binding remains owned by the
// visible chat session in the existing inference route.
function ModelPicker({ compact = false }: { compact?: boolean }) {
  const [isOpen, setIsOpen] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [roleChoice, setRoleChoice] = useState<{ model: CanonicalModel; kind: "local" | "frontier" } | null>(null);
  const chatStore = useChatHistoryStoreForSurface();
  const ownerSessionId = chatStore((state) => uiModelActionSessionId(state));
  const fastModels = useFastModelsStore((state) => state.fastModels);
  const toggleFastModel = useFastModelsStore((state) => state.toggleModel);
  const hydrateFastModels = useFastModelsStore((state) => state.hydrate);
  useEffect(() => {
    void hydrateFastModels();
  }, [hydrateFastModels]);
  useActiveModelPoller(ownerSessionId);

  const status = useActiveModelStatus(ownerSessionId);
  const refreshActive = useActiveModelStore((state) => state.refresh);
  const localState = useModelControlStore((state) => state.state);
  const refreshLocal = useModelControlStore((state) => state.refresh);
  const selectLocalModel = useModelControlStore((state) => state.selectModel);
  const loadSelectedModel = useModelControlStore((state) => state.loadSelectedModel);
  const updateProfile = useModelControlStore((state) => state.updateProfile);
  const frontierProviders = useFrontierStore((state) => state.providers);
  const frontierHydrated = useFrontierStore((state) => state.hydrated);
  const refreshFrontier = useFrontierStore((state) => state.refresh);
  const subscriptionState = useSubscriptionStore((state) => state);
  const refreshSubscription = useSubscriptionStore((state) => state.refresh);
  const refreshSubscriptionModels = useSubscriptionStore((state) => state.refreshModels);
  const favorites = useFavoritesStore((state) => state.favorites);
  const toggleModelFavorite = useFavoritesStore((state) => state.toggleModel);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName?.trim() || "Caveman");

  // The picker reads the shared catalog rather than building a second one. It
  // used to do both — a local memo it rendered from, plus a write into the
  // store the MCC also writes — so the two could describe different worlds, and
  // a provider only one of them knew about appeared and disappeared depending
  // on which component rendered last.
  const catalog = useModelCatalogStore((state) => state.catalog);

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

  // An assigned local model may intentionally remain unloaded until needed.
  // Render its saved session selection without pretending that `loaded` is
  // true; the runtime still controls whether inference can execute.
  const activeModelKey = status?.modelId
    ? status.route === "local"
      ? canonicalModelKey("local", "local", status.modelId)
      : status.route === "subscription"
        ? canonicalModelKey("subscription", status.providerId ?? "chatgpt", status.modelId)
        : canonicalModelKey("frontier", status.providerId ?? "openai", status.modelId)
    : null;

  const toggle = () => {
    const next = !isOpen;
    setIsOpen(next);
    setRoleChoice(null);
    setError(null);
    if (next) {
      if (!localState) void refreshLocal(false).catch(() => undefined);
      void refreshFrontier().catch(() => undefined);
      void refreshSubscription().catch(() => undefined);
      void refreshSubscriptionModels().catch(() => undefined);
      void refreshSubscription({ providerId: "xai" }).catch(() => undefined);
      void refreshSubscriptionModels({ providerId: "xai" }).catch(() => undefined);
      // An unconnected account has no catalog credential. Refresh its status
      // first, rather than issuing a request that raises an unrelated toast.
      void refreshSubscription({ providerId: "claude-subscription" })
        .then((claude) => {
          if (claude?.connected && !claude.needsReauth && !claude.pendingAuth) {
            return refreshSubscriptionModels({ providerId: "claude-subscription" });
          }
        })
        .catch(() => undefined);
      void refreshActive(ownerSessionId);
    }
  };

  const chooseModel = (model: CanonicalModel) => {
    if (model.availability !== "available") {
      setError(`${model.label} is ${model.availability}; connect or load it before selecting it.`);
      return;
    }
    setError(null);
    setRoleChoice({ model, kind: model.kind === "local" ? "local" : "frontier" });
  };

  const chooseRole = async (role: ComposerModelRole) => {
    if (!roleChoice) return;
    const model = roleChoice.model;
    setBusyKey(model.key);
    setError(null);
    try {
      const actionSessionId = await ensureUiModelActionSessionId(chatStore);
      if (model.kind === "local") {
        await selectLocalModel(model.modelId);
        updateProfile({ role });
        await loadSelectedModel(actionSessionId);
      } else if (model.kind === "subscription") {
        await inferenceActivateSubscriptionModel(model.modelId, role, model.providerId, actionSessionId);
      } else {
        await inferenceActivateFrontierModel(model.providerId, model.modelId, model.contextMax ?? 128000, role, actionSessionId);
      }
      await refreshActive(actionSessionId);
      invalidateSessionCatalog();
      setRoleChoice(null);
      setIsOpen(false);
    } catch (caught) {
      setError(describeError(caught));
    } finally {
      setBusyKey(null);
    }
  };

  const unbindSession = async () => {
    if (!ownerSessionId || busyKey) return;
    setBusyKey("__unbind__");
    setError(null);
    try {
      await useActiveModelStore.getState().unbind(ownerSessionId);
      invalidateSessionCatalog();
      setRoleChoice(null);
      setIsOpen(false);
    } catch (caught) {
      setError(describeError(caught));
    } finally {
      setBusyKey(null);
    }
  };

  return (
    <ComposerModelPicker
      models={catalog.models}
      compact={compact}
      activeModelKey={activeModelKey}
      open={isOpen}
      error={error}
      busyKey={busyKey}
      roleChoice={roleChoice}
      roleLabels={{ caveman: agentName, subagent: "Sub-agent" }}
      onToggle={toggle}
      onClose={() => { setIsOpen(false); setRoleChoice(null); }}
      onSelect={chooseModel}
      onToggleFavorite={toggleModelFavorite}
      onCancelRoleChoice={() => setRoleChoice(null)}
      onChooseRole={(role) => void chooseRole(role)}
      onUnbindSession={ownerSessionId && activeModelKey ? () => void unbindSession() : undefined}
      isModelFast={(model) => fastModels.has(model.key)}
      onToggleFastMode={(model) => void toggleFastModel(model)}
    />
  );
}

// Kept temporarily as a source-compatible fallback for callers outside the
// composer while the canonical picker is rolled through the rest of the UI.
function LegacyModelPicker() {
  const pickerStore = useFocusedSessionStore();
  const [isOpen, setIsOpen] = useState(false);
  const menuRef = useDismissableMenu<HTMLDivElement>(isOpen, () => setIsOpen(false));
  // App chrome: it shows and rebinds the model of the session on screen.
  const pickerSessionId = pickerStore((state) => uiModelActionSessionId(state));
  useActiveModelPoller(pickerSessionId);

  const status = useActiveModelStatus(pickerSessionId);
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
  const claudeSubModels = useSubscriptionStore((state) => state.modelsByProvider["claude-subscription"] ?? EMPTY_SUBSCRIPTION_MODELS);
  const claudeSubStatus = useSubscriptionStore((state) => state.statusesByProvider["claude-subscription"] ?? null);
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
  const [pickerQuery, setPickerQuery] = useState("");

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
  const claudeSubscriptionConnected = Boolean(claudeSubStatus?.connected);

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
    setPickerQuery("");
    if (next) {
      setError(null);
      if (models.length === 0) void refreshModels(false).catch(() => undefined);
      void refreshSub();
      void refreshSubModels();
      void refreshSub({ providerId: "xai" });
      void refreshSubModels({ providerId: "xai" });
      void refreshSub({ providerId: "claude-subscription" });
      void refreshSubModels({ providerId: "claude-subscription" });
      void refreshActive(pickerSessionId);
      void refreshFrontier();
    }
  };

  const loadLocalWithRole = async (id: string, role: "caveman" | "subagent" | "both") => {
    setBusy(id);
    setError(null);
    setRoleChoiceFor(null);
    try {
      const actionSessionId = await ensureUiModelActionSessionId(pickerStore);
      await selectModel(id);
      // Persist the chosen role into the profile before launching, same as the MCC.
      updateProfile({ role });
      await loadSelectedModel(actionSessionId);
      await refreshActive(actionSessionId);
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
    // This picker acts on the session the focused surface is showing.
    const modelActionSessionId = uiModelActionSessionId(pickerStore.getState());
    setBusy(frf.fmId);
    setError(null);
    try {
      const actionSessionId = modelActionSessionId ?? await ensureUiModelActionSessionId(pickerStore);
      if (frf.kind === "subscription") {
        await inferenceActivateSubscriptionModel(frf.modelId, role, frf.providerId, actionSessionId);
      } else {
        await inferenceActivateFrontierModel(frf.providerId, frf.modelId, frf.contextWindow, role, actionSessionId);
      }
      await refreshActive(actionSessionId);
      setIsOpen(false);
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : "Failed to activate model.");
    } finally {
      setBusy(null);
    }
  };

  const normalizedPickerQuery = pickerQuery.trim().toLowerCase();
  const matchesPickerQuery = (...names: string[]) =>
    !normalizedPickerQuery || names.some((name) => name.toLowerCase().includes(normalizedPickerQuery));
  const filteredLocalModels = localModels.filter((m) => matchesPickerQuery(m.name, m.id));
  const filteredSubModels = sortedSubModels.filter((m) => matchesPickerQuery(m.label));
  const filteredXaiSubModels = xaiSubModels.filter((m) => matchesPickerQuery(m.label));
  const filteredClaudeSubModels = claudeSubModels.filter((m) => matchesPickerQuery(m.label));
  const filteredApiFrontierModels = apiFrontierModels.filter((m) => matchesPickerQuery(m.name));

  // Pull favorited entries out of their per-section lists into one pinned
  // group at the top, instead of just bubbling them to the top *within* each
  // section — mirrors what "Favorites" should mean across a mixed picker.
  const favoriteLocalModels = filteredLocalModels.filter((m) => favorites.has(m.id));
  const nonFavoriteLocalModels = filteredLocalModels.filter((m) => !favorites.has(m.id));
  const favoriteSubModels = filteredSubModels.filter((m) => favorites.has(`sub:${m.id}`));
  const nonFavoriteSubModels = filteredSubModels.filter((m) => !favorites.has(`sub:${m.id}`));
  const hasFavorites = favoriteLocalModels.length > 0 || favoriteSubModels.length > 0;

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
        className="flex h-7 max-w-[180px] items-center gap-1.5 rounded-panel border border-transparent bg-transparent px-2 transition hover:bg-[rgba(var(--mode-accent-rgb),0.09)] hover:shadow-[0_0_14px_rgba(var(--mode-accent-rgb),0.14)]"
      >
        <Cpu size={12} className="shrink-0" style={{ color: tone }} />
        {mainExclusive && (
          <span className="mono shrink-0 text-label font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">
            {agentName}
          </span>
        )}
        <span className="mono min-w-0 truncate text-meta font-semibold" style={{ color: tone }}>
          {label}
        </span>
      </button>
      <AnimatePresence>
        {isOpen && (
          <PopMotion className="absolute bottom-[calc(100%+8px)] left-0 z-50">
            <div
              role="menu"
              className="max-h-[360px] w-[280px] overflow-auto rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[28px]"
            >
          {error && <div className="px-3 py-2 text-meta font-semibold text-[var(--status-red)]">{error}</div>}

          {roleChoiceFor && (
            <div className="p-1.5">
              <button
                type="button"
                onClick={() => setRoleChoiceFor(null)}
                className="mono mb-1 flex items-center gap-1 px-2 py-1 text-label font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
              >
                ‹ Load for…
              </button>
              <div className="mono truncate px-2 pb-2 text-meta text-[var(--text-secondary)]">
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
                  className="mb-1 w-full rounded-surface px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50"
                >
                  <div className="flex items-center gap-2">
                    <span className="text-ui font-semibold text-[var(--text-primary)]">{opt.label}</span>
                    {busy === roleChoiceFor && <span className="mono text-label text-[var(--text-muted)]">loading…</span>}
                  </div>
                  <div className="mono mt-0.5 text-label text-[var(--text-muted)]">{opt.desc}</div>
                </button>
              ))}
            </div>
          )}

          {frontierRoleFor && (
            <div className="p-1.5">
              <button
                type="button"
                onClick={() => setFrontierRoleFor(null)}
                className="mono mb-1 flex items-center gap-1 px-2 py-1 text-label font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
              >
                ‹ Activate for…
              </button>
              <div className="mono truncate px-2 pb-2 text-meta text-[var(--text-secondary)]">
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
                  className="mb-1 w-full rounded-surface px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50"
                >
                  <div className="flex items-center gap-2">
                    <span className="text-ui font-semibold text-[var(--text-primary)]">{opt.label}</span>
                    {busy === frontierRoleFor.fmId && <span className="mono text-label text-[var(--text-muted)]">activating…</span>}
                  </div>
                  <div className="mono mt-0.5 text-label text-[var(--text-muted)]">{opt.desc}</div>
                </button>
              ))}
            </div>
          )}

          {!roleChoiceFor && !frontierRoleFor && (<>
          <label className="mx-1.5 mb-1.5 flex h-8 items-center gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.34)] px-2.5">
            <Search size={11} className="shrink-0 text-[var(--text-muted)]" />
            <input
              value={pickerQuery}
              onChange={(event) => setPickerQuery(event.currentTarget.value)}
              onClick={(e) => e.stopPropagation()}
              placeholder="Search models..."
              className="mono min-w-0 flex-1 border-0 bg-transparent text-meta text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </label>
          {hasFavorites && (
            <>
              <div className="mono px-3 pb-1 pt-1 text-label font-semibold uppercase tracking-[1.2px] text-[var(--accent-gold)] opacity-80">
                Favorites
              </div>
              {favoriteLocalModels.map((model) => {
                const selected = activeRoute === "local" && loaded && activeId.replace(/\\/g, "/") === model.id.replace(/\\/g, "/");
                const isBusy = busy === model.id;
                return (
                  <div key={`fav-local-${model.id}`} className="group relative flex items-center">
                    <button
                      type="button"
                      role="menuitemradio"
                      aria-checked={selected}
                      disabled={Boolean(busy)}
                      onClick={() => setRoleChoiceFor(model.id)}
                      className={cn(
                        "flex min-w-0 flex-1 items-center gap-2 rounded-surface px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                        selected && "bg-[rgba(255,255,255,0.045)]",
                      )}
                    >
                      <Cpu size={13} className="shrink-0" style={{ color: toneVar.gold }} />
                      <span className="mono min-w-0 flex-1 truncate text-ui font-semibold text-[var(--text-primary)]">{model.name}</span>
                      {isBusy ? (
                        <span className="mono text-label text-[var(--text-muted)]">loading…</span>
                      ) : (
                        selected && <StatusDot tone="green" size={6} />
                      )}
                    </button>
                    <button
                      type="button"
                      onClick={(e) => { e.stopPropagation(); toggleFavorite(model.id); }}
                      className="absolute right-2 flex h-5 w-5 shrink-0 items-center justify-center rounded-control opacity-100 transition"
                      title="Remove from favorites"
                    >
                      <Star size={11} fill="var(--accent-gold)" stroke="var(--accent-gold)" />
                    </button>
                  </div>
                );
              })}
              {favoriteSubModels.map((model) => {
                const selected = activeRoute === "subscription" && status?.providerId === "chatgpt" && loaded && activeId === model.id;
                const isBusy = busy === `sub:chatgpt:${model.id}`;
                return (
                  <div key={`fav-sub-${model.id}`} className="group relative flex items-center">
                    <button
                      type="button"
                      role="menuitemradio"
                      aria-checked={selected}
                      disabled={Boolean(busy)}
                      onClick={() => selectSubscription("chatgpt", model.id, model.label, model.context_window ?? 128000)}
                      className={cn(
                        "flex min-w-0 flex-1 items-center gap-2 rounded-surface px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                        selected && "bg-[rgba(255,255,255,0.045)]",
                      )}
                    >
                      <MessageCircle size={13} className="shrink-0" style={{ color: toneVar.accent }} />
                      <span className="mono min-w-0 flex-1 truncate text-ui font-semibold text-[var(--text-primary)]">{model.label}</span>
                      {isBusy ? (
                        <span className="mono text-label text-[var(--text-muted)]">activating…</span>
                      ) : (
                        selected && <StatusDot tone="accent" size={6} />
                      )}
                    </button>
                    <button
                      type="button"
                      onClick={(e) => { e.stopPropagation(); toggleFavorite(`sub:${model.id}`); }}
                      className="absolute right-2 flex h-5 w-5 shrink-0 items-center justify-center rounded-control opacity-100 transition"
                      title="Remove from favorites"
                    >
                      <Star size={11} fill="var(--accent-gold)" stroke="var(--accent-gold)" />
                    </button>
                  </div>
                );
              })}
            </>
          )}
          <div className="mono px-3 pb-1 pt-2 text-label font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
            Local Models
          </div>
          {nonFavoriteLocalModels.length === 0 ? (
            <div className="px-3 pb-2 text-meta text-[var(--text-muted)]">
              {localModels.length === 0 ? "No local GGUF models found." : favoriteLocalModels.length > 0 ? "All matches favorited above." : "No matches."}
            </div>
          ) : (
            nonFavoriteLocalModels.map((model) => {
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
                      "flex min-w-0 flex-1 items-center gap-2 rounded-surface px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                      selected && "bg-[rgba(255,255,255,0.045)]",
                    )}
                  >
                    <Cpu size={13} className="shrink-0" style={{ color: toneVar.gold }} />
                    <span className="mono min-w-0 flex-1 truncate text-ui font-semibold text-[var(--text-primary)]">{model.name}</span>
                    {isBusy ? (
                      <span className="mono text-label text-[var(--text-muted)]">loading…</span>
                    ) : (
                      selected && <StatusDot tone="green" size={6} />
                    )}
                  </button>
                  <button
                    type="button"
                    onClick={(e) => { e.stopPropagation(); toggleFavorite(model.id); }}
                    className={cn(
                      "absolute right-2 flex h-5 w-5 shrink-0 items-center justify-center rounded-control transition",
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
              <div className="mono px-3 pb-1 pt-3 text-label font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                ChatGPT Subscription
              </div>
              {nonFavoriteSubModels.length === 0 ? (
                <div className="px-3 pb-2 text-meta text-[var(--text-muted)]">
                  {subModels.length === 0 ? "No subscription models available." : favoriteSubModels.length > 0 ? "All matches favorited above." : "No matches."}
                </div>
              ) : (
                nonFavoriteSubModels.map((model) => {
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
                          "flex min-w-0 flex-1 items-center gap-2 rounded-surface px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                          selected && "bg-[rgba(255,255,255,0.045)]",
                        )}
                      >
                        <MessageCircle size={13} className="shrink-0" style={{ color: toneVar.accent }} />
                        <span className="mono min-w-0 flex-1 truncate text-ui font-semibold text-[var(--text-primary)]">{model.label}</span>
                        {isBusy ? (
                          <span className="mono text-label text-[var(--text-muted)]">activating…</span>
                        ) : (
                          selected && <StatusDot tone="accent" size={6} />
                        )}
                      </button>
                      <button
                        type="button"
                        onClick={(e) => { e.stopPropagation(); toggleFavorite(`sub:${model.id}`); }}
                        className={cn(
                          "absolute right-2 flex h-5 w-5 shrink-0 items-center justify-center rounded-control transition",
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
          {xaiSubscriptionConnected && filteredXaiSubModels.length > 0 && (
            <>
              <div className="mono px-3 pb-1 pt-3 text-label font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                Grok Subscription
              </div>
              {filteredXaiSubModels.map((model) => {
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
                      "mb-0.5 w-full rounded-surface px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                      selected && "bg-[rgba(255,255,255,0.045)]",
                    )}
                  >
                    <div className="flex items-center gap-2">
                      <MessageCircle size={13} className="shrink-0" style={{ color: toneVar.gold }} />
                      <span className="mono min-w-0 flex-1 truncate text-ui font-semibold text-[var(--text-primary)]">{model.label}</span>
                      {isBusy ? <span className="mono text-label text-[var(--text-muted)]">activating...</span> : selected && <StatusDot tone="gold" size={6} />}
                    </div>
                  </button>
                );
              })}
            </>
          )}
          {claudeSubscriptionConnected && filteredClaudeSubModels.length > 0 && (
            <>
              <div className="mono px-3 pb-1 pt-3 text-label font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
                Claude Pro/Max
              </div>
              {filteredClaudeSubModels.map((model) => {
                const selected = activeRoute === "subscription" && status?.providerId === "claude-subscription" && loaded && activeId === model.id;
                const isBusy = busy === `sub:claude-subscription:${model.id}`;
                return (
                  <button
                    key={`claude-subscription:${model.id}`}
                    type="button"
                    data-model-picker-subscription={model.id}
                    role="menuitemradio"
                    aria-checked={selected}
                    disabled={Boolean(busy)}
                    onClick={() => selectSubscription("claude-subscription", model.id, model.label, model.context_window ?? 1000000)}
                    className={cn(
                      "mb-0.5 w-full rounded-surface px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                      selected && "bg-[rgba(255,255,255,0.045)]",
                    )}
                  >
                    <div className="flex items-center gap-2">
                      <MessageCircle size={13} className="shrink-0" style={{ color: toneVar.amber }} />
                      <span className="mono min-w-0 flex-1 truncate text-ui font-semibold text-[var(--text-primary)]">{model.label}</span>
                      {isBusy ? <span className="mono text-label text-[var(--text-muted)]">activating...</span> : selected && <StatusDot tone="amber" size={6} />}
                    </div>
                  </button>
                );
              })}
            </>
          )}
          {filteredApiFrontierModels.length > 0 && (
            <>
              <div className="mono px-3 pb-1 pt-3 text-label font-semibold uppercase tracking-[1.2px] text-[var(--mode-accent)] opacity-80">
                Frontier API
              </div>
              {filteredApiFrontierModels.map((model) => {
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
                      "mb-0.5 w-full rounded-surface px-3 py-2 text-left transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                      selected && "bg-[rgba(255,255,255,0.045)]",
                    )}
                  >
                    <div className="flex items-center gap-2">
                      <Sparkles size={13} className="shrink-0" style={{ color: toneVar.accent }} />
                      <span className="mono min-w-0 flex-1 truncate text-ui font-semibold text-[var(--text-primary)]">{model.name}</span>
                      {isBusy ? (
                        <span className="mono text-label text-[var(--text-muted)]">activating…</span>
                      ) : (
                        selected && <StatusDot tone="accent" size={6} />
                      )}
                    </div>
                    <div className="mono text-label text-[var(--text-muted)]">{model.providerLabel}</div>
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

void LegacyModelPicker;

function ContextRing({ active = false, onClick, compact = false }: { active?: boolean; onClick?: () => void; compact?: boolean }) {
  const sessionId = useChatHistoryStoreForSurface()((state) => state.sessionId);

  // The SAME per-session state the popover reads. This used to keep its own
  // `useState` and replace it wholesale on every event, so a payload that
  // omitted the working request (every streamed token does) erased it here
  // while the popover's merge preserved it — one instrument, two readings.
  const entry = useSessionContextEntry(sessionId);
  useEffect(() => attachSessionContext(sessionId), [sessionId]);

  const metrics = useMemo(() => {
    const data = entry?.data ?? null;
    const view = data ? resolveContextProjection(data) : null;
    if (!view) return contextRingMetrics(0, 0);
    return contextRingMetrics(view.used, view.max);
  }, [entry]);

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
        compact && "h-7 w-7",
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
          stroke={metrics.color}
          strokeWidth="2.5"
          strokeDasharray={metrics.strokeDasharray}
          strokeDashoffset={metrics.strokeDashoffset}
          strokeLinecap="round"
          transform="rotate(-90 12 12)"
        />
        <text x="50%" y="50%" textAnchor="middle" dominantBaseline="central" fill={metrics.color} fontSize="8" fontFamily="JetBrains Mono" fontWeight="600">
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

function runTone(status: RunStatus): Tone {
  if (status === "failed") return "red";
  if (status === "completed") return "green";
  if (status === "ready_for_review" || status === "waiting_for_parent") return "gold";
  if (status === "working" || status === "correcting") return "accent";
  return "muted";
}

function Dashboard() {
  const preferences = usePreferencesStore((store) => store.preferences);
  const chatSessionId = useFocusedSessionId();
  const runs = useAgentRunStore((store) => agentRunsFor(store, chatSessionId));
  const displayedRuntimeSessionId = useSessionRuntimeStore((state) => state.displayedSessionId);
  const runtimeSessionId = displayedRuntimeSessionId ?? chatSessionId;
  const isStreaming = useSessionRuntimeStore((state) => {
    const runtime = runtimeSessionId ? state.bySession[runtimeSessionId] : undefined;
    return Boolean(runtime?.foregroundRequestId && runtime.status !== "idle");
  });
  const refreshToken = useSessionListRefreshToken();
  const listSessions = listSessionCatalog;
  const loadSessionById = openSessionInFocusedSurface;
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);
  const userName = preferences?.userName?.trim() ?? "";
  const agentName = preferences?.agentName?.trim() || "Caveman";
  const queuedRunCount = runs.filter((session) => isActivelyRunningRun(session.run.status)).length;
  const runClause =
    queuedRunCount > 0 ? ` · ${queuedRunCount} agent${queuedRunCount === 1 ? "" : "s"} working` : "";
  const greeting = dashboardGreeting();
  const recentSession = sessions[0] ?? null;
  const topRuns = runs.slice(0, 3);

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
        subtitle={`· ${agentName} is ${isStreaming ? "working" : "idle"}${runClause}`}
      />
      <div className="absolute bottom-0 left-[var(--app-nav-width)] right-0 top-12 grid grid-cols-[1fr_360px] gap-6 overflow-hidden p-6">
        <div className="flex min-w-0 flex-col gap-4 overflow-auto pr-1">
          <section className="rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-4" data-dashboard-resume>
            <PanelHeader label="resume" right={<ActiveModelIndicator compact sessionId={chatSessionId} />} />
            {recentSession ? (
              <SessionCard session={recentSession} onLoad={() => void loadSessionById(recentSession.sessionId)} />
            ) : (
              <div className="mono rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[rgba(28,28,32,0.28)] px-3 py-5 text-center text-body text-[var(--text-muted)]">
                No saved sessions
              </div>
            )}
            <div className="mt-3 flex items-center justify-between rounded-[var(--r-sm)] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.28)] px-3 py-2">
              <span className="text-body font-semibold text-[var(--text-primary)]">Model status</span>
              <ActiveModelIndicator compact sessionId={chatSessionId} />
            </div>
          </section>
          <section className="rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-4" data-dashboard-agent-runs>
            <PanelHeader label="agent runs" right={<span className="mono text-meta text-[var(--text-muted)]">{runs.length} total</span>} />
            <div className="flex flex-col gap-2">
              {topRuns.length > 0 ? (
                topRuns.map((runSession) => {
                  const meta = { tone: runTone(runSession.run.status), label: runStatusLabel(runSession.run) };
                  return (
                    <div key={runSession.sessionId} className="rounded-[var(--r-sm)] border border-[var(--glass-border)] bg-[rgba(28,28,32,0.34)] px-3 py-2">
                      <div className="flex items-center gap-2">
                        <span className="h-1.5 w-1.5 rounded-full" style={{ background: toneVar[meta.tone] }} />
                        <span className="min-w-0 flex-1 truncate text-body font-semibold text-[var(--text-primary)]">{runSession.run.displayName}</span>
                        <span className="mono text-meta uppercase tracking-[0.6px]" style={{ color: toneVar[meta.tone] }}>{meta.label}</span>
                      </div>
                    </div>
                  );
                })
              ) : (
                <div className="rounded-[var(--r-sm)] border border-dashed border-[var(--glass-border)] px-3 py-4 text-body text-[var(--text-muted)]">
                  No child sessions yet
                </div>
              )}
            </div>
          </section>
        </div>
        <div className="ml-[-4px] flex min-w-0 flex-col gap-5 overflow-hidden border-l border-[var(--glass-border)] pl-6">
          <AgentRunSurface />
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
  const refreshToken = useSessionListRefreshToken();
  const listSessions = listSessionCatalog;
  const loadSessionById = openSessionInFocusedSurface;
  const setOpenDrawer = useSessionUiStore((state) => state.setOpenDrawer);
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);

  useEffect(() => {
    let cancelled = false;
    void Promise.all([
      listSessions(),
      getSessionTrashSettings().catch(() => ({ autoPurgeEnabled: false, autoPurgeDays: 30 as const })),
    ]).then(([nextSessions, trashSettings]) => {
      if (!cancelled) {
        setSessions(
          nextSessions
            .filter((session) => !session.archived && sessionWithinRecencyDays(session, trashSettings.autoPurgeDays))
            .slice(0, 3),
        );
      }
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
        <div className="mono rounded-lg border border-[var(--glass-border)] bg-[rgba(28,28,32,0.24)] px-3 py-4 text-center text-meta tracking-[0.6px] text-[var(--text-muted)]">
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
            className="mono text-meta text-[var(--text-muted)] transition hover:text-[var(--mode-accent)]"
          >
            {right}
          </button>
        ) : (
          <span className="mono text-meta text-[var(--text-muted)]">{right}</span>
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

function ModelCenter({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
  return (
    <ModelControlCenter onOpenSession={async (sessionId) => {
      // Prefer an already rendered chat surface. This also supports incognito
      // session identities, which must never be loaded from the disk catalog.
      const layout = useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
      const openSurface = layout && workspaceSurfaces(layout).find((surface) =>
        surface.kind === "main"
        && uiModelActionSessionId(
          storeRenderedBySurface(sessionSurfaceRoutingId(surface.id))?.getState()
            ?? { sessionId: null, incognito: false, incognitoSessionId: null },
        ) === sessionId);
      if (openSurface) {
        focusWorkstationView(openSurface);
        setActiveView("chat");
        return;
      }
      const session = (await listSessionCatalog()).find((item) => item.sessionId === sessionId);
      if (!session) throw new Error(`The session ${sessionId} is not available to open.`);
      if (session?.run) {
        // Delegated runs belong in their own run surface, not a new Main
        // session tab. Keep the parent workspace and other panes intact.
        const parentId = session.run.parentSessionId;
        await openSessionInWorkstation(parentId);
        await openSessionStore(sessionId);
        openSessionWorkspaceSurface(parentId, {
          id: `subagent:${sessionId}`,
          kind: "subagent",
          title: session.run.displayName,
          resourceId: sessionId,
        });
        const layout = useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
        const surface = layout && workspaceSurfaces(layout).find((item) =>
          item.kind === "subagent" && item.resourceId === sessionId);
        if (!surface) throw new Error(`Could not open the run surface for ${sessionId}`);
        focusWorkstationView(surface);
      } else {
        await openSessionInWorkstation(sessionId);
      }
      setActiveView("chat");
    }} />
  );
}

function SessionsView({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
  const activeSessionId = useFocusedSessionId();
  const refreshToken = useSessionListRefreshToken();
  const createNewSession = createSessionInWorkstation;
  const loadSessionById = openSessionInFocusedSurface;
  const deleteSessionById = deleteSessionFromCatalog;
  const deleteAllSessions = deleteAllSessionsFromCatalog;
  const listSessions = listSessionCatalog;
  const {
    trashedSessions,
    error: trashError,
    refresh: refreshTrash,
    restore: restoreTrash,
    permanentlyDelete: permanentlyDeleteTrash,
    emptyTrash,
  } = useSessionTrash();
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);
  const [query, setQuery] = useState("");
  const [trashOpen, setTrashOpen] = useState(false);
  const [openError, setOpenError] = useState<string | null>(null);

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
    await createNewSession(workspaceRootForNewSession(undefined));
    await reloadSessions();
    setActiveView("chat");
  };

  const handleLoadSession = async (sessionId: string) => {
    await loadSessionById(sessionId);
    const unread = useSessionAttentionStore.getState().unreadForSession(sessionId);
    for (const record of unread) {
      useSessionAttentionStore.getState().markRead(sessionId, record.attentionId);
      await markSessionAttentionRead(sessionId, record.attentionId).catch(() => false);
    }
    setActiveView("chat");
  };

  const handleOpenWorkstation = async (sessionId: string) => {
    setOpenError(null);
    try {
      await openSessionInWorkstation(sessionId);
      setActiveView("chat");
    } catch (error) {
      setOpenError(describeError(error));
    }
  };

  const handleRestoreTrash = async (trashId: string) => {
    setOpenError(null);
    try {
      await restoreTrash(trashId);
      await reloadSessions();
    } catch (error) {
      setOpenError(describeError(error));
    }
  };

  const handlePermanentDeleteTrash = async (session: TrashSessionMetadata) => {
    if (!window.confirm(`Permanently delete "${session.title}"? This cannot be undone.`)) return;
    setOpenError(null);
    try {
      await permanentlyDeleteTrash(session.trashId);
    } catch (error) {
      setOpenError(describeError(error));
    }
  };

  const handleEmptyTrash = async () => {
    if (!trashedSessions.length) return;
    if (!window.confirm(`Permanently delete all ${trashedSessions.length} trashed sessions?`)) return;
    setOpenError(null);
    try {
      await emptyTrash();
    } catch {
      // useSessionTrash owns the actionable error and refreshes the visible list.
    }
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
              className="rounded-panel border border-[rgba(255,91,91,0.34)] px-3 py-1.5 text-ui font-semibold tracking-[0.2px] text-[var(--status-red)]"
            >
              Delete All
            </button>
            <SmallButton tone="accent" filled onClick={handleNewSession}>
              + New Session
            </SmallButton>
          </>
        }
      />
      <div className="absolute bottom-0 left-[var(--app-nav-width)] right-0 top-12 overflow-auto px-6 py-5" data-session-library>
        <div className="mb-[22px] flex items-center gap-3.5">
          <div className="flex h-[38px] w-80 items-center gap-2 rounded-panel border border-[var(--glass-border)] bg-[rgba(22,22,25,0.6)] px-3">
            <Search size={12} className="text-[var(--text-muted)]" />
            <input
              value={query}
              onChange={(event) => setQuery(event.currentTarget.value)}
              placeholder="Search sessions..."
              className="min-w-0 flex-1 border-0 bg-transparent text-body text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </div>
          <div className="flex gap-1.5">
            <SessionFilterPill active>All</SessionFilterPill>
          </div>
          <div className="flex-1" />
          <div className="flex items-center gap-1.5">
            <span className="mono text-meta tracking-[0.4px] text-[var(--text-muted)]">SORT</span>
            <button className="flex items-center gap-1.5 rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.6)] px-2.5 py-1.5 text-ui text-[var(--text-secondary)]">
              Recent <ChevronDown size={9} />
            </button>
          </div>
        </div>

        {openError && <div role="alert" className="mb-3 text-ui text-[var(--status-red)]">{openError}</div>}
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
                onOpenWorkstation={() => void handleOpenWorkstation(session.sessionId)}
                onDelete={(event) => void handleDelete(session, event)}
              />
            ))}
          </div>
          {filtered.length === 0 && (
            <div className="mono rounded-surface border border-[var(--glass-border)] px-4 py-8 text-center text-body tracking-[1px] text-[var(--text-secondary)]">
              No sessions found
            </div>
          )}
        </section>
        <SessionTrashSection
          open={trashOpen}
          trashedSessions={trashedSessions}
          error={trashError}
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
      className="mono rounded-panel border px-3 py-1.5 text-meta font-semibold tracking-[0.4px]"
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
  error,
  onToggle,
  onRestore,
  onPermanentDelete,
  onEmpty,
}: {
  open: boolean;
  trashedSessions: TrashSessionMetadata[];
  error: string | null;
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
          className="flex items-center gap-2 rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.35)] px-2.5 py-1.5 text-left"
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
          className="inline-flex h-8 items-center gap-1.5 rounded-panel border border-[rgba(255,91,91,0.32)] bg-[rgba(255,91,91,0.06)] px-2.5 text-ui font-semibold text-[var(--status-red)] disabled:cursor-not-allowed disabled:opacity-45"
        >
          <Trash2 size={12} /> Empty
        </button>
      </div>
      {error && (
        <div
          role="alert"
          className="mono mb-2.5 rounded-panel border border-[rgba(255,91,91,0.28)] bg-[rgba(255,91,91,0.05)] px-3 py-2 text-meta text-[var(--status-red)]"
        >
          {error}
        </div>
      )}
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
            <div className="mono col-span-3 rounded-surface border border-[var(--glass-border)] px-4 py-7 text-center text-body tracking-[1px] text-[var(--text-secondary)]">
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
      className="flex min-h-[118px] flex-col gap-[7px] rounded-surface border border-[rgba(255,91,91,0.2)] bg-[rgba(54,20,24,0.22)] px-3.5 py-3"
    >
      <div className="flex items-center gap-2">
        <span className="mono text-label font-semibold uppercase tracking-[0.7px] text-[var(--status-red)]">
          Trashed
        </span>
        <span className="mono rounded-hairline border border-[rgba(255,91,91,0.22)] px-1.5 py-px text-micro tracking-[0.3px] text-[var(--text-muted)]">
          {session.approximateSize}
        </span>
        <span className="flex-1" />
        <span title={session.deletedAt} className="mono text-label text-[var(--text-muted)]">
          {formatSessionTimestamp(session.deletedAt)}
        </span>
      </div>
      <div className="line-clamp-2 text-subhead font-medium leading-[1.4] text-[var(--text-primary)]">{session.title}</div>
      <div className="mono line-clamp-2 text-meta leading-[1.45] tracking-[0.3px] text-[var(--text-muted)]">{session.preview}</div>
      <div className="mt-auto flex items-center gap-1.5">
        <button
          type="button"
          data-trash-restore
          onClick={onRestore}
          className="inline-flex h-7 items-center gap-1.5 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.09)] px-2 text-meta font-semibold text-[var(--mode-accent)]"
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
          className="flex h-7 w-7 items-center justify-center rounded-panel text-[var(--status-red)] transition hover:bg-[rgba(255,91,91,0.12)]"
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

function WorkshopView({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
  const load = useWorkshopStore((state) => state.load);
  const lastError = useWorkshopStore((state) => state.lastError);
  const activeTab = useWorkshopStore((state) => state.activeTab);
  const setActiveTab = useWorkshopStore((state) => state.setActiveTab);
  const editorOpen = useWorkshopStore((state) => state.activeTab === "Souls" && Boolean(state.editor));
  const [openDropdown, setOpenDropdown] = useState<string | null>(null);

  useEffect(() => {
    void load();
    ensurePulseSubscription();
  }, [load]);

  return (
    <>
      <header className="absolute left-[var(--app-nav-width)] right-0 top-0 z-10 flex h-[72px] items-center gap-7 bg-[rgba(16,16,18,0.35)] px-6" data-workshop-header>
        <div data-session-title="Cave Workshop" className="min-w-[260px] text-title font-semibold text-[var(--text-primary)]">
          Cave Workshop
        </div>
        <WorkshopTabSwitcher
          activeTab={activeTab}
          onChange={(tab) => {
            setOpenDropdown(null);
            setActiveTab(tab);
          }}
        />
        <span className="mono ml-auto hidden whitespace-nowrap text-meta text-[var(--text-muted)] xl:block">
          identity · schedules · capabilities
        </span>
      </header>
      <div
        id="cave-workshop-panel"
        role="tabpanel"
        aria-labelledby={`cave-workshop-tab-${activeTab.toLowerCase()}`}
        onMouseDown={(event) => {
          const target = event.target as HTMLElement;
          if (!target.closest("[data-dropdown]")) setOpenDropdown(null);
        }}
        // Capped rather than page-wide. A soul card is a filename, one line of
        // description and a tools row; stretched across a 2000px window the
        // description ended a third of the way in and the Edit button sat a
        // screen away from the name it belongs to. The cap is inert once the
        // editor opens and the column is already half the window.
        className="absolute bottom-6 top-[88px] flex max-w-[1180px] flex-col gap-[18px] overflow-auto pr-1 transition-[right] duration-300 ease-out"
        style={{ left: "calc(var(--app-nav-width, 244px) + 32px)", right: editorOpen ? "calc(50% + 18px)" : 24 }}
      >
        {lastError && (
          <div className="rounded-surface border border-[rgba(255,91,91,0.35)] bg-[rgba(255,91,91,0.07)] px-3 py-2 text-body text-[var(--status-red)]">
            {lastError}
          </div>
        )}
        {activeTab === "Souls" && <SoulsSection openDropdown={openDropdown} setOpenDropdown={setOpenDropdown} stacked={editorOpen} />}
        {activeTab === "Pulse" && <PulsesSection setActiveView={setActiveView} />}
        {activeTab === "Skills" && <SkillsSection />}
      </div>
      {activeTab === "Souls" && <SoulEditorPanel />}
    </>
  );
}

function WorkshopTabSwitcher({ activeTab, onChange }: { activeTab: WorkshopTab; onChange: (tab: WorkshopTab) => void }) {
  const tabs: WorkshopTab[] = ["Souls", "Pulse", "Skills"];
  return (
    <div role="tablist" aria-label="Cave Workshop sections" data-workshop-switcher className="flex h-12 shrink-0 items-stretch gap-1 p-1">
      {tabs.map((tab) => (
        <button
          key={tab}
          id={`cave-workshop-tab-${tab.toLowerCase()}`}
          type="button"
          role="tab"
          aria-selected={activeTab === tab}
          aria-controls="cave-workshop-panel"
          data-workshop-tab={tab}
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
      <div className="flex h-8 w-8 items-center justify-center rounded-panel border" style={{ borderColor: toneAlpha(tone, 0.25), background: toneAlpha(tone, 0.08), boxShadow: `0 0 14px ${color}22` }}>
        <Icon size={14} style={{ color }} />
      </div>
      <div className="flex-1">
        <div className="flex items-baseline gap-2.5">
          <span className="text-display font-semibold tracking-[0.2px] text-[var(--text-primary)]">{title}</span>
          <span className="mono text-ui tracking-[0.4px]" style={{ color }}>
            {count}
          </span>
        </div>
        <div className="mono mt-0.5 text-meta tracking-[0.25px] text-[var(--text-muted)]">{subtitle}</div>
      </div>
      {newLabel && (
        <button onClick={onNew} className="flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-ui font-semibold tracking-[0.2px]" style={{ borderColor: toneAlpha(tone, 0.3), background: toneAlpha(tone, 0.06), color }}>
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
        <div className="mb-2.5 flex flex-col gap-2 rounded-overlay border border-[rgba(201,168,76,0.3)] bg-[rgba(22,22,25,0.45)] px-4 py-3">
          <input
            value={newName}
            onChange={(event) => setNewName(event.target.value)}
            placeholder="soul name (becomes NAME.md in cavemen/)"
            className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-body text-[var(--text-primary)] outline-none"
          />
          <input
            value={newDescription}
            onChange={(event) => setNewDescription(event.target.value)}
            placeholder="one-line description (optional)"
            className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-body text-[var(--text-primary)] outline-none"
          />
          <div className="flex justify-end gap-2">
            <button onClick={() => setCreating(false)} className="rounded-lg border border-[var(--border)] bg-transparent px-3 py-1.5 text-ui text-[var(--text-secondary)]">Cancel</button>
            <button
              onClick={() => void submitCreate()}
              disabled={!newName.trim() || createBusy}
              className="rounded-lg border-0 bg-[var(--accent-gold)] px-3 py-1.5 text-ui font-semibold text-[var(--bg-base)] disabled:opacity-40"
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
          <div className="rounded-overlay border border-dashed border-[var(--glass-border)] px-4 py-4 text-body text-[var(--text-muted)]">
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
  const versions = useWorkshopStore((state) => state.soulVersions[soul.id]);
  const versionBusy = useWorkshopStore((state) => state.soulVersionBusy[soul.id] ?? false);
  const versionError = useWorkshopStore((state) => state.soulVersionErrors[soul.id]);
  const loadSoulVersions = useWorkshopStore((state) => state.loadSoulVersions);
  const activateSoulVersionFromCard = useWorkshopStore((state) => state.activateSoulVersionFromCard);
  const dropdownOpen = openDropdown === `${soul.id}:tools`;
  const description = soul.description.trim() || `${soul.promptFile} — no description in manifest yet.`;
  useEffect(() => { void loadSoulVersions(soul.id); }, [loadSoulVersions, soul.id]);
  const versionOptions = (versions?.versions ?? [{ id: soul.activeVersion, name: soul.activeVersionName }])
    .map((version) => ({
      value: version.id,
      label: `${version.name}${version.id === soul.activeVersion ? " (active)" : ""}`,
    }));

  return (
    <div
      className="relative z-0 rounded-overlay border px-4 py-3.5 backdrop-blur-[20px] transition focus-within:z-40"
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
      <div className="mb-2 flex flex-wrap items-center gap-2.5">
        <FileText size={13} style={{ color: soul.canonical ? toneVar.gold : "var(--text-secondary)" }} />
        <span className="mono text-subhead font-semibold text-[var(--text-primary)]">{soul.promptFile}</span>
        {soul.canonical && <Badge tone="gold">MAIN AGENT</Badge>}
        {!soul.canonical && soul.structural && <Badge tone="blue">SYSTEM</Badge>}
        {!soul.promptExists && <Badge tone="gold">NO PROMPT FILE</Badge>}
        {soul.memoryAccess && (
          <span className="flex items-center gap-1">
            <Layers size={10} className="text-[var(--accent-blue)]" />
            <span className="mono text-label font-semibold tracking-[0.4px] text-[var(--accent-blue)]">MEMORY</span>
          </span>
        )}
        <span className="flex-1" />
        <div data-soul-card-version={soul.id} className="flex min-w-[170px] items-center gap-1.5" title={editingThis ? "Close the Soul editor before changing its active version here" : undefined}>
          <span className="mono shrink-0 text-micro text-[var(--text-muted)]">Version</span>
          <Dropdown
            ariaLabel={`Active Soul version for ${soul.promptFile}`}
            value={soul.activeVersion}
            options={versionOptions}
            onChange={(version) => void activateSoulVersionFromCard(soul.id, version)}
            disabled={!versions || versionBusy || editingThis}
            className="w-[150px] min-w-0"
            triggerClassName="!min-w-0 px-2 py-1 text-meta"
          />
        </div>
        {/* Every card read ACTIVE with a pulsing green dot, on a list where
            nothing was ever anything else -- and the toggle underneath it did
            not gate delegation either. A status light that cannot report a
            second state is decoration. */}
        <button onClick={() => void openEditor(soul.id)} disabled={versionBusy} className="flex items-center gap-1 rounded-panel border-0 bg-[var(--accent-gold)] px-2.5 py-1.5 text-ui font-semibold text-[var(--bg-base)] shadow-[0_0_10px_rgba(201,168,76,0.25)] disabled:opacity-50">
          <PenLine size={10} strokeWidth={2.2} />
          Edit
        </button>
      </div>
      {versionError && <div role="alert" className="mb-2 pl-[23px] text-meta text-[var(--status-amber)]">{versionError}</div>}
      <div className="mb-3 pl-[23px] text-body leading-[1.55] text-[var(--text-secondary)]">{description}</div>
      <div className="mb-3 pl-[23px]">
        <SoulModelPreferencePicker soul={soul} />
      </div>
      <div className={cn("grid gap-2.5 pl-[23px] transition-[grid-template-columns] duration-300", stacked ? "grid-cols-1" : "grid-cols-2")}>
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
        className="flex w-full items-center gap-2 rounded-panel border px-2.5 py-2 text-left transition"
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
          <span className="mono mb-[3px] block text-micro uppercase leading-none tracking-[0.5px] text-[var(--text-muted)]">{label}</span>
          <span className="mono block truncate text-ui font-medium leading-none text-[var(--text-primary)]">{value}</span>
        </span>
        <ChevronDown size={11} style={{ color, transform: open ? "rotate(180deg)" : undefined }} />
      </button>
      {open && (
        <div className="absolute left-0 right-0 top-[calc(100%+6px)] z-30 max-h-[260px] overflow-auto rounded-surface border bg-[rgba(21,21,24,0.96)] p-1.5 shadow-[0_18px_40px_rgba(0,0,0,0.55)] backdrop-blur-[24px]" style={{ borderColor: toneAlpha(tone, 0.25) }}>
          {options.length === 0 && (
            <div className="mono px-2.5 py-2 text-ui text-[var(--text-muted)]">no options available</div>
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
                <span className="flex h-3 w-3 items-center justify-center rounded-hairline border" style={{ borderColor: isSelected ? color : "var(--border)", background: isSelected ? color : "transparent" }}>
                  {isSelected && <span className="h-[5px] w-[5px] rounded-hairline bg-[var(--bg-base)]" />}
                </span>
                <span className={cn("mono flex-1 text-ui", isSelected ? "font-semibold text-[var(--text-primary)]" : "text-[var(--text-secondary)]")}>{option}</span>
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
    <span className="mono rounded-hairline px-[7px] py-0.5 text-label font-bold tracking-[0.5px]" style={{ background: toneAlpha(tone, 0.14), color: toneVar[tone] }}>
      {children}
    </span>
  );
}

interface PulseFormState {
  title: string;
  intervalCount: number;
  intervalUnit: PulseRecord["intervalUnit"];
  startAtHour: number;
  startAtMinute: number;
  missedRunBehavior: PulseRecord["missedRunBehavior"];
  taskDescription: string;
  interactionMode: PulseMode;
  modelRouting: PulseModelRoutingEntry[];
  permissionMode: "" | "ask" | "autonomous" | "fafo";
}

function pulseFormFrom(pulse: PulseRecord): PulseFormState {
  return {
    title: pulse.title,
    intervalCount: pulse.intervalCount,
    intervalUnit: pulse.intervalUnit,
    startAtHour: pulse.startAtHour,
    startAtMinute: pulse.startAtMinute,
    missedRunBehavior: pulse.missedRunBehavior,
    taskDescription: pulse.taskDescription ?? "",
    interactionMode: pulse.interactionMode ?? "caveman",
    modelRouting: pulseModelRoutingFrom(pulse),
    permissionMode: "",
  };
}

function PulseForm({
  form,
  setForm,
  busy,
  submitLabel,
  onSubmit,
  onCancel,
  creation,
}: {
  form: PulseFormState;
  setForm: (next: PulseFormState) => void;
  busy: boolean;
  submitLabel: string;
  onSubmit: () => void;
  onCancel: () => void;
  creation?: boolean;
}) {
  const fieldClass = "rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-body text-[var(--text-primary)] outline-none";
  const labelClass = "mono text-label uppercase tracking-[0.5px] text-[var(--text-muted)]";

  return (
    <div className="flex flex-col gap-3 rounded-overlay border border-[rgba(79,157,217,0.3)] bg-[rgba(22,22,25,0.45)] px-4 py-3">
      <label className="flex flex-col gap-1">
        <span className={labelClass}>title</span>
        <input value={form.title} onChange={(event) => setForm({ ...form, title: event.target.value })} className={fieldClass} />
      </label>
      <div className="space-y-1.5">
        <div className={labelClass}>Schedule</div>
        <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-body text-[var(--text-secondary)]">
          <div className="flex items-center gap-1.5">
            <span>Every</span>
            <input
              aria-label="Pulse interval count"
              type="number"
              min={1}
              value={form.intervalCount}
              onChange={(event) => setForm({ ...form, intervalCount: Math.max(1, Number(event.target.value) || 1) })}
              className="w-12 border-b border-[var(--glass-border)] bg-transparent px-1 py-1 text-center text-body text-[var(--text-primary)] outline-none focus:border-[var(--accent-blue)]"
            />
            <Dropdown
              ariaLabel="Pulse interval unit"
              value={form.intervalUnit}
              onChange={(value) => setForm({ ...form, intervalUnit: value as PulseFormState["intervalUnit"] })}
              className="w-[112px]"
              triggerClassName="!min-w-0 !border-transparent !bg-transparent px-1.5"
              options={[
                { value: "minutes", label: "minutes" },
                { value: "hours", label: "hours" },
                { value: "days", label: "days" },
              ]}
            />
          </div>
          <div className="flex items-center gap-1.5">
            <span>Starting</span>
            <input aria-label="Pulse start hour" type="number" min={0} max={23} value={form.startAtHour} onChange={(event) => setForm({ ...form, startAtHour: Math.min(23, Math.max(0, Number(event.target.value) || 0)) })} className="w-11 border-b border-[var(--glass-border)] bg-transparent px-1 py-1 text-center text-body text-[var(--text-primary)] outline-none focus:border-[var(--accent-blue)]" />
            <span>:</span>
            <input aria-label="Pulse start minute" type="number" min={0} max={59} value={form.startAtMinute} onChange={(event) => setForm({ ...form, startAtMinute: Math.min(59, Math.max(0, Number(event.target.value) || 0)) })} className="w-11 border-b border-[var(--glass-border)] bg-transparent px-1 py-1 text-center text-body text-[var(--text-primary)] outline-none focus:border-[var(--accent-blue)]" />
          </div>
          <div className="flex items-center gap-1.5">
            <span>Missed</span>
            <Dropdown
              ariaLabel="Pulse missed-run behavior"
              value={form.missedRunBehavior}
              onChange={(value) => setForm({ ...form, missedRunBehavior: value as PulseFormState["missedRunBehavior"] })}
              className="w-[148px]"
              triggerClassName="!min-w-0 !border-transparent !bg-transparent px-1.5"
              options={[
                { value: "run_on_startup", label: "run on startup" },
                { value: "skip", label: "skip" },
              ]}
            />
          </div>
        </div>
      </div>
      <label className="flex flex-col gap-1">
        <span className={labelClass}>Task</span>
        <textarea
          value={form.taskDescription}
          onChange={(event) => setForm({ ...form, taskDescription: event.target.value })}
          rows={2}
          className={cn(fieldClass, "resize-none")}
        />
      </label>
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <PulseInteractionModePicker value={form.interactionMode} onChange={(interactionMode) => setForm({ ...form, interactionMode })} disabled={busy} />
        {creation && (
          <div className="flex flex-col gap-1">
            <span className={labelClass}>Permissions</span>
            <Dropdown
              ariaLabel="Pulse permission mode"
              value={form.permissionMode}
              placeholder="Select permission mode"
              onChange={(value) => setForm({ ...form, permissionMode: value as PulseFormState["permissionMode"] })}
              className="w-full min-w-0"
              options={[
                { value: "ask", label: "Ask — unavailable for Pulse", disabled: true },
                { value: "autonomous", label: "Autonomous" },
                { value: "fafo", label: "FAFO" },
              ]}
            />
          </div>
        )}
      </div>
      <div className="border-t border-[var(--glass-border)] pt-3">
        <PulseModelRoutingPicker value={form.modelRouting} onChange={(modelRouting) => setForm({ ...form, modelRouting })} disabled={busy} />
      </div>
      <div className="flex justify-end gap-2">
        <button onClick={onCancel} className="rounded-lg border border-[var(--border)] bg-transparent px-3 py-1.5 text-ui text-[var(--text-secondary)]">Cancel</button>
        <button
          onClick={onSubmit}
          disabled={busy || !form.title.trim() || !form.taskDescription.trim() || !form.modelRouting.some((item) => item.role !== "subagent") || (creation && !form.permissionMode)}
          className="rounded-lg border-0 bg-[var(--accent-blue)] px-3 py-1.5 text-ui font-semibold text-[var(--bg-base)] disabled:opacity-40"
        >
          {submitLabel}
        </button>
      </div>
    </div>
  );
}

const NEW_PULSE_FORM: PulseFormState = {
  title: "",
  intervalCount: 1,
  intervalUnit: "hours",
  startAtHour: 9,
  startAtMinute: 0,
  missedRunBehavior: "skip",
  taskDescription: "",
  interactionMode: "caveman",
  modelRouting: [],
  permissionMode: "",
};

function PulsesSection({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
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
    const primary = createForm.modelRouting.find((item) => item.role !== "subagent");
    if (!primary || !["autonomous", "fafo"].includes(createForm.permissionMode)) return;
    setBusy(true);
    try {
      const input: PulseCreateInput = {
        title: createForm.title.trim(),
        behavior: "custom_task",
        intervalCount: createForm.intervalCount,
        intervalUnit: createForm.intervalUnit,
        startAtHour: createForm.startAtHour,
        startAtMinute: createForm.startAtMinute,
        missedRunBehavior: createForm.missedRunBehavior,
        taskDescription: createForm.taskDescription.trim() || undefined,
        interactionMode: createForm.interactionMode,
        modelBinding: primary.modelBinding,
        modelRouting: createForm.modelRouting,
        permissionMode: createForm.permissionMode as "autonomous" | "fafo",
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
      {lastError && <div className="mb-2 text-ui text-[var(--status-red)]">{lastError}</div>}
      {creating && (
        <div className="mb-2.5">
          <PulseForm
            form={createForm}
            setForm={setCreateForm}
            busy={busy}
            submitLabel="Create pulse"
            onSubmit={() => void submitCreate()}
            onCancel={() => setCreating(false)}
            creation
          />
        </div>
      )}
      <div className="flex flex-col gap-2.5">
        {pulses.map((pulse) => (
          <WorkshopPulseCard key={pulse.id} pulse={pulse} behaviors={behaviors} lastRun={runs.find((run) => run.pulseId === pulse.id) ?? null} setActiveView={setActiveView} />
        ))}
        {pulses.length === 0 && !creating && (
          <div className="rounded-overlay border border-dashed border-[var(--glass-border)] px-4 py-4 text-body text-[var(--text-muted)]">
            No pulses yet. Create a dedicated scheduled CAVEMAN session here.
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
  setActiveView,
}: {
  pulse: PulseRecord;
  behaviors: PulseBehaviorDescriptor[];
  lastRun: { status: string; summary: string | null; error: string | null; deferReason: string | null; initialModelId?: string | null; completedModelId?: string | null } | null;
  setActiveView: (view: ViewId) => void;
}) {
  const setEnabled = usePulseStore((state) => state.setEnabled);
  const runNow = usePulseStore((state) => state.runNow);
  const deletePulse = usePulseStore((state) => state.deletePulse);
  const updatePulse = usePulseStore((state) => state.updatePulse);
  const [editing, setEditing] = useState(false);
  const [showFullSummary, setShowFullSummary] = useState(false);
  const [openError, setOpenError] = useState<string | null>(null);
  const [form, setForm] = useState<PulseFormState>(() => pulseFormFrom(pulse));
  const [busy, setBusy] = useState(false);
  const behavior = behaviors.find((entry) => entry.id === pulse.behavior);
  const description = pulse.taskDescription?.trim() || behavior?.description || "";

  async function openPulseSession() {
    setOpenError(null);
    try {
      const opened = await openSessionInFocusedSurface(pulse.sessionId, { refreshFromDisk: true });
      if (!opened) throw new Error("No Main chat surface is available to display this Pulse.");
      setActiveView("chat");
    } catch (error) {
      setOpenError(error instanceof Error ? error.message : String(error));
    }
  }

  async function submitEdit() {
    setBusy(true);
    try {
      const patch: PulseUpdateInput = {
        title: form.title.trim(),
        intervalCount: form.intervalCount,
        intervalUnit: form.intervalUnit,
        startAtHour: form.startAtHour,
        startAtMinute: form.startAtMinute,
        missedRunBehavior: form.missedRunBehavior,
        taskDescription: form.taskDescription.trim() || undefined,
        interactionMode: form.interactionMode,
        modelRouting: form.modelRouting,
      };
      const result = await updatePulse(pulse.id, patch);
      if (result.ok) setEditing(false);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="rounded-overlay border bg-[rgba(22,22,25,0.45)] px-4 py-3 transition" style={{ borderColor: editing ? "rgba(79,157,217,0.44)" : "var(--glass-border)", boxShadow: editing ? "0 0 0 1px rgba(79,157,217,0.13), 0 0 28px rgba(79,157,217,0.12)" : "none" }}>
      <div className="mb-1.5 flex items-center gap-2.5">
        <Clock size={13} style={{ color: pulse.enabled ? toneVar.blue : toneVar.muted }} />
        <span className="text-subhead font-semibold" style={{ color: pulse.enabled ? "var(--text-primary)" : "var(--text-muted)" }}>{pulse.title}</span>
        <span className="mono rounded-hairline bg-[rgba(79,157,217,0.11)] px-[7px] py-[1.5px] text-label font-semibold tracking-[0.4px] text-[var(--accent-blue)]">{workshopPulseSchedule(pulse)}</span>
        {pulse.pausedReason && <Badge tone="gold">{pulse.pausedReason}</Badge>}
        <span className="flex-1" />
        {pulse.enabled && <StatusDot tone="blue" pulse size={5} />}
        <span className="mono text-meta tracking-[0.3px]" style={{ color: pulse.enabled ? toneVar.blue : toneVar.muted }}>
          {pulse.enabled ? `next ${workshopRelativeTime(pulse.nextRunAt)}` : "paused"}
        </span>
        <button
          title={pulse.enabled ? "Pause" : "Resume"}
          onClick={() => void setEnabled(pulse.id, !pulse.enabled)}
          className="ml-1.5 flex h-[26px] w-[26px] items-center justify-center rounded-panel border border-[var(--border)] bg-transparent text-[var(--text-secondary)]"
        >
          {pulse.enabled ? <Pause size={11} /> : <Play size={11} />}
        </button>
        <button
          title="Run now"
          onClick={() => void runNow(pulse.id)}
          disabled={!pulse.enabled}
          className="flex h-[26px] w-[26px] items-center justify-center rounded-panel border border-[var(--border)] bg-transparent text-[var(--text-secondary)] disabled:opacity-40"
        >
          <RefreshCw size={11} />
        </button>
        <button
          title="Delete"
          onClick={() => void deletePulse(pulse.id)}
          className="flex h-[26px] w-[26px] items-center justify-center rounded-panel border border-[var(--border)] bg-transparent text-[var(--status-red)]"
        >
          <Trash2 size={11} />
        </button>
        <OutlineAction tone="blue" onClick={() => { setForm(pulseFormFrom(pulse)); setEditing((value) => !value); }}>Edit</OutlineAction>
        <OutlineAction tone="blue" onClick={() => void openPulseSession()}>Open session</OutlineAction>
      </div>
      {description && <div className="pl-[23px] text-body leading-[1.5] text-[var(--text-secondary)]">{description}</div>}
      {openError && <div role="alert" className="mt-2 pl-[23px] text-meta text-[var(--status-red)]">{openError}</div>}
      {lastRun && (
        <div className="mt-2 pl-[23px] text-[var(--text-muted)]">
          <div className="mono text-meta tracking-[0.3px]">Last run: {lastRun.status}</div>
          {lastRun.initialModelId && <div className="mono mt-1 text-meta">First choice: {lastRun.initialModelId}</div>}
          {lastRun.completedModelId && <div className="mono mt-1 text-meta">Completed with: {lastRun.completedModelId}</div>}
          {lastRun.summary && (
            <div className="mt-1.5">
              <div className={showFullSummary ? "text-body leading-relaxed" : "relative max-h-[112px] overflow-hidden text-body leading-relaxed"}>
                <MarkdownView markdown={lastRun.summary} />
                {!showFullSummary && <div aria-hidden className="pointer-events-none absolute inset-x-0 bottom-0 h-12 bg-gradient-to-t from-[rgb(22,22,25)] to-transparent" />}
              </div>
              <button type="button" className="mt-1 text-meta font-semibold text-[var(--accent-blue)] hover:underline" onClick={() => setShowFullSummary((value) => !value)}>
                {showFullSummary ? "Collapse summary" : "Expand summary"}
              </button>
            </div>
          )}
          {lastRun.error && <div className="mt-1 text-meta text-[var(--status-red)]">{lastRun.error}</div>}
          {lastRun.deferReason && <div className="mt-1 text-meta">{lastRun.deferReason}</div>}
        </div>
      )}
      {editing && (
        <div className="mt-2.5 pl-[23px]">
          <PulseForm
            form={form}
            setForm={setForm}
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
  const extensionSnapshot = useExtensionsStore((state) => state.snapshot);
  const pluginSkills = (extensionSnapshot?.entries ?? []).filter((entry) => entry.kind === "skill" && entry.ownerPluginId);
  const removedPluginSkills = (extensionSnapshot?.excludedSkillEntries ?? []).filter((id) =>
    Boolean(id.split(":")[0] && extensionSnapshot?.plugins[id.split(":")[0]]));
  const [pendingSkillRemoval, setPendingSkillRemoval] = useState<string | null>(null);
  const [skillActionBusy, setSkillActionBusy] = useState<string | null>(null);
  const [skillActionError, setSkillActionError] = useState<string | null>(null);
  const loaded = useWorkshopStore((state) => state.loaded);
  const createSkill = useWorkshopStore((state) => state.createSkill);
  const readSkill = useWorkshopStore((state) => state.readSkill);
  const updateSkill = useWorkshopStore((state) => state.updateSkill);
  const [creating, setCreating] = useState(false);
  const [newName, setNewName] = useState("");
  const [newDescription, setNewDescription] = useState("");
  const [newInstructions, setNewInstructions] = useState("");
  const [createBusy, setCreateBusy] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [originalContent, setOriginalContent] = useState("");
  const [editedContent, setEditedContent] = useState("");
  const [editorBusy, setEditorBusy] = useState(false);
  const [editorError, setEditorError] = useState<string | null>(null);
  useEffect(() => {
    void useExtensionsStore.getState().start().catch((error) => setSkillActionError(error instanceof Error ? error.message : String(error)));
  }, []);

  async function changeImportedSkill(id: string, action: "on" | "off" | "remove" | "restore" | "delete-user") {
    setSkillActionBusy(id);
    setSkillActionError(null);
    try {
      if (action === "delete-user") {
        await skillsDelete(id);
        await useWorkshopStore.getState().load();
      } else if (action === "on" || action === "off") {
        await useExtensionsStore.getState().setEnabled(id, action === "on");
      } else {
        const next = await extensionsPluginSkillSetIncluded(id, action === "restore");
        useExtensionsStore.setState((previous) => previous.snapshot && previous.snapshot.registryRevision > next.registryRevision
          ? previous : { snapshot: next });
      }
      setPendingSkillRemoval(null);
    } catch (error) {
      setSkillActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setSkillActionBusy(null);
    }
  }

  async function openSkillEditor(id: string) {
    setCreating(false);
    setEditorBusy(true);
    setEditorError(null);
    setOriginalContent("");
    setEditedContent("");
    setEditingId(id);
    try {
      const skill = await readSkill(id);
      setOriginalContent(skill.content);
      setEditedContent(skill.content);
    } catch (error) {
      setEditorError(error instanceof Error ? error.message : String(error));
    } finally {
      setEditorBusy(false);
    }
  }

  async function saveSkillEditor() {
    if (!editingId || editorBusy || !editedContent.trim()) return;
    setEditorBusy(true);
    setEditorError(null);
    try {
      const saved = await updateSkill(editingId, editedContent, originalContent);
      setOriginalContent(saved.content);
      setEditedContent(saved.content);
      setEditingId(null);
    } catch (error) {
      setEditorError(error instanceof Error ? error.message : String(error));
    } finally {
      setEditorBusy(false);
    }
  }

  async function submitCreate() {
    if (!newName.trim() || !newDescription.trim() || !newInstructions.trim() || createBusy) return;
    setCreateBusy(true);
    try {
      const created = await createSkill(newName, newDescription, newInstructions);
      if (created) {
        setCreating(false);
        setNewName("");
        setNewDescription("");
        setNewInstructions("");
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
        count={`${skills.length + pluginSkills.length} installed`}
        subtitle="Standalone and plugin skills · manage each skill here"
        newLabel="New skill"
        onNew={() => { setEditingId(null); setCreating((value) => !value); }}
      />
      {creating && (
        <div className="mb-2.5 flex flex-col gap-2 rounded-overlay border border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(22,22,25,0.45)] px-4 py-3">
          <input
            value={newName}
            onChange={(event) => setNewName(event.target.value)}
            placeholder="Skill name (creates skills/<name>/SKILL.md)"
            aria-label="Skill name"
            className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-body text-[var(--text-primary)] outline-none"
          />
          <input
            value={newDescription}
            onChange={(event) => setNewDescription(event.target.value)}
            placeholder="Describe when this skill should be used (required)"
            aria-label="Skill description and trigger"
            className="rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-body text-[var(--text-primary)] outline-none"
          />
          <label className="mono text-meta font-semibold text-[var(--text-secondary)]" htmlFor="new-skill-instructions">Skill instructions (Markdown) — required</label>
          <textarea
            id="new-skill-instructions"
            value={newInstructions}
            onChange={(event) => setNewInstructions(event.target.value)}
            placeholder={"# Instructions\n\nExplain what the agent must do, the steps it should follow, and the expected result."}
            rows={9}
            className="w-full resize-y rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-3 py-2 font-mono text-body leading-relaxed text-[var(--text-primary)] outline-none"
          />
          <div className="text-meta text-[var(--text-muted)]">The skill will not be created until it has a name, description, and actual instructions.</div>
          <div className="flex justify-end gap-2">
            <button onClick={() => setCreating(false)} className="rounded-lg border border-[var(--border)] bg-transparent px-3 py-1.5 text-ui text-[var(--text-secondary)]">Cancel</button>
            <button
              onClick={() => void submitCreate()}
              disabled={!newName.trim() || !newDescription.trim() || !newInstructions.trim() || createBusy}
              className="rounded-lg border-0 bg-[var(--mode-accent)] px-3 py-1.5 text-ui font-semibold text-[var(--bg-base)] disabled:opacity-40"
            >
              Create skill
            </button>
          </div>
        </div>
      )}
      <div className="flex flex-col gap-2.5">
        {skillActionError && <div role="alert" className="rounded-panel border border-[var(--status-red)] p-3 text-ui text-[var(--status-red)]">{skillActionError}</div>}
        {pluginSkills.map((entry) => {
          const pluginId = entry.ownerPluginId!;
          const parent = extensionSnapshot?.plugins[pluginId] as { enabled?: boolean } | undefined;
          const pluginOn = parent?.enabled === true;
          const shortName = entry.id.startsWith(`${pluginId}:`) ? entry.id.slice(pluginId.length + 1) : entry.id;
          const busy = skillActionBusy !== null;
          return <div key={entry.id} className="rounded-overlay border border-[var(--glass-border)] bg-[rgba(22,22,25,0.45)] px-4 py-3" aria-label={`Plugin skill ${entry.id}`}>
            <div className="flex flex-wrap items-center gap-2">
              <Sparkles size={13} className="text-[var(--mode-accent)]" />
              <span className="mono text-subhead font-semibold">{shortName}</span>
              <Badge tone="blue">PLUGIN · {pluginId}</Badge>
              <span className="ml-auto mono text-meta text-[var(--text-muted)]">
                {!entry.valid ? "Needs repair" : !pluginOn ? "Plugin off" : !entry.enabled ? "Skill off" : "Ready"}
              </span>
              <button type="button" aria-label={`${entry.enabled && pluginOn ? "Disable" : "Enable"} skill ${entry.id}`}
                disabled={busy || !entry.valid || !pluginOn}
                onClick={() => void changeImportedSkill(entry.id, entry.enabled ? "off" : "on")}
                className="rounded-control border border-[var(--glass-border-hi)] px-3 py-1 text-meta disabled:opacity-40">
                {entry.enabled && pluginOn ? "Turn off" : "Turn on"}
              </button>
              {pendingSkillRemoval === entry.id ? <>
                <button type="button" aria-label={`Confirm remove skill ${entry.id}`} disabled={busy}
                  onClick={() => void changeImportedSkill(entry.id, "remove")} className="rounded-control border border-[var(--status-red)] px-2 py-1 text-meta text-[var(--status-red)]">Confirm remove</button>
                <button type="button" onClick={() => setPendingSkillRemoval(null)} className="text-meta">Cancel</button>
              </> : <button type="button" aria-label={`Remove skill ${entry.id}`} disabled={busy}
                onClick={() => setPendingSkillRemoval(entry.id)} className="rounded-control border border-[var(--glass-border)] px-2 py-1 text-meta text-[var(--status-red)]">Remove</button>}
            </div>
            {entry.description && <p className="mt-2 text-body text-[var(--text-secondary)]">{entry.description}</p>}
            {!pluginOn && <p className="mt-1 text-meta text-[var(--text-muted)]">Enable the {pluginId} plugin in Extensions & Plugins to use this skill.</p>}
            {pendingSkillRemoval === entry.id && <p className="mt-2 text-meta text-[var(--text-muted)]">This removes the skill from Code Dweller's active registry without modifying its original plugin package. You can restore it below.</p>}
            {!entry.valid && entry.diagnostics.map((message) => <p key={message} role="alert" className="text-meta text-[var(--status-red)]">{message}</p>)}
          </div>;
        })}
        {removedPluginSkills.length > 0 && <details className="rounded-panel border border-[var(--glass-border)] p-3">
          <summary className="cursor-pointer text-ui font-semibold">Removed plugin skills ({removedPluginSkills.length}) · restore</summary>
          <div className="mt-2 flex flex-col gap-2">
            {removedPluginSkills.map((id) => <div key={id} className="flex items-center justify-between gap-3 text-ui">
              <span>{id}</span>
              <button type="button" aria-label={`Restore skill ${id}`} disabled={skillActionBusy !== null}
                onClick={() => void changeImportedSkill(id, "restore")} className="rounded-control border border-[var(--glass-border)] px-3 py-1.5">Restore</button>
            </div>)}
          </div>
        </details>}
        {skills.map((skill) => (
          <div key={`${skill.origin}:${skill.id}`}>
            <SkillCard skill={skill} onEdit={skill.origin === "user" ? () => void openSkillEditor(skill.id) : undefined}
              enabled={extensionSnapshot?.entries.find((entry) => entry.kind === "skill" && entry.id === skill.id)?.enabled}
              actions={<div className="flex items-center gap-2">
                <button type="button" aria-label={"Toggle skill " + skill.id} disabled={skillActionBusy !== null || Boolean(skill.validationError)}
                  onClick={() => void changeImportedSkill(skill.id,
                    extensionSnapshot?.entries.find((entry) => entry.kind === "skill" && entry.id === skill.id)?.enabled === false ? "on" : "off")}
                  className="rounded-control border border-[var(--glass-border)] px-2.5 py-1 text-meta disabled:opacity-40">
                  {extensionSnapshot?.entries.find((entry) => entry.kind === "skill" && entry.id === skill.id)?.enabled === false ? "Turn on" : "Turn off"}
                </button>
                {skill.origin === "user" && (pendingSkillRemoval === skill.id
                  ? <><button type="button" aria-label={"Confirm delete user skill " + skill.id} disabled={skillActionBusy !== null}
                      onClick={() => void changeImportedSkill(skill.id, "delete-user")}
                      className="rounded-control border border-[var(--status-red)] px-2 py-1 text-meta text-[var(--status-red)]">Confirm delete</button>
                    <button type="button" onClick={() => setPendingSkillRemoval(null)} className="text-meta">Cancel</button></>
                  : <button type="button" aria-label={"Delete user skill " + skill.id} disabled={skillActionBusy !== null}
                    onClick={() => setPendingSkillRemoval(skill.id)}
                    className="rounded-control border border-[var(--glass-border)] px-2 py-1 text-meta text-[var(--status-red)]">Delete</button>)}
              </div>} />
            {pendingSkillRemoval === skill.id && skill.origin === "user" &&
              <p className="m-0 mt-1 text-meta text-[var(--text-muted)]">This skill's files will be moved to your removed-skills archive. Built-in and plugin files are not affected.</p>}
            {editingId === skill.id && (
              <div className="mt-1.5 flex flex-col gap-2 rounded-overlay border border-[var(--glass-border)] bg-[rgba(22,22,25,0.65)] px-4 py-3">
                <label className="mono text-meta font-semibold text-[var(--text-secondary)]" htmlFor="edit-skill-content">Edit SKILL.md — including name, description, and instructions</label>
                <textarea
                  id="edit-skill-content"
                  value={editedContent}
                  onChange={(event) => setEditedContent(event.target.value)}
                  disabled={editorBusy}
                  rows={13}
                  className="w-full resize-y rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-3 py-2 font-mono text-body leading-relaxed text-[var(--text-primary)] outline-none"
                />
                {editorError && <div role="alert" className="text-ui text-[var(--status-red)]">{editorError}</div>}
                <div className="flex justify-end gap-2">
                  <button type="button" onClick={() => setEditingId(null)} className="rounded-lg border border-[var(--border)] px-3 py-1.5 text-ui text-[var(--text-secondary)]">Cancel</button>
                  <button type="button" onClick={() => void saveSkillEditor()} disabled={editorBusy || !editedContent.trim() || editedContent === originalContent} className="rounded-lg bg-[var(--mode-accent)] px-3 py-1.5 text-ui font-semibold text-[var(--bg-base)] disabled:opacity-40">Save skill</button>
                </div>
              </div>
            )}
          </div>
        ))}
        {loaded && skills.length === 0 && pluginSkills.length === 0 && (
          <div className="rounded-overlay border border-dashed border-[var(--glass-border)] px-4 py-4 text-body leading-[1.6] text-[var(--text-muted)]">
            No installed skills yet. Create one above to write a complete <span className="mono">skills/&lt;name&gt;/SKILL.md</span> package.
          </div>
        )}
      </div>
    </section>
  );
}

function SkillCard({ skill, onEdit, enabled = true, actions }: { skill: SkillSummary; onEdit?: () => void; enabled?: boolean; actions?: ReactNode }) {
  const tone = skillOriginTone[skill.origin];
  const invocable = skill.origin !== "sandbox" && !skill.validationError && enabled;

  return (
    <div className="rounded-overlay border bg-[rgba(22,22,25,0.45)] px-4 py-3 transition" style={{ borderColor: "var(--glass-border)" }}>
      <div className="mb-1.5 flex items-center gap-2.5">
        <Sparkles size={13} style={{ color: invocable ? toneVar.accent : toneVar.muted }} />
        <span className="mono text-subhead font-semibold text-[var(--text-primary)]">{skill.name}</span>
        <Badge tone={tone}>{skill.origin.toUpperCase()}</Badge>
        {skill.confidence !== null && (
          <span className="mono text-label tracking-[0.4px] text-[var(--text-muted)]">conf {skill.confidence.toFixed(2)}</span>
        )}
        <span className="flex-1" />
        {onEdit && <button type="button" onClick={onEdit} className="rounded-control border border-[var(--glass-border)] px-2.5 py-1 text-meta text-[var(--text-secondary)] hover:text-[var(--text-primary)]">Edit</button>}
        {actions}
        <span className="mono text-meta tracking-[0.3px] text-[var(--text-muted)]">
          {invocable ? `/${skill.id}` : skill.validationError ? "invalid · not invocable" : !enabled ? "Off · not invocable" : "sandboxed · not invocable until promoted"}
        </span>
      </div>
      {skill.description && <div className="pl-[23px] text-body leading-[1.5] text-[var(--text-secondary)]">{skill.description}</div>}
      {skill.validationError && <div role="alert" className="pl-[23px] text-body text-[var(--status-red)]">{skill.validationError}</div>}
      {skill.shadowsDuplicate && (
        <div className="mono mt-1 pl-[23px] text-meta text-[var(--status-amber)]">
          shadows a same-name skill in a lower-priority directory
        </div>
      )}
    </div>
  );
}

function OutlineAction({ tone, children, onClick }: { tone: Tone; children: ReactNode; onClick: () => void }) {
  return (
    <button onClick={onClick} className="ml-2.5 flex items-center gap-1 rounded-panel border bg-transparent px-2.5 py-1.5 text-ui font-semibold" style={{ borderColor: toneAlpha(tone, 0.31), color: toneVar[tone] }}>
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
  const selectVersion = useWorkshopStore((state) => state.selectVersion);
  const createVersion = useWorkshopStore((state) => state.createVersion);
  const activateVersion = useWorkshopStore((state) => state.activateVersion);
  const [newVersionName, setNewVersionName] = useState("");
  const [showNewVersion, setShowNewVersion] = useState(false);
  const open = Boolean(editor);
  const soul = editor ? souls.find((entry) => entry.id === editor.soulId) ?? null : null;
  const dirty = Boolean(editor && editor.draft !== editor.original);
  const protectedDefault = Boolean(editor && editor.selectedVersion === "default" && editor.versions.length > 1);
  const canonical = Boolean(soul?.canonical);

  return (
    <div
      className="absolute bottom-6 right-6 top-[88px] z-30 flex flex-col overflow-hidden rounded-overlay border bg-[rgba(20,20,23,0.86)] shadow-[0_24px_60px_rgba(0,0,0,0.55)] backdrop-blur-[40px] transition-transform duration-300 ease-out"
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
            <span className="text-title font-semibold text-[var(--text-primary)]">{soul?.promptFile ?? editor.soulId}</span>
            <Badge tone="gold">{canonical ? "CANONICAL" : "SOUL"}</Badge>
            <span className="flex-1" />
            <span className="mono flex items-center gap-1 truncate text-meta text-[var(--text-muted)]" title={editor.path}>
              <Shield size={10} className={canonical ? "text-[var(--status-amber)]" : undefined} />
              {editor.path || "resolving path"}
            </span>
            <button onClick={closeEditor} className="ml-1.5 flex h-[26px] w-[26px] items-center justify-center rounded-panel border border-[var(--border)] bg-transparent text-[var(--text-secondary)]">
              <X size={14} />
            </button>
          </div>
          {editor.error && (
            <div className="border-b border-[var(--glass-border)] px-[18px] py-2 text-ui text-[var(--status-amber)]">{editor.error}</div>
          )}
          {soul && !soul.canonical && <SoulManifestEditor key={soul.id} soul={soul} />}
          <div className="flex flex-col gap-2 border-b border-[var(--glass-border)] px-[18px] py-3" data-soul-versions>
            <div className="flex flex-wrap items-center gap-2">
              <label htmlFor="workshop-soul-version" className="mono text-meta text-[var(--text-muted)]">Soul version</label>
              <select
                id="workshop-soul-version"
                value={editor.selectedVersion}
                onChange={(event) => void selectVersion(event.target.value)}
                disabled={editor.loading || editor.saving || dirty}
                className="min-w-[140px] flex-1 rounded-panel border border-[var(--border)] bg-[var(--bg-base)] px-2.5 py-1.5 text-ui text-[var(--text-primary)]"
              >
                {editor.versions.map((version) => (
                  <option key={version.id} value={version.id}>{version.name}{version.id === editor.activeVersion ? " (active)" : ""}</option>
                ))}
              </select>
              <button
                type="button"
                onClick={() => void activateVersion()}
                disabled={dirty || editor.loading || editor.saving || editor.selectedVersion === editor.activeVersion}
                className="rounded-panel border border-[var(--accent-gold)] px-2.5 py-1.5 text-ui font-semibold text-[var(--accent-gold)] disabled:opacity-40"
              >
                Use this Soul
              </button>
              <button
                type="button"
                onClick={() => setShowNewVersion((open) => !open)}
                disabled={editor.loading || editor.saving}
                className="rounded-panel border border-[var(--border)] px-2.5 py-1.5 text-ui text-[var(--text-secondary)] disabled:opacity-40"
              >
                Save as new version
              </button>
            </div>
            <p className="m-0 mono text-meta text-[var(--text-muted)]">
              Active: {editor.versions.find((version) => version.id === editor.activeVersion)?.name ?? "Default"}.
              {editor.selectedVersion !== editor.activeVersion ? " Editing this version will not affect the agent until you activate it." : " This version is loaded by the agent."}
              {protectedDefault ? " Default is preserved; save changes as a new named version." : dirty ? " Save or discard changes before changing or activating versions." : ""}
            </p>
            {showNewVersion && (
              <div className="flex items-center gap-2">
                <input
                  value={newVersionName}
                  onChange={(event) => setNewVersionName(event.target.value)}
                  placeholder="Name this version"
                  maxLength={80}
                  className="min-w-0 flex-1 rounded-panel border border-[var(--border)] bg-[var(--bg-base)] px-2.5 py-1.5 text-ui text-[var(--text-primary)]"
                />
                <button
                  onClick={() => void (async () => {
                    if (await createVersion(newVersionName)) {
                      setNewVersionName("");
                      setShowNewVersion(false);
                    }
                  })()}
                  disabled={!newVersionName.trim() || editor.saving || editor.loading}
                  className="rounded-panel border-0 bg-[var(--accent-gold)] px-3 py-1.5 text-ui font-semibold text-[var(--bg-base)] disabled:opacity-40"
                >Save copy</button>
              </div>
            )}
          </div>
          {editor.loading ? (
            <div className="mono flex-1 px-[22px] py-4 text-ui text-[var(--text-muted)]">loading prompt from disk…</div>
          ) : (
            <textarea
              value={editor.draft}
              onChange={(event) => setEditorDraft(event.target.value)}
                readOnly={editor.saving}
              spellCheck={false}
              className="mono flex-1 resize-none border-0 bg-transparent px-[22px] py-4 text-ui leading-[1.7] tracking-[0.15px] text-[var(--text-primary)] outline-none"
            />
          )}
          <div className="flex items-center gap-2.5 border-t border-[var(--glass-border)] px-[18px] py-3">
            <span className="mono text-meta tracking-[0.3px] text-[var(--text-muted)]">
              {protectedDefault ? "Default is preserved; use Save as new version" : dirty ? "unsaved changes" : editor.selectedVersion !== editor.activeVersion ? "saved as an inactive version" : canonical ? "active prompt applies to new conversations" : "active prompt applies to new delegations"}
            </span>
            <span className="flex-1" />
            <button
              onClick={() => {
                if (editor) setEditorDraft(editor.original);
                closeEditor();
              }}
              className="rounded-lg border border-[var(--border)] bg-transparent px-3.5 py-1.5 text-ui font-medium text-[var(--text-secondary)]"
            >
              Cancel
            </button>
            <button
              onClick={() => void saveEditor()}
              disabled={!dirty || protectedDefault || editor.saving || editor.loading}
              className="rounded-lg border-0 px-3.5 py-1.5 text-ui font-semibold text-[var(--bg-base)] disabled:opacity-40"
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
      <div className="mono flex items-center gap-2 text-label uppercase tracking-[0.5px] text-[var(--text-muted)]">
        <Layers size={10} className="text-[var(--accent-gold)]" />
        Manifest — description &amp; tags
      </div>
      <textarea
        value={description}
        onChange={(event) => setDescription(event.target.value)}
        rows={2}
        placeholder="one-line description shown on the soul card and delegation menu"
        className="resize-none rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-ui leading-[1.5] text-[var(--text-primary)] outline-none"
      />
      <input
        value={tagsText}
        onChange={(event) => setTagsText(event.target.value)}
        placeholder="comma, separated, tags"
        className="mono rounded-panel border border-[var(--border)] bg-[rgba(22,22,25,0.55)] px-2.5 py-1.5 text-ui text-[var(--text-primary)] outline-none"
      />
      <div className="flex items-center gap-2">
        <span className="mono text-label tracking-[0.3px] text-[var(--text-muted)]">{dirty ? "unsaved manifest changes" : "manifest saved"}</span>
        <span className="flex-1" />
        <button
          onClick={() => void save()}
          disabled={!dirty || busy}
          className="rounded-lg border px-3 py-1 text-ui font-semibold disabled:opacity-40"
          style={{ borderColor: toneAlpha("gold", 0.32), background: toneAlpha("gold", 0.08), color: toneVar.gold }}
        >
          {busy ? "Saving…" : "Save details"}
        </button>
      </div>
    </div>
  );
}

type SettingsSectionId =
  | "personalization"
  | "containment"
  | "session-trash"
  | "request-capture"
  | "data-portability"
  | "permissions"
  | "danger";

const SETTINGS_SECTIONS: Array<{
  id: SettingsSectionId;
  label: string;
  icon: LucideIcon;
  danger?: boolean;
}> = [
  { id: "personalization", label: "Personalization", icon: PenLine },
  { id: "containment", label: "Containment", icon: Lock },
  { id: "session-trash", label: "Session Trash", icon: Trash2 },
  { id: "request-capture", label: "Request Capture", icon: FileText },
  { id: "data-portability", label: "Data Portability", icon: ArchiveRestore },
  { id: "permissions", label: "Permissions", icon: Shield },
  { id: "danger", label: "Danger Zone", icon: X, danger: true },
];

function SettingsView() {
  const [activeSection, setActiveSection] = useState<SettingsSectionId>("personalization");

  return (
    <>
      <TopStrip title="Settings" subtitle="· lives in the gear, not the rail" />
      <div className="absolute bottom-0 left-[var(--app-nav-width)] right-0 top-12 grid grid-cols-[220px_1fr] overflow-hidden">
        <SettingsNav activeSection={activeSection} onSelect={setActiveSection} />
        <SettingsBody activeSection={activeSection} />
      </div>
    </>
  );
}

function SettingsNav({
  activeSection,
  onSelect,
}: {
  activeSection: SettingsSectionId;
  onSelect: (section: SettingsSectionId) => void;
}) {
  return (
    <nav
      aria-label="Settings sections"
      className="flex flex-col gap-0.5 border-r border-[var(--glass-border)] px-3 py-5"
      data-settings-nav
    >
      {SETTINGS_SECTIONS.map((item) => {
        const Icon = item.icon;
        const active = item.id === activeSection;
        return (
          <button
            key={item.id}
            type="button"
            data-settings-nav-item={item.id}
            data-active={active}
            aria-current={active ? "page" : undefined}
            onClick={() => onSelect(item.id)}
            className="flex items-center gap-2.5 rounded-lg border px-3 py-2 text-left text-body"
            style={{
              background: active ? "rgba(var(--mode-accent-rgb),0.07)" : "transparent",
              borderColor: active ? "rgba(var(--mode-accent-rgb),0.25)" : "transparent",
              color: active ? toneVar.accent : item.danger ? toneVar.red : "var(--text-secondary)",
              fontWeight: active ? 600 : 500,
            }}
          >
            <Icon size={12} />
            <span>{item.label}</span>
          </button>
        );
      })}
    </nav>
  );
}

function ZoomSettingsRow() {
  const zoom = useZoomStore((s) => s.zoom);
  const { step, reset } = useZoomStore.getState();
  const pct = Math.round(zoom * 100);
  return (
    <SettingsRow
      label="UI zoom"
      desc="Zoom in or out from the automatically sized default for this display. Ctrl + / Ctrl − adjusts it; Ctrl 0 resets."
    >
      <div className="flex flex-col items-end gap-1.5">
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => step(-1)}
            className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border-hi)] bg-[rgba(255,255,255,0.03)] text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.07)] hover:text-[var(--text-primary)] transition"
            title="Zoom out (Ctrl -)"
          >
            <Minus size={12} />
          </button>
          <button
            type="button"
            onClick={reset}
            className="mono flex h-7 min-w-[52px] items-center justify-center rounded-panel border border-[var(--glass-border-hi)] bg-[rgba(255,255,255,0.03)] text-meta font-semibold text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.07)] hover:text-[var(--text-primary)] transition"
            title="Reset zoom preference (Ctrl 0)"
          >
            {pct}%
          </button>
          <button
            type="button"
            onClick={() => step(1)}
            className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border-hi)] bg-[rgba(255,255,255,0.03)] text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.07)] hover:text-[var(--text-primary)] transition"
            title="Zoom in (Ctrl +)"
          >
            <Plus size={12} />
          </button>
        </div>
      </div>
    </SettingsRow>
  );
}

function SettingsBody({ activeSection }: { activeSection: SettingsSectionId }) {
  const preferences = usePreferencesStore((store) => store.preferences);
  const updatePreferences = usePreferencesStore((store) => store.updatePreferences);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName)?.trim() || "the agent";
  const autoCompactThreshold: AutoCompactThreshold =
    preferences?.autoCompactThreshold ?? (preferences?.autoCompactAt75 ? "75" : "off");
  const accentColor = preferences?.accentColor ?? "orange";
  const density = preferences?.density ?? "balanced";
  const densityOptions: Array<"Compact" | "Balanced" | "Comfortable" | "Large"> = [
    "Compact",
    "Balanced",
    "Comfortable",
    "Large",
  ];
  const densityLabel = { compact: "Compact", balanced: "Balanced", comfortable: "Comfortable", large: "Large" } as const;
  const densityValue: Record<string, AppDensity> = {
    Compact: "compact",
    Balanced: "balanced",
    Comfortable: "comfortable",
    Large: "large",
  };

  return (
    <div className="overflow-auto p-6" data-settings-section={activeSection}>
      {activeSection === "personalization" && (
        <SettingsCard title="Personalization" sub="Identity, theme, density. Live-edits - they ripple immediately.">
          <SettingsRow label="Agent name" desc="Updates sidebar label, dashboard greeting, chat header.">
            <PreferenceNameInput field="agentName" label="Agent name" placeholder="Name your agent" />
          </SettingsRow>
          <SettingsRow label="Your name" desc="How the agent addresses you.">
            <PreferenceNameInput field="userName" label="Your name" placeholder="Your name" />
          </SettingsRow>
          <SettingsRow label="Theme" desc="Palette for backgrounds, borders and text. Derived from the editor themes the app already ships.">
            <select
              value={preferences?.colorTheme ?? DEFAULT_THEME_PRESET}
              onChange={(event) => void updatePreferences({ colorTheme: event.target.value })}
              aria-label="Colour theme"
              className="mono rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.5)] px-2 py-1 text-label text-[var(--text-primary)]"
            >
              {THEME_PRESETS.map((preset) => (
                <option key={preset.id} value={preset.id}>
                  {preset.label}
                </option>
              ))}
            </select>
          </SettingsRow>
          <SettingsRow label="Accent" desc="Active accent ripples across all views.">
            <SwatchGroup
              active={accentColor}
              onChange={(next) => void updatePreferences({ accentColor: next })}
            />
          </SettingsRow>
          <SettingsRow label="Information density" desc="Scales every text size in the app, not just a few.">
            <Segmented
              options={densityOptions}
              active={densityLabel[density]}
              onChange={(option) => {
                const next = densityValue[option];
                if (next) void updatePreferences({ density: next });
              }}
            />
          </SettingsRow>
          <ZoomSettingsRow />
          <SettingsRow
            label="Auto Compact"
            desc="Session-wide context rebuild threshold."
          >
            <div className="w-[132px]" data-auto-compact-threshold>
              <Dropdown
                value={autoCompactThreshold}
                onChange={(value) =>
                  void updatePreferences({ autoCompactThreshold: value as AutoCompactThreshold })
                }
                triggerClassName="h-9 rounded-panel px-3 text-body"
                options={[
                  { value: "off", label: "Off" },
                  { value: "75", label: "75%" },
                  { value: "85", label: "85%" },
                  { value: "95", label: "95%" },
                ]}
              />
            </div>
          </SettingsRow>
          <SettingsRow label="Hints" desc="Contextual hints appear only on first encounter.">
            <HintsSettingsToggle />
          </SettingsRow>
          <SettingsRow
            label="Prompt suggestions"
            desc="Suggest a next message after final answers. Turning this off removes the extra instruction from model requests to save tokens."
          >
            <Toggle
              on={preferences?.promptSuggestionsEnabled ?? true}
              dataKey="prompt-suggestions"
              label="Prompt suggestions"
              onClick={() => {
                const enabled = !(preferences?.promptSuggestionsEnabled ?? true);
                void updatePreferences({ promptSuggestionsEnabled: enabled })
                  .then(() => {
                    if (!enabled) useComposerSuggestionStore.setState({ bySession: {} });
                  })
                  .catch(() => undefined);
              }}
            />
          </SettingsRow>
          <WorkspaceRestoreRows />
        </SettingsCard>
      )}
      {activeSection === "personalization" && <AppUpdateSettingsCard />}

      {activeSection === "containment" && <ContainmentSettingsCard />}

      {activeSection === "session-trash" && <SessionTrashSettingsCard />}
      {activeSection === "request-capture" && <RequestCaptureSettingsCard />}
      {activeSection === "data-portability" && <DataPortabilitySettingsCard />}

      {activeSection === "permissions" && (
        <SettingsCard title="Permissions" sub={`Standing permissions ${agentName} has been granted.`}>
          <DefaultPermissionModeRow />
          <PermsList />
          <AutonomousPreApprovalPanel />
          <ProtectedBoundaryPolicyPanel />
        </SettingsCard>
      )}

      {activeSection === "danger" && (
        <SettingsCard title="Danger Zone" danger sub="Confirmations required. Effects are real.">
          <SettingsRow label="Clear all sessions" desc="Wipes session history. The knowledge graph is unaffected.">
            <DangerButton filled>Wipe</DangerButton>
          </SettingsRow>
        </SettingsCard>
      )}
    </div>
  );
}

function WorkspaceRestoreRows() {
  const policy = useWorkspaceLayoutStore((state) => state.restorePolicy);
  const setPolicy = useWorkspaceLayoutStore((state) => state.setRestorePolicy);
  return (
    <SettingsRow
      label="Startup layout"
      desc="Layout persistence never changes or deletes the sessions, changes, files, or artifacts behind a view."
    >
      <div className="flex rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.35)] p-1">
        {([
          ["restore", "Restore previous workspace"],
          ["clean", "Start clean"],
        ] as const).map(([value, label]) => (
          <button
            key={value}
            type="button"
            data-workspace-restore-policy={value}
            data-active={policy === value}
            onClick={() => setPolicy(value)}
            className={cn(
              "rounded-control px-3 py-1.5 text-label text-[var(--text-secondary)]",
              policy === value && "bg-[rgba(255,255,255,0.08)] text-[var(--text-primary)]",
            )}
          >
            {label}
          </button>
        ))}
      </div>
    </SettingsRow>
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
                "rounded-panel border px-2.5 py-1.5 text-ui font-semibold",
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
          className="inline-flex h-8 items-center gap-1.5 rounded-panel border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] px-2.5 text-ui font-semibold text-[var(--accent-gold)]"
        >
          <RefreshCw size={11} /> Run
        </button>
      </SettingsRow>
    </SettingsCard>
  );
}

const REQUEST_CAPTURE_RETENTION_OPTIONS: Array<{
  value: RequestCaptureRetention;
  label: string;
}> = [
  { value: "session", label: "Until session deleted" },
  { value: "7_days", label: "7 days" },
  { value: "30_days", label: "30 days" },
  { value: "90_days", label: "90 days" },
  { value: "forever", label: "Forever" },
];

function formatRequestCaptureBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"] as const;
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const digits = unit === 0 || value >= 100 ? 0 : value >= 10 ? 1 : 2;
  return `${value.toFixed(digits)} ${units[unit]}`;
}

function RequestCaptureSettingsCard() {
  const [state, setState] = useState<RequestCaptureState | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    requestCaptureGetState()
      .then((next) => {
        if (!cancelled) setState(next);
      })
      .catch((failure: unknown) => {
        if (!cancelled) setError(String(failure));
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const persist = (enabled: boolean, retention: RequestCaptureRetention) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    requestCaptureUpdateSettings(enabled, retention)
      .then((next) => setState(next))
      .catch((failure: unknown) => setError(String(failure)))
      .finally(() => setBusy(false));
  };

  const clear = () => {
    if (busy) return;
    setBusy(true);
    setError(null);
    requestCaptureClear()
      .then((next) => setState(next))
      .catch((failure: unknown) => setError(String(failure)))
      .finally(() => setBusy(false));
  };

  const enabled = state?.settings.enabled ?? false;
  const retention = state?.settings.retention ?? "7_days";
  const artifactCount = state?.artifactCount ?? 0;
  const storageBytes = state?.storageBytes ?? 0;

  return (
    <SettingsCard
      title="Request Capture"
      sub="Opt-in provider request evidence. Complete serialized JSON bodies can consume significant disk space."
    >
      <div
        data-request-capture-settings
        data-request-capture-enabled={enabled}
        data-request-capture-retention={retention}
        data-request-capture-count={artifactCount}
      >
        <SettingsRow
          label="Capture exact requests"
          desc="Off by default. Saves the serialized JSON body at the final outbound provider boundary for local, hosted, and subscription inference. Secrets are processed by Code Dweller's credential rules before anything is written to disk."
        >
          <Toggle
            on={enabled}
            dataKey="request-capture-enabled"
            label="Capture exact model requests"
            onClick={() => persist(!enabled, retention)}
          />
        </SettingsRow>
        <SettingsRow
          label="Retention"
          desc="Choose how long captures remain on disk. Deleting a session always deletes that session's captures, regardless of this setting."
        >
          <div className="w-[190px]" data-request-capture-retention>
            <Dropdown<RequestCaptureRetention>
              value={retention}
              disabled={busy || !state}
              onChange={(next) => persist(enabled, next)}
              triggerClassName="h-9 rounded-panel px-3 text-body"
              options={REQUEST_CAPTURE_RETENTION_OPTIONS}
            />
          </div>
        </SettingsRow>
        <SettingsRow
          label="Captured storage"
          desc={`${artifactCount.toLocaleString()} request${artifactCount === 1 ? "" : "s"} · ${formatRequestCaptureBytes(storageBytes)}. Sanitized captures retain the raw body byte count and SHA-256 without persisting the raw credential material.`}
        >
          <button
            type="button"
            data-request-capture-clear
            disabled={busy || artifactCount === 0}
            onClick={clear}
            className="inline-flex h-8 items-center gap-1.5 rounded-panel border border-[var(--glass-border-hi)] bg-[rgba(255,255,255,0.035)] px-2.5 text-ui font-semibold text-[var(--text-secondary)] disabled:cursor-not-allowed disabled:opacity-40"
          >
            <Trash2 size={11} /> Clear captures
          </button>
        </SettingsRow>
        <SettingsRow
          label="Capture folder"
          desc={state?.capturePath ?? "Code Dweller logs/request-captures"}
        >
          <button
            type="button"
            data-request-capture-open-folder
            disabled={!state?.capturePath}
            onClick={() => {
              if (state?.capturePath) void openPath(state.capturePath).catch((failure: unknown) => setError(String(failure)));
            }}
            className="inline-flex h-8 items-center gap-1.5 rounded-panel border border-[var(--glass-border-hi)] bg-[rgba(255,255,255,0.035)] px-2.5 text-ui font-semibold text-[var(--text-secondary)] disabled:cursor-not-allowed disabled:opacity-40"
          >
            <Folder size={11} /> Open folder
          </button>
        </SettingsRow>
        <p className="mt-3 text-meta leading-relaxed text-[var(--text-muted)]" data-request-capture-note>
          Each outbound attempt is captured separately, including credential-refresh and transport retries. A capture is marked exact only when the persisted JSON matches the transmitted request body; otherwise it is marked sanitized.
        </p>
        {error ? (
          <p className="mt-2 text-meta text-[var(--status-red)]" data-request-capture-error>
            {error}
          </p>
        ) : null}
      </div>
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
            className="inline-flex h-8 items-center gap-1.5 rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] bg-[rgba(231,229,224,0.09)] px-2.5 text-ui font-semibold text-[var(--mode-accent)] disabled:opacity-50"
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
            className="inline-flex h-8 items-center gap-1.5 rounded-panel border border-[rgba(255,91,91,0.34)] bg-[rgba(255,91,91,0.08)] px-2.5 text-ui font-semibold text-[var(--status-red)] disabled:opacity-50"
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
                className="rounded-surface border border-[var(--glass-border)] bg-[rgba(16,16,18,0.26)] px-3 py-2.5"
              >
                <div className="mb-2 flex items-center gap-2">
                  <span className="text-body font-semibold text-[var(--text-primary)]">{option.label}</span>
                  <span className="mono rounded-control border border-[var(--border)] px-1.5 py-0.5 text-label uppercase text-[var(--text-muted)]">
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
                        "rounded-panel border px-2.5 py-1.5 text-meta font-semibold capitalize",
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
            className="inline-flex h-8 items-center gap-1.5 rounded-panel border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] px-2.5 text-ui font-semibold text-[var(--accent-gold)] disabled:opacity-50"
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
          className="mono mt-3 rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.32)] px-3 py-2 text-meta leading-5 text-[var(--text-secondary)]"
        >
          {lastImport
            ? `imported ${lastImport.importedCount} · skipped ${lastImport.skippedCount} · conflicts ${lastImport.conflictCount}`
            : error ?? "No import report yet"}
        </div>
      </section>
    </SettingsCard>
  );
}

/**
 * Containment is its own setting, entirely separate from workspace isolation.
 * Isolation decides where work happens (main direct vs managed Main worktree,
 * shared subagent vs private child worktree); Containment decides which
 * Windows account runs external programs.
 */
function ContainmentSettingsCard() {
  const [state, setState] = useState<ContainmentState | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    containmentGetState()
      .then((next) => {
        if (!cancelled) setState(next);
      })
      .catch((failure: unknown) => {
        if (!cancelled) setError(describeError(failure));
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const setEnabled = (enabled: boolean) => {
    setBusy(true);
    setError(null);
    containmentSetEnabled(enabled)
      .then((next) => setState(next))
      .catch((failure: unknown) => setError(describeError(failure)))
      .finally(() => setBusy(false));
  };

  const setShell = (shell: IntegratedShell, distribution?: string | null) => {
    setBusy(true);
    setError(null);
    integratedShellSet(shell, distribution).then(setState)
      .catch((failure: unknown) => setError(describeError(failure))).finally(() => setBusy(false));
  };

  return (
    <SettingsCard title={CONTAINMENT_SETTING_COPY.title} sub={CONTAINMENT_SETTING_COPY.sub}>
      <IntegratedShellSetting state={state} busy={busy} onChange={setShell} />
      {(state?.integratedShell ?? "flint") === "flint" && <ContainmentSetting state={state} busy={busy} onChange={setEnabled} />}
      {error ? (
        <p className="mt-2 text-meta text-[var(--status-red)]" data-containment-error>
          {error}
        </p>
      ) : null}
    </SettingsCard>
  );
}


function SettingsCard({ title, sub, danger = false, children }: { title: ReactNode; sub?: string; danger?: boolean; children: ReactNode }) {
  return (
    <Card danger={danger} className="mb-4 px-[18px] py-4">
      <div className="mb-3.5">
        <div className="text-title font-semibold" style={{ color: danger ? toneVar.red : "var(--text-primary)" }}>
          {title}
        </div>
        {sub && <div className="mt-1 text-ui text-[var(--text-muted)]">{sub}</div>}
      </div>
      <div className="flex flex-col">{children}</div>
    </Card>
  );
}

function DefaultPermissionModeRow() {
  const preferences = usePreferencesStore((store) => store.preferences);
  const updatePreferences = usePreferencesStore((store) => store.updatePreferences);
  const [confirmFafo, setConfirmFafo] = useState(false);
  const agentName = preferences?.agentName?.trim() || "The agent";
  const mode = preferences?.defaultPermissionMode ?? "ask";
  const labels = { ask: "Ask", autonomous: "Autonomous", fafo: "FAFO" } as const;
  const values = { Ask: "ask", Autonomous: "autonomous", FAFO: "fafo" } as const;

  const choose = (label: string) => {
    const next = values[label as keyof typeof values];
    if (!next || next === mode) return;
    if (next === "fafo") {
      setConfirmFafo(true);
      return;
    }
    void updatePreferences({ defaultPermissionMode: next });
  };

  return (
    <>
      <SettingsRow
        label="Default permission mode for new sessions"
        desc="Copied once when a new session is created. Existing sessions keep their own permission mode."
      >
        <Segmented options={["Ask", "Autonomous", "FAFO"]} active={labels[mode]} onChange={choose} />
      </SettingsRow>
      {confirmFafo && (
        <FafoConfirmModal
          agentName={agentName}
          onConfirm={() => {
            setConfirmFafo(false);
            void updatePreferences({ defaultPermissionMode: "fafo" });
          }}
          onCancel={() => setConfirmFafo(false)}
        />
      )}
    </>
  );
}

function SettingsRow({ label, desc, children }: { label: ReactNode; desc?: string; children: ReactNode }) {
  return (
    <div className="flex items-center gap-4 border-t border-[var(--glass-border)] py-3">
      <div className="min-w-0 flex-1">
        <div className="text-body font-medium text-[var(--text-primary)]">{label}</div>
        {desc && <div className="mt-[3px] text-ui leading-[1.4] text-[var(--text-muted)]">{desc}</div>}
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
      className="w-[200px] rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2.5 py-1.5 text-body text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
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
    <div className="flex gap-0.5 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.5)] p-[3px]">
      {options.map((option) => (
        <button
          key={option}
          type="button"
          onClick={() => onChange?.(option)}
          className="rounded-control border-0 px-3 py-1 text-ui"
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
      className="relative h-5 w-9 rounded-surface border-0 p-0"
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
        "rounded-panel border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.07)] px-2.5 py-1.5 text-ui font-semibold text-[var(--accent-gold)]",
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
        <div data-permission-degraded="true" className="rounded-panel border border-[rgba(217,144,58,0.3)] bg-[rgba(217,144,58,0.08)] px-3 py-2 text-ui font-semibold text-[var(--status-amber)]">
          Standing permissions are unavailable while the permission broker is degraded.
        </div>
      )}
      {perms.length === 0 && (
        <div data-standing-permission-empty="true" className="rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.4)] px-3 py-2.5 text-ui font-semibold text-[var(--text-muted)]">
          No standing permissions granted.
        </div>
      )}
      {perms.map(([actionType, perm]) => (
        <div key={actionType} data-standing-permission-row={actionType} className="flex items-center gap-3 rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.4)] px-3 py-2.5">
          <span
            className="mono rounded px-[7px] py-0.5 text-label font-semibold uppercase tracking-[0.5px]"
            style={{
              background: "rgba(201,168,76,0.13)",
              color: toneVar.gold,
            }}
          >
            standing
          </span>
          <div className="min-w-0 flex-1">
            <div
              className="truncate text-ui font-semibold text-[var(--text-primary)]"
              title={perm.display.command ?? perm.display.label}
            >
              {perm.display.command ?? perm.display.label}
            </div>
            {perm.display.command && (
              <div className="mt-0.5 truncate text-meta text-[var(--text-secondary)]">
                {perm.display.label}
              </div>
            )}
            {perm.display.cwd && (
              <div className="mono mt-0.5 truncate text-meta text-[var(--text-muted)]" title={perm.display.cwd}>
                {perm.display.cwd}
              </div>
            )}
          </div>
          <span className="mono text-meta text-[var(--text-muted)]">granted {new Date(perm.grantedAt).toLocaleString()}</span>
          <button
            className="rounded-md border border-[rgba(217,85,85,0.25)] bg-transparent px-2.5 py-1 text-meta font-semibold text-[var(--status-red)]"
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
      className={cn("rounded-lg border px-3.5 py-1.5 text-ui font-semibold", buttonProps.className)}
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
