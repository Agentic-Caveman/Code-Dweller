import { invoke } from "../diagnostics/transitionInstrumentation";

export const PULSE_COMMANDS = {
  snapshot: "pulse_snapshot",
  listBehaviors: "pulse_list_behaviors",
  list: "pulse_list",
  listRuns: "pulse_list_runs",
  create: "pulse_create",
  update: "pulse_update",
  setEnabled: "pulse_set_enabled",
  delete: "pulse_delete",
  runNow: "pulse_run_now",
  runDue: "pulse_run_due",
  runProbe: "pulse_run_probe",
} as const;

export type PulseBehaviorId =
  | "task_board_cleanup"
  | "local_project_status_summary"
  | "browser_research_pulse"
  | "custom_task";

export type PulseIntervalUnit = "minutes" | "hours" | "days";
export type PulseMissedRunBehavior = "run_on_startup" | "skip";
export type PulseRunStatus =
  | "queued"
  | "skipped_busy"
  | "deferred"
  | "running"
  | "completed"
  | "failed"
  | "needs_review"
  | "cancelled";

export interface PulseBehaviorDescriptor {
  id: PulseBehaviorId;
  title: string;
  description: string;
  defaultIntervalSeconds: number;
  requiresCapability?: string | null;
  available: boolean;
  unavailableReason?: string | null;
}

export interface Pulse {
  id: string;
  title: string;
  behavior: PulseBehaviorId;
  taskDescription?: string | null;
  intervalSeconds: number;
  intervalCount: number;
  intervalUnit: PulseIntervalUnit;
  startAtHour: number;
  startAtMinute: number;
  missedRunBehavior: PulseMissedRunBehavior;
  enabled: boolean;
  requireUserReview: boolean;
  notifyOnFailure: boolean;
  deferWhenBusy: boolean;
  deferRetrySeconds: number;
  maxDeferredAgeMs?: number | null;
  failureThreshold: number;
  lastRunAt: string | null;
  nextRunAt: string | null;
  consecutiveFailures: number;
  pausedReason: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface PulseRun {
  id: string;
  pulseId: string;
  tickId: string;
  scheduledAt: string;
  startedAt: string | null;
  finishedAt: string | null;
  status: PulseRunStatus;
  taskId: string | null;
  summary: string | null;
  error: string | null;
  deferReason: string | null;
}

export interface PulseCreateInput {
  title: string;
  behavior: PulseBehaviorId;
  intervalCount: number;
  intervalUnit: PulseIntervalUnit;
  startAtHour: number;
  startAtMinute: number;
  missedRunBehavior: PulseMissedRunBehavior;
  taskDescription?: string;
  requireUserReview?: boolean;
  notifyOnFailure?: boolean;
  deferWhenBusy?: boolean;
  deferRetrySeconds?: number;
  failureThreshold?: number;
  enabled?: boolean;
}

export type PulseUpdateInput = Partial<Omit<PulseCreateInput, "enabled">>;

export interface PulseMutationResult {
  ok: boolean;
  pulseId?: string | null;
  taskId?: string | null;
  reason?: string | null;
}

export interface PulseSnapshot {
  pulses: Pulse[];
  runs: PulseRun[];
  behaviors: PulseBehaviorDescriptor[];
}

export interface PulseProbeSummary {
  chunk: "T-20c";
  dataRoot: string;
  schedulerOnlyNoInferenceReferences: boolean;
  idleGateModelLoaded: boolean;
  idleGateActiveInference: boolean;
  idleGateBindingHeld: boolean;
  idleGateActiveOrDelegatedTask: boolean;
  taskCreatedViaTaskBoard: boolean;
  customTaskType: boolean;
  consecutiveFailuresTracked: boolean;
  autoPauseOnThreshold: boolean;
  pulsePanelUi: boolean;
  schedulerStarted: boolean;
  browserDomConfirmed: boolean;
  pulseId: string;
  taskId: string;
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

async function postJson<T>(path: string, body: unknown): Promise<T> {
  const response = await fetch(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  if (!response.ok) throw new Error(`${path} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

export async function pulseSnapshot(): Promise<PulseSnapshot> {
  if (hasTauriRuntime()) return invoke<PulseSnapshot>(PULSE_COMMANDS.snapshot);
  return fetchJson<PulseSnapshot>("/__codedweller/pulse-state");
}

export async function pulseCreate(input: PulseCreateInput): Promise<PulseMutationResult> {
  if (hasTauriRuntime()) return invoke<PulseMutationResult>(PULSE_COMMANDS.create, { input });
  return postJson<PulseMutationResult>("/__codedweller/pulse-create", input);
}

export async function pulseUpdate(pulseId: string, patch: PulseUpdateInput): Promise<PulseMutationResult> {
  if (hasTauriRuntime()) return invoke<PulseMutationResult>(PULSE_COMMANDS.update, { pulseId, patch });
  return postJson<PulseMutationResult>("/__codedweller/pulse-update", { pulseId, patch });
}

export async function pulseSetEnabled(pulseId: string, enabled: boolean): Promise<PulseMutationResult> {
  if (hasTauriRuntime()) return invoke<PulseMutationResult>(PULSE_COMMANDS.setEnabled, { pulseId, enabled });
  return postJson<PulseMutationResult>("/__codedweller/pulse-enabled", { pulseId, enabled });
}

export async function pulseDelete(pulseId: string): Promise<PulseMutationResult> {
  if (hasTauriRuntime()) return invoke<PulseMutationResult>(PULSE_COMMANDS.delete, { pulseId });
  return postJson<PulseMutationResult>("/__codedweller/pulse-delete", { pulseId });
}

export async function pulseRunNow(pulseId: string): Promise<PulseMutationResult> {
  if (hasTauriRuntime()) return invoke<PulseMutationResult>(PULSE_COMMANDS.runNow, { pulseId });
  return postJson<PulseMutationResult>("/__codedweller/pulse-run-now", { pulseId });
}

export async function pulseRunProbe(): Promise<PulseProbeSummary> {
  if (hasTauriRuntime()) return invoke<PulseProbeSummary>(PULSE_COMMANDS.runProbe);
  return fetchJson<PulseProbeSummary>("/__codedweller/pulse-verification-state");
}
