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
});
