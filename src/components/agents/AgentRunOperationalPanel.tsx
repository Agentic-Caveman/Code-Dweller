import { useEffect, type ReactElement } from "react";
import { useAgentRunStore } from "../../stores/agentRunStore";
import {
  materializeRunRetained,
  prepareRunEnvironment,
  resolveRunFallout,
  retryRunCleanup,
  validateRunNow,
  type AgentRunSession,
  type RunCapabilityState,
  type RunExecutionState,
  type RunResultState,
  type RunValidationState,
  type RunWorkspaceKind,
} from "../../ipc/agentRuns";

/**
 * P9.3: the run's operational truth panel.
 *
 * Every line here is backend-owned projection (`run.detail` plus the P9.1
 * cleanup/fallout fields). This component renders state and invokes real
 * backend actions — it never infers capability, security, containment,
 * validation, cleanup, or result state, and never renders internal
 * identifiers (session ids, physical paths, raw hashes) in the normal flow.
 */

const RETAINED_PREVIEW_COUNT = 5;

const WORKSPACE_LABELS: Record<RunWorkspaceKind, string> = {
  shared_project: "Shared project",
  shared_project_read_only: "Shared project · read-only",
  shared_project_read_write: "Shared project · read-write",
  shared_main_workspace_read_only: "Main's private workspace · read-only",
  shared_main_workspace_read_write: "Main's private workspace · read-write",
  shared_takeover_workspace_read_only: "Main's taken-over workspace · read-only",
  shared_takeover_workspace_read_write: "Main's taken-over workspace · read-write",
  private_worker: "Private worker workspace",
  private_worker_taken_over: "Private workspace · taken over",
  initialization_discarded: "Initialization discarded - no workspace created",
  workspace_unavailable: "Workspace unavailable",
};

function workspacePlacementDescription(
  workspace: NonNullable<AgentRunSession["run"]["detail"]>["workspace"],
): string | null {
  if (!workspace) return null;
  if (workspace.placement === "shared_parent" && workspace.sourceAccess === "read_write") {
    return "Uses Main's workspace; source changes apply immediately.";
  }
  if (workspace.placement === "private_child") {
    if (workspace.placementReason === "delegation_request" && workspace.isolationRequest === "required") {
      return "Private workspace; source changes require integration. Isolation was requested for this delegation.";
    }
    if (workspace.placementReason === "session_policy") {
      return "Private workspace; source changes require integration. Isolation comes from the session policy.";
    }
    return "Private workspace; source changes require integration.";
  }
  return null;
}

function sourceDispositionDescription(
  disposition: NonNullable<AgentRunSession["run"]["detail"]>["result"]["sourceDisposition"],
): string | null {
  switch (disposition) {
    case "already_in_effective_workspace":
      return "Source changes are already in Main's effective workspace; this result is review/acknowledgement only.";
    case "pending_private_integration":
      return "Private source changes remain behind an integration boundary.";
    case "no_source_changes":
      return "This result has no source changes to integrate.";
    default:
      return null;
  }
}

const CAPABILITY_LABELS: Record<RunCapabilityState, string> = {
  ready: "Capabilities ready",
  blocked: "Capability blocked",
  transition_pending: "Capability transition pending",
  unavailable: "Capabilities unknown (legacy run)",
};

const RESULT_LABELS: Record<RunResultState, string> = {
  no_result_yet: "No result yet",
  collecting: "Collecting result",
  ready_for_review: "Ready for review",
  partially_accepted: "Partially accepted",
  accepted: "Result accepted",
  discarded: "Result discarded",
  retained_for_recovery: "Retained for recovery",
  unavailable: "Result unavailable",
};

const EXECUTION_LABELS: Record<RunExecutionState, string> = {
  source_only: "Source-only",
  unprepared: "Environment unprepared",
  preparing: "Environment preparing",
  queued: "Queued for execution",
  executing: "Executing",
  prepared: "Environment prepared",
  blocked: "Environment blocked",
  failed: "Environment failed",
  cancelled: "Environment cancelled",
};

const VALIDATION_LABELS: Record<RunValidationState, string> = {
  not_run: "validation not run",
  passed: "validation passed",
  failed: "validation failed",
  blocked: "validation blocked",
  unsettled: "validation unsettled",
  unavailable: "validation unavailable",
  stale: "validation evidence no longer current",
};

function shortHash(value: string): string {
  return value.length <= 10 ? value : `${value.slice(0, 8)}…`;
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function shortAttempt(attempt: string): string {
  return attempt.length <= 14 ? attempt : `${attempt.slice(0, 12)}…`;
}

function formatTimestamp(value: string | null | undefined): string | null {
  if (!value) return null;
  const parsed = Date.parse(value);
  if (Number.isNaN(parsed)) return null;
  return new Date(parsed).toLocaleString();
}

function cleanupFailureLabel(
  category:
    | "git_metadata"
    | "filesystem"
    | "locked"
    | "ambiguous_ownership"
    | "verification"
    | "owned_execution_active",
): string {
  switch (category) {
    case "locked":
      return "Workspace files are still in use";
    case "git_metadata":
      return "Git workspace cleanup did not finish";
    case "filesystem":
      return "Filesystem cleanup did not finish";
    case "ambiguous_ownership":
      return "Workspace ownership could not be verified";
    case "verification":
      return "Workspace cleanup could not be verified";
    case "owned_execution_active":
      return "A worker execution for this run is still owned or unsettled";
    default:
      return "Workspace cleanup did not finish";
  }
}

function operationalActionErrorMessage(action: string): string {
  switch (action) {
    case "retry_cleanup":
      return "Workspace cleanup could not be retried. Review the cleanup state before trying again.";
    case "resolve_fallout":
      return "Command fallout could not be resolved. Refresh the run state before trying again.";
    case "materialize_retained":
      return "Retained outputs could not be accepted. One or more target files may conflict with this result.";
    case "prepare_environment":
      return "Environment preparation could not start. Review the environment blocker before trying again.";
    case "run_validation":
      return "Validation could not run under the current run state.";
    default:
      return "The run action could not be completed.";
  }
}

function validationReasonLabel(state: RunValidationState): string | null {
  switch (state) {
    case "not_run":
      return "No validation evidence has been recorded for this workspace.";
    case "blocked":
      return "Validation could not complete under the current run state.";
    case "unsettled":
      return "The workspace changed while validation ran, so the evidence is not current.";
    case "unavailable":
      return "Validation evidence is unavailable for this run.";
    case "stale":
      return "Earlier validation evidence no longer matches the run's current identity.";
    default:
      return null;
  }
}

export function AgentRunOperationalPanel({
  session,
  onError,
}: {
  session: AgentRunSession;
  onError: (message: string | null) => void;
}) {
  const run = session.run;
  const detail = run.detail;
  const refreshRuns = async () => {
    const store = useAgentRunStore.getState();
    await store.load(run.parentSessionId);
    await store.loadDetail(run.parentSessionId, session.sessionId);
  };

  // The roster deliberately omits validation evidence. Hydrate the deep
  // projection only for the visible run surface; subsequent roster refreshes
  // preserve/re-fetch hydrated rows in agentRunStore.
  useEffect(() => {
    void useAgentRunStore
      .getState()
      .loadDetail(run.parentSessionId, session.sessionId)
      .catch((error) => {
        console.error("[agent-run] detail hydration failed", error);
        onError("Run details could not be loaded. Refresh the run to retry.");
      });
  }, [onError, run.parentSessionId, session.sessionId]);

  const runAction = async (label: string, action: () => Promise<unknown>) => {
    onError(null);
    try {
      await action();
    } catch (error) {
      // Backend errors retain full diagnostics for logs, but the normal run
      // surface must not echo worker-storage paths or internal identifiers.
      console.error(`[agent-run] ${label} failed`, error);
      onError(operationalActionErrorMessage(label));
      return;
    }
    try {
      await refreshRuns();
    } catch (error) {
      console.error(`[agent-run] ${label} completed but refresh failed`, error);
      onError(
        "The run action completed, but its current state could not be refreshed. Reload the run to see the durable result.",
      );
    }
  };

  if (!detail) {
    // A roster from an older backend has no detail projection; render nothing
    // rather than infer state.
    return null;
  }

  const actions = detail.actions;
  const retained = detail.result.retained;
  const workspaceDescription = workspacePlacementDescription(detail.workspace);
  const sourceDispositionCopy = sourceDispositionDescription(detail.result.sourceDisposition);
  const retainedPreview = retained
    ? retained.destinations.slice(0, RETAINED_PREVIEW_COUNT)
    : [];
  const retainedHiddenFromPanel = retained
    ? Math.max(0, retained.count - retainedPreview.length)
    : 0;
  const falloutUnresolved = run.fallout?.disposition === "unresolved";
  const validation = detail.validation;
  const actionButton = (
    label: string,
    text: string,
    available: boolean,
    action: () => Promise<unknown>,
    tone: "neutral" | "primary" = "neutral",
  ): ReactElement | null =>
    available ? (
      <button
        key={label}
        type="button"
        data-run-action={label}
        onClick={() => {
          void runAction(label, action);
        }}
        className={
          tone === "primary"
            ? "rounded-control px-2 py-1 text-label text-[var(--mode-accent)] hover:bg-[rgba(255,255,255,0.05)]"
            : "rounded-control px-2 py-1 text-label text-[var(--text-secondary)] hover:bg-[rgba(255,255,255,0.05)]"
        }
      >
        {text}
      </button>
    ) : null;

  const availableActions: Array<ReactElement | null> = [
    actionButton(
      "resolve_fallout",
      "Mark fallout resolved",
      actions.resolveFallout,
      () => resolveRunFallout(session.sessionId, run.parentSessionId),
      "primary",
    ),
    actionButton("retry_cleanup", "Retry cleanup", actions.retryCleanup, () =>
      retryRunCleanup(session.sessionId, run.parentSessionId),
    ),
    actionButton(
      "materialize_retained",
      "Accept retained outputs",
      actions.materializeRetained,
      () => materializeRunRetained(session.sessionId, run.parentSessionId),
    ),
    actionButton(
      "prepare_environment",
      "Prepare environment",
      actions.prepareEnvironment,
      () => prepareRunEnvironment(session.sessionId),
    ),
    actionButton("run_validation", "Run validation", actions.runValidation, () =>
      validateRunNow(session.sessionId, run.parentSessionId),
    ),
  ];
  const renderedActions = availableActions.filter(Boolean) as ReactElement[];

  return (
    <div
      data-run-operational-panel="true"
      data-operational-capability={detail.capability.state}
      data-operational-result={detail.result.state}
      className="w-full rounded-control border border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)] px-2.5 py-1.5"
    >
      {falloutUnresolved && (
        <div
          data-run-fallout-banner="true"
          className="mb-2 rounded-control border border-[rgba(201,76,76,0.5)] bg-[rgba(120,32,32,0.28)] px-2.5 py-2"
        >
          <div className="text-ui font-semibold text-[var(--status-red)]">
            Unresolved command fallout (Worker Result r{run.fallout?.resultRevision}).
          </div>
          <div className="mt-0.5 text-label text-[var(--text-secondary)]">
            Command effects have not been fully accounted for. This record can
            outlive a released private workspace. Live execution, unsettled
            source or artifacts, and unverified ownership still block release.
            Resolving fallout acknowledges the historical effects.
          </div>
        </div>
      )}

      <details data-run-operational-details="true">
        <summary className="flex cursor-pointer list-none items-center gap-2 text-label text-[var(--text-muted)] hover:text-[var(--text-secondary)] [&::-webkit-details-marker]:hidden">
          <span className="font-medium text-[var(--text-secondary)]">Run details</span>
          {detail.workspace && (
            <span className="truncate">{WORKSPACE_LABELS[detail.workspace.kind]}</span>
          )}
          <span aria-hidden="true">·</span>
          <span>{RESULT_LABELS[detail.result.state]}</span>
          {run.cleanup?.status === "failed" && (
            <span className="text-[var(--status-red)]">cleanup needs attention</span>
          )}
          {falloutUnresolved && (
            <span className="text-[var(--status-red)]">action required</span>
          )}
        </summary>

        <div className="mt-2 flex flex-col gap-1 border-t border-[var(--glass-border)] pt-2 text-label text-[var(--text-secondary)]">
        {detail.workspace && (
          <div data-operational-workspace={detail.workspace.kind} data-workspace-placement={detail.workspace.placement ?? ""} className="flex flex-col gap-0.5">
            <div className="flex items-center gap-2">
              <span className="shrink-0 text-[var(--text-muted)]">Workspace</span>
              <span className="truncate text-[var(--text-primary)]">
                {WORKSPACE_LABELS[detail.workspace.kind]}
              </span>
              {detail.workspace.selectedScope && (
                <span className="truncate text-[var(--text-muted)]">
                  scope: {detail.workspace.selectedScope}
                </span>
              )}
            </div>
            {workspaceDescription && (
              <span
                data-workspace-placement-reason={detail.workspace.placementReason ?? ""}
                data-workspace-isolation-request={detail.workspace.isolationRequest ?? ""}
                className="text-meta text-[var(--text-muted)]"
              >
                {workspaceDescription}
              </span>
            )}
          </div>
        )}

        <div className="flex items-center gap-2" data-operational-capability-row="true">
          <span className="shrink-0 text-[var(--text-muted)]">Capability</span>
          <span className="truncate text-[var(--text-primary)]">
            {CAPABILITY_LABELS[detail.capability.state]}
          </span>
              {detail.capability.transition && (
            <span className="truncate text-[var(--text-muted)]">
              lease {detail.capability.transition.fromRevision} →{" "}
              {detail.capability.transition.toRevision} ·{" "}
              {detail.capability.transition.requestedProfile}
            </span>
          )}
        </div>

        {detail.execution && (
          <div
            data-operational-execution={detail.execution.state}
            className="flex items-center gap-2"
          >
            <span className="shrink-0 text-[var(--text-muted)]">Environment</span>
            <span className="truncate text-[var(--text-primary)]">
              {EXECUTION_LABELS[detail.execution.state]}
            </span>
            {typeof detail.execution.estimatedBytes === "number" &&
              detail.execution.estimatedBytes > 0 && (
                <span className="text-[var(--text-muted)]">
                  est. {formatBytes(detail.execution.estimatedBytes)}
                </span>
              )}
            {detail.execution.failureKind && (
              <span className="text-[var(--status-red)]">
                cause: {detail.execution.failureKind.replace(/_/g, " ")}
              </span>
            )}
            {detail.execution.generation && (
              <span className="text-[var(--text-muted)]">
                generation {shortHash(detail.execution.generation)}
              </span>
            )}
          </div>
        )}

        <div data-operational-result-row="true" className="flex flex-wrap items-center gap-2">
          <span className="shrink-0 text-[var(--text-muted)]">Result</span>
          <span className="text-[var(--text-primary)]">
            {RESULT_LABELS[detail.result.state]}
          </span>
          {detail.result.gitDeltaPresent === true && (
            <span className="text-[var(--text-muted)]">Git changes present</span>
          )}
          {detail.result.gitDeltaPresent === false && (
            <span className="text-[var(--text-muted)]">No Git changes</span>
          )}
          {retained && retained.count > 0 && (
            <span className="text-[var(--text-muted)]">
              {retained.count} retained output file{retained.count === 1 ? "" : "s"} ·{" "}
              {formatBytes(retained.totalBytes)}
              {retainedHiddenFromPanel > 0
                ? ` (+${retainedHiddenFromPanel} not previewed)`
                : ""}
            </span>
          )}
          {detail.result.pendingArtifacts > 0 && (
            <span className="text-[var(--text-muted)]">
              {detail.result.pendingArtifacts} staged output file
              {detail.result.pendingArtifacts === 1 ? "" : "s"} (worker-owned,
              not yet published)
            </span>
          )}
        </div>
        {sourceDispositionCopy && (
          <div
            data-worker-result-source-disposition={detail.result.sourceDisposition ?? ""}
            className="text-meta text-[var(--text-muted)]"
          >
            {sourceDispositionCopy}
          </div>
        )}

        {retained && retained.count > 0 && (
          <div
            data-operational-retained="true"
            className="ml-1 flex flex-col gap-0.5 border-l border-[var(--glass-border)] pl-2"
          >
            {retainedPreview.map((destination) => (
                <span key={destination} className="mono truncate text-micro text-[var(--text-muted)]">
                  {destination}
                </span>
              ))}
            {retainedHiddenFromPanel > 0 && (
                <span className="text-micro text-[var(--text-muted)]">
                  …and {retainedHiddenFromPanel} more destinations in this
                  run&apos;s retained output.
                </span>
              )}
          </div>
        )}

        {validation && (
          <div data-operational-validation={validation.state} className="flex flex-col gap-1">
            <div className="flex flex-wrap items-center gap-2">
              <span className="shrink-0 text-[var(--text-muted)]">Validation</span>
              <span
                className={
                  validation.state === "passed"
                    ? "text-[var(--status-green)]"
                    : validation.state === "failed" || validation.state === "stale"
                      ? "text-[var(--status-red)]"
                      : "text-[var(--text-primary)]"
                }
              >
                {VALIDATION_LABELS[validation.state]}
              </span>
              {validation.current === false && (
                <span className="text-[var(--text-muted)]">
                  evidence is not bound to the run&apos;s current identity
                </span>
              )}
            </div>
            {validation.commands.length > 0 && (
              <div className="ml-1 flex flex-col gap-0.5 border-l border-[var(--glass-border)] pl-2">
                {validation.commands.slice(0, 3).map((command) => (
                  <div
                    key={command.id}
                    data-operational-validation-command={command.id}
                    className="flex flex-wrap items-center gap-2 text-micro"
                  >
                    <span className="text-[var(--text-primary)]">{command.label}</span>
                    <span
                      className={
                        command.outcome === "passed"
                          ? "text-[var(--status-green)]"
                          : "text-[var(--status-red)]"
                      }
                    >
                      {command.outcome}
                    </span>
                    {command.failureCause && (
                      <span className="text-[var(--text-muted)]">
                        cause: {command.failureCause.replace(/_/g, " ")}
                      </span>
                    )}
                    {typeof command.exitCode === "number" && (
                      <span className="text-[var(--text-muted)]">exit {command.exitCode}</span>
                    )}
                    {command.cacheHit && (
                      <span className="text-[var(--accent-gold)]">
                        reused from attempt {shortAttempt(command.reusedFromAttempt ?? "unknown")}
                      </span>
                    )}
                    {formatTimestamp(command.originalFinishedAt) && (
                      <span className="text-[var(--text-muted)]">
                        ran {formatTimestamp(command.originalFinishedAt)}
                      </span>
                    )}
                  </div>
                ))}
              </div>
            )}
            <details data-validation-provenance="true" className="ml-1">
              <summary className="cursor-pointer text-micro text-[var(--text-muted)] hover:text-[var(--text-secondary)]">
                validation provenance
              </summary>
              <div className="mono mt-1 flex flex-col gap-0.5 text-micro text-[var(--text-muted)]">
                {validationReasonLabel(validation.state) && (
                  <span>reason: {validationReasonLabel(validation.state)}</span>
                )}
                {typeof validation.workerResultRevision === "number" && (
                  <span>validated Worker Result: r{validation.workerResultRevision}</span>
                )}
                {validation.candidateHead && (
                  <span>candidate head: {shortHash(validation.candidateHead)}</span>
                )}
                {validation.environmentGeneration && (
                  <span>
                    environment generation: {shortHash(validation.environmentGeneration)}
                  </span>
                )}
                {validation.backendProfile && <span>backend: {validation.backendProfile}</span>}
                {validation.validatedRepositoryFingerprint && (
                  <span>
                    validated tree: {shortHash(validation.validatedRepositoryFingerprint)}
                  </span>
                )}
                {validation.updatedAt && (
                  <span>recorded: {formatTimestamp(validation.updatedAt)}</span>
                )}
                {validation.commands.map((command) => (
                  <span key={`prov-${command.id}`} className="border-t border-[rgba(255,255,255,0.06)] pt-0.5">
                    {command.label}: tree {shortHash(command.repositoryFingerprint ?? "")} →{" "}
                    {shortHash(command.postRepositoryFingerprint ?? "")}
                    {command.repositoryFingerprint !== command.postRepositoryFingerprint
                      ? " (source changed while the command ran)"
                      : ""}
                    {typeof command.preparationRevision === "number"
                      ? ` · preparation rev ${command.preparationRevision}`
                      : ""}
                    {formatTimestamp(command.originalStartedAt)
                      ? ` · started ${formatTimestamp(command.originalStartedAt)}`
                      : ""}
                  </span>
                ))}
              </div>
            </details>
          </div>
        )}

        {run.cleanup && run.cleanup.status !== "not_requested" && (
          <div data-operational-cleanup={run.cleanup.status} className="flex flex-wrap items-center gap-2">
            <span className="shrink-0 text-[var(--text-muted)]">Cleanup</span>
            {run.cleanup.status === "removed" && (
              <span className="text-[var(--text-primary)]">Workspace removed</span>
            )}
            {run.cleanup.status === "pending" && (
              <span className="text-[var(--text-primary)]">
                Workspace cleanup in progress
              </span>
            )}
            {run.cleanup.status === "failed" && (
              <span className="text-[var(--status-red)]">
                Workspace cleanup failed
                {run.cleanup.failure
                  ? ` — ${cleanupFailureLabel(run.cleanup.failure.category)}`
                  : ""}
              </span>
            )}
          </div>
        )}
        </div>

        {renderedActions.length > 0 && (
          <div data-run-operational-actions="true" className="mt-2 flex flex-wrap items-center gap-1 border-t border-[var(--glass-border)] pt-2">
            {renderedActions}
          </div>
        )}
      </details>
    </div>
  );
}
