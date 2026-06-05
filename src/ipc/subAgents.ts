import { invoke } from "../diagnostics/transitionInstrumentation";

export const SUB_AGENT_COMMANDS = {
  snapshot: "sub_agent_snapshot",
  runProbe: "sub_agent_run_probe",
} as const;

export type AgentLaneStatus = "active" | "pending_review" | "completed" | "failed_review" | "blocked";

export interface AgentLaneRecord {
  agentId: string;
  soulId: string;
  soulLabel: string;
  taskId: string;
  status: AgentLaneStatus;
  collapsed: boolean;
}

export interface SubAgentSnapshot {
  tasks: unknown[];
  lanes: AgentLaneRecord[];
  phaseRegistry?: unknown | null;
  parentTaskId?: string | null;
  planSummary?: string | null;
  timestamp: string;
}

export interface SubAgentProbeSummary {
  chunk: "T-23" | string;
  dataRoot: string;
  contextPackageIsolated: boolean;
  bindingRegistryEnforced: boolean;
  pendingAgentReviewRoute: boolean;
  deterministicVerifierFirst: boolean;
  hardBlockerNoModelCall: boolean;
  systemVerifierLedger: boolean;
  reviewerVerdictJson: boolean;
  reviewerNeverRepairs: boolean;
  reviewerExcludedFromWorkerPool: boolean;
  acceptWritesDeliverableCompleted: boolean;
  rejectRequeuesWithRetryConstraints: boolean;
  transportOnlyRequiresChunked: boolean;
  planningFailureNeedsReviewParent: boolean;
  planningFailureZeroSubtasks: boolean;
  planningFailureNoFallback: boolean;
  preSpawnReadinessBlocks: boolean;
  dependencyArtifactBlocks: boolean;
  workerSlotsBlockAndResume: boolean;
  defaultParallelWorkerSlots: number;
  emptyFinalPhaseSkips: boolean;
  parentPendingUserReview: boolean;
  planSurfaceEventFired: boolean;
  chatSummaryReady: boolean;
  failedSubtaskPendingReview: boolean;
  failedPhaseUnblocked: boolean;
  laneLabelsCorrect: boolean;
  completedLanesCollapsed: boolean;
  activeLanesPreserved: boolean;
  tasksJsonPhaseRegistry: boolean;
  twoPhaseOrderByLog: boolean;
  browserDomConfirmed: boolean;
  lanePanelUi: boolean;
  chatTimelineSummary: boolean;
  parentTaskId: string;
  codingTaskId: string;
  writerTaskId: string;
  planSummary: string;
  lanes: AgentLaneRecord[];
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`${path} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

export async function subAgentSnapshot(): Promise<SubAgentSnapshot> {
  if (hasTauriRuntime()) return invoke<SubAgentSnapshot>(SUB_AGENT_COMMANDS.snapshot);
  return fetchJson<SubAgentSnapshot>("/__codedweller/sub-agent-state");
}

export async function subAgentRunProbe(): Promise<SubAgentProbeSummary> {
  if (hasTauriRuntime()) return invoke<SubAgentProbeSummary>(SUB_AGENT_COMMANDS.runProbe);
  return fetchJson<SubAgentProbeSummary>("/__codedweller/sub-agent-verification-state");
}
