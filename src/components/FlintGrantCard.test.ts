import { describe, expect, test } from "vitest";
import type { FlintCapabilityRequest } from "../ipc/flint";
import { flintCapabilityRequestPresentation } from "./FlintGrantCard";

function request(kind: FlintCapabilityRequest["kind"]): FlintCapabilityRequest {
  return {
    command: "git",
    category: "source_control",
    risk: "process_execution",
    wingetId: "Git.Git",
    kind,
    approvedPath: "C:\\Program Files\\Git\\cmd\\git.exe",
    detail: "fixture",
  };
}

describe("Flint Approved Program requests", () => {
  test("new, missing, and changed programs have distinct user-facing repair language", () => {
    expect(flintCapabilityRequestPresentation(request("new"))).toEqual({
      message: "git is not currently in the Approved Program List.",
      approveLabel: "Approve from PATH",
    });
    expect(flintCapabilityRequestPresentation(request("missing"))).toEqual({
      message: "The previously approved git program is no longer available.",
      approveLabel: "Find replacement",
    });
    expect(flintCapabilityRequestPresentation(request("changed"))).toEqual({
      message: "git has changed since it was approved.",
      approveLabel: "Approve this version",
    });
  });

  test("an invalid saved entry is repairable without pretending it is new", () => {
    expect(flintCapabilityRequestPresentation(request("invalid"))).toEqual({
      message: "The saved git approval can no longer be used safely.",
      approveLabel: "Re-approve program",
    });
  });

  test("legacy path-only approval is explained as a one-time fingerprint migration", () => {
    const legacy = request("invalid");
    legacy.detail =
      "approved capability 'git' predates executable fingerprinting; re-authorize it once to pin the current executable identity";
    expect(flintCapabilityRequestPresentation(legacy)).toEqual({
      message:
        "git needs a one-time approval upgrade. Its saved path predates executable fingerprinting; approving it pins the current SHA-256. You will not be asked again unless that executable identity changes.",
      approveLabel: "Upgrade approval",
    });
  });
});
