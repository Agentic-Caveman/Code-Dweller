import { useCallback, useEffect, useMemo, useRef, useState, type DragEvent } from "react";
import {
  Check,
  ChevronDown,
  Clock,
  GitMerge,
  GripVertical,
  Plus,
  RotateCcw,
  Send,
  Trash2,
  X,
} from "lucide-react";
import {
  acceptPlanDraft,
  cancelPlanDraft,
  listPlanRevisions,
  requestPlanChanges,
  revertPlanDraft,
  savePlanDraft,
  type PlanEnvelope,
  type PlanPhase,
  type PlanTask,
  type WorkflowRevisionRecord,
} from "../ipc/planReview";
import type { TaskBoardTask, TaskStatus } from "../ipc/taskBoard";
import { useTaskBoardStore } from "../stores/taskBoardStore";

interface DraftError {
  code: string;
  message: string;
  phaseId?: string;
  taskId?: string;
}

const NODE_ID = /^[A-Za-z][A-Za-z0-9_-]{0,95}$/;

export function validatePlanDraft(plan: PlanEnvelope): DraftError[] {
  const errors: DraftError[] = [];
  const positions = new Map(plan.phases.map((phase, index) => [phase.id.trim(), index]));
  const phaseIds = new Set<string>();
  const taskIds = new Set<string>();
  for (const [phaseIndex, phase] of plan.phases.entries()) {
    const phaseId = phase.id.trim();
    if (!NODE_ID.test(phaseId)) {
      errors.push({ code: "INVALID_PHASE_IDENTITY", message: `Phase id "${phase.id}" is invalid.`, phaseId });
    }
    if (phaseIds.has(phaseId)) {
      errors.push({ code: "DUPLICATE_PHASE_ID", message: `Phase id "${phaseId}" appears more than once.`, phaseId });
    }
    phaseIds.add(phaseId);
    const dependencies = new Set<string>();
    for (const dependency of phase.dependsOn) {
      if (!positions.has(dependency)) errors.push({ code: "DANGLING_DEPENDENCY", message: `${phaseId} depends on missing phase ${dependency}.`, phaseId });
      if (dependency === phaseId) errors.push({ code: "SELF_DEPENDENCY", message: `${phaseId} cannot depend on itself.`, phaseId });
      if (dependencies.has(dependency)) errors.push({ code: "DUPLICATE_DEPENDENCY", message: `${phaseId} lists ${dependency} more than once.`, phaseId });
      dependencies.add(dependency);
      const predecessor = positions.get(dependency);
      if (dependency !== phaseId && predecessor !== undefined && predecessor >= phaseIndex) {
        errors.push({ code: "INVALID_PHASE_ORDER", message: `${phaseId} cannot move before required predecessor ${dependency}.`, phaseId });
      }
    }
    for (const task of phase.tasks) {
      const taskId = task.id.trim();
      if (!NODE_ID.test(taskId)) errors.push({ code: "INVALID_TASK_IDENTITY", message: `Task id "${task.id}" is invalid.`, phaseId, taskId });
      if (taskIds.has(taskId)) errors.push({ code: "DUPLICATE_TASK_ID", message: `Task id "${taskId}" appears more than once.`, phaseId, taskId });
      taskIds.add(taskId);
      if (!task.title.trim()) errors.push({ code: "INVALID_TASK_TITLE", message: `${taskId} needs a specific title.`, phaseId, taskId });
      if (!task.description.trim()) errors.push({ code: "INVALID_TASK_DESCRIPTION", message: `${taskId} needs an executable description.`, phaseId, taskId });
      if (!task.completionCriteria?.summary?.trim()) errors.push({ code: "MISSING_COMPLETION_CRITERIA", message: `${task.title || taskId} needs measurable completion criteria.`, phaseId, taskId });
      if (!task.evidenceRequirements?.length) errors.push({ code: "MISSING_EVIDENCE_KINDS", message: `${task.title || taskId} must declare evidence.`, phaseId, taskId });
      for (const input of task.inputs ?? []) {
        if (input.kind === "dependency" && input.fromPhase && !phase.dependsOn.includes(input.fromPhase)) {
          errors.push({ code: "INCOMPATIBLE_DEPENDENCY_CONTRACT", message: `${task.title || taskId} consumes ${input.fromPhase}, but the phase does not depend on it.`, phaseId, taskId });
        }
        if (input.path?.includes("\0") || input.query?.includes("\0")) {
          errors.push({ code: "INVALID_PATH_DECLARATION", message: `${task.title || taskId} contains an invalid path or query.`, phaseId, taskId });
        }
      }
    }
  }
  const visiting = new Set<string>();
  const visited = new Set<string>();
  const phaseById = new Map(plan.phases.map((phase) => [phase.id, phase]));
  const visit = (phaseId: string, stack: string[]) => {
    if (visiting.has(phaseId)) {
      errors.push({ code: "CIRCULAR_DEPENDENCY", message: `Cycle detected: ${[...stack, phaseId].join(" -> ")}.`, phaseId });
      return;
    }
    if (visited.has(phaseId)) return;
    visiting.add(phaseId);
    for (const dependency of phaseById.get(phaseId)?.dependsOn ?? []) {
      if (phaseById.has(dependency)) visit(dependency, [...stack, phaseId]);
    }
    visiting.delete(phaseId);
    visited.add(phaseId);
  };
  for (const phase of plan.phases) visit(phase.id, []);
  return errors;
}

function backendErrorMessage(error: WorkflowRevisionRecord["validation"]["errors"][number]): string {
  const details = Object.entries(error)
    .filter(([key]) => key !== "code")
    .map(([, value]) => Array.isArray(value) ? value.join(" -> ") : String(value))
    .filter(Boolean)
    .join(" · ");
  return `${error.code.replace(/_/g, " ").toLowerCase()}${details ? `: ${details}` : ""}`;
}

function replaceRevision(
  revisions: WorkflowRevisionRecord[],
  revision: WorkflowRevisionRecord,
): WorkflowRevisionRecord[] {
  return [revision, ...revisions.filter((candidate) => candidate.revisionId !== revision.revisionId)];
}

function statusTone(status: TaskStatus | "not_started"): string {
  if (status === "completed") return "border-[rgba(79,176,128,0.5)] bg-[rgba(79,176,128,0.09)] text-[var(--status-green)]";
  if (status === "active") return "border-[rgba(201,168,76,0.55)] bg-[rgba(201,168,76,0.1)] text-[var(--accent-gold)]";
  if (status.includes("blocked") || status === "interrupted" || status === "failed") return "border-[rgba(217,85,85,0.5)] bg-[rgba(217,85,85,0.08)] text-[var(--status-red)]";
  return "border-[var(--glass-border)] bg-[rgba(255,255,255,0.025)] text-[var(--text-secondary)]";
}

function elapsedSince(value: string | null | undefined, now: number): string | null {
  if (!value) return null;
  const start = Date.parse(value);
  if (!Number.isFinite(start)) return null;
  const seconds = Math.max(0, Math.floor((now - start) / 1000));
  if (seconds < 60) return `${seconds}s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  return `${Math.floor(seconds / 3600)}h ${Math.floor((seconds % 3600) / 60)}m`;
}

export function PlanDagSurface() {
  const boardTasks = useTaskBoardStore((state) => state.tasks);
  const attempts = useTaskBoardStore((state) => state.currentAttempts);
  const loadBoard = useTaskBoardStore((state) => state.loadSnapshot);
  const [revisions, setRevisions] = useState<WorkflowRevisionRecord[]>([]);
  const [activeRevisionId, setActiveRevisionId] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const [selected, setSelected] = useState<{ phaseId: string; taskId?: string } | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [noteOpen, setNoteOpen] = useState(false);
  const [revisionNote, setRevisionNote] = useState("");
  const [draggedPhase, setDraggedPhase] = useState<string | null>(null);
  const [phaseDrop, setPhaseDrop] = useState<{ id: string; invalid: boolean } | null>(null);
  const [draggedTask, setDraggedTask] = useState<{ phaseId: string; taskId: string } | null>(null);
  const [now, setNow] = useState(Date.now());
  const saveChainRef = useRef<Promise<void>>(Promise.resolve());
  const saveSequenceRef = useRef(0);
  const pendingSavesRef = useRef(0);

  const refresh = useCallback(async (autoOpenDraft = false) => {
    if (pendingSavesRef.current > 0) return;
    const next = await listPlanRevisions();
    setRevisions(next);
    const draft = next.find((revision) => revision.status === "draft");
    setActiveRevisionId((current) => current && next.some((revision) => revision.revisionId === current)
      ? current
      : draft?.revisionId ?? next.find((revision) => revision.status === "accepted")?.revisionId ?? null);
    if (autoOpenDraft && draft) setOpen(true);
  }, []);

  useEffect(() => {
    void refresh(true).catch((cause) => setError(String(cause)));
    void loadBoard().catch(() => undefined);
    const interval = window.setInterval(() => {
      void refresh(false).catch(() => undefined);
      void loadBoard().catch(() => undefined);
    }, 3_000);
    return () => window.clearInterval(interval);
  }, [refresh, loadBoard]);

  useEffect(() => {
    const interval = window.setInterval(() => setNow(Date.now()), 1_000);
    return () => window.clearInterval(interval);
  }, []);

  const revision = revisions.find((candidate) => candidate.revisionId === activeRevisionId) ?? null;
  const editable = revision?.status === "draft";
  const localErrors = useMemo(() => revision ? validatePlanDraft(revision.plan) : [], [revision]);
  const allErrors = useMemo(() => {
    if (!revision) return localErrors;
    const backend = revision.validation.errors.map((validationError) => ({
      code: validationError.code,
      message: backendErrorMessage(validationError),
      phaseId: validationError.phaseId,
      taskId: validationError.taskId,
    }));
    const keys = new Set(localErrors.map((entry) => `${entry.code}:${entry.phaseId}:${entry.taskId}`));
    return [...localErrors, ...backend.filter((entry) => !keys.has(`${entry.code}:${entry.phaseId}:${entry.taskId}`))];
  }, [revision, localErrors]);

  const workflowTasks = useMemo(() => {
    if (!revision?.materializedParentTaskId) return [];
    return boardTasks.filter((task) => task.agentic?.parentTaskId === revision.materializedParentTaskId);
  }, [revision?.materializedParentTaskId, boardTasks]);
  const taskByNode = useMemo(() => new Map(
    workflowTasks
      .filter((task) => task.agentic?.planNodeId)
      .map((task) => [task.agentic!.planNodeId!, task]),
  ), [workflowTasks]);
  const completedCount = workflowTasks.filter((task) => task.status === "completed").length;
  const totalCount = revision?.plan.phases.reduce((sum, phase) => sum + phase.tasks.length, 0) ?? 0;

  useEffect(() => {
    if (!revision || selected) return;
    const first = revision.plan.phases[0];
    if (first) setSelected({ phaseId: first.id, taskId: first.tasks[0]?.id });
  }, [revision, selected]);

  const commitPlan = (plan: PlanEnvelope) => {
    if (!revision || !editable) return;
    const revisionId = revision.revisionId;
    const sequence = ++saveSequenceRef.current;
    pendingSavesRef.current += 1;
    const optimistic = { ...revision, plan, validation: { valid: false, errors: [] } };
    setRevisions((current) => replaceRevision(current, optimistic));
    setBusy("save");
    setError(null);
    saveChainRef.current = saveChainRef.current.then(async () => {
      let refreshAfterFailure = false;
      try {
        const saved = await savePlanDraft(revisionId, plan);
        if (sequence === saveSequenceRef.current) {
          setRevisions((current) => replaceRevision(current, saved));
          setError(null);
        }
      } catch (cause) {
        if (sequence === saveSequenceRef.current) {
          setError(String(cause));
          refreshAfterFailure = true;
        }
      } finally {
        pendingSavesRef.current = Math.max(0, pendingSavesRef.current - 1);
        if (pendingSavesRef.current === 0) {
          setBusy(null);
          if (refreshAfterFailure) void refresh(false);
        }
      }
    });
  };

  const updatePhase = (phaseId: string, update: (phase: PlanPhase) => PlanPhase) => {
    if (!revision) return;
    commitPlan({
      ...revision.plan,
      phases: revision.plan.phases.map((phase) => phase.id === phaseId ? update(phase) : phase),
    });
  };

  const updateTask = (phaseId: string, taskId: string, update: (task: PlanTask) => PlanTask) => {
    updatePhase(phaseId, (phase) => ({
      ...phase,
      tasks: phase.tasks.map((task) => task.id === taskId ? update(task) : task),
    }));
  };

  const reorderedPhases = (sourceId: string, targetId: string) => {
    if (!revision || sourceId === targetId) return revision?.plan ?? null;
    const phases = [...revision.plan.phases];
    const source = phases.findIndex((phase) => phase.id === sourceId);
    const target = phases.findIndex((phase) => phase.id === targetId);
    if (source < 0 || target < 0) return null;
    const [moved] = phases.splice(source, 1);
    phases.splice(target, 0, moved);
    return { ...revision.plan, phases };
  };

  const onPhaseDragOver = (event: DragEvent, targetId: string) => {
    if (!draggedPhase) return;
    event.preventDefault();
    const candidate = reorderedPhases(draggedPhase, targetId);
    setPhaseDrop({
      id: targetId,
      invalid: candidate ? validatePlanDraft(candidate).some((entry) => entry.code === "INVALID_PHASE_ORDER" || entry.code === "CIRCULAR_DEPENDENCY") : true,
    });
  };

  const dropPhase = (targetId: string) => {
    if (!draggedPhase) return;
    const candidate = reorderedPhases(draggedPhase, targetId);
    if (candidate) commitPlan(candidate);
    setDraggedPhase(null);
    setPhaseDrop(null);
  };

  const dropTask = (phaseId: string, targetTaskId: string) => {
    if (!revision || !draggedTask || draggedTask.phaseId !== phaseId) return;
    const phase = revision.plan.phases.find((candidate) => candidate.id === phaseId);
    if (!phase) return;
    const tasks = [...phase.tasks];
    const source = tasks.findIndex((task) => task.id === draggedTask.taskId);
    const target = tasks.findIndex((task) => task.id === targetTaskId);
    if (source >= 0 && target >= 0) {
      const [moved] = tasks.splice(source, 1);
      tasks.splice(target, 0, moved);
      updatePhase(phaseId, (candidate) => ({ ...candidate, tasks }));
    }
    setDraggedTask(null);
  };

  const runAction = async (name: string, action: () => Promise<void>) => {
    setBusy(name);
    setError(null);
    try {
      await action();
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(null);
    }
  };

  const selectedPhase = revision?.plan.phases.find((phase) => phase.id === selected?.phaseId) ?? null;
  const selectedTask = selectedPhase?.tasks.find((task) => task.id === selected?.taskId) ?? null;
  const selectedRuntimeTask = selectedTask ? taskByNode.get(selectedTask.id) : undefined;

  if (!revision) return null;

  return (
    <>
      {!open && (
        <button type="button" data-plan-dag-launcher onClick={() => setOpen(true)} className="fixed bottom-5 left-1/2 z-[90] flex -translate-x-1/2 items-center gap-2 rounded-full border border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(22,22,25,0.96)] px-4 py-2 text-[10px] font-bold uppercase tracking-[1px] text-[var(--mode-accent)] shadow-[0_12px_35px_rgba(0,0,0,0.4)]">
          <GitMerge size={13} /> {editable ? "Review plan" : "Workflow map"}
        </button>
      )}
      {open && (
        <div className="fixed inset-0 z-[145] bg-[rgba(8,8,10,0.82)] p-4 backdrop-blur-[12px]" data-plan-dag-surface>
          <section className="mx-auto flex h-full max-w-[1540px] flex-col overflow-hidden rounded-[14px] border border-[var(--glass-border-hi)] bg-[rgba(20,20,23,0.98)] shadow-[0_28px_90px_rgba(0,0,0,0.58)]">
            <header className="flex min-h-[62px] items-center gap-3 border-b border-[var(--glass-border)] px-5">
              <GitMerge size={17} className="text-[var(--mode-accent)]" />
              <div className="min-w-0">
                <div className="mono text-[9px] uppercase tracking-[1.4px] text-[var(--text-muted)]">{editable ? "Plan review" : "Live workflow map"} · revision {revision.revisionNumber}</div>
                <h2 className="m-0 truncate text-[16px] font-extrabold text-[var(--text-primary)]">{revision.plan.intentSummary || revision.plan.userRequest || "Execution plan"}</h2>
              </div>
              {!editable && <div className="mono ml-4 rounded-full border border-[rgba(79,176,128,0.35)] px-3 py-1 text-[10px] text-[var(--status-green)]">{completedCount}/{totalCount} complete</div>}
              <select value={revision.revisionId} onChange={(event) => { setActiveRevisionId(event.currentTarget.value); setSelected(null); }} className="mono ml-auto h-8 rounded-[7px] border border-[var(--glass-border)] bg-[rgba(255,255,255,0.03)] px-2 text-[9px] text-[var(--text-secondary)]">
                {revisions.map((candidate) => <option key={candidate.revisionId} value={candidate.revisionId}>r{candidate.revisionNumber} · {candidate.status}</option>)}
              </select>
              {editable && (
                <>
                  <button type="button" disabled={Boolean(busy)} onClick={() => void runAction("revert", async () => { const next = await revertPlanDraft(revision.revisionId); setRevisions((current) => replaceRevision(current, next)); setSelected(null); })} className="mono flex h-8 items-center gap-1.5 rounded-[7px] border border-[var(--glass-border)] px-3 text-[9px] font-semibold uppercase text-[var(--text-secondary)] disabled:opacity-50"><RotateCcw size={11} /> Revert</button>
                  <button type="button" disabled={Boolean(busy)} onClick={() => setNoteOpen(true)} className="mono flex h-8 items-center gap-1.5 rounded-[7px] border border-[var(--glass-border)] px-3 text-[9px] font-semibold uppercase text-[var(--text-secondary)] disabled:opacity-50"><Send size={11} /> Request Changes</button>
                  <button type="button" disabled={Boolean(busy) || allErrors.length > 0 || !revision.validation.valid} title={allErrors[0]?.message} onClick={() => void runAction("accept", async () => { const result = await acceptPlanDraft(revision.revisionId); setRevisions((current) => replaceRevision(current, result.revision)); await loadBoard(); })} className="mono flex h-8 items-center gap-1.5 rounded-[7px] border border-[rgba(79,176,128,0.45)] bg-[rgba(79,176,128,0.09)] px-3 text-[9px] font-bold uppercase text-[var(--status-green)] disabled:cursor-not-allowed disabled:opacity-35"><Check size={11} /> Accept &amp; Run</button>
                  <button type="button" disabled={Boolean(busy)} onClick={() => void runAction("cancel", async () => { await cancelPlanDraft(revision.revisionId); await refresh(false); setOpen(false); })} className="mono h-8 rounded-[7px] border border-[rgba(217,85,85,0.35)] px-3 text-[9px] font-semibold uppercase text-[var(--status-red)] disabled:opacity-50">Cancel Plan</button>
                </>
              )}
              <button type="button" aria-label="Close plan" onClick={() => setOpen(false)} className="text-[var(--text-muted)] hover:text-[var(--text-primary)]"><X size={18} /></button>
            </header>
            {(error || allErrors.length > 0) && (
              <div className="max-h-24 overflow-auto border-b border-[rgba(217,85,85,0.24)] bg-[rgba(217,85,85,0.045)] px-5 py-2">
                {error && <div className="text-[10px] font-semibold text-[var(--status-red)]">{error}</div>}
                {allErrors.map((entry, index) => <div key={`${entry.code}-${index}`} className="mono text-[9px] leading-5 text-[var(--status-red)]">{entry.message}</div>)}
              </div>
            )}
            <div className="grid min-h-0 flex-1 grid-cols-[minmax(0,1fr)_330px]">
              <div className="min-w-0 overflow-auto p-5">
                <div className="relative flex min-w-max items-start gap-16 pt-20">
                  <svg
                    aria-label="Plan dependency graph"
                    className="pointer-events-none absolute left-0 top-0 h-20 overflow-visible"
                    width={Math.max(250, (revision.plan.phases.length * 314) - 64)}
                    height={80}
                  >
                    <defs>
                      <marker id="plan-edge-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
                        <path d="M 0 0 L 10 5 L 0 10 z" fill="var(--mode-accent)" />
                      </marker>
                      <marker id="plan-edge-arrow-blocked" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
                        <path d="M 0 0 L 10 5 L 0 10 z" fill="var(--status-red)" />
                      </marker>
                    </defs>
                    {revision.plan.phases.flatMap((phase, targetIndex) => phase.dependsOn.map((dependencyId, dependencyIndex) => {
                      const sourceIndex = revision.plan.phases.findIndex((candidate) => candidate.id === dependencyId);
                      if (sourceIndex < 0) return null;
                      const targetTasks = phase.tasks.map((task) => taskByNode.get(task.id)).filter(Boolean) as TaskBoardTask[];
                      const blocked = targetTasks.some((task) => task.status.includes("blocked") || task.status === "interrupted" || task.status === "failed");
                      const sourceX = (sourceIndex * 314) + 250;
                      const targetX = targetIndex * 314;
                      const span = Math.max(1, targetIndex - sourceIndex);
                      const lift = Math.max(8, 52 - Math.min(42, (span * 9) + (dependencyIndex * 5)));
                      return (
                        <path
                          key={`${dependencyId}-${phase.id}`}
                          d={`M ${sourceX} 62 C ${sourceX + 28} ${lift}, ${targetX - 28} ${lift}, ${targetX} 62`}
                          fill="none"
                          stroke={blocked ? "var(--status-red)" : "var(--mode-accent)"}
                          strokeOpacity={blocked ? 0.9 : 0.56}
                          strokeWidth={blocked ? 2 : 1.4}
                          markerEnd={blocked ? "url(#plan-edge-arrow-blocked)" : "url(#plan-edge-arrow)"}
                        >
                          <title>{`${dependencyId} enables ${phase.id}${blocked ? " (blocked)" : ""}`}</title>
                        </path>
                      );
                    }))}
                  </svg>
                  {revision.plan.phases.map((phase, phaseIndex) => {
                    const phaseErrors = allErrors.filter((entry) => entry.phaseId === phase.id && !entry.taskId);
                    return (
                        <article
                          key={phase.id}
                          draggable={editable}
                          onDragStart={() => setDraggedPhase(phase.id)}
                          onDragEnd={() => { setDraggedPhase(null); setPhaseDrop(null); }}
                          onDragOver={(event) => onPhaseDragOver(event, phase.id)}
                          onDrop={() => dropPhase(phase.id)}
                          className={`w-[250px] rounded-[11px] border p-3 transition ${phaseErrors.length ? "border-[rgba(217,85,85,0.65)]" : phaseDrop?.id === phase.id ? phaseDrop.invalid ? "border-[rgba(217,85,85,0.8)] bg-[rgba(217,85,85,0.06)]" : "border-[rgba(79,176,128,0.7)]" : "border-[var(--glass-border-hi)] bg-[rgba(255,255,255,0.018)]"}`}
                        >
                          <div className="flex items-center gap-2">
                            {editable && <GripVertical size={12} className="cursor-grab text-[var(--text-muted)]" />}
                            <span className="mono text-[8px] uppercase tracking-[1.2px] text-[var(--text-muted)]">Phase {phaseIndex + 1}</span>
                            <span className="mono ml-auto text-[8px] text-[var(--text-muted)]">{phase.tasks.length} tasks</span>
                          </div>
                          <button type="button" onClick={() => setSelected({ phaseId: phase.id })} className="mt-2 block w-full text-left text-[13px] font-extrabold text-[var(--text-primary)]">{phase.description || phase.id}</button>
                          {phase.dependsOn.length > 0 && <div className="mono mt-1 text-[8px] text-[var(--text-muted)]">after {phase.dependsOn.join(" + ")}</div>}
                          <div className="mt-3 flex flex-col gap-2">
                            {phase.tasks.map((task) => {
                              const runtimeTask = taskByNode.get(task.id);
                              const taskErrors = allErrors.filter((entry) => entry.taskId === task.id);
                              const attempt = runtimeTask ? attempts[runtimeTask.taskId] : undefined;
                              const latestStateAt = runtimeTask
                                ? [...runtimeTask.stateHistory].reverse().find((transition) => transition.to === runtimeTask.status)?.at
                                : null;
                              const elapsed = elapsedSince(attempt?.startedAt ?? runtimeTask?.lockedAt ?? latestStateAt, now);
                              const attemptNumber = runtimeTask
                                ? attempt?.attemptNumber ?? Math.max(1, (runtimeTask.agentic?.attemptLedger?.filter((entry) => entry.actor !== "REVIEWER").length ?? 0) + 1)
                                : null;
                              return (
                                <button
                                  key={task.id}
                                  type="button"
                                  draggable={editable}
                                  onDragStart={(event) => { event.stopPropagation(); setDraggedTask({ phaseId: phase.id, taskId: task.id }); }}
                                  onDragOver={(event) => { if (draggedTask?.phaseId === phase.id) event.preventDefault(); }}
                                  onDrop={(event) => { event.stopPropagation(); dropTask(phase.id, task.id); }}
                                  onClick={() => setSelected({ phaseId: phase.id, taskId: task.id })}
                                  className={`rounded-[8px] border px-2.5 py-2 text-left transition ${taskErrors.length ? "border-[rgba(217,85,85,0.65)] bg-[rgba(217,85,85,0.05)]" : statusTone(runtimeTask?.status ?? "not_started")} ${selected?.taskId === task.id ? "ring-1 ring-[rgba(var(--mode-accent-rgb),0.5)]" : ""}`}
                                >
                                  <span className="block truncate text-[10px] font-bold">{task.title || task.id}</span>
                                  {!editable && <span className="mono mt-1 flex items-center gap-1.5 text-[8px] uppercase"><span>{runtimeTask?.status.replace(/_/g, " ") ?? "not started"}</span>{attemptNumber && <span>· attempt {attemptNumber}{attemptNumber > 1 ? " · rework" : ""}</span>}{elapsed && <span>· {elapsed}</span>}</span>}
                                </button>
                              );
                            })}
                          </div>
                          {editable && <button type="button" onClick={() => { const id = `task_${crypto.randomUUID().replace(/-/g, "")}`; const task: PlanTask = { id, title: "Follow-up work", description: "Describe the follow-up work", completionCriteria: { summary: "Define measurable completion" }, inputs: [], output: { kind: "none", reason: "Awaiting task definition" }, expectedDeliverables: [], evidenceRequirements: [{ id: `${id}_proof`, kind: "inline_analysis", checks: "Completion criteria are met" }] }; updatePhase(phase.id, (candidate) => ({ ...candidate, tasks: [...candidate.tasks, task] })); setSelected({ phaseId: phase.id, taskId: id }); }} className="mono mt-3 flex h-8 w-full items-center justify-center gap-1 rounded-[6px] border border-dashed border-[var(--glass-border)] text-[8px] uppercase text-[var(--text-muted)] hover:text-[var(--mode-accent)]"><Plus size={10} /> Add future task</button>}
                        </article>
                    );
                  })}
                </div>
              </div>
              <aside className="overflow-auto border-l border-[var(--glass-border)] bg-[rgba(255,255,255,0.012)] p-4">
                <div className="mono text-[9px] font-bold uppercase tracking-[1.3px] text-[var(--text-muted)]">{selectedTask ? "Task inspector" : "Phase inspector"}</div>
                {selectedPhase && !selectedTask && (
                  <div className="mt-4 space-y-4">
                    <label className="block text-[9px] font-semibold text-[var(--text-secondary)]">Description<textarea disabled={!editable} value={selectedPhase.description} onChange={(event) => updatePhase(selectedPhase.id, (phase) => ({ ...phase, description: event.currentTarget.value }))} className="mt-1 min-h-20 w-full rounded-[7px] border border-[var(--glass-border)] bg-[rgba(255,255,255,0.025)] p-2 text-[11px] text-[var(--text-primary)] outline-none disabled:opacity-75" /></label>
                    <div><div className="mb-2 text-[9px] font-semibold text-[var(--text-secondary)]">Dependencies</div>{revision.plan.phases.filter((phase) => phase.id !== selectedPhase.id).map((phase) => <label key={phase.id} className="flex h-7 items-center gap-2 text-[9px] text-[var(--text-secondary)]"><input type="checkbox" disabled={!editable} checked={selectedPhase.dependsOn.includes(phase.id)} onChange={(event) => updatePhase(selectedPhase.id, (current) => ({ ...current, dependsOn: event.currentTarget.checked ? [...current.dependsOn, phase.id] : current.dependsOn.filter((id) => id !== phase.id) }))} />{phase.description || phase.id}</label>)}</div>
                  </div>
                )}
                {selectedPhase && selectedTask && (
                  <div className="mt-4 space-y-3">
                    <label className="block text-[9px] font-semibold text-[var(--text-secondary)]">Title<input disabled={!editable} value={selectedTask.title} onChange={(event) => updateTask(selectedPhase.id, selectedTask.id, (task) => ({ ...task, title: event.currentTarget.value }))} className="mt-1 h-9 w-full rounded-[7px] border border-[var(--glass-border)] bg-[rgba(255,255,255,0.025)] px-2 text-[11px] font-bold text-[var(--text-primary)] outline-none disabled:opacity-75" /></label>
                    <label className="block text-[9px] font-semibold text-[var(--text-secondary)]">Description<textarea disabled={!editable} value={selectedTask.description} onChange={(event) => updateTask(selectedPhase.id, selectedTask.id, (task) => ({ ...task, description: event.currentTarget.value }))} className="mt-1 min-h-20 w-full rounded-[7px] border border-[var(--glass-border)] bg-[rgba(255,255,255,0.025)] p-2 text-[10px] text-[var(--text-primary)] outline-none disabled:opacity-75" /></label>
                    <label className="block text-[9px] font-semibold text-[var(--text-secondary)]">Completion criteria<textarea disabled={!editable} value={selectedTask.completionCriteria?.summary ?? ""} onChange={(event) => updateTask(selectedPhase.id, selectedTask.id, (task) => ({ ...task, completionCriteria: { ...task.completionCriteria, summary: event.currentTarget.value } }))} className="mt-1 min-h-16 w-full rounded-[7px] border border-[var(--glass-border)] bg-[rgba(255,255,255,0.025)] p-2 text-[10px] text-[var(--text-primary)] outline-none disabled:opacity-75" /></label>
                    <details open className="rounded-[7px] border border-[var(--glass-border)] p-2"><summary className="flex cursor-pointer items-center gap-1 text-[9px] font-semibold text-[var(--text-secondary)]"><ChevronDown size={10} /> Inputs, output &amp; deliverables</summary><pre className="mono mt-2 max-h-52 overflow-auto whitespace-pre-wrap text-[8px] leading-4 text-[var(--text-muted)]">{JSON.stringify({ inputs: selectedTask.inputs, output: selectedTask.output, expectedDeliverables: selectedTask.expectedDeliverables, evidenceRequirements: selectedTask.evidenceRequirements }, null, 2)}</pre></details>
                    {!editable && selectedRuntimeTask && <div className="rounded-[7px] border border-[var(--glass-border)] p-2 text-[9px] text-[var(--text-secondary)]"><div className="font-bold text-[var(--text-primary)]">Runtime</div><div className="mt-1">{selectedRuntimeTask.status.replace(/_/g, " ")}</div>{selectedRuntimeTask.agentic?.blockedReason && <div className="mt-1 text-[var(--status-red)]">Blocked: {selectedRuntimeTask.agentic.blockedReason}</div>}<button type="button" onClick={() => document.querySelector(`[data-task-id="${selectedRuntimeTask.taskId}"]`)?.scrollIntoView({ behavior: "smooth", block: "center" })} className="mono mt-2 text-[8px] uppercase text-[var(--mode-accent)]">Open on Task Board</button></div>}
                    {editable && <button type="button" onClick={() => { updatePhase(selectedPhase.id, (phase) => ({ ...phase, tasks: phase.tasks.filter((task) => task.id !== selectedTask.id) })); setSelected({ phaseId: selectedPhase.id }); }} className="mono flex h-8 items-center gap-1.5 rounded-[7px] border border-[rgba(217,85,85,0.32)] px-3 text-[8px] uppercase text-[var(--status-red)]"><Trash2 size={10} /> Remove future task</button>}
                  </div>
                )}
              </aside>
            </div>
            <footer className="mono flex min-h-9 items-center gap-3 border-t border-[var(--glass-border)] px-5 text-[8px] uppercase tracking-[0.8px] text-[var(--text-muted)]"><Clock size={10} />{busy ? `${busy}...` : editable ? revision.validation.valid && allErrors.length === 0 ? "Backend-valid draft · ready to accept" : `${allErrors.length} validation issue${allErrors.length === 1 ? "" : "s"}` : `Accepted ${revision.acceptedAt ? new Date(revision.acceptedAt).toLocaleString() : ""}`}</footer>
          </section>
          {noteOpen && (
            <div className="absolute inset-0 z-10 flex items-center justify-center bg-[rgba(8,8,10,0.72)] p-4">
              <div className="w-[min(520px,100%)] rounded-[12px] border border-[var(--glass-border-hi)] bg-[rgba(24,24,28,0.99)] p-4">
                <h3 className="m-0 text-[14px] font-extrabold">Request plan changes</h3>
                <p className="mt-1 text-[10px] text-[var(--text-muted)]">CAVEMAN receives the original request, valid base, edited draft, graph diff, validation errors, and this note.</p>
                <textarea autoFocus value={revisionNote} onChange={(event) => setRevisionNote(event.currentTarget.value)} placeholder="What should change?" className="mt-3 min-h-28 w-full rounded-[8px] border border-[var(--glass-border)] bg-[rgba(255,255,255,0.025)] p-3 text-[11px] outline-none" />
                <div className="mt-3 flex justify-end gap-2"><button type="button" onClick={() => setNoteOpen(false)} className="mono h-8 rounded-[7px] border border-[var(--glass-border)] px-3 text-[9px] uppercase">Close</button><button type="button" disabled={!revisionNote.trim() || Boolean(busy)} onClick={() => void runAction("request changes", async () => { const result = await requestPlanChanges(revision.revisionId, revisionNote); if (!result.replaced && result.reason) throw new Error(result.reason); setRevisions((current) => replaceRevision(current.filter((candidate) => candidate.revisionId !== revision.revisionId), result.revision)); setActiveRevisionId(result.revision.revisionId); setRevisionNote(""); setNoteOpen(false); setSelected(null); })} className="mono h-8 rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.4)] px-3 text-[9px] font-bold uppercase text-[var(--mode-accent)] disabled:opacity-40">Send to CAVEMAN</button></div>
              </div>
            </div>
          )}
        </div>
      )}
    </>
  );
}
