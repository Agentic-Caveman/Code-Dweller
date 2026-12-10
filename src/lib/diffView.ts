import { reviewStats, type DiffReviewTarget } from "./diffReview";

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

export type DiffView = (typeof DIFF_VIEWS)[number]["value"] | "review";

export function isSessionDiffView(view: DiffView): view is "last_turn" | "session" | "review" {
  return view === "last_turn" || view === "session" || view === "review";
}

export function diffViewLabel(view: DiffView): string {
  return view === "review" ? "Reviewed Changes" : DIFF_VIEWS.find((item) => item.value === view)?.label ?? "Uncommitted";
}

export interface SessionAppliedDiff {
  turnId?: string | null;
  appliedAt: string;
  added: number;
  removed: number;
}

export function appliedDiffsForView<T extends SessionAppliedDiff>(diffs: T[], view: DiffView): T[] {
  // These entries are cumulative session snapshots. Their turnId is merely
  // the last edit of that path, never a valid historical-turn baseline.
  return view === "session" ? diffs : [];
}

export function diffViewStats(
  view: DiffView,
  applied: SessionAppliedDiff[],
  files: Array<{ addedLines: number; removedLines: number }>,
  target: DiffReviewTarget | null = null,
): { added: number; removed: number } {
  if (view === "last_turn" || view === "review") return reviewStats(target);
  const entries = isSessionDiffView(view) ? appliedDiffsForView(applied, view)
    .map((item) => ({ addedLines: item.added, removedLines: item.removed })) : files;
  return entries.reduce((result, file) => ({
    added: result.added + file.addedLines,
    removed: result.removed + file.removedLines,
  }), { added: 0, removed: 0 });
}
