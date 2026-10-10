/**
 * The turn-edit evidence model the transcript diff cards are built on.
 *
 * A chat card is a durable historical claim: "this turn changed this file by
 * this much". The live `pendingDiffs` / `appliedDiffs` stores are a different
 * claim — "this is what the workspace looks like right now". Reading one to
 * answer the other is what let a later edit to the same path silently rewrite
 * an older card's body, and what made the old Undo a path-wide rollback that
 * could clobber work it never saw.
 *
 * So the rules live here, away from React, and both surfaces ask this module:
 *
 *  - the card body comes from the turn's own evidence page, or it is honestly
 *    absent. It is never borrowed from a current same-path diff;
 *  - the only live diff a card may show is a staging that is still awaiting
 *    Accept/Reject and belongs to that card's own turn;
 *  - Undo is bound to the turn's evidence id — one command per tracked turn —
 *    and coverage decides whether an exact inverse exists at all.
 */

import type {
  PendingDiff,
  TurnEditDiffPage,
  TurnUndoResult,
  TurnUndoStatus,
} from "../ipc/codeMode";
import type { DiffCardLifecycle, ToolTimelineItem } from "./toolTimeline";

export type TurnEditCoverage = "tracked" | "untracked_mutation" | "unsupported";
export type DiffCardItem = Extract<ToolTimelineItem, { kind: "diffCard" }>;

/** The backend's hard per-page response cap (`MAX_TURN_EDIT_DIFF_PAGE_BYTES`).
 *  Asking for more is clamped server-side; asking for exactly this keeps a
 *  full page per round trip. */
export const EVIDENCE_DIFF_PAGE_BYTES = 64 * 1024;

/** A client-side loop bound on "Load more".
 *
 *  The backend already stops handing out cursors at its cap, so this is not the
 *  real limit — it is a guard so a cursor that never advances (a backend bug, a
 *  record that grew between pages) cannot spin the card forever. When it trips
 *  the card says the body is a recorded prefix instead of pretending the diff
 *  ended. */
export const EVIDENCE_DIFF_MAX_PAGES = 64;

/* ------------------------------------------------------------------ *
 * Coverage: does this card have an exact inverse?
 * ------------------------------------------------------------------ */

export type UndoBlockReason = "missing_evidence" | "untracked_mutation" | "unsupported";

export const UNDO_BLOCK_COPY: Record<UndoBlockReason, string> = {
  missing_evidence:
    "recorded before per-turn edit evidence existed, so there is no exact change list to undo",
  untracked_mutation:
    "Code Dweller can show this change, but it cannot safely undo only this turn without risking later edits",
  unsupported:
    "Code Dweller can show this change, but it cannot safely undo only this turn without risking later edits",
};

/** Why this card cannot offer Undo, or `null` when it can.
 *
 *  A durable evidence id is the authority. A card without one is legacy: its
 *  change was never bound to a turn, so there is nothing exact to roll back —
 *  which is exactly why the old path-wide undo existed and why it is not
 *  reachable from here. */
export function undoBlockReason(item: Pick<DiffCardItem, "evidenceId" | "coverage">): UndoBlockReason | null {
  // Coverage is the stronger statement. A current turn can contain a tracked
  // write and then an out-of-band/Flint mutation that has no evidence id of
  // its own; calling that "recorded before per-turn evidence existed" is both
  // false and deeply confusing. Report the actual limitation first.
  if (item.coverage === "untracked_mutation" || item.coverage === "unsupported") return item.coverage;
  if (!item.evidenceId) return "missing_evidence";
  return null;
}

export function undoBlockLabel(item: { path: string }, reason: UndoBlockReason): string {
  return `${item.path} — Undo unavailable: ${UNDO_BLOCK_COPY[reason]}`;
}

/* ------------------------------------------------------------------ *
 * Live staging: the one live diff a historical card may still read
 * ------------------------------------------------------------------ */

/**
 * The staged diff that is genuinely *this* card's pending edit, if any.
 *
 *  Path equality alone is not identity. Once a card has left the `pending`
 *  lifecycle it is historical, and any diff now sitting under the same path
 *  belongs to a later turn — so the lifecycle gate is what keeps a newer
 *  edit from being read as this card's staging. Where the backend threaded
 *  turn provenance, `turnId` is the tighter check on top of that.
 */
export function matchLiveStagedDiff(
  path: string,
  lifecycle: DiffCardLifecycle,
  turnId: string | null | undefined,
  pendingDiffs: readonly PendingDiff[],
): PendingDiff | null {
  if (lifecycle !== "pending") return null;
  const candidates = pendingDiffs.filter((diff) => diff.path === path);
  if (candidates.length === 0) return null;
  if (turnId) {
    const owned = candidates.find((diff) => diff.turnId === turnId);
    if (owned) return owned;
  }
  const unowned = candidates.filter((diff) => !diff.turnId);
  return unowned.length > 0 ? unowned[unowned.length - 1] : null;
}

export type DiffCardBodySource = "staged" | "evidence" | "unavailable";

/**
 * Where this card's body may come from.
 *
 *  A card that is still awaiting Accept/Reject is not historical yet, so the
 *  live staged diff is the honest body. Everything else is historical, and a
 *  historical body is the turn's own evidence page — or, when the turn left no
 *  evidence, nothing at all. It is never "whatever the workspace holds for this
 *  path right now".
 */
export function diffCardBodySource(input: {
  lifecycle: DiffCardLifecycle;
  evidenceId?: string | null;
  liveStaged: PendingDiff | null;
}): DiffCardBodySource {
  if (input.liveStaged) return "staged";
  if (input.evidenceId) return "evidence";
  return "unavailable";
}

/* ------------------------------------------------------------------ *
 * The evidence page body
 * ------------------------------------------------------------------ */

export interface EvidenceBodyState {
  /** Raw page slices, concatenated. Parse once, at the end. */
  text: string;
  nextCursor: string | null;
  complete: boolean;
  coverage: TurnEditCoverage | null;
  pages: number;
  loading: boolean;
  error: string | null;
  /** The client page bound tripped before the backend said it was done. */
  capped: boolean;
}

export function emptyEvidenceBody(): EvidenceBodyState {
  return {
    text: "",
    nextCursor: null,
    complete: false,
    coverage: null,
    pages: 0,
    loading: false,
    error: null,
    capped: false,
  };
}

export function beginEvidencePage(state: EvidenceBodyState, reset: boolean): EvidenceBodyState {
  return reset
    ? { ...emptyEvidenceBody(), loading: true }
    : { ...state, loading: true, error: null };
}

export function applyEvidencePage(state: EvidenceBodyState, page: TurnEditDiffPage): EvidenceBodyState {
  const pages = state.pages + 1;
  // The page's coverage is the record's, not the timeline event's: the backend
  // re-derives it on every read, so the body trusts the read, not the card.
  const nextCursor = page.nextCursor ?? null;
  const capped = Boolean(nextCursor) && pages >= EVIDENCE_DIFF_MAX_PAGES;
  return {
    text: state.text + page.diff,
    nextCursor: capped ? null : nextCursor,
    complete: capped ? false : page.complete,
    coverage: page.coverage,
    pages,
    loading: false,
    error: null,
    capped: capped || state.capped,
  };
}

export function failEvidencePage(state: EvidenceBodyState, message: string): EvidenceBodyState {
  return { ...state, loading: false, error: message };
}

export function hasMoreEvidence(state: EvidenceBodyState): boolean {
  return state.nextCursor !== null && state.nextCursor !== "" && !state.capped;
}

/* ------------------------------------------------------------------ *
 * Undo: one command per tracked turn
 * ------------------------------------------------------------------ */

export interface TurnUndoPlan {
  /** Distinct evidence ids, one `codeModeUndoAssistantTurn` call each. */
  evidenceIds: string[];
  /** Cards still awaiting Accept/Reject with no evidence bound: the only
   *  honest action for them is the ordinary per-path reject. */
  stagedPaths: string[];
  /** Cards that cannot be undone, with the reason to show. */
  blocked: Array<{ path: string; reason: UndoBlockReason }>;
  undoable: boolean;
}

export function planTurnUndo(items: readonly DiffCardItem[]): TurnUndoPlan {
  const evidenceIds: string[] = [];
  const stagedPaths: string[] = [];
  const blocked: Array<{ path: string; reason: UndoBlockReason }> = [];
  for (const item of items) {
    const reason = undoBlockReason(item);
    if (!reason) {
      const evidenceId = item.evidenceId as string;
      if (!evidenceIds.includes(evidenceId)) evidenceIds.push(evidenceId);
      continue;
    }
    // A pending-only card is not a failed undo — it is staging that was never
    // bound to a turn, and the backend's real answer for that is reject(path).
    if (reason === "missing_evidence" && item.lifecycle === "pending") {
      if (!stagedPaths.includes(item.path)) stagedPaths.push(item.path);
      continue;
    }
    blocked.push({ path: item.path, reason });
  }
  return {
    evidenceIds,
    stagedPaths,
    blocked,
    undoable: evidenceIds.length > 0 || stagedPaths.length > 0,
  };
}

/* ------------------------------------------------------------------ *
 * Undo results, reported as what actually happened
 * ------------------------------------------------------------------ */

export type TurnUndoTone = "success" | "partial" | "conflict" | "unsupported" | "notFound";

export interface TurnUndoPresentation {
  /** The worst status across everything the turn's Undo touched. */
  status: TurnUndoStatus;
  tone: TurnUndoTone;
  /** Never claims success for a conflict or a partial undo. */
  headline: string;
  /** Named files, so a conflict or a partial undo says exactly which ones. */
  details: string[];
  /** True only when the turn is fully back to its pre-edit state. */
  succeeded: boolean;
}

const TONE_SEVERITY: Record<TurnUndoTone, number> = {
  success: 0,
  notFound: 1,
  unsupported: 2,
  partial: 3,
  conflict: 4,
};

function pathsOf(list: string[] | undefined): string[] {
  return (list ?? []).filter((value) => typeof value === "string" && value.length > 0);
}

export function presentTurnUndo(result: TurnUndoResult): TurnUndoPresentation {
  const restored = pathsOf(result.restoredPaths);
  const unrestored = pathsOf(result.unrestoredPaths);
  const conflicts = result.conflicts ?? [];
  switch (result.status) {
    case "undone":
      return {
        status: result.status,
        tone: "success",
        headline: "Turn changes undone",
        details: restored,
        succeeded: true,
      };
    case "alreadyUndone":
      return {
        status: result.status,
        tone: "success",
        headline: "This turn was already undone",
        details: restored,
        succeeded: true,
      };
    case "conflict":
      return {
        status: result.status,
        tone: "conflict",
        headline: "Undo blocked — these files changed after this turn",
        details: [
          ...conflicts.map((conflict) => conflict.path),
          ...(conflicts.length === 0 ? pathsOf(result.unrestoredPaths) : []),
        ],
        succeeded: false,
      };
    case "partialUndo":
      return {
        status: result.status,
        tone: "partial",
        headline: "Undo stopped partway — some files were not restored",
        details: [
          ...(restored.length > 0 ? [`Restored: ${restored.join(", ")}`] : []),
          ...(unrestored.length > 0 ? [`Not restored: ${unrestored.join(", ")}`] : []),
          ...(conflicts.length > 0 ? [`Conflicting: ${conflicts.map((c) => c.path).join(", ")}`] : []),
          ...(result.recoveryId ? [`Recovery id: ${result.recoveryId}`] : []),
        ],
        succeeded: false,
      };
    case "unsupported":
      return {
        status: result.status,
        tone: "unsupported",
        headline: "Undo is not available for this turn",
        details: [result.detail ?? UNDO_BLOCK_COPY.unsupported].filter(Boolean) as string[],
        succeeded: false,
      };
    case "notFound":
    default:
      return {
        status: "notFound",
        tone: "notFound",
        headline: "No edit evidence found for this turn",
        details: [result.detail ?? "The turn left no recorded changes to undo."].filter(Boolean) as string[],
        succeeded: false,
      };
  }
}

/** Folds the per-evidence results of one turn into one honest summary. The
 *  worst outcome wins: a turn that restored one file and conflicted on another
 *  is not a success. */
export function summarizeTurnUndo(results: readonly TurnUndoResult[]): TurnUndoPresentation | null {
  const presentations = results.map(presentTurnUndo);
  if (presentations.length === 0) return null;
  const worst = presentations.reduce((a, b) => (TONE_SEVERITY[b.tone] > TONE_SEVERITY[a.tone] ? b : a));
  if (presentations.length === 1) return presentations[0];
  const succeeded = presentations.every((entry) => entry.succeeded);
  return {
    status: worst.status,
    tone: succeeded ? "success" : worst.tone,
    headline: succeeded
      ? "Turn changes undone"
      : `Turn Undo finished with ${presentations.filter((entry) => !entry.succeeded).length} unresolved change(s)`,
    details: presentations.flatMap((entry) => entry.details),
    succeeded,
  };
}

/* ------------------------------------------------------------------ *
 * The mutation itself
 * ------------------------------------------------------------------ */

export interface TurnUndoDeps {
  /** One exact-turn undo against one evidence id. */
  undoTurn: (evidenceId: string) => Promise<TurnUndoResult>;
  /** The only real action for a still-staged, never-evidenced card. */
  rejectStaged: (path: string) => Promise<void>;
  /** Pulls this session's workspace state so Live Diff is not left stale. */
  refresh: () => Promise<void>;
}

export interface TurnUndoRun {
  presentation: TurnUndoPresentation | null;
  /** How many `codeModeUndoAssistantTurn` commands were issued. */
  undoCommands: number;
  /** How many per-path staged rejects were issued. */
  rejects: number;
  /** Whether the workspace was refreshed (exactly once, at the end). */
  refreshed: boolean;
}

/**
 * Runs one turn's Undo: one evidence command per tracked turn, a per-path
 * reject only for the cards that are still staged and were never evidenced,
 * then exactly one workspace refresh so the Live Diff surface reflects
 * whatever actually landed.
 */
export async function executeTurnUndo(
  plan: TurnUndoPlan,
  deps: TurnUndoDeps,
): Promise<TurnUndoRun> {
  if (!plan.undoable) return { presentation: null, undoCommands: 0, rejects: 0, refreshed: false };
  const results: TurnUndoResult[] = [];
  let rejects = 0;
  for (const evidenceId of plan.evidenceIds) {
    results.push(await deps.undoTurn(evidenceId));
  }
  for (const path of plan.stagedPaths) {
    await deps.rejectStaged(path);
    rejects += 1;
  }
  // Once, after everything — a refresh per evidence id would re-read the tree,
  // git status, branches and diff once per file for no extra freshness.
  await deps.refresh();
  return {
    presentation: summarizeTurnUndo(results),
    undoCommands: plan.evidenceIds.length,
    rejects,
    refreshed: true,
  };
}
