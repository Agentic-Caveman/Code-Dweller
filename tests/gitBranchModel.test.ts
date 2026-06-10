import { describe, expect, test } from "bun:test";
import {
  branchEntries,
  canOfferCreateBranch,
  checkoutTargetFor,
  filterBranches,
  isLikelyValidBranchName,
  performBranchAction,
  remoteShortName,
} from "../src/lib/gitBranchModel";
import type { WorkspaceGitStatus } from "../src/ipc/codeMode";

const STATUS: WorkspaceGitStatus = {
  currentBranch: "main",
  detached: false,
  hasChanges: false,
  stagedCount: 0,
  unstagedCount: 0,
  untrackedCount: 0,
  ahead: null,
  behind: null,
};

describe("branchEntries", () => {
  test("marks the current local branch and keeps remote-only rows", () => {
    const entries = branchEntries({
      current: "main",
      local: ["main", "feature/local"],
      remote: ["origin/main", "origin/feature/remote"],
    });

    expect(entries).toEqual([
      { name: "main", isCurrent: true, isRemote: false },
      { name: "feature/local", isCurrent: false, isRemote: false },
      { name: "origin/feature/remote", isCurrent: false, isRemote: true },
    ]);
  });
});

describe("branch filtering and remote names", () => {
  const entries = branchEntries({
    current: "main",
    local: ["main", "feature/editor"],
    remote: ["origin/release/next"],
  });

  test("filters branches by case-insensitive search", () => {
    expect(filterBranches(entries, "FEATURE")).toEqual([
      { name: "feature/editor", isCurrent: false, isRemote: false },
    ]);
  });

  test("shortens remote branch names for checkout targets", () => {
    const remote = entries.find((entry) => entry.isRemote);

    expect(remoteShortName("origin/release/next")).toBe("release/next");
    expect(remote && checkoutTargetFor(remote)).toBe("release/next");
  });
});

describe("create branch validation", () => {
  test("rejects invalid branch names before offering creation", () => {
    expect(isLikelyValidBranchName("feature/new-ui")).toBe(true);
    expect(isLikelyValidBranchName("../escape")).toBe(false);
    expect(isLikelyValidBranchName("feature lock")).toBe(false);
    expect(isLikelyValidBranchName("topic.lock")).toBe(false);
    expect(isLikelyValidBranchName("@")).toBe(false);
  });

  test("does not offer to create existing local or remote branches", () => {
    const entries = branchEntries({
      current: "main",
      local: ["main"],
      remote: ["origin/feature/remote"],
    });

    expect(canOfferCreateBranch("feature/new-ui", entries)).toBe(true);
    expect(canOfferCreateBranch("main", entries)).toBe(false);
    expect(canOfferCreateBranch("feature/remote", entries)).toBe(false);
    expect(canOfferCreateBranch("bad branch", entries)).toBe(false);
  });
});

describe("performBranchAction", () => {
  test("routes checkout and create to the matching backend wrapper", async () => {
    const calls: string[] = [];
    const backend = {
      checkoutBranch: async (branchName: string) => {
        calls.push(`checkout:${branchName}`);
        return { ...STATUS, currentBranch: branchName };
      },
      createAndCheckoutBranch: async (branchName: string) => {
        calls.push(`create:${branchName}`);
        return { ...STATUS, currentBranch: branchName };
      },
    };

    expect(await performBranchAction(backend, "checkout", "feature/local")).toEqual({
      ok: true,
      status: { ...STATUS, currentBranch: "feature/local" },
    });
    expect(await performBranchAction(backend, "create", "feature/new-ui")).toEqual({
      ok: true,
      status: { ...STATUS, currentBranch: "feature/new-ui" },
    });
    expect(calls).toEqual(["checkout:feature/local", "create:feature/new-ui"]);
  });

  test("returns user-facing errors for invalid names and backend failures", async () => {
    const backend = {
      checkoutBranch: async () => {
        throw { code: "GIT_FAILED", message: "checkout refused because local changes would be overwritten" };
      },
      createAndCheckoutBranch: async () => STATUS,
    };

    expect(await performBranchAction(backend, "create", "bad branch")).toEqual({
      ok: false,
      error: "\"bad branch\" is not a valid branch name.",
    });
    expect(await performBranchAction(backend, "checkout", "feature/other")).toEqual({
      ok: false,
      error: "checkout refused because local changes would be overwritten",
    });
  });
});
