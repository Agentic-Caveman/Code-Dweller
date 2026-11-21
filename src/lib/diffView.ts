/** One selection shared by Git tools and the Live Diff surface. */
export const DIFF_VIEWS = [
  { value: "uncommitted", label: "Uncommitted" },
  { value: "last_turn", label: "Last Turn" },
  { value: "session", label: "Session Changes" },
  { value: "unstaged", label: "Unstaged" },
  { value: "staged", label: "Staged" },
  { value: "committed", label: "Committed" },
  { value: "branch", label: "Branch" },
] as const;

export type DiffView = (typeof DIFF_VIEWS)[number]["value"];

export function isSessionDiffView(view: DiffView): view is "last_turn" | "session" {
  return view === "last_turn" || view === "session";
}

export function diffViewLabel(view: DiffView): string {
  return DIFF_VIEWS.find((item) => item.value === view)?.label ?? "Uncommitted";
}

export interface SessionAppliedDiff {
  turnId?: string | null;
  appliedAt: string;
  added: number;
  removed: number;
}

export function appliedDiffsForView<T extends SessionAppliedDiff>(diffs: T[], view: DiffView): T[] {
  if (view === "session") return diffs;
  if (view !== "last_turn" || diffs.length === 0) return [];
  const latest = diffs[diffs.length - 1];
  // A turn id is the identity, not the timestamp of an individual edit.
  // Legacy edits without a turn id are conservatively single events.
  return latest.turnId
    ? diffs.filter((diff) => diff.turnId === latest.turnId)
    : [latest];
}

export function diffViewStats(
  view: DiffView,
  applied: SessionAppliedDiff[],
  files: Array<{ addedLines: number; removedLines: number }>,
): { added: number; removed: number } {
  const entries = isSessionDiffView(view) ? appliedDiffsForView(applied, view)
    .map((item) => ({ addedLines: item.added, removedLines: item.removed })) : files;
  return entries.reduce((result, file) => ({
    added: result.added + file.addedLines,
    removed: result.removed + file.removedLines,
  }), { added: 0, removed: 0 });
}
