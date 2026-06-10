import type { WorkspaceGitBranches, WorkspaceGitStatus } from "../ipc/codeMode";

export interface BranchListEntry {
  /** Display name; remote entries keep their remote prefix (origin/foo). */
  name: string;
  isCurrent: boolean;
  isRemote: boolean;
}

/**
 * Flattens the backend branch payload into picker rows: local branches first
 * with the current one marked, then remote branches that have no local
 * counterpart (checking those out lets git create the tracking branch).
 */
export function branchEntries(branches: WorkspaceGitBranches | null): BranchListEntry[] {
  if (!branches) return [];
  const local = branches.local.map((name) => ({
    name,
    isCurrent: name === branches.current,
    isRemote: false,
  }));
  const localNames = new Set(branches.local);
  const remote = branches.remote
    .filter((name) => !localNames.has(remoteShortName(name)))
    .map((name) => ({ name, isCurrent: false, isRemote: true }));
  return [...local, ...remote];
}

/** "origin/feature/x" -> "feature/x" */
export function remoteShortName(remoteBranch: string): string {
  const segments = remoteBranch.split("/");
  return segments.length > 1 ? segments.slice(1).join("/") : remoteBranch;
}

/**
 * The name handed to the checkout command. Remote entries check out the
 * short name so git creates a local tracking branch instead of a detached
 * HEAD on the remote ref.
 */
export function checkoutTargetFor(entry: BranchListEntry): string {
  return entry.isRemote ? remoteShortName(entry.name) : entry.name;
}

export function filterBranches(entries: BranchListEntry[], query: string): BranchListEntry[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return entries;
  return entries.filter((entry) => entry.name.toLowerCase().includes(needle));
}

/**
 * Frontend mirror of the backend branch-name validation, used to enable or
 * disable the "create branch" action before a round trip. The backend remains
 * the authority and re-validates every name.
 */
export function isLikelyValidBranchName(name: string): boolean {
  const trimmed = name.trim();
  if (!trimmed || trimmed.length > 200 || trimmed === "@") return false;
  if (trimmed.startsWith("-") || trimmed.startsWith("/") || trimmed.endsWith("/")) return false;
  if (trimmed.includes("..") || trimmed.includes("//") || trimmed.includes("@{")) return false;
  if (/[~^:?*[\\\s\x00-\x1f]/.test(trimmed)) return false;
  return trimmed
    .split("/")
    .every((segment) => segment.length > 0 && !segment.startsWith(".") && !segment.endsWith(".") && !segment.endsWith(".lock"));
}

/** Whether the picker should offer "create <query>" as a new branch. */
export function canOfferCreateBranch(query: string, entries: BranchListEntry[]): boolean {
  const name = query.trim();
  if (!name || !isLikelyValidBranchName(name)) return false;
  return !entries.some((entry) => entry.name === name || (entry.isRemote && remoteShortName(entry.name) === name));
}

export interface BranchBackend {
  checkoutBranch(branchName: string): Promise<WorkspaceGitStatus>;
  createAndCheckoutBranch(branchName: string): Promise<WorkspaceGitStatus>;
}

export type BranchActionResult =
  | { ok: true; status: WorkspaceGitStatus }
  | { ok: false; error: string };

function backendErrorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (error && typeof error === "object") {
    const message = (error as { message?: unknown }).message;
    if (typeof message === "string" && message.trim()) return message;
  }
  return String(error);
}

/**
 * Runs a branch action through the typed backend command and normalizes the
 * outcome for the UI. Failures (dirty worktree, existing branch, invalid
 * name) come back as user-facing text; nothing is forced or retried.
 */
export async function performBranchAction(
  backend: BranchBackend,
  action: "checkout" | "create",
  branchName: string,
): Promise<BranchActionResult> {
  const name = branchName.trim();
  if (!isLikelyValidBranchName(name)) {
    return { ok: false, error: `"${branchName}" is not a valid branch name.` };
  }
  try {
    const status =
      action === "checkout"
        ? await backend.checkoutBranch(name)
        : await backend.createAndCheckoutBranch(name);
    return { ok: true, status };
  } catch (error) {
    return { ok: false, error: backendErrorText(error) };
  }
}
