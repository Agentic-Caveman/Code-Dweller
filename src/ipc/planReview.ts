import { invoke } from "../diagnostics/transitionInstrumentation";

export interface CompletionCriteria {
  summary: string;
  successCriteria?: string[];
  requiredEvidence?: string[];
  [key: string]: unknown;
}

export interface PlanInput {
  kind: "file_read" | "codebase_search" | "web_search" | "dependency" | "external_read";
  path?: string;
  root?: string;
  query?: string;
  fromPhase?: string;
  deliverable?: string;
  grantRequired?: boolean;
}

export interface PlanOutput {
  kind: "the_cave" | "source_root_write" | "none";
  path?: string;
  deliverables?: string[];
  reason?: string;
}

export interface PlanDeliverable {
  id: string;
  kind: string;
  path?: string;
}

export interface PlanEvidenceRequirement {
  id: string;
  kind?: string;
  checks?: string;
  severity?: string;
  type?: string;
}

export interface PlanTask {
  id: string;
  description: string;
  title: string;
  completionCriteria: CompletionCriteria;
  inputs: PlanInput[];
  output?: PlanOutput;
  expectedDeliverables: PlanDeliverable[];
  evidenceRequirements: PlanEvidenceRequirement[];
}

export interface PlanPhase {
  id: string;
  description: string;
  dependsOn: string[];
  completionCriteria: CompletionCriteria;
  tasks: PlanTask[];
}

export interface PlanEnvelope {
  userRequest: string;
  intentSummary: string;
  parentCompletionCriteria: CompletionCriteria;
  phases: PlanPhase[];
  expectedDeliverables: PlanDeliverable[];
  userFacingStartSummary: string;
}

export interface PlanValidationError {
  code: string;
  phaseId?: string;
  taskId?: string;
  taskDescription?: string;
  dependsOn?: string;
  [key: string]: unknown;
}

export interface PlanValidationResult {
  valid: boolean;
  errors: PlanValidationError[];
}

export interface WorkflowRevisionRecord {
  workflowId: string;
  revisionId: string;
  revisionNumber: number;
  source: "caveman" | "user_edit";
  status: "draft" | "accepted" | "rejected" | "superseded";
  createdAt: string;
  acceptedAt: string | null;
  baseRevisionId: string | null;
  plan: PlanEnvelope;
  validation: PlanValidationResult;
  materializedParentTaskId: string | null;
}

export interface PlanAcceptResult {
  accepted: boolean;
  revision: WorkflowRevisionRecord;
  parentTaskId: string | null;
  reason: string | null;
}

export interface PlanRequestChangesResult {
  replaced: boolean;
  revision: WorkflowRevisionRecord;
  reason: string | null;
}

export function listPlanRevisions(): Promise<WorkflowRevisionRecord[]> {
  return invoke<WorkflowRevisionRecord[]>("plan_review_list");
}

export function savePlanDraft(
  revisionId: string,
  plan: PlanEnvelope,
): Promise<WorkflowRevisionRecord> {
  return invoke<WorkflowRevisionRecord>("plan_review_save_draft", {
    update: { revisionId, plan },
  });
}

export function revertPlanDraft(revisionId: string): Promise<WorkflowRevisionRecord> {
  return invoke<WorkflowRevisionRecord>("plan_review_revert", { revisionId });
}

export function cancelPlanDraft(revisionId: string): Promise<boolean> {
  return invoke<boolean>("plan_review_cancel", { revisionId });
}

export function acceptPlanDraft(revisionId: string): Promise<PlanAcceptResult> {
  return invoke<PlanAcceptResult>("plan_review_accept", { revisionId });
}

export function requestPlanChanges(
  revisionId: string,
  note: string,
): Promise<PlanRequestChangesResult> {
  return invoke<PlanRequestChangesResult>("plan_review_request_changes", {
    request: { revisionId, note },
  });
}
