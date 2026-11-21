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

  test("unopenable legacy path with a verified replacement describes the change", () => {
    const legacy = request("invalid");
    legacy.command = "python3";
    legacy.detail = "approved capability 'python3' predates executable fingerprinting";
    legacy.approvedPath = "C:\\Users\\example\\AppData\\Local\\Microsoft\\WindowsApps\\python3.exe";
    legacy.candidatePath = "C:\\Users\\example\\AppData\\Local\\Python\\bin\\python3.exe";
    legacy.candidateSha256 = "a".repeat(64);
    expect(flintCapabilityRequestPresentation(legacy)).toEqual({
      message: "python3's legacy approval cannot be reused. Review the replacement program and its SHA-256 before approving it.",
      approveLabel: "Approve replacement",
    });
  });

  test("verified LSP runtime approval names the server and operation", () => {
    const lsp = {
      ...request("new"),
      command: "node-959b138366794d364edc4acc4a34f3ba",
      requestId: "flint-lsp-node-request",
      candidatePath: "C:\\Users\\sampleuser\\.codedweller\\flint-symbols\\symbols\\components\\node-runtime\\v24.19.0\\windows-x86_64\\node.exe",
      candidateSha256: "b".repeat(64),
      presentation: {
        languageServer: "TypeScript language server",
        purpose: "Return language-aware symbols for the selected project.",
        project: "cd-live-flint-20261027",
        operation: "get_symbols_overview",
        permissionScope: "Approve this exact executable; Run is requested separately.",
        technicalDetails: [],
      },
    } as unknown as FlintCapabilityRequest;

    expect(flintCapabilityRequestPresentation(lsp)).toEqual({
      message: "Approve the TypeScript language server runtime for get_symbols_overview?",
      approveLabel: "Approve exact executable",
    });
  });
});
